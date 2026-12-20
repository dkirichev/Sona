//! PipeWire consumption of one portal screen-cast stream.
//!
//! The portal hands over a dedicated remote fd. This module connects through that fd,
//! negotiates CPU-readable shared memory, copies each frame out of its buffer, and keeps
//! only the newest copy for the capture thread.

use std::cell::{Cell, RefCell};
use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use pipewire as pw;
use pw::spa::buffer::{ChunkFlags, DataType};
use pw::spa::param::format::{MediaSubtype, MediaType};
use pw::spa::param::format_utils;
use pw::spa::param::video::{VideoFormat, VideoInfoRaw};
use pw::spa::param::ParamType;
use pw::spa::pod::Pod;
use pw::spa::utils::Direction;
use pw::stream::{StreamFlags, StreamRc, StreamState};

use super::pwparams;
use crate::media_shell::pixels::Order;

/// The fastest useful screen-share cadence. `client-core`'s screen ladder never asks
/// for more, and copying repaint-rate frames only to discard them is wasted CPU.
pub(super) const MAX_CAPTURE_FPS: u32 = 30;

/// One raw frame copied out of PipeWire. Pixels are tightly packed, four bytes per
/// pixel, in `order`; all stride and chunk layout has already been normalized.
pub struct RawFrame {
    pub width: usize,
    pub height: usize,
    pub order: Order,
    pub pixels: Vec<u8>,
}

pub type FrameBox = Arc<Mutex<Option<RawFrame>>>;
type SpareFrames = Arc<Mutex<Vec<Vec<u8>>>>;

pub enum Control {
    Quit,
}

pub struct PipewireStream {
    pub control: pw::channel::Sender<Control>,
    pub inbox: FrameBox,
    pub spare: SpareFrames,
    pub thread: JoinHandle<Result<(), String>>,
}

/// PipeWire's 32-bit RGB names are byte layouts for these 8-bit-per-component formats:
/// `BGRx` is B,G,R,X in memory, `xRGB` is X,R,G,B, and alpha is ignored in the same
/// positions. KWin uses the same mapping when it translates DRM formats for the portal.
pub(super) fn order_for(format: VideoFormat) -> Option<Order> {
    if format == VideoFormat::RGBx || format == VideoFormat::RGBA {
        Some(Order::Rgbx)
    } else if format == VideoFormat::BGRx || format == VideoFormat::BGRA {
        Some(Order::Bgrx)
    } else if format == VideoFormat::xRGB || format == VideoFormat::ARGB {
        Some(Order::Xrgb)
    } else if format == VideoFormat::xBGR || format == VideoFormat::ABGR {
        Some(Order::Xbgr)
    } else {
        None
    }
}

/// Copy a padded four-byte-per-pixel frame into tightly packed rows. `valid` is the
/// buffer chunk's valid byte count, `offset` its start in the mapped data. Returns
/// `None` rather than publishing a partial frame.
fn copy_tightly_packed_into(
    data: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    offset: usize,
    valid: usize,
    out: &mut Vec<u8>,
) -> bool {
    if width == 0 || height == 0 || data.is_empty() || valid == 0 {
        return false;
    }
    let Some(row) = width.checked_mul(4) else {
        return false;
    };
    if stride < row {
        return false;
    }
    let offset = offset % data.len();
    let Some(needed) = stride
        .checked_mul(height.saturating_sub(1))
        .and_then(|rows| rows.checked_add(row))
    else {
        return false;
    };
    if valid < needed
        || data
            .len()
            .checked_sub(offset)
            .is_none_or(|left| left < needed)
    {
        return false;
    }
    out.clear();
    out.reserve(row * height);
    if stride == row {
        out.extend_from_slice(&data[offset..offset + row * height]);
    } else {
        for y in 0..height {
            let at = offset + y * stride;
            out.extend_from_slice(&data[at..at + row]);
        }
    }
    true
}

/// Copy a padded four-byte-per-pixel frame into tightly packed rows. `valid` is the
/// buffer chunk's valid byte count, `offset` its start in the mapped data. Returns
/// `None` rather than publishing a partial frame.
#[cfg(test)]
pub(super) fn copy_tightly_packed(
    data: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    offset: usize,
    valid: usize,
) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    copy_tightly_packed_into(data, width, height, stride, offset, valid, &mut out).then_some(out)
}

/// PipeWire producers may leave stride zero for densely packed frames. The stream
/// examples then derive it from the valid byte count. Negative strides are rejected:
/// mirroring rows silently would be worse than skipping the frame.
pub(super) fn stride_or_dense(stride: i32, valid: usize, height: usize) -> Option<usize> {
    if stride < 0 {
        return None;
    }
    if stride > 0 {
        return Some(stride as usize);
    }
    if height == 0 {
        return None;
    }
    let dense = valid / height;
    (dense != 0).then_some(dense)
}

struct StreamData {
    format: VideoInfoRaw,
    inbox: FrameBox,
    spare: SpareFrames,
    frames: u64,
    bad_format_logged: bool,
    bad_buffer_logged: bool,
}

fn copy_buffer(stream: &pw::stream::Stream, data: &mut StreamData) {
    let Some(order) = order_for(data.format.format()) else {
        if !data.bad_format_logged {
            data.bad_format_logged = true;
            crate::diag!(
                "[media] wayland capture: unsupported pixel format {:?}",
                data.format.format()
            );
        }
        return;
    };
    let (width, height) = (
        data.format.size().width as usize,
        data.format.size().height as usize,
    );
    let Some(mut buffer) = stream.dequeue_buffer() else {
        return;
    };
    let datas = buffer.datas_mut();
    if datas.is_empty() {
        return;
    }
    let (data_type, stride, offset, valid, corrupted) = {
        let first = &datas[0];
        let chunk = first.chunk();
        (
            first.type_(),
            chunk.stride(),
            chunk.offset() as usize,
            chunk.size() as usize,
            chunk.flags().contains(ChunkFlags::CORRUPTED),
        )
    };
    if corrupted {
        return;
    }
    if data_type != DataType::MemPtr && data_type != DataType::MemFd {
        if !data.bad_buffer_logged {
            data.bad_buffer_logged = true;
            crate::diag!("[media] wayland capture: non-CPU buffer type {data_type:?}");
        }
        return;
    }
    let Some(stride) = stride_or_dense(stride, valid, height) else {
        if !data.bad_buffer_logged {
            data.bad_buffer_logged = true;
            crate::diag!("[media] wayland capture: invalid frame stride");
        }
        return;
    };
    let Some(mapped) = datas[0].data() else {
        if !data.bad_buffer_logged {
            data.bad_buffer_logged = true;
            crate::diag!("[media] wayland capture: frame memory was not mapped");
        }
        return;
    };
    let mut pixels = data
        .spare
        .lock()
        .ok()
        .and_then(|mut spare| spare.pop())
        .unwrap_or_default();
    if !copy_tightly_packed_into(mapped, width, height, stride, offset, valid, &mut pixels) {
        if !data.bad_buffer_logged {
            data.bad_buffer_logged = true;
            crate::diag!("[media] wayland capture: short or inconsistent frame buffer");
        }
        return;
    }
    if data.frames == 0 {
        let max_fps = data.format.max_framerate();
        crate::diag!(
            "[media] wayland capture: {:?} {}×{}, stride {stride}, {data_type:?}, max {}/{} fps",
            data.format.format(),
            width,
            height,
            max_fps.num,
            max_fps.denom,
        );
    }
    data.frames += 1;
    if let Ok(mut slot) = data.inbox.lock() {
        if let Some(old) = slot.take() {
            if let Ok(mut spare) = data.spare.lock() {
                spare.push(old.pixels);
            }
        }
        *slot = Some(RawFrame {
            width,
            height,
            order,
            pixels,
        });
    }
}

fn run(
    fd: OwnedFd,
    node_id: u32,
    serial: Option<u64>,
    default_size: (u32, u32),
    inbox: FrameBox,
    spare: SpareFrames,
    control_rx: pw::channel::Receiver<Control>,
) -> Result<(), String> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)
        .map_err(|e| format!("create the PipeWire main loop: {e}"))?;
    let context = pw::context::ContextRc::new(&mainloop, None)
        .map_err(|e| format!("create the PipeWire context: {e}"))?;
    let core = context
        .connect_fd_rc(fd, None)
        .map_err(|e| format!("connect to the portal's PipeWire remote: {e}"))?;

    let mut properties = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Video",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Screen",
    };
    if let Some(serial) = serial {
        // Version-6 portal streams carry object.serial. PipeWire wants PW_ID_ANY in
        // connect() and the stable serial here; node ids can be reused after a stream dies.
        properties.insert("target.object", serial.to_string());
    }
    let stream = StreamRc::new(core.clone(), "Sona screen share", properties)
        .map_err(|e| format!("create the PipeWire stream: {e}"))?;

    let fatal = Rc::new(RefCell::new(None::<String>));
    let intentional_stop = Rc::new(Cell::new(false));
    let user_data = StreamData {
        format: VideoInfoRaw::new(),
        inbox,
        spare,
        frames: 0,
        bad_format_logged: false,
        bad_buffer_logged: false,
    };
    let _listener = {
        let fatal_state = fatal.clone();
        let fatal_format = fatal.clone();
        let intentional_state = intentional_stop.clone();
        let quit_on_error = mainloop.clone();
        let quit_on_param_failure = mainloop.clone();
        stream
            .add_local_listener_with_user_data(user_data)
            .state_changed(move |_, _, old, new| {
                if intentional_state.get() {
                    return;
                }
                if fatal_state.borrow().is_some() {
                    return;
                }
                if let StreamState::Error(error) = new {
                    *fatal_state.borrow_mut() = Some(format!("PipeWire stream error: {error}"));
                    quit_on_error.quit();
                } else if old != StreamState::Unconnected && new == StreamState::Unconnected {
                    *fatal_state.borrow_mut() = Some("the PipeWire screen stream ended".into());
                    quit_on_error.quit();
                }
            })
            .param_changed(move |stream, data, id, param| {
                let Some(param) = param else { return };
                if id != ParamType::Format.as_raw() {
                    return;
                }
                let Ok((media_type, media_subtype)) = format_utils::parse_format(param) else {
                    return;
                };
                if media_type != MediaType::Video || media_subtype != MediaSubtype::Raw {
                    return;
                }
                if let Err(e) = data.format.parse(param) {
                    *fatal_format.borrow_mut() =
                        Some(format!("parse the PipeWire video format: {e}"));
                    quit_on_param_failure.quit();
                    return;
                }
                let Ok(bytes) = pwparams::buffers_param() else {
                    return;
                };
                let Some(param) = Pod::from_bytes(&bytes) else {
                    return;
                };
                if let Err(e) = stream.update_params(&mut [param]) {
                    *fatal_format.borrow_mut() = Some(format!("negotiate PipeWire memory: {e}"));
                    quit_on_param_failure.quit();
                }
            })
            .process(copy_buffer)
            .register()
            .map_err(|e| format!("listen to the PipeWire stream: {e}"))?
    };

    let format_bytes = pwparams::enum_format_param(default_size.0, default_size.1)?;
    let format_pod = Pod::from_bytes(&format_bytes)
        .ok_or_else(|| "encode the PipeWire format parameters".to_string())?;
    stream
        .connect(
            Direction::Input,
            if serial.is_some() {
                None
            } else {
                Some(node_id)
            },
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::DONT_RECONNECT,
            &mut [format_pod],
        )
        .map_err(|e| format!("connect the PipeWire screen stream: {e}"))?;

    let _control = control_rx.attach(mainloop.loop_(), {
        let mainloop = mainloop.clone();
        let intentional_control = intentional_stop.clone();
        move |message| match message {
            Control::Quit => {
                intentional_control.set(true);
                mainloop.quit();
            }
        }
    });
    mainloop.run();
    let _ = stream.disconnect();
    if let Some(error) = fatal.borrow_mut().take() {
        return Err(error);
    }
    Ok(())
}

pub fn spawn(
    fd: OwnedFd,
    node_id: u32,
    serial: Option<u64>,
    default_size: (u32, u32),
) -> Result<PipewireStream, String> {
    let inbox = Arc::new(Mutex::new(None));
    let spare = Arc::new(Mutex::new(Vec::new()));
    let (control, control_rx) = pw::channel::channel();
    let thread_inbox = inbox.clone();
    let thread_spare = spare.clone();
    let thread = std::thread::Builder::new()
        .name("sona-wayland-pw".into())
        .spawn(move || {
            run(
                fd,
                node_id,
                serial,
                default_size,
                thread_inbox,
                thread_spare,
                control_rx,
            )
        })
        .map_err(|e| format!("start the PipeWire thread: {e}"))?;
    Ok(PipewireStream {
        control,
        inbox,
        spare,
        thread,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lower-layer stream-ending verification without the portal picker. Start a
    /// `videotestsrc`, put its node id in `SONA_TEST_PIPEWIRE_NODE`, run this test,
    /// and kill the source after its first frame. The stream must end rather than
    /// reconnect to another node that reuses the id.
    #[test]
    #[ignore = "needs an external PipeWire video source that the harness kills"]
    fn pipewire_stream_end_smoke() {
        let node: u32 = std::env::var("SONA_TEST_PIPEWIRE_NODE")
            .expect("set SONA_TEST_PIPEWIRE_NODE")
            .parse()
            .expect("SONA_TEST_PIPEWIRE_NODE is numeric");
        let runtime = std::env::var("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR is set");
        let socket = format!("{runtime}/pipewire-0");
        let fd: OwnedFd = std::os::unix::net::UnixStream::connect(socket)
            .expect("connect to the PipeWire daemon")
            .into();
        let serial = std::env::var("SONA_TEST_PIPEWIRE_SERIAL")
            .ok()
            .map(|value| value.parse().expect("SONA_TEST_PIPEWIRE_SERIAL is numeric"));
        let stream = spawn(fd, node, serial, (320, 240)).expect("spawn PipeWire");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while stream.inbox.lock().expect("frame inbox").is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "PipeWire produced no first frame"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        eprintln!("first frame arrived; kill the external source now");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !stream.thread.is_finished() {
            assert!(
                std::time::Instant::now() < deadline,
                "the PipeWire stream survived its source disappearing"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        match stream.thread.join() {
            Ok(Err(error)) => {
                eprintln!("stream ended as required: {error}");
                assert!(error.contains("ended") || error.contains("error"));
            }
            other => panic!("the ended stream did not report its end: {other:?}"),
        }
    }
}
