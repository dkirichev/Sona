//! What our own other devices are to be told of the notes to self.
//!
//! A note has no recipient: it is in its thread at once, network or not, and that is all
//! "sent" means there. Our other devices are to have it too, and which those are only the relay
//! can say. So what happened — a note was written, one was edited or deleted, the timer was
//! set — is written down here, in its order, and stays until every device of ours has been told
//! ([`Client::seal_notes`](crate::Client::seal_notes)): a copy for it is in the durable outbox.
//! Each device is told everything in the order it happened. One without keys (it is being
//! linked), or with enough waiting for it already, is told the rest later.
//!
//! An account with no other device has nobody to tell: the relay's answer empties the list.
//!
//! A build that does not know this list ignores it, and drops it when it writes the history: the
//! notes are in their thread all the same.

use super::*;

/// How long a device that cannot be told is waited for: as long as for what it is owed otherwise.
const KEEP_SECS: u64 = 30 * 24 * 3600;

/// Something our other devices are to be told: a note, a change to one, or the timer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteNews {
    /// A note, by its id: told as it reads by then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// One was edited or deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<Change>,
    /// The timer was set to this (0: off).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timer: Option<u64>,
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
        self.note_news.retain(|n| n.timer.is_none());
        self.note_news.push(NoteNews {
            timer: Some(secs.unwrap_or(0)),
            ..NoteNews::now()
        });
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
