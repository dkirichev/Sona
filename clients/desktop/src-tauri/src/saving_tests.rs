//! States get to the disk in order, one write for all who wait, and none from a session that is
//! over.

use super::*;
use crate::cmd::queue::queue_tests::until;
use crate::privfile::counted::writes_in;

fn session() -> Session {
    let s = Session {
        data_dir: std::env::temp_dir().join(format!(
            "sona-saving-{}-{}",
            std::process::id(),
            client_core::callstate::random_call_id()
        )),
        account: Some(crate::call::group_test_mesh::account("alice")),
        ..Session::default()
    };
    std::fs::create_dir_all(&s.data_dir).unwrap();
    s
}

fn note(s: &mut Session, id: &str) {
    s.history
        .record("bob", Direction::Incoming, id, "hi", now_secs());
}

/// The session's files as a process that starts now would read them.
fn found(s: &Session) -> History {
    let vault = std::fs::read(s.vault_path()).unwrap();
    let seal = s.account.as_ref().unwrap().seal_key_bytes();
    s.read_history(&unlock_with_seal_key(&seal, &vault).unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_waits_together_is_written_together() {
    let inner = Arc::new(Mutex::new(session()));
    let dir = inner.lock().await.data_dir.clone();
    let mut waiting = tokio::task::JoinSet::new();
    for i in 0..60 {
        let inner = inner.clone();
        waiting.spawn(async move {
            let id = format!("m{i}");
            let change = {
                let mut s = inner.lock().await;
                note(&mut s, &id);
                s.change()
            };
            change.on_disk(&inner).await.unwrap();
            // On the disk, whoever wrote it.
            let there = found(&*inner.lock().await);
            assert!(there.message("bob", &id).is_some());
        });
    }
    while let Some(done) = waiting.join_next().await {
        done.unwrap();
    }
    let writes = writes_in(&dir);
    assert!(writes < 30, "{writes} writes for sixty at once");
}

/// What has to get there sometime is there then, in one write however much it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_may_wait_is_written_by_itself_in_the_end() {
    let inner = Arc::new(Mutex::new(session()));
    let dir = inner.lock().await.data_dir.clone();
    for i in 0..10 {
        let mut s = inner.lock().await;
        note(&mut s, &format!("m{i}"));
        s.change_for_later()
            .soon(&inner, Duration::from_millis(100));
    }
    assert_eq!(writes_in(&dir), 0);
    until("written", async || writes_in(&dir) > 0).await;
    let all = inner.lock().await.all_changes();
    until("the write is over", async || all.is_on_disk()).await;
    assert_eq!(writes_in(&dir), 1);
    assert!(found(&*inner.lock().await).message("bob", "m9").is_some());
}

/// A write that was begun before a later one is done does not take its place.
#[tokio::test]
async fn an_older_state_never_replaces_a_newer_one() {
    let mut s = session();
    note(&mut s, "old");
    let (old, files) = (s.change(), s.sealed_files().unwrap().unwrap());
    note(&mut s, "new");
    s.persist().unwrap();
    s.saved.write(old.state, &files).unwrap();
    assert!(found(&s).message("bob", "new").is_some());
    // Nor does one sealed under a password that was changed since.
    let (old, files) = (s.change(), s.sealed_files().unwrap().unwrap());
    let account = s.account.as_mut().unwrap();
    let vault = account.rekey("Another-Password-1!", None).unwrap();
    s.replace_vault(vault.clone()).unwrap();
    assert!(s.saved.write(old.state, &files).is_err());
    assert_eq!(std::fs::read(s.vault_path()).unwrap(), vault);
}

/// Locked, or wiped: what was waiting to be written is not, and is told so.
#[tokio::test]
async fn nothing_is_written_of_a_session_that_is_over() {
    let inner = Arc::new(Mutex::new(session()));
    let (saved, late, files) = {
        let mut s = inner.lock().await;
        note(&mut s, "a");
        s.persist().unwrap();
        let saved = s.all_changes();
        note(&mut s, "b");
        let late = s.change();
        let files = s.sealed_files().unwrap().unwrap();
        s.stop_saving();
        for (path, _) in &files {
            std::fs::remove_file(path).unwrap();
        }
        (saved, late, files)
    };
    assert_eq!(saved.on_disk(&inner).await, Ok(()), "it had been written");
    assert!(late.on_disk(&inner).await.is_err());
    assert!(late.saved.write(late.state, &files).is_err(), "under way");
    assert!(!files.iter().any(|(path, _)| path.exists()));
    // The next session in its place writes as ever.
    inner.lock().await.persist().unwrap();
    assert!(files.iter().all(|(path, _)| path.exists()));
}

/// The process dies just before any one step of a write: what is found is the vault and the
/// history of one moment, the one before it or the one after — also by the write after that.
#[tokio::test]
async fn a_kill_in_a_write_leaves_a_vault_and_its_history() {
    let mut s = session();
    note(&mut s, "before");
    s.persist().unwrap();
    let copies: Arc<StdMutex<Vec<PathBuf>>> = Arc::default();
    let (dir, taken) = (s.data_dir.clone(), copies.clone());
    crate::privfile::steps::look(&s.data_dir, move || {
        let mut taken = taken.lock().unwrap();
        let to = dir.with_extension(format!("step{}", taken.len()));
        std::fs::create_dir_all(&to).unwrap();
        for file in std::fs::read_dir(&dir).unwrap() {
            let file = file.unwrap();
            std::fs::copy(file.path(), to.join(file.file_name())).unwrap();
        }
        taken.push(to);
    });
    note(&mut s, "after");
    s.account.as_mut().unwrap().ratchet().create_bundle();
    let new_keys = |a: &Account| a.ratchet_ref().export_state().unwrap().len();
    s.persist().unwrap();
    let after = new_keys(s.account.as_ref().unwrap());
    let copies = copies.lock().unwrap().clone();
    assert_eq!(copies.len(), 4, "two written, two renamed");
    let mut seen = Vec::new();
    for dir in copies {
        let there = Session {
            data_dir: dir,
            account: s.account.take(),
            ..Session::default()
        };
        let vault = std::fs::read(there.vault_path()).unwrap();
        let seal = there.account.as_ref().unwrap().seal_key_bytes();
        let account = unlock_with_seal_key(&seal, &vault).unwrap();
        let h = there.read_history(&account);
        assert!(h.message("bob", "before").is_some());
        let moved_on = h.message("bob", "after").is_some();
        assert_eq!(moved_on, new_keys(&account) == after, "of one moment");
        seen.push(moved_on);
        // Read again, it is the same: what was cut short is finished.
        let again = there.read_history(&account);
        assert_eq!(again.message("bob", "after").is_some(), moved_on);
        s.account = there.account;
    }
    assert_eq!(seen, [false, false, false, true]);
}

/// Whatever was sealed when a write failed is not to be posted: a restart would seal the next
/// message with the same key.
#[tokio::test]
async fn what_was_sealed_under_a_failed_write_waits_for_one_that_works() {
    let inner = Arc::new(Mutex::new(session()));
    let sealed = {
        let mut s = inner.lock().await;
        s.persist().unwrap();
        assert!(s.what_was_sealed().is_on_disk());
        let beside = crate::privfile::beside(&s.history_path());
        std::fs::create_dir(&beside).unwrap();
        note(&mut s, "a");
        assert!(s.persist().is_err());
        std::fs::remove_dir(&beside).unwrap();
        s.what_was_sealed()
    };
    assert!(!sealed.is_on_disk());
    sealed.on_disk(&inner).await.unwrap();
    assert!(found(&*inner.lock().await).message("bob", "a").is_some());
}
