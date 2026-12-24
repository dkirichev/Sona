//! Two people calling each other at the same moment: which of the two 1:1 calls goes on.
//!
//! Each side finds out on its own, when the other's offer arrives while its own call rings
//! out, and both must come to the same answer without asking. The rule is the group calls':
//! the call placed by the side with the lexicographically **smaller** identity key goes
//! on. The other side withdraws its own call and rings for that one.
//!
//! **Which keys.** They have to be the same two on both ends. The two calling *devices'* are:
//! each offer is sealed by one of them, for the other end to see. The two *accounts'* need not
//! be: somebody who moved their account to another device goes by a key the other end may not
//! have accepted yet, so each would compare another pair, and both calls would go, or neither.
//! A device says in every offer that it compares devices ([`GLARE_DEVICES_CAP`]); a version
//! that says only that it keeps the rule ([`GLARE_CAP`]) compares accounts, and so does this
//! one towards it.
//!
//! One that says neither goes on ringing whatever happens, so towards it this side always
//! withdraws: its call is the one that can still be answered. The same while nothing of our own
//! call has left this device yet: the peer cannot know of a call it was never offered.
//!
//! Deliberately free of networking and UI, like [`crate::callstate`]: the shell says where its
//! own call stands and does what it is told.

/// Capability string in a 1:1 call offer: the calling device keeps the rule above.
pub const GLARE_CAP: &str = "glare1";

/// Capability string beside it: by the calling devices' keys.
pub const GLARE_DEVICES_CAP: &str = "glare2";

/// Did the calling device advertise [`GLARE_CAP`]?
pub fn peer_keeps_the_rule(caps: &[String]) -> bool {
    caps.iter().any(|c| c == GLARE_CAP)
}

/// Did it advertise [`GLARE_DEVICES_CAP`]?
pub fn peer_compares_devices(caps: &[String]) -> bool {
    caps.iter().any(|c| c == GLARE_DEVICES_CAP)
}

/// One side of the two calls.
#[derive(Debug, Clone, Copy)]
pub struct Side<'a> {
    /// The calling device's identity key: the one its offer is sealed with.
    pub device: &'a str,
    /// Its account's (the primary device's), as that side itself knows it. `None` on a linked
    /// device that has not learnt it yet.
    pub account: Option<&'a str>,
}

/// Where this device's own call to the peer stands when the peer's offer arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnCall {
    /// Being set up: no offer of it has left this device.
    Preparing,
    /// Its offers are out, and nobody has answered.
    Ringing,
    /// Answered (or up, or being resumed).
    Answered,
}

/// What this device does about the two calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glare {
    /// Our call ends without a word and the peer's rings here.
    Withdraw,
    /// Our call goes on; the peer's is on its way out, and does not ring meanwhile.
    Hold,
    /// Not two calls crossing: the peer's is one that came while we are in a call.
    Busy,
}

/// The rule, by the two devices' keys or the two accounts', as the peer compares them. Where it
/// cannot be computed the offer is treated as any other that comes during a call.
pub fn decide(own: OwnCall, ours: Side, theirs: Side, caps: &[String]) -> Glare {
    let keys = if peer_compares_devices(caps) {
        Some((ours.device, theirs.device))
    } else {
        ours.account.zip(theirs.account)
    };
    match own {
        OwnCall::Answered => Glare::Busy,
        OwnCall::Preparing => Glare::Withdraw,
        OwnCall::Ringing if !peer_keeps_the_rule(caps) => Glare::Withdraw,
        OwnCall::Ringing => match keys {
            None => Glare::Busy,
            Some((ours, theirs)) if ours < theirs => Glare::Hold,
            Some(_) => Glare::Withdraw,
        },
    }
}

#[cfg(test)]
#[path = "callglare_tests.rs"]
mod tests;
