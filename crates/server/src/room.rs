//! How much one address may leave in mailboxes in a minute, in bytes.
//!
//! Senders are not known (sealed sender), so the address is all there is to meter. What fills
//! the relay is bounded in four places; each stands without the others:
//!
//! * **A mailbox**: `store::MAX_MAILBOX_BYTES`, large envelopes shed first.
//! * **An address, here.** Everything but large envelopes has [`MESSAGE_BYTES_PER_MINUTE`]
//!   (`state`). Large ones ([`LARGE_ENVELOPE`]: a sticker is some 40 kB to every device of
//!   every member) have [`LARGE_BYTES_PER_MINUTE`] of their own, so whatever somebody sends of
//!   them, a text or a call from the same address is not refused for it.
//! * **An address and one mailbox**: of an address's large envelopes no more than
//!   [`LARGE_BYTES_PER_MAILBOX`] a minute go to one mailbox. The larger measure is for many
//!   recipients.
//! * **Everything together**: the store's ceiling (`store::total`). From half of it on, large
//!   envelopes are back to [`LARGE_BYTES_UNDER_PRESSURE`].
//!
//! None of these is a budget *of the recipient*: anybody may post to a mailbox, and what they
//! post must not have the recipient's own contacts refused.
//!
//! A client is told the measure for large envelopes with the capabilities
//! ([`protocol_types::LIMIT_LARGE_BYTES`]).

use protocol_types::Envelope;

use crate::auth::ByteBudget;
use crate::state::MESSAGE_BYTES_PER_MINUTE;
use crate::store::{envelope_bytes, DEFAULT_MAX_QUEUE_BYTES, LARGE_ENVELOPE};

/// Bytes of large envelopes one address may post in a minute: some twenty stickers to a group
/// of ten with two devices each (nineteen copies of 40 kB). Between two people the measure for
/// one mailbox, below, is reached first. It is 2.2 Mbit/s.
pub const LARGE_BYTES_PER_MINUTE: u64 = 16 * 1024 * 1024;
/// Of those, to one mailbox: some ninety stickers.
pub const LARGE_BYTES_PER_MAILBOX: u64 = MESSAGE_BYTES_PER_MINUTE;
/// Bytes of large envelopes one address may post in a minute while the store is more than half
/// full. (Clients that know of one measure only spend at most 3.2 MB on them.)
pub const LARGE_BYTES_UNDER_PRESSURE: u64 = MESSAGE_BYTES_PER_MINUTE;

const MINUTE: u64 = 60;

/// The measure for large envelopes while the store is, or is not, more than half full.
pub fn large_bytes_per_minute(pressed: bool) -> u64 {
    if pressed {
        LARGE_BYTES_UNDER_PRESSURE
    } else {
        LARGE_BYTES_PER_MINUTE
    }
}

/// What the addresses have posted in their current minutes.
pub struct Room {
    others: ByteBudget,
    large: ByteBudget,
    /// By address and mailbox; large envelopes only, so that it stays short.
    large_to: ByteBudget,
}

impl Default for Room {
    fn default() -> Self {
        Self {
            others: ByteBudget::new(MESSAGE_BYTES_PER_MINUTE, MINUTE),
            large: ByteBudget::new(LARGE_BYTES_PER_MINUTE, MINUTE),
            large_to: ByteBudget::new(LARGE_BYTES_PER_MAILBOX, MINUTE),
        }
    }
}

impl Room {
    /// Room for `env` from `client`? Charged if so; else, in how many seconds to ask again.
    pub fn admit(
        &mut self,
        client: &str,
        env: &Envelope,
        pressed: bool,
        now: u64,
    ) -> Result<(), u64> {
        let bytes = envelope_bytes(env) as u64;
        if env.ciphertext.len() < LARGE_ENVELOPE {
            return self.others.admit(client, bytes, now);
        }
        let both = format!("{client}:{}", env.to.as_str());
        // Neither is charged for what the other refuses.
        let most = large_bytes_per_minute(pressed);
        self.large.fits(client, bytes, most, now)?;
        self.large_to.admit(&both, bytes, now)?;
        self.large.admit(client, bytes, now)
    }

    /// Forget the minutes that are over.
    pub fn sweep(&mut self, now: u64) {
        for budget in [&mut self.others, &mut self.large, &mut self.large_to] {
            budget.sweep(now);
        }
    }
}

/// The store's ceiling for a machine with `memory` bytes: half of it, since the messages are
/// held in memory; within limits, and what is usual if the size is not known.
pub fn queue_ceiling(memory: Option<u64>) -> usize {
    const LEAST: u64 = 256 * 1024 * 1024;
    const MOST: u64 = 4 * 1024 * 1024 * 1024;
    memory.map_or(DEFAULT_MAX_QUEUE_BYTES, |m| {
        (m / 2).clamp(LEAST, MOST) as usize
    })
}

/// The memory this process may use: the machine's, or its container's or unit's if that is
/// less.
pub fn memory() -> Option<u64> {
    let read = |path: &str| std::fs::read_to_string(path).ok();
    let machine = read("/proc/meminfo").and_then(|text| {
        let line = text.lines().find_map(|l| l.strip_prefix("MemTotal:"))?;
        let kib: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
        Some(kib * 1024)
    });
    // ("max" does not parse: no limit.)
    let own = read("/proc/self/cgroup").and_then(|text| {
        let path = text.lines().find_map(|l| l.strip_prefix("0::"))?;
        read(&format!("/sys/fs/cgroup{}/memory.max", path.trim_end()))
    });
    let own = own.or_else(|| read("/sys/fs/cgroup/memory.max"));
    let own = own.and_then(|text| text.trim().parse().ok());
    machine.into_iter().chain(own).min()
}

#[cfg(test)]
mod tests {
    use protocol_types::{IdentityHash, PayloadKind};

    use super::*;

    fn env(to: &str, len: usize) -> Envelope {
        Envelope {
            to: IdentityHash::from_identifier(to),
            ciphertext: "x".repeat(len),
            kind: PayloadKind::Message,
            msg_id: "m".into(),
            expires_at: None,
            wake: Default::default(),
            raw_identifier: None,
        }
    }

    /// `count` envelopes from `ana`, each to another mailbox: how many got in.
    fn posted(room: &mut Room, count: usize, len: usize, pressed: bool, now: u64) -> usize {
        let each = (0..count).map(|i| env(&format!("box{i}"), len));
        each.filter(|e| room.admit("ana", e, pressed, now).is_ok())
            .count()
    }

    #[test]
    fn large_ones_have_a_measure_of_their_own() {
        let mut room = Room::default();
        let large = posted(&mut room, 1000, 40_000, false, 0);
        assert_eq!(large, LARGE_BYTES_PER_MINUTE as usize / 40_257);
        // None of it is taken from the others, nor from another address.
        assert_eq!(room.admit("ana", &env("bob", 10_000), false, 30), Ok(()));
        assert_eq!(room.admit("ben", &env("bob", 40_000), false, 30), Ok(()));
        assert_eq!(room.admit("ana", &env("bob", 40_000), false, 30), Err(30));
        assert_eq!(room.admit("ana", &env("bob", 40_000), false, 60), Ok(()));
        // And the other way round.
        let mut room = Room::default();
        let small = posted(&mut room, 1000, 16_000, false, 0);
        assert_eq!(small, MESSAGE_BYTES_PER_MINUTE as usize / 16_257);
        assert_eq!(room.admit("ana", &env("bob", 40_000), false, 0), Ok(()));
    }

    #[test]
    fn one_mailbox_takes_no_more_from_an_address_than_it_did() {
        let mut room = Room::default();
        let bob = env("bob", 60_000);
        let got = (0..500).filter(|_| room.admit("ana", &bob, false, 0).is_ok());
        assert_eq!(
            got.count(),
            MESSAGE_BYTES_PER_MINUTE as usize / envelope_bytes(&bob)
        );
        // What was refused there was not taken from what others may get.
        let others = posted(&mut room, 1000, 60_000, false, 0);
        let left = LARGE_BYTES_PER_MINUTE - MESSAGE_BYTES_PER_MINUTE;
        assert!(others >= left as usize / envelope_bytes(&bob));
        // Somebody else still reaches bob.
        assert_eq!(room.admit("ben", &bob, false, 0), Ok(()));
    }

    #[test]
    fn a_store_that_fills_up_is_back_to_the_old_measure() {
        let mut room = Room::default();
        let got = posted(&mut room, 1000, 40_000, true, 0);
        assert_eq!(got, LARGE_BYTES_UNDER_PRESSURE as usize / 40_257);
        assert_eq!(room.admit("ana", &env("bob", 100), true, 0), Ok(()));
        // Over it when the pressure came: refused until the minute is over.
        let mut room = Room::default();
        posted(&mut room, 200, 40_000, false, 0);
        assert_eq!(room.admit("ana", &env("bob", 40_000), true, 20), Err(40));
        assert_eq!(room.admit("ana", &env("bob", 40_000), true, 60), Ok(()));
    }

    #[test]
    fn the_ceiling_is_half_of_the_memory_there_is() {
        const GIB: u64 = 1024 * 1024 * 1024;
        assert_eq!(queue_ceiling(Some(2 * GIB)) as u64, GIB);
        assert_eq!(queue_ceiling(Some(64 * GIB)) as u64, 4 * GIB);
        assert_eq!(queue_ceiling(Some(1)) as u64, GIB / 4);
        assert_eq!(queue_ceiling(None), DEFAULT_MAX_QUEUE_BYTES);
        #[cfg(target_os = "linux")]
        assert!(memory().is_some_and(|m| m > 64 * 1024 * 1024));
    }
}
