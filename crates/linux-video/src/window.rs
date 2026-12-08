use crate::backend;
use playback_core::{Error, Result};
use std::ffi::c_void;
use x11rb::{
    COPY_FROM_PARENT,
    connection::Connection,
    protocol::{
        Event,
        xproto::{
            Atom, AtomEnum, ConfigureWindowAux, ConnectionExt, CreateWindowAux, EventMask,
            PropMode, WindowClass,
        },
    },
    wrapper::ConnectionExt as _,
    xcb_ffi::{XCBConnection, load_libxcb},
};

pub(crate) struct Window {
    connection: XCBConnection,
    id: u32,
    protocols: Atom,
    delete_window: Atom,
}

pub(crate) struct Events {
    pub changed: bool,
    pub redraw: bool,
}

impl Window {
    pub fn new(size: (u32, u32), title: &str) -> Result<Self> {
        let (width, height) = dimensions(size)?;
        load_libxcb().map_err(|error| backend("load libxcb", error))?;
        let (connection, screen) = XCBConnection::connect(None)
            .map_err(|error| backend("connect to X11 DISPLAY", error))?;
        let screen =
            connection.setup().roots.get(screen).ok_or_else(|| {
                Error::Backend("X11 connection returned an invalid screen".into())
            })?;
        let id = connection
            .generate_id()
            .map_err(|error| backend("allocate X11 window ID", error))?;
        let options = CreateWindowAux::new()
            .background_pixel(screen.black_pixel)
            .event_mask(EventMask::EXPOSURE | EventMask::STRUCTURE_NOTIFY);
        connection
            .create_window(
                COPY_FROM_PARENT as u8,
                id,
                screen.root,
                0,
                0,
                width,
                height,
                0,
                WindowClass::INPUT_OUTPUT,
                COPY_FROM_PARENT,
                &options,
            )
            .map_err(|error| backend("request X11 window", error))?
            .check()
            .map_err(|error| backend("create X11 window", error))?;
        let protocols = atom(&connection, b"WM_PROTOCOLS")?;
        let delete_window = atom(&connection, b"WM_DELETE_WINDOW")?;
        let net_wm_name = atom(&connection, b"_NET_WM_NAME")?;
        let utf8_string = atom(&connection, b"UTF8_STRING")?;
        connection
            .change_property32(
                PropMode::REPLACE,
                id,
                protocols,
                AtomEnum::ATOM,
                &[delete_window],
            )
            .map_err(|error| backend("request X11 close protocol", error))?
            .check()
            .map_err(|error| backend("set X11 close protocol", error))?;
        connection
            .change_property8(
                PropMode::REPLACE,
                id,
                net_wm_name,
                utf8_string,
                title.as_bytes(),
            )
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
            delete_window,
        })
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn connection(&self) -> *mut c_void {
        self.connection.get_raw_xcb_connection()
    }

    pub fn size(&self) -> Result<(u32, u32)> {
        let info = self
            .connection
            .get_geometry(self.id)
            .map_err(|error| backend("request X11 window geometry", error))?
            .reply()
            .map_err(|error| backend("read X11 window geometry", error))?;
        Ok((u32::from(info.width), u32::from(info.height)))
    }

    pub fn resize(&self, size: (u32, u32)) -> Result<()> {
        let (width, height) = dimensions(size)?;
        let options = ConfigureWindowAux::new()
            .width(u32::from(width))
            .height(u32::from(height));
        self.connection
            .configure_window(self.id, &options)
            .map_err(|error| backend("request X11 window resize", error))?
            .check()
            .map_err(|error| backend("resize X11 window", error))
    }

    pub fn poll(&self) -> Result<Events> {
        let mut events = Events {
            changed: false,
            redraw: false,
        };
        while let Some(event) = self
            .connection
            .poll_for_event()
            .map_err(|error| backend("poll X11 events", error))?
        {
            match event {
                Event::ConfigureNotify(event) if event.window == self.id => {
                    events.changed = true;
                    events.redraw = true;
                }
                Event::Expose(event) if event.window == self.id => events.redraw = true,
                Event::ClientMessage(event)
                    if event.window == self.id
                        && event.type_ == self.protocols
                        && event.format == 32
                        && event.data.as_data32()[0] == self.delete_window =>
                {
                    return Err(Error::Backend("X11 playback window was closed".into()));
                }
                Event::DestroyNotify(event) if event.window == self.id => {
                    return Err(Error::Backend("X11 playback window was destroyed".into()));
                }
                _ => {}
            }
        }
        Ok(events)
    }
}

fn dimensions((width, height): (u32, u32)) -> Result<(u16, u16)> {
    match (u16::try_from(width), u16::try_from(height)) {
        (Ok(width), Ok(height)) if width > 0 && height > 0 => Ok((width, height)),
        _ => Err(Error::InvalidData(
            "X11 window dimensions must be in 1..=65535".into(),
        )),
    }
}

fn atom(connection: &XCBConnection, name: &[u8]) -> Result<Atom> {
    let reply = connection
        .intern_atom(false, name)
        .map_err(|error| backend("request X11 atom", error))?
        .reply()
        .map_err(|error| backend("resolve X11 atom", error))?;
    Ok(reply.atom)
}
