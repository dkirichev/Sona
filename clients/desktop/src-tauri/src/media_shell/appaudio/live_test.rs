//! Per-application capture against a real sound server: `#[ignore]`d and opt-in.
//!
//! It plays two tones, and on an ordinary desktop they would come out of the speakers,
//! so it only runs with `SONA_APPAUDIO_LIVE=1` and is meant for the private, silent
//! PipeWire that `scripts/local-e2e/up.sh` starts:
//!
//! ```sh
//! XDG_RUNTIME_DIR=<rig>/aud/run PULSE_COOKIE=<rig>/aud/home/.config/pulse/cookie \
//!   SONA_APPAUDIO_LIVE=1 cargo test --lib -- --ignored --nocapture appaudio::live
//! ```
//!
//! What it holds the capture to is the property the whole feature rests on: a share of
//! one application carries that application **and nothing else — above all not the
//! microphone**. A 440 Hz player is shared; an 880 Hz player is wired into the rig's
//! microphone. 880 Hz must never appear, including in the moments after the shared
//! player is killed, which is exactly when a session manager goes looking for
//! something else to connect a capture to.

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use client_core::media::SCREEN_AUDIO_SAMPLES;

use super::*;

/// Strength of `freq` in interleaved stereo `pcm` (left channel), as an amplitude.
///
/// Hann-windowed, and that is not a nicety. Over a 20 ms frame a full-scale 440 Hz tone
/// measured with a bare rectangular window reads about 3 % at 880 Hz — pure spectral
/// leakage — which is the same size as the fault this test exists to catch. The first
/// version of the assertion below fired on exactly that.
fn tone_level(pcm: &[i16], freq: f64) -> f64 {
    let n = pcm.len() / 2;
    let (mut re, mut im, mut gain) = (0.0, 0.0, 0.0);
    for (i, pair) in pcm.chunks_exact(2).enumerate() {
        let w = 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / n.max(1) as f64).cos();
        let a = std::f64::consts::TAU * freq * i as f64 / 48_000.0;
        re += w * pair[0] as f64 * a.cos();
        im += w * pair[0] as f64 * a.sin();
        gain += w;
    }
    2.0 * (re * re + im * im).sqrt() / gain.max(1.0)
}

fn wav(freq: f64, secs: usize) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("sona-appaudio-{freq}.wav"));
    let n = 48_000 * secs;
    let mut f = std::fs::File::create(&path).unwrap();
    let data = (n * 4) as u32;
    f.write_all(b"RIFF").unwrap();
    f.write_all(&(36 + data).to_le_bytes()).unwrap();
    f.write_all(b"WAVEfmt ").unwrap();
    f.write_all(&16u32.to_le_bytes()).unwrap();
    f.write_all(&1u16.to_le_bytes()).unwrap(); // PCM
    f.write_all(&2u16.to_le_bytes()).unwrap();
    f.write_all(&48_000u32.to_le_bytes()).unwrap();
    f.write_all(&192_000u32.to_le_bytes()).unwrap();
    f.write_all(&4u16.to_le_bytes()).unwrap();
    f.write_all(&16u16.to_le_bytes()).unwrap();
    f.write_all(b"data").unwrap();
    f.write_all(&data.to_le_bytes()).unwrap();
    let mut body = Vec::with_capacity(n * 4);
    for i in 0..n {
        let v = (8000.0 * (std::f64::consts::TAU * freq * i as f64 / 48_000.0).sin()) as i16;
        body.extend_from_slice(&v.to_le_bytes());
        body.extend_from_slice(&v.to_le_bytes());
    }
    f.write_all(&body).unwrap();
    path
}

/// A tone player that is **not** a child of this process — a child's audio is ours as
/// far as the list is concerned, and is rightly never offered.
struct Player(u32);

impl Player {
    fn start(name: &str, freq: f64) -> Player {
        let out = Command::new("sh")
            .arg("-c")
            .arg(format!(
                "setsid paplay --client-name={name} {} >/dev/null 2>&1 & echo $!",
                wav(freq, 60).display()
            ))
            .stderr(Stdio::null())
            .output()
            .expect("sh and paplay are needed for this test");
        Player(
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse()
                .expect("the player did not start"),
        )
    }

    fn kill(&mut self) {
        if self.0 != 0 {
            let _ = Command::new("kill").arg(self.0.to_string()).status();
            self.0 = 0;
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Read the mix for `span` at the engine's cadence, returning everything it produced.
fn listen(reader: &mut Reader, span: Duration) -> Vec<i16> {
    let mut all = Vec::new();
    let started = Instant::now();
    let mut tick = 0u32;
    while started.elapsed() < span {
        let mut frame = [0i16; SCREEN_AUDIO_SAMPLES];
        if reader.read(&mut frame) {
            all.extend_from_slice(&frame);
        }
        tick += 1;
        let due = started + Duration::from_millis(20) * tick;
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
    }
    all
}

#[test]
#[ignore = "plays tones into the sound server; needs SONA_APPAUDIO_LIVE=1 and a private rig"]
fn a_shared_application_is_all_that_is_shared_and_never_the_microphone() {
    if std::env::var("SONA_APPAUDIO_LIVE").is_err() {
        eprintln!("skipped: set SONA_APPAUDIO_LIVE=1 (and point it at a private sound server)");
        return;
    }
    let mut shared = Player::start("SonaTestShared", 440.0);
    let _other = Player::start("SonaTestOther", 880.0);
    std::thread::sleep(Duration::from_millis(800));
    // Put the other player on the microphone, so that "fell back to the default
    // source" is audible as 880 Hz instead of being indistinguishable from silence.
    for ch in ["FL", "FR"] {
        let _ = Command::new("pw-link")
            .arg(format!("SonaTestOther:output_{ch}"))
            .arg(format!("sona-test-source:input_{ch}"))
            .status();
    }

    let flag = Arc::new(AtomicBool::new(false));
    bind(flag.clone());
    let offered = list();
    assert!(offered.supported, "{:?}", offered.reason);
    eprintln!("offered: {:#?}", offered.apps);
    let id_of = |name: &str| {
        offered
            .apps
            .iter()
            .find(|a| a.name == name)
            .unwrap_or_else(|| panic!("{name} is playing and was not offered"))
            .id
            .clone()
    };
    let (shared_id, other_id) = (id_of("SonaTestShared"), id_of("SonaTestOther"));
    assert!(
        !offered
            .apps
            .iter()
            .any(|a| a.id.starts_with(&format!("{}:", std::process::id()))),
        "this process was offered as something to share"
    );

    // ── One application: it, and only it ──
    set_apps(vec![shared_id.clone()]).unwrap();
    assert!(
        flag.load(Ordering::Relaxed),
        "ticking an application turns the track on"
    );
    let mut reader = Reader::new();
    let pcm = listen(&mut reader, Duration::from_secs(2));
    let (want, leak) = (tone_level(&pcm, 440.0), tone_level(&pcm, 880.0));
    eprintln!(
        "one app: {} samples, 440 Hz {want:.0}, 880 Hz {leak:.0}",
        pcm.len()
    );
    assert!(
        pcm.len() > 48_000 * 2,
        "under a second of audio in two: {}",
        pcm.len()
    );
    assert!(
        want > 6000.0,
        "the shared application is barely there: {want:.0}"
    );
    assert!(
        leak < 100.0,
        "something that was not shared is in the share: {leak:.0}"
    );

    // ── A second one, ticked mid-share ──
    set_apps(vec![shared_id.clone(), other_id.clone()]).unwrap();
    let pcm = listen(&mut reader, Duration::from_secs(2));
    let tail = &pcm[pcm.len() / 2..];
    let (a, b) = (tone_level(tail, 440.0), tone_level(tail, 880.0));
    eprintln!("two apps: 440 Hz {a:.0}, 880 Hz {b:.0}");
    assert!(
        a > 6000.0 && b > 6000.0,
        "both should be in the mix: {a:.0} / {b:.0}"
    );

    // ── And unticked again ──
    set_apps(vec![shared_id.clone()]).unwrap();
    let pcm = listen(&mut reader, Duration::from_secs(2));
    let tail = &pcm[pcm.len() / 2..];
    assert!(
        tone_level(tail, 880.0) < 100.0,
        "an unticked application is still being sent"
    );

    // ── The shared application dies. Whatever the server does next, the microphone
    //    (880 Hz) must not reach the mix — not for one frame. ──
    shared.kill();
    let pcm = listen(&mut reader, Duration::from_secs(5));
    let worst = pcm
        .chunks(SCREEN_AUDIO_SAMPLES)
        .map(|f| tone_level(f, 880.0))
        .fold(0.0, f64::max);
    eprintln!(
        "after the application exited: {} samples came out, loudest 880 Hz frame {worst:.0}",
        pcm.len()
    );
    assert!(
        worst < 200.0,
        "the microphone was sent in place of an application that had exited ({worst:.0})"
    );
    let now = list();
    assert!(
        !now.apps.iter().any(|a| a.id == shared_id),
        "an application that exited is still listed: {:#?}",
        now.apps
    );
    assert!(
        !flag.load(Ordering::Relaxed),
        "nothing is ticked any more, and the audio track is still on"
    );

    stopped();
}
