//! The short sounds of a call: a camera came on, a screen is shared, a microphone was muted or is
//! live again.
//!
//! They are mixed into the call's own playout ([`super::aux_share::Mixdown`]) and not played by
//! the page, for three reasons: they come out of the speaker or headset the call uses, not the
//! system's default; they are in the echo canceller's reference, so nobody else in the call
//! hears this device's through its microphone; and on Android a page is silent during a call.
//!
//! Each is its own small phrase, told apart without looking: two high notes for a camera, three
//! lower ones for a screen, a short step down for muted and the same step up for live.

use std::f32::consts::PI;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use client_core::call::{SAMPLES_PER_FRAME, SAMPLE_RATE};

use super::aux_share::VoiceFrame;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cue {
    /// A camera came on.
    Camera,
    /// A screen is shared.
    Screen,
    /// Somebody muted their microphone.
    Muted,
    /// And live again.
    Live,
}

/// One struck note: how high, when it begins, how long it rings (seconds), how loud (of 1).
type Note = (f32, f32, f32, f32);

impl Cue {
    const ALL: [Cue; 4] = [Cue::Camera, Cue::Screen, Cue::Muted, Cue::Live];

    fn notes(self) -> &'static [Note] {
        match self {
            Cue::Camera => &[(659.25, 0.0, 0.22, 0.15), (987.77, 0.10, 0.34, 0.15)],
            Cue::Screen => &[
                (392.0, 0.0, 0.24, 0.17),
                (523.25, 0.11, 0.24, 0.17),
                (659.25, 0.22, 0.42, 0.17),
            ],
            Cue::Muted => &[(523.25, 0.0, 0.09, 0.11), (349.23, 0.07, 0.15, 0.12)],
            Cue::Live => &[(349.23, 0.0, 0.09, 0.12), (523.25, 0.07, 0.15, 0.11)],
        }
    }

    /// Its samples. Worked out by the first [`Player::play`], never in an audio callback.
    fn wave(self) -> &'static [i16] {
        static WAVES: LazyLock<[Vec<i16>; 4]> = LazyLock::new(|| Cue::ALL.map(render));
        &WAVES[self as usize]
    }
}

/// A bell more than a test tone: a fast soft attack, a long decay, a quiet octave on top.
fn render(cue: Cue) -> Vec<i16> {
    let rate = SAMPLE_RATE as f32;
    let notes = cue.notes();
    let end = notes.iter().map(|n| n.1 + n.2).fold(0.0, f32::max);
    let mut sum = vec![0f32; (end * rate) as usize];
    for &(freq, start, dur, gain) in notes {
        let from = (start * rate) as usize;
        let len = (dur * rate) as usize;
        for (k, out) in sum[from..].iter_mut().take(len).enumerate() {
            let t = k as f32 / rate;
            // In within 6 ms, and out over the last 10: neither end is a click.
            let edge = (t / 0.006).min((dur - t) / 0.010).clamp(0.0, 1.0);
            let ring = (-5.0 * t / dur).exp();
            let turn = 2.0 * PI * freq * t;
            *out += gain * edge * ring * (turn.sin() + 0.2 * (2.0 * turn).sin());
        }
    }
    sum.into_iter().map(|s| (s * 32767.0) as i16).collect()
}

/// The same sound is not begun again this soon after it began: a camera changed for another
/// goes off and on, and two people may press in the same moment.
const AGAIN: Duration = Duration::from_millis(1200);
/// One that has waited this long is of a moment gone by: no sound device was open to play it.
/// (Longer than the ones before it can take.)
const STALE: Duration = Duration::from_millis(1500);
/// Waiting behind the one that plays. More at once would tell nobody anything.
const WAITING: usize = 2;

struct Playing {
    /// The first is being played, from `at` on.
    queue: Vec<(Cue, Instant)>,
    at: usize,
    begun: [Option<Instant>; 4],
}

/// What waits to be heard, between whoever has news and the playout.
pub(crate) struct Player(Mutex<Playing>);

/// The app's: at most one call has the sound devices.
pub(crate) static CUES: Player = Player::new();

impl Player {
    pub(crate) const fn new() -> Player {
        Player(Mutex::new(Playing {
            queue: Vec::new(),
            at: 0,
            begun: [None; 4],
        }))
    }

    pub(crate) fn play(&self, cue: Cue) {
        self.play_asked(cue, Instant::now());
    }

    /// [`Player::play`], asked for at `now`.
    fn play_asked(&self, cue: Cue, now: Instant) {
        cue.wave(); // (worked out here, not in the callback)
        let mut p = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let begun = &mut p.begun[cue as usize];
        if begun.is_some_and(|at| now.saturating_duration_since(at) < AGAIN)
            && matches!(cue, Cue::Camera | Cue::Screen)
        {
            return;
        }
        *begun = Some(now);
        // Muted and live again in quick turns: the last press is the one that counts.
        if matches!(cue, Cue::Muted | Cue::Live) {
            let playing = usize::from(p.at > 0);
            let mut n = 0;
            p.queue.retain(|(waits, _)| {
                n += 1;
                n <= playing || !matches!(waits, Cue::Muted | Cue::Live)
            });
        }
        if p.queue.len() <= WAITING {
            p.queue.push((cue, now));
        }
    }

    /// The next 20 ms, or `None` while there is nothing to hear.
    pub(crate) fn step(&self) -> Option<VoiceFrame> {
        let mut p = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if p.at == 0 {
            p.queue.retain(|(_, asked)| asked.elapsed() <= STALE);
        }
        let wave = p.queue.first()?.0.wave();
        let mut out = [0i16; SAMPLES_PER_FRAME];
        for (o, s) in out.iter_mut().zip(&wave[p.at..]) {
            *o = *s;
        }
        p.at += SAMPLES_PER_FRAME;
        if p.at >= wave.len() {
            p.queue.remove(0);
            p.at = 0;
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::audio::aux_share::Mixdown;
    use crate::audio::{probe, FrameRing};

    fn player() -> &'static Player {
        Box::leak(Box::new(Player::new()))
    }

    fn whole(p: &Player) -> Vec<i16> {
        std::iter::from_fn(|| p.step()).flatten().collect()
    }

    /// How much of `freq` is in `wave`.
    fn power(wave: &[i16], freq: f32) -> f32 {
        let (mut re, mut im) = (0.0, 0.0);
        for (k, s) in wave.iter().enumerate() {
            let turn = 2.0 * PI * freq * k as f32 / SAMPLE_RATE as f32;
            re += *s as f32 * turn.cos();
            im += *s as f32 * turn.sin();
        }
        (re * re + im * im).sqrt() / wave.len() as f32
    }

    #[test]
    fn each_sound_is_short_soft_ends_in_silence_and_is_like_no_other() {
        for cue in Cue::ALL {
            let wave = cue.wave();
            let ms = wave.len() * 1000 / SAMPLE_RATE as usize;
            assert!((150..=700).contains(&ms), "{cue:?} takes {ms} ms");
            let peak = wave.iter().map(|s| s.unsigned_abs()).max().unwrap();
            assert!((2_000..=9_000).contains(&peak), "{cue:?} peaks at {peak}");
            assert!(wave[0].abs() < 50 && wave[wave.len() - 1].abs() < 50);
        }
        let (camera, screen) = (Cue::Camera.wave(), Cue::Screen.wave());
        assert!(power(camera, 987.77) > 5.0 * power(screen, 987.77));
        assert!(power(screen, 392.0) > 5.0 * power(camera, 392.0));
        // Muted steps down, live steps up.
        let half = |c: Cue, last: bool| {
            let (a, b) = c.wave().split_at(c.wave().len() / 3);
            let part = if last { b } else { a };
            power(part, 523.25) / power(part, 349.23)
        };
        assert!(half(Cue::Muted, false) > half(Cue::Muted, true));
        assert!(half(Cue::Live, false) < half(Cue::Live, true));
    }

    #[test]
    fn it_is_heard_over_a_voice_and_when_nobody_speaks_and_only_once() {
        let play = FrameRing::new(24, &probe::PLAY_PUSH, &probe::PLAY_DROP);
        let aux = FrameRing::new(24, &probe::AUX_PUSH, &probe::AUX_DROP);
        let (starving, cues) = (AtomicBool::new(true), player());
        let mut mix = Mixdown::new(cues);
        let mut pass = |voice: bool| {
            if voice {
                play.push([100; SAMPLES_PER_FRAME]);
            }
            mix.begin(&play, &aux, SAMPLES_PER_FRAME as u64, 1, &starving);
            let step = mix.step(&play, &aux, &starving, true);
            step.map(|s| s.samples(1.0).map(|s| s as i16).collect::<Vec<_>>())
        };
        assert!(pass(false).is_none(), "nothing to play, nothing played");
        cues.play(Cue::Camera);
        let alone: Vec<i16> = std::iter::from_fn(|| pass(false)).flatten().collect();
        let wave = Cue::Camera.wave();
        assert_eq!(&alone[..wave.len()], wave);
        for _ in 0..10 {
            pass(true);
        }
        cues.play(Cue::Screen);
        let over: Vec<i16> = (0..5).filter_map(|_| pass(true)).flatten().collect();
        let screen = Cue::Screen.wave();
        assert!(over.iter().zip(screen).all(|(o, s)| *o == *s + 100));
    }

    #[test]
    fn a_camera_changed_for_another_sounds_once_and_the_last_press_of_mute_counts() {
        let (p, now) = (player(), Instant::now());
        p.play_asked(Cue::Camera, now);
        p.play_asked(Cue::Camera, now + Duration::from_millis(400));
        assert_eq!(
            whole(p).len().div_ceil(SAMPLES_PER_FRAME),
            frames(Cue::Camera)
        );
        for cue in [Cue::Muted, Cue::Live, Cue::Muted, Cue::Live] {
            p.play(cue);
        }
        assert_eq!(whole(p).len(), frames(Cue::Live) * SAMPLES_PER_FRAME);
    }

    fn frames(cue: Cue) -> usize {
        cue.wave().len().div_ceil(SAMPLES_PER_FRAME)
    }

    /// Mute pressed while no sound device was open is not heard when one opens.
    #[test]
    fn a_sound_nobody_could_play_in_time_is_not_played_later() {
        let p = player();
        p.play_asked(
            Cue::Muted,
            Instant::now() - STALE - Duration::from_millis(1),
        );
        assert!(p.step().is_none());
        p.play(Cue::Live);
        assert!(p.step().is_some());
    }
}
