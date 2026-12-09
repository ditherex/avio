use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{cell::RefCell, os::windows::ffi::OsStringExt, path::PathBuf};

use playback_core::{Error, Result};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, GWLP_USERDATA, GetClientRect, GetWindowLongPtrW, IDC_ARROW, IsIconic,
    LoadCursorW, MSG, PM_REMOVE, PeekMessageW, PostQuitMessage, RegisterClassExW, SW_HIDE, SW_SHOW,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    TranslateMessage, UnregisterClassW, WINDOW_EX_STYLE, WM_CLOSE, WM_ERASEBKGND, WM_QUIT,
    WNDCLASSEXW, WS_OVERLAPPEDWINDOW,
};
use windows::core::PCWSTR;

use crate::{backend, pixels::supported_size};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::UI::Controls::Dialogs::{
    CommDlgExtendedError, GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
    OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateMenu, DestroyMenu, DrawMenuBar, GWL_STYLE, GetMenu, GetWindowRect,
    MF_STRING, PostMessageW, SWP_FRAMECHANGED, SetMenu, SetWindowTextW, WM_COMMAND, WM_DROPFILES,
    WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEWHEEL, WS_POPUP,
};

/// Input retained by the owning message pump until drained by a host.
#[derive(Debug, PartialEq)]
pub enum WindowEvent {
    /// A non-repeated Win32 virtual key code.
    Key(u32),
    /// First file from a shell drop, preserving its Unicode path.
    Open(PathBuf),
    /// Client-area click in pixel coordinates.
    Click {
        /// Horizontal client coordinate.
        x: u16,
        /// Vertical client coordinate.
        y: u16,
    },
    /// Signed wheel delta (120 per conventional notch).
    Wheel(i16),
}

struct WindowClass {
    name: Vec<u16>,
    instance: HINSTANCE,
}

impl WindowClass {
    fn register() -> Result<Self> {
        static NEXT_CLASS: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_CLASS.fetch_add(1, Ordering::Relaxed);
        let name: Vec<u16> = format!("MediaPlaybackWindow_{id}")
            .encode_utf16()
            .chain([0])
            .collect();
        // SAFETY: A null module name selects the process module. Loading an
        // IDC_* system resource uses a null instance and needs no cleanup.
        let (instance, cursor) = unsafe {
            let module = GetModuleHandleW(PCWSTR::null())
                .map_err(|error| backend("GetModuleHandleW", error))?;
            let cursor =
                LoadCursorW(None, IDC_ARROW).map_err(|error| backend("LoadCursorW", error))?;
            (HINSTANCE(module.0), cursor)
        };
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hCursor: cursor,
            lpszClassName: PCWSTR(name.as_ptr()),
            ..Default::default()
        };
        // SAFETY: The struct and its NUL-terminated class name remain live
        // through registration. The static procedure remains callable until
        // this class is unregistered after the window is destroyed.
        if unsafe { RegisterClassExW(&class) } == 0 {
            return Err(backend(
                "RegisterClassExW",
                windows::core::Error::from_thread(),
            ));
        }
        Ok(Self { name, instance })
    }
}

impl Drop for WindowClass {
    fn drop(&mut self) {
        // SAFETY: The sole window using this class has been destroyed (or its
        // creation failed), and the name is still NUL-terminated and live.
        let _ = unsafe { UnregisterClassW(PCWSTR(self.name.as_ptr()), Some(self.instance)) };
    }
}

/// A resizable Win32 window that belongs to the creating thread.
pub struct Window {
    hwnd: HWND,
    _class: WindowClass,
    _thread: PhantomData<Rc<()>>,
    events: RefCell<Vec<WindowEvent>>,
    restored: Option<RECT>,
}

impl Window {
    /// Create a hidden window with the requested client dimensions.
    pub fn new(width: u32, height: u32, title: &str) -> Result<Self> {
        let (width, height) = outer_size(width, height, false)?;
        if title.contains('\0') {
            return Err(Error::InvalidData("window title contains NUL".into()));
        }
        let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
        let class = WindowClass::register()?;
        // SAFETY: The name and title are NUL-terminated buffers valid for the
        // call. The class was registered in this process with our procedure.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                PCWSTR(class.name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                width,
                height,
                None,
                None,
                Some(class.instance),
                None,
            )
        }
        .map_err(|error| backend("CreateWindowExW", error))?;
        // SAFETY: The live window is owned by this thread for its full lifetime.
        unsafe {
            DragAcceptFiles(hwnd, true);
        }
        Ok(Self {
            hwnd,
            _class: class,
            _thread: PhantomData,
            events: RefCell::new(Vec::new()),
            restored: None,
        })
    }

    /// Return the live window handle for native surface creation.
    pub fn handle(&self) -> HWND {
        self.hwnd
    }

    /// Show the owned window.
    pub fn show(&self) {
        // SAFETY: We own the live window and are on its creating thread.
        let _ = unsafe { ShowWindow(self.hwnd, SW_SHOW) };
    }

    /// Dispatch pending messages for this window and report a close request.
    pub fn pump(&self) -> Result<()> {
        let mut message = MSG::default();
        // SAFETY: The owned window is live; message storage is writable.
        while unsafe { PeekMessageW(&mut message, Some(self.hwnd), 0, 0, PM_REMOVE) }.as_bool() {
            if message.message == WM_QUIT {
                // SAFETY: Restore the quit signal for the host's message loop.
                unsafe { PostQuitMessage(message.wParam.0 as i32) };
                return Err(Error::InvalidState(
                    "video window thread is quitting".into(),
                ));
            }
            let event = match message.message {
                WM_KEYDOWN if message.lParam.0 & (1 << 30) == 0 => {
                    Some(WindowEvent::Key(message.wParam.0 as u32))
                }
                WM_LBUTTONUP => Some(WindowEvent::Click {
                    x: message.lParam.0 as u16,
                    y: (message.lParam.0 >> 16) as u16,
                }),
                WM_MOUSEWHEEL => Some(WindowEvent::Wheel((message.wParam.0 >> 16) as i16)),
                WM_DROPFILES => {
                    let drop = HDROP(message.wParam.0 as *mut _);
                    // SAFETY: WM_DROPFILES transfers a shell-owned HDROP to us;
                    // query storage includes the terminating NUL, then release it once.
                    let path = unsafe {
                        let len = DragQueryFileW(drop, 0, None) as usize;
                        let mut path = vec![0; len + 1];
                        let copied = DragQueryFileW(drop, 0, Some(&mut path)) as usize;
                        DragFinish(drop);
                        path.truncate(copied);
                        PathBuf::from(std::ffi::OsString::from_wide(&path))
                    };
                    Some(WindowEvent::Open(path))
                }
                _ => None,
            };
            if let Some(event) = event {
                let mut events = self.events.borrow_mut();
                if events.len() < 256 {
                    events.push(event);
                }
            }
            if message.message == WM_DROPFILES {
                continue;
            }
            // SAFETY: The window thread retrieved and owns this message.
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        self.check_open()
    }

    /// Attach the optional playback-example menu. Intended for standalone hosts.
    /// Call once; menu items produce the same virtual-key events as shortcuts.
    pub fn enable_player_menu(&self) -> Result<()> {
        // SAFETY: Query the live owned window on its creating thread.
        if !unsafe { GetMenu(self.hwnd) }.0.is_null() {
            return Err(Error::InvalidState("window already has a menu".into()));
        }
        // SAFETY: Menu handles and UTF-16 strings are used only on this thread.
        // Once attached, the window owns the menu and destroys it with the HWND.
        unsafe {
            let menu = CreateMenu().map_err(|e| backend("CreateMenu", e))?;
            let result = (|| {
                for (id, label) in [
                    (0x4f, "Open (O)"),
                    (0x52, "Reload (R)"),
                    (0x20, "Play/Pause (Space)"),
                    (0x4d, "Mute (M)"),
                    (0x46, "Fullscreen (F)"),
                    (0x51, "Quit (Q)"),
                ] {
                    let label: Vec<u16> = label.encode_utf16().chain([0]).collect();
                    AppendMenuW(menu, MF_STRING, id, PCWSTR(label.as_ptr()))
                        .map_err(|e| backend("AppendMenuW", e))?;
                }
                SetMenu(self.hwnd, Some(menu)).map_err(|e| backend("SetMenu", e))
            })();
            if let Err(error) = result {
                let _ = DestroyMenu(menu);
                return Err(error);
            }
        }
        // SAFETY: The menu is now owned by the live window on this thread.
        let _ = unsafe { DrawMenuBar(self.hwnd) };
        Ok(())
    }

    /// Drain bounded input collected by `pump` on the creating thread.
    pub fn take_events(&self) -> Vec<WindowEvent> {
        std::mem::take(&mut *self.events.borrow_mut())
    }

    /// Update the native title/status text.
    pub fn set_title(&self, title: &str) -> Result<()> {
        if title.contains('\0') {
            return Err(Error::InvalidData("window title contains NUL".into()));
        }
        let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
        // SAFETY: Live owned HWND and NUL-terminated string valid for the call.
        unsafe { SetWindowTextW(self.hwnd, PCWSTR(title.as_ptr())) }
            .map_err(|e| backend("SetWindowTextW", e))
    }

    /// Show a Unicode native file picker; cancellation is not an error.
    pub fn pick_file(&self) -> Result<Option<PathBuf>> {
        let mut path = vec![0u16; 32768];
        let filter: Vec<u16> = "Media files (all types)\0*.*\0\0".encode_utf16().collect();
        let mut dialog = OPENFILENAMEW {
            lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
            hwndOwner: self.hwnd,
            lpstrFilter: PCWSTR(filter.as_ptr()),
            lpstrFile: windows::core::PWSTR(path.as_mut_ptr()),
            nMaxFile: path.len() as u32,
            Flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
            ..Default::default()
        };
        // SAFETY: All dialog pointers borrow initialized buffers live throughout
        // the modal call. Owner is live and stays on this thread.
        if unsafe { GetOpenFileNameW(&mut dialog) }.as_bool() {
            let len = path.iter().position(|c| *c == 0).unwrap_or(path.len());
            Ok(Some(PathBuf::from(std::ffi::OsString::from_wide(
                &path[..len],
            ))))
        } else {
            // SAFETY: Read the common-dialog error on the invoking thread.
            let error = unsafe { CommDlgExtendedError() }.0;
            if error == 0 {
                Ok(None)
            } else {
                Err(Error::Backend(format!("file dialog error {error:#x}")))
            }
        }
    }

    /// Toggle borderless fullscreen on the nearest monitor, restoring the old rect.
    pub fn toggle_fullscreen(&mut self) -> Result<()> {
        // SAFETY: We own this live HWND on its creating thread. RECT and monitor
        // storage are initialized and writable. No back-buffer references change.
        unsafe {
            let (rect, style) = if let Some(rect) = self.restored {
                (rect, WS_OVERLAPPEDWINDOW)
            } else {
                let mut rect = RECT::default();
                GetWindowRect(self.hwnd, &mut rect).map_err(|e| backend("GetWindowRect", e))?;
                let monitor = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
                let mut info = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if !GetMonitorInfoW(monitor, &mut info).as_bool() {
                    return Err(backend(
                        "GetMonitorInfoW",
                        windows::core::Error::from_thread(),
                    ));
                }
                self.restored = Some(rect);
                SetWindowLongPtrW(self.hwnd, GWL_STYLE, WS_POPUP.0 as isize);
                let rect = info.rcMonitor;
                SetWindowPos(
                    self.hwnd,
                    None,
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_FRAMECHANGED | SWP_NOZORDER,
                )
                .map_err(|e| backend("SetWindowPos", e))?;
                return Ok(());
            };
            SetWindowLongPtrW(self.hwnd, GWL_STYLE, style.0 as isize);
            SetWindowPos(
                self.hwnd,
                None,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_FRAMECHANGED | SWP_NOZORDER,
            )
            .map_err(|e| backend("SetWindowPos", e))?;
            self.restored = None;
        }
        Ok(())
    }

    /// Return visible client dimensions, or `None` when minimized or empty.
    pub fn client_size(&self) -> Result<Option<(u32, u32)>> {
        self.check_open()?;
        let mut rect = RECT::default();
        // SAFETY: The window is live on this thread; the RECT is writable.
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                return Ok(None);
            }
            GetClientRect(self.hwnd, &mut rect).map_err(|error| backend("GetClientRect", error))?;
        }
        let (width, height) = (rect.right as u32, rect.bottom as u32);
        Ok((width > 0 && height > 0).then_some((width, height)))
    }

    /// Request a change in client dimensions without moving the window.
    pub fn resize(&self, width: u32, height: u32) -> Result<()> {
        self.check_open()?;
        let requested_height = height as i32;
        // SAFETY: The owned live window's menu handle is queried on its thread.
        let has_menu = !unsafe { GetMenu(self.hwnd) }.0.is_null();
        let (width, height) = outer_size(width, height, has_menu)?;
        // SAFETY: This call changes only the size of our live window.
        unsafe {
            SetWindowPos(
                self.hwnd,
                None,
                0,
                0,
                width,
                height,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        }
        .map_err(|error| backend("SetWindowPos", error))?;
        // AdjustWindowRectEx assumes a single menu row. A narrow host window
        // can wrap our native menu; measure the actual client after layout.
        if has_menu {
            let mut client = RECT::default();
            let mut outer = RECT::default();
            // SAFETY: Live owned HWND and initialized writable RECTs; changing
            // only the outer height compensates for already-laid-out menu rows.
            unsafe {
                GetClientRect(self.hwnd, &mut client).map_err(|e| backend("GetClientRect", e))?;
                GetWindowRect(self.hwnd, &mut outer).map_err(|e| backend("GetWindowRect", e))?;
                let adjustment = requested_height - (client.bottom - client.top);
                if adjustment != 0 {
                    SetWindowPos(
                        self.hwnd,
                        None,
                        0,
                        0,
                        outer.right - outer.left,
                        outer.bottom - outer.top + adjustment,
                        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                    .map_err(|e| backend("SetWindowPos", e))?;
                }
            }
        }
        Ok(())
    }

    fn check_open(&self) -> Result<()> {
        // SAFETY: We requested no creation data, and the window procedure
        // stores only the close flag in the window's initially zero user word.
        if unsafe { GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) } == 0 {
            Ok(())
        } else {
            Err(Error::InvalidState("video window was closed".into()))
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: The window procedure keeps the handle live until this owner
        // destroys it. The type is thread-affine and owns the only handle.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

fn outer_size(width: u32, height: u32, has_menu: bool) -> Result<(i32, i32)> {
    if !supported_size(width, height) {
        return Err(Error::Unsupported(format!(
            "window dimensions {width} × {height}"
        )));
    }
    let mut rect = RECT {
        right: width as i32,
        bottom: height as i32,
        ..Default::default()
    };
    // SAFETY: RECT is initialized and writable, and styles match creation.
    unsafe {
        AdjustWindowRectEx(
            &mut rect,
            WS_OVERLAPPEDWINDOW,
            has_menu,
            WINDOW_EX_STYLE::default(),
        )
    }
    .map_err(|error| backend("AdjustWindowRectEx", error))?;
    Ok((rect.right - rect.left, rect.bottom - rect.top))
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_COMMAND => {
            // SAFETY: A menu command contains only a scalar identifier. Post a
            // keyboard-equivalent message for the host pump, including commands
            // sent synchronously by the system's modal menu loop.
            let _ = unsafe {
                PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(wparam.0 & 0xffff), LPARAM(0))
            };
            LRESULT(0)
        }
        WM_CLOSE => {
            // SAFETY: The system invokes us with the live window on its owner
            // thread. GWLP_USERDATA belongs to this class and stores an integer.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 1);
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        // SAFETY: Forward the exact window and message supplied by Win32.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}
