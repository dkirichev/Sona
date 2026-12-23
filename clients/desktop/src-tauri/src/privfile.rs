//! Private-by-default writes for everything Sona keeps at rest (SP-15).
//!
//! Every at-rest file used to go out through a plain `std::fs::write`, which creates
//! with `0666 & ~umask` — typically **0644** — inside an app-data directory created
//! 0755. On a shared Linux desktop that means any other local user can read
//! `vault.bin`, `history.bin`, `prefs.json`, the quick-unlock blobs, and the whole
//! call-control store.
//!
//! With a working keyring the v2 vault is device-bound and this is defence in depth.
//! **Without** one — a headless box, or no Secret Service — the vault falls back to v1
//! (password-only), and any local user can copy it and brute-force it offline: exactly
//! the attack the v2 vault exists to remove. Argon2id at 64 MiB / t=3 is a real cost,
//! not an infinite one, and a weak password falls.
//!
//! This is not the primary control and should not be read as one. The device-bound v2
//! vault is; a shared multi-user host stays outside the endpoint threat model regardless
//! of file modes. What this removes is the free copy.
//!
//! Centralized in one helper on purpose: the mode has to be set at *create* time, and
//! `std::fs::write` takes no mode, so the alternative was ~8 open-coded `OpenOptions`
//! chains — eight chances for a new write site to quietly go back to 0644.
//!
//! Windows and Android need nothing here (per-user and per-app respectively) and
//! `.mode()` does not compile there, so the mode is `#[cfg(unix)]` and the write is
//! otherwise ordinary.

use std::fs::File;
use std::io::{Result, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Owner-only file mode.
#[cfg(unix)]
const PRIVATE_FILE: u32 = 0o600;
/// Owner-only directory mode.
#[cfg(unix)]
const PRIVATE_DIR: u32 = 0o700;

/// Write `bytes` to `path`, owner-readable only, replacing what was there
/// ([`replace_private`] for one file).
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    replace_private(&[(path, bytes)])
}

/// Write several files, each replaced whole: its bytes go to a file beside it first, and only
/// when every one of them is on the disk are they moved into place, in the order given.
///
/// Emptying a file and filling it again lost what was in it to a kill in between: an empty or
/// cut history does not parse and opens as a fresh one — every chat gone — and an empty vault
/// is the account gone. It also left the vault and the history one write apart, so that a kill
/// between the two could keep a ratchet that had moved on without the message it moved for.
/// What is left of that gap is two renames, and a kill between them leaves the second file
/// beside its place, complete: whoever reads the two finishes that (`Session::read_history`).
///
/// **On the disk, not only written**: a rename may reach it before the bytes of the file it
/// names, and the power going in between would leave an empty file under the real name. The
/// directory is flushed after the renames, so that what the caller does next (post an envelope,
/// tell the relay a message has been taken) does not outlive the state it was done from: a
/// ratchet that comes back from before a post would use its key a second time.
///
/// Callers write one set of files at a time (the session lock is held).
pub(crate) fn replace_private<P: AsRef<Path>, B: AsRef<[u8]>>(files: &[(P, B)]) -> Result<()> {
    #[cfg(test)]
    counted::write(files);
    replace(&Os, files)
}

/// What replacing files asks of the system, a call each — so that a test can see in which
/// order.
trait Disk {
    type Open;
    /// Write `bytes` to `path`, created owner-only or emptied first.
    fn write(&self, path: &Path, bytes: &[u8]) -> Result<Self::Open>;
    /// Wait until what was written to `file` is on the disk.
    fn sync(&self, file: Self::Open) -> Result<()>;
    fn rename(&self, from: &Path, to: &Path) -> Result<()>;
    fn remove(&self, path: &Path);
    /// Wait until the names in `dir` are on the disk, where the system lets one ask for that.
    fn sync_dir(&self, dir: &Path);
}

/// How often, and how far apart, a rename that is refused is tried again: on Windows a virus
/// scanner or an indexer that has the old file open refuses it, for a moment.
const RENAME_TRIES: u32 = 5;
const RENAME_PAUSE: Duration = Duration::from_millis(20);

fn replace<D: Disk, P: AsRef<Path>, B: AsRef<[u8]>>(disk: &D, files: &[(P, B)]) -> Result<()> {
    // All written, then all flushed: the first flush often takes the others along.
    let written: Result<Vec<D::Open>> = files
        .iter()
        .map(|(path, bytes)| disk.write(&beside(path.as_ref()), bytes.as_ref()))
        .collect();
    let on_disk = written.and_then(|open| open.into_iter().try_for_each(|file| disk.sync(file)));
    if let Err(e) = on_disk {
        for (path, _) in files {
            disk.remove(&beside(path.as_ref()));
        }
        return Err(e);
    }
    for (path, bytes) in files {
        let path = path.as_ref();
        let new = beside(path);
        if !put_in_place(disk, path) {
            // It cannot be replaced, but it can perhaps still be written, as it always was. The
            // file beside it stays until that is on the disk.
            disk.write(path, bytes.as_ref())
                .and_then(|file| disk.sync(file))?;
            disk.remove(&new);
        }
    }
    let mut synced: Vec<&Path> = Vec::new();
    for dir in files.iter().filter_map(|(path, _)| path.as_ref().parent()) {
        if !synced.contains(&dir) {
            disk.sync_dir(dir);
            synced.push(dir);
        }
    }
    Ok(())
}

/// What was written beside `path` takes its place. False if the system will not have it.
fn put_in_place<D: Disk>(disk: &D, path: &Path) -> bool {
    let new = beside(path);
    (1..=RENAME_TRIES).any(|n| {
        if n > 1 {
            std::thread::sleep(RENAME_PAUSE);
        }
        disk.rename(&new, path).is_ok()
    })
}

/// Put `path`'s next contents in place: a write that was cut short had them on the disk.
pub(crate) fn finish(path: &Path) {
    if put_in_place(&Os, path) {
        if let Some(dir) = path.parent() {
            Os.sync_dir(dir);
        }
    }
}

/// The real one.
struct Os;

impl Disk for Os {
    type Open = File;

    fn write(&self, path: &Path, bytes: &[u8]) -> Result<File> {
        #[cfg(test)]
        steps::before(path);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(PRIVATE_FILE);
        }
        let mut file = opts.open(path)?;
        file.write_all(bytes)?;
        // `mode()` only applies when the file is newly created: one left there by an older
        // build at 0644 would otherwise keep it.
        harden_existing(path);
        Ok(file)
    }

    fn sync(&self, file: File) -> Result<()> {
        file.sync_all()
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<()> {
        #[cfg(test)]
        steps::before(to);
        std::fs::rename(from, to)
    }

    fn remove(&self, path: &Path) {
        let _ = std::fs::remove_file(path);
    }

    /// Best effort: a filesystem that cannot do it has nothing better to offer. Windows has no
    /// such call; NTFS journals the rename, and it reaches the disk in its own time.
    fn sync_dir(&self, _dir: &Path) {
        #[cfg(unix)]
        if let Ok(dir) = File::open(_dir) {
            let _ = dir.sync_all();
        }
    }
}

/// What a test wants to see of a directory's files each time one of them is about to change: the
/// moments a kill can come at.
#[cfg(test)]
pub(crate) mod steps {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    type Look = Arc<dyn Fn() + Send + Sync>;
    static LOOKS: Mutex<Option<HashMap<PathBuf, Look>>> = Mutex::new(None);

    pub(crate) fn look(dir: &Path, look: impl Fn() + Send + Sync + 'static) {
        let mut looks = LOOKS.lock().unwrap();
        looks
            .get_or_insert_default()
            .insert(dir.to_path_buf(), Arc::new(look));
    }

    pub(super) fn before(path: &Path) {
        let look = path.parent().and_then(|dir| {
            let looks = LOOKS.lock().unwrap();
            looks.as_ref()?.get(dir).cloned()
        });
        if let Some(look) = look {
            look();
        }
    }
}

/// How often each directory's files were replaced, for the tests that keep it down.
#[cfg(test)]
pub(crate) mod counted {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    static WRITES: Mutex<Option<HashMap<PathBuf, usize>>> = Mutex::new(None);

    pub(super) fn write<P: AsRef<Path>, B>(files: &[(P, B)]) {
        let Some(dir) = files.first().and_then(|(path, _)| path.as_ref().parent()) else {
            return;
        };
        let mut writes = WRITES.lock().unwrap();
        *writes
            .get_or_insert_default()
            .entry(dir.to_path_buf())
            .or_default() += 1;
    }

    /// How often so far for `dir`.
    pub(crate) fn writes_in(dir: &Path) -> usize {
        let writes = WRITES.lock().unwrap();
        writes
            .as_ref()
            .and_then(|w| w.get(dir))
            .copied()
            .unwrap_or(0)
    }
}

/// Where `path`'s next contents are written before they replace it.
pub(crate) fn beside(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".new");
    path.with_file_name(name)
}

/// Create `path` as a directory tree, owner-only.
pub(crate) fn create_dir_private(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(PRIVATE_DIR));
    }
    Ok(())
}

/// Tighten an existing file to owner-only. Best-effort and silent: a file we do not own
/// (or a filesystem without Unix modes) is not worth failing a write over.
#[cfg(unix)]
pub(crate) fn harden_existing(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(PRIVATE_FILE));
}

#[cfg(not(unix))]
pub(crate) fn harden_existing(_path: &Path) {}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode_of(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn written_files_and_dirs_are_owner_only() {
        let dir = std::env::temp_dir().join(format!("sona-privfile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        create_dir_private(&dir).unwrap();
        assert_eq!(mode_of(&dir), PRIVATE_DIR);

        let f = dir.join("vault.bin");
        write_private(&f, b"secret").unwrap();
        assert_eq!(mode_of(&f), PRIVATE_FILE);
        assert_eq!(std::fs::read(&f).unwrap(), b"secret");

        // A file an older build left world-readable is tightened on the next write, not
        // left at 0644 forever — `mode()` alone only applies to a *new* file.
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_private(&f, b"again").unwrap();
        assert_eq!(mode_of(&f), PRIVATE_FILE);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_replaced_file_is_never_seen_empty_and_a_failed_write_leaves_the_old_one() {
        let dir = std::env::temp_dir().join(format!("sona-replace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        create_dir_private(&dir).unwrap();
        let (vault, history) = (dir.join("vault.bin"), dir.join("history.bin"));
        let write = |v: &str, h: &str| replace_private(&[(vault.clone(), v), (history.clone(), h)]);
        write("v1", "h1").unwrap();
        assert_eq!(mode_of(&history), PRIVATE_FILE);
        // A reader that opened the old one still has all of it.
        let mut open = std::fs::File::open(&history).unwrap();
        write("v2", "h2").unwrap();
        let mut was = String::new();
        std::io::Read::read_to_string(&mut open, &mut was).unwrap();
        assert_eq!(
            was, "h1",
            "emptied under a reader: a kill there would have lost it"
        );
        assert_eq!(std::fs::read(&vault).unwrap(), b"v2");
        // The second file cannot be written: neither is touched.
        std::fs::create_dir(beside(&history)).unwrap();
        assert!(write("v3", "h3").is_err());
        assert_eq!(std::fs::read(&vault).unwrap(), b"v2");
        assert_eq!(std::fs::read(&history).unwrap(), b"h2");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// What is asked of the disk, and in which order.
#[cfg(test)]
mod order_tests {
    use super::*;
    use std::cell::RefCell;

    /// Writes down what it is asked, by file name.
    #[derive(Default)]
    struct Watched {
        asked: RefCell<Vec<String>>,
        /// Fail the call that reads so…
        fails: Option<&'static str>,
        /// …this often.
        times: RefCell<u32>,
    }

    impl Watched {
        fn failing(call: &'static str, times: u32) -> Self {
            Self {
                fails: Some(call),
                times: RefCell::new(times),
                ..Self::default()
            }
        }

        fn ask(&self, call: String) -> Result<()> {
            let fail = self.fails == Some(call.as_str()) && *self.times.borrow() > 0;
            self.asked.borrow_mut().push(call);
            if fail {
                *self.times.borrow_mut() -= 1;
                return Err(std::io::Error::other("no"));
            }
            Ok(())
        }
    }

    fn name(path: &Path) -> String {
        path.file_name().unwrap().to_string_lossy().into_owned()
    }

    impl Disk for Watched {
        type Open = String;
        fn write(&self, path: &Path, _: &[u8]) -> Result<String> {
            self.ask(format!("write {}", name(path)))?;
            Ok(name(path))
        }
        fn sync(&self, file: String) -> Result<()> {
            self.ask(format!("sync {file}"))
        }
        fn rename(&self, from: &Path, to: &Path) -> Result<()> {
            self.ask(format!("{} becomes {}", name(from), name(to)))
        }
        fn remove(&self, path: &Path) {
            let _ = self.ask(format!("remove {}", name(path)));
        }
        fn sync_dir(&self, dir: &Path) {
            let _ = self.ask(format!("sync {}", name(dir)));
        }
    }

    fn write(disk: Watched) -> (bool, Vec<String>) {
        let dir = Path::new("dir");
        let files = [(dir.join("vault"), "v"), (dir.join("history"), "h")];
        (replace(&disk, &files).is_ok(), disk.asked.into_inner())
    }

    /// No file takes another's place before its bytes are on the disk, and the new names are
    /// before anyone is told the write is done; the vault first.
    #[test]
    fn a_file_is_on_the_disk_before_it_replaces_the_old_one() {
        let (ok, asked) = write(Watched::default());
        assert!(ok);
        assert_eq!(
            asked,
            [
                "write vault.new",
                "write history.new",
                "sync vault.new",
                "sync history.new",
                "vault.new becomes vault",
                "history.new becomes history",
                "sync dir",
            ]
        );
    }

    /// One that did not get to the disk replaces nothing.
    #[test]
    fn what_did_not_get_to_the_disk_replaces_nothing() {
        for call in ["write history.new", "sync vault.new", "sync history.new"] {
            let (ok, asked) = write(Watched::failing(call, 1));
            assert!(!ok, "{call}");
            assert!(!asked.iter().any(|a| a.contains("becomes")), "{asked:?}");
            assert!(asked.ends_with(&["remove vault.new".into(), "remove history.new".into()]));
        }
    }

    /// The old file is held open for a moment (Windows): the rename is tried again. For good:
    /// it is written where it is, and what was put beside it stays until that is on the disk.
    #[test]
    fn a_rename_refused_for_a_moment_is_tried_again() {
        let refused = "history.new becomes history";
        let (ok, asked) = write(Watched::failing(refused, 2));
        assert!(ok);
        assert_eq!(asked.iter().filter(|a| *a == refused).count(), 3);
        assert!(!asked.contains(&"write history".to_string()), "{asked:?}");
        let (ok, asked) = write(Watched::failing(refused, u32::MAX));
        assert!(ok);
        assert!(asked.ends_with(&[
            refused.into(),
            "write history".into(),
            "sync history".into(),
            "remove history.new".into(),
            "sync dir".into(),
        ]));
    }
}
