//! Linux/Wayland backend: xdg-desktop-portal consent plus PipeWire frames.
//!
//! Wayland deliberately gives applications neither a list of other windows nor pixels
//! from the compositor. The portal therefore owns source choice. Sona's picker offers
//! the kind of source; the system picker offers the concrete monitor or window.

mod portal;
mod pw;
mod pwparams;

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

use super::{
    interval, screen_target, still, target_width, ScreenSourceView, ScreenTarget, TARGET_EPOCH,
};
use crate::media_shell::pixels::screen_to_i420;
use crate::media_shell::SlotShared;
use portal::{ScreenCast, SessionGuard, SOURCE_MONITOR, SOURCE_WINDOW};
use pw::{PipewireStream, RawFrame};

fn wayland_env(session_type: Option<&str>, wayland_display: Option<&str>) -> bool {
    match session_type {
        Some(session) if !session.is_empty() => session.eq_ignore_ascii_case("wayland"),
        _ => wayland_display.is_some_and(|display| !display.is_empty()),
    }
}

/// Is this process running in a Wayland session? DISPLAY usually exists as well there
/// (XWayland), so it must never be used as the deciding signal.
pub fn active() -> bool {
    wayland_env(
        std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
        std::env::var("WAYLAND_DISPLAY").ok().as_deref(),
    )
}

/// The only source list Wayland's security model permits. There are no thumbnails here:
/// taking one would already require the consent dialog whose result this list is meant
/// to prepare for. The portal dialog shows the concrete sources and its own previews.
fn source_views(types: u32) -> Vec<ScreenSourceView> {
    let mut out = Vec::new();
    if types & SOURCE_MONITOR != 0 {
        out.push(ScreenSourceView {
            kind: "screen",
            id: SOURCE_MONITOR,
            name: "Screen".into(),
            detail: "Choose the monitor in the system dialog".into(),
            thumb: String::new(),
            primary: true,
        });
    }
    if types & SOURCE_WINDOW != 0 {
        out.push(ScreenSourceView {
            kind: "window",
            id: SOURCE_WINDOW,
            name: "Application window".into(),
            detail: "Choose the window in the system dialog".into(),
            thumb: String::new(),
            primary: false,
        });
    }
    out
}

pub fn sources() -> Result<Vec<ScreenSourceView>, String> {
    let out = source_views(ScreenCast::available_source_types()?);
    if out.is_empty() {
        return Err("the desktop portal offers no screen-cast sources".into());
    }
    Ok(out)
}

fn source_types(target: ScreenTarget) -> u32 {
    match target {
        ScreenTarget::Window(_) => SOURCE_WINDOW,
        ScreenTarget::Primary | ScreenTarget::Screen(_) => SOURCE_MONITOR,
    }
}

struct Active {
    stream: PipewireStream,
    // The session must outlive the stream: dropping it is what revokes the capture.
    session: SessionGuard,
}

impl Active {
    fn start(target: ScreenTarget, shared: &SlotShared, epoch: u64) -> Result<Active, String> {
        let cancelled = || !shared.wanted() || TARGET_EPOCH.load(Ordering::SeqCst) != epoch;
        let portal = ScreenCast::new()?;
        let (session, node, picked) = portal.pick_stream(source_types(target), &cancelled)?;
        let serial = picked.pipewire_serial;
        crate::diag!(
            "[media] wayland capture: portal stream node {node}, serial {}, source {:?}, size {:?}",
            serial
                .map(|s| s.to_string())
                .unwrap_or_else(|| "legacy".into()),
            picked.source_type,
            picked.size,
        );
        let fd = portal.open_pipewire_remote(&session)?;
        // A PipeWire size choice needs a default even though the compositor normally
        // dictates the real source size. Offer the portal's own size, never an example
        // resolution that could invite a compositor-driven stream to downscale itself.
        let size = picked
            .size
            .and_then(|(w, h)| (w > 0 && h > 0).then_some((w as u32, h as u32)))
            .unwrap_or((1920, 1080));
        let stream = pw::spawn(fd, node, serial, size)?;
        Ok(Active { stream, session })
    }

    fn stop(self) {
        let _ = self.stream.control.send(pw::Control::Quit);
        match self.stream.thread.join() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => crate::diag!("[media] wayland capture stopped: {e}"),
            Err(_) => crate::diag!("[media] wayland capture thread panicked"),
        }
    }

    fn unexpected_end(self) -> String {
        let _ = self.stream.control.send(pw::Control::Quit);
        match self.stream.thread.join() {
            Ok(Ok(())) => "the PipeWire screen stream ended".into(),
            Ok(Err(e)) => e,
            Err(_) => "the PipeWire capture thread panicked".into(),
        }
    }
}

/// Capture the portal-selected source. PipeWire is damage-driven, so unlike the X11
/// polling backend a static screen correctly produces no frames. The newest raw frame is
/// retained: when the encoder asks for another width on an unchanged screen, the frame
/// it needs still has to be produced from the copy already here.
pub fn capture_screen(
    shared: &SlotShared,
    width: Option<Arc<std::sync::atomic::AtomicU32>>,
) -> Result<(), String> {
    let mut epoch = u64::MAX;
    let mut active: Option<Active> = None;
    let mut latest: Option<RawFrame> = None;
    let mut fresh = false;
    let mut converted_width = 0usize;

    while shared.wanted() {
        let tick = Instant::now();
        let now = TARGET_EPOCH.load(Ordering::Relaxed);
        if now != epoch {
            epoch = now;
            latest = None;
            fresh = false;
            converted_width = 0;
            if let Some(old) = active.take() {
                old.stop();
            }
            active = Some(Active::start(screen_target(), shared, epoch)?);
        }
        if active
            .as_ref()
            .is_some_and(|a| a.stream.thread.is_finished())
        {
            let ended = active.take().expect("active stream checked above");
            return Err(ended.unexpected_end());
        }
        if active.as_ref().is_some_and(|a| a.session.is_closed()) {
            let ended = active.take().expect("active session checked above");
            ended.stop();
            return Err("the system screen-cast session ended".into());
        }
        let Some(current) = active.as_ref() else {
            std::thread::sleep(super::SCREEN_FPS_INTERVAL);
            continue;
        };
        let incoming = current
            .stream
            .inbox
            .lock()
            .ok()
            .and_then(|mut inbox| inbox.take());
        if let Some(frame) = incoming {
            // PipeWire copies into reusable allocations. Return the superseded one now;
            // without this a 4K share would mmap and free tens of MB on every frame.
            if let Some(old) = latest.replace(frame) {
                if let Ok(mut spare) = current.stream.spare.lock() {
                    spare.push(old.pixels);
                }
            }
            fresh = true;
        }
        let target = target_width(&width);
        if latest.is_some() && (fresh || converted_width != target) {
            let raw = latest.as_ref().expect("checked above");
            if let Some(frame) =
                screen_to_i420(&raw.pixels, raw.width, raw.height, raw.order, target)
            {
                if still(epoch) {
                    shared.publish(frame);
                }
            }
            converted_width = target;
            fresh = false;
        }
        std::thread::sleep(interval(&width).saturating_sub(tick.elapsed()));
    }

    if let Some(active) = active.take() {
        active.stop();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pipewire::spa::param::video::VideoFormat;
    use pw::order_for;

    #[test]
    fn wayland_session_detection_prefers_the_session_type() {
        assert!(wayland_env(Some("wayland"), Some("wayland-0")));
        assert!(wayland_env(None, Some("wayland-0")));
        assert!(!wayland_env(Some("x11"), Some("wayland-0")));
        assert!(!wayland_env(Some("tty"), None));
        assert!(!wayland_env(None, None));
    }

    #[test]
    fn portal_type_rows_mirror_what_the_portal_offers() {
        let both = source_views(SOURCE_MONITOR | SOURCE_WINDOW);
        assert_eq!(both.len(), 2);
        assert_eq!(both[0].kind, "screen");
        assert!(both[0].primary);
        assert_eq!(both[1].kind, "window");
        assert!(both.iter().all(|s| s.thumb.is_empty()));
        assert_eq!(source_views(SOURCE_MONITOR).len(), 1);
        assert_eq!(source_views(SOURCE_WINDOW).len(), 1);
        assert!(source_views(0).is_empty());
    }

    #[test]
    fn pipewire_formats_map_to_memory_order() {
        assert_eq!(
            order_for(VideoFormat::RGBx),
            Some(crate::media_shell::pixels::Order::Rgbx)
        );
        assert_eq!(
            order_for(VideoFormat::RGBA),
            Some(crate::media_shell::pixels::Order::Rgbx)
        );
        assert_eq!(
            order_for(VideoFormat::BGRx),
            Some(crate::media_shell::pixels::Order::Bgrx)
        );
        assert_eq!(
            order_for(VideoFormat::BGRA),
            Some(crate::media_shell::pixels::Order::Bgrx)
        );
        assert_eq!(
            order_for(VideoFormat::xRGB),
            Some(crate::media_shell::pixels::Order::Xrgb)
        );
        assert_eq!(
            order_for(VideoFormat::ARGB),
            Some(crate::media_shell::pixels::Order::Xrgb)
        );
        assert_eq!(
            order_for(VideoFormat::xBGR),
            Some(crate::media_shell::pixels::Order::Xbgr)
        );
        assert_eq!(
            order_for(VideoFormat::ABGR),
            Some(crate::media_shell::pixels::Order::Xbgr)
        );
        assert_eq!(order_for(VideoFormat::I420), None);
    }

    /// Lower-layer live verification without the portal picker. Start a colour-bar
    /// `videotestsrc` in BGRx, put its node id in `SONA_TEST_PIPEWIRE_NODE`, and run
    /// this explicitly. This connects to the user's normal daemon; production captures
    /// use the portal's restricted remote fd instead.
    #[test]
    #[ignore = "needs an external PipeWire video source"]
    fn pipewire_node_capture_smoke() {
        let node: u32 = std::env::var("SONA_TEST_PIPEWIRE_NODE")
            .expect("set SONA_TEST_PIPEWIRE_NODE")
            .parse()
            .expect("SONA_TEST_PIPEWIRE_NODE is numeric");
        let runtime = std::env::var("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR is set");
        let socket = format!("{runtime}/pipewire-0");
        let fd: std::os::fd::OwnedFd = std::os::unix::net::UnixStream::connect(socket)
            .expect("connect to the PipeWire daemon")
            .into();
        let serial = std::env::var("SONA_TEST_PIPEWIRE_SERIAL")
            .ok()
            .map(|value| value.parse().expect("SONA_TEST_PIPEWIRE_SERIAL is numeric"));
        let stream = pw::spawn(fd, node, serial, (320, 240)).expect("spawn PipeWire");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let raw = loop {
            if let Some(frame) = stream.inbox.lock().expect("frame inbox").take() {
                break frame;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "PipeWire produced no frame within 10 seconds"
            );
            if stream.thread.is_finished() {
                panic!(
                    "PipeWire thread ended before producing a frame: {:?}",
                    stream.thread.join()
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        };
        eprintln!(
            "captured node {node}: {}×{} as {:?}, {} bytes",
            raw.width,
            raw.height,
            raw.order,
            raw.pixels.len()
        );
        assert_eq!(raw.pixels.len(), raw.width * raw.height * 4);
        let distinct: std::collections::HashSet<_> = raw
            .pixels
            .chunks_exact(4)
            .step_by(11)
            .map(|px| (px[0], px[1], px[2], px[3]))
            .collect();
        eprintln!("sampled {} distinct pixel values", distinct.len());
        eprintln!("first pixel bytes: {:?}", &raw.pixels[..4]);
        let mut quads: Vec<_> = distinct.iter().copied().collect();
        quads.sort_unstable();
        eprintln!(
            "first distinct pixel quads: {:?}",
            &quads[..quads.len().min(16)]
        );
        assert_eq!(
            raw.order,
            crate::media_shell::pixels::Order::Bgrx,
            "the colour-bar source is required to negotiate BGRx"
        );
        for (name, px) in [
            ("red", (0, 0, 255, 255)),
            ("green", (0, 255, 0, 255)),
            ("blue", (255, 0, 0, 255)),
        ] {
            assert!(
                distinct.contains(&px),
                "BGRx memory does not contain the {name} colour bar as {px:?}"
            );
        }
        let converted = screen_to_i420(&raw.pixels, raw.width, raw.height, raw.order, 1920)
            .expect("raw frame converts to I420");
        assert!(converted.valid());
        eprintln!(
            "first I420 samples: y={} u={} v={}",
            converted.i420[0],
            converted.i420[converted.width * converted.height],
            converted.i420[converted.width * converted.height * 5 / 4]
        );
        assert!(
            distinct.len() > 16,
            "the test source did not produce image detail"
        );
        let _ = stream.control.send(pw::Control::Quit);
        match stream.thread.join() {
            Ok(Ok(())) => {}
            other => panic!("PipeWire shutdown failed: {other:?}"),
        }
    }

    /// Live KDE/portal verification. Run explicitly with:
    /// `cargo test --lib wayland_portal_capture_smoke -- --ignored --nocapture`.
    /// It opens the real system picker; choose one monitor before the harness timeout.
    #[test]
    #[ignore = "opens the real desktop portal picker"]
    fn wayland_portal_capture_smoke() {
        if !active() {
            eprintln!("not a Wayland session; live portal smoke test skipped");
            return;
        }
        let portal = ScreenCast::new().expect("portal connects");
        let (_session, node, picked) = portal
            .pick_stream(SOURCE_MONITOR, &|| false)
            .expect("pick a monitor in the system dialog");
        eprintln!(
            "portal picked node {node}, serial {:?}, source {:?}, size {:?}",
            picked.pipewire_serial, picked.source_type, picked.size
        );
        let fd = portal
            .open_pipewire_remote(&_session)
            .expect("open the PipeWire remote");
        let size = picked
            .size
            .and_then(|(w, h)| (w > 0 && h > 0).then_some((w as u32, h as u32)))
            .unwrap_or((1920, 1080));
        let stream = pw::spawn(fd, node, picked.pipewire_serial, size).expect("spawn PipeWire");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let raw = loop {
            if let Some(frame) = stream.inbox.lock().expect("frame inbox").take() {
                break frame;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "PipeWire produced no frame within 15 seconds"
            );
            assert!(
                !stream.thread.is_finished(),
                "PipeWire thread ended before producing a frame"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        eprintln!(
            "captured {}×{} as {:?}, {} bytes",
            raw.width,
            raw.height,
            raw.order,
            raw.pixels.len()
        );
        assert!(raw.width >= 16 && raw.height >= 16);
        assert_eq!(raw.pixels.len(), raw.width * raw.height * 4);

        let mut distinct = std::collections::HashSet::new();
        let mut nonzero = 0usize;
        for px in raw.pixels.chunks_exact(4).step_by(17) {
            distinct.insert((px[0], px[1], px[2], px[3]));
            if px.iter().any(|byte| *byte != 0) {
                nonzero += 1;
            }
        }
        eprintln!(
            "sampled {} nonzero pixels, {} distinct values",
            nonzero,
            distinct.len()
        );
        assert!(nonzero > 100, "captured pixels are effectively black");
        assert!(
            distinct.len() > 16,
            "captured pixels do not look like a desktop"
        );

        let converted = screen_to_i420(&raw.pixels, raw.width, raw.height, raw.order, 1920)
            .expect("raw frame converts to I420");
        assert!(converted.valid());

        let _ = stream.control.send(pw::Control::Quit);
        match stream.thread.join() {
            Ok(Ok(())) => {}
            other => panic!("PipeWire shutdown failed: {other:?}"),
        }
    }

    #[test]
    fn pipewire_zero_stride_means_densely_packed() {
        assert_eq!(pw::stride_or_dense(1280, 307200, 240), Some(1280));
        assert_eq!(pw::stride_or_dense(0, 307200, 240), Some(1280));
        assert_eq!(pw::stride_or_dense(-1, 307200, 240), None);
        assert_eq!(pw::stride_or_dense(0, 0, 240), None);
        assert_eq!(pw::stride_or_dense(0, 307200, 0), None);
    }

    #[test]
    fn strided_frames_are_copied_tightly() {
        let (w, h, stride) = (2usize, 2usize, 12usize);
        let mut data = vec![0u8; stride * h];
        for y in 0..h {
            for x in 0..w {
                let at = y * stride + x * 4;
                data[at..at + 4].copy_from_slice(&[x as u8, y as u8, 9, 255]);
            }
        }
        let copied = pw::copy_tightly_packed(&data, w, h, stride, 0, data.len()).unwrap();
        assert_eq!(copied.len(), w * h * 4);
        assert_eq!(&copied[0..4], &[0, 0, 9, 255]);
        assert_eq!(&copied[8..12], &[0, 1, 9, 255]);
        let needed = stride * (h - 1) + w * 4;
        assert!(pw::copy_tightly_packed(&data, w, h, stride, 0, needed - 1).is_none());
        assert!(pw::copy_tightly_packed(&data, w, h, w * 4 - 1, 0, data.len()).is_none());
    }
}
