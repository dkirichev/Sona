//! A missed call written down after the fact.

use super::History;

impl History {
    /// Record the call-outcome chip `text` for a call that rang at `at`, some time ago: with
    /// that time, and above what reached the conversation (a contact's key or a group's id)
    /// since. See [`History::record_call_event`] for one that has just ended.
    pub fn record_past_call(&mut self, convo: &str, group: bool, text: &str, at: u64) {
        if group {
            self.record_group_call_event(convo, text, at);
        } else {
            self.record_call_event(convo, text, at);
        }
        let messages = match group {
            true => self.groups.get_mut(convo).map(|g| &mut g.messages),
            false => self.conversations.get_mut(convo).map(|c| &mut c.messages),
        };
        // (No such group any more: nothing was recorded.)
        let Some((messages, chip)) = messages.and_then(|m| m.pop().map(|chip| (m, chip))) else {
            return;
        };
        let since = messages.iter().rev().take_while(|m| m.arrived_at() > at);
        let place = messages.len() - since.count();
        messages.insert(place, chip);
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;

    fn bodies(h: &History) -> Vec<(&str, u64)> {
        h.messages("bob")
            .iter()
            .map(|m| (m.body.as_str(), m.sent_at))
            .collect()
    }

    #[test]
    fn a_call_missed_a_while_ago_goes_where_it_rang() {
        let mut h = History::new();
        h.record("bob", Direction::Outgoing, "a", "before", 1_000);
        h.record("bob", Direction::Outgoing, "b", "after", 1_100);
        h.record_past_call("bob", false, "missed", 1_050);
        assert_eq!(
            bodies(&h),
            [("before", 1_000), ("missed", 1_050), ("after", 1_100)]
        );
        // Nothing since: at the end, as one that has just ended.
        h.record_past_call("bob", false, "missed again", 1_200);
        assert_eq!(bodies(&h).last(), Some(&("missed again", 1_200)));
        // The first thing said here, and a group this device is no longer in.
        h.record_past_call("carol", false, "missed", 5);
        assert_eq!(h.messages("carol").len(), 1);
        h.record_past_call("no such group", true, "missed", 5);
    }
}
