//! For an operator, before an update: does this version start on the relay's own database, and
//! what does it find in the log? Works on a copy it makes itself, so the file named is only
//! read. Copy the live database together with its `-wal` file, or with `sqlite3 … .backup`.
//!
//! ```text
//! SONA_CHECK_DB=/path/to/copy.sqlite cargo test -p server --test startup_check -- --ignored --nocapture
//! ```
//!
//! `RELEASE_GRACE_SECS` if the relay runs with one. `STORAGE_KEY` is not needed: the log is in
//! the clear; without it the check says nothing about the queue and the directory.

use kt_log::{keys_of_binding, keys_of_roster, KeysRefused, KtLog, KtRecord};
use server::{AppState, Config, Db};

#[test]
#[ignore = "needs a copy of a relay's database (SONA_CHECK_DB)"]
fn this_version_starts_on_the_database() {
    let source = std::env::var("SONA_CHECK_DB").expect("SONA_CHECK_DB names the database copy");
    let dir = std::env::temp_dir().join(format!("sona-startup-check-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let copy = dir.join("copy.sqlite").to_string_lossy().into_owned();
    std::fs::copy(&source, &copy).expect("the database can be read");
    for tail in ["-wal", "-shm"] {
        if std::path::Path::new(&format!("{source}{tail}")).exists() {
            std::fs::copy(format!("{source}{tail}"), format!("{copy}{tail}")).unwrap();
        }
    }
    let result = std::panic::catch_unwind(|| check(&copy));
    let _ = std::fs::remove_dir_all(&dir);
    result.expect("this version does not start on it");
}

fn check(path: &str) {
    let grace = std::env::var("RELEASE_GRACE_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(kt_log::RELEASE_GRACE_SECS);
    let open = || Db::open(path, &[0; 32]).expect("it opens");

    let db = open();
    let records = db.load_kt_records().expect("the log can be read");
    let proofs = db.load_key_proofs().expect("the key proofs can be read");
    let (mut malformed, mut twice, mut bindings) = (0, 0, 0);
    for record in &records {
        let keys = match record {
            KtRecord::Binding(entry) => {
                bindings += 1;
                keys_of_binding(entry).map(|_| ())
            }
            KtRecord::Roster(roster) => keys_of_roster(roster).map(|_| ()),
        };
        match keys {
            Err(KeysRefused::Malformed) => malformed += 1,
            Err(_) => twice += 1,
            Ok(()) => {}
        }
    }
    drop(db);

    let config = Config {
        release_grace_secs: grace,
        ..Config::default()
    };
    // As the relay does at every start, twice: the second finds what the first left.
    for _ in 0..2 {
        let state = AppState::persistent(config.clone(), KtLog::generate(), open());
        let inner = state.inner.lock().unwrap();
        let stats = inner.kt.pairs().stats();
        println!(
            "records on disk: {} ({} bindings, {} rosters), loaded: {}, skipped: {}",
            records.len(),
            bindings,
            records.len() - bindings,
            inner.kt.size(),
            records.len() - inner.kt.size(),
        );
        println!(
            "identity keys: {}; key proofs: {} on disk, {} held; inconsistent pairs: {}",
            stats.keys,
            proofs.len(),
            stats.proven,
            stats.contradicting,
        );
        println!("records with a malformed key: {malformed}, with a key listed twice: {twice}");
        assert_eq!(inner.kt.size(), records.len(), "every record loads");
    }
    println!("starts: yes");
}
