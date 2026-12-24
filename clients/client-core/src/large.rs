//! Large envelopes — a sticker, whose picture is in the message — and how much of them the
//! relay takes from one address in a minute.
//!
//! A relay measures what an address posts. An older one has one measure for everything, and
//! what it then refuses is everything: a text to somebody else, a call. So a client that knows
//! nothing of its relay spends most of that measure on large envelopes and no more
//! ([`OF_ANY_RELAY`]). A relay that has a measure for large ones alone says how much with its
//! capabilities ([`protocol_types::LIMIT_LARGE_BYTES`]); it is larger, and a refusal of a large
//! envelope there is only that ([`Posted::TooMuch`](crate::Posted::TooMuch)).
//!
//! The shell does the holding back (it knows what waits, and what must not):
//! [`Client::large_per_minute`] is how much it may post.

use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::patience::PostRefusals;
use crate::{Client, Envelope};

/// What every relay takes: most of the 3.75 MiB for everything.
pub const OF_ANY_RELAY: u64 = 3_200_000;
/// No client needs more than this, whatever the relay says.
const MOST: u64 = 64 * 1024 * 1024;
/// After a refusal, for how long no more is posted than any relay takes: others behind this
/// address spend from the same measure, or the relay is full, or it is an older one now.
const CAREFUL_FOR: Duration = Duration::from_secs(600);

/// What is known of the relay's measure for large envelopes.
#[derive(Default)]
pub(crate) struct LargeRoom(StdMutex<Known>);

#[derive(Default)]
struct Known {
    /// The relay was asked what it can do, since it last refused one.
    asked: bool,
    /// Its measure, if it has one for these alone.
    told: Option<u64>,
    careful_until: Option<Instant>,
    refusals: PostRefusals,
}

impl LargeRoom {
    fn known(&self) -> std::sync::MutexGuard<'_, Known> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The relay is being asked.
    pub(crate) fn asking(&self) {
        self.known().asked = true;
    }

    /// It answered `capabilities` (`Null`: it is too old to have any).
    pub(crate) fn heard(&self, capabilities: &Value) {
        let told = &capabilities[protocol_types::LIMITS][protocol_types::LIMIT_LARGE_BYTES];
        self.known().told = told.as_u64();
    }

    /// Is `envelope` one the relay measures apart from everything else?
    pub(crate) fn apart(&self, envelope: &Envelope) -> bool {
        is_large(envelope) && self.known().told.is_some()
    }

    /// How long the relay goes on refusing these.
    pub(crate) fn left(&self) -> Option<Duration> {
        self.known().refusals.left()
    }

    /// It refused one: how long to wait.
    pub(crate) fn refused(&self, asked: Option<Duration>) -> Duration {
        let mut known = self.known();
        known.asked = false;
        known.careful_until = Some(Instant::now() + CAREFUL_FOR);
        known.refusals.refused(asked)
    }

    /// It took one.
    pub(crate) fn taken(&self) {
        self.known().refusals.taken();
    }

    fn per_minute(&self) -> u64 {
        let known = self.known();
        let careful = known.careful_until.is_some_and(|t| Instant::now() < t);
        match known.told {
            // (Not all of it: the relay's minutes begin when they like, and other devices are
            // behind the same address.)
            Some(told) if !careful => (told / 5 * 4).min(MOST),
            Some(told) => (told / 5 * 4).min(OF_ANY_RELAY),
            None => OF_ANY_RELAY,
        }
    }
}

/// Is `envelope` a large one: longer than a typed text is sealed to?
pub fn is_large(envelope: &Envelope) -> bool {
    envelope.ciphertext.len() >= protocol_types::LARGE_ENVELOPE
}

impl Client {
    /// How many bytes of large envelopes to post in a minute at most.
    pub fn large_per_minute(&self) -> usize {
        self.large.per_minute() as usize
    }

    /// Nobody has asked this relay yet what it takes, or not since it refused a large envelope:
    /// [`server_capabilities`](Self::server_capabilities) finds out.
    pub fn large_room_unknown(&self) -> bool {
        !self.large.known().asked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_goes_by_what_the_relay_says_and_by_the_old_measure_without() {
        let room = LargeRoom::default();
        let says = |n: Value| serde_json::json!({ "capabilities": [], "limits": { "large_message_bytes_per_minute": n } });
        assert_eq!(room.per_minute(), OF_ANY_RELAY);
        room.heard(&says(16_777_216.into()));
        assert_eq!(room.per_minute(), 13_421_772);
        // A smaller one than any relay's is kept to as well; one beyond all reason is not used.
        room.heard(&says(1_000_000.into()));
        assert_eq!(room.per_minute(), 800_000);
        room.heard(&says(u64::MAX.into()));
        assert_eq!(room.per_minute(), MOST);
        // Whatever else is there says nothing.
        for other in [says("much".into()), says(Value::Null), Value::Null] {
            room.heard(&other);
            assert_eq!(room.per_minute(), OF_ANY_RELAY);
        }
    }

    #[test]
    fn after_a_refusal_it_is_careful_and_asks_again() {
        let room = LargeRoom::default();
        room.asking();
        room.heard(
            &serde_json::json!({ "limits": { "large_message_bytes_per_minute": 16_777_216 } }),
        );
        let wait = room.refused(Some(Duration::from_secs(20)));
        assert_eq!(wait, Duration::from_secs(20));
        assert!(room.left().is_some());
        assert_eq!(room.per_minute(), OF_ANY_RELAY);
        assert!(!room.known().asked);
        room.known().careful_until = Some(Instant::now());
        assert_eq!(room.per_minute(), 13_421_772);
    }
}
