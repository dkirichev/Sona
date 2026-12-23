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
//! happens while a write takes its time, the next one covers it.
//!
//! What nobody has to hear about at once — a typing signal came in, the relay has an envelope
//! that is still in the disk's outbox — may wait for such a write to come along
//! ([`Session::change_for_later`], [`Change::soon`]).
//!
//! States are numbered, and an older one never replaces a newer one, whichever way they are
//! written; nothing is written for a session that was locked or wiped since ([`Saved::close`]).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use crate::*;

type Files = [(PathBuf, Vec<u8>); 2];

/// How far a session's state is on the disk. One per unlock.
#[derive(Default)]
pub(crate) struct Saved {
    /// The newest state's number.
    newest: AtomicU64,
    /// The newest that something about to be posted was sealed in.
    sealed: AtomicU64,
    /// The newest on the disk.
    on_disk: AtomicU64,
    /// Held while the files are replaced: the number of the state in them ([`CLOSED`]: no more).
    files: StdMutex<u64>,
    /// One write for all who wait at a time.
    turn: Mutex<()>,
    /// A write is set for a little later ([`Change::soon`]).
    set: AtomicBool,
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
        if *there >= state {
            return if self.holds(state) {
                Ok(())
            } else {
                Err("the session was closed before it was saved".into())
            };
        }
        crate::privfile::replace_private(files).map_err(|e| e.to_string())?;
        *there = state;
        self.on_disk.fetch_max(state, SeqCst);
        Ok(())
    }

    /// Nothing more is written from the session as it was: a write under way is waited for, one
    /// that has yet to start does not happen.
    fn close(&self) {
        *self.files.lock().unwrap_or_else(|e| e.into_inner()) = CLOSED;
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
        let _turn = self.saved.turn.lock().await;
        if self.is_on_disk() {
            return Ok(()); // the last write had it
        }
        let (state, files) = {
            let s = inner.lock().await;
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
            (self.saved.newest.load(SeqCst), files)
        };
        // On its own thread, to the end whatever becomes of who waits here.
        let saved = self.saved.clone();
        tokio::task::spawn_blocking(move || saved.write(state, &files))
            .await
            .map_err(|e| e.to_string())?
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

    /// The two files as they are to be written, in that order: the vault first — a ratchet ahead
    /// of the history wastes a key, one behind it would use a key twice.
    fn sealed_files(&self) -> Result<Option<Files>, String> {
        let Some(account) = &self.account else {
            return Ok(None);
        };
        let vault = account.reseal().map_err(|e| e.to_string())?;
        let history = self.history.seal_with(&account.data_key(), &vault);
        Ok(Some([
            (self.vault_path(), vault),
            (self.history_path(), history),
        ]))
    }

    /// The vault alone is another one now (a new password). The caller persists after it.
    pub(crate) fn replace_vault(&self, vault: Vec<u8>) -> Result<(), String> {
        let state = self.change_for_later().state;
        let mut there = self.saved.files.lock().unwrap_or_else(|e| e.into_inner());
        crate::privfile::write_private(&self.vault_path(), &vault).map_err(|e| e.to_string())?;
        // (What was sealed under the old one, to be written still, is not.)
        *there = state;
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
