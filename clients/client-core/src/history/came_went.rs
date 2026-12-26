//! The lines in a group's thread that say whom its admin added and removed.
//!
//! Each device writes them itself, as it takes a new list of the group's members: they are what the
//! list changed there. So somebody who left by themselves, and was taken out as that was heard, has
//! "… left the group" and no second line as the admin's next list comes without them; and a list
//! that crossed their leave adds nobody. A line has the number of its list and whom it is about in
//! its id: it is the same line on every device, and stays one line when histories are joined
//! (`taking`).

use super::*;

const ADDED: &str = " was added";
const REMOVED: &str = " was removed";
const WE_REMOVED: &str = "You removed ";
/// A leave and a list without whoever left arrive at most this far apart.
const CROSSED_SECS: u64 = 600;

/// The end of the id of every line about the member with the key `key`.
fn about(key: &str) -> String {
    let key = key.chars().filter(char::is_ascii_alphanumeric).take(16);
    format!("-{}", key.collect::<String>())
}

impl History {
    /// This device just took `epoch`, which followed a list that `by_us` (an account of ours)
    /// signs the successors of; `before` is who was in the group until then.
    pub(super) fn say_who_came_and_went(
        &mut self,
        epoch: &GroupEpoch,
        before: &[GroupMember],
        by_us: bool,
        now: u64,
    ) {
        let group_id = &epoch.group_id;
        let Some(g) = self.groups.get(group_id).filter(|_| !before.is_empty()) else {
            return;
        };
        let known = |m: &GroupMember, among: &[GroupMember]| {
            among.iter().any(|b| {
                b.username == m.username
                    || self.same_account(&b.identity_key, &m.identity_key)
                    || self.same_account(&m.identity_key, &b.identity_key)
            })
        };
        let of_others = |m: &&GroupMember| !self.has_our_key(m) && !m.username.is_empty();
        let went = before.iter().filter(of_others);
        let went = went.filter(|m| !known(m, &g.members)).map(|m| {
            let line = match by_us {
                true => format!("{WE_REMOVED}{}", m.username),
                false => format!("{}{REMOVED}", m.username),
            };
            (epoch.seq, m, line)
        });
        let came = g.members.iter().filter(of_others);
        let came = came.filter(|m| !known(m, before)).map(|m| {
            let line = match by_us {
                true => format!("You added {}", m.username),
                false => format!("{}{ADDED}", m.username),
            };
            let since = g.let_in.get(&m.identity_key).copied();
            (since.unwrap_or(epoch.seq), m, line)
        });
        let lines: Vec<(String, String)> = went
            .chain(came)
            .map(|(seq, m, line)| (format!("sys-list{seq}{}", about(&m.identity_key)), line))
            // (The thread of another device of ours may have been taken before the list came.)
            .filter(|(id, _)| !g.messages.iter().any(|m| m.msg_id == *id))
            .collect();
        for (id, line) in lines {
            self.record_group_line(group_id, id, &line, now);
        }
    }

    /// Whoever had the key `key` in `group_id` says that they left, and the list without them was
    /// here first: that is what the line about them says then. (Only for a line just written: whoever
    /// was removed does not get to put it otherwise later.)
    pub(super) fn went_by_themselves(&mut self, group_id: &str, key: &str, now: u64) {
        let Some(g) = self.groups.get_mut(group_id) else {
            return;
        };
        let theirs = about(key);
        let line = g
            .messages
            .iter_mut()
            .rfind(|m| m.system && m.msg_id.starts_with("sys-list") && m.msg_id.ends_with(&theirs));
        let Some(line) = line.filter(|m| now.abs_diff(m.sent_at) <= CROSSED_SECS) else {
            return;
        };
        let name = line.body.strip_suffix(REMOVED);
        if let Some(name) = name.or_else(|| line.body.strip_prefix(WE_REMOVED)) {
            line.body = format!("{name} left the group");
        }
    }
}

#[cfg(test)]
#[path = "came_went_tests.rs"]
mod tests;
