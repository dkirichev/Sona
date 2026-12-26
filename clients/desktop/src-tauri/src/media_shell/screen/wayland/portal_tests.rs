//! The portal's side of a share played by a stand-in on a bus of the test's own: what the
//! dance is in good order, and what happens when it is not. Needs `dbus-daemon`, which a
//! machine without it (a minimal container) skips with a word.

use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use zbus::message::Header;

use super::*;

type Dict = HashMap<String, OwnedValue>;
type Log = Arc<Mutex<Vec<String>>>;

struct Bus {
    daemon: Child,
    address: String,
    dir: std::path::PathBuf,
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Bus {
    fn start(name: &str) -> Option<Bus> {
        let dir = std::env::temp_dir().join(format!("sona-portal-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a directory for the bus");
        let conf = dir.join("bus.conf");
        let address = format!("unix:path={}", dir.join("bus").display());
        // No service directories: nothing of the machine's is ever started by this bus.
        let text = format!(
            "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\" \
             \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\"><busconfig>\
             <type>session</type><listen>{address}</listen><policy context=\"default\">\
             <allow send_destination=\"*\" eavesdrop=\"true\"/><allow eavesdrop=\"true\"/>\
             <allow own=\"*\"/></policy></busconfig>"
        );
        std::fs::write(&conf, text).expect("the bus's configuration");
        let daemon = Command::new("dbus-daemon")
            .arg("--nofork")
            .arg(format!("--config-file={}", conf.display()))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let Ok(daemon) = daemon else {
            eprintln!("skipped: no dbus-daemon on this machine");
            let _ = std::fs::remove_dir_all(&dir);
            return None;
        };
        let bus = Bus {
            daemon,
            address,
            dir,
        };
        let from = Instant::now();
        // The file is there before the bus listens on it.
        while std::os::unix::net::UnixStream::connect(bus.dir.join("bus")).is_err() {
            assert!(from.elapsed() < Duration::from_secs(10), "no bus");
            std::thread::sleep(Duration::from_millis(10));
        }
        Some(bus)
    }

    /// This process's sockets that are connected to this bus. (Not all its descriptors:
    /// other tests open and close theirs meanwhile.)
    fn sockets(&self) -> usize {
        let bus = self.dir.join("bus");
        let to_the_bus = |fd: std::os::fd::RawFd| {
            let mut to = [0u8; std::mem::size_of::<libc::sockaddr_un>()];
            let mut len = to.len() as libc::socklen_t;
            // SAFETY: room for the address and its length. A number that is no socket, or
            // was closed since it was listed, is an error.
            let got = unsafe { libc::getpeername(fd, to.as_mut_ptr().cast(), &mut len) };
            let path = std::mem::offset_of!(libc::sockaddr_un, sun_path);
            let path = to[path..].split(|b| *b == 0).next().unwrap_or(&[]);
            got == 0 && path == bus.as_os_str().as_encoded_bytes()
        };
        std::fs::read_dir("/proc/self/fd")
            .expect("our descriptors")
            .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
            .filter(|fd| to_the_bus(*fd))
            .count()
    }

    async fn connect(&self) -> Connection {
        let made = zbus::connection::Builder::address(self.address.as_str())
            .expect("an address")
            .build();
        made.await.expect("a connection to the test's bus")
    }
}

/// What the stand-in answers `Start` with.
#[derive(Clone, Copy, PartialEq)]
enum Start {
    Grants,
    /// `Response` with this code.
    Refuses(u32),
    /// The dialog stays up.
    Asks,
    /// As `Grants`, but the user is asked in `SelectSources`, and takes their time: how the
    /// wlroots and Hyprland portals do it.
    Earlier,
}

struct Desktop {
    start: Start,
    log: Log,
}

struct Closes(&'static str, Log);

#[zbus::interface(name = "org.freedesktop.portal.Request")]
impl Closes {
    fn close(&self) {
        self.1.lock().unwrap().push(format!("{} closed", self.0));
    }
}

struct Session(Closes);

#[zbus::interface(name = "org.freedesktop.portal.Session")]
impl Session {
    fn close(&self) {
        self.0.close();
    }
}

fn dict<const N: usize>(entries: [(&str, Value<'static>); N]) -> Dict {
    let own = |v: Value<'static>| v.try_into().expect("no descriptors in it");
    entries.map(|(k, v)| (k.to_string(), own(v))).into()
}

fn text(options: &Dict, key: &str) -> String {
    String::try_from(options[key].try_clone().unwrap()).expect("a token")
}

fn path_of(kind: &str, h: &Header<'_>, token: &str) -> OwnedObjectPath {
    let who = h
        .sender()
        .unwrap()
        .trim_start_matches(':')
        .replace('.', "_");
    ObjectPath::try_from(format!("{ROOT}/{kind}/{who}/{token}"))
        .unwrap()
        .into()
}

async fn answer(conn: &Connection, h: &Header<'_>, to: &OwnedObjectPath, code: u32, with: Dict) {
    let sender = h.sender().map(|s| s.to_owned());
    conn.emit_signal(sender, to, REQUEST, "Response", &(code, with))
        .await
        .unwrap();
}

#[zbus::interface(name = "org.freedesktop.portal.ScreenCast")]
impl Desktop {
    // Every answer goes out before its method returns, which is as early as it can be.
    async fn create_session(
        &self,
        options: Dict,
        #[zbus(header)] h: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> OwnedObjectPath {
        let session = path_of("session", &h, &text(&options, "session_handle_token"));
        let closes = Session(Closes("session", self.log.clone()));
        conn.object_server().at(&session, closes).await.unwrap();
        let request = path_of("request", &h, &text(&options, "handle_token"));
        let handle = dict([("session_handle", session.to_string().into())]);
        answer(conn, &h, &request, 0, handle).await;
        request
    }

    async fn select_sources(
        &self,
        _session: OwnedObjectPath,
        options: Dict,
        #[zbus(header)] h: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> OwnedObjectPath {
        let word = |k: &str| u32::try_from(options[k].try_clone().unwrap()).unwrap();
        let said = format!("types {} cursor {}", word("types"), word("cursor_mode"));
        self.log.lock().unwrap().push(said);
        let request = path_of("request", &h, &text(&options, "handle_token"));
        if self.start != Start::Earlier {
            answer(conn, &h, &request, 0, dict([])).await;
            return request;
        }
        let (conn, to) = (conn.clone(), request.clone());
        let sender = h.sender().map(|s| s.to_owned());
        std::thread::spawn(move || {
            std::thread::sleep(ANSWER + Duration::from_secs(1));
            let none = (0u32, Dict::new());
            zbus::block_on(conn.emit_signal(sender, &to, REQUEST, "Response", &none)).unwrap();
        });
        request
    }

    async fn start(
        &self,
        _session: OwnedObjectPath,
        _parent: String,
        options: Dict,
        #[zbus(header)] h: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> OwnedObjectPath {
        let request = path_of("request", &h, &text(&options, "handle_token"));
        let closes = Closes("question", self.log.clone());
        conn.object_server().at(&request, closes).await.unwrap();
        self.log.lock().unwrap().push(format!("asks {}", *request));
        let one = HashMap::from([
            ("size", Value::from((1280i32, 720i32))),
            ("source_type", Value::from(WINDOW)),
        ]);
        match self.start {
            Start::Grants | Start::Earlier => {
                let streams = dict([("streams", vec![(42u32, one)].into())]);
                answer(conn, &h, &request, 0, streams).await;
            }
            Start::Refuses(code) => answer(conn, &h, &request, code, dict([])).await,
            Start::Asks => {}
        }
        request
    }

    #[zbus(property)]
    fn available_source_types(&self) -> u32 {
        MONITOR | WINDOW | 4
    }

    #[zbus(property)]
    fn available_cursor_modes(&self) -> u32 {
        7
    }
}

/// Runs `body` with a bus, the stand-in desktop on it, and what it was told.
fn with_desktop<F>(name: &str, start: Start, body: impl FnOnce(Arc<Bus>, Connection, Log) -> F)
where
    F: Future<Output = ()>,
{
    let Some(bus) = Bus::start(name) else {
        return;
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let bus = Arc::new(bus);
        let desktop = bus.connect().await;
        let log = Log::default();
        let cast = Desktop {
            start,
            log: log.clone(),
        };
        desktop.object_server().at(ROOT, cast).await.unwrap();
        desktop.request_name(DESKTOP).await.unwrap();
        let _there = desktop.clone(); // a body that has no use for it drops its own
        let body = body(bus, desktop, log);
        let done = tokio::time::timeout(Duration::from_secs(30), body).await;
        done.expect("nothing hangs");
    });
}

async fn soon(what: impl Fn() -> bool) {
    let from = Instant::now();
    while !what() {
        assert!(from.elapsed() < Duration::from_secs(5), "it never happened");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[test]
fn answers_that_come_before_the_method_returns_are_heard() {
    with_desktop("order", Start::Grants, |bus, _desktop, log| async move {
        let mut portal = Portal::on(bus.connect().await).await.unwrap();
        let types = portal.sources().await.unwrap();
        assert_eq!(
            types,
            MONITOR | WINDOW,
            "what we do not know is not asked for"
        );
        let picked = portal.pick(types).await.unwrap();
        assert_eq!((picked.node, picked.window), (42, true));
        assert_eq!(picked.size, Some((1280, 720)));
        portal.close().await;
        soon(|| log.lock().unwrap().contains(&"session closed".into())).await;
        assert_eq!(log.lock().unwrap()[0], "types 3 cursor 2");
    });
}

/// No limit is put on the user, wherever the desktop asks them.
#[test]
fn a_user_asked_early_may_take_their_time() {
    with_desktop("early", Start::Earlier, |bus, _desktop, _log| async move {
        let mut portal = Portal::on(bus.connect().await).await.unwrap();
        assert_eq!(portal.pick(MONITOR).await.map(|p| p.node), Ok(42));
        portal.close().await;
    });
}

#[test]
fn a_refusal_and_a_failure_are_told_apart() {
    for (code, refused) in [(1, true), (2, false)] {
        with_desktop(
            "refusal",
            Start::Refuses(code),
            |bus, _d, _log| async move {
                let mut portal = Portal::on(bus.connect().await).await.unwrap();
                let got = portal.pick(MONITOR).await.unwrap_err();
                assert_eq!(got == No::Cancelled, refused, "{got:?}");
                portal.close().await;
            },
        );
    }
}

/// The question is taken back when we stop waiting: the desktop's dialog closes.
#[test]
fn a_question_nobody_waits_for_is_withdrawn() {
    with_desktop("withdrawn", Start::Asks, |bus, _d, log| async move {
        let mut portal = Portal::on(bus.connect().await).await.unwrap();
        let waited = tokio::time::timeout(Duration::from_millis(500), portal.pick(MONITOR)).await;
        assert!(waited.is_err(), "somebody answered");
        portal.close().await;
        let has = |what: &str| log.lock().unwrap().iter().any(|l| l == what);
        soon(|| has("question closed") && has("session closed")).await;
    });
}

/// Anybody on the bus can send us a signal that looks like the portal's answer. It names
/// one PipeWire node or another; only the portal's own word counts.
#[test]
fn an_answer_from_somebody_else_is_not_one() {
    with_desktop("forged", Start::Asks, |bus, _d, log| async move {
        let ours = bus.connect().await;
        let me = ours.unique_name().unwrap().to_owned();
        let forger = bus.connect().await;
        let told = log.clone();
        let forging = async move {
            let asked = || {
                let log = told.lock().unwrap();
                log.iter()
                    .find_map(|l| l.strip_prefix("asks ").map(String::from))
            };
            soon(|| asked().is_some()).await;
            let to = ObjectPath::try_from(asked().unwrap()).unwrap();
            let forged = dict([(
                "streams",
                vec![(666u32, HashMap::<&str, Value>::new())].into(),
            )]);
            forger
                .emit_signal(Some(me), to, REQUEST, "Response", &(0u32, forged))
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(500)).await;
        };
        let mut portal = Portal::on(ours).await.unwrap();
        tokio::select! {
            got = portal.pick(MONITOR) => panic!("believed it: {got:?}"),
            _ = forging => {}
        }
        portal.close().await;
    });
}

#[test]
fn the_desktop_ending_it_and_the_desktop_going_away_are_both_noticed() {
    for leaves in [false, true] {
        with_desktop("ending", Start::Grants, |bus, desktop, _log| async move {
            let mut portal = Portal::on(bus.connect().await).await.unwrap();
            portal.pick(WINDOW).await.unwrap();
            let still = Duration::from_millis(300);
            let early = tokio::time::timeout(still, portal.closed()).await;
            assert!(early.is_err(), "nothing has ended yet");
            if leaves {
                desktop.close().await.unwrap();
            } else {
                let session = portal.session.clone().unwrap();
                let details: HashMap<&str, Value> = HashMap::new();
                let to = None::<zbus::names::BusName>;
                desktop
                    .emit_signal(to, &session, SESSION, "Closed", &(details,))
                    .await
                    .unwrap();
            }
            let noticed = tokio::time::timeout(Duration::from_secs(5), portal.closed()).await;
            assert!(noticed.is_ok(), "leaves: {leaves}");
            portal.close().await;
        });
    }
}

/// Every way of being done with a portal gives its socket back. The share dialog opens a
/// connection just to ask what is on offer, so one lost now and then adds up.
#[test]
fn no_connection_outlives_its_portal() {
    with_desktop("sockets", Start::Grants, |bus, _desktop, _log| async move {
        let before = bus.sockets();
        assert!(before > 0, "the stand-in's own is counted");
        for round in 0..20 {
            // Asked what it offers; a whole share; given up without a goodbye.
            let portal = Portal::on(bus.connect().await).await.unwrap();
            portal.sources().await.unwrap();
            portal.close().await;
            let mut portal = Portal::on(bus.connect().await).await.unwrap();
            portal.pick(MONITOR).await.unwrap();
            assert!(
                bus.sockets() > before,
                "round {round}: an open one is counted"
            );
            portal.close().await;
            drop(Portal::on(bus.connect().await).await.unwrap());
        }
        let from = Instant::now();
        while bus.sockets() > before {
            let left = bus.sockets() - before;
            assert!(from.elapsed() < Duration::from_secs(5), "{left} of 60 left");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
}
