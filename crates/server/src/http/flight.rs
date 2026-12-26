//! How many requests with a body one client may have under way, and how long a small body may take.
//!
//! The relay serves a bounded number of requests at a time (`main.rs`), and one whose body is
//! still coming is one of them. So a client has a share of its own, far below the whole: any
//! number of people behind one address stay under it, and nobody waits for another's bodies.
//! A request without a body is not counted: it is answered as fast as the relay can.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, HttpBody};
use axum::extract::Request;
use axum::middleware::Next;
use tokio::time::{timeout_at, Instant};

use super::*;

/// Requests with a small body (`MAX_BODY_BYTES`) one client may have under way.
pub(crate) const MAX_SMALL: usize = 128;
/// Uploads (attachments, pieces of a history): each may be held in memory until it is whole.
pub(crate) const MAX_LARGE: usize = 16;

/// How long a small body may take: 64 KiB at 20 kbit/s. An upload has the whole request's limit.
const SMALL_WITHIN: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    Small,
    Large,
}

/// The requests under way, by kind and client.
#[derive(Default)]
pub(crate) struct Flights(Mutex<HashMap<(Kind, String), usize>>);

impl Flights {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<(Kind, String), usize>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// One request's place among them, free again when it is dropped.
struct Place(Arc<Flights>, (Kind, String));

impl Place {
    fn take(flights: &Arc<Flights>, kind: Kind, client: String) -> Option<Self> {
        let most = match kind {
            Kind::Small => MAX_SMALL,
            Kind::Large => MAX_LARGE,
        };
        let key = (kind, client);
        let mut all = flights.lock();
        let held = all.get(&key).copied().unwrap_or(0);
        if held >= most {
            return None;
        }
        all.insert(key.clone(), held + 1);
        drop(all);
        Some(Self(flights.clone(), key))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut all = self.0.lock();
        if let Some(held) = all.get_mut(&self.1) {
            *held -= 1;
            if *held == 0 {
                all.remove(&self.1);
            }
        }
    }
}

pub(crate) async fn small(State(state): State<AppState>, req: Request, next: Next) -> Response {
    serve(state, Kind::Small, Some(SMALL_WITHIN), req, next).await
}

pub(crate) async fn large(State(state): State<AppState>, req: Request, next: Next) -> Response {
    serve(state, Kind::Large, None, req, next).await
}

async fn serve(
    state: AppState,
    kind: Kind,
    within: Option<Duration>,
    req: Request,
    next: Next,
) -> Response {
    if req.body().is_end_stream() {
        return next.run(req).await;
    }
    // (Without a trusted address: all of them together. The handlers refuse such a request.)
    let client = client_key(req.headers(), &state).unwrap_or_default();
    let Some(_place) = Place::take(&state.flights, kind, client) else {
        return too_many(1, "too many requests at once");
    };
    let Some(within) = within else {
        return next.run(req).await;
    };
    let late = Arc::new(AtomicBool::new(false));
    let (head, body) = req.into_parts();
    let body = arriving_by(body, Instant::now() + within, late.clone());
    let answer = next.run(Request::from_parts(head, body)).await;
    if late.load(Ordering::Relaxed) {
        return (StatusCode::REQUEST_TIMEOUT, "the body took too long").into_response();
    }
    answer
}

/// `body`, which ends with an error at `by` if it is not whole by then, and says so in `late`.
fn arriving_by(body: Body, by: Instant, late: Arc<AtomicBool>) -> Body {
    let parts = Some(body.into_data_stream());
    Body::from_stream(futures_util::stream::unfold(parts, move |parts| {
        let late = late.clone();
        async move {
            let mut parts = parts?;
            match timeout_at(by, parts.next()).await {
                Ok(part) => Some((part?, Some(parts))),
                Err(_) => {
                    late.store(true, Ordering::Relaxed);
                    let error = std::io::Error::from(std::io::ErrorKind::TimedOut);
                    Some((Err(axum::Error::new(error)), None))
                }
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    async fn listen(router: Router) -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        addr
    }

    /// A request from `client` with the first of the `length` bytes of its body.
    async fn begun(
        addr: std::net::SocketAddr,
        client: &str,
        what: &str,
        length: usize,
    ) -> TcpStream {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let head = format!(
            "{what} HTTP/1.1\r\nhost: relay\r\nx-real-ip: {client}\r\n\
             content-type: application/json\r\ncontent-length: {length}\r\n\r\n"
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        if length > 0 {
            stream.write_all(b"{").await.unwrap();
        }
        stream
    }

    async fn status(stream: &mut TcpStream) -> String {
        let mut buf = [0u8; 12];
        let read = stream.read_exact(&mut buf);
        let read = tokio::time::timeout(Duration::from_secs(5), read).await;
        read.expect("an answer").unwrap();
        String::from_utf8_lossy(&buf[9..]).into_owned()
    }

    async fn until(state: &AppState, places: usize) {
        for _ in 0..500 {
            if state.flights.lock().values().sum::<usize>() == places {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never {places} under way");
    }

    #[tokio::test]
    async fn a_client_has_its_share_of_the_requests_and_no_more() {
        let state = AppState::default();
        let addr = listen(app(state.clone())).await;
        let (post, upload) = ("POST /v1/messages", "POST /v1/sync");
        let mut held = Vec::new();
        for _ in 0..MAX_SMALL {
            held.push(begun(addr, "192.0.2.1", post, 1000).await);
        }
        for _ in 0..MAX_LARGE {
            held.push(begun(addr, "192.0.2.1", upload, 1000).await);
        }
        until(&state, MAX_SMALL + MAX_LARGE).await;
        for what in [post, upload] {
            let mut more = begun(addr, "192.0.2.1", what, 1000).await;
            assert_eq!(status(&mut more).await, "429");
        }
        // Reading is not counted, and another client has a share of its own.
        let mut read = begun(addr, "192.0.2.1", "GET /v1/capabilities", 0).await;
        assert_eq!(status(&mut read).await, "200");
        let mut other = begun(addr, "192.0.2.2", post, 2).await;
        other.write_all(b"}").await.unwrap();
        assert_eq!(status(&mut other).await, "422", "read, and no envelope");
        drop(held);
        until(&state, 0).await;
        let mut again = begun(addr, "192.0.2.1", post, 2).await;
        again.write_all(b"}").await.unwrap();
        assert_eq!(status(&mut again).await, "422");
    }

    #[tokio::test]
    async fn a_small_body_has_a_time_to_arrive_in() {
        let state = AppState::default();
        let within = |ms| {
            let state = state.clone();
            axum::middleware::from_fn(move |req: Request, next: Next| {
                let within = Some(Duration::from_millis(ms));
                serve(state.clone(), Kind::Small, within, req, next)
            })
        };
        let router = Router::new()
            .route("/slow", post(|body: Bytes| async move { body }))
            .layer(within(300));
        let addr = listen(router).await;
        let mut whole = begun(addr, "192.0.2.1", "POST /slow", 2).await;
        whole.write_all(b"}").await.unwrap();
        assert_eq!(status(&mut whole).await, "200");
        // A byte now and then does not make it any longer.
        let mut slow = begun(addr, "192.0.2.1", "POST /slow", 1000).await;
        let began = std::time::Instant::now();
        for _ in 0..4 {
            tokio::time::sleep(Duration::from_millis(60)).await;
            slow.write_all(b" ").await.unwrap();
        }
        assert_eq!(status(&mut slow).await, "408");
        assert!(began.elapsed() < Duration::from_secs(3));
        until(&state, 0).await;
    }
}
