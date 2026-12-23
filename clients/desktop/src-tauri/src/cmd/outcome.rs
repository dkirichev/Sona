//! What becomes of a message sent a moment ago ([`super::queue`]), for who waits to hear.

use std::time::Duration;

use client_core::Unsent;

use crate::*;

/// Some message's state changed.
pub(super) fn changed() -> &'static tokio::sync::Notify {
    static CHANGED: tokio::sync::Notify = tokio::sync::Notify::const_new();
    &CHANGED
}

/// What became of a message sent a moment ago.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    Out,
    Failed(String),
    /// Still waiting: it goes out by itself.
    Waiting,
}

/// Wait up to `within` for `msg_id` to be out or fail — for a caller whose process may not
/// live much longer than its answer (a reply from a notification).
pub(crate) async fn outcome(
    inner: &Arc<Mutex<Session>>,
    msg_id: &str,
    within: Duration,
) -> Outcome {
    let end = tokio::time::Instant::now() + within;
    loop {
        let changed = changed().notified();
        {
            let s = inner.lock().await;
            if s.account.is_none() {
                return Outcome::Waiting;
            }
            match s.history.unsent_by_id(msg_id) {
                None => return Outcome::Out,
                Some(m) => {
                    if let Some(why) = &m.failed {
                        return Outcome::Failed(why.clone());
                    }
                }
            }
        }
        // (A change between the look and the wait is seen at the next tick.)
        let tick = tokio::time::Instant::now() + Duration::from_millis(500);
        tokio::select! {
            () = changed => {}
            () = tokio::time::sleep_until(tick.min(end)) => {
                if tokio::time::Instant::now() >= end {
                    return Outcome::Waiting;
                }
            }
        }
    }
}

/// The messages `ids` of `convo` have failed, for `why`. If each of them may have got to someone
/// all the same ([`Unsent::in_doubt`]), it is said in the words their rows have.
pub(super) fn tell_failed(history: &History, convo: &str, group: bool, ids: &[String], why: &str) {
    let (in_doubt, why) = said(history, ids, why);
    emit_failed(convo, group, in_doubt, why);
}

/// What is said of the messages `ids` given up on because of `why`: whether they may have got
/// there all the same, and then the words the messages themselves show.
pub(super) fn said<'a>(history: &'a History, ids: &[String], why: &'a str) -> (bool, &'a str) {
    let messages: Vec<&Unsent> = ids
        .iter()
        .filter_map(|id| history.unsent_by_id(id))
        .collect();
    let in_doubt = !messages.is_empty() && messages.iter().all(|m| m.in_doubt());
    let own = messages.first().and_then(|m| m.failed.as_deref());
    (in_doubt, own.filter(|_| in_doubt).unwrap_or(why))
}

pub(super) fn emit_failed(convo: &str, group: bool, in_doubt: bool, why: &str) {
    eng().emit(
        "send_failed",
        serde_json::json!({ "convo": convo, "group": group, "why": why, "in_doubt": in_doubt }),
    );
    changed().notify_waiters();
}
