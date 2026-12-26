//! A device that was off for longer than the relay keeps what waits for it, or for which more came
//! than that, has missed something, and nobody tells it so: it has to notice by itself.

use super::*;

/// A little less than what the relay keeps things for (30 days).
const LONG_SECS: u64 = 29 * 24 * 3600;

/// So much at once was all the relay keeps for one device, or nearly: older ones may have gone.
const PLENTY: usize = 1_900;

/// …which is said once in this time, however often it is so.
const NOT_AGAIN_SECS: u64 = 24 * 3600;

impl History {
    /// This device has everything the relay had for it: `came` messages, since it connected.
    /// Some: there may have been more, and it was last here then (unix seconds).
    pub fn back_again(&mut self, came: usize, now: u64) -> Option<u64> {
        let before = std::mem::replace(&mut self.last_here, now);
        let long = now.saturating_sub(before) > LONG_SECS;
        let full = came >= PLENTY && now.saturating_sub(self.was_full) > NOT_AGAIN_SECS;
        if full {
            self.was_full = now;
        }
        (before > 0 && (long || full)).then_some(before)
    }

    /// It is connected, has had what waited for it ([`back_again`](Self::back_again)), and
    /// something came in just now.
    pub fn still_here(&mut self, now: u64) {
        self.last_here = self.last_here.max(now);
    }

    /// It has missed what came since `since`, and cannot ask for it yet: it does as soon as one of
    /// our devices answers that has it ([`whom_to_ask`](Self::whom_to_ask)).
    pub fn note_missed(&mut self, since: u64) {
        if !self.has_other_devices() {
            return;
        }
        self.missed = Some(self.missed.map_or(since, |before| before.min(since)));
        self.answered_by = None;
    }

    /// Our device `device` has answered what was asked of all of them, so it is there.
    pub(super) fn answered(&mut self, device: &str) {
        // (A linked one has it from the primary; the primary takes it from one it gave a key to with
        // the password, and only if it is sealed with that: `asking`.)
        let has_it = match self.is_primary_device() {
            true => self.key_shared_with(device).is_some(),
            false => self.self_primary_key() == Some(device),
        };
        if self.missed.is_some() && has_it && self.answered_by.is_none() {
            self.answered_by = Some(device.to_string());
        }
    }

    /// Something was missed, and the device with this key is there to give it: since when. Once.
    pub fn whom_to_ask(&mut self) -> Option<(String, u64)> {
        let device = self.answered_by.take()?;
        Some((device, self.missed.take()?))
    }

    /// The device `sender` says that its account's list has the number `seq` now: the name to look it
    /// up by, if the one here is older.
    pub fn older_list_of(&self, sender: &str, seq: u64) -> Option<&str> {
        let account = self.attribute_device(sender);
        // (The list under a name they had before stays as it was: it is the present one that
        // counts.)
        let now = self.username_for_peer(&account);
        let theirs = |(_, r): &(&String, &RosterPin)| r.primary_key == account;
        let lists = self.contact_rosters.iter().filter(theirs);
        let (name, list) = lists.max_by_key(|(name, r)| (now.as_ref() == Some(name), r.seq))?;
        (list.seq < seq).then_some(name.as_str())
    }

    /// It may have missed what was set on our other devices: they are asked for what they have, and
    /// told what is set here. False: there are none.
    pub fn ask_what_is_set(&mut self) -> bool {
        if !self.has_other_devices() {
            return false;
        }
        let slots = self.settings_to_tell();
        self.ask_for_settings(slots);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 24 * 3600;

    #[test]
    fn a_device_that_was_away_too_long_notices() {
        let mut h = History::new();
        assert_eq!(h.back_again(0, 100 * DAY), None, "it is new");
        assert_eq!(h.back_again(0, 128 * DAY), None);
        assert_eq!(h.back_again(0, 158 * DAY), Some(128 * DAY));
        assert_eq!(h.back_again(0, 158 * DAY), None, "once");
        // It was on all the time.
        h.still_here(200 * DAY);
        assert_eq!(h.back_again(3, 201 * DAY), None);
        // A clock that goes back is no absence.
        assert_eq!(h.back_again(0, 10 * DAY), None);
    }

    #[test]
    fn a_device_for_which_too_much_came_notices() {
        let mut h = History::new();
        h.back_again(0, 100 * DAY);
        assert_eq!(h.back_again(1_500, 103 * DAY), None);
        assert_eq!(h.back_again(2_000, 110 * DAY), Some(103 * DAY));
        assert_eq!(h.back_again(2_000, 110 * DAY + 60), None, "not again");
        assert!(h.back_again(2_000, 112 * DAY).is_some());
    }

    /// When it was last here is written down; a history without that is a new device's.
    #[test]
    fn it_is_known_after_a_restart() {
        let mut h = History::new();
        let kept = serde_json::to_value(&h).unwrap();
        assert!(kept.get("last_here").is_none());
        h.back_again(0, 100 * DAY);
        let kept = serde_json::to_string(&h).unwrap();
        let mut h: History = serde_json::from_str(&kept).unwrap();
        assert_eq!(h.back_again(0, 140 * DAY), Some(100 * DAY));
    }

    /// They had another name, and the list from then is still here: the present one counts.
    #[test]
    fn a_contact_with_two_names_is_looked_up_by_the_present_one() {
        for _ in 0..40 {
            let mut h = History::new();
            h.pin_contact("maya", "maya-key", false);
            for (name, seq) in [("may", 1), ("maya", 4)] {
                h.pin_roster(name, 0, seq, "maya-key", Vec::new()).unwrap();
            }
            assert_eq!(h.older_list_of("maya-key", 5), Some("maya"));
            assert_eq!(h.older_list_of("maya-key", 4), None);
        }
    }
}
