use std::marker::PhantomData;
use std::mem::size_of;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use playback_core::{Error, Result};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLACKNESS, COLORONCOLOR, DIB_RGB_COLORS, GDI_ERROR,
    GetDC, HDC, PatBlt, ReleaseDC, SRCCOPY, SetStretchBltMode, StretchDIBits,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, GWLP_USERDATA, GetClientRect, GetWindowLongPtrW, IDC_ARROW, IsIconic,
    LoadCursorW, MSG, PM_REMOVE, PeekMessageW, PostQuitMessage, RegisterClassExW, SW_HIDE, SW_SHOW,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    TranslateMessage, UnregisterClassW, WINDOW_EX_STYLE, WM_CLOSE, WM_ERASEBKGND, WM_PAINT,
    WM_QUIT, WM_SIZE, WNDCLASSEXW, WS_OVERLAPPEDWINDOW,
};
use windows::core::PCWSTR;

use crate::WINDOW_CLOSED;
use crate::pixels::{Image, Size};

struct Class {
    name: Vec<u16>,
    module: HINSTANCE,
}

impl Class {
    fn new() -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = wide(&format!("MediaSoftwareVideo_{id}"));
        // SAFETY: Null references the current module and predefined cursor.
        let (module, cursor) = unsafe {
            let module = GetModuleHandleW(PCWSTR::null())
                .map_err(|error| backend("identify window module", error))?;
            let cursor = LoadCursorW(None, IDC_ARROW)
                .map_err(|error| backend("load window cursor", error))?;
            (HINSTANCE(module.0), cursor)
        };
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            hInstance: module,
            hCursor: cursor,
            lpszClassName: PCWSTR(name.as_ptr()),
            lpfnWndProc: Some(window_proc),
            ..Default::default()
        };
        // SAFETY: The class description and NUL-terminated name are live
        // through registration, and the callback has static lifetime.
        if unsafe { RegisterClassExW(&class) } == 0 {
            return Err(last_error("register window class"));
        }
        Ok(Self { name, module })
    }
}

impl Drop for Class {
    fn drop(&mut self) {
        // SAFETY: This class is unique to the window and freed after the window.
        let _ = unsafe { UnregisterClassW(PCWSTR(self.name.as_ptr()), Some(self.module)) };
    }
}

pub(super) struct Window {
    handle: HWND,
    _class: Class,
    _thread: PhantomData<Rc<()>>,
}

impl Window {
    pub fn new(size: Size, title: &str) -> Result<Self> {
        let class = Class::new()?;
        let title = wide(title);
        let (width, height) = outer_size(size)?;
        // SAFETY: The registered class and both NUL-terminated strings are
        // live and this thread will own the returned window.
        let handle = unsafe {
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
                Some(class.module),
                None,
            )
        }
        .map_err(|error| backend("create window", error))?;
        // SAFETY: The new window is live on the creating thread.
        let _ = unsafe { ShowWindow(handle, SW_SHOW) };
        Ok(Self {
            handle,
            _class: class,
            _thread: PhantomData,
        })
    }

    pub fn draw(&mut self, image: &Image) -> Result<()> {
        self.check_open()?;
        // SAFETY: The window is live on this thread, and RECT is writable.
        let size = unsafe {
            if IsIconic(self.handle).as_bool() {
                return Ok(());
            }
            let mut rect = RECT::default();
            GetClientRect(self.handle, &mut rect)
                .map_err(|error| backend("get client area", error))?;
            Size::new(rect.right as u32, rect.bottom as u32).ok()
        };
        let Some(size) = size else {
            return Ok(());
        };
        let dc = DeviceContext::new(self.handle)?;
        let Some(source) = image.size else {
            return dc.black(0, 0, size.width, size.height);
        };
        let area = size.fit(source);
        // Only clear the bars so a continuous frame stream avoids flashing.
        dc.black(0, 0, size.width, area.y)?;
        dc.black(
            0,
            area.y + area.size.height,
            size.width,
            size.height - area.y - area.size.height,
        )?;
        dc.black(0, area.y, area.x, area.size.height)?;
        dc.black(
            area.x + area.size.width,
            area.y,
            size.width - area.x - area.size.width,
            area.size.height,
        )?;

        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: source.width as i32,
                biHeight: -(source.height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: The device context remains live. The top-down DIB describes
        // the complete image pixel buffer, which is borrowed synchronously.
        let copied = unsafe {
            if SetStretchBltMode(dc.handle, COLORONCOLOR) == 0 {
                return Err(last_error("set bitmap scaling mode"));
            }
            StretchDIBits(
                dc.handle,
                area.x as i32,
                area.y as i32,
                area.size.width as i32,
                area.size.height as i32,
                0,
                0,
                source.width as i32,
                source.height as i32,
                Some(image.pixels.as_ptr().cast()),
                &info,
                DIB_RGB_COLORS,
                SRCCOPY,
            )
        };
        if copied == GDI_ERROR || copied == 0 {
            return Err(last_error("present bitmap"));
        }
        Ok(())
    }

    pub fn resize(&mut self, size: Size) -> Result<()> {
        self.check_open()?;
        let (width, height) = outer_size(size)?;
        // SAFETY: The owned window is live on its creating thread.
        unsafe {
            SetWindowPos(
                self.handle,
                None,
                0,
                0,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOZORDER,
            )
        }
        .map_err(|error| backend("resize window", error))
    }

    pub fn pump(&mut self) -> Result<bool> {
        let mut redraw = false;
        let mut message = MSG::default();
        for _ in 0..256 {
            // SAFETY: The window and message destination are live on this thread.
            if !unsafe { PeekMessageW(&mut message, Some(self.handle), 0, 0, PM_REMOVE) }.as_bool()
            {
                break;
            }
            if message.message == WM_QUIT {
                // SAFETY: Reposting preserves the quit event for the host.
                unsafe { PostQuitMessage(message.wParam.0 as i32) };
                return Err(Error::InvalidState(
                    "Windows video thread is quitting".into(),
                ));
            }
            redraw |= matches!(message.message, WM_PAINT | WM_SIZE);
            // SAFETY: This thread owns the message removed above.
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        self.check_open()?;
        Ok(redraw)
    }

    fn check_open(&self) -> Result<()> {
        // SAFETY: The owned window's user word is used solely as a close flag.
        if unsafe { GetWindowLongPtrW(self.handle, GWLP_USERDATA) } != 0 {
            return Err(Error::InvalidState(WINDOW_CLOSED.into()));
        }
        Ok(())
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: This thread owns the still-live window and its class.
        let _ = unsafe { DestroyWindow(self.handle) };
    }
}

struct DeviceContext {
    window: HWND,
    handle: HDC,
}

impl DeviceContext {
    fn new(window: HWND) -> Result<Self> {
        // SAFETY: The caller owns a live window on this thread.
        let handle = unsafe { GetDC(Some(window)) };
        if handle.is_invalid() {
            return Err(last_error("get video device context"));
        }
        Ok(Self { window, handle })
    }

    fn black(&self, x: u32, y: u32, width: u32, height: u32) -> Result<()> {
        if width != 0 && height != 0 {
            // SAFETY: The device context is live and the window dimensions
            // and positions are representable as GDI coordinates.
            if !unsafe {
                PatBlt(
                    self.handle,
                    x as i32,
                    y as i32,
                    width as i32,
                    height as i32,
                    BLACKNESS,
                )
            }
            .as_bool()
            {
                return Err(last_error("clear video background"));
            }
        }
        Ok(())
    }
}

impl Drop for DeviceContext {
    fn drop(&mut self) {
        // SAFETY: The device context came from this still-live window.
        let _ = unsafe { ReleaseDC(Some(self.window), self.handle) };
    }
}

fn outer_size(size: Size) -> Result<(i32, i32)> {
    let mut rect = RECT {
        right: size.width as i32,
        bottom: size.height as i32,
        ..Default::default()
    };
    // SAFETY: RECT is initialized and writable. The style matches CreateWindowExW.
    unsafe {
        AdjustWindowRectEx(
            &mut rect,
            WS_OVERLAPPEDWINDOW,
            false,
            WINDOW_EX_STYLE::default(),
        )
    }
    .map_err(|error| backend("size window", error))?;
    Ok((rect.right - rect.left, rect.bottom - rect.top))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_CLOSE => {
            // SAFETY: The caller supplies the live window. The user word
            // records the close request while this Rust owner still owns it.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 1);
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        // SAFETY: Win32 supplies the message and window. The default window
        // procedure validates WM_PAINT before the owner redraws the image.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

fn last_error(operation: &str) -> Error {
    backend(operation, windows::core::Error::from_thread())
}

fn backend(operation: &str, error: windows::core::Error) -> Error {
    Error::Backend(format!("Windows GDI {operation}: {error}"))
}
