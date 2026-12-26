//! A call's QUIC connection that is back as soon as its network is.
//!
//! Voice goes out every 20 ms whether or not it arrives. When the network carries nothing for a
//! few seconds the congestion window fills with packets nobody acknowledges, and from then on
//! only the transport's own probes go out, each after twice the wait of the last. When the
//! network returns the next probe is therefore up to as far away as the outage was long, and an
//! end whose window is full does not even acknowledge what does arrive: after five seconds
//! without a network the voice came back seconds later — or not at all, because by then the peer
//! had been silent for [`crate::media::PEER_SILENCE_DROP`] and the leg was given up and made
//! anew, which takes longer still. Both directions wait like this, each on the clock of its own
//! sender, so there are two things to do about it:
//!
//! * **Our side.** Once nothing has been acknowledged for [`SILENT`], a packet may leave every
//!   [`TRY_EVERY`] whatever the window says ([`Trying`], around quinn's own congestion control,
//!   which decides everything else). It carries the newest of the voice and what we have to
//!   acknowledge; the first one acknowledged writes off all that was lost, and everything flows.
//! * **The relay's side.** While voice goes out and nothing at all comes in, the endpoint moves
//!   to a new socket ([`move_when_silent`]). The first packet to get through then comes from a
//!   client whose address changed, as when a phone goes from Wi-Fi to cellular: the relay starts
//!   the new path with nothing in flight, and answers and sends at once.
//!
//! A muted or silent member sends and is sent encoded silence at the same pace, and a leg alone
//! in its room sends no voice, so a quiet leg is never taken for a silent path. A link that is
//! slow or loses packets still lets something through all the time, and none of this happens on
//! it; if a stall of a live one does last that long, moving loses nothing (the old socket is
//! read until the new one is answered).

use std::any::Any;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use quinn::congestion::{Controller, ControllerFactory, ControllerMetrics, CubicConfig};

/// Nothing back for this long, with something sent: the path carries nothing.
const SILENT: Duration = Duration::from_secs(1);
/// How often a packet is let out while it does.
const TRY_EVERY: Duration = Duration::from_millis(300);
/// While the silence goes on, the endpoint moves again this often: the relay may have heard the
/// last move and answered into a way down that was still dead.
const MOVE_EVERY: Duration = Duration::from_secs(2);
/// How often [`move_when_silent`] looks, and how much voice went out unanswered at the least.
const LOOK_EVERY: Duration = Duration::from_millis(250);
const VOICE_FRAMES: u64 = 3;

/// Makes the congestion control of a call's connection.
pub(crate) struct TryingConfig;

impl ControllerFactory for TryingConfig {
    fn build(self: Arc<Self>, now: Instant, current_mtu: u16) -> Box<dyn Controller> {
        Box::new(Trying {
            inner: Arc::new(CubicConfig::default()).build(now, current_mtu),
            mtu: current_mtu.into(),
            in_flight: 0,
            sent_at: now,
            acked_at: now,
        })
    }
}

/// Quinn's congestion control, which lets a packet out now and then on a path that has gone
/// silent.
struct Trying {
    inner: Box<dyn Controller>,
    mtu: u64,
    /// Bytes on their way: what quinn counted at the last acknowledgement, and what was sent
    /// since.
    in_flight: u64,
    sent_at: Instant,
    acked_at: Instant,
}

impl Trying {
    fn window_at(&self, now: Instant) -> u64 {
        let window = self.inner.window();
        let silent = now.saturating_duration_since(self.acked_at) >= SILENT;
        if silent && now.saturating_duration_since(self.sent_at) >= TRY_EVERY {
            // (Quinn wants room for more than the packet.)
            window.max(self.in_flight + 2 * self.mtu)
        } else {
            window
        }
    }
}

impl Controller for Trying {
    fn on_sent(&mut self, now: Instant, bytes: u64, last_packet_number: u64) {
        self.sent_at = now;
        self.in_flight += bytes;
        self.inner.on_sent(now, bytes, last_packet_number);
    }

    fn on_ack(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        app_limited: bool,
        rtt: &quinn_proto::RttEstimator,
    ) {
        self.inner.on_ack(now, sent, bytes, app_limited, rtt);
    }

    fn on_end_acks(
        &mut self,
        now: Instant,
        in_flight: u64,
        app_limited: bool,
        largest_packet_num_acked: Option<u64>,
    ) {
        self.acked_at = now;
        self.in_flight = in_flight;
        self.inner
            .on_end_acks(now, in_flight, app_limited, largest_packet_num_acked);
    }

    fn on_congestion_event(
        &mut self,
        now: Instant,
        sent: Instant,
        is_persistent_congestion: bool,
        lost_bytes: u64,
    ) {
        self.in_flight = self.in_flight.saturating_sub(lost_bytes);
        self.inner
            .on_congestion_event(now, sent, is_persistent_congestion, lost_bytes);
    }

    fn on_mtu_update(&mut self, new_mtu: u16) {
        self.mtu = new_mtu.into();
        self.inner.on_mtu_update(new_mtu);
    }

    fn window(&self) -> u64 {
        self.window_at(Instant::now())
    }

    fn metrics(&self) -> ControllerMetrics {
        self.inner.metrics()
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(Trying {
            inner: self.inner.clone_box(),
            ..*self
        })
    }

    fn initial_window(&self) -> u64 {
        self.inner.initial_window()
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

/// For as long as `conn` lives: while voice goes out and nothing comes in, take the connection to
/// a new socket at `bind`.
pub(crate) async fn move_when_silent(
    conn: quinn::Connection,
    endpoint: quinn::Endpoint,
    bind: SocketAddr,
) {
    let mut look = tokio::time::interval(LOOK_EVERY);
    look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // What had come in, and gone out, when something last did (or we last moved).
    let (mut received, mut voice, mut since) = (0, 0, Instant::now());
    let mut wait = SILENT;
    loop {
        tokio::select! {
            _ = conn.closed() => return,
            _ = look.tick() => {}
        }
        let stats = conn.stats();
        let sent = stats.frame_tx.datagram;
        if stats.udp_rx.datagrams != received {
            (received, voice, since) = (stats.udp_rx.datagrams, sent, Instant::now());
            wait = SILENT;
        } else if since.elapsed() >= wait && sent >= voice + VOICE_FRAMES {
            // (Failing that, the old one stays, and with it what the transport does by itself.)
            let _ = std::net::UdpSocket::bind(bind).and_then(|socket| endpoint.rebind(socket));
            (voice, since) = (sent, Instant::now());
            wait = MOVE_EVERY;
        }
    }
}
