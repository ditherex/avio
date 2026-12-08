//! Owned libwayland handles and nonblocking dispatch for the private event queue.

use crate::backend;
use playback_core::{Error, Result};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::{
    ffi::c_void,
    io,
    os::{
        fd::{BorrowedFd, IntoRawFd},
        unix::net::UnixStream,
    },
    ptr::{self, NonNull},
};
use wayland_sys::{
    client::{self, WaylandClient, wl_display, wl_event_queue, wl_proxy},
    common::{wl_argument, wl_dispatcher_func_t, wl_interface},
};

pub(super) struct Display {
    pub api: &'static WaylandClient,
    pub raw: NonNull<wl_display>,
}

impl Display {
    pub fn new(socket: UnixStream) -> Result<Self> {
        let api = client::wayland_client_option()
            .ok_or_else(|| Error::Backend("could not load libwayland-client".into()))?;
        // SAFETY: The socket is a fresh owned connection. libwayland takes
        // ownership of the FD, including when display initialization fails.
        let raw = unsafe { (api.wl_display_connect_to_fd)(socket.into_raw_fd()) };
        let raw = NonNull::new(raw).ok_or_else(|| failure("connect to Wayland compositor"))?;
        Ok(Self { api, raw })
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        // SAFETY: The presenter, proxies and event queue have already dropped.
        unsafe { (self.api.wl_display_disconnect)(self.raw.as_ptr()) };
    }
}

pub(super) struct Queue {
    api: &'static WaylandClient,
    raw: NonNull<wl_event_queue>,
}

impl Queue {
    pub fn new(display: &Display) -> Result<Self> {
        // SAFETY: The display is live and declared after this queue in the window.
        let raw = unsafe { (display.api.wl_display_create_queue)(display.raw.as_ptr()) };
        let raw = NonNull::new(raw).ok_or_else(|| failure("create Wayland event queue"))?;
        Ok(Self {
            api: display.api,
            raw,
        })
    }

    pub fn dispatch(&self, display: &Display, timeout: &Timespec) -> Result<()> {
        self.dispatch_pending(display)?;
        let raw = display.raw.as_ptr();
        // SAFETY: The display and private queue are live. A successful call is
        // balanced by read_events or cancel_read on every path below.
        if unsafe { (self.api.wl_display_prepare_read_queue)(raw, self.raw.as_ptr()) } != 0 {
            return self.dispatch_pending(display);
        }
        let mut guard = ReadGuard {
            display,
            prepared: true,
        };
        let needs_write = !flush(display)?;
        // SAFETY: The display remains live for the complete poll and owns this FD.
        let fd = unsafe {
            let fd = (self.api.wl_display_get_fd)(raw);
            if fd < 0 {
                return Err(failure("get Wayland display socket"));
            }
            BorrowedFd::borrow_raw(fd)
        };
        let mut flags = PollFlags::IN;
        if needs_write {
            flags |= PollFlags::OUT;
        }
        let mut fds = [PollFd::new(&fd, flags)];
        match poll(&mut fds, Some(timeout)) {
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => return Ok(()),
            Err(error) => return Err(backend("poll Wayland display socket", error)),
        }
        let ready = fds[0].revents();
        if ready.intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR) {
            guard.read()?;
        }
        drop(guard);
        if needs_write && ready.contains(PollFlags::OUT) {
            flush(display)?;
        }
        self.dispatch_pending(display)
    }

    fn dispatch_pending(&self, display: &Display) -> Result<()> {
        // SAFETY: The queue and callbacks belong to this live display.
        let status = unsafe {
            (self.api.wl_display_dispatch_queue_pending)(display.raw.as_ptr(), self.raw.as_ptr())
        };
        if status < 0 {
            return Err(failure("dispatch Wayland window events"));
        }
        Ok(())
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        // SAFETY: All our proxies have dropped and the display is still live.
        unsafe { (self.api.wl_event_queue_destroy)(self.raw.as_ptr()) };
    }
}

struct ReadGuard<'a> {
    display: &'a Display,
    prepared: bool,
}

impl ReadGuard<'_> {
    fn read(&mut self) -> Result<()> {
        self.prepared = false;
        // SAFETY: The caller successfully prepared to read and only calls this
        // method once, after polling a readable or disconnected socket.
        let status =
            unsafe { (self.display.api.wl_display_read_events)(self.display.raw.as_ptr()) };
        if status < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::WouldBlock {
                return Err(backend("read Wayland window events", error));
            }
        }
        Ok(())
    }
}

impl Drop for ReadGuard<'_> {
    fn drop(&mut self) {
        if self.prepared {
            // SAFETY: This guard owns exactly one unconsumed successful prepare.
            unsafe { (self.display.api.wl_display_cancel_read)(self.display.raw.as_ptr()) };
        }
    }
}

pub(super) struct Proxy {
    api: &'static WaylandClient,
    pub raw: NonNull<wl_proxy>,
}

impl Proxy {
    /// The sender, wire opcode, and arguments must match the given constructor
    /// signature and belong to the same live display as the queue.
    pub unsafe fn create(
        queue: &Queue,
        sender: *mut wl_proxy,
        opcode: u32,
        args: &mut [wl_argument],
        interface: *const wl_interface,
    ) -> Result<Self> {
        // SAFETY: The caller supplies correctly typed protocol data. All of
        // our clients bind version one of the window management protocols.
        let raw = unsafe {
            (queue.api.wl_proxy_marshal_array_constructor_versioned)(
                sender,
                opcode,
                args.as_mut_ptr(),
                interface,
                1,
            )
        };
        let raw = NonNull::new(raw).ok_or_else(|| failure("create Wayland protocol object"))?;
        // SAFETY: This fresh proxy belongs to the same live display as the queue.
        unsafe { (queue.api.wl_proxy_set_queue)(raw.as_ptr(), queue.raw.as_ptr()) };
        Ok(Self {
            api: queue.api,
            raw,
        })
    }

    /// The callback must decode only this proxy's event signatures, and its
    /// context must remain valid until the proxy is destroyed.
    pub unsafe fn listen(
        &self,
        callback: wl_dispatcher_func_t,
        context: *const c_void,
    ) -> Result<()> {
        // SAFETY: The caller guarantees the callback and user context.
        let status = unsafe {
            (self.api.wl_proxy_add_dispatcher)(
                self.raw.as_ptr(),
                callback,
                context,
                ptr::null_mut(),
            )
        };
        if status < 0 {
            return Err(failure("install Wayland event dispatcher"));
        }
        Ok(())
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        // SAFETY: We own this unique proxy, and the queue and display are live.
        // The compositor destroys server-side objects on connection shutdown.
        unsafe { (self.api.wl_proxy_destroy)(self.raw.as_ptr()) };
    }
}

fn flush(display: &Display) -> Result<bool> {
    // SAFETY: This display is live; flushing does not dispatch callbacks.
    let status = unsafe { (display.api.wl_display_flush)(display.raw.as_ptr()) };
    if status >= 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::WouldBlock {
        return Ok(false);
    }
    Err(backend("flush Wayland window requests", error))
}

fn failure(operation: &str) -> Error {
    backend(operation, io::Error::last_os_error())
}
