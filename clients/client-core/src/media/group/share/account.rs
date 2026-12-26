//! The share's account of itself, once a second while it runs — enough to judge a share
//! from the log, at the level a 1:1 call logs its uplink line: the encoder's line (the
//! 1:1 call's, with the Fan's `diag` as its steering: per viewer its layer, whether it is
//! counted, verified rate, rung, pace, voice lateness, `quiet`, holds and trials), and a
//! line per pair of what its pacer and transport did (waiting, oldest frame, the share of
//! time the transport refused, copies and thumbnails queued, copies thrown away), with how
//! far apart one frame's copies reached their pacers.
//!
//! All go into the call's `VideoStats` (the shell logs what is there; the tests read their
//! own): each encoder's in its track's slot, the pairs' in one of their own.

use std::sync::atomic::Ordering;
use std::time::Instant;

use super::fanout::FanSteer;
use super::link::Link;
use super::{Share, Stream, PAIRS_LINE};
use crate::media::VideoSource;

impl<V: VideoSource> Stream<V> {
    /// Its encoder's line, while it is on.
    fn account(&mut self, links: &[Link], secs: f32) -> Option<String> {
        let fan = self.fan.as_mut()?;
        let waiting: usize = links.iter().map(|l| l.pacing.backlog()).sum();
        let busy = links
            .iter()
            .map(|l| l.pacing.blocked.load(Ordering::Relaxed))
            .max()
            .unwrap_or(0);
        let pacing = links.iter().map(|l| (l.fan_id, l.pacing.clone())).collect();
        let steer = FanSteer {
            fan,
            pacing,
            sent_to: Vec::new(),
        };
        Some(self.leg.account(&steer, (waiting, busy), secs))
    }

    /// Its thumbnails, and how far apart one frame's copies reached their pacers.
    fn made(&mut self, now: Instant) -> String {
        let spread = std::mem::take(&mut self.spread);
        let (made, bytes) = self.thumbs.as_ref().map_or((0, 0), |t| (t.made, t.bytes));
        format!(
            "{} pairs (at {} ms): thumbnails made {made} ({} kB in all); one frame's copies \
             reached their pacers {} µs apart on average, {} µs at worst ({} frames)",
            self.name(),
            now.saturating_duration_since(self.opened).as_millis(),
            bytes / 1000,
            spread.mean().as_micros(),
            spread.worst.as_micros(),
            spread.frames,
        )
    }
}

impl<C: VideoSource, S: VideoSource> Share<C, S> {
    pub(super) fn account(&mut self, now: Instant) {
        let secs = now.duration_since(self.accounted).as_secs_f32();
        self.accounted = now;
        let lines = [
            self.camera.account(&self.links, secs),
            self.screen.account(&self.links, secs),
        ];
        for (slot, line) in lines.into_iter().enumerate() {
            if let Some(line) = line {
                self.stats.latest(slot, line);
            }
        }
        let made = [
            self.screen.fan.is_some().then(|| self.screen.made(now)),
            self.camera.fan.is_some().then(|| self.camera.made(now)),
        ];
        let mut pairs = made.into_iter().flatten().collect::<Vec<_>>().join("; ");
        for link in &mut self.links {
            let oldest = link.oldest().map_or("-".to_string(), |at| {
                now.saturating_duration_since(at).as_millis().to_string()
            });
            let t = std::mem::take(&mut link.tally);
            let holds = std::mem::take(&mut link.holds);
            pairs += &format!(
                " | {}#{}: waiting {} kB (oldest {} ms), transport busy {} %, pace {} kbit/s{}; \
                 last {secs:.1} s: {} copies + {} thumbnails, {} kbit, {} thrown away ({} queue full), \
                 holds began at {holds:?}",
                link.fan_id,
                short(&link.peer_key),
                link.pacing.backlog() / 1000,
                oldest,
                link.pacing.blocked.load(Ordering::Relaxed) / 10,
                link.pacing.pace.load(Ordering::Relaxed) / 1000,
                if link.pacing.hold.load(Ordering::Relaxed) {
                    ", HOLD"
                } else {
                    ""
                },
                t.copies,
                t.thumbs,
                t.bytes * 8 / 1000,
                t.abandoned,
                t.full,
            );
        }
        self.stats.latest(PAIRS_LINE, pairs);
    }
}

/// A member device key, short enough for a log line (its first eight characters).
fn short(key: &str) -> &str {
    key.get(..8).unwrap_or(key)
}
