//! ABI metadata for the requests we use from version 1 of stable xdg-shell.
//! See the attribution and protocol source in the adapter README.

use crate::backend;
use libloading::Library;
use playback_core::Result;
use std::{ffi::CStr, ptr};
use wayland_sys::common::{wl_interface, wl_message};

pub(super) struct Core {
    pub callback: *const wl_interface,
    pub registry: *const wl_interface,
    pub compositor: *const wl_interface,
    pub surface: *const wl_interface,
    _library: Library,
}

impl Core {
    pub fn load() -> Result<Self> {
        // SAFETY: Load the system Wayland library for known ABI symbols.
        let library = unsafe { Library::new("libwayland-client.so.0") }
            .map_err(|error| backend("load Wayland interface metadata", error))?;
        let symbol = |name| {
            // SAFETY: These names identify exported libwayland data objects of
            // type wl_interface. The library remains owned by the window.
            unsafe { library.get::<*const wl_interface>(name) }
                .map(|symbol| *symbol)
                .map_err(|error| backend("find Wayland interface metadata", error))
        };
        Ok(Self {
            callback: symbol(b"wl_callback_interface\0")?,
            registry: symbol(b"wl_registry_interface\0")?,
            compositor: symbol(b"wl_compositor_interface\0")?,
            surface: symbol(b"wl_surface_interface\0")?,
            _library: library,
        })
    }
}

pub(super) struct Shell {
    pub wm_base: Box<Interface>,
    pub surface: Box<Interface>,
    pub toplevel: Box<Interface>,
}

impl Shell {
    pub fn new(core: &Core) -> Self {
        let null = ptr::null();
        let toplevel = Interface::new(
            c"xdg_toplevel",
            &[
                (c"destroy", c"", &[]),
                (c"set_parent", c"?o", &[null]),
                (c"set_title", c"s", &[null]),
                (c"set_app_id", c"s", &[null]),
            ],
            &[
                (c"configure", c"iia", &[null, null, null]),
                (c"close", c"", &[]),
            ],
        );
        let surface = Interface::new(
            c"xdg_surface",
            &[
                (c"destroy", c"", &[]),
                (c"get_toplevel", c"n", &[&toplevel.raw]),
                (c"get_popup", c"n?oo", &[null, null, null]),
                (c"set_window_geometry", c"iiii", &[null; 4]),
                (c"ack_configure", c"u", &[null]),
            ],
            &[(c"configure", c"u", &[null])],
        );
        let wm_base = Interface::new(
            c"xdg_wm_base",
            &[
                (c"destroy", c"", &[]),
                (c"create_positioner", c"n", &[null]),
                (c"get_xdg_surface", c"no", &[&surface.raw, core.surface]),
                (c"pong", c"u", &[null]),
            ],
            &[(c"ping", c"u", &[null])],
        );
        Self {
            wm_base,
            surface,
            toplevel,
        }
    }
}

pub(super) struct Interface {
    pub raw: wl_interface,
    _requests: Box<[wl_message]>,
    _events: Box<[wl_message]>,
    _args: Vec<Box<[*const wl_interface]>>,
}

type Declaration<'a> = (&'static CStr, &'static CStr, &'a [*const wl_interface]);

impl Interface {
    fn new(
        name: &'static CStr,
        requests: &[Declaration<'_>],
        events: &[Declaration<'_>],
    ) -> Box<Self> {
        let mut args = Vec::new();
        let mut encode = |declarations: &[Declaration<'_>]| {
            declarations
                .iter()
                .map(|(name, signature, types)| {
                    let types = Box::<[*const wl_interface]>::from(*types);
                    let message = wl_message {
                        name: name.as_ptr(),
                        signature: signature.as_ptr(),
                        types: types.as_ptr(),
                    };
                    args.push(types);
                    message
                })
                .collect::<Box<[_]>>()
        };
        let requests = encode(requests);
        let events = encode(events);
        Box::new(Self {
            raw: wl_interface {
                name: name.as_ptr(),
                version: 1,
                request_count: requests.len() as i32,
                requests: requests.as_ptr(),
                event_count: events.len() as i32,
                events: events.as_ptr(),
            },
            _requests: requests,
            _events: events,
            _args: args,
        })
    }
}
