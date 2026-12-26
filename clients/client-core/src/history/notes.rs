//! What our own other devices are to be told and nobody else is: of the notes to self, and of what
//! the user set, deleted or pinned for themselves.
//!
//! A note has no recipient: it is in its thread at once, network or not, and that is all
//! "sent" means there. Our other devices are to have it too, and which those are only the relay
//! can say. So what happened — a note was written, one was edited or deleted, the timer was
//! set — is written down here, in its order, and stays until every device of ours has been told
//! ([`Client::seal_notes`](crate::Client::seal_notes)): a copy for it is in the durable outbox.
//! Each device is told everything in the order it happened. One without keys (it is being
//! linked), or with enough waiting for it already, is told the rest later.
//!
//! What was set (see `own_settings`) goes the same way, as it is by the time a device is told; and so
//! does a message deleted "for me", which our other devices show no longer.
//!
//! An account with no other device has nobody to tell: the relay's answer empties the list.
//!
//! A build that does not know this list ignores it, and drops it when it writes the history: the
//! notes are in their thread all the same.

use super::*;

/// How long a device that cannot be told is waited for: as long as for what it is owed otherwise.
const KEEP_SECS: u64 = 30 * 24 * 3600;

/// Something our other devices are to be told: a note, a change to one, the timer, what was set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteNews {
    /// A note, by its id: told as it reads by then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// One was edited or deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<Change>,
    /// With `change`: the contact or the group whose message it is, if it is not a note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub convo: Option<String>,
    /// …and it is one that came in, not one of ours.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub theirs: bool,
    /// The timer was set to this (0: off).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timer: Option<u64>,
    /// This note was pinned, or is no longer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<(String, bool)>,
    /// This note got a reaction, or lost it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reaction: Option<(String, String, bool)>,
    /// What was set, by its place ([`OwnSetting`]): told as it stands by then.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub set: Vec<String>,
    /// …and the others are asked for what they have.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ask: bool,
    /// Our picture was set.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub picture: bool,
    /// The line a call that ended here left.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call: Option<CallLine>,
    /// Devices were unlinked here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unlinked: Option<Unlinked>,
    /// Only for the device with this key, which asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only: Option<String>,
    /// The devices that have been told: mailbox and identity key.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub told: Vec<(String, String)>,
    /// The others there were when they were last looked at.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub without: Vec<(String, String)>,
    pub since: u64,
}

impl NoteNews {
    fn now() -> Self {
        Self {
            since: unix_now(),
            ..Self::default()
        }
    }

    /// Everything that was to be told is told by a later one.
    fn says_nothing(&self) -> bool {
        let rest = Self {
            told: Vec::new(),
            without: Vec::new(),
            only: None,
            since: 0,
            ..self.clone()
        };
        rest == Self::default()
    }

    /// Is it about the note `msg_id`?
    fn about(&self, msg_id: &str) -> bool {
        self.note.as_deref() == Some(msg_id)
            || self.change.as_ref().and_then(|c| c.msg_id.as_deref()) == Some(msg_id)
    }
}

impl History {
    /// A note was written here ([`record_full`](Self::record_full) and the like).
    pub fn tell_of_note(&mut self, msg_id: &str) {
        self.note_news.push(NoteNews {
            note: Some(msg_id.to_string()),
            ..NoteNews::now()
        });
    }

    /// A note was edited or deleted here. What was said of it before has nothing left to say, but
    /// for the note itself, if it was only edited. (The caller changes it in the thread.)
    pub fn tell_of_note_change(&mut self, change: Change) {
        let id = change.msg_id.clone().unwrap_or_default();
        let edited = change.body.is_some();
        self.note_news
            .retain(|n| !n.about(&id) || (edited && n.note.is_some()));
        self.note_news.push(NoteNews {
            change: Some(change),
            ..NoteNews::now()
        });
    }

    /// The timer for notes was set here.
    pub fn tell_of_note_timer(&mut self, secs: Option<u64>) {
        self.set_down(OwnSetting::NotesTimer { secs });
        self.note_news.retain(|n| n.timer.is_none());
        self.note_news.push(NoteNews {
            timer: Some(secs.unwrap_or(0)),
            ..NoteNews::now()
        });
    }

    /// The note `msg_id` was pinned here, or is no longer.
    pub fn tell_of_note_pin(&mut self, msg_id: &str, pin: bool) {
        self.note_news
            .retain(|n| n.pin.as_ref().is_none_or(|(id, _)| id != msg_id));
        self.note_news.push(NoteNews {
            pin: Some((msg_id.to_string(), pin)),
            ..NoteNews::now()
        });
    }

    /// The note `msg_id` got the reaction `emoji` here, or lost it.
    pub fn tell_of_note_reaction(&mut self, msg_id: &str, emoji: &str, add: bool) {
        self.note_news.push(NoteNews {
            reaction: Some((msg_id.to_string(), emoji.to_string(), add)),
            ..NoteNews::now()
        });
    }

    /// The message `msg_id` of the contact or group `convo` was deleted here, only for the user
    /// (`theirs`: it came in): so it is on their other devices.
    pub fn tell_of_deletion(&mut self, convo: &str, msg_id: &str, theirs: bool) {
        if !self.has_other_devices() {
            return;
        }
        self.note_news.push(NoteNews {
            change: Some(Change::delete(msg_id)),
            convo: Some(convo.to_string()),
            theirs,
            ..NoteNews::now()
        });
    }

    /// What is in the place `slot` was set here.
    pub(super) fn tell_of_setting(&mut self, slot: String) {
        // Said once, with whatever else nobody was told yet.
        for n in &mut self.note_news {
            n.set.retain(|s| *s != slot);
        }
        self.note_news.retain(|n| !n.says_nothing());
        let fresh = |n: &&mut NoteNews| {
            !n.set.is_empty() && n.told.is_empty() && n.without.is_empty() && n.only.is_none()
        };
        match self.note_news.last_mut().filter(fresh) {
            Some(n) => n.set.push(slot),
            None => self.note_news.push(NoteNews {
                set: vec![slot],
                ..NoteNews::now()
            }),
        }
    }

    /// The device `key` of ours asked for what is set: all these.
    pub(super) fn tell_settings_to(&mut self, key: &str, set: Vec<String>) {
        self.note_news.retain(|n| n.only.as_deref() != Some(key));
        self.note_news.push(NoteNews {
            set,
            only: Some(key.to_string()),
            ..NoteNews::now()
        });
    }

    /// The others are told what is `set` here, and asked for what they have.
    pub(super) fn ask_for_settings(&mut self, set: Vec<String>) {
        self.note_news.retain(|n| !n.ask);
        self.note_news.push(NoteNews {
            set,
            ask: true,
            ..NoteNews::now()
        });
    }

    /// Our picture was set here: told as it is by then.
    pub(super) fn tell_of_picture(&mut self) {
        self.note_news.retain(|n| !n.picture);
        self.note_news.push(NoteNews {
            picture: true,
            ..NoteNews::now()
        });
    }

    /// A call with the contact or in the group `convo` ended here and left the line `text` there:
    /// so it does on our other devices. True: there are some to tell.
    pub fn tell_of_call(&mut self, convo: &str, text: &str, at: u64) -> bool {
        if !self.has_other_devices() {
            return false;
        }
        self.note_news.push(NoteNews {
            call: Some(CallLine {
                convo: convo.to_string(),
                text: text.to_string(),
                at,
            }),
            ..NoteNews::now()
        });
        true
    }

    /// The primary has unlinked `devices`, with the list numbered `seq`: the others are told before
    /// anything else, and together with those nobody was told of yet.
    pub fn tell_of_unlinked(&mut self, seq: u64, mut devices: Vec<String>) {
        if devices.is_empty() || !self.has_other_devices() {
            return;
        }
        for n in &mut self.note_news {
            devices.extend(n.unlinked.take().into_iter().flat_map(|u| u.devices));
        }
        self.note_news.retain(|n| !n.says_nothing());
        let first = NoteNews {
            unlinked: Some(Unlinked { seq, devices }),
            ..NoteNews::now()
        };
        self.note_news.insert(0, first);
    }

    /// Is there something our other devices have not been asked for yet? (Whom it was not
    /// possible to tell then is looked for as a device that is owed a message is.)
    pub fn note_news_waits(&self) -> bool {
        self.note_news.iter().any(|n| n.without.is_empty())
    }

    /// Everything our other devices are to be told of the notes, oldest first.
    pub fn note_news(&self) -> &[NoteNews] {
        &self.note_news
    }

    pub(crate) fn take_note_news(&mut self) -> Vec<NoteNews> {
        let now = unix_now();
        let mut news = std::mem::take(&mut self.note_news);
        news.retain(|n| now.saturating_sub(n.since) < KEEP_SECS);
        news
    }

    /// What of [`take_note_news`](Self::take_note_news) some device is without still.
    pub(crate) fn keep_note_news(&mut self, left: Vec<NoteNews>) {
        self.note_news = left;
    }

    /// There is nobody to tell: a relay that does not know of devices.
    pub fn forget_note_news(&mut self) {
        self.note_news.clear();
    }

    /// The devices that are without something, by their keys.
    pub(super) fn note_news_without(&self) -> Vec<String> {
        let mut keys: Vec<String> = Vec::new();
        for (_, key) in self.note_news.iter().flat_map(|n| &n.without) {
            if !keys.contains(key) {
                keys.push(key.clone());
            }
        }
        keys
    }

    /// Is `device` (its key, or its mailbox) without something?
    pub(super) fn note_news_for(&self, device: &str) -> bool {
        let mut without = self.note_news.iter().flat_map(|n| &n.without);
        without.any(|(mailbox, key)| mailbox == device || key == device)
    }
}
