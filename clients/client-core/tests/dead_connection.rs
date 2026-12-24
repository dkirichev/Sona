//! The network was gone for a moment, and the connections made before are dead without anybody
//! having said so: what is asked of the relay next is answered over a fresh one, in moments and
//! not after the whole time an answer may take; and what was written into a dead one and arrives
//! after all arrives once.
//!
//! The real relay, behind a TCP proxy that can stop handing on what it takes while it keeps its
//! sockets open — which is what a client sees of a network that went away.

use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;
use std::time::Duration;

use client_core::{Client, InboundEvent};
use crypto_core::create_account_with_username;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

mod common;
use common::spawn_relay;

/// Well under the time an answer may take on a bad link (20 s), and long enough for any machine.
const MOMENTS: Duration = Duration::from_secs(12);

/// Where a connection was opened decides what it is worth: one of a network that is gone carries
/// nothing any more, unless what it took is let through late.
struct Proxy {
    url: String,
    /// The network now: a number, and whether it is up.
    now: Arc<watch::Sender<(usize, bool)>>,
    /// Networks up to this number hand on what their connections had taken.
    late: Arc<watch::Sender<usize>>,
    /// Bytes taken by connections that led nowhere.
    lost: Arc<AtomicUsize>,
}

impl Proxy {
    async fn before(relay: &str) -> Proxy {
        let relay = relay.trim_start_matches("http://").to_string();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = Proxy {
            url: format!("http://{}", listener.local_addr().unwrap()),
            now: Arc::new(watch::Sender::new((1, true))),
            late: Arc::new(watch::Sender::new(0)),
            lost: Arc::default(),
        };
        let (now, late, lost) = (proxy.now.clone(), proxy.late.clone(), proxy.lost.clone());
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let born = *now.borrow();
                let to_relay = TcpStream::connect(&relay).await.unwrap();
                let ways = (now.subscribe(), late.subscribe(), lost.clone());
                tokio::spawn(carry(client, to_relay, born, ways));
            }
        });
        proxy
    }

    /// The network goes. What is open stays open, and nothing gets through.
    fn goes(&self) {
        self.now.send_modify(|(_, up)| *up = false);
    }

    /// And is back: another one, for connections made from now on.
    fn is_back(&self) {
        self.now.send_modify(|(network, up)| {
            *network += 1;
            *up = true;
        });
    }

    /// What was written into connections from before arrives after all, as retransmitted.
    fn delivers_late(&self) {
        let (network, _) = *self.now.borrow();
        self.late.send_replace(network - 1);
    }
}

async fn carry(
    client: TcpStream,
    relay: TcpStream,
    (network, up): (usize, bool),
    (now, late, lost): (
        watch::Receiver<(usize, bool)>,
        watch::Receiver<usize>,
        Arc<AtomicUsize>,
    ),
) {
    // Opened while there was no network: nowhere, for good.
    let alive = move || up && *now.borrow() == (network, true);
    let (mut from_client, mut to_client) = client.into_split();
    let (mut from_relay, mut to_relay) = relay.into_split();
    let still = alive.clone();
    let mut late_up = late.clone();
    let up_way = tokio::spawn(async move {
        let mut buf = [0u8; 16 * 1024];
        while let Ok(n @ 1..) = from_client.read(&mut buf).await {
            if !still() {
                lost.fetch_add(n, SeqCst);
                if !up || late_up.wait_for(|until| *until >= network).await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
            if to_relay.write_all(&buf[..n]).await.is_err() {
                return;
            }
        }
        // (The client gave the connection up; what it had written still arrives.)
        tokio::time::sleep(Duration::from_secs(60)).await;
    });
    let mut buf = [0u8; 16 * 1024];
    while let Ok(n @ 1..) = from_relay.read(&mut buf).await {
        if alive() && to_client.write_all(&buf[..n]).await.is_err() {
            break;
        }
    }
    let _ = up_way.await;
}

async fn in_moments<T>(what: &str, asked: impl std::future::Future<Output = T>) -> T {
    let answer = tokio::time::timeout(MOMENTS, asked).await;
    answer.unwrap_or_else(|_| panic!("{what}: waited for a dead connection"))
}

fn texts(events: Vec<InboundEvent>) -> Vec<String> {
    let text = |event| match event {
        InboundEvent::Message { body, .. } => Some(body),
        _ => None,
    };
    events.into_iter().filter_map(text).collect()
}

#[tokio::test]
async fn after_an_outage_nothing_waits_for_the_connections_from_before() {
    let (base, _, _state) = spawn_relay().await;
    let proxy = Proxy::before(&base).await;
    let ws = format!("{}/v1/ws", proxy.url.replace("http", "ws"));
    let pinned = Client::fetch_kt_pubkey(&base, None).await.unwrap();
    // Alice's network is the one that goes; Bob's stays.
    let client = Client::new(&proxy.url, &ws, &pinned);
    let bobs = Client::new(
        &base,
        format!("{}/v1/ws", base.replace("http", "ws")),
        &pinned,
    );
    let (mut alice, _) = create_account_with_username("alice", "Alice-Password-123!").unwrap();
    let (mut bob, _) = create_account_with_username("bob", "Bob-Password-456!").unwrap();
    client.register(&mut alice, 5).await.unwrap();
    bobs.register(&mut bob, 5).await.unwrap();
    let to_bob = client.add_contact(&mut alice, "bob").await.unwrap();

    // A read, as every call and message begins with.
    proxy.goes();
    proxy.is_back();
    in_moments("a read", client.fetch_tree_head())
        .await
        .unwrap();
    assert!(proxy.lost.load(SeqCst) > 0, "over the connection that died");

    // An envelope: a call's offer, an answer, a message.
    let hello = client
        .prepare_message(&mut alice, &to_bob, "hello")
        .unwrap();
    proxy.goes();
    proxy.is_back();
    in_moments("an envelope", client.post_envelope(&hello.envelope))
        .await
        .unwrap();
    let read = bobs.fetch_inbox(&mut bob).await.unwrap();
    assert_eq!(texts(read), ["hello"]);
    // Its first copy gets there after the second was read: Bob does not get it again.
    proxy.delivers_late();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(bobs.fetch_inbox(&mut bob).await.unwrap().is_empty());

    // Asked while the network was still gone, and it comes back a moment later.
    proxy.goes();
    let back = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        proxy.is_back();
    };
    let (read, ()) = tokio::join!(
        in_moments("a read into the outage", client.fetch_tree_head()),
        back
    );
    read.unwrap();

    // The delivery socket's challenge goes the same way; and once the socket is open and the
    // network goes again, the next request finds that out for it.
    proxy.goes();
    proxy.is_back();
    let socket = in_moments("the delivery socket", client.subscribe(&alice));
    let mut socket = socket.await.unwrap();
    assert!(socket.next_frame().await.unwrap().is_some(), "ready");
    let mut doubts = client.doubts();
    proxy.goes();
    proxy.is_back();
    in_moments("a read", client.fetch_tree_head())
        .await
        .unwrap();
    assert!(doubts.has_changed().unwrap());
    doubts.mark_unchanged();
    socket.set_urgent(true);
    let lost = in_moments("the socket", socket.next_frame()).await;
    assert!(lost.is_err(), "it is as dead as they were");
}

/// The shell has word that the network is back: what waits is answered then, not at its next try.
#[tokio::test]
async fn at_word_that_the_network_is_back_what_waits_goes_again() {
    let (base, ws, _state) = spawn_relay().await;
    let proxy = Proxy::before(&base).await;
    let pinned = Client::fetch_kt_pubkey(&base, None).await.unwrap();
    let client = Client::new(&proxy.url, &ws, &pinned);
    client.fetch_tree_head().await.unwrap();
    proxy.goes();
    // By now its own tries are used up, and all of them went nowhere.
    let word = async {
        tokio::time::sleep(Duration::from_secs(6)).await;
        proxy.is_back();
        client.network_changed();
    };
    let (read, ()) = tokio::join!(in_moments("a read", client.fetch_tree_head()), word);
    read.unwrap();
}
