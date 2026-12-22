//! The callbacks without a PipeWire: the library's part is played by a few functions here,
//! and what a producer says by structures of our own.

use std::sync::atomic::{AtomicU32, Ordering};

use super::*;
use crate::media_shell::pixels::Order;

/// A library in which every function ends the test run if it is called.
fn no_library() -> Api {
    unsafe extern "C" fn uncalled() {
        eprintln!("a library function this test does not play was called");
        std::process::abort();
    }
    /// # Safety
    /// `F` is a function pointer type.
    unsafe fn f<F: Copy>() -> F {
        assert_eq!(size_of::<F>(), size_of::<usize>());
        std::mem::transmute_copy(&(uncalled as unsafe extern "C" fn()))
    }
    // SAFETY: each field is a function pointer, and none of these is called as what it
    // claims to be: the first thing called ends the process.
    unsafe {
        Api {
            init: f(),
            thread_loop_new: f(),
            thread_loop_get_loop: f(),
            thread_loop_start: f(),
            thread_loop_stop: f(),
            thread_loop_lock: f(),
            thread_loop_unlock: f(),
            thread_loop_destroy: f(),
            context_new: f(),
            context_connect_fd: f(),
            context_destroy: f(),
            properties_new_string: f(),
            properties_set: f(),
            stream_new: f(),
            stream_add_listener: f(),
            stream_connect: f(),
            stream_update_params: f(),
            stream_dequeue_buffer: f(),
            stream_queue_buffer: f(),
            stream_destroy: f(),
        }
    }
}

/// PipeWire 1.0 calls `process` on its data thread, beside the loop's own last call, once
/// its loop has been told to stop. Neither may do anything by then: what they would work
/// with is one thread's.
#[test]
fn a_frame_that_comes_while_the_stream_stops_is_not_looked_at() {
    static LOOKED: AtomicU32 = AtomicU32::new(0);
    unsafe extern "C" fn dequeue(_: *mut PwStream) -> *mut PwBuffer {
        LOOKED.fetch_add(1, Ordering::SeqCst);
        std::ptr::null_mut()
    }
    // The stand-in's "thread" is what the callbacks are called with.
    unsafe extern "C" fn stop(shared: *mut ThreadLoop) {
        process(shared.cast());
        let data = shared as usize;
        let other = std::thread::spawn(move || process(data as *mut c_void));
        other.join().expect("no panic");
    }
    unsafe extern "C" fn destroy(_: *mut ThreadLoop) {}
    let api = Api {
        thread_loop_stop: stop,
        thread_loop_destroy: destroy,
        stream_dequeue_buffer: dequeue,
        ..no_library()
    };
    let api: &'static Api = Box::leak(Box::new(api));
    let shared = Box::into_raw(Box::new(Shared::new(api, Arc::default())));
    let stream = Stream {
        api,
        thread: shared.cast(),
        context: std::ptr::null_mut(),
        stream: std::ptr::null_mut(),
        shared,
    };
    // SAFETY: `shared` lives as long as `stream`, and nothing else uses it.
    unsafe { process(shared.cast()) };
    assert_eq!(LOOKED.load(Ordering::SeqCst), 1, "while it runs, it is");
    drop(stream);
    assert_eq!(LOOKED.load(Ordering::SeqCst), 1);
}

/// A memory file's size is its producer's word. One that says four gigabytes is refused
/// for that, before any room is made for it.
#[test]
fn a_picture_too_large_is_refused_before_room_is_made_for_it() {
    let take = |(width, height), stride, maxsize| {
        let mut chunk = SpaChunk {
            offset: 0,
            size: 1,
            stride,
            flags: 0,
        };
        let mut data = SpaData {
            kind: DATA_MEM_FD,
            flags: 3,
            fd: i64::MAX, // no such file, which is noticed when it is to be read
            mapoffset: 0,
            maxsize,
            data: std::ptr::null_mut(),
            chunk: &mut chunk,
        };
        let mut buffer = SpaBuffer {
            n_metas: 0,
            n_datas: 1,
            metas: std::ptr::null_mut(),
            datas: &mut data,
        };
        let mut b = PwBuffer {
            buffer: &mut buffer,
        };
        let format = Format {
            order: Order::Bgrx,
            width,
            height,
        };
        // SAFETY: a whole buffer, all of it alive until the call is over.
        unsafe { copy(&mut b, format, Vec::new()) }.err()
    };
    let large = Some("a picture too large");
    assert_eq!(take((16_384, 16_384), 65_536, u32::MAX), large);
    // A small picture whose rows are said to be a megabyte apart.
    assert_eq!(take((64, 4000), 1 << 20, u32::MAX), large);
    // 8K, its rows padded, is not.
    let read = Some("no memory file");
    assert_eq!(take((7680, 4320), 32_768, u32::MAX), read);
}
