//! Whether somebody is speaking, told from the sound itself: a call screen lights the tile
//! of whoever is heard, and of us when our microphone is.
//!
//! One [`SpeakingMeter`] per voice, fed one 20 ms frame per tick — a member's as it leaves
//! their queue for the mix, before the listener's volume, so the light goes with what the
//! speaker plays; ours as it leaves the microphone's processing. It answers only when the
//! answer changes, and says nothing about the sound beyond "speaking" and "not": this never
//! leaves the device, and what the page is told is what an ear in the room would know.
//!
//! The rule is a level gate over the voice's own background. A frame counts as voice when it
//! is above [`OPEN_DBFS`] and [`OVER_FLOOR_DB`] above the quietest the voice has lately been
//! (a fan, a street, a hum that never pauses is background after a few seconds; speech
//! pauses, so its background is what lies between the words). Three such ticks light it
//! ([`ATTACK_TICKS`]: a key press does not), and [`RELEASE_TICKS`] without one put it out, so
//! it stays lit across the gaps between words. Together they bound how often it can change:
//! never more than about five times a second, however the sound behaves.

/// The least level, RMS over a frame, taken for a voice.
const OPEN_DBFS: f32 = -48.0;
/// How far above the voice's own background a frame has to be.
const OVER_FLOOR_DB: f32 = 9.0;
/// The background is never taken for louder than this: a voice (or a tone) that never pauses
/// is still a voice when it is well above what a room sounds like.
const FLOOR_MAX_DBFS: f32 = -38.0;
/// Nor for quieter: digital silence is not a reason to light up at a whisper.
const FLOOR_MIN_DBFS: f32 = -66.0;
/// How fast the background is believed to rise, per tick (3 dB a second); it falls at once.
const FLOOR_RISE_DB: f32 = 0.06;
/// A lit voice holds on a little below what lit it, so a trailing word does not flicker.
const HOLD_DB: f32 = 4.0;
/// Ticks of voice in a row before it is lit (60 ms).
const ATTACK_TICKS: u32 = 3;
/// Ticks without voice before it goes out (360 ms).
const RELEASE_TICKS: u32 = 18;

/// The RMS level of a frame in dBFS (0 = full scale); digital silence is very low, not −∞.
pub fn level_dbfs(frame: &[i16]) -> f32 {
    if frame.is_empty() {
        return -120.0;
    }
    let sum: f64 = frame.iter().map(|&s| (s as f64) * (s as f64)).sum();
    let mean = sum / frame.len() as f64 / (32_768.0 * 32_768.0);
    (10.0 * mean.max(1e-12).log10()) as f32
}

/// One voice's "speaking / not speaking". See the module docs.
#[derive(Clone, Debug)]
pub struct SpeakingMeter {
    on: bool,
    /// Ticks in a row that counted as voice (while out) or did not (while lit).
    run: u32,
    floor: f32,
}

impl Default for SpeakingMeter {
    fn default() -> Self {
        SpeakingMeter {
            on: false,
            run: 0,
            floor: FLOOR_MIN_DBFS,
        }
    }
}

impl SpeakingMeter {
    /// Whether the voice is speaking, as last said.
    pub fn speaking(&self) -> bool {
        self.on
    }

    /// A tick with this frame. `Some` when the answer changed.
    pub fn frame(&mut self, frame: &[i16]) -> Option<bool> {
        let level = level_dbfs(frame);
        self.floor = if level < self.floor {
            level
        } else {
            (self.floor + FLOOR_RISE_DB).min(level)
        }
        .clamp(FLOOR_MIN_DBFS, FLOOR_MAX_DBFS);
        let open = OPEN_DBFS.max(self.floor + OVER_FLOOR_DB);
        self.tick(level >= if self.on { open - HOLD_DB } else { open })
    }

    /// A tick with nothing to hear: the queue ran dry, nobody is there.
    pub fn nothing(&mut self) -> Option<bool> {
        self.tick(false)
    }

    /// Not speaking, whatever was heard a moment ago: muted, or gone.
    pub fn off(&mut self) -> Option<bool> {
        self.run = 0;
        std::mem::take(&mut self.on).then_some(false)
    }

    fn tick(&mut self, voice: bool) -> Option<bool> {
        if voice == self.on {
            self.run = 0;
            return None;
        }
        self.run += 1;
        let wait = if self.on { RELEASE_TICKS } else { ATTACK_TICKS };
        if self.run < wait {
            return None;
        }
        self.run = 0;
        self.on = voice;
        Some(voice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::call::SAMPLES_PER_FRAME;

    /// A frame of a 430 Hz tone at `dbfs` RMS.
    fn tone(dbfs: f32) -> Vec<i16> {
        let amp = 32_768.0 * 10f32.powf(dbfs / 20.0) * std::f32::consts::SQRT_2;
        (0..SAMPLES_PER_FRAME)
            .map(|i| (amp * (i as f32 * 430.0 * std::f32::consts::TAU / 48_000.0).sin()) as i16)
            .collect()
    }

    /// Feed `ticks` of `frame`; the changes said, with the tick they came at.
    fn feed(m: &mut SpeakingMeter, frame: &[i16], ticks: usize) -> Vec<(usize, bool)> {
        (0..ticks)
            .filter_map(|i| m.frame(frame).map(|on| (i, on)))
            .collect()
    }

    #[test]
    fn the_level_of_a_frame_is_its_rms() {
        assert!((level_dbfs(&tone(-20.0)) + 20.0).abs() < 0.2);
        assert!(level_dbfs(&[0; 960]) <= -120.0);
        assert!(level_dbfs(&[]) <= -120.0);
    }

    #[test]
    fn a_voice_lights_after_a_moment_and_goes_out_after_a_pause() {
        let mut m = SpeakingMeter::default();
        assert_eq!(feed(&mut m, &[0; 960], 50), vec![], "silence says nothing");
        assert_eq!(feed(&mut m, &tone(-25.0), 50), vec![(2, true)]);
        assert!(m.speaking());
        // The gap between two words does not put it out.
        assert_eq!(feed(&mut m, &[0; 960], 10), vec![]);
        assert_eq!(feed(&mut m, &tone(-25.0), 10), vec![]);
        // A pause does.
        assert_eq!(feed(&mut m, &[0; 960], 40), vec![(17, false)]);
        assert!(!m.speaking());
    }

    #[test]
    fn a_click_and_a_quiet_room_are_not_speech() {
        let mut m = SpeakingMeter::default();
        for _ in 0..20 {
            assert_eq!(feed(&mut m, &tone(-20.0), 2), vec![], "a key press");
            assert_eq!(feed(&mut m, &tone(-60.0), 8), vec![], "the room");
        }
    }

    /// A fan at −44 dBFS is loud enough to be a quiet voice: it may light once, and is
    /// background within seconds — while somebody speaking over it is still heard.
    #[test]
    fn a_hum_that_never_pauses_becomes_background() {
        let mut m = SpeakingMeter::default();
        feed(&mut m, &tone(-44.0), 750);
        assert!(!m.speaking(), "still lit after 15 s of a steady hum");
        assert_eq!(feed(&mut m, &tone(-44.0), 1500), vec![]);
        assert_eq!(feed(&mut m, &tone(-25.0), 10), vec![(2, true)]);
        assert_eq!(feed(&mut m, &tone(-44.0), 40).len(), 1, "and it goes out");
        assert!(!m.speaking());
    }

    /// A voice that does not pause for a minute is still a voice.
    #[test]
    fn a_long_unbroken_voice_stays_lit() {
        let mut m = SpeakingMeter::default();
        assert_eq!(feed(&mut m, &tone(-20.0), 3000), vec![(2, true)]);
    }

    /// Whatever the sound does, the page hears of a handful of changes a second at most.
    #[test]
    fn changes_are_bounded_however_the_sound_behaves() {
        let (loud, none) = (tone(-20.0), [0i16; 960]);
        for (up, down) in [(1, 1), (3, 18), (4, 19), (3, 3), (10, 10), (2, 30)] {
            let mut m = SpeakingMeter::default();
            let mut changes = 0;
            for i in 0..500 {
                let frame: &[i16] = if i % (up + down) < up { &loud } else { &none };
                changes += usize::from(m.frame(frame).is_some());
            }
            assert!(changes <= 50, "{up}/{down}: {changes} changes in 10 s");
        }
    }

    #[test]
    fn off_says_so_once_and_only_if_it_was_lit() {
        let mut m = SpeakingMeter::default();
        assert_eq!(m.off(), None);
        feed(&mut m, &tone(-20.0), 5);
        assert_eq!(m.off(), Some(false));
        assert_eq!(m.off(), None);
        // A queue that ran dry is a pause, not an end.
        feed(&mut m, &tone(-20.0), 5);
        assert_eq!((0..17).filter_map(|_| m.nothing()).count(), 0);
        assert_eq!(m.nothing(), Some(false));
    }
}
