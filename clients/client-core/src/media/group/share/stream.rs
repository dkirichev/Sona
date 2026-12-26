//! One of our two streams — the camera or the screen — on the encode task: its source and
//! encoder, its Fan while it is on, its thumbnails, and what was last said about it.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedSender;

use super::fanout::{FanEmit, FanSteer, Spread};
use super::link::Link;
use super::{changes, thumbs, UNSENT_MS};
use crate::groupshare::api::{GroupMediaEvent, Layer};
use crate::media::encode::{self, Leg};
use crate::media::fan::{self, Fan, Rules};
use crate::media::group::thumb::ThumbMaker;
use crate::media::group::want::previewed;
use crate::media::offload::Offload;
use crate::media::preview;
use crate::media::{Track, VideoSource, VideoStats};

/// How long the Fan must have said the uplink starves before the log says so.
const STARVED_AFTER: Duration = Duration::from_secs(5);

/// Who receives the stream, by member device key, as last told to the shell.
type Told = (Vec<String>, Vec<String>, Vec<String>);

pub(super) struct Stream<V: VideoSource> {
    kind: fan::Stream,
    track: Track,
    /// The full stream's encoder: our source, the governor, the capture ask.
    pub(super) leg: Leg<V>,
    pub(super) thumbs: Option<ThumbMaker>,
    /// What who does not watch it gets of it.
    blur: preview::Maker,
    /// Only while the stream is on.
    pub(super) fan: Option<Fan>,
    events: UnboundedSender<GroupMediaEvent>,
    told: Option<Told>,
    /// Starved (`Fan::starved`) since then, and said so.
    starved_at: Option<Instant>,
    starved: bool,
    /// When the stream went on (what its account line times holds from).
    pub(super) opened: Instant,
    pub(super) spread: Spread,
    stats: VideoStats,
    /// The Fan's state at the last look, for a log line when it changes.
    changes: changes::Changes,
}

/// Tick `fan`, with our other stream's beside it.
pub(super) fn tick(fan: Option<&mut Fan>, other: Option<&Fan>, links: &[Link], now: Instant) {
    let Some(fan) = fan else { return };
    let link = |id: u32| links.iter().find(|l| l.fan_id == id);
    fan.tick_beside(
        other,
        |id| link(id).map_or(0, |l| l.pacing.backlog()),
        |id| link(id).map_or(0.0, |l| l.pacing.blocked()),
        now,
    );
}

impl<V: VideoSource> Stream<V> {
    pub(super) fn new(
        kind: fan::Stream,
        track: Track,
        leg: Leg<V>,
        events: UnboundedSender<GroupMediaEvent>,
        stats: VideoStats,
    ) -> Stream<V> {
        Stream {
            kind,
            track,
            leg,
            thumbs: None,
            blur: Default::default(),
            fan: None,
            events,
            told: None,
            starved_at: None,
            starved: false,
            opened: Instant::now(),
            spread: Spread::default(),
            stats,
            changes: changes::Changes::default(),
        }
    }

    /// What the log calls it.
    pub(super) fn name(&self) -> &'static str {
        match self.track {
            Track::Camera => "group camera",
            _ => "group share",
        }
    }

    /// It goes on: every pair that is to get it a viewer, on what it has asked for.
    pub(super) fn open(&mut self, links: &mut [Link], now: Instant) {
        let slot = self.kind.slot;
        let mut fan = Fan::of(self.kind, Rules::default());
        let mut able = 0;
        let mut viewers = Vec::new();
        for link in links.iter_mut() {
            able += usize::from(link.can(slot));
            if link.watches(slot) {
                let mut path = link.path.take().unwrap_or_default();
                path.track(slot, true, now);
                viewers.push((link.fan_id, path, link.asked[slot]));
            }
        }
        fan.open(viewers, now);
        self.fan = Some(fan);
        self.thumbs
            .get_or_insert_with(|| ThumbMaker::software(Arc::new(crate::media::scale::scale_i420)));
        self.told = None;
        self.starved = false;
        self.starved_at = None;
        self.opened = now;
        self.spread = Spread::default();
        self.changes.reset();
        self.stats.note(format!(
            "{}: started, {able} member(s) able to see it",
            self.name()
        ));
    }

    /// It went off: each pair keeps its `Path`.
    pub(super) fn close(&mut self, links: &mut [Link], now: Instant) {
        let Some(fan) = self.fan.take() else {
            return;
        };
        let slot = self.kind.slot;
        for (id, mut path) in fan.close() {
            path.track(slot, false, now);
            if let Some(link) = links.iter_mut().find(|l| l.fan_id == id) {
                link.path = Some(path);
                link.pacing.hold.store(false, Ordering::Relaxed);
            }
        }
        for link in links.iter_mut() {
            link.shared.set(slot, None, false);
            link.shared.set_preview(slot, None);
            // What an older viewer asked was of this one (see `want::Asked::share_over`). What
            // one with `gcam1` asked, the session takes back as it tells it of the end: a
            // switch flicked off and on too quickly for that leaves it watching, as it thinks.
            if !link.gcam && link.watches(slot) {
                link.asked[slot] = Layer::Thumb;
            }
        }
        if let Some(thumbs) = self.thumbs.as_mut() {
            thumbs.stop();
        }
        self.blur.restart();
        // Nor the encoder's last picture (`Leg::off`), whatever the encoder's own look made of
        // the switch: the next one's first thumbnail and first keyframe may be of another
        // window, to other people.
        self.leg.off();
        let _ = self.events.send(GroupMediaEvent::Viewers {
            track: self.track,
            full: Vec::new(),
            thumb: Vec::new(),
            limited: Vec::new(),
        });
        self.told = None;
        self.stats.note(format!("{}: stopped", self.name()));
    }

    /// `link`'s viewer is to get this stream: into the Fan, with the `Path` it has by it — or,
    /// if it is in it already, what it asks for now.
    pub(super) fn join(&mut self, link: &mut Link, now: Instant) {
        let slot = self.kind.slot;
        let Some(fan) = self.fan.as_mut().filter(|_| link.watches(slot)) else {
            return;
        };
        if fan.viewer(link.fan_id).is_some() {
            fan.want(link.fan_id, link.asked[slot], now);
        } else if let Some(mut path) = link.path.take() {
            path.track(slot, true, now);
            fan.join(link.fan_id, path, link.asked[slot], now);
        }
    }

    /// `link`'s viewer is not to get this stream any more: out of the Fan, and what still
    /// waits for it in the pair's pacer is not sent.
    pub(super) fn part(&mut self, link: &mut Link, now: Instant) {
        let slot = self.kind.slot;
        if link.watches(slot) {
            return;
        }
        let path = self.fan.as_mut().and_then(|f| f.part(link.fan_id, now));
        if let Some(path) = path {
            link.path = Some(path);
            link.drop_waiting(slot);
        }
    }

    /// Each viewer's pacer, by its `Path`: a copy that fell behind thrown away, the pace, the
    /// hold.
    pub(super) fn pace(&mut self, links: &mut [Link], now: Instant) {
        let name = self.name();
        let Some(fan) = self.fan.as_mut() else { return };
        let opened = self.opened;
        for link in links.iter_mut() {
            if fan.viewer(link.fan_id).is_none() {
                continue;
            }
            let (backlog, oldest) = (link.pacing.backlog(), link.oldest());
            if !link.abandon_pending() && fan.should_abandon(link.fan_id, backlog, oldest, now) {
                // A link that collapsed under what waits, or a copy nothing else bounds
                // that has fallen two seconds behind: thrown away, a keyframe next.
                if let Some(v) = fan.viewer(link.fan_id) {
                    self.stats.note(format!(
                        "{name}: {}'s copy thrown away at {} ms ({}; {} kB waiting, oldest \
                         {} ms, pace {} kbit/s, shown {} kbit/s, {})",
                        link.fan_id,
                        now.saturating_duration_since(opened).as_millis(),
                        if v.path.should_abandon(backlog, now) {
                            "its link collapsed under it"
                        } else {
                            "two seconds behind"
                        },
                        backlog / 1000,
                        oldest.map_or(0, |at| now.saturating_duration_since(at).as_millis()),
                        v.path.pace(now) / 1000,
                        (v.path.verified() / 1000.0) as u32,
                        if v.opening() { "opening" } else { "counted" },
                    ));
                }
                link.abandon();
                fan.abandoned(link.fan_id, now);
            }
            let Some(v) = fan.viewer(link.fan_id) else {
                continue;
            };
            link.pacing.pace.store(v.path.pace(now), Ordering::Relaxed);
            let unsent = if v.opening() { 0 } else { UNSENT_MS };
            link.pacing.unsent_ms.store(unsent, Ordering::Relaxed);
            let holding = v.path.holding();
            link.pacing.hold.store(holding, Ordering::Relaxed);
            if holding && !link.held && link.holds.len() < 32 {
                link.holds
                    .push(now.saturating_duration_since(opened).as_millis() as u32);
            }
            link.held = holding;
        }
    }

    /// The encoder, through the Fan, and the thumbnails. (Also once the stream is switched
    /// off, for the encoder to see it.)
    pub(super) async fn send(
        &mut self,
        on: bool,
        links: &mut [Link],
        undecided: bool,
        codec: &Offload,
        now: Instant,
    ) {
        let Some(fan) = self.fan.as_mut() else { return };
        if on || self.leg.was_on {
            let ready = FanEmit::ready(fan, links);
            let pacing = links.iter().map(|l| (l.fan_id, l.pacing.clone())).collect();
            let mut steer = FanSteer {
                fan,
                pacing,
                sent_to: Vec::new(),
            };
            let mut emit = FanEmit {
                links,
                ready,
                spread: &mut self.spread,
            };
            encode::pump(&mut self.leg, &mut steer, &mut emit, undecided, codec).await;
        }
        if on {
            if let Some(maker) = self.thumbs.as_mut() {
                if let Some(newest) = thumbs::due(fan, links, maker, &self.leg, now) {
                    thumbs::send(fan, links, maker, newest, now).await;
                }
            }
        }
        if let Some(line) = self
            .changes
            .look(self.name(), self.fan.as_ref(), self.opened, now)
        {
            self.stats.note(line);
        }
    }

    /// What each viewer is served and whether the share's sound goes to it, for the
    /// session loop; who watches, for the shell, when that changed.
    pub(super) fn publish(&mut self, links: &[Link], sound_on: bool) {
        let slot = self.kind.slot;
        let Some(fan) = self.fan.as_ref() else { return };
        // A preview for who has shown `gcam1` and does not watch it. (Of the newest picture,
        // which there is whether anything is encoded or not.)
        let blurred = |link: &Link| previewed((link.asked, link.gcam), slot);
        if links.iter().any(blurred) {
            self.blur.look(self.leg.picture(), Instant::now());
        }
        for link in links {
            let preview = self.blur.latest().filter(|_| blurred(link));
            link.shared.set_preview(slot, preview);
            // (One that can watch and does not is told so: asked for again, what it is
            // served is news again.)
            let nothing = (link.gcam && !link.watches(slot)).then_some((Layer::None, false));
            let serving = fan.serving(link.fan_id).or(nothing);
            let sound = sound_on && fan.sound(link.fan_id);
            link.shared.set(slot, serving, sound);
        }
        let key = |ids: Vec<u32>| -> Vec<String> {
            ids.into_iter()
                .filter_map(|id| {
                    links
                        .iter()
                        .find(|l| l.fan_id == id)
                        .map(|l| l.peer_key.clone())
                })
                .collect()
        };
        let a = fan.audience();
        let now_told = (key(a.full), key(a.thumb), key(a.limited));
        if self.told.as_ref() != Some(&now_told) {
            let (full, thumb, limited) = now_told.clone();
            let _ = self.events.send(GroupMediaEvent::Viewers {
                track: self.track,
                full,
                thumb,
                limited,
            });
            self.told = Some(now_told);
        }
        // (Said once it has lasted: a share opening on several viewers starts each below
        // the bottom rung for a moment, which the Fan reads as "every viewer under the
        // floor" until their first reports.)
        let now = Instant::now();
        let starved = match (fan.starved(), self.starved_at) {
            (true, None) => {
                self.starved_at = Some(now);
                false
            }
            (true, Some(at)) => now.saturating_duration_since(at) >= STARVED_AFTER,
            (false, _) => {
                self.starved_at = None;
                false
            }
        };
        if starved != self.starved {
            self.starved = starved;
            let name = self.name();
            self.stats.note(if starved {
                format!(
                    "{name}: this uplink cannot carry the share to {} member(s) — thumbnails only",
                    fan.viewers().count()
                )
            } else {
                format!("{name}: the full stream is offered again")
            });
        }
    }
}
