//! A second delivery socket beside one that says nothing: only while a call waits, and only if the
//! old one does not speak first.

use super::*;
use crate::call::test_relay::{room_recorder, Asked, Net};

/// In which nothing is to come.
const A_WHILE: Duration = Duration::from_secs(4);
/// In which something is, on a busy machine too: a socket given up instead ends the wait as well.
const SOON: Duration = Duration::from_secs(20);

/// A delivery loop's half: its socket and what it has beside it.
struct Loop {
    inner: Arc<Mutex<Session>>,
    client: Arc<Client>,
    relay: Asked,
    sub: Subscription,
    urgent: watch::Receiver<Option<Instant>>,
    doubts: Doubts,
    beside: Beside,
}

impl Loop {
    async fn new() -> Self {
        let (client, relay) = room_recorder();
        relay.mail.open();
        let inner: Arc<Mutex<Session>> = Arc::default();
        inner.lock().await.account = Some(crate::call::group_test_mesh::account("alice"));
        let sub = delivery_link::subscribe(&inner, &client, None).await;
        let sub = sub.unwrap().expect("the socket opens");
        let mut doubts = (client.doubts(), Instant::now());
        delivery_link::opened(&mut doubts);
        let mut it = Self {
            beside: Beside::new(&inner, &client, None, true).await,
            urgent: delivery_link::watch(),
            inner,
            client,
            relay,
            sub,
            doubts,
        };
        assert!(it.next(SOON).await.unwrap().unwrap().contains("ready"));
        it
    }

    /// The next frame, if there is one within that time.
    async fn next(&mut self, within: Duration) -> Option<Result<String, String>> {
        let Self { sub, urgent, .. } = self;
        let frame = self
            .beside
            .next_frame(sub, urgent, &mut self.doubts, &self.inner);
        let frame = tokio::time::timeout(within, frame).await.ok()?;
        Some(match frame {
            Ok(Some(text)) => Ok(text),
            Ok(None) => Err("closed".into()),
            Err(e) => Err(e.to_string()),
        })
    }

    /// The one that is not `ready`.
    async fn message(&mut self, within: Duration) -> Option<Result<String, String>> {
        let until = Instant::now() + within;
        loop {
            match self.next(until - Instant::now()).await? {
                Ok(text) if text.contains("\"ready\"") => {}
                other => return Some(other),
            }
        }
    }

    fn mail(&self, id: &str) {
        let envelope = serde_json::json!({
            "to": crate::identity_hash_for("alice"), "ciphertext": "b", "kind": "message",
            "msg_id": id, "expires_at": null,
        });
        self.relay
            .mail
            .put(&serde_json::from_value(envelope).unwrap());
    }

    async fn a_call_is_under_way(&self, is: bool) {
        self.inner.lock().await.call_setup = is;
    }
}

/// The network changed while it rang, and Answer is pressed: the caller's word is here in a few
/// seconds, and not when the socket's own time is over.
#[tokio::test]
async fn an_answer_does_not_wait_for_a_dead_socket_to_be_given_up() {
    let mut it = Loop::new().await;
    it.relay.mail.freeze_these();
    it.inner.lock().await.word.awaited();
    it.mail("winner");
    let word = it.message(SOON).await;
    assert!(word.expect("no word").unwrap().contains("winner"));
    assert_eq!(it.relay.mail.sockets(), 2);
}

/// … and a second time straight after that. (Here a request of the call got no answer, and that is
/// what says so, not the press. And the new socket still had something unread as its network went:
/// that is no sign of life.)
#[tokio::test]
async fn nor_does_the_next_one_soon_after() {
    let mut it = Loop::new().await;
    it.a_call_is_under_way(true).await;
    // (As after one was given up: `PROVED_ENOUGH`.)
    it.doubts.1 = Instant::now() + Duration::from_secs(90);
    for round in 1..=2 {
        it.relay.mail.freeze_these();
        it.client.doubt();
        it.mail(&format!("word-{round}"));
        let word = it.message(SOON).await;
        let sockets = it.relay.mail.sockets();
        let word = word.unwrap_or_else(|| panic!("no word {round}, {sockets} sockets"));
        let word = word.unwrap();
        assert!(word.contains(&format!("word-{round}")), "{word}");
        it.sub.ack(&format!("word-{round}")).await.unwrap();
        assert_eq!(it.relay.mail.sockets(), 1 + round);
    }
}

/// The network goes after the press as well.
#[tokio::test]
async fn a_socket_that_dies_while_the_answer_waits_is_noticed_too() {
    let mut it = Loop::new().await;
    it.a_call_is_under_way(true).await;
    it.inner.lock().await.word.awaited();
    assert!(it.message(Duration::from_secs(1)).await.is_none());
    assert_eq!(it.relay.mail.pings(), 1, "asked at once");
    it.relay.mail.freeze_these();
    it.mail("winner");
    let word = it.message(SOON).await;
    assert!(word.expect("no word").unwrap().contains("winner"));
}

/// A socket that answers is the one that stays; and so does one that has nothing to do with a call.
#[tokio::test]
async fn a_socket_that_speaks_or_that_no_call_needs_is_left_alone() {
    let mut it = Loop::new().await;
    it.relay.mail.answer_after(Duration::from_millis(600));
    it.inner.lock().await.word.awaited();
    assert!(it.message(A_WHILE).await.is_none());
    assert_eq!((it.relay.mail.pings(), it.relay.mail.sockets()), (1, 1));
    // The word is an old one now, and there is a doubt, and no call.
    it.beside.word = Word::default().0.subscribe();
    it.relay.mail.freeze_these();
    it.client.doubt();
    assert!(it.message(A_WHILE).await.is_none());
    assert_eq!(it.relay.mail.sockets(), 1, "none beside it for no call");
    // A call begins with it still open: at once.
    it.a_call_is_under_way(true).await;
    it.mail("ring");
    let word = it.message(SOON).await;
    assert!(word.expect("no word").unwrap().contains("ring"));
}

/// The network is gone altogether for a while: the word is here soon after it is back.
#[tokio::test]
async fn an_answer_outlasts_an_outage() {
    let mut it = Loop::new().await;
    it.a_call_is_under_way(true).await;
    it.inner.lock().await.word.awaited();
    it.relay.set_net(Net::Down);
    it.relay.mail.cut();
    it.mail("winner");
    assert!(it.message(Duration::from_secs(5)).await.is_none());
    it.relay.set_net(Net::Up);
    let word = it.message(SOON).await;
    assert!(word.expect("no word").unwrap().contains("winner"));
}
