use super::*;
use std::sync::atomic::AtomicUsize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A relay that accepts connections and never answers (a pooled connection that died,
/// a captive portal), or answers slowly but steadily.
async fn relay(answer: Option<Duration>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let Some(every) = answer else {
                    tokio::time::sleep(Duration::from_secs(600)).await;
                    return;
                };
                // Headers at once, then the body in parts, each part `every` apart,
                // for longer in all than `ANSWER`.
                let parts = 8;
                let _ = sock
                    .write_all(
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {parts}\r\n\r\n").as_bytes(),
                    )
                    .await;
                for _ in 0..parts {
                    tokio::time::sleep(every).await;
                    let _ = sock.write_all(b"x").await;
                }
            });
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn a_request_nobody_answers_gives_up() {
    let url = relay(None).await;
    let http = build_http(None, None, Traffic::Ordinary);
    let started = std::time::Instant::now();
    let r = http.get(format!("{url}/v1/capabilities")).send().await;
    assert!(r.is_err(), "answered by nobody");
    assert!(started.elapsed() < ANSWER * 4, "{:?}", started.elapsed());
}

#[tokio::test]
async fn an_answer_that_keeps_coming_is_not_cut() {
    let url = relay(Some(ANSWER / 4)).await;
    let http = build_http(None, None, Traffic::Ordinary);
    let started = std::time::Instant::now();
    let body = http
        .get(format!("{url}/v1/kt/leaves"))
        .send()
        .await
        .expect("headers came at once")
        .bytes()
        .await
        .expect("every part came in time");
    assert_eq!(body.len(), 8);
    assert!(
        started.elapsed() > ANSWER,
        "longer in all than one answer wait"
    );
}

#[tokio::test]
async fn an_upload_is_not_cut_by_the_answer_wait() {
    // A relay that answers only after longer than an ordinary answer may take (as after
    // a long upload): the bulk client waits for it.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let _ = sock.read(&mut buf).await;
        tokio::time::sleep(ANSWER * 3).await;
        let _ = sock
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
            .await;
    });
    let http = build_http(None, None, Traffic::Bulk);
    let r = http
        .post(format!("http://{addr}/v1/blobs"))
        .body(vec![0u8; 1024])
        .send()
        .await;
    assert!(r.is_ok(), "{r:?}");
}

/// How a [`Relay`]'s connection treats a request.
#[derive(Clone, Copy, PartialEq)]
enum How {
    Answers,
    AnswersAfter(Duration),
    /// Takes it, and nothing more is ever heard: a connection whose path is gone.
    Swallows,
    /// Closes the connection without an answer.
    Closes,
    /// Too much was asked of it (`429`).
    Refuses,
}

/// A relay over HTTP/1.1 with kept-alive connections. What it does with a request is `how`'s to
/// say: by the number of the connection (from 0) and of the request on it.
struct Relay {
    url: String,
    /// Every request it got: the connection's number, and the body.
    got: Arc<StdMutex<Vec<(usize, String)>>>,
}

impl Relay {
    async fn new(how: impl Fn(usize, usize) -> How + Send + Sync + 'static) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let got: Arc<StdMutex<Vec<(usize, String)>>> = Arc::default();
        let (seen, how, connections) = (got.clone(), Arc::new(how), AtomicUsize::new(0));
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let connection = connections.fetch_add(1, Relaxed);
                let (seen, how) = (seen.clone(), how.clone());
                tokio::spawn(async move {
                    for nth in 0.. {
                        let Some(body) = request(&mut sock).await else {
                            return;
                        };
                        seen.lock().unwrap().push((connection, body));
                        let how = how(connection, nth);
                        match how {
                            How::Answers | How::Refuses => {}
                            How::AnswersAfter(wait) => tokio::time::sleep(wait).await,
                            How::Swallows => std::future::pending().await,
                            How::Closes => return,
                        }
                        let status = match how {
                            How::Refuses => "429 Too Many Requests",
                            _ => "200 OK",
                        };
                        let answer = format!("HTTP/1.1 {status}\r\nContent-Length: 2\r\n\r\nok");
                        if sock.write_all(answer.as_bytes()).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        Self { url, got }
    }

    /// Requests got over each connection.
    fn got(&self) -> Vec<usize> {
        let got = self.got.lock().unwrap();
        let connections = got.iter().map(|(c, _)| c + 1).max().unwrap_or(0);
        let on = |n| got.iter().filter(|(c, _)| *c == n).count();
        (0..connections).map(on).collect()
    }
}

/// The body of the next request on `sock`. `None`: it is closed.
async fn request(sock: &mut tokio::net::TcpStream) -> Option<String> {
    let mut buf = Vec::new();
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).to_lowercase();
            let length = head
                .split("\r\n")
                .find_map(|line| line.strip_prefix("content-length:"))
                .map_or(0, |n| n.trim().parse::<usize>().unwrap());
            if buf.len() >= end + 4 + length {
                return Some(String::from_utf8_lossy(&buf[end + 4..]).into_owned());
            }
        }
        let mut part = [0u8; 4096];
        match sock.read(&mut part).await {
            Ok(n) if n > 0 => buf.extend_from_slice(&part[..n]),
            _ => return None,
        }
    }
}

fn ordinary() -> Http {
    Http::new(None, None, Traffic::Ordinary)
}

async fn ok(ask: Ask<'_>) {
    let body = ask.send().await.expect("answered").text().await.unwrap();
    assert_eq!(body, "ok");
}

/// The network was gone for a moment: the pooled connection takes the request, and nobody at
/// its other end is there any more. A fresh one is.
#[tokio::test]
async fn a_request_whose_connection_died_is_answered_on_a_fresh_one() {
    // The first connection answers once.
    let relay = Relay::new(|connection, nth| match (connection, nth) {
        (0, 1..) => How::Swallows,
        _ => How::Answers,
    })
    .await;
    let http = ordinary();
    let mut doubts = http.doubts();
    ok(http.get(&relay.url)).await;
    assert!(!doubts.has_changed().unwrap());
    ok(http.get(&relay.url)).await;
    assert_eq!(relay.got()[0], 2, "it was written into the dead one first");
    assert!(doubts.has_changed().unwrap(), "nobody hears of it");
    doubts.mark_unchanged();
    ok(http.get(&relay.url)).await;
    assert_eq!(relay.got()[0], 2, "which nothing is given to any more");
    assert!(!doubts.has_changed().unwrap());
}

/// Opened while the network was still gone, it is as dead.
#[tokio::test]
async fn so_is_one_whose_second_connection_died_too() {
    let relay = Relay::new(|connection, _| match connection {
        0 | 1 => How::Swallows,
        _ => How::Answers,
    })
    .await;
    ok(ordinary().get(&relay.url)).await;
    assert_eq!(relay.got(), [1, 1, 1]);
}

/// Only what the relay may see twice goes twice: a registration, a one-time nonce, an answer
/// that uses something up are written once, whatever becomes of them.
#[tokio::test]
async fn what_must_not_be_repeated_is_written_once() {
    let relay = Relay::new(|_, _| How::Swallows).await;
    let http = ordinary();
    let (post, put, get) = tokio::join!(
        http.post(&relay.url).body("register").send(),
        http.put(&relay.url).body("blob").send(),
        http.get_once(&relay.url).send(),
    );
    assert!(post.is_err() && put.is_err() && get.is_err());
    assert_eq!(relay.got.lock().unwrap().len(), 3);

    let relay = Relay::new(|_, _| How::Closes).await;
    assert!(http.post(&relay.url).body("register").send().await.is_err());
    assert_eq!(relay.got.lock().unwrap().len(), 1);
}

/// An envelope is known to the relay by its id: the same bytes go again.
#[tokio::test]
async fn an_envelope_goes_again_as_it_was() {
    let relay = Relay::new(|connection, _| match connection {
        0 => How::Swallows,
        _ => How::Answers,
    })
    .await;
    let http = ordinary();
    let post = http.post(&relay.url).json(&["an envelope"]);
    ok(post.again_is_the_same()).await;
    let got = relay.got.lock().unwrap().clone();
    let bodies: Vec<_> = got.iter().map(|(_, body)| body.as_str()).collect();
    assert_eq!(bodies, [r#"["an envelope"]"#; 2]);
}

/// The relay takes the first copy, slowly, and refuses the second for rate: the envelope is in, and
/// "later" would have it posted, or its call placed, once more. If nothing is heard of the first it
/// may be in. Only if it cannot be, or for a read, a refusal is the answer.
#[tokio::test]
async fn a_refusal_of_the_second_copy_says_nothing_of_the_first() {
    let after = |first: How| {
        Relay::new(move |connection, _| match connection {
            0 => first,
            _ => How::Refuses,
        })
    };
    let relay = after(How::AnswersAfter(AGAIN * 2)).await;
    let http = ordinary();
    ok(http.post(&relay.url).body("offer").again_is_the_same()).await;
    assert_eq!(relay.got(), [1, 1]);

    let relay = after(How::Swallows).await;
    let post = http.post(&relay.url).body("offer").again_is_the_same();
    let error = post.send().await.unwrap_err();
    assert!(!error.is_connect(), "it may be in");
    let relay = after(How::Closes).await;
    let post = http.post(&relay.url).body("offer").again_is_the_same();
    assert!(!post.send().await.unwrap_err().is_connect());

    let relay = after(How::Refuses).await;
    let post = http.post(&relay.url).body("offer").again_is_the_same();
    assert_eq!(post.send().await.unwrap().status(), 429);
    assert_eq!(relay.got(), [1]);
    let relay = after(How::Swallows).await;
    let read = http.get(&relay.url).send().await.unwrap();
    assert_eq!(read.status(), 429);
}

/// A pooled connection the other end had closed, or that is reset as soon as it is used.
#[tokio::test]
async fn a_connection_that_ends_under_a_request_is_replaced_once() {
    let relay = Relay::new(|connection, nth| match (connection, nth) {
        (0, 1) => How::Closes,
        _ => How::Answers,
    })
    .await;
    let http = ordinary();
    ok(http.get(&relay.url)).await;
    ok(http.get(&relay.url)).await;
    assert_eq!(relay.got(), [2, 1]);
    // One that ends every connection is not asked for ever.
    let relay = Relay::new(|_, _| How::Closes).await;
    assert!(http.get(&relay.url).send().await.is_err());
    assert!(relay.got().len() <= 4, "{:?}", relay.got());
}

/// On a slow link every answer takes its time, and asking twice would make it slower still: the
/// first late answer says so, and what comes after waits longer.
#[tokio::test]
async fn a_slow_link_does_not_get_everything_twice() {
    let relay = Relay::new(|_, _| How::AnswersAfter(AGAIN * 5 / 2)).await;
    let http = ordinary();
    for _ in 0..8 {
        ok(http.get(&relay.url)).await;
    }
    let got: usize = relay.got().iter().sum();
    assert!(got < 16, "eight requests, {got} written");
    let slow = http.again.load(Relaxed);
    assert!(slow > http.again_base());
    // And back, once it is quick again.
    for _ in 0..80 {
        http.learn(AGAIN / 10, 0);
    }
    assert_eq!(http.again.load(Relaxed), http.again_base());
}

/// A large body needs its time on a slow link: it is not sent again because of that.
#[test]
fn a_large_body_goes_once() {
    let http = ordinary();
    assert_eq!(http.again_at(0).count(), 2);
    assert_eq!(http.again_at(200_000).count(), 0);
    // However slow the link, a small one does go again: no request waits for a dead
    // connection to the end.
    http.learn(ANSWER, 0);
    assert_eq!(http.again_at(0).count(), 1);
}

/// Nobody there at all is known at once, and is not asked again.
#[tokio::test]
async fn a_refused_connection_is_an_answer() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let error = ordinary().get(url).send().await.unwrap_err();
    assert!(error.is_connect(), "nothing of it can have arrived");
}

/// The shell has word that the network changed: what waits goes again there and then, and no
/// connection from before is used any more.
#[tokio::test]
async fn at_word_that_the_network_changed_nothing_waits_for_an_old_connection() {
    let relay = Relay::new(|connection, nth| match (connection, nth) {
        (0, 1) => How::Swallows,
        _ => How::Answers,
    })
    .await;
    let http = ordinary();
    ok(http.get(&relay.url)).await;
    // Large, so that it would not go again by itself.
    let post = http.post(&relay.url).body("x".repeat(100_000));
    let word = async {
        while relay.got() != [2] {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(WAITED * 2).await;
        http.network_changed();
    };
    tokio::join!(ok(post.again_is_the_same()), word);
    assert_eq!(relay.got(), [2, 1]);
    http.network_changed();
    ok(http.get(&relay.url)).await;
    assert_eq!(relay.got(), [2, 1, 1]);
}

/// The delivery socket, of the same age, says nothing: the same. But the link is as slow as it was,
/// and an answer is late when the slowest one lately would have been.
#[tokio::test]
async fn at_word_that_a_connection_went_silent_what_waits_goes_again() {
    let relay = Relay::new(|connection, nth| match (connection, nth) {
        (0, 1) => How::Swallows,
        _ => How::Answers,
    })
    .await;
    let http = ordinary();
    ok(http.get(&relay.url)).await;
    assert_eq!(http.late_after(), AGAIN / 2);
    http.learn(AGAIN * 2, 0);
    assert_eq!(http.late_after(), AGAIN * 2);
    let post = http.post(&relay.url).body("x".repeat(100_000));
    let word = async {
        while relay.got() != [2] {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(WAITED * 2).await;
        http.gone_silent();
        assert_eq!(http.late_after(), AGAIN * 2);
        assert!(http.doubts().borrow().is_some());
    };
    tokio::join!(ok(post.again_is_the_same()), word);
    assert_eq!(relay.got(), [2, 1]);
}

/// What the ordinary requests find out holds for the uploads' connections, which have nobody who
/// would notice for a long time.
#[tokio::test]
async fn an_upload_does_not_go_over_a_connection_as_old_as_a_dead_one() {
    let relay = Relay::new(|connection, nth| match (connection, nth) {
        (0 | 1, 1..) => How::Swallows,
        _ => How::Answers,
    })
    .await;
    let http = ordinary();
    let bulk = http.beside(Traffic::Bulk);
    ok(http.get(&relay.url)).await;
    ok(bulk.post(&relay.url).body("a picture")).await;
    ok(http.get(&relay.url)).await;
    assert_eq!(relay.got(), [2, 1, 1]);
    ok(bulk.post(&relay.url).body("another")).await;
    ok(http.get(&relay.url)).await;
    ok(bulk.post(&relay.url).body("and one more")).await;
    assert_eq!(relay.got(), [2, 1, 2, 2], "each kept its own fresh one");
}

/// The machine slept: a pooled connection is as old as the wall clock says.
#[tokio::test]
async fn after_a_sleep_the_connections_are_new() {
    let relay = Relay::new(|_, _| How::Answers).await;
    let http = ordinary();
    ok(http.get(&relay.url)).await;
    ok(http.get(&relay.url)).await;
    assert_eq!(relay.got(), [2]);
    http.pool.lock().unwrap().used.0 -= Duration::from_secs(3600);
    ok(http.get(&relay.url)).await;
    assert_eq!(relay.got(), [2, 1]);
}
