use std::rc::Rc;

use playback_core::{Error, Result};
use x11rb::connection::Connection;
use x11rb::protocol::{
    Event,
    xproto::{
        Atom, AtomEnum, ColormapAlloc, ConfigureWindowAux, ConnectionExt, CreateWindowAux,
        EventMask, PropMode, Screen, WindowClass,
    },
};
use x11rb::wrapper::ConnectionExt as _;
use x11rb::xcb_ffi::XCBConnection;

use crate::backend;

pub(super) struct Window {
    connection: Rc<XCBConnection>,
    id: u32,
    protocols: Atom,
    close: Atom,
    pub(super) visible: bool,
}

impl Window {
    pub(super) fn new(
        connection: Rc<XCBConnection>,
        screen: usize,
        visual: u32,
        width: u32,
        height: u32,
        title: &str,
    ) -> Result<Self> {
        let (width, height) = dimensions(width, height)?;
        let screen = &connection.setup().roots[screen];
        let depth = visual_depth(screen, visual)
            .ok_or_else(|| Error::Backend("EGL visual is absent from the X11 screen".into()))?;
        let colormap = connection
            .generate_id()
            .map_err(|error| backend("allocate X11 colormap ID", error))?;
        connection
            .create_colormap(ColormapAlloc::NONE, colormap, screen.root, visual)
            .map_err(|error| backend("request X11 colormap", error))?
            .check()
            .map_err(|error| backend("create X11 colormap", error))?;
        let id = connection
            .generate_id()
            .map_err(|error| backend("allocate X11 window ID", error))?;
        connection
            .create_window(
                depth,
                id,
                screen.root,
                0,
                0,
                width,
                height,
                0,
                WindowClass::INPUT_OUTPUT,
                visual,
                &CreateWindowAux::new()
                    .background_pixel(0)
                    .border_pixel(0)
                    .colormap(colormap)
                    .event_mask(EventMask::EXPOSURE | EventMask::STRUCTURE_NOTIFY),
            )
            .map_err(|error| backend("request X11 window", error))?
            .check()
            .map_err(|error| backend("create X11 window", error))?;
        let protocols = atom(&connection, b"WM_PROTOCOLS")?;
        let close = atom(&connection, b"WM_DELETE_WINDOW")?;
        let net_wm_name = atom(&connection, b"_NET_WM_NAME")?;
        let utf8 = atom(&connection, b"UTF8_STRING")?;
        connection
            .change_property32(PropMode::REPLACE, id, protocols, AtomEnum::ATOM, &[close])
            .map_err(|error| backend("request X11 close protocol", error))?
            .check()
            .map_err(|error| backend("set X11 close protocol", error))?;
        connection
            .change_property8(PropMode::REPLACE, id, net_wm_name, utf8, title.as_bytes())
            .map_err(|error| backend("request X11 window title", error))?
            .check()
            .map_err(|error| backend("set X11 window title", error))?;
        connection
            .change_property8(
                PropMode::REPLACE,
                id,
                AtomEnum::WM_NAME,
                AtomEnum::STRING,
                title.as_bytes(),
            )
            .map_err(|error| backend("request legacy X11 window title", error))?
            .check()
            .map_err(|error| backend("set legacy X11 window title", error))?;
        connection
            .map_window(id)
            .map_err(|error| backend("request X11 window mapping", error))?
            .check()
            .map_err(|error| backend("map X11 window", error))?;
        Ok(Self {
            connection,
            id,
            protocols,
            close,
            visible: true,
        })
    }

    pub(super) fn id(&self) -> u32 {
        self.id
    }

    pub(super) fn resize(&self, width: u32, height: u32) -> Result<()> {
        let (width, height) = dimensions(width, height)?;
        self.connection
            .configure_window(
                self.id,
                &ConfigureWindowAux::new()
                    .width(u32::from(width))
                    .height(u32::from(height)),
            )
            .map_err(|error| backend("request X11 window resize", error))?
            .check()
            .map_err(|error| backend("resize the X11 window", error))
    }

    pub(super) fn pump(&mut self) -> Result<bool> {
        let mut redraw = false;
        for _ in 0..64 {
            let Some(event) = self
                .connection
                .poll_for_event()
                .map_err(|error| backend("poll X11 events", error))?
            else {
                break;
            };
            match event {
                Event::ConfigureNotify(event) if event.window == self.id => redraw = true,
                Event::Expose(event) if event.window == self.id => redraw = true,
                Event::MapNotify(event) if event.window == self.id => {
                    self.visible = true;
                    redraw = true;
                }
                Event::UnmapNotify(event) if event.window == self.id => self.visible = false,
                Event::ClientMessage(event)
                    if event.window == self.id
                        && event.type_ == self.protocols
                        && event.format == 32
                        && event.data.as_data32()[0] == self.close =>
                {
                    return Err(Error::InvalidState("video window was closed".into()));
                }
                Event::DestroyNotify(event) if event.window == self.id => {
                    return Err(Error::InvalidState("video window was closed".into()));
                }
                _ => {}
            }
        }
        Ok(redraw)
    }
}

pub(super) fn visual_depth(screen: &Screen, visual: u32) -> Option<u8> {
    screen
        .allowed_depths
        .iter()
        .find(|depth| depth.visuals.iter().any(|entry| entry.visual_id == visual))
        .map(|depth| depth.depth)
}

fn atom(connection: &XCBConnection, name: &[u8]) -> Result<Atom> {
    connection
        .intern_atom(false, name)
        .map_err(|error| backend("request X11 atom", error))?
        .reply()
        .map(|reply| reply.atom)
        .map_err(|error| backend("resolve X11 atom", error))
}

fn dimensions(width: u32, height: u32) -> Result<(u16, u16)> {
    match (u16::try_from(width), u16::try_from(height)) {
        (Ok(width), Ok(height)) if width > 0 && height > 0 => Ok((width, height)),
        _ => Err(Error::InvalidData(
            "X11 window dimensions must be in 1..=65535".into(),
        )),
    }
}
