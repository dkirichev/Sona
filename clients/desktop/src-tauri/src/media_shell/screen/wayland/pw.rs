//! The PipeWire end of a screen cast: connect through the descriptor the portal gave,
//! negotiate frames a CPU can read, copy each one out of its buffer, and keep the newest
//! in [`Frames`].
//!
//! The library runs its own loop thread; every callback below is called on it, and is the
//! only code of ours there. The buffers belong to the compositor. What is read from them:
//!
//! * a memory file is read with `pread`, not mapped. A mapping of a file somebody else
//!   can shorten is a `SIGBUS` waiting for them to do it — the whole app gone, from a
//!   producer's bug — where a read past the end is a short count;
//! * a plain pointer is memory the library mapped itself, and is copied from as raw
//!   bytes: the producer may be writing it at the time, which tears a picture and must not
//!   be more than that.

use std::cell::{Cell, UnsafeCell};
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::os::fd::{IntoRawFd, OwnedFd};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::frames::{layout, pack, unturn, End, Frames, Layout, RawFrame};
use super::pod::{self, Format, PARAM_FORMAT};
use super::pwffi::*;

/// What the callbacks work with.
///
/// Cells, and only ever a shared reference: the library may call one of them from inside
/// a call another one makes (settling buffers can change the stream's state). They are one
/// thread's at a time: the loop's while it runs, then the one that stopped it.
struct Shared {
    api: &'static Api,
    stream: Cell<*mut PwStream>,
    frames: Arc<Frames>,
    format: Cell<Option<Format>>,
    /// A buffer has been refused: the reason is said once, not thirty times a second.
    refused: Cell<bool>,
    /// A picture has come.
    seen: Cell<bool>,
    /// The loop is being stopped: a frame that still comes is nobody's. The one field
    /// another thread may read ([`process`] says when).
    stopping: AtomicBool,
    /// The library's, for as long as the stream lives: our place in its list of listeners,
    /// and the table of callbacks it reads.
    hook: UnsafeCell<Hook>,
    events: StreamEvents,
}

impl Shared {
    fn new(api: &'static Api, frames: Arc<Frames>) -> Shared {
        Shared {
            api,
            stream: Cell::new(std::ptr::null_mut()),
            frames,
            format: Cell::new(None),
            refused: Cell::new(false),
            seen: Cell::new(false),
            stopping: AtomicBool::new(false),
            hook: UnsafeCell::new(Hook {
                _private: [std::ptr::null_mut(); 6],
            }),
            events: StreamEvents {
                version: 0,
                destroy: None,
                state_changed: Some(state_changed),
                control_info: None,
                io_changed: None,
                param_changed: Some(param_changed),
                add_buffer: None,
                remove_buffer: None,
                process: Some(process),
                drained: None,
            },
        }
    }
}

/// A running stream. Dropping it stops the loop thread and disconnects: when `drop`
/// returns, no callback is running and none will.
pub(super) struct Stream {
    api: &'static Api,
    thread: *mut ThreadLoop,
    context: *mut Context,
    stream: *mut PwStream,
    // A pointer rather than a `Box`: the library keeps pointers into it until the stream is
    // destroyed, and moving a `Box` promises there are none.
    shared: *mut Shared,
}

// SAFETY: the objects are only touched under the loop's lock or after its thread has been
// stopped, from whichever single thread owns this.
unsafe impl Send for Stream {}

impl Stream {
    /// Start receiving node `node` — by `serial` where the portal gave one, because a
    /// node's number is used again once it is gone and its serial never is.
    pub(super) fn open(
        fd: OwnedFd,
        node: u32,
        serial: Option<u64>,
        size: (u32, u32),
        frames: Arc<Frames>,
    ) -> Result<Stream, String> {
        let api = api()?;
        let failed = |what: &str| {
            let e = std::io::Error::last_os_error();
            format!("PipeWire could not {what}: {e}")
        };
        // SAFETY (this block): the calls follow the library's documented order for a
        // thread loop — made, started, everything else under its lock. Each pointer is
        // checked before it is used, `s` owns what exists so far and tears it down on
        // every early return, and the strings outlive the calls that copy them.
        unsafe {
            let thread = (api.thread_loop_new)(c"sona-screencast".as_ptr(), std::ptr::null());
            if thread.is_null() {
                return Err(failed("start"));
            }
            let mut s = Stream {
                api,
                thread,
                context: std::ptr::null_mut(),
                stream: std::ptr::null_mut(),
                shared: Box::into_raw(Box::new(Shared::new(api, frames))),
            };
            s.context =
                (api.context_new)((api.thread_loop_get_loop)(thread), std::ptr::null_mut(), 0);
            if s.context.is_null() {
                return Err(failed("start"));
            }
            if (api.thread_loop_start)(thread) < 0 {
                return Err(failed("start its thread"));
            }
            (api.thread_loop_lock)(thread);
            let connected = s.connect(fd, node, serial, size);
            (api.thread_loop_unlock)(thread);
            connected.map(|()| s)
        }
    }

    /// # Safety
    /// `self` is freshly made with a context, and the loop's lock is held.
    unsafe fn connect(
        &mut self,
        fd: OwnedFd,
        node: u32,
        serial: Option<u64>,
        size: (u32, u32),
    ) -> Result<(), String> {
        let api = self.api;
        // The descriptor is the library's from here on: it closes it, also on failure.
        let core =
            (api.context_connect_fd)(self.context, fd.into_raw_fd(), std::ptr::null_mut(), 0);
        if core.is_null() {
            let e = std::io::Error::last_os_error();
            return Err(format!("PipeWire refused the desktop's connection: {e}"));
        }
        let props = (api.properties_new_string)(c"".as_ptr());
        if props.is_null() {
            return Err("PipeWire is out of memory".into());
        }
        let set = |key: &CStr, value: &CStr| {
            (api.properties_set)(props, key.as_ptr(), value.as_ptr());
        };
        set(c"media.type", c"Video");
        set(c"media.category", c"Capture");
        set(c"media.role", c"Screen");
        // What was picked or nothing. The session manager links a stream whose target is
        // missing, or went away, to the default source of its kind — for video, the
        // camera. (Not moving it afterwards is the stream flag below.)
        set(c"node.dont-fallback", c"true");
        set(c"node.dont-move", c"true");
        if let Some(serial) = serial {
            let serial = CString::new(serial.to_string()).unwrap_or_default();
            set(c"target.object", &serial);
        }
        self.stream = (api.stream_new)(core, c"Sona screen share".as_ptr(), props);
        if self.stream.is_null() {
            let e = std::io::Error::last_os_error();
            return Err(format!("PipeWire could not make a stream: {e}"));
        }
        let shared = &*self.shared;
        shared.stream.set(self.stream);
        let data = self.shared.cast();
        (api.stream_add_listener)(self.stream, shared.hook.get(), &shared.events, data);
        let formats = pod::formats(size);
        let mut params = [formats.as_ptr()];
        let res = (api.stream_connect)(
            self.stream,
            DIRECTION_INPUT,
            if serial.is_some() { ID_ANY } else { node },
            STREAM_AUTOCONNECT | STREAM_DONT_RECONNECT,
            params.as_mut_ptr(),
            params.len() as u32,
        );
        if res < 0 {
            let e = std::io::Error::from_raw_os_error(-res);
            return Err(format!("PipeWire could not connect the stream: {e}"));
        }
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: the loop's thread is stopped and joined first, without its lock, as the
        // library asks. Its data thread runs on, and may call `process` until the stream is
        // destroyed (which waits for it); `stopping`, set before the loop can have begun
        // to stop, keeps that to reading `stopping`. The stream goes before the context
        // that carries its connection, and what the callbacks used goes last.
        unsafe {
            (*self.shared).stopping.store(true, Ordering::Release);
            (self.api.thread_loop_stop)(self.thread);
            if !self.stream.is_null() {
                (self.api.stream_destroy)(self.stream);
            }
            if !self.context.is_null() {
                (self.api.context_destroy)(self.context);
            }
            (self.api.thread_loop_destroy)(self.thread);
            drop(Box::from_raw(self.shared));
        }
    }
}

/// Run a callback's body. A panic must not unwind into C (that aborts the process): it
/// ends the share instead.
///
/// # Safety
/// `data` is the `Shared` registered with the listener, on the loop's thread or, once that
/// has ended, on the one that ended it.
unsafe fn guarded(data: *mut c_void, body: impl FnOnce(&Shared)) {
    let shared = &*data.cast::<Shared>();
    if catch_unwind(AssertUnwindSafe(|| body(shared))).is_err() {
        shared
            .frames
            .finish(End::Failed("The capture hit a bug.".into()));
    }
}

unsafe extern "C" fn state_changed(
    data: *mut c_void,
    old: c_int,
    new: c_int,
    error: *const c_char,
) {
    guarded(data, |s| {
        if new == STATE_ERROR {
            let why = if error.is_null() {
                "unknown error".into()
            } else {
                // SAFETY: the library's NUL-terminated message, valid for this call.
                unsafe { CStr::from_ptr(error) }.to_string_lossy()
            };
            // A target that is gone is reported this way too, so it is not "failed" to
            // whoever shared it: once pictures have come, this is the desktop's end of it.
            if s.seen.get() {
                crate::diag!("[media] wayland capture: the stream ended: {why}");
                s.frames.finish(End::ByDesktop);
            } else {
                s.frames.finish(End::Failed(format!("PipeWire: {why}")));
            }
        } else if new == STATE_UNCONNECTED && old != STATE_UNCONNECTED {
            s.frames.finish(End::ByDesktop);
        }
    });
}

unsafe extern "C" fn param_changed(data: *mut c_void, id: u32, param: *const PodHeader) {
    guarded(data, |s| {
        if id != PARAM_FORMAT {
            return;
        }
        s.format.set(None);
        if param.is_null() {
            return; // the format is cleared before a new one is settled (a resize)
        }
        // SAFETY: the library hands over a whole pod: its header, then `size` bytes. The
        // bound is only against a size that could not be one.
        let bytes = unsafe {
            let size = (*param).size.min(1 << 16) as usize;
            std::slice::from_raw_parts(param.cast::<u8>(), size + std::mem::size_of::<PodHeader>())
        };
        match pod::parse_format(bytes) {
            Err(e) => s.frames.finish(End::Failed(e)),
            Ok(format) => {
                crate::diag!(
                    "[media] wayland capture: {}×{} {:?}",
                    format.width,
                    format.height,
                    format.order
                );
                s.format.set(Some(format));
                let (buffers, metas) = (pod::buffers(), pod::metas());
                let mut params = [
                    buffers.as_ptr(),
                    metas[0].as_ptr(),
                    metas[1].as_ptr(),
                    metas[2].as_ptr(),
                ];
                // SAFETY: the stream this callback belongs to, and pods that outlive the
                // call (the library copies them).
                let res = unsafe {
                    (s.api.stream_update_params)(
                        s.stream.get(),
                        params.as_mut_ptr(),
                        params.len() as u32,
                    )
                };
                if res < 0 {
                    let e = std::io::Error::from_raw_os_error(-res);
                    s.frames
                        .finish(End::Failed(format!("PipeWire: no usable buffers: {e}")));
                    return;
                }
                s.frames.negotiated();
            }
        }
    });
}

unsafe extern "C" fn process(data: *mut c_void) {
    // PipeWire hands this from its data thread to the loop's. But 1.0 calls it right there
    // on the data thread when the loop has no thread any more, and a loop that is ending
    // says so before it makes its own last calls: two of these at once, over cells that are
    // one thread's. So this comes before anything else in `Shared` is looked at.
    if (*data.cast::<Shared>()).stopping.load(Ordering::Acquire) {
        return;
    }
    guarded(data, |s| {
        // Everything waiting is taken; only the newest with a picture in it is copied. One
        // without (a compositor sends those when only its metadata moved) does not count
        // as newest, or the change before it would be lost on a screen that then rests.
        let stream = s.stream.get();
        let mut newest: *mut PwBuffer = std::ptr::null_mut();
        // SAFETY: buffers dequeued from this stream on its own thread, each queued back
        // exactly once and not touched after.
        unsafe {
            loop {
                let b = (s.api.stream_dequeue_buffer)(stream);
                if b.is_null() {
                    break;
                }
                let back = if has_picture(b) {
                    std::mem::replace(&mut newest, b)
                } else {
                    b
                };
                if !back.is_null() {
                    (s.api.stream_queue_buffer)(stream, back);
                }
            }
            if newest.is_null() {
                return;
            }
            let got = s.format.get().ok_or("a frame before its format");
            let got = got.and_then(|f| copy(newest, f, s.frames.spare()));
            (s.api.stream_queue_buffer)(stream, newest);
            match got {
                Ok(frame) => {
                    s.seen.set(true);
                    s.frames.publish(frame);
                }
                Err(why) => {
                    if !s.refused.replace(true) {
                        crate::diag!("[media] wayland capture: a frame was not taken: {why}");
                    }
                }
            }
        }
    });
}

/// # Safety
/// `b` is a buffer the library just handed out.
unsafe fn data_of(b: *mut PwBuffer) -> Option<(*const SpaBuffer, *const SpaData, SpaChunk)> {
    let buffer = (*b).buffer;
    if buffer.is_null() || (*buffer).n_datas == 0 || (*buffer).datas.is_null() {
        return None;
    }
    let data = (*buffer).datas;
    if (*data).chunk.is_null() {
        return None;
    }
    // Once: it is in memory the producer can write to, and what is checked must be what
    // is used.
    Some((buffer, data, std::ptr::read_volatile((*data).chunk)))
}

/// A buffer's metadata of `kind`, if the producer gave any and it is as long as a `T`.
///
/// # Safety
/// `buffer` is valid, and `T` is the metadata's C structure (or a prefix of it).
unsafe fn meta<T: Copy>(buffer: *const SpaBuffer, kind: u32) -> Option<T> {
    if (*buffer).metas.is_null() {
        return None;
    }
    let metas = std::slice::from_raw_parts((*buffer).metas, (*buffer).n_metas as usize);
    let m = metas.iter().find(|m| m.kind == kind)?;
    let fits = !m.data.is_null() && m.size as usize >= std::mem::size_of::<T>();
    fits.then(|| std::ptr::read_volatile(m.data.cast::<T>()))
}

/// # Safety
/// As [`data_of`].
unsafe fn has_picture(b: *mut PwBuffer) -> bool {
    let Some((buffer, _, chunk)) = data_of(b) else {
        return false;
    };
    let damaged = meta::<u32>(buffer, META_HEADER).is_some_and(|f| f & HEADER_CORRUPTED != 0);
    chunk.size > 0 && chunk.flags & CHUNK_CORRUPTED == 0 && !damaged
}

/// The most memory taken for one buffer's picture: the largest, with as much padding
/// between its rows as there is picture in them.
const MAX_SPAN: usize = 2 * 4 * pod::MAX_PIXELS as usize;
const TOO_LARGE: &str = "a picture too large";

/// One buffer's picture, into `pixels` (an old allocation, whatever is in it).
///
/// # Safety
/// As [`data_of`]; the buffer is ours until it is queued back.
unsafe fn copy(
    b: *mut PwBuffer,
    format: Format,
    mut pixels: Vec<u8>,
) -> Result<RawFrame, &'static str> {
    let (buffer, data, chunk) = data_of(b).ok_or("an empty buffer")?;
    let data = &*data;
    let crop = meta::<Region>(buffer, META_VIDEO_CROP);
    let size = (format.width, format.height);
    let l = layout(size, crop, chunk, data.maxsize).ok_or("a picture larger than its memory")?;
    // A producer's numbers, still: a memory file is as large as it says, up to 4 GB.
    if l.span() > MAX_SPAN {
        return Err(TOO_LARGE);
    }
    pixels.clear();
    pixels.try_reserve_exact(l.span()).map_err(|_| TOO_LARGE)?;
    match data.kind {
        DATA_MEM_FD => read_file(data, &l, &mut pixels)?,
        DATA_MEM_PTR if !data.data.is_null() => {
            // SAFETY: `layout` keeps the span inside `maxsize`, which is what the library
            // mapped at `data`; the destination has the room and does not overlap it.
            std::ptr::copy_nonoverlapping(
                data.data.cast::<u8>().add(l.start),
                pixels.as_mut_ptr(),
                l.span(),
            );
            pixels.set_len(l.span());
        }
        _ => return Err("memory a CPU cannot read"),
    }
    pack(&mut pixels, &l);
    let turned = meta::<u32>(buffer, META_VIDEO_TRANSFORM).unwrap_or(0);
    let (width, height) =
        unturn(&mut pixels, (l.width(), l.rows), turned).map_err(|_| TOO_LARGE)?;
    Ok(RawFrame {
        width,
        height,
        order: format.order,
        pixels,
    })
}

/// # Safety
/// `pixels` has the capacity for the layout's span.
unsafe fn read_file(data: &SpaData, l: &Layout, pixels: &mut Vec<u8>) -> Result<(), &'static str> {
    let fd = c_int::try_from(data.fd).map_err(|_| "no memory file")?;
    let from = i64::from(data.mapoffset) + l.start as i64;
    let mut got = 0;
    while got < l.span() {
        // SAFETY: the room from `got` on is allocated and ours. A descriptor that is not a
        // file, or a file that ends early, is an error here and nothing worse.
        let n = libc::pread(
            fd,
            pixels.as_mut_ptr().add(got).cast(),
            l.span() - got,
            from + got as i64,
        );
        match n {
            1.. => got += n as usize,
            0 => return Err("a memory file shorter than its picture"),
            _ if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {}
            _ => return Err("a memory file that cannot be read"),
        }
    }
    // SAFETY: filled to here by the reads above.
    pixels.set_len(l.span());
    Ok(())
}

#[cfg(test)]
#[path = "pw_tests.rs"]
mod tests;
