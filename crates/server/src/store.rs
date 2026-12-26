//! The blind message store: holds opaque ciphertext for offline recipients, keyed
//! only by [`IdentityHash`]. No crypto, no plaintext, no sender index.
//!
//! Invariants (all fail-closed):
//! * Reject any envelope that is not zero-knowledge clean (carries a raw identifier).
//! * Route only by recipient hash; never store or index by sender.
//! * Cap per-mailbox depth so one recipient cannot be used to exhaust storage.
//! * Cap what is held over all mailboxes ([`total`]).
//! * Drop expired messages on access (TTL ceiling).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use protocol_types::{Envelope, IdentityHash};

mod row;
#[cfg(test)]
mod tests;
mod total;
mod unclaimed;
pub(crate) use row::copy_tag;
pub use row::{CopyTag, RowId};
pub(crate) use total::envelope_bytes;
use total::Total;
pub use total::{DEFAULT_MAX_QUEUE_BYTES, LEAST_QUEUE_BYTES};
pub use unclaimed::MAX_UNCLAIMED;
use unclaimed::{Claimed, Unclaimed};

/// Max undelivered messages held per recipient mailbox — a **backstop on count**, not
/// the primary bound; [`MAX_MAILBOX_BYTES`] is. Over either limit the mailbox evicts its
/// oldest arrivals rather than refusing new mail (see [`MessageStore::enqueue`]).
///
/// It used to be 100 with a hard refusal on top, which turned every mailbox into a
/// per-user resource with a public address and 100 units of headroom (SP-03): `POST
/// /v1/messages` is unauthenticated by design (sealed sender) and the mailbox hash is
/// computable from the username, so ~100 junk envelopes — about two minutes from one IP
/// under the 60/min limiter — made every legitimate sender see a hard `400` and the
/// victim's contacts see "Not sent", for up to the 30-day TTL if the victim's phone
/// stayed off.
pub const MAX_MAILBOX_DEPTH: usize = 2_000;

/// Max total ciphertext held per recipient mailbox. This is the real bound: filling it
/// costs the attacker real bandwidth instead of 100 tiny requests, and going over it
/// degrades the *oldest* mail rather than blocking new mail.
///
/// Sized above any legitimate backlog. Envelopes carry ciphertext only — attachments live in
/// blob storage — and the REST body limit is 64 KiB. Texts, receipts and signals waiting for a
/// device that is off are hundreds of KiB; stickers, whose picture is in the message, are
/// about 40 KiB each and are the first to go ([`LARGE_ENVELOPE`]).
pub const MAX_MAILBOX_BYTES: usize = 8 * 1024 * 1024;

/// A mailbox over its byte budget sheds large ones before any other, so that neither a row of
/// pictures nor a flood of the largest requests pushes out the texts beside them.
pub use protocol_types::LARGE_ENVELOPE;

/// Server-side maximum message time-to-live. Every stored envelope is clamped to at most
/// `now + MAX_MESSAGE_TTL_SECS`, and a message with no client-set expiry defaults to it.
/// This guarantees mailboxes drain even if a client sets `expires_at: None`, so undelivered
/// state can't accumulate forever (M-3). 30 days is generous for offline delivery.
pub const MAX_MESSAGE_TTL_SECS: u64 = 30 * 24 * 3600;

/// How long a mailbox remembers the id of a message its owner took (acked), and how many
/// it remembers: that message posted again meanwhile is the duplicate it is (see
/// [`MessageStore::enqueue`]). A sender's attempt written into a connection that died is
/// still transmitted when the network comes back — the kernel retransmits a closed socket's
/// unacknowledged data for up to about a quarter of an hour — and its first copy may long
/// have been delivered and taken by then. Stored again, the copy reached the recipient as a
/// message that cannot be opened (its keys were spent by the first). Only the id and a tag of
/// the ciphertext ([`CopyTag`]) are kept, in memory, never the message.
pub const TAKEN_KEEP_SECS: u64 = 3600;
pub const TAKEN_KEEP_PER_MAILBOX: usize = 512;
/// Over all mailboxes; past it nothing more is remembered until the prune frees some.
pub const TAKEN_KEEP_TOTAL: usize = 200_000;
/// Ids are the sender's to choose (clients use 32 hex characters); a longer one is not
/// remembered, so the memory stays small whatever is posted.
pub const TAKEN_ID_MAX: usize = 64;

/// Clamp a message's absolute expiry to the server ceiling. `None` (client set no expiry)
/// becomes the default ceiling; anything later than the ceiling is pulled back to it.
pub fn clamp_expiry(now: u64, requested: Option<u64>) -> u64 {
    let ceiling = now.saturating_add(MAX_MESSAGE_TTL_SECS);
    match requested {
        Some(exp) => exp.min(ceiling),
        None => ceiling,
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RelayError {
    #[error("rejected: envelope carries a raw identifier (zero-knowledge violation)")]
    ZkViolation,
    /// One envelope on its own does not fit a mailbox's whole byte budget. Not reachable
    /// by a flood — eviction handles those — so this stays an honest client error.
    #[error("rejected: message is too large for a mailbox")]
    MailboxFull,
}

/// Whether a held message is on disk yet. The relay holds a message in memory from the
/// moment it is posted, and its insert commits later, on the queue's writer; nothing may
/// reach a recipient before that commit, and a message whose insert failed is not held at
/// all (its sender was told "not stored" and sends again). Shared between the held copy
/// and the after-commit actions of the writes that store it.
#[derive(Debug, Default)]
pub struct Durable {
    /// Writes of this message submitted and not yet done (the first insert, and one per
    /// idempotent retry, which writes the held copy again).
    writes: AtomicUsize,
    /// One of them was committed.
    stored: AtomicBool,
}

impl Durable {
    /// A message just queued in memory, whose insert its caller submits now.
    fn queued() -> Arc<Self> {
        Arc::new(Self {
            writes: AtomicUsize::new(1),
            stored: AtomicBool::new(false),
        })
    }

    /// One more write of the held copy is submitted (an idempotent retry). Call it under
    /// the state lock, where the write is submitted.
    pub fn rewrite(&self) {
        self.writes.fetch_add(1, Ordering::SeqCst);
    }

    /// One of its writes is done, committed or not. `true` only for the commit that made it
    /// durable first: the one whose after-commit action hands it to the sockets, so each
    /// socket is handed it once.
    pub fn settle(&self, stored: bool) -> bool {
        // Stored before the count drops: whoever sees no write in flight sees the result.
        let first = stored && !self.stored.swap(true, Ordering::SeqCst);
        self.writes.fetch_sub(1, Ordering::SeqCst);
        first
    }

    /// Committed: it may be handed to a recipient.
    pub fn is_stored(&self) -> bool {
        self.stored.load(Ordering::SeqCst)
    }

    /// Every write of it is done and none was committed.
    fn lost(&self) -> bool {
        self.writes.load(Ordering::SeqCst) == 0 && !self.stored.load(Ordering::SeqCst)
    }
}

/// A [`Durable`] is one message's, so two are equal only if they are the same one.
impl PartialEq for Durable {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}
impl Eq for Durable {}

/// The outcome of a successful [`MessageStore::enqueue`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Stored {
    /// `true` = newly stored; `false` = nothing new (an already-expired message, or an
    /// idempotent duplicate the relay already holds).
    pub stored: bool,
    /// What was evicted from the mailbox to make room, oldest first. The caller must delete
    /// these from durable storage too, or a restart would reload what was evicted.
    pub evicted: Vec<RowId>,
    /// What had to go from any mailbox because the relay as a whole held too much ([`total`]):
    /// mailbox and row. To be deleted from durable storage as well.
    pub shed: Vec<(String, RowId)>,
    /// What went from mailboxes without an owner ([`unclaimed`]).
    /// To be deleted likewise.
    pub unclaimed: Vec<(String, RowId)>,
    /// For a newly stored message: the tag in its row's name, if it has one ([`RowId`]).
    pub copy: Option<CopyTag>,
    /// For a newly stored message: its durability, with its first write counted. The
    /// caller submits that insert and settles it once done ([`Durable::settle`]); until
    /// then the message is held but handed to nobody.
    pub durable: Option<Arc<Durable>>,
}

impl Stored {
    /// Everything that went for it, by mailbox: `to` is the message's own.
    pub fn gone(&mut self, to: &str) -> Vec<(String, RowId)> {
        let here = self.evicted.drain(..).map(|row| (to.to_owned(), row));
        let mut gone: Vec<_> = here.collect();
        gone.append(&mut self.shed);
        gone.append(&mut self.unclaimed);
        gone
    }
}

/// One held message.
struct Held {
    env: Envelope,
    /// The tag in its row's name, if it has one ([`RowId`]).
    copy: Option<CopyTag>,
    durable: Arc<Durable>,
    /// What it costs ([`envelope_bytes`]).
    bytes: usize,
    /// Its place in the order of arrival, over all mailboxes.
    seq: u64,
}

impl Held {
    fn row(&self) -> RowId {
        RowId {
            msg_id: self.env.msg_id.clone(),
            copy: self.copy,
        }
    }
}

/// A message its owner took lately.
struct Taken {
    msg_id: String,
    copy: CopyTag,
    /// When it is forgotten.
    until: u64,
}

/// In-memory blind message store. Keyed only by recipient hash.
#[derive(Default)]
pub struct MessageStore {
    mailboxes: HashMap<String, Vec<Held>>,
    /// Per mailbox, the messages its owner took lately, oldest first (see
    /// [`TAKEN_KEEP_SECS`]).
    taken: HashMap<String, VecDeque<Taken>>,
    /// Entries in `taken`, over every mailbox.
    taken_total: usize,
    /// What all mailboxes hold together, and may.
    total: Total,
    /// Which mailboxes have no owner.
    unclaimed: Unclaimed,
}

impl MessageStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Accept an envelope for later delivery. `now` is unix-seconds (injected so the
    /// logic is testable without a clock). Enforces every relay invariant, fail-closed.
    ///
    /// [`Stored::stored`] is `false` for an already-expired message or an **idempotent
    /// duplicate** the relay already holds or its owner took: the same id with the same
    /// ciphertext ([`RowId`] says what another ciphertext is). Delivery is at-least-once: a client whose ACK
    /// was lost retries the same `msg_id`, and a message the recipient already received
    /// must return success, not an error — otherwise the sender shows "Not sent" for a
    /// message that went through. The caller skips the live push, the wake, and the DB
    /// write in that case.
    ///
    /// **Over-capacity evicts instead of refusing (SP-03).** A full mailbox used to hard-
    /// refuse, which handed anyone who could spell a username a delivery-denial primitive:
    /// sealed sender means the relay cannot attribute the flood to anyone, so the only
    /// thing it can change is the resource shape. Now the mailbox is bounded by bytes
    /// (plus a count backstop) and sheds its **oldest arrivals** to make room — over the byte
    /// budget, the oldest of the large ones ([`LARGE_ENVELOPE`]) as long as there are any.
    /// Oldest-first is the one eviction order that helps: a flood is old by the time the
    /// message it was meant to block arrives, and time-critical traffic (call offers,
    /// terminals) is always the newest thing in the mailbox. It is not free — a determined flood can still push
    /// a genuine queued message out — but "expensive and lossy" beats "cheap and total",
    /// and honest senders keep getting `202` and real delivery instead of a hard failure.
    ///
    /// The mailbox is taken for one that has an owner; see [`enqueue_for`](Self::enqueue_for).
    pub fn enqueue(&mut self, env: Envelope, now: u64) -> Result<Stored, RelayError> {
        self.enqueue_for(env, now, &|_| true)
    }

    /// [`enqueue`](Self::enqueue), with a way to ask whether a mailbox has an owner: whether
    /// the directory has a record of its hash ([`unclaimed`]).
    pub fn enqueue_for(
        &mut self,
        env: Envelope,
        now: u64,
        claimed: &dyn Fn(&str) -> bool,
    ) -> Result<Stored, RelayError> {
        self.hold(env, now, None, claimed)
    }

    /// Hold again what is on the disk, in the order it was queued. `copy`: the tag in its row's
    /// name. The bounds are kept while it is loaded, by the same rules, so that never more is
    /// held than may be. Every row that is not held afterwards, by mailbox: to be deleted.
    pub fn reload(
        &mut self,
        env: Envelope,
        copy: Option<CopyTag>,
        now: u64,
        claimed: &dyn Fn(&str) -> bool,
    ) -> Vec<(String, RowId)> {
        let to = env.to.as_str().to_owned();
        let msg_id = env.msg_id.clone();
        match self.hold(env, now, Some(copy), claimed) {
            Ok(mut stored) => {
                let mut gone = stored.gone(&to);
                match stored.durable {
                    Some(durable) => {
                        durable.settle(true);
                    }
                    None => gone.push((to, RowId { msg_id, copy })),
                }
                gone
            }
            Err(_) => vec![(to, RowId { msg_id, copy })],
        }
    }

    /// `on_disk`: it has a row already, with this tag in its name.
    fn hold(
        &mut self,
        mut env: Envelope,
        now: u64,
        on_disk: Option<Option<CopyTag>>,
        claimed: Claimed,
    ) -> Result<Stored, RelayError> {
        if !env.is_zk_clean() {
            return Err(RelayError::ZkViolation);
        }
        // Defensive TTL ceiling (also enforced at the HTTP boundary): no message may
        // outlive `now + MAX_MESSAGE_TTL_SECS`, and a missing expiry gets the default.
        env.expires_at = Some(clamp_expiry(now, env.expires_at));
        // An already-expired message is silently dropped — nothing to store, and it
        // is not the sender's error that the recipient was slow to come online.
        if matches!(env.expires_at, Some(exp) if exp <= now) {
            return Ok(Stored::default());
        }
        let cost = envelope_bytes(&env);
        // One message that cannot fit an empty mailbox is a client bug, not a flood.
        if cost > MAX_MAILBOX_BYTES {
            return Err(RelayError::MailboxFull);
        }

        let key = env.to.as_str().to_string();
        // Already delivered and taken: a late copy of it (see [`TAKEN_KEEP_SECS`]). The same
        // answer as for a message still held — success, nothing new.
        if let Some(taken) = self.taken.get(&key) {
            let mut under_its_id = taken.iter().filter(|t| t.msg_id == env.msg_id).peekable();
            if under_its_id.peek().is_some() {
                let tag = copy_tag(&env.ciphertext);
                if under_its_id.any(|t| t.copy == tag) {
                    return Ok(Stored::default());
                }
            }
        }
        let mailbox = self.mailboxes.entry(key.clone()).or_default();
        // Already holding this exact message: idempotent success (a retry after a lost
        // ACK), NOT a rejection. Re-storing would double-deliver; erroring would strand
        // a delivered message as "Not sent" on the sender. Checked before any eviction so
        // a retry can never cost the mailbox a message.
        let same_id = |m: &&Held| m.env.msg_id == env.msg_id;
        if mailbox
            .iter()
            .filter(same_id)
            .any(|m| m.env.ciphertext == env.ciphertext)
        {
            return Ok(Stored::default());
        }
        let copy = on_disk.unwrap_or_else(|| {
            let another = mailbox.iter().find(same_id);
            another.map(|_| copy_tag(&env.ciphertext))
        });
        // Shed oldest-first until the newcomer fits. Expired entries go first and for
        // free — they were already dead, they just had not been swept yet.
        self.total.less(drop_expired(mailbox, now));
        let mut held: usize = mailbox.iter().map(|m| m.bytes).sum();
        let mut evicted = Vec::new();
        while !mailbox.is_empty() {
            let at = if held + cost > MAX_MAILBOX_BYTES {
                let large = |m: &Held| m.env.ciphertext.len() >= LARGE_ENVELOPE;
                mailbox.iter().position(large).unwrap_or(0)
            } else if mailbox.len() >= MAX_MAILBOX_DEPTH {
                0
            } else {
                break;
            };
            let old = mailbox.remove(at);
            held -= old.bytes;
            self.total.less(old.bytes);
            evicted.push(old.row());
        }
        let durable = Durable::queued();
        let seq = self.total.arrived(cost);
        mailbox.push(Held {
            env,
            copy,
            durable: durable.clone(),
            bytes: cost,
            seq,
        });
        let unclaimed = self.arrived_in(&key, seq, cost, claimed);
        Ok(Stored {
            stored: true,
            evicted,
            unclaimed,
            shed: self.shed(seq),
            copy,
            durable: Some(durable),
        })
    }

    /// Drop every expired message and any mailbox left empty. Called by the relay's
    /// periodic reaper so delivered/expired state doesn't linger in memory (M-3).
    pub fn prune(&mut self, now: u64) {
        // Also a copy whose every write failed and that nobody dropped (its sender's
        // request ended before it heard the failure): not on disk, handed to nobody.
        self.mailboxes.retain(|_, mailbox| {
            mailbox.retain(|m| !expired(&m.env, now) && !m.durable.lost());
            !mailbox.is_empty()
        });
        self.count_again();
        self.taken.retain(|_, taken| {
            taken.retain(|t| t.until > now);
            !taken.is_empty()
        });
        self.taken_total = self.taken.values().map(VecDeque::len).sum();
    }

    /// Fetch all currently-valid messages for a recipient, pruning anything expired.
    /// Does NOT delete delivered messages — the client sends explicit delivery receipts
    /// (acks) so a dropped connection never loses a message.
    pub fn fetch(&mut self, to: &IdentityHash, now: u64) -> Vec<Envelope> {
        self.backlog(to, now)
            .into_iter()
            .map(|(env, _)| env)
            .collect()
    }

    /// What a connecting socket is handed: every currently-valid message, in queue order,
    /// each with its durability — handed over only once its insert is committed.
    pub fn backlog(&mut self, to: &IdentityHash, now: u64) -> Vec<(Envelope, Arc<Durable>)> {
        let Some(mailbox) = self.mailboxes.get_mut(to.as_str()) else {
            return Vec::new();
        };
        self.total.less(drop_expired(mailbox, now));
        mailbox
            .iter()
            .map(|m| (m.env.clone(), m.durable.clone()))
            .collect()
    }

    /// Remove a delivered message by id (called on a client delivery receipt), and remember
    /// it for a while (see [`TAKEN_KEEP_SECS`]) — only if it was held: an ack names
    /// nothing else into the memory. `true` if it was held.
    pub fn ack(&mut self, to: &IdentityHash, msg_id: &str, now: u64) -> bool {
        self.take(to, msg_id, now).is_some()
    }

    /// [`ack`](Self::ack), saying which row on the disk is to go for it. `None`: nothing was
    /// held, so there is none (every row the queue holds on disk is held here too).
    pub fn take(&mut self, to: &IdentityHash, msg_id: &str, now: u64) -> Option<RowId> {
        let mailbox = self.mailboxes.get_mut(to.as_str())?;
        // Of several copies the one handed over first ([`RowId`]); one that is not on the disk
        // yet has been handed to nobody.
        let its = |m: &Held| m.env.msg_id == msg_id;
        let handed = |m: &Held| its(m) && m.durable.is_stored();
        let at = mailbox.iter().position(handed);
        let at = at.or_else(|| mailbox.iter().position(its))?;
        let held = mailbox.remove(at);
        let row = held.row();
        let Held {
            env: taken, bytes, ..
        } = held;
        self.total.less(bytes);
        if taken.msg_id.len() > TAKEN_ID_MAX {
            return Some(row);
        }
        // A copy after the message's own expiry would be dropped as expired anyway.
        let until = taken
            .expires_at
            .unwrap_or(u64::MAX)
            .min(now.saturating_add(TAKEN_KEEP_SECS));
        let copy = copy_tag(&taken.ciphertext);
        let ids = self.taken.entry(to.as_str().to_string()).or_default();
        if ids.len() >= TAKEN_KEEP_PER_MAILBOX {
            ids.pop_front();
            self.taken_total -= 1;
        }
        if self.taken_total >= TAKEN_KEEP_TOTAL {
            if ids.is_empty() {
                self.taken.remove(to.as_str());
            }
            return Some(row);
        }
        ids.push_back(Taken {
            msg_id: taken.msg_id,
            copy,
            until,
        });
        self.taken_total += 1;
        Some(row)
    }

    /// The message this mailbox holds that `env` is a repeat of, if it holds one, with the tag
    /// in its row's name and its durability (an idempotent retry re-persists the held copy,
    /// never the retry's).
    pub fn held(&self, env: &Envelope) -> Option<(&Envelope, Option<CopyTag>, &Arc<Durable>)> {
        self.mailboxes
            .get(env.to.as_str())?
            .iter()
            .find(|m| m.env.msg_id == env.msg_id && m.env.ciphertext == env.ciphertext)
            .map(|m| (&m.env, m.copy, &m.durable))
    }

    /// A write of a held message failed: if it is still this copy (`durable`), no other
    /// write of it is in flight and none was committed, stop holding it — it was handed
    /// to nobody, its sender was told it was not stored, and the disk does not have it.
    /// A retry of it is then stored afresh. `true` if it was dropped.
    pub fn drop_lost(&mut self, to: &IdentityHash, msg_id: &str, durable: &Arc<Durable>) -> bool {
        let Some(mailbox) = self.mailboxes.get_mut(to.as_str()) else {
            return false;
        };
        let is_it =
            |m: &Held| m.env.msg_id == msg_id && Arc::ptr_eq(&m.durable, durable) && durable.lost();
        let Some(at) = mailbox.iter().position(is_it) else {
            return false;
        };
        self.total.less(mailbox.remove(at).bytes);
        true
    }

    /// How many messages it holds, and in how many mailboxes.
    pub fn waiting(&self) -> (usize, usize) {
        let held = self.mailboxes.values().filter(|m| !m.is_empty());
        held.fold((0, 0), |(all, boxes), m| (all + m.len(), boxes + 1))
    }

    pub fn depth(&self, to: &IdentityHash) -> usize {
        self.mailboxes.get(to.as_str()).map_or(0, |m| m.len())
    }

    /// Drop a whole mailbox (account deletion). Undelivered ciphertext for a deleted
    /// account has no recipient anymore — keeping it would only preserve traffic
    /// metadata at rest.
    pub fn purge(&mut self, to: &str) {
        for m in self.mailboxes.remove(to).unwrap_or_default() {
            self.total.less(m.bytes);
        }
        self.unclaimed.forget(to);
        if let Some(ids) = self.taken.remove(to) {
            self.taken_total -= ids.len();
        }
    }
}

/// Take what has expired out of `mailbox`; how many bytes that was.
fn drop_expired(mailbox: &mut Vec<Held>, now: u64) -> usize {
    let mut bytes = 0;
    mailbox.retain(|m| {
        let gone = expired(&m.env, now);
        bytes += if gone { m.bytes } else { 0 };
        !gone
    });
    bytes
}

fn expired(env: &Envelope, now: u64) -> bool {
    matches!(env.expires_at, Some(exp) if exp <= now)
}
