//! A new list of who is in a group.
//!
//! The list is an epoch signed by the group's admin (`client_core::GroupMembershipEpoch`), one
//! following the other. Whatever makes one on this device hands it on here and nowhere else: it
//! must be on record before anybody has it, or this device would forget what it signed and sign
//! another with the same number.

use crate::*;

/// `epoch` was signed on this device: adopt it, say `line` in the group's thread, and put it down
/// for every device of everybody who was in the group and everybody who is by it — whoever was
/// taken off hears of that too.
///
/// Nothing is written or sent by this: call it in [`super::group_news::change`], which does
/// both.
pub(crate) fn hand_on(
    s: &mut Session,
    epoch: &client_core::GroupMembershipEpoch,
    line: Option<&str>,
) -> Result<(), String> {
    let now = now_secs();
    s.history
        .hand_on_epoch(epoch, now)
        .map_err(|e| format!("the group's members have changed meanwhile — try again ({e})"))?;
    if let Some(line) = line {
        s.history.record_group_system(&epoch.group_id, line, now);
    }
    Ok(())
}
