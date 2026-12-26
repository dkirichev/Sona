//! What one of our devices tells the others beside messages: what was set there (see `own_settings`),
//! the lines its calls left, which of the messages it sent have arrived, and, from the primary, which
//! device is one of ours no more.

use super::*;

/// The longest line a call leaves, in bytes.
const MAX_CALL_LINE: usize = 256;

/// Everything of the kind goes in this. One part that a later version adds is passed over by this
/// one, as the whole is by v0.1.75 and before.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnNews {
    /// What the user set there.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "those_known"
    )]
    pub set: Vec<SetAt>,
    /// …and the others are to say what they have.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ask: bool,
    /// Calls that ended there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<CallLine>,
    /// Messages sent from there that reached their recipient. Who receives one tells the device
    /// that sent it, and no other.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delivered: Vec<Delivered>,
    /// This is all there is to `ask`: whoever asked knows by it that this device is there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub answer: bool,
    /// Devices were unlinked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unlinked: Option<Unlinked>,
}

/// Devices the primary took off our list: said to the others by itself, beside the list they look up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unlinked {
    /// The number of the first list without them.
    pub seq: u64,
    /// Their identity keys.
    pub devices: Vec<String>,
}

/// The line a call left in the thread of a contact or group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallLine {
    pub convo: String,
    pub text: String,
    pub at: u64,
}

/// Messages of ours to the contact `convo` that have arrived.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivered {
    pub convo: String,
    pub ids: Vec<String>,
}

impl OwnNews {
    /// Is that of nothing but messages that arrived?
    pub fn only_arrived(&self) -> bool {
        self.set.is_empty() && !self.ask && self.calls.is_empty() && self.unlinked.is_none()
    }
}

impl History {
    /// Another device tells `news`: taken in if it is one of ours.
    pub(super) fn news_from_own_device(&mut self, device: &str, news: &OwnNews) {
        if !self.is_own_device(device) {
            return;
        }
        if let Some(gone) = &news.unlinked {
            self.unlinked_by_primary(device, gone);
        }
        self.settings_from_own_device(device, &news.set, news.ask);
        if news.answer {
            self.answered(device);
        }
        for call in &news.calls {
            self.call_from_own_device(device, call);
        }
        for d in &news.delivered {
            let convo = self.thread_of(&d.convo);
            self.arrived(&convo, &d.ids);
        }
    }

    /// The user looked at the requests there are: none is new any more.
    pub fn requests_seen_here(&mut self) {
        let new = |p: &&ContactPin| p.request.as_ref().is_some_and(|r| !r.seen);
        let seen = self.contacts.values().filter(new);
        let seen: Vec<String> = seen.map(|p| p.identity_key.clone()).collect();
        self.mark_requests_seen();
        for of in seen {
            self.set_here(OwnSetting::RequestSeen { of });
        }
    }

    /// Whether read receipts are sent and typing is shown, if that was ever set on any of our
    /// devices.
    pub fn person_shows(&self) -> (Option<bool>, Option<bool>) {
        let on = |slot: &str| match self.setting(slot).map(|s| &s.set) {
            Some(OwnSetting::Receipts { on } | OwnSetting::Typing { on }) => Some(*on),
            _ => None,
        };
        (on("receipts "), on("typing "))
    }

    /// `device` says that `gone` were unlinked. Only the primary can do that, and all it does here is
    /// take devices away: one that is new is learnt from the list itself, with its proofs.
    fn unlinked_by_primary(&mut self, device: &str, gone: &Unlinked) {
        if self.self_primary_key() != Some(device) || self.is_primary_device() {
            return;
        }
        // (Under each name we had, as far as that list, or a later one, is not here.)
        let lists = self.contact_rosters.iter();
        let ours = lists.filter(|(_, r)| r.primary_key == device && r.seq < gone.seq);
        let ours: Vec<_> = ours.map(|(name, r)| (name.clone(), r.clone())).collect();
        for (username, list) in ours {
            let mut devices = list.devices;
            devices.retain(|d| !gone.devices.contains(&d.identity_key));
            // (By its number: a list from before it does not bring them back.)
            let _ = self.pin_roster(&username, list.binding_seq, gone.seq, device, devices);
        }
    }

    /// A call ended on another device of ours: its line, if it is not here yet.
    fn call_from_own_device(&mut self, device: &str, call: &CallLine) {
        if call.text.len() > MAX_CALL_LINE {
            return;
        }
        let in_group = self.groups.contains_key(&call.convo);
        let convo = match in_group {
            true => call.convo.clone(),
            false => self.thread_of(&call.convo),
        };
        let id = format!("call-{}-{device}", call.at);
        let here = match in_group {
            true => self.group_message(&convo, &id).is_some(),
            false => !self.knows_convo(&convo) || self.message(&convo, &id).is_some(),
        };
        if here {
            return;
        }
        match in_group {
            true => self.record_group_call_event(&convo, &call.text, call.at),
            false => self.record_call_event(&convo, &call.text, call.at),
        }
        let thread = match self.groups.get_mut(&convo) {
            Some(g) => Some(&mut g.messages),
            None => self.conversations.get_mut(&convo).map(|c| &mut c.messages),
        };
        if let Some(line) = thread.and_then(|t| t.last_mut()) {
            line.msg_id = id;
        }
    }

    /// Our messages `ids` to `convo` have reached them.
    fn arrived(&mut self, convo: &str, ids: &[String]) {
        let ids: HashSet<&str> = ids.iter().map(String::as_str).collect();
        let thread = self.conversations.get_mut(convo);
        let messages = thread.into_iter().flat_map(|c| &mut c.messages);
        for m in messages.filter(|m| m.direction == Direction::Outgoing) {
            if ids.contains(m.msg_id.as_str()) {
                m.status = m.status.max(DeliveryStatus::Delivered);
            }
        }
    }

    /// `event`, not applied yet, says that messages of ours have arrived: those of which it is
    /// news here, for our other devices ([`crate::Client::place_for_our_others`]).
    pub fn first_heard_arrived(&self, event: &InboundEvent) -> Option<Delivered> {
        let InboundEvent::Receipt {
            sender_identity_key: device,
            ids,
            seen: false,
        } = event
        else {
            return None;
        };
        if !self.has_other_devices() {
            return None;
        }
        let convo = self.attribute_device(device);
        let ids: HashSet<&str> = ids.iter().map(String::as_str).collect();
        let sent = |m: &&StoredMessage| {
            m.direction == Direction::Outgoing && m.status < DeliveryStatus::Delivered
        };
        let messages = self.messages(&convo).iter().rev().filter(sent);
        let news = messages.filter(|m| ids.contains(m.msg_id.as_str()));
        let ids: Vec<String> = news.map(|m| m.msg_id.clone()).collect();
        (!ids.is_empty()).then_some(Delivered { convo, ids })
    }
}
