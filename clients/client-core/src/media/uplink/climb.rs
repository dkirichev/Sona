//! The way up: trying for more than has been shown to arrive, and which rung and width
//! follow from the rate.

use std::time::{Duration, Instant};

use super::*;

/// How much more than the verified rate is tried at once when the rate is under what
/// the lowest rungs need: about one rung of the ladder, as everywhere else on it.
const STEP: f64 = 1.4;

impl Path {
    /// What the rungs in force ask of the link between them, bits per second.
    pub(super) fn rungs(&self) -> f64 {
        self.tracks
            .iter()
            .filter(|t| t.on)
            .map(|t| t.ladder[t.rung].bitrate as f64)
            .sum()
    }

    /// What a track's frames should be padded up to while a rung is on trial, bits per
    /// second; 0 = leave them as they are (nothing is on trial).
    ///
    /// A trial is of the link carrying a rung, so the rung has to be sent — and a screen
    /// that is not moving sends next to nothing at any rung. Left at that, nothing is
    /// ever tried on a still screen: it keeps the size and frame rate it happened to
    /// open at or was last cut to, on any link, until something moves for long enough
    /// to climb. So for as long as a trial runs, the caller brings each frame up to
    /// what the rung on trial would send (`super::super::pad`), and the trial tests
    /// that rate whatever is on the screen.
    pub fn padding(&self, slot: usize) -> u32 {
        let Some((offered, _)) = self.offer.filter(|_| self.steered) else {
            return 0;
        };
        let track = &self.tracks[slot];
        let rungs = self.rungs();
        if !track.on || rungs <= 0.0 || self.draining.is_some() {
            return 0;
        }
        // The rungs the trial put in force — or, under the bottom of the ladder, as
        // much of them as is being offered.
        let whole = rungs.min(offered);
        (whole * track.ladder[track.rung].bitrate as f64 / rungs) as u32
    }

    /// Has video been leaving at all, lately? (A track that is on and has not produced
    /// a frame yet has nothing to try anything with.)
    fn sending(&self, now: Instant) -> bool {
        self.sent
            .iter()
            .any(|(at, ..)| now.saturating_duration_since(*at) <= RECENT)
    }

    /// Is what is allowed actually being sent? A trial that was not, proved nothing.
    fn in_use(&self, now: Instant) -> bool {
        let rungs = self.rungs();
        // Under the bottom of the ladder it is the pacer, not the content, that limits
        // what leaves: all the pace allows is all there is to use.
        let allowed = rungs.min(self.pace(now) as f64 / REACH);
        let sent: u64 = self
            .sent
            .iter()
            .filter(|(at, ..)| now.saturating_duration_since(*at) <= RECENT)
            .map(|(_, bytes, _)| *bytes as u64)
            .sum();
        allowed > 0.0 && sent as f64 * 8.0 / RECENT.as_secs_f64() >= allowed * IN_USE
    }

    /// Try for more, when the voice has been on time for long enough at this rate — and
    /// take it for good if the voice stays on time while it is used.
    ///
    /// Capacity samples only ever show what the traffic happened to ask of the link,
    /// and frames at a low rung are too small to ask much. So a link that has recovered
    /// looks, from down here, exactly like one that has not; the only way to find out
    /// is to send more and watch the voice. One step at a time, with a wait that
    /// doubles each time the answer is no.
    ///
    /// Two things make that a way back from *anywhere*, which is the point of it:
    ///
    /// * **There is always a next step.** On the ladder it is the next rung. Under it —
    ///   a rate so low that even the bottom rungs are more than it allows, where the
    ///   pacer and the gate are all that shape the video — it is [`STEP`] more of the
    ///   same, until the bottom rungs are paid for. And what is on trial is allowed to
    ///   leave ([`Path::pace`] follows the offer), so a trial at any rate can pass.
    /// * **A ceiling is only as good as its evidence.** One found by a trial is
    ///   believed for its while: it was asked a question and said no. One met out of
    ///   the blue — at a rate that had been fine for as long as anyone was looking — is
    ///   as likely to be a moment's trouble as a new fact about the link, and is tried
    ///   against once, at once, by one step. If the voice stays on time above it, it
    ///   was not a ceiling, and is forgotten: the link is then climbed as one that has
    ///   never shown one, a step every second or so, until it does.
    pub(super) fn try_more(&mut self, now: Instant) {
        // Only while the voice is on time, and counting only that time.
        if !self.clean(now) {
            self.waiting_at = None;
            if self.draining.is_some() || self.silent(now) {
                // A trial left standing through a hold (the path stopped under it) or
                // through a silence starts again when that is over: none of that time
                // was the link being tried.
                if let Some((_, started)) = self.offer.as_mut() {
                    *started = now;
                }
            }
            return;
        }
        // (A tick that comes late — the whole loop held up — is not time watched.)
        let step = self
            .waiting_at
            .map_or(Duration::ZERO, |at| now.saturating_duration_since(at))
            .min(Duration::from_millis(100));
        self.waited += step;
        self.waiting_at = Some(now);
        // Nothing is known against this link: no ceiling in this call, or none left
        // standing.
        let quick = self.limit.is_none() || self.retest;
        // Every trial that succeeds makes the next one quicker: a link that has taken
        // three rungs without complaint has evidently come back, and should not be
        // climbed at the pace of one that might not have.
        let hurry = 1u32 << self.streak.min(4);
        if let Some((offered, started)) = self.offer {
            let held = now.saturating_duration_since(started);
            // ... plus a round trip: what is tried takes half of one to arrive, and
            // what the far end makes of it the other half to come back. On a long path
            // a trial judged without it has passed before the answer could be here.
            //
            // Only the *waits* get shorter as trials succeed, never the trials: a link
            // just short of what is being tried fills slowly — a few milliseconds of
            // lateness a second, seen here a round trip after the fact — and a trial
            // cut short passes it. (A link that has never shown a ceiling at all is
            // the exception. There a trial that passes too easily costs one late
            // moment and finds the ceiling by it, which is what the opening of a share
            // is for; and a share that took three times as long to reach full size on
            // a good link would pay for that caution on every call.)
            let needed = self.trip()
                + if self.met_ceiling {
                    TRIAL
                } else {
                    TRIAL_OPENING
                };
            // And what passes it is not the voice being on time at the moment its time
            // is up. A link filling slowly under a trial has the voice a little later
            // with every report and still short of "late" when the trial ends — and
            // between two large frames, for a moment, shorter still. What a queue
            // cannot do is leave the *least* lateness where it was: it is in front of
            // every frame. So over the second half of the trial the voice must at some
            // point have been as early as it ever is. (A path that jitters passes
            // that; held to "on time throughout" it never could, and was refused more
            // for being jittery than for being full.)
            let settled = self
                .floor(needed / 2, now)
                .is_some_and(|floor| floor <= LATE_LOW / 2);
            if held >= needed && settled && self.in_use(now) {
                self.verified = self.verified.max(offered).min(CEILING);
                self.offer = None;
                self.retest = false;
                if self.refused.is_some_and(|(rate, _)| offered > rate * 0.9) {
                    // What was refused has now been carried: that was then.
                    self.refused = None;
                    self.refused_ttl = LIMIT_TTL;
                }
                self.trial_wait = TRIAL_WAIT;
                self.unused_wait = UNUSED_WAIT;
                self.audio_rest = REST;
                self.streak = self.streak.saturating_add(1);
                self.waited = Duration::ZERO;
                if self.limit.is_some_and(|(limit, _)| offered * USE > limit) {
                    // More than that has now crossed with the voice on time (what a
                    // trial actually sends is the rung it is of, not the whole of the
                    // rate that rung is given): not a ceiling.
                    self.limit = None;
                    self.limit_ttl = LIMIT_TTL;
                }
            } else if held >= needed * 4 {
                if self.in_use(now) {
                    // Tried in full, four times over, and the voice never once came
                    // all the way back: a queue too small to call late, and there
                    // for as long as this is. That is a no.
                    self.refuse(now);
                } else {
                    // Nothing was sent under it: nothing was shown either way. And
                    // nothing would be by asking again at once — a source that hands
                    // over too few frames to carry the rung does not start handing
                    // over more, and a trial begun again every time the last one runs
                    // out is filler sent without end for a question that cannot be
                    // answered. Later, and later still each time.
                    self.offer = None;
                    self.waited = Duration::ZERO;
                    self.unused_until = Some(now + self.unused_wait);
                    self.unused_wait = (self.unused_wait * 2).min(UNUSED_WAIT_MAX);
                }
            }
            return;
        }
        let wait = if quick {
            TRIAL_WAIT_OPENING
        } else {
            (self.trial_wait / hurry).max(TRIAL_WAIT_OPENING)
        };
        if self.waited < wait
            || !self.sending(now)
            || self.unused_until.is_some_and(|until| now < until)
        {
            return;
        }
        let (camera, screen) = (&self.tracks[CAMERA], &self.tracks[SCREEN]);
        let camera_takes = if camera.on {
            CAMERA_LADDER[camera.rung].bitrate as f64
        } else {
            0.0
        };
        let screen_takes = if screen.on {
            SCREEN_LADDER[screen.rung].bitrate as f64
        } else {
            0.0
        };
        // What the rungs in force need. Under that, the rate itself is what is short.
        let needed = (camera_takes + screen_takes) / USE * 1.02;
        let offered = if self.verified < needed {
            needed.min(self.verified * STEP)
        } else {
            // The least budget at which some track would be given a better rung —
            // worked out the way `fit` shares a budget, or the offer would be of
            // something `fit` then declines to hand out.
            let for_screen = (screen.on && screen.rung > 0)
                .then(|| camera_takes + SCREEN_LADDER[screen.rung - 1].bitrate as f64);
            let for_camera = (camera.on && camera.rung > 0).then(|| {
                let next = CAMERA_LADDER[camera.rung - 1].bitrate as f64;
                if screen.on {
                    next * 4.0 // a quarter of the budget is the camera's
                } else {
                    next
                }
            });
            let Some(budget) = [for_screen, for_camera]
                .into_iter()
                .flatten()
                .reduce(f64::min)
            else {
                return; // every track is at its best already
            };
            budget / USE * 1.02
        };
        if !self.retest
            && self
                .limit(now)
                .is_some_and(|limit| offered > limit * UNDER_LIMIT)
        {
            return; // would be asking for more than the link was just seen to carry
        }
        let in_use = self.in_use(now);
        // (A picture that is using what it has is waiting for the step, and asks again
        // as soon as a picture ever does — however long the same step is being left
        // alone on a still screen's account.)
        let ttl = if in_use {
            self.refused_ttl.min(LIMIT_TTL_MAX)
        } else {
            self.refused_ttl
        };
        if self.refused.is_some_and(|(rate, at)| {
            offered > rate * 0.9 && now.saturating_duration_since(at) < ttl
        }) {
            return; // would be asking for what the link refused a moment ago
        }
        if offered > self.verified {
            self.offer_proven = in_use;
            self.offer = Some((offered, now));
            self.stood = 0;
        }
    }

    /// Choose each track's rung, and the screen's width, for the verified rate.
    pub(super) fn fit(&mut self, now: Instant) {
        let offered = self.offer.map_or(0.0, |(rate, _)| rate);
        let budget = self.verified.max(offered) * USE;
        let (camera_on, screen_on) = (self.tracks[CAMERA].on, self.tracks[SCREEN].on);
        // The camera is the small one: with a screen alongside it takes a quarter, and
        // the screen what is left.
        let camera_budget = if screen_on { budget * 0.25 } else { budget };
        let camera_fit = best_rung(&CAMERA_LADDER, camera_budget);
        let camera_takes = if camera_on {
            CAMERA_LADDER[camera_fit].bitrate as f64
        } else {
            0.0
        };
        let screen_fit = best_rung(&SCREEN_LADDER, (budget - camera_takes).max(0.0));
        for (slot, wanted) in [(CAMERA, camera_fit), (SCREEN, screen_fit)] {
            let track = &mut self.tracks[slot];
            if wanted >= track.rung || offered > 0.0 || self.limit.is_none() {
                // Worse, or the same — or a trial, which is the waiting done already,
                // or a link that has never yet shown a ceiling: at once.
                track.rung = wanted;
                track.fits_since = None;
            } else if now.saturating_duration_since(*track.fits_since.get_or_insert(now))
                >= RUNG_UP_AFTER
            {
                // Better, and it has fitted for a moment — so a single generous sample
                // does not bounce the encoder.
                track.rung = wanted;
                track.fits_since = None;
            }
        }

        // ── The screen's width. Sticky in both directions: every change is a keyframe.
        // A size the ladder would give a rung better than this one is still a size
        // worth having at this one: a share is mostly not moving, and what does not
        // move is drawn sharp at any bitrate. The size is limited by what its keyframe
        // costs (below), not by the rung.
        let screen_budget = (budget - camera_takes).max(0.0);
        let roomy = best_rung(&SCREEN_LADDER, screen_budget * 1.4);
        let wanted = SCREEN_LADDER[roomy.min(screen_fit)].width;
        // Giving a size up takes more than no longer earning it: a keyframe to go down,
        // and — the rate being a little over the line one minute and a little under it
        // the next — another to come back. Only when the rate is well short of it.
        let keep =
            SCREEN_LADDER[best_rung(&SCREEN_LADDER, screen_budget * 2.0).min(screen_fit)].width;
        if wanted < self.width && keep >= self.width {
            self.narrower_since = None;
            self.wider_since = None;
        } else if wanted < self.width {
            self.wider_since = None;
            let since = *self.narrower_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= WIDTH_DOWN_AFTER {
                self.width = wanted;
                self.width_changed = Some(now);
                self.narrower_since = None;
            }
        } else {
            self.narrower_since = None;
            if wanted > self.width {
                // What would the keyframe at the new size cost, at the rate the link
                // is known to carry? Scaled from the last one this share produced.
                let key = match self.key_seen {
                    Some((width, bytes)) if width > 0 => {
                        bytes as f64 * (wanted as f64 / width as f64).powf(1.6)
                    }
                    _ => typical_key_bytes(wanted),
                };
                let cost = key * 8.0 / (self.verified * USE);
                let since = *self.wider_since.get_or_insert(now);
                // A link that has never shown a ceiling is still being found out, and
                // each larger keyframe is part of the finding: no need to sit on a
                // small picture for long.
                let (hold, wait) = if self.limit.is_none() {
                    (WIDTH_UP_OPENING, WIDTH_UP_OPENING)
                } else {
                    (WIDTH_HOLD, WIDTH_UP_AFTER)
                };
                let rested = self
                    .width_changed
                    .is_none_or(|at| now.saturating_duration_since(at) >= hold)
                    && now.saturating_duration_since(since) >= wait;
                if cost <= KEY_CHEAP || (cost <= KEY_AFFORDABLE && rested) {
                    self.width = wanted;
                    self.width_changed = Some(now);
                    self.wider_since = None;
                }
            } else {
                self.wider_since = None;
            }
        }

        let resting = self.audio_rest_until.is_some_and(|until| now < until);
        self.audio_shed = resting
            || if self.audio_shed {
                self.verified < AUDIO_BACK_ABOVE
            } else {
                self.verified < AUDIO_SHED_BELOW
            };
    }
}
