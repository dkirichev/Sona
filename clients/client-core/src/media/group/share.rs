//! Our own camera and screen, each encoded once for every member who receives it: the group
//! engine's encode task, steered by the Fans of `media::fan`, one per stream.
//!
//! Every 10 ms, as the 1:1 encode task: what each pair's far end reported goes to that
//! pair's `Path`, and what its pacer let go; then, while our camera or our screen is on, its
//! Fan is ticked (each shown the other: `fan::beside`), a pair whose copy fell behind is
//! abandoned, each pacer is given its pair's pace and hold; each stream's encoder
//! (`media::encode::pump`, the 1:1 encoder exactly) is pumped through its Fan ([`fanout`]) —
//! encoding only while some viewer is on the full stream — and thumbnails go to whoever is
//! due one ([`thumbs`]). What each viewer is served, and whether the share's sound goes to it,
//! is left for the session loop to say on the pair's control track ([`LinkShared`]); who
//! watches goes to the shell (`Viewers`).
//!
//! A pair is here only while its leg is up, its peer has shown `gshare1` and the relay
//! takes video ([`LinkMsg`]). A Fan exists while its stream is on, watched or not: its source
//! is asked for frames all that time (a camera's own preview hangs on that; an unwatched
//! screen is grabbed small and slow). A pair whose viewer has shown `gcam1` is in a Fan only
//! while it watches that stream, and so in one at most; one from before is in the screen's
//! throughout, as it always was. Its `Path` is where it is, and stays by the pair between:
//! what a link was learned to carry outlives a share, as in a 1:1 call.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::watch;

use crate::groupshare::api::GroupMediaEvent;
use crate::media::encode::Leg;
use crate::media::fan;
use crate::media::offload::Offload;
use crate::media::uplink::Path;
use crate::media::{
    peer_slot, video, EncoderFactory, MediaToggles, Track, VideoSource, VideoStats, PAIRS_LINE,
};

mod account;
mod changes;
mod fanout;
pub(super) mod link;
mod stream;
mod thumbs;

pub(super) use link::{Link, LinkMsg, LinkShared};
use stream::Stream;

/// What a viewer's transport may hold of its copy unsent, as time at its pace
/// (`send::Pacing::unsent_ms`): two cells (a cell is about 20 ms of the pace), so a link
/// that takes the pace never makes a cell wait. On one that suddenly takes a tenth of it, a
/// voice frame on that WebSocket leg has at most the bound and the rest of the cell being
/// written in front of it — three cells, 60 ms of the old pace (48 kB at the most) — instead
/// of everything the pacer let go before the first hold: it waits for the sink while that
/// cell goes in, then behind what the kernel holds. (The leg's reader never waits for the
/// sink.) Not while the viewer is opening: its pace is still climbing to the share's, it is
/// behind by construction, and a transport that refused it on an uplink the others fill
/// would read as a ceiling on its own link — its own-pace throw-aways (`Rules::own_pace`)
/// would count as failed openings.
const UNSENT_MS: u32 = 40;

/// Run until `stop`: see the module docs. `msgs` says which pairs can carry video, and what
/// each is granted.
pub(super) async fn run<C: VideoSource, S: VideoSource>(
    camera: C,
    screen: S,
    encoders: Option<EncoderFactory>,
    toggles: MediaToggles,
    mut msgs: UnboundedReceiver<LinkMsg>,
    mut stop: watch::Receiver<bool>,
    events: UnboundedSender<GroupMediaEvent>,
) {
    let mut share = Share::new(camera, screen, encoders, toggles, events);
    let mut tick = tokio::time::interval(Duration::from_millis(10));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            _ = tick.tick() => {}
        }
        share.step(&mut msgs).await;
    }
}

/// The software encoder wherever the platform has none, or its own declines a track — as
/// in a 1:1 call.
fn factory(encoders: Option<EncoderFactory>) -> EncoderFactory {
    let soft = |content| {
        video::Encoder::realtime(content)
            .ok()
            .map(|e| Box::new(e) as Box<dyn video::H264Encode>)
    };
    match encoders {
        Some(f) => Arc::new(move |content| f(content).or_else(|| soft(content))),
        None => Arc::new(soft),
    }
}

struct Share<C: VideoSource, S: VideoSource> {
    toggles: MediaToggles,
    camera: Stream<C>,
    screen: Stream<S>,
    /// Where the encoders run, one after the other, as in a 1:1 call.
    codec: Offload,
    links: Vec<Link>,
    /// Our video was steered at the last look (see `MediaToggles::video_adaptive`).
    steering: bool,
    accounted: Instant,
    stats: VideoStats,
}

impl<C: VideoSource, S: VideoSource> Share<C, S> {
    fn new(
        camera: C,
        screen: S,
        encoders: Option<EncoderFactory>,
        toggles: MediaToggles,
        events: UnboundedSender<GroupMediaEvent>,
    ) -> Share<C, S> {
        let make = factory(encoders);
        let epoch = Instant::now();
        let stats = toggles.video_stats.clone();
        // (Keyframes are the Fan's to force: `Fan::take_key`.)
        let mut camera = Leg::new(
            camera,
            video::Content::Camera,
            peer_slot(Track::Camera),
            toggles.camera_on.clone(),
            Arc::default(),
            make.clone(),
            None,
            Duration::from_secs_f32(1.0 / video::CAMERA_MAX_FPS),
            epoch,
            stats.clone(),
        );
        camera.keep_sent = true;
        let screen = Leg::new(
            screen,
            video::Content::Screen,
            peer_slot(Track::Screen),
            toggles.screen_on.clone(),
            Arc::default(),
            make,
            Some(toggles.screen_width.clone()),
            Duration::from_secs_f32(1.0 / video::SCREEN_MAX_FPS),
            epoch,
            stats.clone(),
        );
        Share {
            camera: Stream::new(
                fan::Stream::CAMERA,
                Track::Camera,
                camera,
                events.clone(),
                stats.clone(),
            ),
            screen: Stream::new(
                fan::Stream::SCREEN,
                Track::Screen,
                screen,
                events,
                stats.clone(),
            ),
            codec: Offload::spawn("sona-encode"),
            links: Vec::new(),
            steering: toggles.video_adaptive.load(Ordering::Relaxed),
            accounted: Instant::now(),
            stats,
            toggles,
        }
    }

    fn adaptive(&self) -> bool {
        self.toggles.video_feedback.load(Ordering::Relaxed)
            && self.toggles.video_adaptive.load(Ordering::Relaxed)
    }

    async fn step(&mut self, msgs: &mut UnboundedReceiver<LinkMsg>) {
        let now = Instant::now();
        while let Ok(msg) = msgs.try_recv() {
            self.apply(msg, now);
        }
        // ── What each far end said, and what each pacer let go. ──
        let adaptive = self.adaptive();
        let mut undecided = false;
        for link in &mut self.links {
            let mut idle = link.path.take();
            let fans = [self.camera.fan.as_mut(), self.screen.fan.as_mut()];
            let held = fans
                .into_iter()
                .flatten()
                .find_map(|fan| fan.path_mut(link.fan_id));
            let path = match held {
                Some(path) => path,
                None => idle.get_or_insert_with(Path::new),
            };
            undecided |= link.drain(path, adaptive, self.steering, now);
            link.path = idle;
        }
        self.steering = adaptive;
        // ── What goes on, and what goes off. ──
        let camera_on = self.toggles.camera_on.load(Ordering::Relaxed);
        let screen_on = self.toggles.screen_on.load(Ordering::Relaxed);
        if camera_on && self.camera.fan.is_none() {
            self.camera.open(&mut self.links, now);
        }
        if screen_on && self.screen.fan.is_none() {
            self.screen.open(&mut self.links, now);
        }
        // ── Both Fans, each beside the other, then each pair's pacer by the one it is in. ──
        stream::tick(
            self.camera.fan.as_mut(),
            self.screen.fan.as_ref(),
            &self.links,
            now,
        );
        stream::tick(
            self.screen.fan.as_mut(),
            self.camera.fan.as_ref(),
            &self.links,
            now,
        );
        for link in &mut self.links {
            if let Some(path) = link.path.as_mut() {
                let (backlog, blocked) = (link.pacing.backlog(), link.pacing.blocked());
                path.tick(backlog, blocked, now);
                link.pacing.hold.store(false, Ordering::Relaxed);
            }
        }
        self.camera.pace(&mut self.links, now);
        self.screen.pace(&mut self.links, now);
        // ── The encoders. ──
        self.camera
            .send(camera_on, &mut self.links, undecided, &self.codec, now)
            .await;
        self.screen
            .send(screen_on, &mut self.links, undecided, &self.codec, now)
            .await;
        let sound_on = self.toggles.screen_audio_on.load(Ordering::Relaxed);
        self.camera.publish(&self.links, false);
        self.screen.publish(&self.links, sound_on);
        if self.camera.fan.is_some() || self.screen.fan.is_some() {
            if now.duration_since(self.accounted) >= Duration::from_secs(1) {
                self.account(now);
            }
        } else {
            self.accounted = now;
        }
        if !camera_on {
            self.camera.close(&mut self.links, now);
        }
        if !screen_on {
            self.screen.close(&mut self.links, now);
        }
    }

    fn apply(&mut self, msg: LinkMsg, now: Instant) {
        match msg {
            LinkMsg::Add(link) => {
                let mut link = *link;
                // (A pair moved to a new leg: the old one went first; never two for one
                // viewer.)
                if let Some(k) = self.links.iter().position(|l| l.fan_id == link.fan_id) {
                    let old = self.links.remove(k);
                    self.leave(old.fan_id, now);
                }
                self.camera.join(&mut link, now);
                self.screen.join(&mut link, now);
                self.links.push(link);
            }
            LinkMsg::Remove { leg } => {
                if let Some(k) = self.links.iter().position(|l| l.leg == leg) {
                    let link = self.links.remove(k);
                    link.shared.clear();
                    self.leave(link.fan_id, now);
                }
            }
            LinkMsg::Asked {
                fan_id,
                asked,
                gcam,
            } => {
                if let Some(link) = self.links.iter_mut().find(|l| l.fan_id == fan_id) {
                    (link.asked, link.gcam) = (asked, gcam);
                    // Out of the one it watched before into the one it watches now: its
                    // `Path` goes with it.
                    self.camera.part(link, now);
                    self.screen.part(link, now);
                    self.camera.join(link, now);
                    self.screen.join(link, now);
                }
            }
            LinkMsg::KeyReq { fan_id, slot } => {
                let fan = if slot == peer_slot(Track::Camera) {
                    self.camera.fan.as_mut()
                } else {
                    self.screen.fan.as_mut()
                };
                if let Some(fan) = fan {
                    fan.key_request(fan_id);
                }
            }
        }
    }

    /// The viewer's leg ended: whichever Fan has it remembers it for a while.
    fn leave(&mut self, fan_id: u32, now: Instant) {
        let fans = [self.camera.fan.as_mut(), self.screen.fan.as_mut()];
        for fan in fans.into_iter().flatten() {
            fan.leave(fan_id, now);
        }
    }
}
