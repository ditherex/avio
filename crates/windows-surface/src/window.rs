use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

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
}

impl Window {
    /// Create a hidden window with the requested client dimensions.
    pub fn new(width: u32, height: u32, title: &str) -> Result<Self> {
        let (width, height) = outer_size(width, height)?;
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
        Ok(Self {
            hwnd,
            _class: class,
            _thread: PhantomData,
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
            // SAFETY: The window thread retrieved and owns this message.
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        self.check_open()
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
        let (width, height) = outer_size(width, height)?;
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
        .map_err(|error| backend("SetWindowPos", error))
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

fn outer_size(width: u32, height: u32) -> Result<(i32, i32)> {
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
            false,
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
