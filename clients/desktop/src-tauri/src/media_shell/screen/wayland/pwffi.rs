//! The part of libpipewire's C interface a screen-cast consumer needs, `dlopen`ed.
//!
//! Nothing is linked, for the reason the GPU encoders are not (`hwenc::nvenc`): a `NEEDED`
//! entry for `libpipewire-0.3.so.0` would stop the whole app starting on a machine without
//! it — an X11 desktop on plain PulseAudio, where this code is never even reached. Looked
//! up by hand, its absence is one sentence in the share dialog. It also keeps PipeWire's
//! headers and a libclang out of the build.
//!
//! The structures are the ones the library and we both touch, field for field from the
//! `spa-0.2`/`pipewire-0.3` headers; their layout has been frozen since 0.3.0 (new fields
//! are only ever added at the end, and nothing past the ones named here is read). The
//! sizes and offsets below were printed by a C compiler from those headers and are checked
//! when this is compiled.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::OnceLock;

const SONAME: &CStr = c"libpipewire-0.3.so.0";

/// Opaque library objects.
pub(super) enum ThreadLoop {}
pub(super) enum Loop {}
pub(super) enum Context {}
pub(super) enum Core {}
pub(super) enum Properties {}
pub(super) enum PwStream {}

pub(super) const DIRECTION_INPUT: c_int = 0;
pub(super) const ID_ANY: u32 = u32::MAX;
pub(super) const STREAM_AUTOCONNECT: c_int = 1 << 0;
pub(super) const STREAM_DONT_RECONNECT: c_int = 1 << 7;

pub(super) const STATE_ERROR: c_int = -1;
pub(super) const STATE_UNCONNECTED: c_int = 0;

pub(super) const DATA_MEM_PTR: u32 = 1;
pub(super) const DATA_MEM_FD: u32 = 2;
pub(super) const CHUNK_CORRUPTED: i32 = 1;
pub(super) const META_HEADER: u32 = 1;
pub(super) const META_VIDEO_CROP: u32 = 2;
pub(super) const META_VIDEO_TRANSFORM: u32 = 8;
pub(super) const HEADER_CORRUPTED: u32 = 1 << 1;

/// `struct spa_hook`: a listener's place in the library's list. Ours to provide, the
/// library's to fill.
#[repr(C)]
pub(super) struct Hook {
    pub _private: [*mut c_void; 6],
}

/// `struct pw_stream_events`, version 0: the callbacks after `process` came later, and a
/// table that says version 0 is never read past it.
#[repr(C)]
pub(super) struct StreamEvents {
    pub version: u32,
    pub destroy: Option<unsafe extern "C" fn(*mut c_void)>,
    pub state_changed: Option<unsafe extern "C" fn(*mut c_void, c_int, c_int, *const c_char)>,
    pub control_info: Option<unsafe extern "C" fn(*mut c_void, u32, *const c_void)>,
    pub io_changed: Option<unsafe extern "C" fn(*mut c_void, u32, *mut c_void, u32)>,
    pub param_changed: Option<unsafe extern "C" fn(*mut c_void, u32, *const PodHeader)>,
    pub add_buffer: Option<unsafe extern "C" fn(*mut c_void, *mut PwBuffer)>,
    pub remove_buffer: Option<unsafe extern "C" fn(*mut c_void, *mut PwBuffer)>,
    pub process: Option<unsafe extern "C" fn(*mut c_void)>,
    pub drained: Option<unsafe extern "C" fn(*mut c_void)>,
}

/// `struct spa_pod`: the header every parameter starts with; `size` bytes follow it.
#[repr(C)]
pub(super) struct PodHeader {
    pub size: u32,
    pub kind: u32,
}

/// `struct pw_buffer`: only its first field is used, and it has grown twice.
#[repr(C)]
pub(super) struct PwBuffer {
    pub buffer: *mut SpaBuffer,
}

#[repr(C)]
pub(super) struct SpaBuffer {
    pub n_metas: u32,
    pub n_datas: u32,
    pub metas: *mut SpaMeta,
    pub datas: *mut SpaData,
}

#[repr(C)]
pub(super) struct SpaMeta {
    pub kind: u32,
    pub size: u32,
    pub data: *mut c_void,
}

#[repr(C)]
pub(super) struct SpaData {
    pub kind: u32,
    pub flags: u32,
    pub fd: i64,
    pub mapoffset: u32,
    pub maxsize: u32,
    pub data: *mut c_void,
    pub chunk: *mut SpaChunk,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(super) struct SpaChunk {
    pub offset: u32,
    pub size: u32,
    pub stride: i32,
    pub flags: i32,
}

/// `struct spa_region`: the crop a producer puts beside a buffer larger than the picture.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Region {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    use std::mem::{offset_of, size_of};
    assert!(size_of::<Hook>() == 48);
    assert!(offset_of!(StreamEvents, destroy) == 8);
    assert!(offset_of!(StreamEvents, state_changed) == 16);
    assert!(offset_of!(StreamEvents, param_changed) == 40);
    assert!(offset_of!(StreamEvents, add_buffer) == 48);
    assert!(offset_of!(StreamEvents, process) == 64);
    assert!(size_of::<SpaBuffer>() == 24);
    assert!(offset_of!(SpaBuffer, metas) == 8);
    assert!(offset_of!(SpaBuffer, datas) == 16);
    assert!(size_of::<SpaMeta>() == 16);
    assert!(offset_of!(SpaMeta, data) == 8);
    assert!(size_of::<SpaData>() == 40);
    assert!(offset_of!(SpaData, fd) == 8);
    assert!(offset_of!(SpaData, mapoffset) == 16);
    assert!(offset_of!(SpaData, maxsize) == 20);
    assert!(offset_of!(SpaData, data) == 24);
    assert!(offset_of!(SpaData, chunk) == 32);
    assert!(size_of::<SpaChunk>() == 16);
    assert!(size_of::<Region>() == 16);
};

/// The entry points, by their C signatures.
pub(super) struct Api {
    pub init: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char),
    pub thread_loop_new: unsafe extern "C" fn(*const c_char, *const c_void) -> *mut ThreadLoop,
    pub thread_loop_get_loop: unsafe extern "C" fn(*mut ThreadLoop) -> *mut Loop,
    pub thread_loop_start: unsafe extern "C" fn(*mut ThreadLoop) -> c_int,
    pub thread_loop_stop: unsafe extern "C" fn(*mut ThreadLoop),
    pub thread_loop_lock: unsafe extern "C" fn(*mut ThreadLoop),
    pub thread_loop_unlock: unsafe extern "C" fn(*mut ThreadLoop),
    pub thread_loop_destroy: unsafe extern "C" fn(*mut ThreadLoop),
    pub context_new: unsafe extern "C" fn(*mut Loop, *mut Properties, usize) -> *mut Context,
    pub context_connect_fd:
        unsafe extern "C" fn(*mut Context, c_int, *mut Properties, usize) -> *mut Core,
    pub context_destroy: unsafe extern "C" fn(*mut Context),
    pub properties_new_string: unsafe extern "C" fn(*const c_char) -> *mut Properties,
    pub properties_set:
        unsafe extern "C" fn(*mut Properties, *const c_char, *const c_char) -> c_int,
    pub stream_new:
        unsafe extern "C" fn(*mut Core, *const c_char, *mut Properties) -> *mut PwStream,
    pub stream_add_listener:
        unsafe extern "C" fn(*mut PwStream, *mut Hook, *const StreamEvents, *mut c_void),
    pub stream_connect:
        unsafe extern "C" fn(*mut PwStream, c_int, u32, c_int, *mut *const PodHeader, u32) -> c_int,
    pub stream_update_params:
        unsafe extern "C" fn(*mut PwStream, *mut *const PodHeader, u32) -> c_int,
    pub stream_dequeue_buffer: unsafe extern "C" fn(*mut PwStream) -> *mut PwBuffer,
    pub stream_queue_buffer: unsafe extern "C" fn(*mut PwStream, *mut PwBuffer) -> c_int,
    pub stream_destroy: unsafe extern "C" fn(*mut PwStream),
}

/// The library, loaded and initialised on first use and kept for the life of the process.
/// A failure is remembered as text: it is asked for once per share, not worth retrying.
pub(super) fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| load(SONAME))
        .as_ref()
        .map_err(Clone::clone)
}

pub(super) fn load(soname: &CStr) -> Result<Api, String> {
    // SAFETY: a NUL-terminated name and documented flags. The handle is never closed: the
    // library starts threads and registers types that must outlive any one share.
    let lib = unsafe { libc::dlopen(soname.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if lib.is_null() {
        return Err(format!(
            "Screen sharing on Wayland needs PipeWire, which is not installed ({}).",
            soname.to_string_lossy()
        ));
    }
    macro_rules! sym {
        ($name:literal) => {
            // SAFETY: looked up by its exported name and null-checked; the field it is
            // assigned to gives it the signature from the library's header.
            unsafe {
                let p = libc::dlsym(lib, $name.as_ptr());
                if p.is_null() {
                    return Err(format!(
                        "This PipeWire is too old for screen sharing (it has no {}).",
                        $name.to_string_lossy()
                    ));
                }
                std::mem::transmute_copy(&p)
            }
        };
    }
    let api = Api {
        init: sym!(c"pw_init"),
        thread_loop_new: sym!(c"pw_thread_loop_new"),
        thread_loop_get_loop: sym!(c"pw_thread_loop_get_loop"),
        thread_loop_start: sym!(c"pw_thread_loop_start"),
        thread_loop_stop: sym!(c"pw_thread_loop_stop"),
        thread_loop_lock: sym!(c"pw_thread_loop_lock"),
        thread_loop_unlock: sym!(c"pw_thread_loop_unlock"),
        thread_loop_destroy: sym!(c"pw_thread_loop_destroy"),
        context_new: sym!(c"pw_context_new"),
        context_connect_fd: sym!(c"pw_context_connect_fd"),
        context_destroy: sym!(c"pw_context_destroy"),
        properties_new_string: sym!(c"pw_properties_new_string"),
        properties_set: sym!(c"pw_properties_set"),
        stream_new: sym!(c"pw_stream_new"),
        stream_add_listener: sym!(c"pw_stream_add_listener"),
        stream_connect: sym!(c"pw_stream_connect"),
        stream_update_params: sym!(c"pw_stream_update_params"),
        stream_dequeue_buffer: sym!(c"pw_stream_dequeue_buffer"),
        stream_queue_buffer: sym!(c"pw_stream_queue_buffer"),
        stream_destroy: sym!(c"pw_stream_destroy"),
    };
    // SAFETY: both arguments may be null; the library counts its initialisations, so
    // another user of it in this process (ALSA's PipeWire plugin) is not disturbed.
    unsafe { (api.init)(std::ptr::null_mut(), std::ptr::null_mut()) };
    Ok(api)
}
