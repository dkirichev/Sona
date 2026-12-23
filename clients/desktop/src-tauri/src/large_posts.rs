//! Room at the relay for everything else.
//!
//! The relay meters what one address sends: 60 of the largest requests it takes, in bytes, per
//! minute. Texts, receipts and a call's signals never come near that; a few stickers in a row
//! to a large group do (nineteen copies each to ten people with two devices), and what the
//! relay then refuses for the rest of the minute is everything — a text to somebody else, a
//! call. So this client spends most of that on large envelopes and no more: one that would go
//! over waits here, first in its own mailbox's line, and all the others go.
//!
//! Except while a call's signal waits for that line ([`crate::outbox::may_pass`]): a call does
//! not wait for a picture. What stands before it then goes at once, out of what is left of the
//! relay's measure.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use client_core::Envelope;
use tokio::time::Instant;

use crate::*;

/// An envelope this long is a large one: above any text that is typed.
const LARGE: usize = 16 * 1024;
/// What large ones may take of the relay's 3.75 MiB (`MESSAGE_BYTES_PER_MINUTE` there).
const PER_MINUTE: usize = 3_200_000;
const MINUTE: Duration = Duration::from_secs(60);

/// The large ones of the last minute: when, and how long.
type Spent = VecDeque<(Instant, usize)>;

/// A mailbox, as one session's client posts to it.
type Line = (usize, String);

/// The lines a call's signal waits for, each as often as one does.
static WANTED: StdMutex<Vec<Line>> = StdMutex::new(Vec::new());

fn wanted() -> std::sync::MutexGuard<'static, Vec<Line>> {
    WANTED.lock().unwrap_or_else(|e| e.into_inner())
}

fn news() -> &'static tokio::sync::Notify {
    static NEWS: std::sync::OnceLock<tokio::sync::Notify> = std::sync::OnceLock::new();
    NEWS.get_or_init(Default::default)
}

/// A call's signal waits for `mailbox`'s line, until this is dropped: nothing is held back in
/// it.
pub(crate) struct Wanted(Line);

impl Wanted {
    pub(crate) fn new(client: &Arc<Client>, mailbox: &str) -> Self {
        let line = (Arc::as_ptr(client) as usize, mailbox.to_string());
        wanted().push(line.clone());
        news().notify_waiters();
        Self(line)
    }
}

impl Drop for Wanted {
    fn drop(&mut self) {
        let mut all = wanted();
        if let Some(at) = all.iter().position(|line| *line == self.0) {
            all.swap_remove(at);
        }
    }
}

/// Let `wait` pass, or as much of it as passes before a call's signal waits for `mailbox`.
pub(crate) async fn held(client: &Arc<Client>, mailbox: &str, wait: Duration) {
    let line = (Arc::as_ptr(client) as usize, mailbox.to_string());
    let until = Instant::now() + wait;
    loop {
        let heard = news().notified();
        tokio::pin!(heard);
        heard.as_mut().enable();
        if wanted().contains(&line) {
            return;
        }
        tokio::select! {
            () = tokio::time::sleep_until(until) => return,
            () = heard => {}
        }
    }
}

/// What each client has spent.
fn spent() -> std::sync::MutexGuard<'static, HashMap<usize, Spent>> {
    static SPENT: std::sync::OnceLock<StdMutex<HashMap<usize, Spent>>> = std::sync::OnceLock::new();
    let spent = SPENT.get_or_init(Default::default);
    spent.lock().unwrap_or_else(|e| e.into_inner())
}

/// This minute's share is spent.
#[cfg(test)]
pub(crate) fn nothing_left(client: &Arc<Client>) {
    let mut all = spent();
    let spent = all.entry(Arc::as_ptr(client) as usize).or_default();
    spent.push_back((Instant::now(), PER_MINUTE));
}

/// `env` is about to be posted. How long it is to wait first; `None`: it goes, and is counted.
pub(crate) fn wait(client: &Arc<Client>, env: &Envelope) -> Option<Duration> {
    let size = env.ciphertext.len();
    if size < LARGE {
        return None;
    }
    let mut all = spent();
    let line = (Arc::as_ptr(client) as usize, env.to.as_str().to_string());
    let spent = all.entry(line.0).or_default();
    let now = Instant::now();
    if wanted().contains(&line) {
        spent.push_back((now, size));
        return None;
    }
    hold(spent, size, now)
}

fn hold(spent: &mut Spent, size: usize, now: Instant) -> Option<Duration> {
    while spent.front().is_some_and(|(at, _)| now - *at >= MINUTE) {
        spent.pop_front();
    }
    let sum: usize = spent.iter().map(|(_, size)| size).sum();
    match spent.front() {
        // (Never for ever: alone, one of any size goes.)
        Some((first, _)) if sum + size > PER_MINUTE => Some(MINUTE - (now - *first)),
        _ => {
            spent.push_back((now, size));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minute_never_holds_more_than_its_share_and_everything_goes() {
        let start = Instant::now();
        let (mut spent, mut now, mut went) = (Spent::new(), start, Vec::new());
        // Ten stickers at once to nineteen devices.
        while went.len() < 190 {
            match hold(&mut spent, 40_000, now) {
                None => went.push(now),
                Some(wait) => {
                    assert!(wait <= MINUTE);
                    now += wait;
                }
            }
        }
        assert_eq!(went.iter().filter(|at| **at == start).count(), 80);
        for at in &went {
            let minute = went.iter().filter(|t| **t >= *at && **t - *at < MINUTE);
            assert!(minute.count() * 40_000 <= PER_MINUTE);
        }
        assert_eq!(now - start, MINUTE * 2);
        // One larger than all of it does not wait for ever.
        assert_eq!(hold(&mut Spent::new(), PER_MINUTE * 2, now), None);
    }
}
