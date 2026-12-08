//! PipeWire client ABI used by the playback stream.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::{self, size_of};
use std::ptr::{self, NonNull};
use std::sync::OnceLock;

use playback_core::{AudioFormat, Error, Result};

pub struct ThreadLoop {
    _private: [u8; 0],
}

pub struct Loop {
    _private: [u8; 0],
}

pub struct Stream {
    _private: [u8; 0],
}

pub struct Properties {
    _private: [u8; 0],
}

const OUTPUT: c_int = 1;
const AUTOCONNECT: u32 = 1 << 0;
const INACTIVE: u32 = 1 << 1;
const MAP_BUFFERS: u32 = 1 << 2;
pub const UNCONNECTED: c_int = 0;
pub const PAUSED: c_int = 2;
pub const STREAMING: c_int = 3;

#[repr(C)]
pub struct StreamBuffer {
    pub buffer: *mut Buffer,
    user_data: *mut c_void,
    pub size: u64,
    pub requested: u64,
}

#[repr(C)]
pub struct Buffer {
    n_metas: u32,
    pub n_datas: u32,
    metas: *mut c_void,
    pub datas: *mut Data,
}

#[repr(C)]
pub struct Data {
    memory_type: u32,
    flags: u32,
    fd: i64,
    map_offset: u32,
    pub max_size: u32,
    pub data: *mut u8,
    pub chunk: *mut Chunk,
}

#[repr(C)]
pub struct Chunk {
    pub offset: u32,
    pub size: u32,
    pub stride: i32,
    pub flags: i32,
}

#[derive(Default)]
#[repr(C)]
pub struct Time {
    pub now: i64,
    pub rate_num: u32,
    pub rate_denom: u32,
    ticks: u64,
    pub delay: i64,
    pub queued: u64,
    pub buffered: u64,
    queued_buffers: u32,
    available_buffers: u32,
}

type UnusedCallback = Option<unsafe extern "C" fn()>;
type StateCallback = unsafe extern "C" fn(*mut c_void, c_int, c_int, *const c_char);
type ProcessCallback = unsafe extern "C" fn(*mut c_void);

#[repr(C)]
pub struct Events {
    version: u32,
    destroy: UnusedCallback,
    state_changed: Option<StateCallback>,
    control_info: UnusedCallback,
    io_changed: UnusedCallback,
    param_changed: UnusedCallback,
    add_buffer: UnusedCallback,
    remove_buffer: UnusedCallback,
    process: Option<ProcessCallback>,
    drained: UnusedCallback,
    command: UnusedCallback,
    trigger_done: UnusedCallback,
}

impl Events {
    pub const fn new(state_changed: StateCallback, process: ProcessCallback) -> Self {
        Self {
            version: 2,
            destroy: None,
            state_changed: Some(state_changed),
            control_info: None,
            io_changed: None,
            param_changed: None,
            add_buffer: None,
            remove_buffer: None,
            process: Some(process),
            drained: None,
            command: None,
            trigger_done: None,
        }
    }
}

#[repr(C)]
struct DictItem {
    key: *const c_char,
    value: *const c_char,
}

impl DictItem {
    fn new(key: &CStr, value: &CStr) -> Self {
        Self {
            key: key.as_ptr(),
            value: value.as_ptr(),
        }
    }
}

#[repr(C)]
pub(super) struct Dict {
    flags: u32,
    count: u32,
    items: *const DictItem,
}

// SPA object and property IDs from PipeWire 1.4.2's public SPA headers.
const ID: u32 = 3;
const INT: u32 = 4;
const ARRAY: u32 = 13;
const OBJECT: u32 = 15;
const FORMAT_OBJECT: u32 = 0x40003;
const ENUM_FORMAT: u32 = 3;
const MEDIA_TYPE: u32 = 1;
const MEDIA_SUBTYPE: u32 = 2;
const AUDIO_TYPE: u32 = 1;
const RAW_SUBTYPE: u32 = 1;
const AUDIO_FORMAT: u32 = 0x10001;
const AUDIO_RATE: u32 = 0x10003;
const AUDIO_CHANNELS: u32 = 0x10004;
const AUDIO_POSITION: u32 = 0x10005;
const F32_NATIVE: u32 = if cfg!(target_endian = "little") {
    283
} else {
    284
};
const MONO: u32 = 2;
const FL: u32 = 3;
const FR: u32 = 4;

/// An aligned SPA format object with five scalar properties and a channel map.
#[repr(C, align(8))]
struct FormatPod {
    header: [u32; 4],
    fields: [[u32; 6]; 5],
    channel_map: [u32; 8],
}

impl FormatPod {
    fn new(format: &AudioFormat) -> Self {
        fn field(key: u32, kind: u32, value: u32) -> [u32; 6] {
            [key, 0, 4, kind, value, 0]
        }

        let channels = u32::from(format.channels);
        let positions = if channels == 1 { [MONO, 0] } else { [FL, FR] };
        Self {
            header: [
                (size_of::<Self>() - 8) as u32,
                OBJECT,
                FORMAT_OBJECT,
                ENUM_FORMAT,
            ],
            fields: [
                field(MEDIA_TYPE, ID, AUDIO_TYPE),
                field(MEDIA_SUBTYPE, ID, RAW_SUBTYPE),
                field(AUDIO_FORMAT, ID, F32_NATIVE),
                field(AUDIO_RATE, INT, format.sample_rate),
                field(AUDIO_CHANNELS, INT, channels),
            ],
            channel_map: [
                AUDIO_POSITION,
                0,
                8 + 4 * channels,
                ARRAY,
                4,
                ID,
                positions[0],
                positions[1],
            ],
        }
    }
}

macro_rules! api {
    ($($name:ident : $signature:ty),+ $(,)?) => {
        pub struct Api {
            $(pub $name: $signature),+
        }

        impl Api {
            fn load() -> std::result::Result<Self, String> {
                let library = Library::open()?;
                let api = Self {
                    $($name: {
                        let name = concat!("pw_", stringify!($name), "\0");
                        let name = CStr::from_bytes_with_nul(name.as_bytes()).expect("ABI symbol name");
                        let address = library.symbol(name)?;
                        // SAFETY: Each field specifies the PipeWire header's
                        // C ABI for the symbol of the same name.
                        unsafe { mem::transmute::<*mut c_void, $signature>(address.as_ptr()) }
                    }),+
                };
                // SAFETY: Optional argc and argv pointers may be null.
                unsafe { (api.init)(ptr::null_mut(), ptr::null_mut()) };
                // PipeWire is initialized once per process. Keep its module
                // loaded for the lifetime of the static API table.
                mem::forget(library);
                Ok(api)
            }
        }
    };
}

api! {
    init: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char),
    properties_new_dict: unsafe extern "C" fn(*const Dict) -> *mut Properties,
    thread_loop_new: unsafe extern "C" fn(*const c_char, *const Dict) -> *mut ThreadLoop,
    thread_loop_destroy: unsafe extern "C" fn(*mut ThreadLoop),
    thread_loop_get_loop: unsafe extern "C" fn(*mut ThreadLoop) -> *mut Loop,
    thread_loop_start: unsafe extern "C" fn(*mut ThreadLoop) -> c_int,
    thread_loop_stop: unsafe extern "C" fn(*mut ThreadLoop),
    thread_loop_lock: unsafe extern "C" fn(*mut ThreadLoop),
    thread_loop_unlock: unsafe extern "C" fn(*mut ThreadLoop),
    thread_loop_timed_wait: unsafe extern "C" fn(*mut ThreadLoop, c_int) -> c_int,
    thread_loop_signal: unsafe extern "C" fn(*mut ThreadLoop, bool),
    stream_new_simple: unsafe extern "C" fn(*mut Loop, *const c_char, *mut Properties, *const Events, *mut c_void) -> *mut Stream,
    stream_destroy: unsafe extern "C" fn(*mut Stream),
    stream_connect: unsafe extern "C" fn(*mut Stream, c_int, u32, u32, *const *const c_void, u32) -> c_int,
    stream_get_state: unsafe extern "C" fn(*mut Stream, *mut *const c_char) -> c_int,
    stream_dequeue_buffer: unsafe extern "C" fn(*mut Stream) -> *mut StreamBuffer,
    stream_queue_buffer: unsafe extern "C" fn(*mut Stream, *mut StreamBuffer) -> c_int,
    stream_get_time_n: unsafe extern "C" fn(*mut Stream, *mut Time, usize) -> c_int,
    stream_get_nsec: unsafe extern "C" fn(*mut Stream) -> u64,
    stream_set_active: unsafe extern "C" fn(*mut Stream, bool) -> c_int,
    stream_flush: unsafe extern "C" fn(*mut Stream, bool) -> c_int,
}

impl Api {
    pub fn get() -> Result<&'static Self> {
        static API: OnceLock<std::result::Result<Api, String>> = OnceLock::new();
        API.get_or_init(Api::load)
            .as_ref()
            .map_err(|error| Error::Backend(error.clone()))
    }

    /// # Safety
    /// The caller holds the loop lock and owns `loop_`. The data and events
    /// must remain live until the returned stream is destroyed.
    pub unsafe fn new_playback_stream(
        &self,
        loop_: NonNull<ThreadLoop>,
        events: &'static Events,
        user_data: *mut c_void,
    ) -> Result<NonNull<Stream>> {
        let items = [
            DictItem::new(c"media.type", c"Audio"),
            DictItem::new(c"media.category", c"Playback"),
            DictItem::new(c"media.role", c"Movie"),
            DictItem::new(c"node.name", c"media.playback"),
        ];
        let dict = Dict {
            flags: 0,
            count: items.len() as u32,
            items: items.as_ptr(),
        };
        // SAFETY: The dictionary points to live items and static C strings.
        // PipeWire copies the dictionary and takes ownership of the properties.
        let stream = unsafe {
            let properties = (self.properties_new_dict)(&dict);
            if properties.is_null() {
                return Err(last_error("create PipeWire playback properties"));
            }
            (self.stream_new_simple)(
                (self.thread_loop_get_loop)(loop_.as_ptr()),
                c"Playback".as_ptr(),
                properties,
                events,
                user_data,
            )
        };
        NonNull::new(stream).ok_or_else(|| last_error("create PipeWire playback stream"))
    }

    /// # Safety
    /// `stream` must be a live stream held under its loop lock.
    pub unsafe fn connect(&self, stream: NonNull<Stream>, format: &AudioFormat) -> Result<()> {
        let pod = FormatPod::new(format);
        let params = [ptr::from_ref(&pod).cast()];
        // SAFETY: The aligned format pod and one-item pointer array remain
        // live during the call. PipeWire copies the parameter.
        check("connect PipeWire playback stream", unsafe {
            (self.stream_connect)(
                stream.as_ptr(),
                OUTPUT,
                u32::MAX,
                AUTOCONNECT | INACTIVE | MAP_BUFFERS,
                params.as_ptr(),
                1,
            )
        })
    }
}

pub fn check(operation: &str, status: c_int) -> Result<()> {
    if status < 0 {
        return Err(Error::Backend(format!(
            "{operation}: {}",
            std::io::Error::from_raw_os_error(status.saturating_neg())
        )));
    }
    Ok(())
}

pub fn last_error(operation: &str) -> Error {
    Error::Backend(format!("{operation}: {}", std::io::Error::last_os_error()))
}

#[link(name = "dl")]
unsafe extern "C" {
    fn dlopen(name: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
}

struct Library(NonNull<c_void>);

impl Library {
    fn open() -> std::result::Result<Self, String> {
        const RTLD_NOW: c_int = 2;
        // SAFETY: dlopen accepts a static C string and a platform flag.
        let handle = unsafe { dlopen(c"libpipewire-0.3.so.0".as_ptr(), RTLD_NOW) };
        NonNull::new(handle)
            .map(Self)
            .ok_or_else(|| "could not load the system libpipewire-0.3.so.0".into())
    }

    fn symbol(&self, name: &CStr) -> std::result::Result<NonNull<c_void>, String> {
        // SAFETY: The handle is owned and live, and the name is NUL terminated.
        let address = unsafe { dlsym(self.0.as_ptr(), name.as_ptr()) };
        NonNull::new(address).ok_or_else(|| {
            format!(
                "system PipeWire client is missing {} (PipeWire 1.1 or later required)",
                name.to_string_lossy()
            )
        })
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: This handle is live and has not been released.
        unsafe { dlclose(self.0.as_ptr()) };
    }
}
