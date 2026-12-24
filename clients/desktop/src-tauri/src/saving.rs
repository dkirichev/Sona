//! The vault and the history, on the disk: in order, and once for everything that waits.
//!
//! Both are written whole and flushed (`privfile::replace_private`), which takes tens of
//! milliseconds, and nothing may be told to the relay before the state it was done from is
//! there: no envelope posted (after a kill its key would be used a second time), no message
//! acknowledged (the relay would not hand it out again). [`Session::persist`] writes at once,
//! with the session held. In a busy chat that was most of every second, and a call that came
//! waited for the session behind it. What happens all the time is therefore saved without:
//!
//! 1. With the session held, change it and take a note of that ([`Session::change`]).
//! 2. Let go of the session.
//! 3. Wait for the change to be on the disk ([`Change::on_disk`]), then post or acknowledge.
//!
//! Whoever waits first writes for all: one write is under way at a time, it takes the session as
//! it is when its turn comes, and every change made until then is in it. So however much
//! happens while a write takes its time, the next one covers it. In a chat so busy that one
//! follows right on the other they are held a little apart ([`Pace`]), for more to share each:
//! the whole history goes into every one of them.
//!
//! What nobody has to hear about at once — a typing signal came in, the relay has an envelope
//! that is still in the disk's outbox — may wait for such a write to come along
//! ([`Session::change_for_later`], [`Change::soon`]).
//!
//! States are numbered, and an older one never replaces a newer one, whichever way they are
//! written; nothing is written for a session that was locked or wiped since ([`Saved::close`]).
//!
//! The vault goes along only if it changed ([`Session::sealed_files`]): the history then names
//! the one that is there (`History::seal_beside`), and the two still are of one moment.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use crate::*;

/// A state as it goes to the disk.
struct Files {
    /// The vault, or none: the one there has all of it already.
    vault: Option<(PathBuf, Vec<u8>)>,
    history: (PathBuf, Vec<u8>),
    /// The vault that belongs to the history.
    of: Vault,
}

/// A sealed vault: what it is known by, and of which state of the account it is
/// ([`Account::changes`]).
#[derive(Clone, PartialEq, Eq)]
struct Vault {
    mark: String,
    changes: u64,
}

/// What is in the files.
#[derive(Default)]
struct There {
    /// The number of the state ([`CLOSED`]: no more are written).
    state: u64,
    /// The vault, if it is known.
    vault: Option<Vault>,
}

fn both((path, bytes): &(PathBuf, Vec<u8>)) -> (&std::path::Path, &[u8]) {
    (path, bytes)
}

/// How far a session's state is on the disk. One per unlock.
#[derive(Default)]
pub(crate) struct Saved {
    /// The newest state's number.
    newest: AtomicU64,
    /// The newest that something about to be posted was sealed in.
    sealed: AtomicU64,
    /// The newest on the disk.
    on_disk: AtomicU64,
    /// Held while the files are replaced.
    files: StdMutex<There>,
    /// One write for all who wait at a time.
    turn: Mutex<Pace>,
    /// A write is set for a little later ([`Change::soon`]).
    set: AtomicBool,
    /// The next write is not held apart from the last ([`Session::no_pause`]).
    hurry: tokio::sync::Notify,
}

/// How far apart writes are held that follow one another without end: so that they take a third
/// of the time, whatever one takes with this history on this disk. The first few after a pause
/// go at once — a message sent, or one that came, in a chat that is not busy waits for nothing.
#[derive(Default)]
struct Pace {
    /// When the next one would be due, had all been that far apart.
    due: Option<tokio::time::Instant>,
    apart: Duration,
}

impl Pace {
    /// Nobody waits longer than this for a write to begin, however long they take.
    const MOST: Duration = Duration::from_millis(250);
    /// So many go at once.
    const FREE: u32 = 4;

    /// How long a write that could begin `now` is to wait.
    fn wait(&self, now: tokio::time::Instant) -> Duration {
        let Some(due) = self.due else {
            return Duration::ZERO;
        };
        let early = due.saturating_duration_since(now);
        early
            .saturating_sub(self.apart * (Self::FREE - 1))
            .min(Self::MOST)
    }

    /// One began then, and took so long.
    fn wrote(&mut self, begun: tokio::time::Instant, took: Duration) {
        self.apart = (took * 3).min(Self::MOST);
        self.due = Some(self.due.map_or(begun, |due| due.max(begun)) + self.apart);
    }
}

/// No state is newer than this one.
const CLOSED: u64 = u64::MAX;

impl Saved {
    fn holds(&self, state: u64) -> bool {
        self.on_disk.load(SeqCst) >= state
    }

    /// Put `files`, the state numbered `state`, in place — unless a newer one is there.
    fn write(&self, state: u64, files: &Files) -> Result<(), String> {
        let mut there = self.files.lock().unwrap_or_else(|e| e.into_inner());
        if there.state >= state {
            return if self.holds(state) {
                Ok(())
            } else {
                Err("the session was closed before it was saved".into())
            };
        }
        // (The vault first: a ratchet ahead of the history wastes a key, one behind it would use
        // a key twice.)
        let was = there.vault.take();
        let written = match &files.vault {
            Some(vault) => crate::privfile::replace_private(&[vault, &files.history].map(both)),
            None if was.as_ref() == Some(&files.of) => {
                crate::privfile::replace_private(&[both(&files.history)])
            }
            None => return Err("the vault was replaced meanwhile".into()),
        };
        written.map_err(|e| e.to_string())?;
        there.vault = Some(files.of.clone());
        there.state = state;
        self.on_disk.fetch_max(state, SeqCst);
        Ok(())
    }

    /// The vault on the disk, if it has everything of an account that was last changed by
    /// `changes`. (With a write under way nobody knows: none.)
    fn vault_of(&self, changes: u64) -> Option<Vault> {
        let there = self.files.try_lock().ok()?;
        there.vault.clone().filter(|v| v.changes == changes)
    }

    /// Wait that long before a write, or until somebody cannot ([`Session::no_pause`]).
    pub(crate) async fn pause(&self, wait: Duration) {
        tokio::select! {
            biased;
            () = self.hurry.notified() => {}
            () = tokio::time::sleep(wait) => {}
        }
    }

    /// Nothing more is written from the session as it was: a write under way is waited for, one
    /// that has yet to start does not happen.
    fn close(&self) {
        let mut there = self.files.lock().unwrap_or_else(|e| e.into_inner());
        *there = There {
            state: CLOSED,
            vault: None,
        };
    }
}

/// A change of a session that is not known to be on the disk yet.
#[derive(Clone)]
#[must_use = "it is on the disk only once somebody has waited for it"]
pub(crate) struct Change {
    saved: Arc<Saved>,
    state: u64,
}

impl Change {
    /// Is it there already?
    pub(crate) fn is_on_disk(&self) -> bool {
        self.saved.holds(self.state)
    }

    /// Wait until it is on the disk, writing it if nobody else does. Called without the session.
    /// An error means that it is not: nothing that depends on it may be posted or acknowledged.
    pub(crate) async fn on_disk(&self, inner: &Arc<Mutex<Session>>) -> Result<(), String> {
        if self.is_on_disk() {
            return Ok(());
        }
        let mut pace = self.saved.turn.lock().await;
        if self.is_on_disk() {
            return Ok(()); // the last write had it
        }
        let pause = pace.wait(tokio::time::Instant::now());
        self.saved.pause(pause).await;
        if self.is_on_disk() {
            return Ok(()); // `persist` had it meanwhile
        }
        let (begun, state, files) = {
            let s = inner.lock().await;
            let begun = tokio::time::Instant::now();
            let files = if Arc::ptr_eq(&s.saved, &self.saved) {
                s.sealed_files()?
            } else {
                None
            };
            let Some(files) = files else {
                // Locked meanwhile, which saves first.
                return if self.is_on_disk() {
                    Ok(())
                } else {
                    Err("locked before it was saved".into())
                };
            };
            crate::call::store::save_call_store(&s);
            (begun, self.saved.newest.load(SeqCst), files)
        };
        // On its own thread, to the end whatever becomes of who waits here.
        let saved = self.saved.clone();
        let written = tokio::task::spawn_blocking(move || saved.write(state, &files)).await;
        pace.wrote(begun, begun.elapsed());
        written.map_err(|e| e.to_string())?
    }

    /// See to it that it is on the disk `within` that time, with whatever else changes until
    /// then.
    pub(crate) fn soon(self, inner: &Arc<Mutex<Session>>, within: Duration) {
        if self.is_on_disk() || self.saved.set.swap(true, SeqCst) {
            return;
        }
        let inner = inner.clone();
        eng().spawn(async move {
            tokio::time::sleep(within).await;
            self.saved.set.store(false, SeqCst);
            let all = Change {
                state: self.saved.newest.load(SeqCst),
                ..self
            };
            if let Err(e) = all.on_disk(&inner).await {
                crate::diag!("[vault] not written: {e}");
            }
        });
    }
}

impl Session {
    /// The session was changed, and something depends on that being on the disk: what is posted
    /// from here on waits for it too.
    pub(crate) fn change(&self) -> Change {
        let change = self.change_for_later();
        self.saved.sealed.fetch_max(change.state, SeqCst);
        change
    }

    /// The session was changed; nothing that is posted depends on it.
    pub(crate) fn change_for_later(&self) -> Change {
        Change {
            saved: self.saved.clone(),
            state: self.saved.newest.fetch_add(1, SeqCst) + 1,
        }
    }

    /// Something that does not bear a pause waits for the next write: it begins at once, also if
    /// somebody is pausing before it.
    pub(crate) fn no_pause(&self) {
        self.saved.hurry.notify_one();
    }

    /// Everything changed so far.
    pub(crate) fn all_changes(&self) -> Change {
        Change {
            saved: self.saved.clone(),
            state: self.saved.newest.load(SeqCst),
        }
    }

    /// The change that has to be on the disk before anything sealed so far is posted.
    pub(crate) fn what_was_sealed(&self) -> Change {
        Change {
            saved: self.saved.clone(),
            state: self.saved.sealed.load(SeqCst),
        }
    }

    /// Re-seal the vault and the history and put both on the disk, now. No-op if locked. After
    /// any command that changed either; no KDF runs, but both are written whole and flushed.
    pub(crate) fn persist(&self) -> Result<(), String> {
        let Some(files) = self.sealed_files()? else {
            return Ok(());
        };
        // (Numbered as something posts wait for: what was sealed under a write that fails is not
        // to be posted either.)
        self.saved.write(self.change().state, &files)?;
        // The pictures nothing in what was written needs.
        self.sweep_stickers();
        // The call-control store rides along whenever it changed, so a tombstone written
        // by the encrypted signalling path survives a restart exactly like one written by
        // a capsule. The helper clears the dirty flag, which is what stops every later
        // persist re-sealing and re-`fsync`ing the store for nothing.
        crate::call::store::save_call_store(self);
        Ok(())
    }

    /// The files as they are to be written. The vault, which has every session with every device,
    /// only if anything in it changed since the one on the disk: a message that is typed, or out,
    /// or read, changes the history alone.
    fn sealed_files(&self) -> Result<Option<Files>, String> {
        let Some(account) = &self.account else {
            return Ok(None);
        };
        let changes = account.changes();
        let (vault, of) = match self.saved.vault_of(changes) {
            Some(there) => (None, there),
            None => {
                let vault = account.reseal().map_err(|e| e.to_string())?;
                let mark = client_core::history::vault_mark(&vault);
                (Some((self.vault_path(), vault)), Vault { mark, changes })
            }
        };
        let history = self.history.seal_beside(&account.data_key(), &of.mark);
        Ok(Some(Files {
            vault,
            history: (self.history_path(), history),
            of,
        }))
    }

    /// The vault alone is another one now (a new password). The caller persists after it.
    pub(crate) fn replace_vault(&self, vault: Vec<u8>) -> Result<(), String> {
        let state = self.change_for_later().state;
        let mut there = self.saved.files.lock().unwrap_or_else(|e| e.into_inner());
        crate::privfile::write_private(&self.vault_path(), &vault).map_err(|e| e.to_string())?;
        // (What was sealed under the old one, to be written still, is not.)
        *there = There { state, vault: None };
        Ok(())
    }

    /// This session is locked, or its files are to be removed: nothing is written from it any
    /// more. What was changed since it was last persisted is gone.
    pub(crate) fn stop_saving(&mut self) {
        self.saved.close();
        self.saved = Arc::default();
    }

    /// The history on the disk that belongs to the vault there, `account`'s. Empty if there is
    /// none, or none that opens.
    pub(crate) fn read_history(&self, account: &Account) -> History {
        let path = self.history_path();
        let read = |path: &std::path::Path| std::fs::read(path).ok();
        let vault = read(&self.vault_path()).unwrap_or_default();
        let own = read(&path);
        let beside = || read(&crate::privfile::beside(&path));
        let (history, moved) =
            History::open_with(&account.data_key(), &vault, own.as_deref(), beside);
        if moved {
            crate::diag!("[vault] the last write was cut short: its history is put in place now");
            crate::privfile::finish(&path);
        }
        history
    }
}

#[cfg(test)]
#[path = "saving_tests.rs"]
mod tests;
