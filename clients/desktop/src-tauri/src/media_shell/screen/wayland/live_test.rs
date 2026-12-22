//! A real compositor, a real portal, a real PipeWire: ignored, and only ever run on a
//! Wayland session made for it (its own bus, its own PipeWire), because the desktop's
//! share dialog comes up and somebody or something has to answer it.
//!
//! `SONA_LIVE_DIR=/some/dir cargo test --lib -- --ignored --nocapture wayland::live_test`

use super::*;
use std::sync::atomic::AtomicU32;

fn on_the_runtime<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(f)
}

fn env<T: std::str::FromStr>(name: &str, default: T) -> T {
    let set = std::env::var(name).ok().and_then(|v| v.parse().ok());
    set.unwrap_or(default)
}

fn save(name: &str, frame: &RawFrame) {
    let Ok(dir) = std::env::var("SONA_LIVE_DIR") else {
        return;
    };
    let (r, g, b) = frame.order.offsets();
    let rgb: Vec<u8> = frame
        .pixels
        .chunks_exact(4)
        .flat_map(|p| [p[r], p[g], p[b]])
        .collect();
    let mut ppm = format!("P6 {} {} 255\n", frame.width, frame.height).into_bytes();
    ppm.extend(rgb);
    std::fs::write(format!("{dir}/{name}.ppm"), ppm).expect("save the picture");
}

/// Choose something, take its frames for `SONA_LIVE_SECS`, and let go. Prints what came:
/// each size a picture arrives in is saved, for whoever put the picture on the screen to
/// check. Ending it from the desktop's side in the meantime must be reported as that.
#[test]
#[ignore = "opens the desktop's share dialog"]
fn a_granted_source_is_captured_until_it_is_let_go() {
    on_the_runtime(async {
        assert!(matches!(picker().await, Picker::Desktop));
        let granted = pick().await.expect("no error").expect("something chosen");
        eprintln!("granted: {} {}", granted.kind, granted.detail);
        assert!(!granted.thumb.is_empty(), "no first picture");
        claim(granted.id).expect("claimed");
        assert!(pick().await.is_err(), "a second question during a share");
        let frames = slot().frames(granted.id).expect("held");
        let secs: u64 = env("SONA_LIVE_SECS", 5);
        let (from, mut seen, mut sizes, mut n) = (Instant::now(), 0, Vec::new(), 0u32);
        let mut second = (Instant::now(), 0);
        let mut last: Option<Arc<RawFrame>> = None;
        let keep = |f: Option<Arc<RawFrame>>| {
            if let Some(f) = f {
                save(&format!("last-{}x{}", f.width, f.height), &f);
            }
        };
        let end = loop {
            if from.elapsed() > Duration::from_secs(secs) {
                break None;
            }
            match frames.newer(seen, Duration::from_millis(100)) {
                Ok(Some((seq, f))) => {
                    (seen, n) = (seq, n + 1);
                    if !sizes.contains(&(f.width, f.height)) {
                        keep(last.take());
                        sizes.push((f.width, f.height));
                        eprintln!("{:.2?}: {}×{}", from.elapsed(), f.width, f.height);
                    }
                    last = Some(f);
                }
                Ok(None) => {}
                Err(end) => break Some(end),
            }
            if second.0.elapsed() >= Duration::from_secs(1) {
                eprintln!("{:.1?}: {} frames", from.elapsed(), n - second.1);
                second = (Instant::now(), n);
            }
        };
        eprintln!("{:.2?}: over ({end:?}), {n} frames", from.elapsed());
        keep(last);
        assert!(n > 0);
        if let Ok(want) = std::env::var("SONA_LIVE_END") {
            assert_eq!(format!("{end:?}"), want);
        }
        let let_go = Instant::now();
        release();
        while frames.end().is_none() {
            assert!(let_go.elapsed() < Duration::from_secs(3), "never let go");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(claim(granted.id).is_err());
        tokio::time::sleep(Duration::from_secs(1)).await; // the goodbye to the portal
    });
}

/// The dialog is up and the share dialog in the app closes: the question is taken back.
#[test]
#[ignore = "opens the desktop's share dialog; nobody may answer it"]
fn a_question_is_taken_back() {
    on_the_runtime(async {
        let asked = tokio::spawn(pick());
        tokio::time::sleep(Duration::from_secs(env("SONA_LIVE_SECS", 4))).await;
        assert!(!asked.is_finished(), "somebody answered");
        let at = Instant::now();
        release_unclaimed();
        assert!(matches!(asked.await.expect("no panic"), Ok(None)));
        assert!(at.elapsed() < Duration::from_secs(1));
        tokio::time::sleep(Duration::from_secs(1)).await;
    });
}

/// The capture as the encoder drives it: the rate it asks for, a new width while the
/// picture may be at rest, and a second media session (a call that resumed) that finds the
/// grant still there and a picture at once, with no second dialog.
#[test]
#[ignore = "opens the desktop's share dialog"]
fn a_capture_follows_what_it_is_asked_and_a_resumed_one_goes_on() {
    use crate::media_shell::{SlotSource, UiChannel};
    use client_core::media::{CaptureAsk, VideoSource};

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let granted = rt.block_on(pick()).expect("no error").expect("chosen");
    super::super::claim_source(ScreenTarget::Screen(granted.id)).expect("claimed");
    super::super::set_screen_target(ScreenTarget::Screen(granted.id));
    let ask = Arc::new(AtomicU32::new(0));
    let asked = |width, fps| ask.store(CaptureAsk { width, fps }.pack(), Ordering::Relaxed);
    let session = || SlotSource::screen(UiChannel::default(), ask.clone());
    // Poll as the engine does; the frames that came and the last one's width.
    let run = |src: &mut SlotSource, secs: f32| {
        let (from, mut n, mut width) = (Instant::now(), 0, 0);
        let mut first = None;
        while from.elapsed().as_secs_f32() < secs {
            if let Some(f) = src.frame() {
                first.get_or_insert(from.elapsed());
                (n, width) = (n + 1, f.width);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        (n as f32 / secs, width, first)
    };
    let mut src = session();
    for (width, fps) in [(1920, 30), (1280, 20), (960, 6), (1920, 30)] {
        asked(width, fps);
        let (rate, got, first) = run(&mut src, 3.0);
        eprintln!("asked {width} wide at {fps}: {rate:.1} a second, {got} wide, first {first:?}");
        assert!(got > 0 && got <= width as usize, "a frame of the new width");
        assert!(rate <= fps as f32 * 1.35, "no more than asked");
    }
    drop(src);
    std::thread::sleep(Duration::from_secs(3)); // longer than a capture thread lingers
                                                // And again after a new beginning, which throws away the frame that was waiting: on a
                                                // screen at rest no other would come.
    let mut src = session();
    for what in ["resumed", "begun again"] {
        src.begin();
        let (_, got, first) = run(&mut src, 1.0);
        eprintln!("{what}: first frame after {first:?}, {got} wide");
        assert!(first.is_some_and(|t| t < Duration::from_millis(500)));
    }
    release();
    std::thread::sleep(Duration::from_secs(1));
}
