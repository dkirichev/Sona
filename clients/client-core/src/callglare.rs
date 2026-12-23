//! Two people calling each other at the same moment: which of the two 1:1 calls goes on.
//!
//! Each side finds out on its own, when the other's offer arrives while its own call rings
//! out, and both must come to the same answer without asking. The rule is the group calls':
//! the call placed by the account with the lexicographically **smaller** identity key goes
//! on. The other side withdraws its own call and rings for that one.
//!
//! A device says in every offer that it keeps the rule ([`GLARE_CAP`]). One that does not say
//! so goes on ringing whatever happens, so towards it this side always withdraws: its call is
//! the one that can still be answered. The same while nothing of our own call has left this
//! device yet: the peer cannot know of a call it was never offered.
//!
//! Deliberately free of networking and UI, like [`crate::callstate`]: the shell says where its
//! own call stands and does what it is told.

/// Capability string in a 1:1 call offer: the calling device keeps the rule above.
pub const GLARE_CAP: &str = "glare1";

/// Did the calling device advertise [`GLARE_CAP`]?
pub fn peer_keeps_the_rule(caps: &[String]) -> bool {
    caps.iter().any(|c| c == GLARE_CAP)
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

/// The rule. `ours` and `theirs` are the two **accounts'** identity keys (their primary
/// devices'), whichever devices are calling; `ours` is `None` on a linked device that has not
/// learnt it yet, which cannot compute the rule and treats the offer as it treats any other.
pub fn decide(own: OwnCall, ours: Option<&str>, theirs: &str, caps: &[String]) -> Glare {
    match own {
        OwnCall::Answered => Glare::Busy,
        OwnCall::Preparing => Glare::Withdraw,
        OwnCall::Ringing if !peer_keeps_the_rule(caps) => Glare::Withdraw,
        OwnCall::Ringing => match ours {
            None => Glare::Busy,
            Some(ours) if ours < theirs => Glare::Hold,
            Some(_) => Glare::Withdraw,
        },
    }
}

#[cfg(test)]
#[path = "callglare_tests.rs"]
mod tests;
