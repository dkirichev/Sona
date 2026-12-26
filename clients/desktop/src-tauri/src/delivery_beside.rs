//! A second delivery socket beside one that says nothing, while a call needs it.
//!
//! An answer waits for the caller's word that it is the one, and a call that is placed for
//! somebody to pick up: both come over the delivery socket. When the network changed while it rang,
//! that socket is dead and nothing says so; it was given up after eight seconds
//! (`Subscription::set_urgent`), and for ninety seconds after that the next one was not even asked
//! to prove itself (`delivery_link::PROVED_ENOUGH`): the answer took eleven seconds, and at the
//! second change the call was over before.
//!
//! Giving a socket up sooner would be wrong on a slow link, where a large message keeps it silent
//! for as long. So it is not given up: it is asked for a sign of life at once ([`Word::awaited`]),
//! and if there is none when one is due (`Client::late_after`), **another one is opened beside
//! it**. Whichever is heard first is the one that stays. The relay hands everything that was not
//! acknowledged to a socket that is new, so nothing is lost with the old one; what it had taken in
//! and could not confirm comes twice, as after every reconnect.
//!
//! The requests go with it (`Client::gone_silent`): the answer itself was as likely written into a
//! connection of the same age, and goes again over a new one.
//!
//! Only while a call is under way. At any other time an old socket has the time it had.

use std::sync::Arc;
use std::time::Duration;

use client_core::{Client, ClientError, Subscription};
use tokio::sync::{watch, Mutex};
use tokio::time::Instant;

use crate::delivery_link::{self, Doubts};
use crate::{eng, Session};

/// One that could not be opened is followed by another after this long.
const NEXT_TRY: Duration = Duration::from_secs(2);
/// As long as this after the question: nobody waits for an answer longer. Then it is a socket like
/// any other, and one that is lost is opened again as always.
const TRY_FOR: Duration = Duration::from_secs(45);
/// While it is not known whether a call is under way (somebody has the session), or none is yet.
const LOOK: Duration = Duration::from_millis(300);
/// The network may change after the question as well: while a call waits, or a doubt is not settled,
/// it is asked again this long after, and has twice the time, for on a poor link one answer in a few
/// is late…
const ASK_AGAIN: Duration = Duration::from_secs(3);
/// … the call for as long as a ring lasts.
const WAITS_FOR: Duration = Duration::from_secs(60);

/// Says that a call waits for something that comes over the delivery socket.
pub(crate) struct Word(watch::Sender<Option<Instant>>);

impl Default for Word {
    fn default() -> Self {
        Self(watch::Sender::new(None))
    }
}

impl Word {
    /// From now on. The socket is asked for a sign of life at once.
    pub(crate) fn awaited(&self) {
        self.0.send_replace(Some(Instant::now()));
        // One that is not even there is not waited for either.
        if eng().conn_state() == crate::notifier::ConnState::Reconnecting {
            eng().nudge_network();
        }
    }

    /// Whether a call has said so since `at`.
    #[cfg(test)]
    pub(crate) fn since(&self, at: Instant) -> bool {
        self.0.borrow().is_some_and(|said| said >= at)
    }
}

/// A call is placed, rings, is being answered or is on.
fn under_way(s: &Session) -> bool {
    !crate::call_slot_free(s) || s.group_starting.is_some()
}

type Opened = Option<client_core::Result<Subscription>>;

/// A socket being opened, until this is dropped.
struct Opening(tokio::task::JoinHandle<Opened>);

impl Drop for Opening {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// What a delivery loop has beside its socket.
pub(crate) struct Beside {
    client: Arc<Client>,
    mailbox: Option<String>,
    /// Of the account's own mailbox: no call comes over another's.
    main: bool,
    word: watch::Receiver<Option<Instant>>,
    doubts: watch::Receiver<Option<Instant>>,
    /// Since when there is the socket: a question from before is not for it.
    since: Instant,
    /// The last question to it, and when an answer is late.
    asked: Option<(Instant, Instant)>,
    opening: Option<Opening>,
    /// Not before this, the next one.
    next: Instant,
    /// How the old one ended, while another is still to come.
    lost: Option<client_core::Result<Option<String>>>,
}

impl Beside {
    pub(crate) async fn new(
        inner: &Arc<Mutex<Session>>,
        client: &Arc<Client>,
        mailbox: Option<String>,
        main: bool,
    ) -> Self {
        let now = Instant::now();
        Self {
            client: client.clone(),
            mailbox,
            main,
            word: inner.lock().await.word.0.subscribe(),
            doubts: client.doubts(),
            since: now,
            asked: None,
            opening: None,
            next: now,
            lost: None,
        }
    }

    /// The loop's socket was opened just now.
    pub(crate) fn opened(&mut self) {
        self.since = Instant::now();
        (self.asked, self.opening, self.lost) = (None, None, None);
    }

    /// Ask `sub` for a sign of life if one is wanted. Says when to look here again.
    fn ask(&mut self, sub: &Subscription, inner: &Arc<Mutex<Session>>) -> Option<Instant> {
        let word = *self.word.borrow_and_update();
        let doubt = *self.doubts.borrow_and_update();
        if !self.main || self.silent(sub).is_some() {
            return None;
        }
        let (now, late) = (Instant::now(), self.client.late_after());
        let last = self.asked.map_or(self.since, |(at, _)| at);
        // (What it said is no proof: that may have waited here for as long as nobody read.)
        let doubt = doubt.filter(|at| *at > self.since && *at > sub.proved());
        let word = word.filter(|at| at.elapsed() < WAITS_FOR);
        let asks = word.is_some() || doubt.is_some();
        if let Some(at) = word.filter(|at| *at > last) {
            self.asked = Some((at, at + late));
        } else if asks && (doubt.is_some_and(|at| at > last) || last + ASK_AGAIN <= now) {
            if !inner.try_lock().is_ok_and(|s| under_way(&s)) {
                return Some(now + LOOK);
            }
            self.asked = Some(match doubt.filter(|at| *at > last) {
                Some(at) => (at, at + late),
                None => (now, now + late * 2),
            });
        }
        if let Some((at, _)) = self.asked {
            sub.ping_after(at);
        }
        asks.then(|| self.asked.map_or(last, |(at, _)| at) + ASK_AGAIN)
    }

    /// The question that `sub` has not answered: when it was, and when the answer is late.
    fn silent(&self, sub: &Subscription) -> Option<(Instant, Instant)> {
        let unanswered = |(at, _): &(Instant, Instant)| self.lost.is_some() || sub.spoke() < *at;
        self.asked.filter(unanswered)
    }

    /// [`delivery_link::next_frame`], from whichever socket speaks first: `sub` is that one after.
    /// Cancel-safe as that is; what is kept meanwhile is in here.
    pub(crate) async fn next_frame(
        &mut self,
        sub: &mut Subscription,
        urgent_rx: &mut watch::Receiver<Option<Instant>>,
        doubts: &mut Doubts,
        inner: &Arc<Mutex<Session>>,
    ) -> client_core::Result<Option<String>> {
        loop {
            let look_again = self.ask(sub, inner);
            let silent = self.silent(sub).filter(|(at, _)| at.elapsed() < TRY_FOR);
            if silent.is_none() {
                self.opening = None;
                if let Some(lost) = self.lost.take() {
                    return lost;
                }
            }
            let lost = self.lost.is_some();
            let due = silent.map(|(_, late)| if lost { self.next } else { late.max(self.next) });
            tokio::select! {
                // What has arrived is taken before a new one is.
                biased;
                frame = delivery_link::next_frame(sub, urgent_rx, doubts, inner), if !lost => {
                    match frame {
                        Ok(Some(frame)) => return Ok(Some(frame)),
                        ended if silent.is_none() => return ended,
                        ended => {
                            eng().conn(true, false);
                            self.lost = Some(ended);
                        }
                    }
                }
                new = done(&mut self.opening), if self.opening.is_some() => {
                    self.opening = None;
                    self.next = Instant::now() + NEXT_TRY;
                    match new {
                        Some(Ok(new)) if self.silent(sub).is_some() => {
                            crate::diag!("[delivery] the old socket says nothing: the new one it is");
                            *sub = new;
                            self.opened();
                            delivery_link::opened(doubts);
                            // (Whatever waits for the network hears that it is there.)
                            eng().conn(true, true);
                        }
                        // The old one has spoken after all.
                        Some(Ok(_)) => {}
                        // Not to be opened again: whoever has the old one finds out why.
                        Some(Err(ClientError::DeviceRevoked | ClientError::AccessDenied)) | None => {
                            self.next += TRY_FOR;
                            if let Some(lost) = self.lost.take() {
                                return lost;
                            }
                        }
                        Some(Err(e)) => crate::diag!("[delivery] no second socket: {e}"),
                    }
                }
                () = tokio::time::sleep_until(due.unwrap_or(self.next)),
                    if due.is_some() && self.opening.is_none() =>
                {
                    if self.silent(sub).is_none() {
                        continue; // it has answered
                    }
                    crate::diag!("[delivery] a call waits and the socket says nothing: opening another");
                    self.client.gone_silent();
                    let (inner, client) = (inner.clone(), self.client.clone());
                    let mailbox = self.mailbox.clone();
                    self.opening = Some(Opening(tokio::spawn(async move {
                        delivery_link::open_soon(&inner, &client, mailbox.as_deref()).await
                    })));
                }
                Ok(()) = self.word.changed() => {}
                Ok(()) = self.doubts.changed() => {}
                () = tokio::time::sleep_until(look_again.unwrap_or(self.next)),
                    if look_again.is_some() => {}
            }
        }
    }
}

/// How the opening one ended. `None` if it never will come to anything.
async fn done(opening: &mut Option<Opening>) -> Opened {
    match opening {
        Some(opening) => (&mut opening.0).await.ok().flatten(),
        None => std::future::pending().await,
    }
}

#[cfg(test)]
#[path = "delivery_beside_tests.rs"]
mod tests;
