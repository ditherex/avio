use std::ffi::c_void;
use std::rc::Rc;

use khronos_egl as egl;
use libloading::Library;
use playback_core::{Error, Result};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::Screen;
use x11rb::xcb_ffi::{XCBConnection, load_libxcb};

use crate::backend;
use crate::window::{Window, visual_depth};

// Khronos EGL_EXT_platform_xcb.
const PLATFORM_XCB: egl::Enum = 0x31dc;
const PLATFORM_XCB_SCREEN: egl::Attrib = 0x31de;

pub(super) struct Surface {
    // EGL surfaces must be destroyed before destroying the X11 window.
    egl: Display,
    pub(super) window: Window,
}

struct Display {
    api: egl::DynamicInstance<egl::EGL1_5>,
    handle: egl::Display,
    surface: Option<egl::Surface>,
    context: Option<egl::Context>,
    gles_library: Option<Library>,
    _connection: Rc<XCBConnection>,
}

impl Surface {
    pub(super) fn new(width: u32, height: u32, title: &str) -> Result<Self> {
        load_libxcb().map_err(|error| backend("load libxcb", error))?;
        let (connection, screen) = XCBConnection::connect(None)
            .map_err(|error| backend("connect to the X11 DISPLAY", error))?;
        let connection = Rc::new(connection);
        let mut egl = Display::new(Rc::clone(&connection), screen)?;
        let (config, visual) = egl.config(&connection.setup().roots[screen])?;
        let window = Window::new(connection, screen, visual, width, height, title)?;
        let mut window_id = window.id();
        // SAFETY: For EGL_EXT_platform_xcb the native window argument points to
        // an xcb_window_t belonging to this live display. EGL reads the XID during
        // this call; Surface holds the window and display until surface destruction.
        let surface = unsafe {
            egl.api.create_platform_window_surface(
                egl.handle,
                config,
                (&raw mut window_id).cast(),
                &[egl::ATTRIB_NONE],
            )
        }
        .map_err(|error| backend("create the EGL X11 surface", error))?;
        egl.surface = Some(surface);
        let mut output = Self { egl, window };
        output.egl.context = Some(
            output
                .egl
                .api
                .create_context(
                    output.egl.handle,
                    config,
                    None,
                    &[egl::CONTEXT_CLIENT_VERSION, 3, egl::NONE],
                )
                .map_err(|error| backend("create an OpenGL ES 3 context", error))?,
        );
        output.make_current()?;
        output
            .egl
            .api
            .swap_interval(output.egl.handle, 1)
            .map_err(|error| backend("set the EGL swap interval", error))?;
        Ok(output)
    }

    pub(super) fn make_current(&self) -> Result<()> {
        self.egl
            .api
            .make_current(
                self.egl.handle,
                self.egl.surface,
                self.egl.surface,
                self.egl.context,
            )
            .map_err(|error| backend("make the EGL context current", error))
    }

    pub(super) fn load_proc(&self, name: &str) -> *const c_void {
        if let Some(proc) = self.egl.api.get_proc_address(name) {
            return proc as *const c_void;
        }
        self.egl
            .gles_library
            .as_ref()
            .and_then(|library| {
                // SAFETY: Glow requests GL functions by their exported name. Copy
                // the address as a function pointer without calling it here. The
                // GL context wrapper benefits from the library's lifetime.
                unsafe { library.get::<extern "system" fn()>(name.as_bytes()).ok() }
                    .map(|symbol| *symbol as *const c_void)
            })
            .unwrap_or(std::ptr::null())
    }

    pub(super) fn size(&self) -> Result<(i32, i32)> {
        let surface = self.egl.surface.expect("an initialized EGL window surface");
        let query = |attribute| {
            self.egl
                .api
                .query_surface(self.egl.handle, surface, attribute)
                .map_err(|error| backend("query the EGL drawable size", error))
        };
        Ok((query(egl::WIDTH)?, query(egl::HEIGHT)?))
    }

    pub(super) fn swap(&self) -> Result<()> {
        let surface = self.egl.surface.expect("an initialized EGL window surface");
        self.egl
            .api
            .swap_buffers(self.egl.handle, surface)
            .map_err(|error| backend("present the EGL window surface", error))
    }
}

impl Display {
    fn new(connection: Rc<XCBConnection>, screen: usize) -> Result<Self> {
        // SAFETY: This loads the operating system EGL implementation by its ABI soname.
        // The API owns the library and exposes only the matched EGL signatures.
        let api = unsafe {
            egl::DynamicInstance::<egl::EGL1_5>::load_required_from_filename("libEGL.so.1")
        }
        .map_err(|error| backend("load EGL 1.5", error))?;
        let extensions = api
            .query_string(None, egl::EXTENSIONS)
            .map_err(|error| backend("query EGL client extensions", error))?;
        if !extensions
            .to_string_lossy()
            .split_ascii_whitespace()
            .any(|extension| extension == "EGL_EXT_platform_xcb")
        {
            return Err(Error::Unsupported(
                "EGL_EXT_platform_xcb is unavailable".into(),
            ));
        }
        // SAFETY: XCBConnection owns a valid xcb_connection_t through EGL termination.
        // The display screen is the one returned by this connection.
        let handle = unsafe {
            api.get_platform_display(
                PLATFORM_XCB,
                connection.get_raw_xcb_connection(),
                &[PLATFORM_XCB_SCREEN, screen, egl::ATTRIB_NONE],
            )
        }
        .map_err(|error| backend("get the EGL XCB display", error))?;
        api.initialize(handle)
            .map_err(|error| backend("initialize EGL on X11", error))?;
        // SAFETY: This fallback loads the operating system's OpenGL ES client
        // library by its ABI soname and stores it until GL calls are complete.
        let gles_library = unsafe { Library::new("libGLESv2.so.2") }.ok();
        let display = Self {
            api,
            handle,
            surface: None,
            context: None,
            gles_library,
            _connection: connection,
        };
        display
            .api
            .bind_api(egl::OPENGL_ES_API)
            .map_err(|error| backend("bind the OpenGL ES API", error))?;
        Ok(display)
    }

    fn config(&self, screen: &Screen) -> Result<(egl::Config, u32)> {
        let attributes = [
            egl::RED_SIZE,
            8,
            egl::GREEN_SIZE,
            8,
            egl::BLUE_SIZE,
            8,
            egl::SURFACE_TYPE,
            egl::WINDOW_BIT,
            egl::RENDERABLE_TYPE,
            egl::OPENGL_ES3_BIT,
            egl::NONE,
        ];
        let count = self
            .api
            .matching_config_count(self.handle, &attributes)
            .map_err(|error| backend("count matching GLES3 window configurations", error))?;
        let mut configs = Vec::with_capacity(count);
        self.api
            .choose_config(self.handle, &attributes, &mut configs)
            .map_err(|error| backend("choose a GLES3 window configuration", error))?;
        configs
            .into_iter()
            .filter_map(|config| {
                let visual = self
                    .api
                    .get_config_attrib(self.handle, config, egl::NATIVE_VISUAL_ID)
                    .ok()? as u32;
                visual_depth(screen, visual).map(|_| (config, visual))
            })
            .min_by_key(|&(_, visual)| visual != screen.root_visual)
            .ok_or_else(|| {
                Error::Unsupported("no GLES3 window configuration for the X11 screen".into())
            })
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        if let Some(context) = self.context {
            if self.api.get_current_context() == Some(context) {
                let _ = self.api.make_current(self.handle, None, None, None);
            }
            let _ = self.api.destroy_context(self.handle, context);
        }
        if let Some(surface) = self.surface {
            let _ = self.api.destroy_surface(self.handle, surface);
        }
        let _ = self.api.terminate(self.handle);
    }
}
