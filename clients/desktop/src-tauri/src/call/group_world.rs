//! Devices of one group's members with nothing of their calls played by hand: the call button,
//! Answer, Decline and the hang-up are the app's own, from the press to the engine starting and
//! back; so are the offers, claims, winners and terminals, sealed by one device and opened by
//! another, and the event pump. What stands in: the relay ([`super::test_relay`], one per
//! device), its mailboxes — with a delay for every envelope, so that things cross ([`Net`]) —
//! and the media engine ([`Seat`]): two devices hear each other once both hold a leg into the
//! same room of the same call.
//!
//! Accounts and sessions are those of `group_recover_mesh`, its own driver parked.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use client_core::call::CallWireEvent;
use client_core::groupcall::GroupLeg;
use client_core::groupglare::GROUP_GLARE_CAP;
use client_core::groupshare::api::GroupMediaEvent;
use client_core::media::{NoScreenAudio, NoVideo};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::group_media::{launch, media, Platform, Setup};
use super::group_media_tests::{channel, Quiet};
use super::group_recover::CADENCE;
use super::group_recover_mesh::*;
use crate::*;
use client_core::callstate::CALL_RING_TIMEOUT_SECS;

/// Where a device's engine runs: the newest one started, and the legs it was handed.
#[derive(Default)]
pub(crate) struct Seat {
    running: StdMutex<Option<Running>>,
    /// How long its audio takes to open (ms).
    pub(crate) audio: AtomicU64,
}

struct Running {
    id: u64,
    call_instance: String,
    legs: HashMap<String, String>,
    heard: HashSet<String>,
    events: mpsc::UnboundedSender<GroupMediaEvent>,
}

static SEATS: StdMutex<Vec<(usize, Arc<Seat>)>> = StdMutex::new(Vec::new());

fn place(inner: &Arc<Mutex<Session>>) -> usize {
    Arc::as_ptr(inner) as *const () as usize
}

/// The stand-in engine of the device `inner`, if it is one of a world's.
pub(crate) fn seat_of(inner: &Arc<Mutex<Session>>) -> Option<Arc<Seat>> {
    let seats = SEATS.lock().unwrap();
    let at = place(inner);
    seats.iter().find(|(p, _)| *p == at).map(|(_, s)| s.clone())
}

/// `spawn_group_call` from the audio on: the real assembly, pump and install around the seat.
pub(crate) async fn play(
    seat: Arc<Seat>,
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    call: Setup,
    setup: &super::group_join::GroupSetup,
) -> Result<super::group_join::Installed, String> {
    tokio::time::sleep(Duration::from_millis(seat.audio.load(SeqCst))).await;
    let platform = Platform {
        camera: NoVideo,
        screen: NoVideo,
        screen_audio: NoScreenAudio,
        encoders: None,
        ui: channel().0,
        begin: |_| {},
        share_level: |_| {},
    };
    let instance = call.call_instance.clone();
    let assembled = media(
        inner,
        client,
        call,
        Quiet,
        crate::audio::test_aux(),
        platform,
        move |legs, _, _, stop, events| run(seat, instance, legs, stop, events),
    );
    launch(&mut *inner.lock().await, client, assembled, setup, |task| {
        eng().spawn(task);
    })
}

async fn run(
    seat: Arc<Seat>,
    call_instance: String,
    mut legs: mpsc::UnboundedReceiver<GroupLeg>,
    mut stop: watch::Receiver<bool>,
    events: mpsc::UnboundedSender<GroupMediaEvent>,
) -> client_core::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, SeqCst);
    *seat.running.lock().unwrap() = Some(Running {
        id,
        call_instance,
        legs: HashMap::new(),
        heard: HashSet::new(),
        events,
    });
    loop {
        let leg = tokio::select! {
            changed = stop.changed() => {
                if changed.is_err() || *stop.borrow() {
                    seat.running.lock().unwrap().take_if(|r| r.id == id);
                    return Ok(());
                }
                continue;
            }
            Some(leg) = legs.recv() => leg,
        };
        let (peer, room, mut media) = (leg.peer_key, leg.key_b64, leg.media);
        if let Some(running) = seat.running.lock().unwrap().as_mut().filter(|r| r.id == id) {
            // As the engine has it: a leg that is heard stays, else the newest is it.
            if !running.heard.contains(&peer) {
                running.legs.insert(peer.clone(), room.clone());
            }
        }
        // … until its room closes, or the shell ends it.
        let seat = seat.clone();
        tokio::spawn(async move {
            while !matches!(media.next_event().await, Ok(CallWireEvent::Closed) | Err(_)) {}
            if let Some(running) = seat.running.lock().unwrap().as_mut().filter(|r| r.id == id) {
                running
                    .legs
                    .retain(|k, held| (k, held) != (&peer, &mut room.clone()));
            }
        });
    }
}

/// How long envelopes take, and which wait.
struct Net {
    seed: u64,
    /// Milliseconds an envelope takes, at least and at most.
    takes: (u64, u64),
    /// (from, to), `None` = anybody: nothing gets through until [`World::let_through`].
    held: Vec<(Option<usize>, Option<usize>)>,
    /// Due when, from, to.
    on_the_way: Vec<(Instant, usize, usize, serde_json::Value)>,
}

impl Net {
    fn delay(&mut self) -> Duration {
        // (xorshift: a seed names the run)
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        let (least, most) = self.takes;
        Duration::from_millis(least + self.seed % (most - least + 1))
    }

    fn held(&self, from: usize, to: usize) -> bool {
        let is = |at: Option<usize>, who| at.is_none_or(|at| at == who);
        self.held.iter().any(|&(f, t)| is(f, from) && is(t, to))
    }
}

pub(crate) struct World {
    pub(crate) mesh: Arc<Mesh>,
    /// What each device reads: its account's mailbox (the primary's) or its own.
    mailboxes: Vec<Vec<String>>,
    seats: Vec<Arc<Seat>>,
    net: StdMutex<Net>,
    /// Devices of the version before the rule: they do not say that they keep it, and are told
    /// nothing that version does not read.
    old: Vec<AtomicBool>,
    /// Devices whose queued controls go by their relay, as in the app: it may refuse them.
    by_relay: Vec<AtomicBool>,
    _device: crate::test_device::Held,
}

impl Drop for World {
    fn drop(&mut self) {
        let mine: Vec<usize> = self
            .mesh
            .nodes
            .iter()
            .map(|n| place(&n.dev.inner))
            .collect();
        SEATS.lock().unwrap().retain(|(p, _)| !mine.contains(p));
    }
}

/// `n` members, nobody in a call; `sibling`: that member has a second, linked device (the last).
pub(crate) async fn world(n: usize, sibling: Option<&str>) -> Arc<World> {
    world_on(crate::test_device::share().await, n, sibling).await
}

/// [`world`], on a test device held some other way.
pub(crate) async fn world_on(
    device: crate::test_device::Held,
    n: usize,
    sibling: Option<&str>,
) -> Arc<World> {
    let mesh = mesh_of_with(n, CADENCE, false, CALL_RING_TIMEOUT_SECS, sibling).await;
    mesh.parked.store(true, SeqCst);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (mut seats, mut mailboxes) = (Vec::new(), Vec::new());
    for node in &mesh.nodes {
        node.dev.take_posted();
        let mut s = node.dev.inner.lock().await;
        s.group_call = None;
        let mut reads = vec![node
            .dev
            .client
            .device_mailbox(&node.name, &node.device_id)
            .unwrap()];
        if node.device_id == client_core::PRIMARY_DEVICE_ID {
            let account = s.account.as_ref().unwrap();
            reads.push(account.identity_hash().as_str().to_string());
        }
        mailboxes.push(reads);
        drop(s);
        let seat = Arc::new(Seat::default());
        SEATS
            .lock()
            .unwrap()
            .push((place(&node.dev.inner), seat.clone()));
        seats.push(seat);
    }
    let world = Arc::new(World {
        old: mesh.nodes.iter().map(|_| AtomicBool::new(false)).collect(),
        by_relay: mesh.nodes.iter().map(|_| AtomicBool::new(false)).collect(),
        mesh,
        mailboxes,
        seats,
        net: StdMutex::new(Net {
            seed: 0x9E37_79B9_7F4A_7C15,
            takes: (5, 40),
            held: Vec::new(),
            on_the_way: Vec::new(),
        }),
        _device: device,
    });
    let driver = Arc::downgrade(&world);
    tokio::spawn(async move {
        while let Some(world) = driver.upgrade() {
            world.tick().await;
            drop(world);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    world
}

impl World {
    pub(crate) fn inner(&self, k: usize) -> &Arc<Mutex<Session>> {
        &self.mesh.nodes[k].dev.inner
    }

    pub(crate) fn seat(&self, k: usize) -> &Seat {
        &self.seats[k]
    }

    /// Every envelope from here on takes between `least` and `most` ms, in the order of `seed`.
    pub(crate) fn takes(&self, seed: u64, least: u64, most: u64) {
        let mut net = self.net.lock().unwrap();
        net.seed = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        net.takes = (least, most);
    }

    /// Nothing from `from` reaches `to` (`None`: anybody) until [`let_through`](Self::let_through).
    pub(crate) fn hold(&self, from: Option<usize>, to: Option<usize>) {
        self.net.lock().unwrap().held.push((from, to));
    }

    pub(crate) fn let_through(&self) {
        self.net.lock().unwrap().held.clear();
    }

    /// What was held of all that `k` sends, or of all it is sent, goes through again.
    pub(crate) fn reconnect(&self, k: usize) {
        let mut net = self.net.lock().unwrap();
        net.held
            .retain(|held| *held != (Some(k), None) && *held != (None, Some(k)));
    }

    /// What [`hold`](Self::hold) held from `from` to `to` goes through, and that alone.
    pub(crate) fn free(&self, from: usize, to: usize) {
        let held = (Some(from), Some(to));
        self.net.lock().unwrap().held.retain(|h| *h != held);
    }

    /// What waits of all that `from` sent to `to` never arrives.
    pub(crate) fn lose(&self, from: usize, to: usize) {
        let mut net = self.net.lock().unwrap();
        net.on_the_way.retain(|&(_, f, t, _)| (f, t) != (from, to));
    }

    /// Device `k` is cut off, both ways.
    pub(crate) fn cut_off(&self, k: usize) {
        self.hold(Some(k), None);
        self.hold(None, Some(k));
    }

    /// Device `k` is of the version before the rule.
    pub(crate) async fn is_old(&self, k: usize) {
        self.old[k].store(true, SeqCst);
        self.inner(k).lock().await.crossing.unaware = true;
    }

    /// What `k` queues for its relay is taken to it (`drain_call_outbox`, by the test) from here on,
    /// and not handed over by this world.
    pub(crate) fn mails_by_relay(&self, k: usize) {
        self.by_relay[k].store(true, SeqCst);
    }

    async fn tick(&self) {
        for (from, node) in self.mesh.nodes.iter().enumerate() {
            let mut out = node.dev.take_posted();
            let due = match self.by_relay[from].load(SeqCst) {
                true => Vec::new(),
                false => node.dev.controls().await,
            };
            if !due.is_empty() {
                let settled: Vec<_> = due.iter().map(|e| (e.clone(), true)).collect();
                let mut s = node.dev.inner.lock().await;
                s.history.call_outbox_settle(&settled, now_secs());
                out.extend(due.iter().map(|e| serde_json::to_value(e).unwrap()));
            }
            for envelope in out {
                let mailbox = envelope["to"].as_str().unwrap_or_default().to_string();
                for (to, reads) in self.mailboxes.iter().enumerate() {
                    if to != from && reads.contains(&mailbox) {
                        let mut net = self.net.lock().unwrap();
                        let at = Instant::now() + net.delay();
                        net.on_the_way.push((at, from, to, envelope.clone()));
                    }
                }
            }
        }
        let due: Vec<_> = {
            let mut net = self.net.lock().unwrap();
            let now = Instant::now();
            let (mut due, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut net.on_the_way)
                .into_iter()
                .partition(|&(at, from, to, _)| at <= now && !net.held(from, to));
            net.on_the_way = rest;
            due.sort_by_key(|(at, ..)| *at);
            due
        };
        for (_, from, to, envelope) in due {
            self.deliver(from, to, envelope).await;
        }
        self.hear();
    }

    async fn deliver(&self, from: usize, to: usize, envelope: serde_json::Value) {
        let dev = &self.mesh.nodes[to].dev;
        let envelope: client_core::Envelope = serde_json::from_value(envelope).unwrap();
        if dev.inner.lock().await.account.is_none() {
            // Locked: it stays in the mailbox.
            let mut net = self.net.lock().unwrap();
            let again = Instant::now() + Duration::from_millis(50);
            let envelope = serde_json::to_value(&envelope).unwrap();
            net.on_the_way.push((again, from, to, envelope));
            return;
        }
        let Some(mut event) = dev.open(&envelope).await else {
            return;
        };
        match &mut event {
            InboundEvent::GroupCallOfferedV2 { caps, .. } if self.old[from].load(SeqCst) => {
                caps.retain(|cap| cap != GROUP_GLARE_CAP);
            }
            InboundEvent::GroupCallTerminalV2 { moved_to, .. } if self.old[to].load(SeqCst) => {
                moved_to.clear();
            }
            _ => {}
        }
        handle_call_signal(&dev.inner, &dev.client, event).await;
    }

    /// Who hears whom, by the legs each engine holds.
    fn hear(&self) {
        let keys: Vec<&String> = self.mesh.nodes.iter().map(|n| &n.dev.key).collect();
        for (i, j) in self.mesh.pairs() {
            let (mut a, mut b) = (
                self.seats[i].running.lock().unwrap(),
                self.seats[j].running.lock().unwrap(),
            );
            let together = match (a.as_ref(), b.as_ref()) {
                (Some(a), Some(b)) => {
                    let room = a.legs.get(keys[j]);
                    a.call_instance == b.call_instance
                        && room.is_some()
                        && room == b.legs.get(keys[i])
                }
                _ => false,
            };
            for (seat, peer) in [(&mut a, keys[j]), (&mut b, keys[i])] {
                let Some(running) = seat.as_mut() else {
                    continue;
                };
                let peer_key = peer.clone();
                if together && running.heard.insert(peer_key.clone()) {
                    let _ = running
                        .events
                        .send(GroupMediaEvent::PeerConnected { peer_key });
                } else if !together && running.heard.remove(peer) {
                    running.legs.remove(peer);
                    let _ = running.events.send(GroupMediaEvent::PeerLeft { peer_key });
                }
            }
        }
    }

    // ── What the users do ──────────────────────────────────────────────────────────────

    /// The group's call button.
    pub(crate) fn call(&self, k: usize) -> tokio::task::JoinHandle<Result<(), String>> {
        let (inner, group_id) = (self.inner(k).clone(), self.mesh.g.group_id.clone());
        tokio::spawn(async move { super::group::call_pressed(&inner, &group_id).await })
    }

    pub(crate) async fn answer(&self, k: usize) {
        super::group::group_call_accept_inner(self.inner(k))
            .await
            .unwrap_or_else(|e| panic!("{k} could not answer: {e}"));
    }

    pub(crate) async fn hang_up(&self, k: usize) {
        super::group_end::group_call_hangup_inner(self.inner(k))
            .await
            .unwrap();
    }

    // ── What is there to see ───────────────────────────────────────────────────────────

    /// The call `k` rings for, if it rings.
    pub(crate) async fn rings(&self, k: usize) -> Option<String> {
        let s = self.inner(k).lock().await;
        s.group_incoming.as_ref().map(|o| o.call_instance.clone())
    }

    /// The call `k` is in.
    pub(crate) async fn in_call(&self, k: usize) -> Option<String> {
        let s = self.inner(k).lock().await;
        s.group_call.as_ref().map(|c| c.call_instance.clone())
    }

    /// Whom `k` hears.
    pub(crate) async fn hears(&self, k: usize) -> HashSet<String> {
        let s = self.inner(k).lock().await;
        let names = |c: &GroupCallCtl| c.connected.lock().unwrap().values().cloned().collect();
        s.group_call.as_ref().map(names).unwrap_or_default()
    }

    /// The call lines in the group's chat on `k`.
    pub(crate) async fn lines(&self, k: usize) -> Vec<String> {
        let s = self.inner(k).lock().await;
        let group = s.history.group(&self.mesh.g.group_id).unwrap();
        let bodies = group.messages.iter().map(|m| m.body.clone());
        bodies.filter(|body| body.starts_with('📞')).collect()
    }

    pub(crate) async fn until<F, Fut>(&self, what: &str, within: Duration, mut there: F)
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let deadline = Instant::now() + within;
        while !there().await {
            if Instant::now() >= deadline {
                panic!("{what}: never within {within:?}\n{}", self.state().await);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Every device of `all` in one call, hearing all the others of `all`; the call.
    pub(crate) async fn together(&self, all: &[usize]) -> String {
        self.until("in one call", Duration::from_secs(40), || async {
            let first = self.in_call(all[0]).await;
            for &k in all {
                if first.is_none() || self.in_call(k).await != first {
                    return false;
                }
                let heard = self.hears(k).await;
                let others = all.iter().filter(|&&j| j != k);
                if !others
                    .map(|&j| &self.mesh.nodes[j].name)
                    .all(|name| heard.contains(name))
                {
                    return false;
                }
            }
            true
        })
        .await;
        self.in_call(all[0]).await.unwrap()
    }

    /// Where every device stands, for a failure to say.
    pub(crate) async fn state(&self) -> String {
        let mut state = String::new();
        let short = |id: &str| id.chars().take(4).collect::<String>();
        for (k, node) in self.mesh.nodes.iter().enumerate() {
            let s = node.dev.inner.lock().await;
            let hears: Vec<String> = s
                .group_call
                .as_ref()
                .map(|c| c.connected.lock().unwrap().values().cloned().collect())
                .unwrap_or_default();
            state += &format!(
                "{k} {} ({}) in {:?} hearing {hears:?}, rings {:?}, claims {:?}, starts {:?}, \
                 rivals {:?}, waits {:?}, sees {:?}\n",
                node.name,
                short(&node.dev.key),
                s.group_call.as_ref().map(|c| short(&c.call_instance)),
                s.group_incoming.as_ref().map(|c| short(&c.call_instance)),
                s.group_claiming
                    .as_ref()
                    .map(|c| (short(&c.offer.call_instance), c.won.is_some())),
                s.group_starting.as_ref().map(|c| short(&c.call_instance)),
                s.crossing.rivals(),
                s.crossing.waits_for(),
                s.group_seen.get(&self.mesh.g.group_id).map(|c| (
                    short(&c.call_instance),
                    c.present.values().collect::<Vec<_>>()
                )),
            );
        }
        state
    }

    /// Everything over on every device, and nothing on the way: for the next round.
    pub(crate) async fn afresh(&self) {
        self.let_through();
        for k in 0..self.mesh.nodes.len() {
            let ring = self.inner(k).lock().await.group_incoming.take();
            if let Some(ring) = ring {
                eng().cancel_ring(&ring.ring_handle, "");
            }
            self.hang_up(k).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        self.net.lock().unwrap().on_the_way.clear();
        for k in 0..self.mesh.nodes.len() {
            let mut s = self.inner(k).lock().await;
            let unaware = s.crossing.unaware;
            super::group_glare::clear(&mut s);
            s.crossing.unaware = unaware;
            super::group_seen::clear(&mut s);
            let ring = s.group_incoming.take();
            s.group_claiming = None;
            s.group_call = None;
            s.busy_group_rings.clear();
            if let Some(ring) = ring {
                eng().cancel_ring(&ring.ring_handle, "");
            }
        }
    }
}
