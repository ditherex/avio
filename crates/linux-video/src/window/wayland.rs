mod native;
mod protocol;

use super::Events;
use crate::backend;
use native::{Display, Proxy, Queue};
use playback_core::{Error, Result};
use rustix::event::Timespec;
use std::{
    env,
    ffi::{CStr, CString, OsString, c_void},
    os::unix::net::UnixStream,
    path::PathBuf,
    ptr,
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant},
};
use wayland_sys::{
    client::{WaylandClient, wl_display, wl_proxy},
    common::{wl_argument, wl_interface, wl_message},
};

const CONFIGURE_TIMEOUT: Duration = Duration::from_secs(3);
const CONFIGURE_POLL: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 50_000_000,
};
const NONBLOCK: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 0,
};

pub(crate) struct Window {
    // All proxies must be destroyed before the queue, display, and metadata.
    _toplevel: Proxy,
    _role: Proxy,
    surface: Proxy,
    _shell: Proxy,
    _compositor: Proxy,
    _registry: Proxy,
    queue: Queue,
    display: Display,
    _protocol: protocol::Shell,
    _core: protocol::Core,
    callbacks: Box<Callbacks>,
}

impl Window {
    pub fn new(size: (u32, u32), title: &str, display_name: OsString) -> Result<Self> {
        validate_dimensions(size)?;
        let core = protocol::Core::load()?;
        let protocol = protocol::Shell::new(&core);
        let display = Display::new(socket(display_name)?)?;
        let queue = Queue::new(&display)?;
        let callbacks = Box::new(Callbacks {
            api: display.api,
            state: Mutex::new(State {
                size,
                ..Default::default()
            }),
        });
        let context = ptr::from_ref(callbacks.as_ref()).cast();
        // SAFETY: wl_display.get_registry (opcode 1) takes a new_id slot
        // and creates a wl_registry on the same display.
        let registry = unsafe {
            Proxy::create(
                &queue,
                display.raw.as_ptr().cast(),
                1,
                &mut [new_id()],
                core.registry,
            )?
        };
        // SAFETY: Each dispatcher matches its proxy and the stable callback
        // allocation outlives each proxy, also on construction errors.
        unsafe { registry.listen(registry_event, context)? };
        {
            // SAFETY: wl_display.sync (opcode 0) takes a new_id slot
            // and creates a wl_callback on this display's private queue.
            let sync = unsafe {
                Proxy::create(
                    &queue,
                    display.raw.as_ptr().cast(),
                    0,
                    &mut [new_id()],
                    core.callback,
                )?
            };
            // SAFETY: This dispatcher matches wl_callback.done, and the
            // callback state outlives this proxy.
            unsafe { sync.listen(registry_ready, context)? };
            wait_for(
                &queue,
                &display,
                &callbacks,
                |state| state.registry_ready,
                "announce globals",
            )?;
        }
        let (compositor_name, shell_name) = {
            let state = callbacks.state();
            (
                state.compositor.ok_or_else(|| {
                    Error::Unsupported("Wayland compositor global is absent".into())
                })?,
                state.shell.ok_or_else(|| {
                    Error::Unsupported("Wayland xdg-shell global is absent".into())
                })?,
            )
        };
        let compositor = bind(
            &queue,
            &registry,
            compositor_name,
            c"wl_compositor",
            core.compositor,
        )?;
        let shell = bind(
            &queue,
            &registry,
            shell_name,
            c"xdg_wm_base",
            &protocol.wm_base.raw,
        )?;
        // SAFETY: These constructors are wl_compositor.create_surface,
        // xdg_wm_base.get_xdg_surface, and xdg_surface.get_toplevel. Each
        // receives the correct new_id slot and live wl_surface where required.
        let (surface, role, toplevel) = unsafe {
            let surface = Proxy::create(
                &queue,
                compositor.raw.as_ptr(),
                0,
                &mut [new_id()],
                core.surface,
            )?;
            let role = Proxy::create(
                &queue,
                shell.raw.as_ptr(),
                2,
                &mut [
                    new_id(),
                    wl_argument {
                        o: surface.raw.as_ptr().cast(),
                    },
                ],
                &protocol.surface.raw,
            )?;
            let toplevel = Proxy::create(
                &queue,
                role.raw.as_ptr(),
                1,
                &mut [new_id()],
                &protocol.toplevel.raw,
            )?;
            (surface, role, toplevel)
        };
        let title =
            CString::new(title).map_err(|error| backend("encode Wayland window title", error))?;
        // SAFETY: Each callback is paired with the corresponding proxy type.
        // Set title (2) and app ID (3) take C strings. wl_surface.commit (6)
        // has no args and requests the first xdg configure before any buffer.
        unsafe {
            shell.listen(shell_event, context)?;
            role.listen(surface_event, context)?;
            toplevel.listen(toplevel_event, context)?;
            let marshal = &display.api.wl_proxy_marshal_array;
            marshal(
                toplevel.raw.as_ptr(),
                2,
                &mut wl_argument { s: title.as_ptr() },
            );
            marshal(
                toplevel.raw.as_ptr(),
                3,
                &mut wl_argument {
                    s: c"playback".as_ptr(),
                },
            );
            marshal(surface.raw.as_ptr(), 6, ptr::null_mut());
        }
        let window = Self {
            _toplevel: toplevel,
            _role: role,
            surface,
            _shell: shell,
            _compositor: compositor,
            _registry: registry,
            queue,
            display,
            _protocol: protocol,
            _core: core,
            callbacks,
        };
        wait_for(
            &window.queue,
            &window.display,
            &window.callbacks,
            |state| state.configured,
            "configure the window",
        )?;
        Ok(window)
    }

    pub fn display(&self) -> *mut wl_display {
        self.display.raw.as_ptr()
    }

    pub fn surface(&self) -> *mut wl_proxy {
        self.surface.raw.as_ptr()
    }

    pub fn size(&self) -> (u32, u32) {
        self.callbacks.state().size
    }

    pub fn resize(&self, size: (u32, u32)) -> Result<()> {
        validate_dimensions(size)?;
        self.callbacks.state().size = size;
        Ok(())
    }

    pub fn poll(&self) -> Result<Events> {
        self.queue.dispatch(&self.display, &NONBLOCK)?;
        let mut state = self.callbacks.state();
        if state.closed {
            return Err(Error::Backend("Wayland playback window was closed".into()));
        }
        let changed = std::mem::take(&mut state.changed);
        Ok(Events {
            changed,
            redraw: changed,
        })
    }
}

fn wait_for(
    queue: &Queue,
    display: &Display,
    callbacks: &Callbacks,
    ready: impl Fn(&State) -> bool,
    operation: &str,
) -> Result<()> {
    let started = Instant::now();
    loop {
        {
            let state = callbacks.state();
            if state.closed {
                return Err(Error::Backend("Wayland playback window was closed".into()));
            }
            if ready(&state) {
                return Ok(());
            }
        }
        if started.elapsed() >= CONFIGURE_TIMEOUT {
            return Err(Error::Backend(format!(
                "Wayland compositor did not {operation}"
            )));
        }
        queue.dispatch(display, &CONFIGURE_POLL)?;
    }
}

fn socket(display_name: OsString) -> Result<UnixStream> {
    let name = PathBuf::from(display_name);
    let path = if name.is_absolute() {
        name
    } else {
        env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| Error::Backend("Wayland requires an absolute XDG_RUNTIME_DIR".into()))?
            .join(name)
    };
    UnixStream::connect(path).map_err(|error| backend("connect to Wayland display socket", error))
}

fn validate_dimensions((width, height): (u32, u32)) -> Result<()> {
    if width == 0 || height == 0 || width > i32::MAX as u32 || height > i32::MAX as u32 {
        return Err(Error::InvalidData(
            "invalid Wayland window dimensions".into(),
        ));
    }
    Ok(())
}

fn bind(
    queue: &Queue,
    registry: &Proxy,
    name: u32,
    interface_name: &CStr,
    interface: *const wl_interface,
) -> Result<Proxy> {
    let mut args = [
        wl_argument { u: name },
        wl_argument {
            s: interface_name.as_ptr(),
        },
        wl_argument { u: 1 },
        new_id(),
    ];
    // SAFETY: A global with this name and interface was announced by the
    // registry. Bind (opcode 0) receives the version-one bind signature.
    unsafe { Proxy::create(queue, registry.raw.as_ptr(), 0, &mut args, interface) }
}

fn new_id() -> wl_argument {
    wl_argument { n: 0 }
}

#[derive(Default)]
struct State {
    registry_ready: bool,
    compositor: Option<u32>,
    shell: Option<u32>,
    size: (u32, u32),
    proposed: (u32, u32),
    configured: bool,
    changed: bool,
    closed: bool,
}

struct Callbacks {
    api: &'static WaylandClient,
    state: Mutex<State>,
}

impl Callbacks {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

unsafe extern "C" fn registry_ready(
    context: *const c_void,
    _: *mut c_void,
    opcode: u32,
    _: *const wl_message,
    _: *const wl_argument,
) -> i32 {
    if opcode == 0 {
        // SAFETY: wl_callback.done uses our live callback state and marks the
        // reply to the sync request that followed wl_display.get_registry.
        unsafe { &*context.cast::<Callbacks>() }
            .state()
            .registry_ready = true;
    }
    0
}

unsafe extern "C" fn registry_event(
    context: *const c_void,
    _: *mut c_void,
    opcode: u32,
    _: *const wl_message,
    args: *const wl_argument,
) -> i32 {
    if opcode == 0 {
        // SAFETY: wl_registry.global is (uint, string, uint). libwayland
        // supplies a valid context and decoded arguments for this callback.
        let (callbacks, name, interface, version) = unsafe {
            (
                &*context.cast::<Callbacks>(),
                (*args).u,
                CStr::from_ptr((*args.add(1)).s),
                (*args.add(2)).u,
            )
        };
        if version >= 1 {
            let mut state = callbacks.state();
            match interface.to_bytes() {
                b"wl_compositor" => state.compositor = Some(name),
                b"xdg_wm_base" => state.shell = Some(name),
                _ => {}
            }
        }
    } else if opcode == 1 {
        // SAFETY: wl_registry.global_remove carries one uint global name.
        let (callbacks, name) = unsafe { (&*context.cast::<Callbacks>(), (*args).u) };
        let mut state = callbacks.state();
        if state.compositor == Some(name) {
            state.compositor = None;
        }
        if state.shell == Some(name) {
            state.shell = None;
        }
    }
    0
}

unsafe extern "C" fn shell_event(
    context: *const c_void,
    proxy: *mut c_void,
    opcode: u32,
    _: *const wl_message,
    args: *const wl_argument,
) -> i32 {
    if opcode == 0 {
        // SAFETY: xdg_wm_base.ping carries one uint serial. Pong (request 3)
        // echoes that serial on the same live proxy.
        unsafe {
            let callbacks = &*context.cast::<Callbacks>();
            (callbacks.api.wl_proxy_marshal_array)(
                proxy.cast(),
                3,
                &mut wl_argument { u: (*args).u },
            );
        }
    }
    0
}

unsafe extern "C" fn surface_event(
    context: *const c_void,
    proxy: *mut c_void,
    opcode: u32,
    _: *const wl_message,
    args: *const wl_argument,
) -> i32 {
    if opcode == 0 {
        // SAFETY: xdg_surface.configure carries one uint serial. Ack (request
        // 4) uses that serial on the same live proxy.
        let callbacks = unsafe {
            let callbacks = &*context.cast::<Callbacks>();
            (callbacks.api.wl_proxy_marshal_array)(
                proxy.cast(),
                4,
                &mut wl_argument { u: (*args).u },
            );
            callbacks
        };
        let mut state = callbacks.state();
        let size = (
            if state.proposed.0 == 0 {
                state.size.0
            } else {
                state.proposed.0
            },
            if state.proposed.1 == 0 {
                state.size.1
            } else {
                state.proposed.1
            },
        );
        state.changed |= state.size != size;
        state.size = size;
        state.configured = true;
        state.proposed = (0, 0);
    }
    0
}

unsafe extern "C" fn toplevel_event(
    context: *const c_void,
    _: *mut c_void,
    opcode: u32,
    _: *const wl_message,
    args: *const wl_argument,
) -> i32 {
    // SAFETY: The installed callback context retains the pinned allocation
    // until this proxy and its dispatcher are destroyed.
    let mut state = unsafe { &*context.cast::<Callbacks>() }.state();
    match opcode {
        0 => {
            // SAFETY: xdg_toplevel.configure carries two signed dimensions
            // followed by a state array. We read only the dimensions.
            let (width, height) = unsafe { ((*args).i, (*args.add(1)).i) };
            state.proposed = (width.max(0) as u32, height.max(0) as u32);
        }
        1 => state.closed = true,
        _ => {}
    }
    0
}
