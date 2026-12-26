//! Posting a mailbox's queue, one envelope at a time.
//!
//! What a shell's durable outbox holds for a mailbox is posted by one task, in the order it
//! was queued. That task holds the mailbox's line ([`Client::mailbox_line`]) for as long as
//! it posts: every other patient post to the mailbox stays behind it, and what is sealed to
//! that mailbox meanwhile joins its queue instead ([`Client::in_order`] asks whether the line
//! is taken). Between two posts the task looks at the queue again, so an envelope withdrawn
//! while it waited is not posted, and one queued meanwhile is posted in its turn.
//!
//! The relay counts all of a client's posts together. Once it refuses one for rate, none is
//! tried for any mailbox until the time it named (or, from a relay that names none, for a
//! while that doubles): a queue for a dozen mailboxes would otherwise knock a dozen times. A
//! relay that measures large envelopes apart ([`crate::large`]) refuses only those with them.

use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::history::As;
use crate::patience::{retry_after, Waiting};
use crate::{Client, ClientError, Envelope, History, Result};

/// A mailbox's line, held.
pub struct MailboxLine {
    mailbox: String,
    _turn: tokio::sync::OwnedMutexGuard<()>,
}

/// Envelopes sealed just now, each in its place ([`Client::place`]).
#[derive(Default)]
#[must_use]
pub struct Placed {
    /// To be posted now, each at the head of its mailbox's line.
    now: Vec<(MailboxLine, Envelope)>,
    /// Some joined the outbox: the shell drains it.
    pub queued: bool,
}

impl Placed {
    /// Is there nothing to be posted now?
    pub fn is_empty(&self) -> bool {
        self.now.is_empty()
    }
}

/// What one post came to.
#[derive(Debug)]
pub enum Posted {
    /// The relay has it (now, or already before).
    In,
    /// The relay is refusing for rate: again after this long. (It may not have been asked: see
    /// the module docs.)
    Later(Duration),
    /// The relay takes no more **large** envelopes for this long: everything else goes.
    TooMuch(Duration),
    /// It did not get through, or the relay is down. It may have landed all the same.
    Lost(ClientError),
    /// The relay will never take it.
    Refused(ClientError),
}

impl Posted {
    /// May the relay have the envelope, for all that is known here ([`ClientError::may_be_in`])?
    pub fn may_be_in(&self) -> bool {
        match self {
            Posted::In => true,
            Posted::Later(_) | Posted::TooMuch(_) | Posted::Refused(_) => false,
            Posted::Lost(e) => e.may_be_in(),
        }
    }
}

impl Client {
    /// Wait for `mailbox`'s line, behind every patient post to it that asked before.
    pub async fn mailbox_line(&self, mailbox: &str) -> MailboxLine {
        MailboxLine {
            mailbox: mailbox.to_string(),
            _turn: self.rate.mailbox_turn(mailbox).await,
        }
    }

    /// Give an envelope sealed just now its place, noted in `placed`: sealed for a device that
    /// something waits for, or is being posted to, it joins the outbox behind that, as `what`;
    /// any other has its mailbox's line from here on, so nothing sealed after it can go before
    /// it however late it is posted ([`post_placed`](Self::post_placed)). Called in the same hold
    /// of the account as the sealing; the caller writes the history.
    pub(crate) fn place(
        &self,
        history: &mut History,
        env: Envelope,
        what: As,
        placed: &mut Placed,
    ) {
        match self.free_line(history, env.to.as_str()) {
            Some(line) => placed.now.push((line, env)),
            None => {
                history.outbox_push_as(vec![env], 0, what);
                placed.queued = true;
            }
        }
    }

    /// Is the envelope `id` one that was placed to go now?
    pub(crate) fn goes_now(&self, placed: &Placed, id: &str) -> bool {
        placed.now.iter().any(|(_, env)| env.msg_id == id)
    }

    /// [`place`](Self::place) for what is worth nothing later (a typing signal): what cannot go
    /// now is dropped.
    pub fn place_now_or_never(&self, history: &History, envelopes: Vec<Envelope>) -> Placed {
        Placed {
            now: envelopes
                .into_iter()
                .filter_map(|env| Some((self.free_line(history, env.to.as_str())?, env)))
                .collect(),
            queued: false,
        }
    }

    /// `mailbox`'s line, if nothing waits for it.
    fn free_line(&self, history: &History, mailbox: &str) -> Option<MailboxLine> {
        if history.outbox_holds(mailbox) {
            return None;
        }
        Some(MailboxLine {
            mailbox: mailbox.to_string(),
            _turn: self.rate.free_mailbox_turn(mailbox)?,
        })
    }

    /// Post what was placed to go now, each once however long the relay refuses it for rate
    /// (up to the patience); the first error, once all were tried.
    pub async fn post_placed(&self, placed: Placed) -> Result<()> {
        let mut posted = self.post_each(placed).await.into_iter();
        posted.try_for_each(|(_, went)| went)
    }

    /// [`post_placed`](Self::post_placed): what became of each envelope, by its id.
    pub async fn post_each(&self, placed: Placed) -> Vec<(String, Result<()>)> {
        let posts = placed.now.into_iter().map(|(line, env)| async move {
            crate::sealorder::posting(&env);
            let url = format!("{}/v1/messages", self.base_url);
            let resp = self
                .patiently(|| async {
                    let _slot = self.rate.posts.acquire().await;
                    self.http
                        .post(&url)
                        .json(&env)
                        .again_is_the_same()
                        .send()
                        .await
                })
                .await;
            drop(line);
            let went = match resp {
                Ok(resp) => crate::ensure_ok(resp).await,
                Err(e) => Err(e),
            };
            (env.msg_id, went)
        });
        futures_util::future::join_all(posts).await
    }

    /// Post `envelope` once, at the head of its mailbox's `line`.
    pub async fn post_next(&self, line: &MailboxLine, envelope: &Envelope) -> Posted {
        debug_assert_eq!(line.mailbox, envelope.to.as_str());
        // Known without asking: and what is on the way there might cut the request off instead of
        // answering it, which would be tried again for ever, with everything behind it waiting.
        // (Nothing this long is sealed; it is from an earlier version.)
        if envelope.ciphertext.len() > crate::textlimit::RELAY_TAKES {
            return Posted::Refused(ClientError::TooLong);
        }
        let apart = self.large.apart(envelope);
        let url = format!("{}/v1/messages", self.base_url);
        let answer = {
            let _slot = self.rate.posts.acquire().await;
            if let Some(left) = self.rate.post_refusals.lock().unwrap().left() {
                return Posted::Later(left);
            }
            if let Some(left) = self.large.left().filter(|_| apart) {
                return Posted::TooMuch(left);
            }
            if self.is_retired() {
                return Posted::Lost(ClientError::Protocol(
                    "the relay settings changed meanwhile".into(),
                ));
            }
            crate::sealorder::posting(envelope);
            self.http
                .post(&url)
                .json(envelope)
                .again_is_the_same()
                .send()
                .await
        };
        let resp = match answer {
            Ok(resp) => resp,
            Err(e) => return Posted::Lost(e.into()),
        };
        if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let asked = retry_after(&resp);
            if apart {
                return Posted::TooMuch(self.large.refused(asked));
            }
            let wait = self.rate.post_refusals.lock().unwrap().refused(asked);
            self.rate.note_refusal(wait);
            return Posted::Later(wait);
        }
        match crate::ensure_ok(resp).await {
            Ok(()) => {
                self.rate.post_refusals.lock().unwrap().taken();
                if apart {
                    self.large.taken();
                }
                Posted::In
            }
            // The relay takes a message for any mailbox: a 404 here is its access gate (it may
            // answer that way to a token it no longer knows), over once the user enters the new
            // one.
            Err(e) if e.will_pass() || matches!(e, ClientError::Status(404)) => Posted::Lost(e),
            Err(e) => Posted::Refused(e),
        }
    }

    /// Wait `wait` for the relay's window to open, counted as rate pressure meanwhile
    /// ([`Client::under_rate_pressure`]).
    pub async fn wait_for_the_relay(&self, wait: Duration) {
        let _waiting = Waiting::new(&self.rate.waiting);
        tokio::time::sleep(wait).await;
    }

    /// Was this client replaced ([`Client::retire`])?
    pub fn is_retired(&self) -> bool {
        self.rate.retired.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to(byte: u8, id: &str) -> Envelope {
        Envelope {
            to: protocol_types::IdentityHash::from_hex(&format!("{byte:02x}").repeat(32)).unwrap(),
            ciphertext: String::new(),
            kind: protocol_types::PayloadKind::Message,
            msg_id: id.into(),
            expires_at: None,
            wake: protocol_types::WakeClass::None,
            raw_identifier: None,
        }
    }

    /// The place is taken at once, not when the post gets going: what is sealed for the same
    /// device before that goes behind it.
    #[tokio::test]
    async fn what_is_placed_keeps_its_place_until_it_is_posted() {
        let client = Client::new("http://127.0.0.1:9", "ws://127.0.0.1:9/v1/ws", "");
        let mut history = History::new();
        history.outbox_push(vec![to(1, "waits")], 0);
        let place = |history: &mut History, envelopes: Vec<Envelope>| {
            let mut placed = Placed::default();
            for env in envelopes {
                client.place(history, env, As::default(), &mut placed);
            }
            placed
        };
        let first = place(
            &mut history,
            vec![to(1, "behind"), to(2, "free"), to(2, "second")],
        );
        let now: Vec<_> = first.now.iter().map(|(_, e)| e.msg_id.as_str()).collect();
        assert_eq!(now, ["free"], "one at a time to a mailbox");
        assert!(first.queued);
        let later = place(&mut history, vec![to(2, "later"), to(3, "elsewhere")]);
        let now: Vec<_> = later.now.iter().map(|(_, e)| e.msg_id.as_str()).collect();
        assert_eq!(now, ["elsewhere"]);
        let queued: Vec<_> = history
            .outbox_due(0)
            .into_iter()
            .map(|e| e.msg_id)
            .collect();
        assert_eq!(queued, ["waits", "behind", "second", "later"]);
        let typing = vec![to(1, "t"), to(2, "t"), to(4, "t")];
        let typing = client.place_now_or_never(&history, typing);
        assert_eq!((typing.now.len(), typing.queued), (1, false));
        assert_eq!(history.outbox_len(), 4, "and nothing of it is kept");
        // Nobody answers at that address: the places are free again.
        assert!(client.post_placed(first).await.is_err());
        assert!(!client.mailbox_busy(to(2, "").to.as_str()));
    }
}
