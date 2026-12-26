//! What the user sets on one of their devices and is to find on all of them: a chat muted, pinned,
//! archived or marked unread, a nickname, somebody blocked, a safety number compared, a request
//! answered, a chat deleted, the settings that are the person's and not the device's.
//!
//! Each such thing is a [`OwnSetting`], and what stands of it is written down with when it was set and
//! on which device ([`SetAt`]). Our other devices are told ([`History::note_news`]), and of two that
//! say something else the later one stands, whichever arrives last. A change made with another one
//! in view is always the later of the two; only between two that did not know of each other do the
//! clocks of two devices decide, and at the same moment the device's id. That is an order, not the
//! truth, and an order is all it takes for them to end alike.
//!
//! One that comes before the contact or the group it is about waits for them.
//!
//! A device that begins to know of this ([`History::begin_settings`]: the first unlock with it, or
//! a device just linked) says what it has and asks the others for all they have. What it had before,
//! with no time to it, counts for less than anything set since; and what could keep somebody from
//! being heard (muted, archived, blocked on one device only) is left as it is on each.
//!
//! A build that does not know this list ignores it, and drops it when it writes the history: what is
//! set is with the contacts and groups all the same.

use super::model::those_known;
use super::*;

#[path = "own_picture.rs"]
mod picture;

/// How many things are kept, over all; the ones set longest ago are forgotten first.
const KEPT: usize = 4096;
/// How long a deleted chat is remembered. (Longer than the relay keeps a message: a device that was
/// away for longer than that asks for what is set.)
const GONE_SECS: u64 = 365 * 24 * 3600;
/// The longest nickname that is taken from another device, in bytes.
const MAX_NICKNAME: usize = 512;
/// How many messages read on another device before they came here are kept, and how long.
const READ_KEPT: usize = 2000;
const READ_SECS: u64 = 24 * 3600;

/// One thing the user set. `of`: the contact it is about, by their account's identity key, or the
/// group, by its id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "what", rename_all = "snake_case")]
pub enum OwnSetting {
    Nickname {
        of: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Until when (unix seconds); `None`: not.
    Muted {
        of: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<u64>,
    },
    /// At the top of the chat list.
    Pinned {
        of: String,
        on: bool,
    },
    Archived {
        of: String,
        on: bool,
    },
    /// Marked unread by hand.
    Unread {
        of: String,
        on: bool,
    },
    /// `name`: whom, where they are not a contact yet. Without one it is somebody who asked and was
    /// turned down.
    Blocked {
        of: String,
        on: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// The safety number of this very key was compared.
    Verified {
        of: String,
        on: bool,
    },
    /// In the address book, under this name (a request of theirs is accepted) — or no longer, and
    /// the conversation is deleted, as far as `upto`.
    Contact {
        of: String,
        on: bool,
        #[serde(default)]
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        upto: Option<Upto>,
    },
    /// The group is deleted from our devices.
    GroupGone {
        of: String,
        /// The last list of its members that was there…
        #[serde(default, skip_serializing_if = "Option::is_none")]
        list: Option<u64>,
        /// …and we have left the group: a list signed before that was heard does not bring it back.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        left: bool,
    },
    /// Their request was looked at, and is not new any more.
    RequestSeen {
        of: String,
    },
    /// Read receipts are sent.
    Receipts {
        on: bool,
    },
    /// Others see us type.
    Typing {
        on: bool,
    },
    /// Strangers ask first, and whether what they write comes along with it.
    Requests {
        on: bool,
        text: bool,
    },
    /// How long messages stay in the conversation with a contact: the one thing here that the contact
    /// sets as well, so theirs is written down too. (Told as `Timer` and `SelfTimer`.)
    Timer {
        of: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        secs: Option<u64>,
    },
    /// How long notes to self stay. (Told by a message of its own as well, which v0.1.75 and
    /// before read; this says whose stands.)
    NotesTimer {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        secs: Option<u64>,
    },
}

impl OwnSetting {
    /// What it is about; empty: the account.
    pub fn of(&self) -> &str {
        match self {
            OwnSetting::Nickname { of, .. }
            | OwnSetting::Muted { of, .. }
            | OwnSetting::Pinned { of, .. }
            | OwnSetting::Archived { of, .. }
            | OwnSetting::Unread { of, .. }
            | OwnSetting::Blocked { of, .. }
            | OwnSetting::Verified { of, .. }
            | OwnSetting::Contact { of, .. }
            | OwnSetting::GroupGone { of, .. }
            | OwnSetting::Timer { of, .. }
            | OwnSetting::RequestSeen { of } => of,
            OwnSetting::Receipts { .. }
            | OwnSetting::Typing { .. }
            | OwnSetting::Requests { .. }
            | OwnSetting::NotesTimer { .. } => "",
        }
    }

    /// The name of the place it takes: of two for the same place one stands.
    pub(crate) fn slot(&self) -> String {
        format!("{} {}", self.what(), self.of())
    }

    fn is_in(&self, slot: &str) -> bool {
        slot.split_once(' ') == Some((self.what(), self.of()))
    }

    fn what(&self) -> &'static str {
        match self {
            OwnSetting::Nickname { .. } => "nickname",
            OwnSetting::Muted { .. } => "muted",
            OwnSetting::Pinned { .. } => "pinned",
            OwnSetting::Archived { .. } => "archived",
            OwnSetting::Unread { .. } => "unread",
            OwnSetting::Blocked { .. } => "blocked",
            OwnSetting::Verified { .. } => "verified",
            OwnSetting::Contact { .. } => "contact",
            OwnSetting::GroupGone { .. } => "group_gone",
            OwnSetting::RequestSeen { .. } => "request_seen",
            OwnSetting::Receipts { .. } => "receipts",
            OwnSetting::Typing { .. } => "typing",
            OwnSetting::Requests { .. } => "requests",
            OwnSetting::Timer { .. } => "timer",
            OwnSetting::NotesTimer { .. } => "notes_timer",
        }
    }

    /// Is it that a conversation or a group was deleted?
    fn is_deletion(&self) -> bool {
        matches!(
            self,
            OwnSetting::Contact { on: false, .. } | OwnSetting::GroupGone { .. }
        )
    }

    /// The same about `to`.
    fn about(mut self, to: &str) -> Self {
        match &mut self {
            OwnSetting::Nickname { of, .. }
            | OwnSetting::Muted { of, .. }
            | OwnSetting::Pinned { of, .. }
            | OwnSetting::Archived { of, .. }
            | OwnSetting::Unread { of, .. }
            | OwnSetting::Blocked { of, .. }
            | OwnSetting::Verified { of, .. }
            | OwnSetting::Contact { of, .. }
            | OwnSetting::GroupGone { of, .. }
            | OwnSetting::Timer { of, .. }
            | OwnSetting::RequestSeen { of } => *of = to.to_string(),
            OwnSetting::Receipts { .. }
            | OwnSetting::Typing { .. }
            | OwnSetting::Requests { .. }
            | OwnSetting::NotesTimer { .. } => {}
        }
        self
    }

    /// Is everything in it as long as it can be?
    fn fits(&self) -> bool {
        let named = |name: &str| name.len() <= changes::MAX_ID;
        named(self.of())
            && match self {
                OwnSetting::Nickname { name, .. } => {
                    name.as_ref().is_none_or(|n| n.len() <= MAX_NICKNAME)
                }
                OwnSetting::Blocked { name, .. } => name.as_deref().is_none_or(named),
                OwnSetting::Contact { name, .. } => named(name),
                _ => true,
            }
    }
}

/// A setting, and when it was made on which of our devices: the greater of two is the one that
/// stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetAt {
    #[serde(flatten)]
    pub set: OwnSetting,
    /// Milliseconds since 1970 on that device's clock, or just after what it replaced.
    pub at: u64,
    /// That device's id.
    pub by: String,
}

impl SetAt {
    fn stands_over(&self, other: &Self) -> bool {
        (self.at, &self.by) > (other.at, &other.by)
    }
}

/// What stands of one thing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Kept {
    #[serde(flatten)]
    it: SetAt,
    /// Whom or what it is about is not here yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    waits: bool,
}

/// What the history keeps of all this.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Settings {
    /// (One of a kind that a later version knows is passed over: a history that does not parse
    /// opens as an empty one.)
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "those_known"
    )]
    kept: Vec<Kept>,
    /// This device has asked the others for theirs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    begun: bool,
    /// Messages that were read on another of our devices and are not here yet, and since when.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    read: Vec<(String, u64)>,
    /// When our picture was set, and on which device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    picture: Option<(u64, String)>,
    /// What came from another device and stands now, for the shell. In memory only.
    #[serde(skip)]
    adopted: Vec<OwnSetting>,
}

impl Settings {
    pub(super) fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    fn get(&self, slot: &str) -> Option<&Kept> {
        self.kept.iter().find(|k| k.it.set.is_in(slot))
    }

    fn keep(&mut self, it: SetAt, waits: bool) {
        let slot = it.set.slot();
        // (A request that is answered is not one to have been seen.)
        let answered = matches!(
            it.set,
            OwnSetting::Contact { .. } | OwnSetting::Blocked { .. }
        );
        let seen =
            |s: &OwnSetting| matches!(s, OwnSetting::RequestSeen { of } if of == it.set.of());
        self.kept
            .retain(|k| !(k.it.set.is_in(&slot) || answered && seen(&k.it.set)));
        if self.kept.len() >= KEPT {
            self.kept.remove(0);
        }
        self.kept.push(Kept { it, waits });
    }

    /// The conversation or group `of` was deleted at `at`: nothing that was set for it before
    /// stands.
    fn forget(&mut self, of: &str, at: u64) {
        self.kept.retain(|k| {
            let s = &k.it.set;
            let itself = matches!(s, OwnSetting::Contact { .. } | OwnSetting::GroupGone { .. });
            s.of() != of || k.it.at > at || itself
        });
    }

    /// `it` stands in its place again, or nothing does.
    pub(super) fn put_back(&mut self, slot: &str, it: Option<SetAt>) {
        self.kept.retain(|k| !k.it.set.is_in(slot));
        self.kept.extend(it.map(|it| Kept { it, waits: false }));
    }

    /// Deletions so long ago that nobody is still to hear of them are forgotten.
    fn forget_old_deletions(&mut self, now: u64) {
        self.kept.retain(|k| {
            let old = k.it.at.saturating_add(GONE_SECS * 1000) < now;
            !(old && k.it.set.is_deletion())
        });
    }

    /// When the contact or group `of` was deleted, if it was.
    pub(super) fn gone_at(&self, of: &str) -> Option<u64> {
        let its = |k: &&Kept| k.it.set.is_deletion() && k.it.set.of() == of;
        self.kept.iter().find(its).map(|k| k.it.at)
    }

    /// It goes to another device with the history: what this one alone has to do stays behind.
    pub(super) fn hand_over(&mut self) {
        self.begun = false;
        self.read.clear();
        self.adopted.clear();
    }
}

pub(super) fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Everything that is set for a contact, as their pin has it.
fn of_pin(pin: &ContactPin, username: &str) -> [OwnSetting; 7] {
    let of = || pin.identity_key.clone();
    [
        OwnSetting::Nickname {
            of: of(),
            name: pin.nickname.clone(),
        },
        OwnSetting::Muted {
            of: of(),
            until: pin.muted_until,
        },
        OwnSetting::Pinned {
            of: of(),
            on: pin.pinned,
        },
        OwnSetting::Archived {
            of: of(),
            on: pin.archived,
        },
        OwnSetting::Unread {
            of: of(),
            on: pin.unread,
        },
        OwnSetting::Blocked {
            of: of(),
            on: pin.blocked,
            name: (username != pin.identity_key).then(|| username.to_string()),
        },
        OwnSetting::Verified {
            of: of(),
            on: pin.verified,
        },
    ]
}

/// Everything that is set for a group.
fn of_group(id: &str, g: &GroupRecord) -> [OwnSetting; 4] {
    let of = || id.to_string();
    [
        OwnSetting::Muted {
            of: of(),
            until: g.muted_until,
        },
        OwnSetting::Pinned {
            of: of(),
            on: g.pinned,
        },
        OwnSetting::Archived {
            of: of(),
            on: g.archived,
        },
        OwnSetting::Unread {
            of: of(),
            on: g.unread,
        },
    ]
}

impl History {
    // ── Set here ─────────────────────────────────────────────────────────────

    /// The user sets something for the contact `username` here: `f` does it, and our other devices
    /// are told what it changed. False: there is no such contact.
    pub fn set_for_contact(&mut self, username: &str, f: impl FnOnce(&mut ContactPin)) -> bool {
        let Some(pin) = self.contacts.get_mut(username) else {
            return false;
        };
        let before = of_pin(pin, username);
        f(pin);
        let after = of_pin(pin, username);
        self.set_what_changed(before, after);
        true
    }

    /// [`set_for_contact`](Self::set_for_contact) for a group.
    pub fn set_for_group(&mut self, group_id: &str, f: impl FnOnce(&mut GroupRecord)) -> bool {
        let Some(g) = self.groups.get_mut(group_id) else {
            return false;
        };
        let before = of_group(group_id, g);
        f(g);
        let after = of_group(group_id, g);
        self.set_what_changed(before, after);
        true
    }

    fn set_what_changed<const N: usize>(
        &mut self,
        before: [OwnSetting; N],
        after: [OwnSetting; N],
    ) {
        for (was, is) in before.into_iter().zip(after) {
            if was != is {
                self.set_here(is);
            }
        }
    }

    /// The user set `set` here (it is done already): it is written down, and our other devices are
    /// told.
    pub fn set_here(&mut self, set: OwnSetting) {
        let slot = self.set_down(set);
        if self.has_other_devices() {
            self.tell_of_setting(slot);
        }
    }

    /// Write down that `set` stands, from now. Its place.
    pub(super) fn set_down(&mut self, set: OwnSetting) -> String {
        let slot = set.slot();
        let last = self.own_settings.get(&slot).map_or(0, |k| k.it.at);
        let gone = self.own_settings.gone_at(set.of()).unwrap_or(0);
        let it = SetAt {
            set,
            at: unix_now_ms().max(last.max(gone).saturating_add(1)),
            by: self.self_device_id(),
        };
        self.own_settings.keep(it, false);
        slot
    }

    /// `username`, whose key is `peer`, is a contact now by the user's own hand: a chat with them
    /// was opened, or their request accepted. (If they had asked and the user looked them up by
    /// name instead, that is an answer too.)
    pub fn contact_added_here(&mut self, username: &str, peer: &str) {
        self.accept_request_for_key(peer);
        self.set_here(OwnSetting::Contact {
            of: peer.to_string(),
            on: true,
            name: username.to_string(),
            upto: None,
        });
    }

    /// The user deleted the conversation with `peer` here (`upto`: what it held,
    /// [`conversation_upto`](Self::conversation_upto)), and the contact with it, or turned down
    /// their request.
    pub fn contact_deleted_here(&mut self, username: &str, peer: &str, upto: Upto) {
        self.deleted_here(OwnSetting::Contact {
            of: peer.to_string(),
            on: false,
            name: username.to_string(),
            upto: Some(upto),
        });
    }

    /// The user deletes the group from their devices.
    pub fn delete_group_here(&mut self, group_id: &str) {
        let list = self.list_of(group_id);
        self.delete_group(group_id);
        self.deleted_here(OwnSetting::GroupGone {
            of: group_id.to_string(),
            list,
            left: self.has_left(group_id),
        });
    }

    fn deleted_here(&mut self, set: OwnSetting) {
        let of = set.of().to_string();
        self.own_settings.forget_old_deletions(unix_now_ms());
        self.set_here(set);
        let at = self.own_settings.gone_at(&of).unwrap_or_default();
        self.own_settings.forget(&of, at);
    }

    /// Everything that is set, by its place, for a device that asks. (Not that something was
    /// deleted which is there again, nor a timer that a device of v0.1.75 has changed since.)
    pub(super) fn settings_to_tell(&self) -> Vec<String> {
        let is_back = |s: &OwnSetting| {
            self.groups.contains_key(s.of())
                || self.conversations.contains_key(s.of())
                || self.contacts.values().any(|p| p.identity_key == s.of())
        };
        let kept = self.own_settings.kept.iter().map(|k| &k.it.set);
        let timer = self.timer(crate::NOTE_TO_SELF_PEER);
        let changed =
            |s: &OwnSetting| matches!(s, OwnSetting::NotesTimer { secs } if *secs != timer);
        let kept = kept.filter(|s| !(changed(s) || s.is_deletion() && is_back(s)));
        kept.map(OwnSetting::slot).collect()
    }

    // ── Set on another of our devices ────────────────────────────────────────

    /// What another device of ours says is set.
    pub(super) fn settings_from_own_device(&mut self, device: &str, set: &[SetAt], ask: bool) {
        for it in set {
            self.adopt_setting(it.clone());
        }
        if ask {
            let slots = self.settings_to_tell();
            self.tell_settings_to(device, slots);
        }
    }

    /// `it` stands, unless something later does.
    pub(super) fn adopt_setting(&mut self, mut it: SetAt) {
        if !it.set.fits() || it.by.len() > changes::MAX_ID {
            return;
        }
        // (A number that was compared is that of one key, whoever goes on under another.)
        if !matches!(it.set, OwnSetting::Verified { .. }) && !it.set.of().is_empty() {
            let of = self.thread_of(it.set.of());
            it.set = it.set.about(&of);
        }
        let of = it.set.of().to_string();
        if self
            .own_settings
            .gone_at(&of)
            .is_some_and(|gone| it.at < gone)
        {
            return;
        }
        let here = self.own_settings.get(&it.set.slot());
        if let Some(k) = here.filter(|k| !it.stands_over(&k.it)) {
            // (The message before this one has set it.)
            match k.it.set.clone() {
                OwnSetting::NotesTimer { secs } => self.set_timer(crate::NOTE_TO_SELF_PEER, secs),
                OwnSetting::Timer { secs, .. } if self.conversations.contains_key(&of) => {
                    self.set_timer(&of, secs);
                }
                _ => {}
            }
            return;
        }
        if it.set.is_deletion() {
            self.own_settings.forget(&of, it.at);
        }
        let done = self.put(&it.set);
        if let (OwnSetting::GroupGone { .. }, Some(g)) = (&it.set, self.groups.get_mut(&of)) {
            // (We are in it again: what was in it until then is deleted all the same.)
            g.messages.retain(|m| m.received_at > it.at / 1000);
        }
        if done {
            self.own_settings.adopted.push(it.set.clone());
        }
        self.own_settings.keep(it, !done);
    }

    /// Do what `set` says. False: whom it is about is not here (yet).
    fn put(&mut self, set: &OwnSetting) -> bool {
        match set {
            // The shell's.
            OwnSetting::Receipts { .. } | OwnSetting::Typing { .. } => return true,
            OwnSetting::Requests { on, text } => {
                self.set_request_prefs(*on, *text);
                return true;
            }
            OwnSetting::NotesTimer { secs } => {
                self.set_timer(crate::NOTE_TO_SELF_PEER, *secs);
                return true;
            }
            OwnSetting::Timer { of, secs } => {
                let here = self.conversations.contains_key(of)
                    || self.contacts.values().any(|p| p.identity_key == *of);
                if here {
                    self.set_timer(of, *secs);
                }
                return here;
            }
            OwnSetting::GroupGone { of, list, left } => {
                self.group_gone_elsewhere(of, *list, *left);
                return true;
            }
            OwnSetting::Contact { of, on, name, upto } => {
                return match on {
                    true => self.contact_added_elsewhere(of, name),
                    false => {
                        self.contact_deleted_elsewhere(of, upto.as_ref());
                        true
                    }
                }
            }
            OwnSetting::RequestSeen { of } => {
                let of = |p: &&mut ContactPin| p.identity_key == *of;
                let its = self.contacts.values_mut().find(of);
                return match its.map(|p| p.request.as_mut()) {
                    None => false,
                    Some(request) => {
                        request.into_iter().for_each(|r| r.seen = true);
                        true
                    }
                };
            }
            _ => {}
        }
        if let Some(g) = self.groups.get_mut(set.of()) {
            match set {
                OwnSetting::Muted { until, .. } => g.muted_until = *until,
                OwnSetting::Pinned { on, .. } => g.pinned = *on,
                OwnSetting::Archived { on, .. } => g.archived = *on,
                OwnSetting::Unread { on, .. } => g.unread = *on,
                _ => {}
            }
            return true;
        }
        if let OwnSetting::Blocked { of, on: true, name } = set {
            self.somebody_to_block(of, name.as_deref());
        }
        let its = |p: &&mut ContactPin| p.identity_key == set.of() && p.request.is_none();
        let Some(pin) = self.contacts.values_mut().find(its) else {
            return false;
        };
        match set {
            OwnSetting::Nickname { name, .. } => pin.nickname = name.clone(),
            OwnSetting::Muted { until, .. } => pin.muted_until = *until,
            OwnSetting::Pinned { on, .. } => pin.pinned = *on,
            OwnSetting::Archived { on, .. } => pin.archived = *on,
            OwnSetting::Unread { on, .. } => pin.unread = *on,
            OwnSetting::Blocked { on, .. } => pin.blocked = *on,
            OwnSetting::Verified { on, .. } => pin.verified = *on,
            _ => {}
        }
        true
    }

    fn contact_added_elsewhere(&mut self, of: &str, name: &str) -> bool {
        if name.is_empty() || name == crate::NOTE_TO_SELF_PEER || self.request_exempt(of) {
            return true; // nothing that makes sense here, or ever will
        }
        if !self.accept_request_for_key(of) {
            self.auto_pin_contact(name, of);
        }
        self.username_for_peer(of).is_some()
    }

    /// The conversation was deleted on another device, and the contact with it. What was written
    /// since stays, and so does who wrote it, as somebody new.
    fn contact_deleted_elsewhere(&mut self, of: &str, upto: Option<&Upto>) {
        self.conversation_deleted_by_us(of, upto);
        let left = self.messages(of).iter().any(|m| !m.system);
        let its = |p: &&ContactPin| p.identity_key == of;
        let rows = self.contacts.iter().filter(|(_, p)| its(p));
        let rows: Vec<String> = rows.map(|(row, _)| row.clone()).collect();
        for row in rows {
            let pin = &self.contacts[&row];
            match (left, pin.request.is_some()) {
                (true, true) => {}
                (true, false) => {
                    let new = ContactPin {
                        identity_key: pin.identity_key.clone(),
                        avatar: pin.avatar.clone(),
                        profile_sent: pin.profile_sent.clone(),
                        ..Default::default()
                    };
                    self.contacts.insert(row, new);
                }
                (false, true) => drop(self.decline_request(&row, false)),
                (false, false) => self.remove_contact(&row),
            }
        }
    }

    /// There is to be a contact with the key `of` to block: the stranger whose request it is, or
    /// one that did not come here.
    fn somebody_to_block(&mut self, of: &str, name: Option<&str>) {
        if self.request_exempt(of) {
            return;
        }
        if self.request_pending_for_key(of) {
            let its = |p: &ContactPin| p.identity_key == of;
            let row = self.contacts.iter().find(|(_, p)| its(p));
            if let Some(row) = row.map(|(row, _)| row.clone()) {
                self.decline_request(&row, true);
            }
        }
        if self.contacts.values().any(|p| p.identity_key == of) {
            return;
        }
        if let Some(name) = name.filter(|n| !n.is_empty()) {
            self.auto_pin_contact(name, of);
        }
        if !self.contacts.values().any(|p| p.identity_key == of) {
            let pin = ContactPin {
                identity_key: of.to_string(),
                ..Default::default()
            };
            self.contacts.insert(of.to_string(), pin);
        }
    }

    /// Something came in, or was added here: what waited for it is done now.
    pub(super) fn settle_settings(&mut self) {
        self.read_already();
        if !self.own_settings.kept.iter().any(|k| k.waits) {
            return;
        }
        let waiting = self.own_settings.kept.iter().filter(|k| k.waits);
        for set in waiting.map(|k| k.it.set.clone()).collect::<Vec<_>>() {
            if !self.put(&set) {
                continue;
            }
            let slot = set.slot();
            let mut kept = self.own_settings.kept.iter_mut();
            if let Some(k) = kept.find(|k| k.it.set.is_in(&slot)) {
                k.waits = false;
            }
            self.own_settings.adopted.push(set);
        }
    }

    /// What came from our other devices since this was last asked, and stands.
    pub fn take_adopted(&mut self) -> Vec<OwnSetting> {
        std::mem::take(&mut self.own_settings.adopted)
    }

    /// The setting in `slot` as it stands.
    pub(crate) fn setting(&self, slot: &str) -> Option<&SetAt> {
        self.own_settings.get(slot).map(|k| &k.it)
    }

    /// The contact known by the key `from` goes by `to` now.
    pub(super) fn settings_move(&mut self, from: &str, to: &str) {
        let kept = &mut self.own_settings.kept;
        let goes =
            |k: &Kept| k.it.set.of() == from && !matches!(k.it.set, OwnSetting::Verified { .. });
        for mut moved in kept.extract_if(.., |k| goes(k)).collect::<Vec<_>>() {
            moved.it.set = moved.it.set.about(to);
            // (Another device may have set the same under the new key, before we knew it.)
            let slot = moved.it.set.slot();
            let there = kept.iter().position(|k| k.it.set.is_in(&slot));
            match there {
                Some(at) if kept[at].it.stands_over(&moved.it) => {}
                Some(at) => kept[at] = moved,
                None => kept.push(moved),
            }
        }
    }

    /// History of another device of ours is taken in: what is set there stands if it is later.
    pub(super) fn merge_own_settings(&mut self, other: &History) {
        for slot in other.settings_to_tell() {
            if let Some(it) = other.setting(&slot) {
                self.adopt_setting(it.clone());
            }
        }
        if let Some(set) = other.picture_set() {
            self.picture_from_own_device(other.my_avatar.clone(), Some(set));
        }
        self.settle_settings();
    }

    // ── A device that begins with it ─────────────────────────────────────────

    /// Once on each device that has others beside it: tell them what is set here from before, and
    /// ask for what they have. `also`: what the shell keeps, that differs from how it begins. True:
    /// there is something to tell.
    pub fn begin_settings(&mut self, also: Vec<OwnSetting>) -> bool {
        if self.own_settings.begun || !self.has_other_devices() {
            return false;
        }
        self.own_settings.begun = true;
        let set = |s: &OwnSetting| {
            matches!(
                s,
                OwnSetting::Nickname { name: Some(_), .. }
                    | OwnSetting::Pinned { on: true, .. }
                    | OwnSetting::Verified { on: true, .. }
            )
        };
        let contacts = self.contacts.iter().filter(|(_, p)| p.request.is_none());
        let contacts = contacts.flat_map(|(name, pin)| of_pin(pin, name));
        let groups = self.groups.iter().flat_map(|(id, g)| of_group(id, g));
        let before: Vec<OwnSetting> = contacts.chain(groups).filter(set).chain(also).collect();
        for set in before {
            if self.own_settings.get(&set.slot()).is_none() {
                let (at, by) = (1, self.self_device_id());
                self.own_settings.keep(SetAt { set, at, by }, false);
            }
        }
        let slots = self.settings_to_tell();
        self.ask_for_settings(slots);
        true
    }

    // ── Read on another device ───────────────────────────────────────────────

    /// The messages `ids` of the conversation or group `convo` were read on another of our devices.
    pub(super) fn read_elsewhere(&mut self, convo: &str, ids: &[String]) {
        let here: HashSet<String> = match self.groups.get(convo) {
            Some(g) => g.messages.iter().map(|m| m.msg_id.clone()).collect(),
            None => {
                let messages = self.messages(convo).iter();
                messages.map(|m| m.msg_id.clone()).collect()
            }
        };
        self.mark_read(convo, ids);
        let now = unix_now();
        self.own_settings
            .read
            .retain(|(_, at)| now.saturating_sub(*at) < READ_SECS);
        for id in ids {
            if !here.contains(id) && id.len() <= changes::MAX_ID {
                self.own_settings.read.push((id.clone(), now));
            }
        }
        let excess = self.own_settings.read.len().saturating_sub(READ_KEPT);
        self.own_settings.read.drain(..excess);
    }

    pub(super) fn mark_read(&mut self, convo: &str, ids: &[String]) {
        let Some(g) = self.groups.get_mut(convo) else {
            return self.mark_seen_receipted(convo, ids);
        };
        let ids: HashSet<&str> = ids.iter().map(String::as_str).collect();
        for m in &mut g.messages {
            m.seen_receipted |= ids.contains(m.msg_id.as_str());
        }
    }

    /// Mark what has come since it was read on another device.
    fn read_already(&mut self) {
        if self.own_settings.read.is_empty() {
            return;
        }
        let read = std::mem::take(&mut self.own_settings.read);
        let ids: HashSet<&str> = read.iter().map(|(id, _)| id.as_str()).collect();
        let mut found: HashSet<String> = HashSet::new();
        let threads = self.conversations.values_mut().map(|c| &mut c.messages);
        let groups = self.groups.values_mut().map(|g| &mut g.messages);
        for m in threads.chain(groups).flatten() {
            let new = !m.seen_receipted && m.direction == Direction::Incoming;
            if new && ids.contains(m.msg_id.as_str()) {
                m.seen_receipted = true;
                found.insert(m.msg_id.clone());
            }
        }
        self.own_settings.read = read;
        self.own_settings.read.retain(|(id, _)| !found.contains(id));
    }

    /// The unseen messages of a group, oldest first: what our other devices are told was read.
    pub fn unseen_group_ids(&self, group_id: &str) -> Vec<String> {
        let messages = self.groups.get(group_id).map(|g| g.messages.iter());
        let unseen = messages.into_iter().flatten().filter(|m| !m.seen_receipted);
        unseen.map(|m| m.msg_id.clone()).collect()
    }

    /// Is this message, which just came in, read already, on another of our devices?
    pub fn read_before_it_came(&self, convo: &str, msg_id: &str) -> bool {
        let m = self.group_message(convo, msg_id);
        let m = m.or_else(|| self.message(convo, msg_id));
        m.is_some_and(|m| m.seen_receipted)
    }
}
