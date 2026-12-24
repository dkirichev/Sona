//! Members of a group starting a call of it at the same moment: which of the calls goes on.
//!
//! Every member can tell by itself, without another message, as for two people calling each
//! other ([`crate::callglare`]): the call started by the account with the lexicographically
//! **smallest** identity key goes on — the key the group lists it under, the same for every
//! member. Any number of calls are in one order that way ([`Rank`]), so three starters come
//! to the same answer as two.
//!
//! A device says in every group offer that it keeps the rule ([`GROUP_GLARE_CAP`]). A call
//! whose starter's device does not say so goes before all that do: that starter would ring on
//! whatever the others do, and its call is the one that can still be answered. Between two such
//! calls nothing is decided, and every device does what it did before there was a rule.
//!
//! The order decides between calls that only *ring*. A call somebody has joined is not given up
//! for one nobody has: its members show the other's starter in.
//!
//! Deliberately free of networking and UI, like [`crate::callstate`]: the shell says where the
//! calls stand and does what it is told.

/// Capability string in a group call offer: the sending device keeps the rule above.
pub const GROUP_GLARE_CAP: &str = "gglare1";

/// What this device says of itself in every offer for a group call.
pub fn offer_caps() -> Vec<String> {
    let mut caps = crate::groupshare::local_group_caps();
    caps.push(GROUP_GLARE_CAP.to_string());
    caps
}

/// Did the device that sent these caps advertise [`GROUP_GLARE_CAP`]?
pub fn keeps_the_rule(caps: &[String]) -> bool {
    caps.iter().any(|c| c == GROUP_GLARE_CAP)
}

/// A call's place among the calls of its group: the smallest goes on.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Rank {
    /// (First: a call whose starter does not know the rule goes before the others.)
    pub keeps_rule: bool,
    /// The starter's identity key, as the group lists its member.
    pub account: String,
    /// The starting device's own key: two devices of one account may both start.
    pub device: String,
    pub call_instance: String,
}

impl Rank {
    /// Whether the rule says anything about these two calls.
    pub fn decides(&self, other: &Rank) -> bool {
        self.keeps_rule || other.keeps_rule
    }

    /// Whether this call goes on, of the two.
    pub fn before(&self, other: &Rank) -> bool {
        self.decides(other) && self < other
    }
}

/// Where the call this device started stands when another call of the group turns up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnCall {
    /// Being prepared: nobody has been offered it.
    Preparing,
    /// Its offers are out, and it is not up yet.
    Starting,
    /// Up, and nobody else is in it.
    Alone,
    /// Somebody is in it, or on their way in; `heard`: we hear somebody.
    Joined { heard: bool },
}

/// What the starter of a call does about another one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glare {
    /// Our call goes on, or it is too early to tell: look again.
    Wait,
    /// Our call is given up for the other, and we get into that one.
    Join,
    /// People talk in ours: the other's starter is shown in.
    ShowIn,
}

/// The rule for a starter. `ours` keeps the rule; `theirs` is `None` while the other call's
/// starter has not spoken for itself (a member who joined that call has); `joined`: somebody
/// besides its starter is in the other call, or ours has rung out and nobody hears of it.
pub fn decide(own: OwnCall, ours: &Rank, theirs: Option<&Rank>, joined: bool) -> Glare {
    match own {
        // Nobody knows of ours: there is nothing to disagree about.
        OwnCall::Preparing => Glare::Join,
        OwnCall::Starting => Glare::Wait,
        OwnCall::Joined { heard: false } => Glare::Wait,
        OwnCall::Joined { heard: true } => Glare::ShowIn,
        // Its starter will not leave whoever is in it.
        OwnCall::Alone if joined => Glare::Join,
        OwnCall::Alone if theirs.is_some_and(|theirs| theirs.before(ours)) => Glare::Join,
        OwnCall::Alone => Glare::Wait,
    }
}

#[cfg(test)]
#[path = "groupglare_tests.rs"]
mod tests;
