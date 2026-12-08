use std::fmt::Display;

use playback_core::{Error, Result};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConfigureWindowAux, ConnectionExt, CreateGCAux, CreateWindowAux, EventMask,
    ImageFormat, ImageOrder, PropMode, VisualClass, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::WINDOW_CLOSED;
use crate::pixels::{Image, Size};

pub(super) struct Window {
    connection: RustConnection,
    id: u32,
    gc: u32,
    protocols: Atom,
    close: Atom,
    visual: Visual,
    size: Option<Size>,
    upload: Vec<u8>,
    closed: bool,
}

impl Window {
    pub fn new(size: Size, title: &str) -> Result<Self> {
        let (connection, screen) =
            x11rb::connect(None).map_err(|error| backend("connect to DISPLAY", error))?;
        let root = connection
            .setup()
            .roots
            .get(screen)
            .ok_or_else(|| Error::Backend("X11 server returned an invalid screen".into()))?;
        let visual = Visual::choose(&connection, screen)?;
        let id = connection
            .generate_id()
            .map_err(|error| backend("allocate window ID", error))?;
        let gc = connection
            .generate_id()
            .map_err(|error| backend("allocate graphics context ID", error))?;
        let attributes = CreateWindowAux::new()
            .background_pixel(root.black_pixel)
            .event_mask(EventMask::EXPOSURE | EventMask::STRUCTURE_NOTIFY);
        connection
            .create_window(
                root.root_depth,
                id,
                root.root,
                0,
                0,
                size.width as u16,
                size.height as u16,
                0,
                WindowClass::INPUT_OUTPUT,
                root.root_visual,
                &attributes,
            )
            .map_err(|error| backend("request window", error))?
            .check()
            .map_err(|error| backend("create window", error))?;
        connection
            .create_gc(gc, id, &CreateGCAux::new().graphics_exposures(0))
            .map_err(|error| backend("request graphics context", error))?
            .check()
            .map_err(|error| backend("create graphics context", error))?;

        let protocols = atom(&connection, b"WM_PROTOCOLS")?;
        let close = atom(&connection, b"WM_DELETE_WINDOW")?;
        let name = atom(&connection, b"_NET_WM_NAME")?;
        let utf8 = atom(&connection, b"UTF8_STRING")?;
        connection
            .change_property32(PropMode::REPLACE, id, protocols, AtomEnum::ATOM, &[close])
            .map_err(|error| backend("request window close protocol", error))?
            .check()
            .map_err(|error| backend("set window close protocol", error))?;
        for (property, encoding) in [
            (name, utf8),
            (AtomEnum::WM_NAME.into(), AtomEnum::STRING.into()),
        ] {
            connection
                .change_property8(PropMode::REPLACE, id, property, encoding, title.as_bytes())
                .map_err(|error| backend("request window title", error))?
                .check()
                .map_err(|error| backend("set window title", error))?;
        }
        connection
            .map_window(id)
            .map_err(|error| backend("request window mapping", error))?
            .check()
            .map_err(|error| backend("map window", error))?;

        Ok(Self {
            connection,
            id,
            gc,
            protocols,
            close,
            visual,
            size: Some(size),
            upload: Vec::new(),
            closed: false,
        })
    }

    pub fn draw(&mut self, image: &Image) -> Result<()> {
        self.check_open()?;
        let Some(size) = self.size else {
            return Ok(());
        };
        let Some(source) = image.size else {
            return self
                .connection
                .clear_area(false, self.id, 0, 0, 0, 0)
                .map_err(|error| backend("request clear", error))?
                .check()
                .map_err(|error| backend("clear window", error));
        };
        let area = size.fit(source);
        let width_bytes = size.width as usize * self.visual.pixel_bytes;
        let row_bytes = width_bytes.div_ceil(self.visual.row_alignment) * self.visual.row_alignment;
        // Leave room for the PutImage header and the BigRequests length word.
        let payload = self
            .connection
            .maximum_request_bytes()
            .saturating_sub(32)
            .min(1024 * 1024);
        let rows_per_request = payload / row_bytes;
        if rows_per_request == 0 {
            return Err(Error::Backend(
                "X11 PutImage request limit is smaller than one image row".into(),
            ));
        }

        let buffer_len = row_bytes * rows_per_request.min(size.height as usize);
        self.upload
            .try_reserve_exact(buffer_len.saturating_sub(self.upload.len()))
            .map_err(|error| backend("allocate image upload buffer", error))?;
        let mut y = 0;
        while y < size.height {
            let count = rows_per_request.min((size.height - y) as usize);
            self.upload.resize(row_bytes * count, 0);
            for (index, row) in self.upload.chunks_exact_mut(row_bytes).enumerate() {
                let row_y = y + index as u32;
                row.fill(0);
                if (area.y..area.y + area.size.height).contains(&row_y) {
                    let source_y = (row_y - area.y) * source.height / area.size.height;
                    let first = area.x as usize * self.visual.pixel_bytes;
                    let end = first + area.size.width as usize * self.visual.pixel_bytes;
                    for (x, pixel) in row[first..end]
                        .chunks_exact_mut(self.visual.pixel_bytes)
                        .enumerate()
                    {
                        let source_x = x as u32 * source.width / area.size.width;
                        let source_pixel =
                            image.pixels[(source_y * source.width + source_x) as usize];
                        self.visual.pack(source_pixel, pixel);
                    }
                }
            }
            self.connection
                .put_image(
                    ImageFormat::Z_PIXMAP,
                    self.id,
                    self.gc,
                    size.width as u16,
                    count as u16,
                    0,
                    y as i16,
                    0,
                    self.visual.depth,
                    &self.upload,
                )
                .map_err(|error| backend("upload pixels", error))?
                .check()
                .map_err(|error| backend("present pixels", error))?;
            y += count as u32;
        }
        Ok(())
    }

    pub fn resize(&mut self, size: Size) -> Result<()> {
        self.check_open()?;
        let options = ConfigureWindowAux::new()
            .width(size.width)
            .height(size.height);
        self.connection
            .configure_window(self.id, &options)
            .map_err(|error| backend("request window resize", error))?
            .check()
            .map_err(|error| backend("resize window", error))?;
        let geometry = self
            .connection
            .get_geometry(self.id)
            .map_err(|error| backend("request window geometry", error))?
            .reply()
            .map_err(|error| backend("query window geometry", error))?;
        self.size = Size::new(u32::from(geometry.width), u32::from(geometry.height)).ok();
        Ok(())
    }

    pub fn pump(&mut self) -> Result<bool> {
        self.check_open()?;
        let mut redraw = false;
        for _ in 0..256 {
            let Some(event) = self
                .connection
                .poll_for_event()
                .map_err(|error| backend("poll events", error))?
            else {
                break;
            };
            match event {
                Event::ConfigureNotify(event) if event.window == self.id => {
                    self.size = Size::new(u32::from(event.width), u32::from(event.height)).ok();
                    redraw = true;
                }
                Event::Expose(event) if event.window == self.id => redraw = true,
                Event::ClientMessage(event)
                    if event.window == self.id
                        && event.type_ == self.protocols
                        && event.format == 32
                        && event.data.as_data32()[0] == self.close =>
                {
                    if let Ok(cookie) = self.connection.unmap_window(self.id) {
                        cookie.ignore_error();
                    }
                    let _ = self.connection.flush();
                    self.closed = true;
                    break;
                }
                Event::DestroyNotify(event) if event.window == self.id => {
                    self.id = 0;
                    self.closed = true;
                    break;
                }
                _ => {}
            }
        }
        self.check_open()?;
        Ok(redraw)
    }

    fn check_open(&self) -> Result<()> {
        if self.closed {
            return Err(Error::InvalidState(WINDOW_CLOSED.into()));
        }
        Ok(())
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        if self.id != 0
            && let Ok(cookie) = self.connection.destroy_window(self.id)
        {
            cookie.ignore_error();
        }
        if let Ok(cookie) = self.connection.free_gc(self.gc) {
            cookie.ignore_error();
        }
        let _ = self.connection.flush();
    }
}

fn atom(connection: &RustConnection, name: &[u8]) -> Result<Atom> {
    let reply = connection
        .intern_atom(false, name)
        .map_err(|error| backend("request window atom", error))?
        .reply()
        .map_err(|error| backend("lookup window atom", error))?;
    Ok(reply.atom)
}

struct Visual {
    depth: u8,
    pixel_bytes: usize,
    row_alignment: usize,
    order: ImageOrder,
    color: [Mask; 3],
}

impl Visual {
    fn choose(connection: &RustConnection, screen: usize) -> Result<Self> {
        let setup = connection.setup();
        let root = &setup.roots[screen];
        let unsupported = || {
            Error::Unsupported(
                "software X11 output requires a TrueColor visual with 16-, 24- or 32-bit pixel storage".into(),
            )
        };
        let visual = root
            .allowed_depths
            .iter()
            .filter(|depth| depth.depth == root.root_depth)
            .flat_map(|depth| &depth.visuals)
            .find(|visual| {
                visual.visual_id == root.root_visual && visual.class == VisualClass::TRUE_COLOR
            })
            .ok_or_else(unsupported)?;
        let format = setup
            .pixmap_formats
            .iter()
            .find(|format| {
                format.depth == root.root_depth
                    && matches!(format.bits_per_pixel, 16 | 24 | 32)
                    && matches!(format.scanline_pad, 8 | 16 | 32)
            })
            .ok_or_else(unsupported)?;
        let [Some(blue), Some(green), Some(red)] = [
            Mask::new(visual.blue_mask, format.bits_per_pixel),
            Mask::new(visual.green_mask, format.bits_per_pixel),
            Mask::new(visual.red_mask, format.bits_per_pixel),
        ] else {
            return Err(unsupported());
        };
        Ok(Self {
            depth: root.root_depth,
            pixel_bytes: usize::from(format.bits_per_pixel / 8),
            row_alignment: usize::from(format.scanline_pad / 8),
            order: setup.image_byte_order,
            color: [blue, green, red],
        })
    }

    fn pack(&self, bgr: [u8; 4], bytes: &mut [u8]) {
        let pixel =
            self.color[0].pack(bgr[0]) | self.color[1].pack(bgr[1]) | self.color[2].pack(bgr[2]);
        if self.order == ImageOrder::MSB_FIRST {
            bytes.copy_from_slice(&pixel.to_be_bytes()[4 - self.pixel_bytes..]);
        } else {
            bytes.copy_from_slice(&pixel.to_le_bytes()[..self.pixel_bytes]);
        }
    }
}

struct Mask {
    shift: u32,
    max: u32,
}

impl Mask {
    fn new(bits: u32, pixel_bits: u8) -> Option<Self> {
        let shift = bits.trailing_zeros();
        let max = bits.checked_shr(shift)?;
        if bits.ilog2() >= u32::from(pixel_bits) || max & max.wrapping_add(1) != 0 {
            return None;
        }
        Some(Self { shift, max })
    }

    fn pack(&self, value: u8) -> u32 {
        let scaled = if self.max == 255 {
            u32::from(value)
        } else {
            ((u64::from(value) * u64::from(self.max) + 127) / 255) as u32
        };
        scaled << self.shift
    }
}

fn backend(operation: &str, error: impl Display) -> Error {
    Error::Backend(format!("X11 {operation}: {error}"))
}
