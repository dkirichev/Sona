//! A call pressed while the relay turns this device away for asking too much (`429`).
//!
//! That is "later", not "no" (`client_core::patience`): the relay counts by the minute and says
//! when it will listen again. A message waits that out by itself; a call used to fail there
//! with "server returned status 429". Now the press stands: the page says that the relay is
//! busy and when it will ring, and it rings the moment it may — a new offer, for a ring lasts
//! from its offer on and the refused one's time would be mostly gone. The user can hang up
//! meanwhile. Past [`GIVE_UP`] the call fails, in words.

use std::time::Duration;

use client_core::ClientError;
use tokio::time::Instant;

use crate::*;

/// The longest a pressed call waits to ring. The relay's window is a minute, so this is the end
/// of it with room to spare; nobody is still looking at a call button after that.
pub(super) const GIVE_UP: Duration = Duration::from_secs(75);
/// Without word from the relay on when.
const UNSAID: Duration = Duration::from_secs(5);
/// Past the time it named: its window is a whole-second one.
const MARGIN: Duration = Duration::from_millis(300);

const SAID: &str = "The relay is busy right now. Try again in a minute.";

/// Whether `error` (a [`ClientError`] as the call paths carry it) is the relay's "later".
pub(super) fn refused(error: &str) -> bool {
    error == ClientError::Status(429).to_string() || error.contains("429 Too Many Requests")
}

/// `error` as the user is told it.
pub(super) fn in_words(error: String) -> String {
    if refused(&error) {
        SAID.into()
    } else {
        error
    }
}

/// How long until the relay takes requests again, as far as it has said.
pub(super) fn left(client: &Client) -> Duration {
    client.rate_refusal_left().unwrap_or(UNSAID) + MARGIN
}

/// Wait until the relay will take the call, telling the page (`event`, kind `waiting`) how long
/// it is every second. `Err` when that is past `give_up`, or as soon as `wanted` says that the
/// call is not wanted any more.
pub(super) async fn wait<F, Fut>(
    client: &Client,
    event: &str,
    give_up: Instant,
    mut wanted: F,
) -> Result<(), String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let until = Instant::now() + left(client);
    if until > give_up {
        return Err(SAID.into());
    }
    crate::diag!(
        "[call] the relay turned the offers away for rate: ringing in {:?}",
        until - Instant::now()
    );
    let mut said = None;
    loop {
        if !wanted().await {
            return Err("the call was given up while it waited to ring".into());
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        let secs = left.as_secs() + 1;
        if said != Some(secs) {
            said = Some(secs);
            eng().emit(
                event,
                serde_json::json!({ "kind": "waiting", "secs": secs }),
            );
        }
        tokio::time::sleep(left.min(Duration::from_millis(200))).await;
    }
}
