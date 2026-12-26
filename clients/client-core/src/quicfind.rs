//! Where the relay's QUIC media endpoint is, kept from one call room to the next.
//!
//! A client learns the endpoint's port and certificate from the relay (`GET /v1/call/quic`)
//! before it can go there. That is a way to the relay and back for every room, and a group call
//! has one with each member: on a slow link a second or more until anybody is heard, spent on an
//! answer that changes when the relay is restarted. Kept, a room costs what QUIC itself does.
//!
//! What is kept decides nothing: the endpoint still has to show the certificate the relay named,
//! and one that does not — or is not there — is asked about again.
//!
//! Kept as well: that nothing came back from there at all while the WebSocket got through
//! ([`Closed`]). Many networks (offices, hotels, schools) let no UDP out, and a call that finds
//! that out anew takes seconds longer to connect.

use std::net::{IpAddr, SocketAddr};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine as _};

use crate::quicmedia::{QuicMedia, CONNECT_TIMEOUT};
use crate::Client;

/// How long an answer is gone by without asking.
const KEPT: Duration = Duration::from_secs(600);
/// One this new is not asked for again before a call.
const LATELY: Duration = Duration::from_secs(5);
/// The most a room's QUIC attempt may take however slow the link is known to be.
const SLOW_CONNECT_TIMEOUT: Duration = Duration::from_secs(7);
/// An attempt given up may have a seat in the room already, and lets it go as it ends
/// (`quicmedia`). So long is the relay given to hear that before this client asks for one over the
/// WebSocket: beside its own old seat it would take the other member's place, and the old one going
/// would end the room for both.
const SEAT_BACK: Duration = Duration::from_millis(100);

/// How long a network that let nothing through is not tried again: the first time (it may have been
/// a bad moment), the second in a row, and from then on.
const CLOSED_FOR: [Duration; 3] = [
    Duration::from_secs(2 * 60),
    Duration::from_secs(30 * 60),
    Duration::from_secs(6 * 3600),
];

/// The relay's QUIC discovery document.
#[derive(Clone, PartialEq, serde::Deserialize)]
struct Endpoint {
    enabled: bool,
    #[serde(default)]
    port: u16,
    #[serde(default)]
    cert_sha256: String,
}

struct Known {
    endpoint: Endpoint,
    at: Instant,
    /// How long the relay took to say so.
    took: Duration,
}

/// What a client knows of it. Held while it asks: legs that come up together ask once.
#[derive(Default)]
pub(crate) struct Finder(
    tokio::sync::Mutex<Option<Known>>,
    std::sync::Mutex<Option<Closed>>,
);

/// The network this device is in lets nothing through to the endpoint `to`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Closed {
    to: SocketAddr,
    /// This device's address on the way there. Another one is another network.
    from: Option<IpAddr>,
    /// How often in a row that was found.
    times: usize,
    until: Instant,
}

impl Closed {
    fn holds(&self, from: Option<IpAddr>, now: Instant) -> bool {
        self.from == from && now < self.until
    }

    /// It was found again, or for the first time, to be so.
    fn found(before: Option<Closed>, to: SocketAddr, from: Option<IpAddr>, now: Instant) -> Closed {
        let before = before.filter(|b| b.from == from);
        if let Some(b) = before.filter(|b| b.holds(from, now)) {
            return b; // (by legs of one call that set out together)
        }
        let times = before.map_or(1, |b| b.times + 1);
        let until = now + CLOSED_FOR[times.min(CLOSED_FOR.len()) - 1];
        Closed {
            to,
            from,
            times,
            until,
        }
    }
}

/// The address this device goes to `to` from. Nothing is sent.
fn our_address(to: SocketAddr) -> Option<IpAddr> {
    let any: SocketAddr = match to {
        SocketAddr::V4(_) => ([0, 0, 0, 0], 0).into(),
        SocketAddr::V6(_) => ([0u16; 8], 0).into(),
    };
    let socket = std::net::UdpSocket::bind(any).ok()?;
    socket.connect(to).ok()?;
    Some(socket.local_addr().ok()?.ip())
}

impl Client {
    /// Ask where call media goes before a call needs it — again if it is known, for how long the
    /// relay takes to answer is what the way there is given (the link may be another by now). Legs
    /// that come up meanwhile go by what is known.
    pub async fn find_call_media(&self) {
        if !self.may_use_quic() {
            return;
        }
        let known = self.quic.0.lock().await.as_ref().map(|known| known.at);
        let asked = async {
            match known {
                None => drop(self.quic_endpoint().await),
                Some(at) if at.elapsed() < LATELY => {}
                Some(_) => {
                    if let Some(now) = self.ask_quic_endpoint().await {
                        *self.quic.0.lock().await = Some(now);
                    }
                }
            }
        };
        let _ = tokio::time::timeout(SLOW_CONNECT_TIMEOUT, asked).await;
    }

    async fn ask_quic_endpoint(&self) -> Option<Known> {
        let asked = Instant::now();
        let request = self.http.get(format!("{}/v1/call/quic", self.base_url));
        let endpoint: Endpoint = request.send().await.ok()?.json().await.ok()?;
        Some(Known {
            endpoint,
            at: Instant::now(),
            took: asked.elapsed(),
        })
    }

    /// The endpoint, how long the relay took to name it, and whether it was known already.
    async fn quic_endpoint(&self) -> Option<(Endpoint, Duration, bool)> {
        let mut known = self.quic.0.lock().await;
        if let Some(known) = known.as_ref().filter(|known| known.at.elapsed() < KEPT) {
            return Some((known.endpoint.clone(), known.took, true));
        }
        let now = self.ask_quic_endpoint().await?;
        let found = (now.endpoint.clone(), now.took, false);
        *known = Some(now);
        Some(found)
    }

    async fn forget_quic_endpoint(&self, endpoint: &Endpoint) {
        self.quic
            .0
            .lock()
            .await
            .take_if(|known| known.endpoint == *endpoint);
    }

    /// Did QUIC get nowhere a while ago, in the network this device is still in?
    pub(crate) fn quic_is_closed(&self) -> bool {
        let closed = *self.quic.1.lock().unwrap_or_else(|p| p.into_inner());
        closed.is_some_and(|c| c.holds(our_address(c.to), Instant::now()))
    }

    /// Nothing came back from `to` in time, and the WebSocket has just got through: it is not the
    /// link, and not the relay.
    pub(crate) fn quic_got_nowhere(&self, to: SocketAddr) {
        let mut closed = self.quic.1.lock().unwrap_or_else(|p| p.into_inner());
        *closed = Some(Closed::found(*closed, to, our_address(to), Instant::now()));
    }

    /// Go into the room `call_id` over QUIC: find the endpoint, connect, join. An error when there is
    /// none, or it could not be reached in a few seconds — with where it was, if nothing came back.
    pub(crate) async fn join_over_quic(
        &self,
        call_id: &str,
    ) -> Result<QuicMedia, Option<SocketAddr>> {
        // (A link this slow to answer is as slow to connect: there, and back, twice.)
        let within = |took: Duration| (3 * took).clamp(CONNECT_TIMEOUT, SLOW_CONNECT_TIMEOUT);
        let first = tokio::time::timeout(CONNECT_TIMEOUT, self.quic_endpoint());
        let (endpoint, took, kept) = first.await.ok().flatten().ok_or(None)?;
        let tried = OnceLock::new();
        let joined = async {
            let first = self.go_to(&endpoint, call_id, &tried).await;
            if first.is_some() || !kept {
                return first;
            }
            // Another certificate, perhaps: the relay was restarted.
            self.forget_quic_endpoint(&endpoint).await;
            let (now, _, _) = self.quic_endpoint().await?;
            if now == endpoint {
                return None;
            }
            self.go_to(&now, call_id, &tried).await
        };
        match tokio::time::timeout(within(took), joined).await {
            Ok(Some(joined)) => {
                *self.quic.1.lock().unwrap_or_else(|p| p.into_inner()) = None;
                Ok(joined)
            }
            Ok(None) => Err(None),
            Err(_) => {
                self.forget_quic_endpoint(&endpoint).await;
                tokio::time::sleep(SEAT_BACK).await;
                Err(tried.get().copied())
            }
        }
    }

    async fn go_to(
        &self,
        endpoint: &Endpoint,
        call_id: &str,
        tried: &OnceLock<SocketAddr>,
    ) -> Option<QuicMedia> {
        if !endpoint.enabled || endpoint.port == 0 {
            return None;
        }
        let hash: [u8; 32] = STANDARD_NO_PAD
            .decode(&endpoint.cert_sha256)
            .ok()?
            .try_into()
            .ok()?;
        let base = reqwest::Url::parse(&self.base_url).ok()?;
        let host = base.host_str()?.to_string();
        let addr = tokio::net::lookup_host((host.as_str(), endpoint.port))
            .await
            .ok()?
            .next()?;
        let _ = tried.set(addr);
        let token = self.access_token.as_deref();
        QuicMedia::connect(addr, &host, hash, call_id, token)
            .await
            .ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_network_is_tried_again_ever_less_often_and_another_one_at_once() {
        let to: SocketAddr = ([192, 0, 2, 1], 4480).into();
        let office = Some(IpAddr::from([10, 0, 0, 7]));
        let home = Some(IpAddr::from([192, 168, 1, 7]));
        let start = Instant::now();
        let mut now = start;
        let mut closed = None;
        let mut waits = Vec::new();
        for _ in 0..4 {
            let c = Closed::found(closed, to, office, now);
            // The other legs of the same call find it too: that is once.
            assert_eq!(Closed::found(Some(c), to, office, now), c);
            assert!(c.holds(office, now) && !c.holds(home, now) && !c.holds(None, now));
            waits.push((c.until - now).as_secs() / 60);
            assert!(!c.holds(office, c.until));
            (closed, now) = (Some(c), c.until);
        }
        assert_eq!(waits, [2, 30, 360, 360]);
        let elsewhere = Closed::found(closed, to, home, start);
        assert_eq!((elsewhere.times, elsewhere.from), (1, home));
    }
}
