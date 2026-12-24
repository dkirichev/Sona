//! Telling our own other devices of the notes to self (see `history::notes`): the only place
//! they ever go.

use super::unsent::payloads;
use super::*;
use crate::history::{NoteNews, Owed, Unsent};
use crate::NOTE_TO_SELF_PEER;

impl Client {
    /// Seal what our other devices have not been told of the notes, for each of those the relay
    /// says there are (`routes`, our own), into the outbox: in the order it happened, and no
    /// more at a time than [`OWED_AT_ONCE`] waiting for a device. One without a session, or with
    /// that much waiting, is told the rest another time; with nobody left to tell, a thing is
    /// off the list. The caller writes the history, and drains the outbox after that — also after
    /// an error, which is what became of one of them and does not hold up the others.
    ///
    /// `with_picture` is as in [`seal_owed`](Self::seal_owed).
    pub fn seal_notes(
        &self,
        routes: &FanRoutes,
        account: &mut Account,
        history: &mut History,
        with_picture: impl Fn(Unsent) -> Unsent,
    ) -> Result<()> {
        let (_, ours) = self.all_targets(routes, history)?;
        let news = history.take_note_news();
        // These are told nothing more now: what is later must not get there first.
        let mut behind: Vec<String> = Vec::new();
        let mut left = Vec::new();
        let mut went = Ok(());
        for mut n in news {
            n.without.clear();
            for device in &ours {
                let (mailbox, key) = device;
                if n.told.contains(device) {
                    continue;
                }
                if behind.contains(key)
                    || !account.ratchet_ref().has_session(key)
                    || history.outbox_count(mailbox) >= OWED_AT_ONCE
                {
                    behind.push(key.clone());
                    n.without.push(device.clone());
                    continue;
                }
                match self.seal_note_news(account, history, &n, device, &with_picture) {
                    Ok(copy) => history.outbox_push(copy.into_iter().collect(), 0),
                    Err(e) => went = Err(e),
                }
                n.told.push(device.clone());
            }
            if !n.without.is_empty() {
                left.push(n);
            }
        }
        history.keep_note_news(left);
        went
    }

    /// `n` for one device. `None`: there is nothing to tell any more (the note is gone).
    fn seal_note_news(
        &self,
        account: &mut Account,
        history: &History,
        n: &NoteNews,
        (mailbox, key): &(String, String),
        with_picture: impl Fn(Unsent) -> Unsent,
    ) -> Result<Option<Envelope>> {
        let payload = if let Some(change) = &n.change {
            ChatPayload::SelfChange {
                peer_key: NOTE_TO_SELF_PEER.to_string(),
                change: change.clone(),
                theirs: false,
            }
        } else if let Some(secs) = n.timer {
            ChatPayload::SelfTimer {
                peer_key: NOTE_TO_SELF_PEER.to_string(),
                secs: Some(secs).filter(|secs| *secs > 0),
            }
        } else {
            let note = Owed {
                msg_id: n.note.clone().unwrap_or_default(),
                convo: NOTE_TO_SELF_PEER.to_string(),
                group: false,
                mailbox: mailbox.clone(),
                key: key.clone(),
                ours: true,
                since: n.since,
            };
            let Some(m) = history.as_sent(&note, now()) else {
                return Ok(None);
            };
            let mut m = with_picture(m);
            if m.picture.is_none() {
                m.sticker = None; // the words that stand for it
            }
            let sent = m.sealed.clone().unwrap_or_default();
            payloads(&m, account, "", sent.at, sent.expire_secs, &sent.after).1
        };
        // (Its own id: the note's is inside.)
        seal_payload_to(account, mailbox, key, &payload, &random_msg_id()).map(Some)
    }
}
