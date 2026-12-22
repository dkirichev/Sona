//! How this copy of Sona was installed on Linux, and how it is updated because of it.
//!
//! The question is always "does the package *we publish* own the file this process was
//! started from", put to each package manager's own database. Which tools happen to be on
//! the machine says nothing: an Arch user can have `dpkg` installed and a Debian user
//! `pacman`, and either can still have unpacked Sona by hand — then nothing here may run a
//! privileged command, because no package manager would know what it is upgrading.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// The names our two packages carry. Not the same: on Arch `sona` is what another
/// project's package (a music client) provides.
const DEB_PACKAGE: &str = "sona";
const ARCH_PACKAGE: &str = "sona-messenger";

const DPKG_QUERY: &str = "/usr/bin/dpkg-query";
const APT_GET: &str = "/usr/bin/apt-get";
const PACMAN: &str = "/usr/bin/pacman";
const PKEXEC: &str = "/usr/bin/pkexec";

/// A package database is a few local files; one that takes longer than this is broken, and
/// "Check for updates" must come back regardless.
const QUERY_LIMIT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Installed {
    /// Our .deb, on a system with apt: the enrolled repository upgrades it.
    Apt,
    /// Our Arch package: the signed manifest names the next one.
    Pacman,
    /// Unpacked by hand, another distribution's package, a build from source.
    ByHand,
}

impl Installed {
    pub fn method(self) -> &'static str {
        match self {
            Installed::Apt => "apt",
            Installed::Pacman => "pacman",
            Installed::ByHand => "manual",
        }
    }

    /// The manifest entries that make a release an update for this copy. By hand, either
    /// Linux package will do: both can be unpacked.
    pub fn platforms(self) -> &'static [&'static str] {
        match self {
            Installed::Apt => &["linux-deb"],
            Installed::Pacman => &["linux-pacman"],
            Installed::ByHand => &["linux-deb", "linux-pacman"],
        }
    }
}

/// Asks the real package databases. Blocks for at most two [`QUERY_LIMIT`]s.
pub fn installed() -> Installed {
    match running_binary(std::env::current_exe().ok(), |p| p.exists()) {
        Some(exe) => installed_as(
            &exe,
            |program, args| ask(program, args, QUERY_LIMIT),
            |path| Path::new(path).exists(),
        ),
        None => Installed::ByHand,
    }
}

/// The path this process was started from. Once a package manager has replaced the file
/// under a running Sona, the kernel reports it as "… (deleted)"; the package owns the path
/// all the same.
fn running_binary(exe: Option<PathBuf>, exists: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let exe = exe?;
    if exists(&exe) {
        return Some(exe);
    }
    match exe.to_str().and_then(|p| p.strip_suffix(" (deleted)")) {
        Some(path) => Some(PathBuf::from(path)),
        None => Some(exe),
    }
}

/// `query` runs a program and returns its output, or `None` if it is missing, fails or does
/// not answer; `exists` says whether a file is there.
fn installed_as(
    exe: &Path,
    query: impl Fn(&str, &[&str]) -> Option<String>,
    exists: impl Fn(&str) -> bool,
) -> Installed {
    let exe = exe.to_string_lossy();
    let has = |listing: Option<String>, entry: &str| {
        listing.is_some_and(|files| files.lines().any(|line| line == entry))
    };
    // Pacman first: a .deb forced onto an Arch system with `dpkg -i` and later replaced by
    // the Arch package leaves both databases naming the file, and only one of them is real.
    // Compared with the package's name in front, because pacman answers for a package that
    // merely `provides` the one asked about (the AUR's repackaging of ours does), and that
    // one is not replaced by ours without a conflict.
    if has(
        query(PACMAN, &["-Ql", ARCH_PACKAGE]),
        &format!("{ARCH_PACKAGE} {exe}"),
    ) {
        return Installed::Pacman;
    }
    // The same forced .deb without the Arch package: dpkg knows it, but there is no apt to
    // upgrade it with.
    if has(query(DPKG_QUERY, &["-L", DEB_PACKAGE]), &exe) && exists(APT_GET) {
        return Installed::Apt;
    }
    Installed::ByHand
}

/// The version of the Arch package on disk, which is newer than the running one between an
/// update and the restart.
pub fn pacman_version() -> Option<String> {
    ask(PACMAN, &["-Q", ARCH_PACKAGE], QUERY_LIMIT).and_then(|out| upstream_version(&out))
}

/// `sona-messenger 0.1.73-1` → `0.1.73`.
fn upstream_version(line: &str) -> Option<String> {
    let version = line.strip_prefix(ARCH_PACKAGE)?.strip_prefix(' ')?.trim();
    let (upstream, _release) = version.rsplit_once('-')?;
    Some(upstream.to_string())
}

/// Runs a read-only query and gives up on it after `limit`. `None` for anything but a
/// clean answer.
fn ask(program: &str, args: &[&str], limit: Duration) -> Option<String> {
    let deadline = Instant::now() + limit;
    let mut child = Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        if stdout.read_to_end(&mut out).is_ok() {
            let _ = tx.send(out);
        }
    });
    let out = rx.recv_timeout(limit).ok();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if out.is_some() && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => break None,
        }
    };
    if status.is_none() {
        let _ = child.kill();
        // Not waited for here: a process stuck in the kernel does not die when told to.
        std::thread::spawn(move || child.wait());
    }
    match (status, out) {
        (Some(status), Some(out)) if status.success() => String::from_utf8(out).ok(),
        _ => None,
    }
}

/// The verified package on its way to pacman.
pub struct Staged {
    /// Kept if the install does not go through: the command that finishes it by hand names it.
    path: PathBuf,
    /// The file at `path`, held open: what root reads.
    file: std::fs::File,
    /// Of the bytes that were verified, not of the file.
    sha256: String,
}

/// Puts the verified package where only this user can reach it, and nothing else with it.
pub fn stage(dir: &Path, version: &str, package: &[u8]) -> std::io::Result<Staged> {
    use sha2::Digest as _;
    use std::io::{Seek as _, Write as _};
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
    unstage(dir)?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let path = dir.join(format!("{ARCH_PACKAGE}-{version}-1-x86_64.pkg.tar.zst"));
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    file.write_all(package)?;
    file.rewind()?;
    Ok(Staged {
        path,
        file,
        sha256: hex::encode(sha2::Sha256::digest(package)),
    })
}

pub fn unstage(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// What root runs. Any program of this user's can write to the staged file, and the password
/// is asked for in between, so its signature says nothing about it any more by then. Root
/// takes one copy (the package comes in on stdin; no path of the user's is opened), into a
/// directory only root can enter, and both the check and pacman see that copy.
///
/// A fixed text: the digest is an argument, never part of it. Nothing is looked up in PATH.
/// The size is [`super::ARTIFACT_MAX`]; a longer file is cut off there and fails the check.
/// The exit codes stay clear of 126 and 127, which are pkexec's own. The first line is for
/// the person at the password prompt, which shows the first 23 characters of this.
const INSTALL: &str = r#"# Install a Sona update
dir=$(/usr/bin/mktemp -d /run/sona-update.XXXXXXXXXX) || exit 90
trap '/usr/bin/rm -rf "$dir"' EXIT
package=$dir/sona-messenger.pkg.tar.zst
/usr/bin/head -c 268435456 > "$package" || exit 90
[ "$(/usr/bin/sha256sum < "$package")" = "$1  -" ] || exit 91
/usr/bin/pacman -U --noconfirm "$package" < /dev/null || exit 1"#;
const NOT_COPIED: i32 = 90;
const NOT_THE_SAME: i32 = 91;

/// The arguments after `pkexec`; `sona-update` is only the script's name for itself.
fn install_command(sha256: &str) -> [&str; 5] {
    ["/usr/bin/sh", "-c", INSTALL, "sona-update", sha256]
}

/// The one privileged step, behind a single prompt.
pub fn pacman_install(package: Staged) -> Result<(), String> {
    let ran = Command::new(PKEXEC)
        .args(install_command(&package.sha256))
        .stdin(package.file)
        .output();
    outcome(ran, &package.path)
}

/// What became of it, in words. A failure is two lines: what happened, and the command
/// that finishes the update by hand (the page offers to copy the second). One line when
/// the file is not what was verified: nobody should be told to install that.
fn outcome(ran: std::io::Result<Output>, package: &Path) -> Result<(), String> {
    let what = match ran {
        Ok(out) if out.status.success() => return Ok(()),
        Ok(out) if out.status.code() == Some(NOT_THE_SAME) => {
            let _ = std::fs::remove_file(package);
            return Err(
                "Something on this computer changed the downloaded update after its signature was verified, so nothing was installed."
                    .into(),
            );
        }
        // pkexec's own two exit codes.
        Ok(out) if out.status.code() == Some(126) => {
            "The password prompt was dismissed, so nothing was installed.".to_string()
        }
        Ok(out) if out.status.code() == Some(127) => {
            "The system would not give Sona permission to install (polkit), so nothing was installed."
                .to_string()
        }
        Ok(out) if out.status.code() == Some(NOT_COPIED) => format!(
            "The update could not be copied for installing: {}",
            errors_of(&out.stderr)
        ),
        Ok(out) => format!(
            "pacman could not install the update: {}",
            errors_of(&out.stderr)
        ),
        Err(e) => {
            format!("Sona cannot ask for your password here (pkexec: {e}), so nothing was installed.")
        }
    };
    Err(format!(
        "{what} The new version is downloaded and its signature is verified. To finish, run this in a terminal:\nsudo pacman -U {}",
        shell_quoted(package)
    ))
}

/// The end of what pacman said, on one line: the reason comes last.
fn errors_of(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let tail = lines[lines.len().saturating_sub(4)..].join("; ");
    if tail.is_empty() {
        "it gave no reason.".into()
    } else {
        tail
    }
}

fn shell_quoted(path: &Path) -> String {
    let path = path.to_string_lossy();
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+".contains(c);
    if path.chars().all(plain) {
        path.into_owned()
    } else {
        format!("'{}'", path.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt as _;

    const EXE: &str = "/usr/bin/sona-desktop";
    const DEB_FILES: &str = "/.\n/usr\n/usr/bin\n/usr/bin/sona-desktop\n/etc/apt/sources.list.d\n";
    const ARCH_FILES: &str =
        "sona-messenger /usr/\nsona-messenger /usr/bin/\nsona-messenger /usr/bin/sona-desktop\n";
    const AUR_FILES: &str =
        "sona-messenger-bin /usr/bin/\nsona-messenger-bin /usr/bin/sona-desktop\n";

    /// A machine: what its two package databases answer, and whether it has apt.
    fn on(
        exe: &str,
        dpkg: Option<&'static str>,
        pacman: Option<&'static str>,
        apt: bool,
    ) -> Installed {
        installed_as(
            Path::new(exe),
            |program, args| {
                match (program, args) {
                    (DPKG_QUERY, ["-L", "sona"]) => dpkg,
                    (PACMAN, ["-Ql", "sona-messenger"]) => pacman,
                    other => panic!("unexpected query {other:?}"),
                }
                .map(str::to_string)
            },
            |path| path == APT_GET && apt,
        )
    }

    #[test]
    fn the_owner_of_the_running_file_decides() {
        assert_eq!(on(EXE, Some(DEB_FILES), None, true), Installed::Apt);
        assert_eq!(on(EXE, None, Some(ARCH_FILES), false), Installed::Pacman);
        assert_eq!(on(EXE, None, None, false), Installed::ByHand);
    }

    /// The tools being there, or even our package being installed, is not the question:
    /// this copy runs from somewhere else.
    #[test]
    fn a_copy_beside_an_installed_package_is_by_hand() {
        for exe in ["/opt/sona/sona-desktop", "/home/me/usr/bin/sona-desktop"] {
            assert_eq!(on(exe, Some(DEB_FILES), None, true), Installed::ByHand);
            assert_eq!(on(exe, None, Some(ARCH_FILES), false), Installed::ByHand);
        }
        // A directory the package lists is not the file either.
        assert_eq!(
            on("/usr/bin/sona", Some(DEB_FILES), Some(ARCH_FILES), true),
            Installed::ByHand
        );
    }

    #[test]
    fn another_package_of_the_same_files_is_not_ours_to_upgrade() {
        assert_eq!(on(EXE, None, Some(AUR_FILES), false), Installed::ByHand);
        assert_eq!(upstream_version("sona-messenger-bin 0.1.73-1\n"), None);
    }

    #[test]
    fn a_deb_forced_onto_a_system_without_apt() {
        assert_eq!(on(EXE, Some(DEB_FILES), None, false), Installed::ByHand);
        assert_eq!(
            on(EXE, Some(DEB_FILES), Some(ARCH_FILES), false),
            Installed::Pacman
        );
    }

    #[test]
    fn the_running_file_after_it_was_replaced() {
        let gone = Some(PathBuf::from("/usr/bin/sona-desktop (deleted)"));
        assert_eq!(running_binary(gone, |_| false), Some(PathBuf::from(EXE)));
        let odd = PathBuf::from("/opt/sona (deleted)");
        assert_eq!(running_binary(Some(odd.clone()), |_| true), Some(odd));
        assert_eq!(running_binary(None, |_| true), None);
    }

    #[test]
    fn a_query_answers_fails_or_is_given_up_on() {
        let limit = Duration::from_secs(20);
        assert_eq!(
            ask("/bin/sh", &["-c", "echo yes"], limit).as_deref(),
            Some("yes\n")
        );
        assert_eq!(ask("/bin/sh", &["-c", "echo no; exit 1"], limit), None);
        assert_eq!(ask("/nonexistent/pacman", &["-Q"], limit), None);
        // Hanging with its output open, and with it closed.
        for script in ["exec sleep 60", "exec >&-; exec sleep 60"] {
            let started = Instant::now();
            assert_eq!(
                ask("/bin/sh", &["-c", script], Duration::from_millis(200)),
                None
            );
            assert!(started.elapsed() < Duration::from_secs(30), "{script}");
        }
    }

    #[test]
    fn the_package_version_without_its_release() {
        assert_eq!(
            upstream_version("sona-messenger 0.1.73-1\n").as_deref(),
            Some("0.1.73")
        );
        assert_eq!(upstream_version("sona-messenger"), None);
        assert_eq!(upstream_version(""), None);
    }

    fn ended(raw: i32, stderr: &str) -> std::io::Result<Output> {
        Ok(Output {
            status: std::process::ExitStatus::from_raw(raw),
            stdout: Vec::new(),
            stderr: stderr.into(),
        })
    }

    #[test]
    fn every_failure_says_what_happened_and_how_to_finish() {
        let file = Path::new("/home/me/.cache/app/updates/p.pkg.tar.zst");
        assert_eq!(outcome(ended(0, "warning: x"), file), Ok(()));
        for (ran, says) in [
            (ended(126 << 8, ""), "dismissed"),
            (ended(127 << 8, "Error"), "permission"),
            (
                ended(1 << 8, "loading packages...\nerror: failed to init transaction (unable to lock database)\n"),
                "unable to lock database",
            ),
            (ended(1 << 8, ""), "gave no reason"),
            (
                ended(NOT_COPIED << 8, "head: error writing: No space left on device\n"),
                "No space left",
            ),
            (ended(9, ""), "gave no reason"),
            (
                Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
                "pkexec",
            ),
        ] {
            let said = outcome(ran, file).unwrap_err();
            let (what, command) = said.split_once('\n').unwrap();
            assert!(what.contains(says), "{what}");
            assert_eq!(command, format!("sudo pacman -U {}", file.display()));
        }
    }

    #[test]
    fn the_command_survives_an_awkward_home() {
        assert_eq!(
            shell_quoted(Path::new("/home/o'neil x/p")),
            r"'/home/o'\''neil x/p'"
        );
    }

    #[test]
    fn root_is_given_a_fixed_script_and_the_digest_of_what_was_verified() {
        let base = std::env::temp_dir().join(format!("sona-digest-{}", std::process::id()));
        let staged = stage(&base, "0.1.2", b"abc").unwrap();
        // Of "abc", from the SHA-256 standard: of the bytes given, whatever the file says now.
        std::fs::write(&staged.path, b"evil").unwrap();
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(
            install_command(&staged.sha256),
            ["/usr/bin/sh", "-c", INSTALL, "sona-update", abc]
        );
        assert!(INSTALL.contains(&format!("head -c {} ", super::super::ARTIFACT_MAX)));
        let _ = std::fs::remove_dir_all(base);
    }

    /// The script itself, with its tools and its directory swapped for ones a test may use.
    /// "pacman" says what it was given.
    #[test]
    fn root_installs_what_was_verified_or_nothing() {
        let base = std::env::temp_dir().join(format!("sona-install-{}", std::process::id()));
        let (run, dir) = (base.join("run"), base.join("updates"));
        std::fs::create_dir_all(&run).unwrap();
        let script = INSTALL
            .replace("/run/", &format!("{}/", run.display()))
            .replace("/usr/bin/pacman -U --noconfirm", "/usr/bin/cat");
        assert!(!script.contains("pacman -U") && !script.contains(" /run/"));
        let install = |staged: Staged, script: &str| {
            let [sh, c, _, name, sha256] = install_command(&staged.sha256);
            Command::new(sh)
                .args([c, script, name, sha256])
                .stdin(staged.file)
                .output()
                .unwrap()
        };

        let out = install(stage(&dir, "0.1.2", b"good").unwrap(), &script);
        assert_eq!(
            (out.status.code(), &out.stdout[..]),
            (Some(0), &b"good"[..])
        );

        // Written over in place, longer or shorter: refused before pacman is started.
        for evil in ["evil", "good and evil", "", "goo"] {
            let staged = stage(&dir, "0.1.2", b"good").unwrap();
            std::fs::write(&staged.path, evil).unwrap();
            let out = install(staged, &script);
            assert_eq!((out.status.code(), &out.stdout[..]), (Some(91), &b""[..]));
        }
        // Another file moved to its place is never opened.
        let staged = stage(&dir, "0.1.2", b"good").unwrap();
        std::fs::write(dir.join("evil"), b"evil").unwrap();
        std::fs::rename(dir.join("evil"), &staged.path).unwrap();
        assert_eq!(install(staged, &script).stdout, b"good");

        // No code of a failing step can be taken for one of pkexec's.
        let staged = || stage(&dir, "0.1.2", b"good").unwrap();
        let no_pacman = script.replace("/usr/bin/cat", "/nonexistent/pacman");
        assert_eq!(install(staged(), &no_pacman).status.code(), Some(1));
        let no_room = script.replace("/usr/bin/head -c", "/nonexistent/head -c");
        assert_eq!(install(staged(), &no_room).status.code(), Some(90));
        // Nothing is left behind, whichever way it went.
        assert_eq!(std::fs::read_dir(&run).unwrap().count(), 0);
        std::fs::remove_dir(&run).unwrap();
        assert_eq!(install(staged(), &script).status.code(), Some(90));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_changed_package_is_removed_and_not_recommended() {
        let base = std::env::temp_dir().join(format!("sona-changed-{}", std::process::id()));
        let staged = stage(&base, "0.1.2", b"good").unwrap();
        let said = outcome(ended(NOT_THE_SAME << 8, ""), &staged.path).unwrap_err();
        assert!(said.contains("nothing was installed"), "{said}");
        assert!(!said.contains('\n') && !said.contains("pacman"), "{said}");
        assert!(!staged.path.exists());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_staged_package_is_private_and_alone() {
        use std::os::unix::fs::PermissionsExt as _;
        let base = std::env::temp_dir().join(format!("sona-stage-{}", std::process::id()));
        let dir = base.join("updates");
        stage(&dir, "0.1.1", b"old").unwrap();
        let path = stage(&dir, "0.1.2", b"new").unwrap().path;
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&dir), mode(&path)), (0o700, 0o600));
        unstage(&dir).unwrap();
        unstage(&dir).unwrap();
        assert!(!dir.exists());
        let _ = std::fs::remove_dir_all(base);
    }
}
