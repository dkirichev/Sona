//! The relay's HTTP client: how long a request may wait, and what it does about a connection
//! that died.
//!
//! Without bounds a request written into a connection that died — a pooled connection after
//! the network went away or changed, a captive portal, a stalled Wi-Fi — waits for the OS
//! to give up on the connection (many minutes) or for ever when something on the path
//! keeps accepting and never answers. Shells hold their own locks across some requests,
//! so one such request could freeze an app. Every ordinary request is therefore bounded:
//! the connection must open within [`CONNECT`], and an answer must start, and keep coming,
//! within [`ANSWER`] (a read timeout: it covers the time to the response headers and any
//! pause in the body, never the length of a body that keeps arriving). Through a proxy
//! (Tor) both are longer: circuits are slow to build.
//!
//! Uploads of unbounded size (attachments, history-sync blobs) go through a second client
//! bounded only on connecting: their answer comes after the whole body is sent, which on a
//! slow link can take minutes, and a timeout on it would cut a legitimate upload. Nothing
//! here is a long poll; the delivery socket is a WebSocket with its own keepalive.
//!
//! **Not one connection's word.** [`ANSWER`] is what a bad link may need, and far too long to
//! find out that a connection is dead: the network was away for a moment, or is another one now,
//! or the machine slept, and the pooled connection takes the request and never answers, while a
//! fresh one would at once. So a request that has no answer after [`AGAIN`] goes out **again on
//! a fresh connection**, beside the first ([`Ask::send`]), and the first answer is taken. The
//! pool goes with it: what else is in it is as old. This is only for requests the relay may see
//! twice — reads, and an envelope, which it knows by its id — and each of them says so
//! ([`Http::get`], [`Ask::again_is_the_same`]); any other is written once.
//!
//! A slow link must not get everything twice. An answer that took long makes the next requests
//! wait longer before they go again, up to [`AGAIN_AT_MOST`] ([`Http::learn`]); and a large body
//! has the time a slow link needs for it, which is past that: it goes once.
//!
//! The pool is also dropped, before anybody has to wait, when the shell has word that the
//! network changed ([`Http::network_changed`]), and when the machine has slept (an idle
//! connection's age is told by a clock that stops then).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime};

use tokio::sync::watch;

/// The longest a connection to the relay (or the proxy's tunnel to it) may take to open.
#[cfg(not(test))]
const CONNECT: Duration = Duration::from_secs(15);
#[cfg(test)]
const CONNECT: Duration = Duration::from_millis(600);
/// The longest an ordinary request may wait for its answer to start, or for its next part.
#[cfg(not(test))]
const ANSWER: Duration = Duration::from_secs(20);
#[cfg(test)]
const ANSWER: Duration = Duration::from_millis(1000);
/// Both, through a SOCKS proxy.
const PROXIED_CONNECT: Duration = Duration::from_secs(60);
const PROXIED_ANSWER: Duration = Duration::from_secs(60);

/// A request with no answer yet goes out again after this long…
#[cfg(not(test))]
const AGAIN: Duration = Duration::from_secs(2);
#[cfg(test)]
const AGAIN: Duration = Duration::from_millis(100);
/// … and, still without one, once more after this many times that.
const ONCE_MORE: f64 = 2.5;
/// … but none later than this after the first: each of them then has its end, a connect that
/// does not come about included, by the time the first one's [`ANSWER`] is up.
const AGAIN_AT_MOST: Duration = ANSWER.saturating_sub(CONNECT);
/// The same two, through a SOCKS proxy.
const PROXIED_AGAIN: Duration = Duration::from_secs(8);
const PROXIED_AGAIN_AT_MOST: Duration = Duration::from_secs(20);
/// At the shell's word that the network changed, what has waited at least this long goes again.
#[cfg(not(test))]
const WAITED: Duration = Duration::from_millis(500);
#[cfg(test)]
const WAITED: Duration = Duration::from_millis(20);
/// What the slowest link worth a second try sends in a second: a larger body has that much
/// longer before it counts as unanswered.
const SLOW_LINK_BYTES: u64 = 16_000;
/// The wall clock ran this much further than the monotonic one since the last request: the
/// machine slept.
const SLEPT: Duration = Duration::from_secs(10);

/// What a client built by [`build_http`] carries.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Traffic {
    /// Requests and answers of bounded size: connect and answer bounded.
    Ordinary,
    /// Uploads of unbounded size, and the app's update downloads: connect bounded only.
    Bulk,
}

/// A relay's HTTP client over a pool of connections that is replaced when it is no longer to be
/// trusted (see the module docs).
pub(crate) struct Http {
    access_token: Option<String>,
    proxy: Option<String>,
    traffic: Traffic,
    pool: StdMutex<Pool>,
    /// Milliseconds after which an unanswered request goes again, as this link is.
    again: AtomicU64,
    /// Counts the shell's words that the network changed.
    network: watch::Sender<u64>,
    /// Connections made before this were found to be of no use ([`Http::doubts`]). Shared with the
    /// client beside this one ([`Http::beside`]).
    doubted: Arc<watch::Sender<Option<tokio::time::Instant>>>,
}

struct Pool {
    client: reqwest::Client,
    /// Which one it is, of this [`Http`]'s, and since when.
    number: u64,
    made: tokio::time::Instant,
    /// When a request was last given to it, by both clocks.
    used: (SystemTime, Instant),
}

impl Http {
    pub(crate) fn new(access_token: Option<&str>, proxy: Option<&str>, traffic: Traffic) -> Self {
        let http = Self {
            access_token: access_token.map(str::to_string),
            proxy: proxy.map(str::to_string),
            traffic,
            pool: StdMutex::new(Pool {
                client: build_http(access_token, proxy, traffic),
                number: 0,
                made: tokio::time::Instant::now(),
                used: (SystemTime::now(), Instant::now()),
            }),
            again: AtomicU64::new(0),
            network: watch::Sender::new(0),
            doubted: Arc::new(watch::Sender::new(None)),
        };
        http.again.store(http.again_base(), Relaxed);
        http
    }

    /// Another client of the same relay for `traffic`, with connections of its own: what one of the
    /// two finds out about connections as old as the other's holds for those too.
    pub(crate) fn beside(&self, traffic: Traffic) -> Self {
        let (token, proxy) = (self.access_token.as_deref(), self.proxy.as_deref());
        Self {
            doubted: self.doubted.clone(),
            ..Self::new(token, proxy, traffic)
        }
    }

    /// A read. The relay may see it twice.
    pub(crate) fn get(&self, url: impl reqwest::IntoUrl) -> Ask<'_> {
        self.ask(reqwest::Method::GET, url).again_is_the_same()
    }

    /// A read that is not free to repeat: it uses something up at the relay, or has a large
    /// answer.
    pub(crate) fn get_once(&self, url: impl reqwest::IntoUrl) -> Ask<'_> {
        self.ask(reqwest::Method::GET, url)
    }

    pub(crate) fn post(&self, url: impl reqwest::IntoUrl) -> Ask<'_> {
        self.ask(reqwest::Method::POST, url)
    }

    pub(crate) fn put(&self, url: impl reqwest::IntoUrl) -> Ask<'_> {
        self.ask(reqwest::Method::PUT, url)
    }

    fn ask(&self, method: reqwest::Method, url: impl reqwest::IntoUrl) -> Ask<'_> {
        let (client, pool) = self.pooled();
        Ask {
            http: self,
            request: client.request(method, url),
            pool,
            again: false,
        }
    }

    /// The network is another one now, or back: every connection made before is suspect, and
    /// what waits for an answer goes again at once.
    pub(crate) fn network_changed(&self) {
        self.network_back(None);
    }

    /// The same, seen by something that got through and was begun at `begun`: that, and what was
    /// made since, is not suspect.
    pub(crate) fn network_back(&self, begun: Option<tokio::time::Instant>) {
        self.start_over(begun);
        self.again.store(self.again_base(), Relaxed);
        self.network.send_modify(|n| *n += 1);
    }

    /// A connection as old as those here says nothing when it is asked to: the same again, but this
    /// is no other link, and what is known of how slow it is stays.
    pub(crate) fn gone_silent(&self) {
        self.start_over(None);
        self.network.send_modify(|n| *n += 1);
    }

    fn start_over(&self, begun: Option<tokio::time::Instant>) {
        let mut pool = self.pool.lock().unwrap();
        self.renew(&mut pool);
        self.doubt_before(begun.unwrap_or(pool.made));
    }

    /// An answer that is not here after this long is late, as this link is: as long as the slowest
    /// one took lately, and half of [`AGAIN`] at least.
    pub(crate) fn late_after(&self) -> Duration {
        Duration::from_millis(self.again.load(Relaxed) / 2)
    }

    /// Hears when a connection from before was found dead: a fresh one answered what it did not,
    /// or the shell had word that the network changed. A socket as old as that may be dead too.
    pub(crate) fn doubts(&self) -> watch::Receiver<Option<tokio::time::Instant>> {
        self.doubted.subscribe()
    }

    /// Every connection made before now is suspect.
    pub(crate) fn doubt(&self) {
        self.doubt_before(tokio::time::Instant::now());
    }

    fn doubt_before(&self, made: tokio::time::Instant) {
        self.doubted
            .send_modify(|before| *before = (*before).max(Some(made)));
    }

    /// The pool to use, and its number.
    fn pooled(&self) -> (reqwest::Client, u64) {
        let mut pool = self.pool.lock().unwrap();
        let (wall, clock) = pool.used;
        let slept = wall
            .elapsed()
            .is_ok_and(|passed| passed > clock.elapsed() + SLEPT);
        if slept
            || self
                .doubted
                .borrow()
                .is_some_and(|before| pool.made < before)
        {
            self.renew(&mut pool);
        }
        pool.used = (SystemTime::now(), Instant::now());
        (pool.client.clone(), pool.number)
    }

    /// A pool without the connection that did not answer, which was one of pool `number`: the one
    /// that replaced that already, or a new one.
    fn instead_of(&self, number: u64) -> (reqwest::Client, u64, tokio::time::Instant) {
        let mut pool = self.pool.lock().unwrap();
        if pool.number == number {
            self.renew(&mut pool);
        }
        (pool.client.clone(), pool.number, pool.made)
    }

    fn renew(&self, pool: &mut Pool) {
        let (token, proxy) = (self.access_token.as_deref(), self.proxy.as_deref());
        pool.client = build_http(token, proxy, self.traffic);
        pool.number += 1;
        pool.made = tokio::time::Instant::now();
    }

    fn again_base(&self) -> u64 {
        let base = if self.proxy.is_some() {
            PROXIED_AGAIN
        } else {
            AGAIN
        };
        base.as_millis() as u64
    }

    fn again_at_most(&self) -> Duration {
        if self.proxy.is_some() {
            PROXIED_AGAIN_AT_MOST
        } else {
            AGAIN_AT_MOST
        }
    }

    /// When a request with a body of `size` that has no answer goes again, counted from its start:
    /// twice at most, on a slow link once, and with a large body not at all.
    fn again_at(&self, size: u64) -> impl Iterator<Item = Duration> {
        let first = Duration::from_millis(self.again.load(Relaxed));
        let (allowance, at_most) = (time_for(size), self.again_at_most());
        [first, first.mul_f64(ONCE_MORE)]
            .into_iter()
            .map(move |at| at + allowance)
            .filter(move |at| *at <= at_most)
    }

    /// The relay took `took` to answer a request with a body of `size`: wait twice that for the
    /// next ones before they go again. At once when it is more than so far, slowly back.
    fn learn(&self, took: Duration, size: u64) {
        let took = took.saturating_sub(time_for(size)) * 2;
        let at_most = self.again_at_most().as_millis() as u64;
        let wanted = (took.as_millis() as u64).clamp(self.again_base(), at_most);
        let now = self.again.load(Relaxed);
        let next = if wanted >= now {
            wanted
        } else {
            now - (now - wanted).div_ceil(8)
        };
        self.again.store(next, Relaxed);
    }
}

fn time_for(size: u64) -> Duration {
    Duration::from_millis(size * 1000 / SLOW_LINK_BYTES)
}

/// A request being made ([`Http::get`], [`Http::post`], …).
pub(crate) struct Ask<'a> {
    http: &'a Http,
    request: reqwest::RequestBuilder,
    /// The number of the pool it was made for.
    pool: u64,
    again: bool,
}

impl Ask<'_> {
    pub(crate) fn json<T: serde::Serialize + ?Sized>(mut self, json: &T) -> Self {
        self.request = self.request.json(json);
        self
    }

    pub(crate) fn query<T: serde::Serialize + ?Sized>(mut self, query: &T) -> Self {
        self.request = self.request.query(query);
        self
    }

    pub(crate) fn header(mut self, name: &'static str, value: &str) -> Self {
        self.request = self.request.header(name, value);
        self
    }

    pub(crate) fn body(mut self, body: impl Into<reqwest::Body>) -> Self {
        self.request = self.request.body(body);
        self
    }

    /// The relay may see this request twice and nothing but the first counts: it may go again if
    /// it has no answer.
    pub(crate) fn again_is_the_same(mut self) -> Self {
        self.again = true;
        self
    }

    /// Send it, and wait for the answer to start: the first, if it went out more than once.
    ///
    /// The error, if there is no answer, is one of a try that may have reached the relay if any
    /// may have: `is_connect` says that none did. Nor is a refusal for rate (`429`) the answer to
    /// an envelope while another copy of it may be in: it is only if none can be.
    pub(crate) async fn send(self) -> reqwest::Result<reqwest::Response> {
        let Self {
            http,
            request,
            mut pool,
            again,
        } = self;
        let (client, request) = request.build_split();
        let request = request?;
        let copy = request.try_clone().filter(|_| again);
        let Some(copy) = copy else {
            return client.execute(request).await;
        };
        // To a read "later" is the answer; of an envelope another copy may be in all the same.
        let read = copy.method() == reqwest::Method::GET;
        let size = copy
            .body()
            .and_then(|b| b.as_bytes())
            .map_or(0, |b| b.len() as u64);
        let started = tokio::time::Instant::now();
        let mut at = http.again_at(size).peekable();
        let mut network = http.network.subscribe();
        // Each try says how long it took itself, and since when there was a fresh pool for it, if
        // it had one.
        let try_now = |client: reqwest::Client, request, made| async move {
            let since = Instant::now();
            (client.execute(request).await, since.elapsed(), made)
        };
        let mut out = futures_util::stream::FuturesUnordered::new();
        out.push(try_now(client, request, None));
        let mut failed: Option<reqwest::Error> = None;
        let mut refused: Option<reqwest::Response> = None;
        // (A connection that ends under a request is replaced once, and the platform's word is
        // taken once: whatever else happens, there are never more than five.)
        let (mut ended, mut told) = (false, false);
        loop {
            let next = at.peek().map(|at| started + *at);
            let next = next.filter(|_| refused.is_none());
            let fresh = tokio::select! {
                biased;
                answer = futures_util::StreamExt::next(&mut out) => match answer {
                    Some((Ok(answer), took, made)) => {
                        http.learn(took, size);
                        if let Some(made) = made {
                            http.doubt_before(made);
                        }
                        if read || answer.status() != reqwest::StatusCode::TOO_MANY_REQUESTS {
                            return Ok(answer);
                        }
                        refused = Some(answer);
                        false
                    }
                    // It had its whole time, and whatever went after it as good as that.
                    Some((Err(e), ..)) if e.is_timeout() && !e.is_connect() => return Err(e),
                    Some((Err(e), ..)) => {
                        let died = !e.is_connect();
                        if failed.as_ref().is_none_or(reqwest::Error::is_connect) {
                            failed = Some(e);
                        }
                        died && refused.is_none() && !std::mem::replace(&mut ended, true)
                    }
                    None => {
                        return match (refused, failed) {
                            (Some(answer), None) => Ok(answer),
                            (Some(answer), Some(e)) if e.is_connect() => Ok(answer),
                            (_, failed) => Err(failed.expect("every try failed")),
                        }
                    }
                },
                () = tokio::time::sleep_until(next.unwrap_or(started)), if next.is_some() => {
                    at.next();
                    true
                }
                Ok(()) = network.changed(), if !told && refused.is_none() => {
                    told = started.elapsed() >= WAITED;
                    told
                }
            };
            if fresh {
                if let Some(copy) = copy.try_clone() {
                    let (client, number, made) = http.instead_of(pool);
                    pool = number;
                    out.push(try_now(client, copy, Some(made)));
                }
            }
        }
    }
}

/// Build an HTTP client, attaching the access token as a default header when present
/// (marked sensitive so proxies/logging layers redact it) and routing through the
/// SOCKS5 proxy when one is set.
pub(crate) fn build_http(
    access_token: Option<&str>,
    proxy: Option<&str>,
    traffic: Traffic,
) -> reqwest::Client {
    let mut builder = reqwest::Client::builder();
    if let Some(token) = access_token {
        let mut headers = reqwest::header::HeaderMap::new();
        if let Ok(mut v) = reqwest::header::HeaderValue::from_str(token) {
            v.set_sensitive(true);
            headers.insert(crate::ACCESS_HEADER, v);
        }
        builder = builder.default_headers(headers);
    }
    let (connect, answer) = if proxy.is_some() {
        (PROXIED_CONNECT, PROXIED_ANSWER)
    } else {
        (CONNECT, ANSWER)
    };
    builder = builder.connect_timeout(connect);
    if traffic == Traffic::Ordinary {
        builder = builder.read_timeout(answer);
    }
    if let Some(url) = proxy {
        // FAIL CLOSED: when a proxy is configured but its URL doesn't parse (corrupted
        // prefs edited outside the app — the settings path validates before saving),
        // every request must fail rather than silently go direct. A Tor user's traffic
        // leaking to the network unproxied is strictly worse than an outage, so the
        // fallback proxy is a guaranteed-dead loopback port.
        let p = reqwest::Proxy::all(url).unwrap_or_else(|_| {
            reqwest::Proxy::all("socks5h://127.0.0.1:1").expect("static fallback proxy parses")
        });
        builder = builder.proxy(p);
    }
    builder.build().expect("reqwest client builds")
}

#[cfg(test)]
#[path = "http_tests.rs"]
mod tests;
