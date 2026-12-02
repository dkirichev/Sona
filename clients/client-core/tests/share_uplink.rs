//! A screen share over a link that cannot carry it.
//!
//! The report this exists for: "when the person sharing has a bad connection, the share
//! gets really laggy". It was not the encoder and it was not the receiver. The sender
//! encoded at a fixed 3 Mb/s whatever the link could carry, and everything the link could
//! not carry was *accepted* — by the kernel's TCP send buffer on the WebSocket path, by
//! quinn's 10 MB send window on the QUIC one — and delivered late. Nothing was ever
//! dropped, so nothing ever caught up: the picture slid further into the past for as long
//! as the share ran, and on the WebSocket path the voice queued behind it.
//!
//! These tests put a real media session through a shaped link — by default behind an
//! **unbounded** queue, the worst case and the honest model of a bufferbloated home
//! uplink — and measure how old a frame is when the far end finally shows it. Every frame
//! carries the time it was captured, painted into its own pixels, so the measurement does
//! not trust anything the engine says about itself.
//!
//! Two of them run everywhere, small and loose enough for a debug build on a shared CI
//! machine. Six more are gates all the same, but ask for a frame rate, or compare one
//! stretch of a call with another to within a frame or two a second — which an
//! unoptimised encoder on a machine short of cores cannot deliver, whatever the link
//! is doing (it was tried, three times: the link at its top rung, and the picture at
//! six to ten frames a second for want of a processor).
//! Those are `gate_*`, for an optimised build before anything here is released. The
//! rest is [`matrix`]: every kind of bad link worth naming, at full screen size —
//!
//! ```text
//! cargo test --release --test share_uplink -- --ignored gate_
//! cargo test --release --test share_uplink -- --ignored --nocapture matrix
//! MATRIX=quic-up250k cargo test --release --test share_uplink -- --ignored --nocapture matrix
//! ```

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use client_core::call::{AudioIo, CallTicket, SAMPLES_PER_FRAME};
use client_core::media::{
    run_media_call, video, MediaEvent, MediaIo, MediaSink, MediaToggles, NoScreenAudio, NoVideo,
    Track, VideoSource, SCREEN_AUDIO_SAMPLES,
};
use client_core::Client;

mod common;
use common::spawn_relay;

// ── A link with a rate, a length and a queue ────────────────────────────────────────

/// One direction's capacity over time: `(from this many ms into the run, bits/s)`.
/// Empty means unshaped. A rate of 0 is an outage: everything waits.
type Schedule = Vec<(u64, u64)>;

/// What stands between one client and the relay.
#[derive(Clone, Default)]
struct LinkSpec {
    /// Client → relay.
    up: Schedule,
    /// Relay → client.
    down: Schedule,
    /// One-way latency, each direction.
    delay_ms: u64,
    /// Extra latency that wanders between 0 and this, re-drawn ten times a second.
    /// Order is kept — this is a queue somewhere breathing, not packets overtaking.
    jitter_ms: u64,
    /// Share of packets lost outright. UDP only: a TCP forwarder cannot lose a byte.
    loss: f64,
    /// Deepest the bottleneck queue may get, as time at the current rate. `None` is
    /// unbounded — nothing is ever dropped, which is the hostile case: loss is the only
    /// thing a transport's own congestion control listens to, and a queue that never
    /// drops never tells it anything. `Some` is an ordinary router: UDP past the limit
    /// is tail-dropped, TCP stops being read.
    queue_ms: Option<u64>,
}

impl LinkSpec {
    fn up(bps: u64) -> LinkSpec {
        LinkSpec {
            up: vec![(0, bps)],
            ..LinkSpec::default()
        }
    }
    fn down(bps: u64) -> LinkSpec {
        LinkSpec {
            down: vec![(0, bps)],
            ..LinkSpec::default()
        }
    }
    fn up_schedule(up: Schedule) -> LinkSpec {
        LinkSpec {
            up,
            ..LinkSpec::default()
        }
    }
    fn delay(mut self, ms: u64) -> LinkSpec {
        self.delay_ms = ms;
        self
    }
    fn jitter(mut self, ms: u64) -> LinkSpec {
        self.jitter_ms = ms;
        self
    }
    fn loss(mut self, share: f64) -> LinkSpec {
        self.loss = share;
        self
    }
    fn queue(mut self, ms: u64) -> LinkSpec {
        self.queue_ms = Some(ms);
        self
    }
}

fn rate_at(schedule: &Schedule, at: Duration) -> Option<u64> {
    let ms = at.as_millis() as u64;
    schedule
        .iter()
        .rev()
        .find(|(from, _)| *from <= ms)
        .map(|(_, bps)| *bps)
}

/// Hands a chunk on, to be released at the given moment.
type Deliver = Box<dyn FnOnce(Vec<u8>, Instant) + Send>;

/// One direction of a link: a leaky bucket with no burst credit (an idle link does not
/// bank capacity for later), then the path's latency.
struct Pipe {
    tx: tokio::sync::mpsc::UnboundedSender<(Vec<u8>, Deliver)>,
    /// Bytes waiting for the bucket.
    queued: Arc<AtomicUsize>,
    schedule: Schedule,
    epoch: Instant,
    queue_ms: Option<u64>,
    loss: f64,
    dice: Mutex<u32>,
}

fn xorshift(mut x: u32) -> u32 {
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    x
}

impl Pipe {
    fn new(schedule: Schedule, spec: &LinkSpec, epoch: Instant) -> Arc<Pipe> {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(Vec<u8>, Deliver)>();
        let pipe = Arc::new(Pipe {
            tx,
            queued: Arc::default(),
            schedule,
            epoch,
            queue_ms: spec.queue_ms,
            loss: spec.loss,
            dice: Mutex::new(0x2545_f491),
        });
        let (p, delay_ms, jitter_ms) = (pipe.clone(), spec.delay_ms, spec.jitter_ms);
        tokio::spawn(async move {
            let mut next_free = Instant::now();
            let mut rng = 0x9e37_79b9u32;
            let mut wander = (0u64, Instant::now());
            // Latency never lets a later chunk out before an earlier one.
            let mut last_release = Instant::now();
            while let Some((bytes, deliver)) = rx.recv().await {
                loop {
                    match rate_at(&p.schedule, p.epoch.elapsed()) {
                        None => break,
                        Some(0) => tokio::time::sleep(Duration::from_millis(10)).await,
                        Some(bps) => {
                            let now = Instant::now();
                            if next_free > now {
                                tokio::time::sleep(next_free - now).await;
                                continue; // the rate may have changed while this waited
                            }
                            let cost =
                                Duration::from_secs_f64(bytes.len() as f64 * 8.0 / bps as f64);
                            next_free = next_free.max(now) + cost;
                            break;
                        }
                    }
                }
                p.queued.fetch_sub(bytes.len(), Ordering::Relaxed);
                if jitter_ms > 0 && wander.1.elapsed() >= Duration::from_millis(100) {
                    rng = xorshift(rng);
                    wander = (rng as u64 % (jitter_ms + 1), Instant::now());
                }
                let at =
                    (Instant::now() + Duration::from_millis(delay_ms + wander.0)).max(last_release);
                last_release = at;
                deliver(bytes, at);
            }
        });
        pipe
    }

    /// No room for more: a TCP forwarder waits, a UDP one drops.
    fn full(&self) -> bool {
        let Some(ms) = self.queue_ms else {
            return false;
        };
        // During an outage the queue is whatever it was sized for before it.
        let now = self.epoch.elapsed().as_millis() as u64;
        let bps = self
            .schedule
            .iter()
            .rev()
            .find(|(from, bps)| *from <= now && *bps > 0)
            .map(|(_, bps)| *bps);
        bps.is_some_and(|bps| self.queued.load(Ordering::Relaxed) as u64 * 8000 > bps * ms)
    }

    fn lose(&self) -> bool {
        if self.loss <= 0.0 {
            return false;
        }
        let mut dice = self.dice.lock().unwrap();
        *dice = xorshift(*dice);
        (*dice as f64 / u32::MAX as f64) < self.loss
    }

    fn push(&self, bytes: Vec<u8>, deliver: Deliver) {
        self.queued.fetch_add(bytes.len(), Ordering::Relaxed);
        let _ = self.tx.send((bytes, deliver));
    }
}

struct Link {
    up: Arc<Pipe>,
    down: Arc<Pipe>,
}

impl Link {
    fn new(spec: &LinkSpec, epoch: Instant) -> Arc<Link> {
        Arc::new(Link {
            up: Pipe::new(spec.up.clone(), spec, epoch),
            down: Pipe::new(spec.down.clone(), spec, epoch),
        })
    }
}

/// Copy one direction of a TCP connection through a pipe, in order.
async fn carry(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    pipe: Arc<Pipe>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<(Vec<u8>, Instant)>();
    let writer = tokio::spawn(async move {
        while let Some((bytes, at)) = out_rx.recv().await {
            tokio::time::sleep_until(at.into()).await;
            if to.write_all(&bytes).await.is_err() {
                break;
            }
        }
    });
    // Packet-sized reads: the bucket then releases the stream the way a link would.
    let mut buf = vec![0u8; 1200];
    loop {
        while pipe.full() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        match from.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let out = out_tx.clone();
                pipe.push(
                    buf[..n].to_vec(),
                    Box::new(move |bytes, at| {
                        let _ = out.send((bytes, at));
                    }),
                );
            }
        }
    }
    writer.abort();
}

/// A TCP forwarder to `upstream` through `link`.
async fn shaped_tcp(upstream: std::net::SocketAddr, link: Arc<Link>) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let link = link.clone();
            tokio::spawn(async move {
                let Ok(server) = tokio::net::TcpStream::connect(upstream).await else {
                    return;
                };
                let _ = client.set_nodelay(true);
                let _ = server.set_nodelay(true);
                let (cr, cw) = client.into_split();
                let (sr, sw) = server.into_split();
                let up = tokio::spawn(carry(cr, sw, link.up.clone()));
                let down = tokio::spawn(carry(sr, cw, link.down.clone()));
                let (stop_up, stop_down) = (up.abort_handle(), down.abort_handle());
                tokio::select! {
                    _ = up => {}
                    _ = down => {}
                }
                stop_up.abort();
                stop_down.abort();
            });
        }
    });
    addr
}

/// The same link for a QUIC leg: a UDP forwarder to `upstream` through `link`.
async fn shaped_udp(upstream: std::net::SocketAddr, link: Arc<Link>) -> u16 {
    let front = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let back = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
    back.connect(upstream).await.unwrap();
    let port = front.local_addr().unwrap().port();
    let client: Arc<Mutex<Option<std::net::SocketAddr>>> = Arc::default();
    {
        let (front, back, client, link) =
            (front.clone(), back.clone(), client.clone(), link.clone());
        tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            while let Ok((n, from)) = front.recv_from(&mut buf).await {
                *client.lock().unwrap() = Some(from);
                if link.up.lose() || link.up.full() {
                    continue;
                }
                let back = back.clone();
                link.up.push(
                    buf[..n].to_vec(),
                    Box::new(move |bytes, at| {
                        tokio::spawn(async move {
                            tokio::time::sleep_until(at.into()).await;
                            let _ = back.send(&bytes).await;
                        });
                    }),
                );
            }
        });
    }
    tokio::spawn(async move {
        let mut buf = vec![0u8; 2048];
        while let Ok(n) = back.recv(&mut buf).await {
            let Some(to) = *client.lock().unwrap() else {
                continue;
            };
            if link.down.lose() || link.down.full() {
                continue;
            }
            let front = front.clone();
            link.down.push(
                buf[..n].to_vec(),
                Box::new(move |bytes, at| {
                    tokio::spawn(async move {
                        tokio::time::sleep_until(at.into()).await;
                        let _ = front.send_to(&bytes, to).await;
                    });
                }),
            );
        }
    });
    port
}

// ── A screen that says what time it is ──────────────────────────────────────────────

/// The capture time is painted as this many bits, one square each, along the top edge.
const STAMP_BITS: usize = 24;

/// What is on the screen being shared.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Content {
    /// Every pixel changes every frame: smooth shapes in motion with fine grain over
    /// them. Not a gradient (an encoder with nothing to say never fills the link) and
    /// not white noise (which costs the same at every quantiser, so no bitrate target
    /// can be met) — the middle that a playing video sits in, where spending fewer bits
    /// buys a coarser picture rather than an impossible one.
    Busy,
    /// A page of text in a window: three seconds of scrolling, three of reading. What a
    /// screen share mostly is — and the content whose keyframes are largest, because
    /// text is all edges.
    Desktop,
    /// The same page, not moving at all.
    Still,
}

fn mix(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}

/// A tall page of something with the statistics of text: rows of glyph-sized cells,
/// each a fixed pattern of dark pixels, in words and paragraphs.
fn text_page(w: usize, rows: usize) -> Vec<u8> {
    let mut page = vec![236u8; w * rows];
    let margin = w / 24;
    for y in 0..rows {
        let (line, ly) = (y / 22, y % 22);
        if ly >= 13 || line % 9 == 8 {
            continue; // leading between lines, and a blank line between paragraphs
        }
        for x in margin..w - margin {
            let (cell, cx) = (x / 9, x % 9);
            if cx >= 7 || mix((line * 131 + cell) as u32).is_multiple_of(6) {
                continue; // between glyphs, and between words
            }
            let glyph = mix((line * 7919 + cell) as u32) % 64;
            if mix(glyph * 977 + (cx * 16 + ly) as u32) % 100 < 42 {
                page[y * w + x] = 38;
            }
        }
    }
    page
}

/// A real page, if one was supplied: `MATRIX_PAGE` names a file of raw 8-bit luma, `w`
/// pixels wide and at least `rows` tall (a rendered document, a screenshot). The
/// synthetic page above is deliberately the hard case — every glyph is noise — and a
/// real one is what says how large frames are in practice.
fn real_page(w: usize, rows: usize) -> Option<Vec<u8>> {
    let page = std::fs::read(std::env::var("MATRIX_PAGE").ok()?).ok()?;
    (page.len() >= w * rows && page.len() % w == 0).then_some(page)
}

/// A screen at 20 fps, stamped with its own capture time, decimated to whatever width
/// the engine asks for (as the real capture sources are).
struct StampedScreen {
    epoch: Instant,
    last: Instant,
    n: u32,
    w: usize,
    h: usize,
    content: Content,
    want_width: Arc<AtomicU32>,
    sine: Vec<i16>,
    rng: u32,
    page: Vec<u8>,
    scroll: usize,
}

impl StampedScreen {
    fn new(
        epoch: Instant,
        (w, h): (usize, usize),
        content: Content,
        want_width: Arc<AtomicU32>,
    ) -> StampedScreen {
        StampedScreen {
            epoch,
            last: Instant::now() - Duration::from_secs(1),
            n: 0,
            w,
            h,
            content,
            want_width,
            sine: (0..1024)
                .map(|i| ((i as f32 / 1024.0 * std::f32::consts::TAU).sin() * 256.0) as i16)
                .collect(),
            rng: 0x9e37_79b9,
            page: match content {
                Content::Busy => Vec::new(),
                _ => real_page(w, h * 4).unwrap_or_else(|| text_page(w, h * 4)),
            },
            scroll: 0,
        }
    }

    fn paint(&mut self) -> Vec<u8> {
        let (w, h) = (self.w, self.h);
        let t = self.n as usize;
        let mut luma = vec![128u8; w * h];
        match self.content {
            Content::Busy => {
                let sin = |phase: usize| self.sine[phase & 1023] as i32;
                for y in 0..h {
                    let row = sin(y * 9 + t * 23);
                    for x in 0..w {
                        // Two drifting waves and a diagonal one.
                        let v = 128
                            + ((sin(x * 7 + t * 31) * row) >> 10)
                            + (sin((x + y) * 13 + t * 47) >> 3);
                        luma[y * w + x] = v.clamp(16, 235) as u8;
                    }
                }
                // Fine grain over a third of the picture, new every frame.
                for y in (h / 3..2 * h / 3).step_by(2) {
                    for x in (0..w).step_by(2) {
                        self.rng = self.rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        let grain = ((self.rng >> 27) as i32) - 16;
                        for (dy, dx) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                            let p = &mut luma[(y + dy) * w + x + dx];
                            *p = (*p as i32 + grain).clamp(16, 235) as u8;
                        }
                    }
                }
            }
            Content::Desktop | Content::Still => {
                // Three seconds scrolling, three reading.
                if self.content == Content::Desktop && (t / 60).is_multiple_of(2) {
                    self.scroll = (self.scroll + 8) % (h * 3);
                }
                // A sidebar that never moves, and a document that does.
                let split = w / 5;
                for y in 0..h {
                    let row = &mut luma[y * w..(y + 1) * w];
                    row[..split].copy_from_slice(&self.page[y * w..y * w + split]);
                    let from = (y + self.scroll) * w;
                    row[split..].copy_from_slice(&self.page[from + split..from + w]);
                }
            }
        }
        // The stamp: milliseconds since the run's epoch, most significant bit first,
        // black or white squares big enough to survive any quantiser and any scaling.
        let px = w / STAMP_BITS;
        let ms = self.epoch.elapsed().as_millis() as u32;
        for bit in 0..STAMP_BITS {
            let on = (ms >> (STAMP_BITS - 1 - bit)) & 1 == 1;
            let v = if on { 235 } else { 16 };
            for y in 0..px {
                let row = y * w + bit * px;
                luma[row..row + px].fill(v);
            }
        }
        luma
    }
}

impl VideoSource for StampedScreen {
    fn frame(&mut self) -> Option<video::Frame> {
        if self.last.elapsed() < Duration::from_millis(50) {
            return None;
        }
        self.last = Instant::now();
        self.n += 1;
        let luma = self.paint();
        let (w, h) = (self.w, self.h);
        // Decimate to the width the engine asked for, by averaging — what a capture
        // source does, and what keeps a small picture from being all aliasing.
        let tw = (self.want_width.load(Ordering::Relaxed) as usize).min(w) & !1;
        let th = (h * tw / w) & !1;
        let mut i420 = vec![128u8; tw * th * 3 / 2];
        if tw == w {
            i420[..w * h].copy_from_slice(&luma);
        } else {
            for y in 0..th {
                let (y0, y1) = (y * h / th, ((y + 1) * h / th).max(y * h / th + 1));
                for x in 0..tw {
                    let (x0, x1) = (x * w / tw, ((x + 1) * w / tw).max(x * w / tw + 1));
                    let mut sum = 0u32;
                    for sy in y0..y1 {
                        for sx in x0..x1 {
                            sum += luma[sy * w + sx] as u32;
                        }
                    }
                    i420[y * tw + x] = (sum / ((y1 - y0) * (x1 - x0)) as u32) as u8;
                }
            }
        }
        Some(video::Frame {
            width: tw,
            height: th,
            i420,
        })
    }
}

/// Read the stamp back out of a decoded frame, whatever size it arrived at.
fn read_stamp(frame: &video::Frame) -> u32 {
    let px = frame.width as f64 / STAMP_BITS as f64;
    let mut ms = 0u32;
    for bit in 0..STAMP_BITS {
        let cx = ((bit as f64 + 0.5) * px) as usize;
        let cy = (0.5 * px) as usize;
        // Average a small patch around the square's centre.
        let mut sum = 0u32;
        let mut n = 0u32;
        for y in cy.saturating_sub(3)..(cy + 3).min(frame.height) {
            for x in cx.saturating_sub(3)..(cx + 3).min(frame.width) {
                sum += frame.i420[y * frame.width + x] as u32;
                n += 1;
            }
        }
        ms = (ms << 1) | u32::from(sum / n.max(1) > 128);
    }
    ms
}

/// Records, for every screen frame shown, when it arrived and how old it was.
#[derive(Clone)]
struct AgeSink {
    epoch: Instant,
    /// `(arrival ms since epoch, age ms)`.
    ages: Arc<Mutex<Vec<(u32, u32)>>>,
}

impl MediaSink for AgeSink {
    fn video(&mut self, track: Track, frame: video::Frame) {
        if track != Track::Screen {
            return;
        }
        let now = self.epoch.elapsed().as_millis() as u32;
        let stamp = read_stamp(&frame);
        // A stamp from the future is a misread square, not a fast network.
        if stamp <= now {
            self.ages.lock().unwrap().push((now, now - stamp));
        }
    }
    fn video_off(&mut self, _t: Track) {}
    fn screen_audio(&mut self, _p: &[i16; SCREEN_AUDIO_SAMPLES]) {}
}

struct NullSink;
impl MediaSink for NullSink {
    fn video(&mut self, _t: Track, _f: video::Frame) {}
    fn video_off(&mut self, _t: Track) {}
    fn screen_audio(&mut self, _p: &[i16; SCREEN_AUDIO_SAMPLES]) {}
}

/// A microphone that clicks once a second, and a speaker that notes when it hears one.
///
/// On WebSocket, voice shares the socket with the video: if the video is allowed to
/// queue, the voice queues behind it. On QUIC it shares the congestion window. Either
/// way, how late a click arrives is the other half of the measurement.
struct Clicker {
    epoch: Instant,
    /// The second the last click was for.
    clicked: u64,
}
impl AudioIo for Clicker {
    fn read_frame(&mut self, buf: &mut [i16; SAMPLES_PER_FRAME]) -> bool {
        // One click per second of the epoch: in the first frame read after each second
        // begins, whatever phase the voice cadence happens to have.
        let second = self.epoch.elapsed().as_secs();
        let on = second != std::mem::replace(&mut self.clicked, second);
        for (i, s) in buf.iter_mut().enumerate() {
            *s = if on {
                ((i as f32 * 2.0 * std::f32::consts::PI * 1000.0 / 48_000.0).sin() * 20_000.0)
                    as i16
            } else {
                0
            };
        }
        true
    }
    fn write_frame(&mut self, _frame: &[i16; SAMPLES_PER_FRAME]) {}
}

#[derive(Clone)]
struct ClickListener {
    epoch: Instant,
    /// `(when heard, ms since epoch; how late, ms past the top of its second)`.
    heard: Arc<Mutex<Vec<(u32, u32)>>>,
    loud: Arc<AtomicBool>,
}
impl AudioIo for ClickListener {
    fn read_frame(&mut self, _buf: &mut [i16; SAMPLES_PER_FRAME]) -> bool {
        false
    }
    fn write_frame(&mut self, frame: &[i16; SAMPLES_PER_FRAME]) {
        let energy: i64 = frame.iter().map(|s| (*s as i64).abs()).sum::<i64>() / 960;
        let loud = energy > 2_000;
        // Rising edge only: one entry per click.
        if loud && !self.loud.swap(true, Ordering::Relaxed) {
            let ms = self.epoch.elapsed().as_millis() as u32;
            self.heard.lock().unwrap().push((ms, ms % 1000));
        } else if !loud {
            self.loud.store(false, Ordering::Relaxed);
        }
    }
}

// ── One call, measured ──────────────────────────────────────────────────────────────

/// Which transport a leg rides. They fail differently and are steered from different
/// evidence: on WebSocket a frame's cells arrive, and are acknowledged, one by one; on
/// QUIC a frame is a stream read to its end before any of it surfaces, so a large frame
/// is silence and then a single acknowledgement.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Via {
    WebSocket,
    Quic,
}

#[derive(Clone)]
struct Scenario {
    sharer_via: Via,
    watcher_via: Via,
    /// `None`: straight to the relay.
    sharer_link: Option<LinkSpec>,
    watcher_link: Option<LinkSpec>,
    size: (usize, usize),
    content: Content,
    secs: u64,
    /// When the share starts, ms into the call.
    share_at_ms: u64,
    /// The watcher takes part in video feedback. `false` is a client from before it
    /// existed: no acknowledgements, no answer to a probe.
    watcher_feedback: bool,
    /// The sharer's own "Adaptive video" switch, flipped at these moments of the call
    /// (ms, to). It starts on.
    sharer_adaptive: Vec<(u64, bool)>,
    /// The same switch on the watcher's side.
    watcher_adaptive: Vec<(u64, bool)>,
    /// Print the engine's own account, second by second.
    verbose: bool,
}

impl Scenario {
    fn new(sharer_via: Via, sharer_link: Option<LinkSpec>, secs: u64) -> Scenario {
        Scenario {
            sharer_via,
            watcher_via: Via::WebSocket,
            sharer_link,
            watcher_link: None,
            size: (480, 270),
            content: Content::Busy,
            secs,
            share_at_ms: 0,
            watcher_feedback: true,
            sharer_adaptive: Vec::new(),
            watcher_adaptive: Vec::new(),
            verbose: true,
        }
    }
}

struct Outcome {
    /// `(arrival ms, age ms)` for every screen frame the far end showed.
    ages: Vec<(u32, u32)>,
    /// `(when heard ms, how late ms)` for each voice click.
    clicks: Vec<(u32, u32)>,
}

/// What the far end saw of the share between two moments of the run.
struct Window {
    frames: usize,
    fps: f64,
    p50: u32,
    p90: u32,
    worst: u32,
    /// Longest gap between two frames, ms (the whole window if there were none).
    freeze: u32,
}

impl Outcome {
    fn window(&self, from_ms: u32, to_ms: u32) -> Window {
        let inside: Vec<(u32, u32)> = self
            .ages
            .iter()
            .copied()
            .filter(|(at, _)| (from_ms..to_ms).contains(at))
            .collect();
        let mut ages: Vec<u32> = inside.iter().map(|(_, age)| *age).collect();
        ages.sort_unstable();
        let mut freeze = 0;
        let mut prev = from_ms;
        for (at, _) in &inside {
            freeze = freeze.max(at - prev);
            prev = *at;
        }
        freeze = freeze.max(to_ms - prev);
        Window {
            frames: inside.len(),
            fps: inside.len() as f64 * 1000.0 / (to_ms - from_ms) as f64,
            p50: percentile(&ages, 0.5),
            p90: percentile(&ages, 0.9),
            worst: ages.last().copied().unwrap_or(u32::MAX),
            freeze,
        }
    }

    /// Lateness of the clicks heard between two moments, sorted.
    fn clicks_late(&self, from_ms: u32, to_ms: u32) -> Vec<u32> {
        let mut late: Vec<u32> = self
            .clicks
            .iter()
            .filter(|(at, _)| (from_ms..to_ms).contains(at))
            .map(|(_, late)| *late)
            .collect();
        late.sort_unstable();
        late
    }
}

fn percentile(sorted: &[u32], p: f64) -> u32 {
    if sorted.is_empty() {
        return u32::MAX;
    }
    sorted[((sorted.len() - 1) as f64 * p) as usize]
}

async fn run(sc: &Scenario) -> Outcome {
    let (base, ws, state) = spawn_relay().await;
    let pinned = Client::fetch_kt_pubkey(&base, None).await.unwrap();
    let relay_addr: std::net::SocketAddr = base.trim_start_matches("http://").parse().unwrap();
    let ticket = CallTicket::mint();
    let epoch = Instant::now();
    let real_quic = state.quic.lock().unwrap().clone().expect("quic endpoint");
    let relay_udp = std::net::SocketAddr::from(([127, 0, 0, 1], real_quic.port));

    // Each side reaches the relay through its own link, or directly.
    let mut media = Vec::new();
    for (via, spec) in [
        (sc.sharer_via, &sc.sharer_link),
        (sc.watcher_via, &sc.watcher_link),
    ] {
        let link = spec.as_ref().map(|spec| Link::new(spec, epoch));
        media.push(match via {
            Via::WebSocket => {
                let ws_url = match link {
                    Some(link) => {
                        format!("ws://{}/v1/ws", shaped_tcp(relay_addr, link).await)
                    }
                    None => ws.clone(),
                };
                let client = Client::new(&base, ws_url, &pinned);
                client.join_call_ws(&ticket.call_id).await.unwrap()
            }
            Via::Quic => {
                // The client learns the QUIC port from the relay's discovery document,
                // so that is where a shaped link is spliced in: the relay advertises the
                // forwarder's port in place of its own while this side joins. The
                // certificate pin is by hash and does not care which port it came by.
                let port = match link {
                    Some(link) => shaped_udp(relay_udp, link).await,
                    None => real_quic.port,
                };
                *state.quic.lock().unwrap() = Some(server::quic::QuicInfo {
                    port,
                    ..real_quic.clone()
                });
                let client = Client::new(&base, &ws, &pinned);
                let joined = client.join_call(&ticket.call_id).await.unwrap();
                assert_eq!(joined.transport(), "quic", "the QUIC leg was not used");
                joined
            }
        });
    }
    let b_media = media.pop().unwrap();
    let a_media = media.pop().unwrap();

    let sink = AgeSink {
        epoch,
        ages: Arc::default(),
    };
    let listener = ClickListener {
        epoch,
        heard: Arc::default(),
        loud: Arc::default(),
    };

    let (a_stop_tx, a_stop_rx) = tokio::sync::watch::channel(false);
    let (b_stop_tx, b_stop_rx) = tokio::sync::watch::channel(false);
    let (a_ev_tx, _a_ev) = tokio::sync::mpsc::unbounded_channel::<MediaEvent>();
    let (b_ev_tx, _b_ev) = tokio::sync::mpsc::unbounded_channel::<MediaEvent>();

    let a_toggles = MediaToggles::default();
    let b_toggles = MediaToggles::default();
    b_toggles
        .video_feedback
        .store(sc.watcher_feedback, Ordering::Relaxed);
    let b_switches = b_toggles.clone();

    let a_key = ticket.key_b64.clone();
    let a_tg = a_toggles.clone();
    let screen = StampedScreen::new(epoch, sc.size, sc.content, a_toggles.screen_width.clone());
    let a_task = tokio::spawn(async move {
        run_media_call(
            a_media,
            &a_key,
            true,
            Arc::new(AtomicBool::new(true)),
            MediaIo {
                audio: Clicker { epoch, clicked: 0 },
                camera: NoVideo,
                screen,
                screen_audio: NoScreenAudio,
                encoders: None,
                sink: NullSink,
            },
            a_stop_rx,
            a_tg,
            a_ev_tx,
        )
        .await
    });
    let b_key = ticket.key_b64.clone();
    let b_sink = sink.clone();
    let b_audio = listener.clone();
    let b_task = tokio::spawn(async move {
        run_media_call(
            b_media,
            &b_key,
            false,
            Arc::new(AtomicBool::new(true)),
            MediaIo {
                audio: b_audio,
                camera: NoVideo,
                screen: NoVideo,
                screen_audio: NoScreenAudio,
                encoders: None,
                sink: b_sink,
            },
            b_stop_rx,
            b_toggles,
            b_ev_tx,
        )
        .await
    });

    let end = epoch + Duration::from_secs(sc.secs);
    let share_at = epoch + Duration::from_millis(sc.share_at_ms);
    let mut sharing = false;
    let mut switches = [
        (sc.sharer_adaptive.clone(), &a_toggles),
        (sc.watcher_adaptive.clone(), &b_switches),
    ];
    while Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(50)).await;
        for (plan, toggles) in &mut switches {
            while let Some((_, on)) = plan
                .first()
                .copied()
                .filter(|(at, _)| epoch.elapsed() >= Duration::from_millis(*at))
            {
                plan.remove(0);
                toggles.video_adaptive.store(on, Ordering::Relaxed);
            }
        }
        if !sharing && Instant::now() >= share_at {
            sharing = true;
            a_toggles.screen_on.store(true, Ordering::Relaxed);
        }
        // The engine's own account. Not asserted on — the assertions are about what the
        // far end saw — but it is what makes a failure readable.
        for line in client_core::media::take_video_stats() {
            if sc.verbose {
                eprintln!("  [{:>5} ms] {line}", epoch.elapsed().as_millis());
            }
        }
    }
    let _ = a_stop_tx.send(true);
    let _ = b_stop_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(5), a_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), b_task).await;

    let ages = sink.ages.lock().unwrap().clone();
    let clicks = listener.heard.lock().unwrap().clone();
    Outcome { ages, clicks }
}

// ── The report, as tests ────────────────────────────────────────────────────────────

/// A share through an uplink a quarter the size of the encoder's default appetite must
/// stay **live** — bounded delay, and still moving.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_share_through_a_slow_uplink_stays_live() {
    slow_uplink_stays_live(Via::WebSocket).await;
}

/// The same, on the transport most calls actually use — where the evidence the sender
/// steers by arrives a whole frame at a time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_share_through_a_slow_uplink_stays_live_on_quic() {
    slow_uplink_stays_live(Via::Quic).await;
}

async fn slow_uplink_stays_live(via: Via) {
    // 800 kbit/s for everything: 112 of it is voice, the rest is what video may have.
    let out = run(&Scenario::new(via, Some(LinkSpec::up(800_000)), 16)).await;

    // Skip the opening: the first keyframe is the largest frame of the share and the
    // sender knows nothing about the link until it has been acknowledged.
    let steady = out.window(5_000, 16_000);
    let clicks = out.clicks_late(4_000, 16_000);
    eprintln!(
        "slow uplink: {} frames after warm-up ({:.1} fps), age p50 {} ms, p90 {} ms, worst {} \
         ms; voice clicks late by {clicks:?} ms",
        steady.frames, steady.fps, steady.p50, steady.p90, steady.worst
    );

    // Deliberately loose. The content is busy enough that the encoder's own rate
    // control drops frames at these bitrates, and this runs unoptimised on whatever
    // machine CI has; what is being told apart is a share that moves from one that has
    // stopped (the uncontrolled sender managed about one frame a second, nine seconds
    // late).
    assert!(
        steady.fps >= 3.0,
        "the share stopped moving: {:.1} frames a second reached the far end",
        steady.fps
    );
    assert!(
        steady.p90 <= 1200,
        "the share is in the past: nine frames in ten should be under 1.2 s old, and the \
         90th percentile was {} ms (worst {} ms)",
        steady.p90,
        steady.worst
    );
    // The voice rides the same socket. If video queues, speech queues behind it.
    assert!(
        clicks.len() >= 6,
        "voice stopped arriving: {} clicks heard",
        clicks.len()
    );
    assert!(
        percentile(&clicks, 0.9) <= 700,
        "voice is queued behind the video: clicks arrived {clicks:?} ms late"
    );
}

/// The other half: none of that may cost a healthy link anything. On an uplink with room
/// to spare the share must run at full rate and stay close to real time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a gate for an optimised build on a machine with cores to spare: --release -- --ignored gate_"]
async fn gate_a_share_through_a_fast_uplink_is_not_held_back() {
    let out = run(&Scenario::new(
        Via::WebSocket,
        Some(LinkSpec::up(50_000_000)),
        16,
    ))
    .await;
    // Once it has opened. How fast it opens is another matter, and on a machine that
    // is itself struggling not a quick one: the opening frame measures the link in
    // under a second if nothing disturbs it, and if something does, the share climbs
    // a rung at a time instead
    // (`costs::a_hiccup_while_a_share_opens_does_not_hold_a_good_link_down`: eight
    // seconds at the outside). What a healthy link must never be is *kept* down.
    let steady = out.window(10_000, 16_000);
    eprintln!(
        "fast uplink: {} frames after warm-up ({:.1} fps), age p90 {} ms",
        steady.frames, steady.fps, steady.p90
    );
    assert!(
        steady.fps >= 12.0,
        "a healthy link was throttled: only {:.1} frames a second",
        steady.fps
    );
    assert!(
        steady.p90 <= 400,
        "a healthy link was delayed: p90 {} ms",
        steady.p90
    );
}

/// A link of `bps` that stops for `len` ms every `every` ms, from ten seconds in.
fn hiccups(bps: u64, len: u64, every: u64, until: u64) -> Schedule {
    let mut up = vec![(0, bps)];
    let mut at = 10_000;
    while at < until {
        up.push((at, 0));
        up.push((at + len, bps));
        at += every;
    }
    up
}

/// A path that stops for a moment now and then is not a slow one, and must not come to
/// be treated as one. (It did: each stop was read as the link's capacity, a cut at a
/// time, and a 20 Mbit/s link that hiccuped every ten seconds was at the bottom rung and
/// a frame every other second inside a minute.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a gate for an optimised build on a machine with cores to spare: --release -- --ignored gate_"]
async fn gate_a_link_that_hiccups_is_not_talked_down() {
    hiccuping_link_keeps_its_rate(Via::WebSocket).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a gate for an optimised build on a machine with cores to spare: --release -- --ignored gate_"]
async fn gate_a_link_that_hiccups_is_not_talked_down_on_quic() {
    hiccuping_link_keeps_its_rate(Via::Quic).await;
}

async fn hiccuping_link_keeps_its_rate(via: Via) {
    // 150 ms of nothing every four seconds, six times over.
    let link = LinkSpec::up_schedule(hiccups(50_000_000, 150, 4_000, 34_000));
    let out = run(&Scenario::new(via, Some(link), 34)).await;
    let before = out.window(4_000, 10_000);
    let later = out.window(22_000, 34_000);
    eprintln!(
        "hiccups ({via:?}): {:.1} fps before them; {:.1} fps over the last three (age p90 {}          ms, longest gap {} ms)",
        before.fps, later.fps, later.p90, later.freeze
    );
    // What a stall costs is the frames that could not be sent during it and a moment's
    // hold after. Not the rate: the share is still moving as it did before them.
    assert!(
        later.fps >= 8.0 && later.fps >= before.fps * 0.6,
        "the share was talked down by the stalls: {:.1} frames a second after them, {:.1}          before",
        later.fps,
        before.fps
    );
    assert!(
        later.p90 <= 700,
        "frames are arriving late between the stalls: p90 {} ms",
        later.p90
    );
}

/// ... and there is a way back from however low a moment's trouble takes the rate. (There
/// was not: under what the lowest rungs need, a trial of more could never complete, and
/// a three-second dip left a share at the bottom for the rest of the call.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a gate for an optimised build on a machine with cores to spare: --release -- --ignored gate_"]
async fn gate_a_dip_to_almost_nothing_is_recovered_from() {
    let link = LinkSpec::up_schedule(vec![(0, 50_000_000), (6_000, 100_000), (9_000, 50_000_000)]);
    let out = run(&Scenario::new(Via::Quic, Some(link), 60)).await;
    let before = out.window(3_000, 6_000);
    let after = out.window(48_000, 60_000);
    eprintln!(
        "dip: {:.1} fps before it, {:.1} fps from forty seconds after (age p90 {} ms)",
        before.fps, after.fps, after.p90
    );
    assert!(
        after.fps >= 8.0 && after.fps >= before.fps * 0.6,
        "the share never came back from the dip: {:.1} frames a second long after it,          {:.1} before",
        after.fps,
        before.fps
    );
}

/// "Adaptive video", switched off and on again in the middle of a share. Off is the way
/// out if adapting ever misbehaves on some network, so it has to *be* a way out: the
/// video goes on, unsteered, the moment it is flipped — not a picture frozen waiting for
/// reports the sender has just stopped listening to. And on again has to mean steered
/// again, without hanging up first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a gate for an optimised build on a machine with cores to spare: --release -- --ignored gate_"]
async fn gate_adaptive_video_can_be_switched_off_and_on_mid_call() {
    let out = run(&Scenario {
        sharer_adaptive: vec![(10_000, false), (20_000, true)],
        ..Scenario::new(Via::Quic, Some(LinkSpec::up(800_000)), 65)
    })
    .await;
    let steered = out.window(5_000, 10_000);
    let unsteered = out.window(13_000, 20_000);
    // Not at once. Ten seconds unsteered into a link a quarter the size leave a queue
    // ten seconds deep, and everything waits its turn in it — the question that asks
    // the far end whether it reports, and the acknowledgements its answers ride on,
    // included. Steering resumes when that has drained, which is anything from a few
    // seconds to a quarter of a minute after the switch; the promise is that it does.
    let again = out.window(55_000, 65_000);
    eprintln!(
        "adaptive on: {:.1} fps, age p90 {} ms | off: {:.1} fps, age p90 {} ms, worst {} ms |          on again: {:.1} fps, age p90 {} ms",
        steered.fps,
        steered.p90,
        unsteered.fps,
        unsteered.p90,
        unsteered.worst,
        again.fps,
        again.p90
    );
    assert!(
        steered.fps >= 3.0 && steered.p90 <= 1200,
        "not steered to begin with: {:.1} fps, p90 {} ms",
        steered.fps,
        steered.p90
    );
    // Off: frames keep coming (it is not waiting on anything), and — this being a link a
    // quarter the size of what an unsteered sender asks of it — they fall behind, which
    // is what the switch promises: the sender as it was before any of this.
    assert!(
        unsteered.frames >= 5,
        "switching adaptive video off froze the share: {} frames in seven seconds",
        unsteered.frames
    );
    assert!(
        unsteered.worst > steered.p90.max(1200),
        "switched off, the share is still being held to the link (worst age {} ms)",
        unsteered.worst
    );
    // On again: steered again, once what the unsteered stretch queued has drained.
    assert!(
        again.fps >= 3.0 && again.p90 <= 1500,
        "switched back on, the share did not come back under control: {:.1} fps, p90 {} ms",
        again.fps,
        again.p90
    );
}

/// ... and it is *this end's* switch. The other person turning theirs off changes how
/// they send, and nothing about how this end is steered: they go on reporting. (As first
/// written, off also stopped the reports — and a sender whose reports stop mid-call
/// cannot tell that from a link that has gone, so one person's switch froze the other
/// person's share to a frame every two seconds.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a gate for an optimised build on a machine with cores to spare: --release -- --ignored gate_"]
async fn gate_the_other_side_switching_adaptive_video_off_does_not_touch_this_sides_share() {
    let out = run(&Scenario {
        watcher_adaptive: vec![(8_000, false)],
        ..Scenario::new(Via::Quic, Some(LinkSpec::up(800_000)), 24)
    })
    .await;
    let before = out.window(4_000, 8_000);
    let after = out.window(11_000, 24_000);
    eprintln!(
        "watcher's switch off at 8 s: {:.1} fps (age p90 {} ms) before, {:.1} fps (age p90 {}          ms, longest gap {} ms) after",
        before.fps, before.p90, after.fps, after.p90, after.freeze
    );
    assert!(
        after.fps >= 3.0 && after.fps >= before.fps * 0.6,
        "the watcher's switch froze the sharer's video: {:.1} fps after, {:.1} before",
        after.fps,
        before.fps
    );
    assert!(
        after.p90 <= 1200,
        "the watcher's switch left the sharer unsteered: age p90 {} ms",
        after.p90
    );
}

// ── Every kind of bad link worth naming ─────────────────────────────────────────────

/// One row of the matrix: a scenario, and the phases of it worth reporting separately
/// (`(label, from ms, to ms)`).
struct Case {
    name: &'static str,
    scenario: Scenario,
    phases: Vec<(&'static str, u32, u32)>,
}

fn cases(size: (usize, usize)) -> Vec<Case> {
    const FAST: u64 = 100_000_000;
    let base = |via: Via, link: Option<LinkSpec>, secs: u64| Scenario {
        size,
        content: Content::Desktop,
        share_at_ms: 3_000,
        verbose: std::env::var("MATRIX_VERBOSE").is_ok(),
        ..Scenario::new(via, link, secs)
    };
    // The share starts at 3 s; "start" is its first five seconds, "steady" the rest.
    let whole = |secs: u32| vec![("start", 3_000, 8_000), ("steady", 8_000, secs * 1000)];
    let mut out = Vec::new();
    let mut case =
        |name: &'static str, scenario: Scenario, phases: Vec<(&'static str, u32, u32)>| {
            out.push(Case {
                name,
                scenario,
                phases,
            });
        };

    for (tag, via) in [("ws", Via::WebSocket), ("quic", Via::Quic)] {
        let name =
            |rest: &str| -> &'static str { Box::leak(format!("{tag}-{rest}").into_boxed_str()) };
        // A healthy link, as the control.
        case(
            name("fast"),
            base(via, Some(LinkSpec::up(FAST)), 20),
            whole(20),
        );
        // The sharer's uplink, from generous to hopeless. Voice alone is 112 kbit/s.
        for (label, bps) in [
            ("up2m", 2_000_000),
            ("up800k", 800_000),
            ("up500k", 500_000),
            ("up250k", 250_000),
            ("up150k", 150_000),
        ] {
            case(
                name(label),
                base(via, Some(LinkSpec::up(bps)), 30),
                whole(30),
            );
        }
        // The same slow uplink with moving video on screen instead of a page of text.
        case(
            name("up800k-busy"),
            Scenario {
                content: Content::Busy,
                ..base(via, Some(LinkSpec::up(800_000)), 30)
            },
            whole(30),
        );
        // ... and with nothing moving at all.
        case(
            name("up500k-still"),
            Scenario {
                content: Content::Still,
                ..base(via, Some(LinkSpec::up(500_000)), 30)
            },
            whole(30),
        );
        // Sharing the instant the call connects, before anything is known about the peer.
        case(
            name("up500k-immediate"),
            Scenario {
                share_at_ms: 0,
                ..base(via, Some(LinkSpec::up(500_000)), 30)
            },
            vec![("start", 0, 8_000), ("steady", 8_000, 30_000)],
        );
        // An ordinary router rather than an endless queue: 300 ms deep, then it drops.
        case(
            name("up800k-queue300"),
            base(via, Some(LinkSpec::up(800_000).queue(300)), 30),
            whole(30),
        );
        // The WATCHER's downlink is the small one; the sharer's uplink is fine.
        case(
            name("down800k"),
            Scenario {
                watcher_via: via,
                watcher_link: Some(LinkSpec::down(800_000)),
                ..base(via, None, 30)
            },
            whole(30),
        );
        // A long path: 300 ms each way, with and without a small uplink.
        case(
            name("fast-rtt600"),
            base(via, Some(LinkSpec::up(FAST).delay(300)), 25),
            whole(25),
        );
        case(
            name("up800k-rtt600"),
            base(via, Some(LinkSpec::up(800_000).delay(300)), 30),
            whole(30),
        );
        // A path whose latency wanders by up to 150 ms.
        case(
            name("fast-jitter150"),
            base(via, Some(LinkSpec::up(FAST).jitter(150)), 25),
            whole(25),
        );
        case(
            name("up2m-jitter150"),
            base(via, Some(LinkSpec::up(2_000_000).jitter(150)), 30),
            whole(30),
        );
        // The link collapses mid-share and comes back.
        case(
            name("cliff"),
            base(
                via,
                Some(LinkSpec::up_schedule(vec![
                    (0, FAST),
                    (12_000, 400_000),
                    (27_000, FAST),
                ])),
                50,
            ),
            vec![
                ("before", 6_000, 12_000),
                ("falling", 12_000, 17_000),
                ("low", 17_000, 27_000),
                ("rising", 27_000, 37_000),
                ("after", 37_000, 50_000),
            ],
        );
        // The link goes away entirely for five seconds.
        case(
            name("outage"),
            base(
                via,
                Some(LinkSpec::up_schedule(vec![
                    (0, 2_000_000),
                    (12_000, 0),
                    (17_000, 2_000_000),
                ])),
                35,
            ),
            vec![
                ("before", 6_000, 12_000),
                ("out", 12_000, 17_000),
                ("back", 17_000, 22_000),
                ("after", 22_000, 35_000),
            ],
        );
        // The link stops for a moment every few seconds — a Wi-Fi scan — and is
        // otherwise what it was: ample, and not.
        for (label, bps) in [("hiccups", FAST), ("up2m-hiccups", 2_000_000)] {
            case(
                name(label),
                base(
                    via,
                    Some(LinkSpec::up_schedule(hiccups(bps, 150, 5_000, 45_000))),
                    45,
                ),
                vec![
                    ("before", 6_000, 10_000),
                    ("first", 10_000, 25_000),
                    ("later", 25_000, 45_000),
                ],
            );
        }
        // Three seconds of almost nothing, and then the link as it was.
        case(
            name("dip"),
            base(
                via,
                Some(LinkSpec::up_schedule(vec![
                    (0, FAST),
                    (12_000, 100_000),
                    (15_000, FAST),
                ])),
                75,
            ),
            vec![
                ("before", 6_000, 12_000),
                ("dip", 12_000, 15_000),
                ("after 15 s", 15_000, 30_000),
                ("after 30 s", 30_000, 45_000),
                ("after 45 s", 45_000, 60_000),
                ("after 60 s", 60_000, 75_000),
            ],
        );
        // The watcher is a client from before video feedback existed.
        case(
            name("up800k-oldpeer"),
            Scenario {
                watcher_feedback: false,
                ..base(via, Some(LinkSpec::up(800_000)), 30)
            },
            whole(30),
        );
    }
    // Loss is a UDP thing: TCP hides it as delay, and the forwarder cannot lose a byte.
    for (name, spec) in [
        ("quic-fast-loss3", LinkSpec::up(FAST).loss(0.03)),
        ("quic-up2m-loss3", LinkSpec::up(2_000_000).loss(0.03)),
        ("quic-up2m-loss10", LinkSpec::up(2_000_000).loss(0.10)),
    ] {
        case(name, base(Via::Quic, Some(spec), 30), whole(30));
    }
    out
}

/// Run the matrix (or the rows whose name contains `MATRIX`) and print what the far end
/// saw. Asserts nothing: it is the instrument, and the numbers are judged by reading
/// them. `MATRIX_SIZE=1280x720` changes the screen; `MATRIX_VERBOSE=1` adds the engine's
/// own second-by-second account.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
#[ignore = "an instrument, not a gate: run in release with --ignored --nocapture"]
async fn matrix() {
    let size = std::env::var("MATRIX_SIZE")
        .ok()
        .and_then(|s| {
            let (w, h) = s.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        })
        .unwrap_or((1920, 1080));
    let only = std::env::var("MATRIX").unwrap_or_default();
    let exact = std::env::var("MATRIX_EXACT").is_ok();
    for case in cases(size) {
        if (exact && case.name != only) || (!exact && !case.name.contains(only.as_str())) {
            continue;
        }
        // `MATRIX_NOSHARE=1`: the same call with the share never started — what the
        // link does to the voice by itself, to read the other rows against.
        let mut scenario = case.scenario.clone();
        if std::env::var("MATRIX_NOSHARE").is_ok() {
            scenario.share_at_ms = u64::MAX / 2;
        }
        let out = run(&scenario).await;
        let share_at = case.scenario.share_at_ms as u32;
        let first = out
            .ages
            .iter()
            .find(|(at, _)| *at >= share_at)
            .map(|(at, _)| at - share_at);
        println!(
            "CASE {:<22} first frame {}",
            case.name,
            first.map_or("NEVER".to_string(), |ms| format!("after {ms} ms"))
        );
        for (label, from, to) in &case.phases {
            let w = out.window(*from, *to);
            let clicks = out.clicks_late(*from, *to);
            let expected = (to - from) / 1000;
            println!(
                "ROW  {:<22} {:<8} video {:>5.1} fps  age p50 {:>6} p90 {:>6} max {:>6}  \
                 freeze {:>5} ms | voice {:>2}/{:<2} clicks, late p50 {:>5} max {:>5} ms",
                case.name,
                label,
                w.fps,
                fmt_ms(w.p50),
                fmt_ms(w.p90),
                fmt_ms(w.worst),
                w.freeze,
                clicks.len(),
                expected,
                fmt_ms(percentile(&clicks, 0.5)),
                fmt_ms(clicks.last().copied().unwrap_or(u32::MAX)),
            );
        }
    }
}

fn fmt_ms(ms: u32) -> String {
    if ms == u32::MAX {
        "-".to_string()
    } else {
        ms.to_string()
    }
}

/// What the software encoder actually produces for a page of text at each rung: the
/// keyframe, and ordinary frames while the page scrolls and while it sits still. The
/// ladder is only as good as the encoder's willingness to follow it, and this is the
/// instrument that says how willing it is.
#[test]
#[ignore = "an instrument: run in release with --ignored --nocapture"]
fn encoder_sizes() {
    let epoch = Instant::now();
    println!(
        "{:>5} {:>5} {:>4} | {:>8} | {:>26} | {:>26} | {:>9}",
        "width",
        "kbps",
        "fps",
        "IDR kB",
        "scroll: kbit/s avg/max kB skip",
        "still: kbit/s avg/max kB skip",
        "ms/frame"
    );
    for rung in client_core::media::uplink::SCREEN_LADDER {
        let want = Arc::new(AtomicU32::new(rung.width));
        let content = match std::env::var("MATRIX_CONTENT").as_deref() {
            Ok("busy") => Content::Busy,
            _ => Content::Desktop,
        };
        let mut screen = StampedScreen::new(epoch, (1920, 1080), content, want);
        let mut enc = video::Encoder::realtime(video::Content::Screen).unwrap();
        enc.set_rate(rung.bitrate, rung.fps);
        let every = (20.0 / rung.fps).round() as u32;
        let mut idr = 0usize;
        // [scroll, still]: bytes, frames encoded, largest, skipped, source frames
        let mut tally = [(0usize, 0u32, 0usize, 0u32, 0u32); 2];
        let mut spent = Duration::ZERO;
        let mut encoded = 0u32;
        for n in 0..360u32 {
            // The source paces itself on a wall clock; step it by hand instead.
            screen.last = Instant::now() - Duration::from_secs(1);
            let frame = screen.frame().unwrap();
            if n % every != 0 {
                continue;
            }
            let phase = usize::from((n / 60) % 2 == 1);
            let started = Instant::now();
            let out = enc.encode(&frame).unwrap();
            spent += started.elapsed();
            encoded += 1;
            if n == 0 {
                idr = out.len();
                continue;
            }
            let t = &mut tally[phase];
            t.4 += 1;
            if out.is_empty() {
                t.3 += 1;
            } else {
                t.0 += out.len();
                t.1 += 1;
                t.2 = t.2.max(out.len());
            }
        }
        let cell = |t: (usize, u32, usize, u32, u32)| {
            let secs = t.4 as f64 / rung.fps as f64;
            format!(
                "{:>7.0} {:>5.1}/{:>5.1} {:>3}",
                t.0 as f64 * 8.0 / 1000.0 / secs,
                t.0 as f64 / 1000.0 / t.1.max(1) as f64,
                t.2 as f64 / 1000.0,
                t.3
            )
        };
        println!(
            "{:>5} {:>5} {:>4} | {:>8.1} | {:>26} | {:>26} | {:>9.1}",
            rung.width,
            rung.bitrate / 1000,
            rung.fps,
            idr as f64 / 1000.0,
            cell(tally[0]),
            cell(tally[1]),
            spent.as_secs_f64() * 1000.0 / encoded as f64
        );
    }
}

/// How good the picture is, not how many bytes it took: PSNR of what a decoder shows
/// against what was captured, mid-scroll and at intervals after the page stops, plus a
/// crop of each written out to look at (`QUALITY_OUT=dir`). Text has to end up sharp
/// once it stops moving, whatever happened while it moved.
#[test]
#[ignore = "an instrument: run in release with --ignored --nocapture"]
fn encoder_quality() {
    let epoch = Instant::now();
    let out_dir = std::env::var("QUALITY_OUT").ok();
    let tag = std::env::var("QUALITY_TAG").unwrap_or_else(|_| "x".into());
    println!(
        "{:>5} {:>5} {:>4} | PSNR dB: {:>7} {:>7} {:>7} {:>7} | shown fps while scrolling",
        "width", "kbps", "fps", "scroll", "+0.1s", "+1s", "+2.5s"
    );
    for rung in client_core::media::uplink::SCREEN_LADDER {
        let want = Arc::new(AtomicU32::new(rung.width));
        let mut screen = StampedScreen::new(epoch, (1920, 1080), Content::Desktop, want);
        let mut enc = video::Encoder::realtime(video::Content::Screen).unwrap();
        enc.set_rate(rung.bitrate, rung.fps);
        let mut dec = video::Decoder::new().unwrap();
        let every = (20.0 / rung.fps).round() as u32;
        let mut shown: Option<video::Frame> = None;
        let mut psnr = [0f64; 4];
        let mut scroll_frames = 0u32;
        for n in 0..112u32 {
            screen.last = Instant::now() - Duration::from_secs(1);
            let frame = screen.frame().unwrap();
            if n % every == 0 {
                let out = enc.encode(&frame).unwrap();
                if !out.is_empty() {
                    if let Ok(Some(f)) = dec.decode(&out) {
                        shown = Some(f);
                        scroll_frames += u32::from((20..60).contains(&n));
                    }
                }
            }
            let at = match n {
                40 => 0,
                62 => 1,
                80 => 2,
                110 => 3,
                _ => continue,
            };
            let Some(shown) = shown.as_ref() else {
                continue;
            };
            // Luma only, skipping the stamp row (it changes every frame by design).
            let (w, h) = (frame.width, frame.height);
            let top = w / STAMP_BITS + 2;
            let mut se = 0f64;
            for i in top * w..w * h {
                let d = frame.i420[i] as f64 - shown.i420[i] as f64;
                se += d * d;
            }
            let mse = se / ((h - top) * w) as f64;
            psnr[at] = if mse <= 0.0 {
                99.0
            } else {
                10.0 * (255.0f64 * 255.0 / mse).log10()
            };
            if let (Some(dir), true) = (out_dir.as_ref(), at == 0 || at == 2) {
                // A 640x360 crop from the middle of the document, as a PGM.
                let (cw, ch) = (640.min(w), 360.min(h));
                let (x0, y0) = (w / 2 - cw / 2, h / 2 - ch / 2);
                let mut pgm = format!("P5\n{cw} {ch}\n255\n").into_bytes();
                for y in y0..y0 + ch {
                    pgm.extend_from_slice(&shown.i420[y * w + x0..y * w + x0 + cw]);
                }
                let name = format!(
                    "{dir}/{tag}-{}w-{}k-{}.pgm",
                    rung.width,
                    rung.bitrate / 1000,
                    if at == 0 { "scroll" } else { "still1s" }
                );
                let _ = std::fs::write(name, pgm);
            }
        }
        println!(
            "{:>5} {:>5} {:>4} |          {:>7.1} {:>7.1} {:>7.1} {:>7.1} | {:>4.1}",
            rung.width,
            rung.bitrate / 1000,
            rung.fps,
            psnr[0],
            psnr[1],
            psnr[2],
            psnr[3],
            scroll_frames as f64 / 2.0
        );
    }
}
