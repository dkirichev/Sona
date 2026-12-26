//! The username is changed, against a small relay with a log of its own: whatever it is asked, the
//! session is free while it has not answered.

use std::io::{Read, Write};
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use kt_log::{KtEntry, KtLog, KtRosterEntry};

use super::*;

/// Something done with the session while the relay is asked.
type Meanwhile = fn(&mut Session);

/// What the relay was asked, and whether somebody held the session meanwhile.
#[derive(Default)]
struct Relay {
    log: StdMutex<Option<KtLog>>,
    asked: StdMutex<Vec<String>>,
    held: StdMutex<Vec<String>>,
    session: std::sync::OnceLock<Arc<Mutex<Session>>>,
    /// Before the answer to a request that begins with this: done with the session.
    then: StdMutex<Option<(&'static str, Meanwhile)>>,
}

impl Relay {
    fn answer(&self, asked: &str, body: &[u8]) -> (u16, serde_json::Value) {
        let mut log = self.log.lock().unwrap();
        let log = log.as_mut().unwrap();
        let none = (404, serde_json::Value::Null);
        let last = asked.rsplit('/').next().unwrap_or_default();
        if asked.starts_with("GET /v1/kt/proof/") {
            let Some(at) = log.latest_index_for(last) else {
                return none;
            };
            let (entry, proof) = log.inclusion(at).unwrap();
            let proof = kt_log::inclusion_to_b64(&proof);
            let sth = log.sth(now_secs());
            let found = serde_json::json!({
                "entry": entry, "index": at, "proof_b64": proof, "sth": sth,
            });
            return (200, found);
        }
        if asked.starts_with("GET /v1/kt/roster/") {
            let Some(at) = log.latest_roster_index_for(last) else {
                return none;
            };
            let (roster, proof) = log.roster_inclusion(at).unwrap();
            let proof = kt_log::inclusion_to_b64(&proof);
            let sth = log.sth(now_secs());
            let found = serde_json::json!({
                "roster": roster, "index": at, "proof_b64": proof, "sth": sth,
            });
            return (200, found);
        }
        let taken = match asked {
            "POST /v1/register" => {
                let body: serde_json::Value = serde_json::from_slice(body).unwrap();
                let entry: KtEntry = serde_json::from_value(body["entry"].clone()).unwrap();
                log.append(entry).is_ok()
            }
            "POST /v1/kt/roster" => {
                let roster: KtRosterEntry = serde_json::from_slice(body).unwrap();
                log.append_roster(roster).is_ok()
            }
            _ => return none,
        };
        (if taken { 200 } else { 409 }, serde_json::json!({}))
    }

    /// One request, answered once the session was free.
    fn serve(&self, mut conn: std::net::TcpStream) -> Option<()> {
        let (mut read, mut some) = (Vec::new(), [0u8; 4096]);
        let head = loop {
            if let Some(end) = read.windows(4).position(|w| w == b"\r\n\r\n") {
                break end + 4;
            }
            let n = conn.read(&mut some).ok().filter(|n| *n > 0)?;
            read.extend_from_slice(&some[..n]);
        };
        let text = String::from_utf8_lossy(&read[..head]).to_ascii_lowercase();
        let length = text.lines().find_map(|l| l.strip_prefix("content-length:"));
        let length: usize = length.map_or(0, |l| l.trim().parse().unwrap());
        while read.len() < head + length {
            let n = conn.read(&mut some).ok().filter(|n| *n > 0)?;
            read.extend_from_slice(&some[..n]);
        }
        let line = String::from_utf8_lossy(&read[..head]);
        let asked: Vec<&str> = line.lines().next()?.split(' ').take(2).collect();
        let asked = asked.join(" ");
        self.asked.lock().unwrap().push(asked.clone());
        let session = self.session.get()?;
        // Whoever holds it for a moment is done by then; whoever waits for this answer is not.
        let free = (0..60).any(|_| {
            std::thread::sleep(Duration::from_millis(25));
            session.try_lock().is_ok()
        });
        if !free {
            self.held.lock().unwrap().push(asked.clone());
        }
        let mut then = self.then.lock().unwrap();
        if let Some((_, doing)) = then.take_if(|(on, _)| asked.starts_with(*on)) {
            doing(&mut session.blocking_lock());
        }
        drop(then);
        let (status, answer) = self.answer(&asked, &read[head..head + length]);
        let answer = answer.to_string();
        let answer = format!(
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{answer}",
            answer.len()
        );
        conn.write_all(answer.as_bytes()).ok()
    }
}

/// Maya's phone, with a linked tablet, and Theo on the log; what she can do is `may`.
fn maya() -> (Arc<Mutex<Session>>, Arc<Relay>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let account = crate::call::group_test_mesh::account;
    let (mut maya, theo, tablet) = (account("maya"), account("theo"), account("maya"));
    let mut log = KtLog::generate();
    log.append(maya.kt_claim_entry(now_secs())).unwrap();
    log.append(theo.kt_claim_entry(now_secs())).unwrap();
    let hash = identity_hash_for("maya");
    let devices = vec![
        maya.device_record(&hash, client_core::PRIMARY_DEVICE_ID, now_secs()),
        tablet.device_record(&hash, &client_core::callstate::random_call_id(), now_secs()),
    ];
    let roster = maya.kt_roster_entry(0, devices, now_secs());
    log.append_roster(roster).unwrap();
    let client = Client::new(
        format!("http://{addr}"),
        format!("ws://{addr}/v1/ws"),
        log.verifying_key_b64(),
    );
    let mut theo = theo;
    let bundle = theo.ratchet().create_bundle();
    maya.ratchet().establish_outbound(&bundle).unwrap();
    let id = client_core::callstate::random_call_id();
    let mut s = Session {
        data_dir: std::env::temp_dir().join(format!("sona-rename-{}-{id}", std::process::id())),
        client: Some(Arc::new(client)),
        multi_device: true,
        account: Some(maya),
        ..Session::default()
    };
    s.history
        .pin_contact("theo", &theo.ratchet_ref().identity_key(), true);
    std::fs::create_dir_all(&s.data_dir).unwrap();
    s.persist().unwrap();
    let relay = Arc::new(Relay {
        log: StdMutex::new(Some(log)),
        ..Relay::default()
    });
    let inner = Arc::new(Mutex::new(s));
    let _ = relay.session.set(inner.clone());
    let serves = relay.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let relay = serves.clone();
            std::thread::spawn(move || relay.serve(conn));
        }
    });
    (inner, relay)
}

async fn renames(
    inner: &Arc<Mutex<Session>>,
    name: &str,
    confirmed: bool,
) -> Result<String, String> {
    let snap = Snapshot::take(&*inner.lock().await).unwrap();
    rename(inner, &snap, name, confirmed).await
}

async fn goes_by(inner: &Arc<Mutex<Session>>) -> String {
    let s = inner.lock().await;
    s.account.as_ref().unwrap().account_id().to_string()
}

fn stop(relay: &Relay) {
    if let Some(stop) = relay.session.get().unwrap().blocking_lock().stop.take() {
        let _ = stop.send(true);
    }
}

/// The whole of it: the tablet is unlinked, the name claimed, Theo told, the old one given up; and
/// back to that, which has a history by then. The session is free for as long as each answer takes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_session_is_free_while_the_relay_is_asked() {
    let (inner, relay) = maya();
    let e = renames(&inner, "maya.v", false).await.unwrap_err();
    assert_eq!(e, "confirm_unlink:1:");
    assert_eq!(goes_by(&inner).await, "maya");
    assert_eq!(renames(&inner, "maya.v", true).await.unwrap(), "maya.v");
    assert_eq!(goes_by(&inner).await, "maya.v");
    {
        let s = inner.lock().await;
        assert_eq!(s.history.previous_usernames(), ["maya"]);
        assert!(!s.history.outbox_is_empty(), "theo is told");
        assert_eq!(s.history.self_roster_seq(), Some(1));
    }
    let (old, new) = (identity_hash_for("maya"), identity_hash_for("maya.v"));
    {
        let log = relay.log.lock().unwrap();
        let log = log.as_ref().unwrap();
        let last = |hash: &str| log.entry(log.latest_index_for(hash).unwrap()).unwrap();
        assert!(last(&old).released && !last(&new).released);
        assert_eq!(log.latest_roster_for(&old).unwrap().devices.len(), 1);
    }
    assert_eq!(renames(&inner, "maya", false).await.unwrap(), "maya");
    assert_eq!(goes_by(&inner).await, "maya");
    let asked = relay.asked.lock().unwrap().clone();
    let posts = |what: &str| asked.iter().filter(|a| *a == what).count();
    // (A claim, twice for the name that has a history, and a release each time.)
    assert_eq!(posts("POST /v1/register"), 5, "{asked:?}");
    assert_eq!(posts("POST /v1/kt/roster"), 1, "{asked:?}");
    assert_eq!(*relay.held.lock().unwrap(), Vec::<String>::new());
    tokio::task::spawn_blocking(move || stop(&relay))
        .await
        .unwrap();
}

/// Somebody else's name is refused, and nothing has changed here; nor if the vault is locked, or a
/// device was linked, before the relay's last answer is in. The name is ours by then, and taken with
/// the next try.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_changes_meanwhile_ends_it_with_nothing_changed() {
    let (inner, relay) = maya();
    let e = renames(&inner, "theo", true).await.unwrap_err();
    assert!(e.starts_with("could not claim that username"), "{e}");
    assert_eq!(goes_by(&inner).await, "maya");
    let meanwhile: [(Meanwhile, &str); 3] = [
        (|s| s.unlock_seq += 1, "locked"),
        (
            |s| s.history.set_self_roster_seq(7),
            "your devices changed in the meantime: try again",
        ),
        (
            |s| s.history.set_self_device("t", false),
            "only the primary device can change the username",
        ),
    ];
    for (doing, why) in meanwhile {
        *relay.then.lock().unwrap() = Some(("POST /v1/register", doing));
        let e = renames(&inner, "maya.v", true).await.unwrap_err();
        assert_eq!(e, why);
        assert_eq!(goes_by(&inner).await, "maya");
        let mut s = inner.lock().await;
        assert!(s.history.previous_usernames().is_empty());
        s.history
            .set_self_device(client_core::PRIMARY_DEVICE_ID, true);
    }
    assert_eq!(renames(&inner, "maya.v", true).await.unwrap(), "maya.v");
    assert_eq!(*relay.held.lock().unwrap(), Vec::<String>::new());
    tokio::task::spawn_blocking(move || stop(&relay))
        .await
        .unwrap();
}
