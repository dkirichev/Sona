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
//! while that doubles): a queue for a dozen mailboxes would otherwise knock a dozen times.

use std::sync::atomic::Ordering;
use std::time::Duration;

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

/// What one post came to.
#[derive(Debug)]
pub enum Posted {
    /// The relay has it (now, or already before).
    In,
    /// The relay is refusing for rate: again after this long. (It may not have been asked: see
    /// the module docs.)
    Later(Duration),
    /// It did not get through, or the relay is down. It may have landed all the same.
    Lost(ClientError),
    /// The relay will never take it.
    Refused(ClientError),
}

impl Posted {
    /// May the relay have the envelope, for all that is known here? Not if there was no
    /// connection to it, or its access gate turned the post away.
    pub fn may_be_in(&self) -> bool {
        match self {
            Posted::In => true,
            Posted::Later(_) | Posted::Refused(_) => false,
            Posted::Lost(ClientError::Http(e)) => !e.is_connect(),
            // (`Protocol`: not posted at all, see `post_next`.)
            Posted::Lost(e) => !matches!(
                e,
                ClientError::Protocol(_) | ClientError::Status(401 | 403 | 404 | 407)
            ),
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

    /// Give envelopes sealed just now their places: what is sealed for a device that something
    /// waits for, or is being posted to, joins the outbox behind it; any other has its
    /// mailbox's line from here on, so nothing sealed after it can go before it however late
    /// it is posted ([`post_placed`](Self::post_placed)). Called in the same hold of the account
    /// as the sealing; the caller writes the history.
    pub fn place(&self, history: &mut History, envelopes: Vec<Envelope>) -> Placed {
        let mut placed = Placed::default();
        for env in envelopes {
            match self.free_line(history, env.to.as_str()) {
                Some(line) => placed.now.push((line, env)),
                None => {
                    history.outbox_push(vec![env], 0);
                    placed.queued = true;
                }
            }
        }
        placed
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
        let posts = placed.now.into_iter().map(|(line, env)| async move {
            crate::sealorder::posting(&env);
            let url = format!("{}/v1/messages", self.base_url);
            let resp = self
                .patiently(|| async {
                    let _slot = self.rate.posts.acquire().await;
                    self.http.post(&url).json(&env).send().await
                })
                .await;
            drop(line);
            crate::ensure_ok(resp?).await
        });
        let results: Vec<Result<()>> = futures_util::future::join_all(posts).await;
        results.into_iter().collect()
    }

    /// Post `envelope` once, at the head of its mailbox's `line`.
    pub async fn post_next(&self, line: &MailboxLine, envelope: &Envelope) -> Posted {
        debug_assert_eq!(line.mailbox, envelope.to.as_str());
        let url = format!("{}/v1/messages", self.base_url);
        let answer = {
            let _slot = self.rate.posts.acquire().await;
            if let Some(left) = self.rate.post_refusals.lock().unwrap().left() {
                return Posted::Later(left);
            }
            if self.is_retired() {
                return Posted::Lost(ClientError::Protocol(
                    "the relay settings changed meanwhile".into(),
                ));
            }
            crate::sealorder::posting(envelope);
            self.http.post(&url).json(envelope).send().await
        };
        let resp = match answer {
            Ok(resp) => resp,
            Err(e) => return Posted::Lost(e.into()),
        };
        if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let asked = retry_after(&resp);
            let wait = self.rate.post_refusals.lock().unwrap().refused(asked);
            self.rate.note_refusal(wait);
            return Posted::Later(wait);
        }
        match crate::ensure_ok(resp).await {
            Ok(()) => {
                self.rate.post_refusals.lock().unwrap().taken();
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
        let first = client.place(
            &mut history,
            vec![to(1, "behind"), to(2, "free"), to(2, "second")],
        );
        let now: Vec<_> = first.now.iter().map(|(_, e)| e.msg_id.as_str()).collect();
        assert_eq!(now, ["free"], "one at a time to a mailbox");
        assert!(first.queued);
        let later = client.place(&mut history, vec![to(2, "later"), to(3, "elsewhere")]);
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
