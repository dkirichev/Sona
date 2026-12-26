//! Telling our own other devices what only they are told (see `history::notes`): of the notes to
//! self, which go nowhere else, and of what the user set.

use super::unsent::payloads;
use super::*;
use crate::history::{NoteNews, Owed, OwnNews, OwnSetting, SetAt, Unsent};
use crate::NOTE_TO_SELF_PEER;

/// How much of what is set goes into one message, as it is written there. (A message holds twice
/// that: `textlimit`.)
const SET_AT_ONCE: usize = 16 * 1024;

impl Client {
    /// Seal what our other devices have not been told of the notes and of what is set, for each of
    /// those the relay says there are (`routes`, our own), into the outbox: in the order it
    /// happened, and no more at a time than [`OWED_AT_ONCE`] waiting for a device. One without a
    /// session, or with that much waiting, is told the rest another time; with nobody left to tell, a thing is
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
                if n.told.contains(device) || n.only.as_ref().is_some_and(|only| only != key) {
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
                    Ok(copies) => history.outbox_push(copies, 0),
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

    /// `n` for one device. None at all: there is nothing to tell any more (the note is gone).
    fn seal_note_news(
        &self,
        account: &mut Account,
        history: &History,
        n: &NoteNews,
        (mailbox, key): &(String, String),
        with_picture: impl Fn(Unsent) -> Unsent,
    ) -> Result<Vec<Envelope>> {
        let peer_key = NOTE_TO_SELF_PEER.to_string();
        let payloads = if let Some(change) = &n.change {
            vec![ChatPayload::SelfChange {
                peer_key: n.convo.clone().unwrap_or(peer_key),
                change: change.clone(),
                theirs: n.theirs,
            }]
        } else if let Some(secs) = n.timer {
            let secs = Some(secs).filter(|secs| *secs > 0);
            let set = history.setting(&OwnSetting::NotesTimer { secs }.slot());
            let set = OwnNews {
                set: set.into_iter().cloned().collect(),
                ..Default::default()
            };
            vec![
                ChatPayload::SelfTimer {
                    peer_key,
                    secs,
                    set: None,
                },
                ChatPayload::SelfNews(set),
            ]
        } else if let Some((msg_id, pin)) = &n.pin {
            vec![ChatPayload::SelfPinMsg {
                peer_key,
                msg_id: msg_id.clone(),
                pin: *pin,
            }]
        } else if let Some((msg_id, emoji, add)) = &n.reaction {
            vec![ChatPayload::SelfReaction {
                peer_key,
                target_msg_id: msg_id.clone(),
                emoji: emoji.clone(),
                add: *add,
            }]
        } else if let Some(call) = &n.call {
            vec![ChatPayload::SelfNews(OwnNews {
                calls: vec![call.clone()],
                ..Default::default()
            })]
        } else if n.unlinked.is_some() {
            vec![ChatPayload::SelfNews(OwnNews {
                unlinked: n.unlinked.clone(),
                ..Default::default()
            })]
        } else if n.ask || n.only.is_some() || !n.set.is_empty() {
            what_is_set(history, n)
        } else if n.picture {
            vec![ChatPayload::SelfProfile {
                avatar: history.my_avatar().map(str::to_string),
                set: history.picture_set(),
            }]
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
                return Ok(Vec::new());
            };
            let mut m = with_picture(m);
            if m.picture.is_none() {
                m.sticker = None; // the words that stand for it
            }
            let sent = m.sealed.clone().unwrap_or_default();
            vec![payloads(&m, account, "", sent.at, sent.expire_secs, &sent.after).1]
        };
        // (Its own id: the note's is inside.)
        let seal = |p: &ChatPayload| seal_payload_to(account, mailbox, key, p, &random_msg_id());
        payloads.iter().map(seal).collect()
    }
}

/// What is set of what `n` names, as it stands, in as many messages as it takes.
fn what_is_set(history: &History, n: &NoteNews) -> Vec<ChatPayload> {
    let mut parts: Vec<(usize, Vec<SetAt>)> = vec![(0, Vec::new())];
    for it in n.set.iter().filter_map(|slot| history.setting(slot)) {
        let size = serde_json::to_vec(it).map_or(0, |json| json.len());
        let (so_far, _) = parts[parts.len() - 1];
        if so_far > 0 && so_far + size > SET_AT_ONCE {
            parts.push((0, Vec::new()));
        }
        let (so_far, set) = parts.last_mut().expect("there is one");
        *so_far += size;
        set.push(it.clone());
    }
    let last = parts.len() - 1;
    let parts = parts.into_iter().enumerate();
    parts
        .map(|(i, (_, set))| (set, i == last))
        .map(|(set, last)| OwnNews {
            set,
            ask: n.ask && last,
            answer: n.only.is_some() && last,
            ..Default::default()
        })
        .filter(|news| *news != OwnNews::default())
        .map(ChatPayload::SelfNews)
        .collect()
}
