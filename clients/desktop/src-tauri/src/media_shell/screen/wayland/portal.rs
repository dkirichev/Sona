//! xdg-desktop-portal ScreenCast sessions.
//!
//! The portal is the security boundary on Wayland: it owns source enumeration and user
//! consent. This module only asks for a session, waits for its answers, and closes it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{DeserializeDict, OwnedFd, OwnedObjectPath, Type, Value};

const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const ROOT: &str = "/org/freedesktop/portal/desktop";
const SCREENCAST: &str = "org.freedesktop.portal.ScreenCast";
const SESSION_IFACE: &str = "org.freedesktop.portal.Session";
const REQUEST_IFACE: &str = "org.freedesktop.portal.Request";

/// MONITOR in the portal's source-type bitmask.
pub const SOURCE_MONITOR: u32 = 1;
/// WINDOW in the portal's source-type bitmask.
pub const SOURCE_WINDOW: u32 = 2;
/// EMBEDDED in the portal's cursor-mode bitmask: the compositor draws the cursor into
/// the frame, which is what a screen-share viewer expects.
const CURSOR_EMBEDDED: u32 = 2;

fn err(prefix: &str, e: impl std::fmt::Display) -> String {
    format!("{prefix}: {e}")
}

fn token() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    format!(
        "sona_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn unique_name(conn: &Connection) -> Result<String, String> {
    conn.unique_name()
        .map(|n| n.trim_start_matches(':').replace('.', "_"))
        .ok_or_else(|| "the session bus did not name this connection".to_string())
}

fn request_proxy(conn: &Connection, token: &str) -> Result<Proxy<'static>, String> {
    let path = format!(
        "/org/freedesktop/portal/desktop/request/{}/{token}",
        unique_name(conn)?
    );
    Proxy::new(conn, DESKTOP, path, REQUEST_IFACE).map_err(|e| err("portal request", e))
}

type Results = HashMap<String, zbus::zvariant::OwnedValue>;

/// Subscribe before the method call goes out. A portal can answer CreateSession or
/// SelectSources immediately; subscribing in the waiting thread afterwards is a race.
fn response_receiver<T>(request: &Proxy<'static>) -> Result<Receiver<Result<T, String>>, String>
where
    T: for<'de> Deserialize<'de> + Type + Send + Sync + 'static,
{
    let mut signals = request
        .receive_signal("Response")
        .map_err(|e| err("subscribe to the portal response", e))?;
    let (send, recv) = mpsc::channel();
    std::thread::Builder::new()
        .name("sona-portal-rsp".into())
        .spawn(move || {
            let response = (|| {
                let Some(message) = signals.next() else {
                    return Err("the portal response stream ended".to_string());
                };
                let (code, body): (u32, T) = message
                    .body()
                    .deserialize()
                    .map_err(|e| err("decode the portal response", e))?;
                match code {
                    0 => Ok(body),
                    1 => Err("screen sharing was cancelled in the system picker".to_string()),
                    code => Err(format!("the system screen picker failed with code {code}")),
                }
            })();
            let _ = send.send(response);
        })
        .expect("spawn the portal response waiter");
    Ok(recv)
}

/// Wait for one portal response without ever making the caller unresponsive to an end
/// of the share or call. Cancelling closes the request, which dismisses a portal dialog
/// the compositor has already shown. Close deliberately has no Response signal, so the
/// per-attempt connection is closed too; that is what releases the response waiter.
fn receive_response<T>(
    conn: &Connection,
    request: &Proxy<'static>,
    recv: Receiver<Result<T, String>>,
    cancelled: &dyn Fn() -> bool,
) -> Result<T, String> {
    loop {
        match recv.recv_timeout(Duration::from_millis(100)) {
            Ok(response) => return response,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if cancelled() {
                    let _ = request.call_method("Close", &());
                    let _ = conn.clone().close();
                    return Err("screen sharing stopped before the system picker answered".into());
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("the portal response waiter stopped".into());
            }
        }
    }
}

#[derive(DeserializeDict, Type, Debug)]
#[zvariant(signature = "dict")]
struct CreateSessionResponse {
    session_handle: String,
}

/// One stream returned by Start. `pipewire-serial` is version 6's stable target; the
/// tuple's node id remains only as the compatibility fallback.
#[derive(DeserializeDict, Type, Debug)]
#[zvariant(signature = "dict")]
pub struct StartStream {
    pub size: Option<(i32, i32)>,
    pub source_type: Option<u32>,
    #[zvariant(rename = "pipewire-serial")]
    pub pipewire_serial: Option<u64>,
}

#[derive(DeserializeDict, Type, Debug)]
#[zvariant(signature = "dict")]
pub struct StartResponse {
    pub streams: Option<Vec<(u32, StartStream)>>,
    #[allow(dead_code)]
    pub restore_token: Option<String>,
}

/// The session object, closed exactly once when the capture that owns it ends.
pub struct SessionGuard {
    proxy: Proxy<'static>,
    path: OwnedObjectPath,
    closed: AtomicBool,
    last_probe: Mutex<Option<Instant>>,
}

impl SessionGuard {
    fn new(conn: Connection, path: &str) -> Result<SessionGuard, String> {
        let path = OwnedObjectPath::try_from(path)
            .map_err(|e| err("decode the portal session path", e))?;
        let proxy = Proxy::new(&conn, DESKTOP, path.clone(), SESSION_IFACE)
            .map_err(|e| err("watch the portal session", e))?;
        Ok(SessionGuard {
            proxy,
            path,
            closed: AtomicBool::new(false),
            last_probe: Mutex::new(None),
        })
    }

    pub fn path(&self) -> &OwnedObjectPath {
        &self.path
    }

    fn alive(&self) -> bool {
        let version: zbus::Result<u32> = self.proxy.get_property("version");
        version.is_ok()
    }

    /// Is the portal session gone? Closing it revokes the source even when PipeWire
    /// itself only goes quiet. xdg-desktop-portal unexports the object on both
    /// service-side and client-side closes, but only emits Closed for the service-side
    /// one, so object existence — not the signal alone — is the reliable check here.
    /// Probe at most twice a second; the capture loop otherwise runs much faster.
    pub fn is_closed(&self) -> bool {
        if self.closed.load(Ordering::SeqCst) {
            return true;
        }
        {
            let mut last = self.last_probe.lock().expect("session probe lock");
            if last.is_some_and(|at| at.elapsed() < Duration::from_millis(500)) {
                return false;
            }
            *last = Some(Instant::now());
        }
        if self.alive() {
            false
        } else {
            self.closed.store(true, Ordering::SeqCst);
            true
        }
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        let _ = self.proxy.call_method("Close", &());
    }
}

/// Exactly one stream of the kind requested. `multiple` is false, so a portal that
/// answers with none or several is outside the contract; guessing which one the user
/// meant would defeat the consent boundary.
fn exactly_one_stream(
    response: StartResponse,
    source_types: u32,
) -> Result<(u32, StartStream), String> {
    let mut streams = response
        .streams
        .ok_or_else(|| "the system picker returned no screen-cast stream".to_string())?;
    if streams.len() != 1 {
        return Err(format!(
            "the system picker returned {} screen-cast streams, not one",
            streams.len()
        ));
    }
    let (node, stream) = streams.remove(0);
    if stream
        .source_type
        .is_some_and(|actual| actual & source_types == 0)
    {
        return Err("the system picker returned a different kind of source than requested".into());
    }
    Ok((node, stream))
}

/// Blocking façade over the ScreenCast portal. Everything here runs on Sona's capture
/// thread, never the webview or the engine runtime.
pub struct ScreenCast {
    conn: Connection,
    proxy: Proxy<'static>,
}

impl ScreenCast {
    pub fn new() -> Result<ScreenCast, String> {
        let conn = Connection::session().map_err(|e| err("connect to the session bus", e))?;
        let proxy = Proxy::new(&conn, DESKTOP, ROOT, SCREENCAST)
            .map_err(|e| err("connect to the ScreenCast portal", e))?;
        Ok(ScreenCast { conn, proxy })
    }

    pub fn available_source_types() -> Result<u32, String> {
        ScreenCast::new()?
            .proxy
            .get_property("AvailableSourceTypes")
            .map_err(|e| err("read the portal's source types", e))
    }

    fn available_cursor_modes(&self) -> u32 {
        self.proxy.get_property("AvailableCursorModes").unwrap_or(0)
    }

    fn create_session(&self, cancelled: &dyn Fn() -> bool) -> Result<SessionGuard, String> {
        let handle_token = token();
        let session_token = token();
        let request = request_proxy(&self.conn, &handle_token)?;
        let recv = response_receiver::<CreateSessionResponse>(&request)?;
        let mut options = HashMap::new();
        options.insert("handle_token", Value::from(&handle_token));
        options.insert("session_handle_token", Value::from(&session_token));
        self.proxy
            .call_method("CreateSession", &(options))
            .map_err(|e| err("create a screen-cast session", e))?;
        let response = receive_response(&self.conn, &request, recv, cancelled)?;

        let expected = format!(
            "/org/freedesktop/portal/desktop/session/{}/{session_token}",
            unique_name(&self.conn)?
        );
        if response.session_handle != expected {
            return Err("the portal returned a session path that was not requested".into());
        }
        SessionGuard::new(self.conn.clone(), &response.session_handle)
    }

    fn select_sources(
        &self,
        session: &SessionGuard,
        source_types: u32,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        let handle_token = token();
        let request = request_proxy(&self.conn, &handle_token)?;
        let recv = response_receiver::<Results>(&request)?;
        let mut options = HashMap::new();
        options.insert("handle_token", Value::from(handle_token));
        options.insert("types", Value::from(source_types));
        options.insert("multiple", Value::from(false));
        if self.available_cursor_modes() & CURSOR_EMBEDDED != 0 {
            options.insert("cursor_mode", Value::from(CURSOR_EMBEDDED));
        }
        self.proxy
            .call_method("SelectSources", &(session.path(), options))
            .map_err(|e| err("configure screen-cast sources", e))?;
        receive_response(&self.conn, &request, recv, cancelled).map(|_| ())
    }

    fn start(
        &self,
        session: &SessionGuard,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<StartResponse, String> {
        let handle_token = token();
        let request = request_proxy(&self.conn, &handle_token)?;
        let recv = response_receiver::<StartResponse>(&request)?;
        let mut options = HashMap::new();
        options.insert("handle_token", Value::from(&handle_token));
        self.proxy
            .call_method("Start", &(session.path(), "", options))
            .map_err(|e| err("start the screen cast", e))?;
        receive_response(&self.conn, &request, recv, cancelled)
    }

    /// Run the whole portal sequence: create, configure, prompt, and return the picked
    /// stream. The session guard must live for exactly as long as the PipeWire capture.
    pub fn pick_stream(
        &self,
        source_types: u32,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(SessionGuard, u32, StartStream), String> {
        let session = self.create_session(cancelled)?;
        self.select_sources(&session, source_types, cancelled)?;
        let response = self.start(&session, cancelled)?;
        let (node, stream) = exactly_one_stream(response, source_types)?;
        Ok((session, node, stream))
    }

    pub fn open_pipewire_remote(
        &self,
        session: &SessionGuard,
    ) -> Result<std::os::fd::OwnedFd, String> {
        let options: HashMap<&str, Value> = HashMap::new();
        let fd: OwnedFd = self
            .proxy
            .call("OpenPipeWireRemote", &(session.path(), options))
            .map_err(|e| err("open the portal's PipeWire remote", e))?;
        Ok(fd.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(source_type: Option<u32>) -> (u32, StartStream) {
        (
            77,
            StartStream {
                size: Some((1920, 1080)),
                source_type,
                pipewire_serial: Some(99),
            },
        )
    }

    fn response(streams: Vec<(u32, StartStream)>) -> StartResponse {
        StartResponse {
            streams: Some(streams),
            restore_token: None,
        }
    }

    /// Real session bus, no picker: `cargo test --lib portal_session -- --ignored`.
    /// Creating and closing a session needs no consent answer, so this can run even
    /// while the desktop is locked. It covers the response encoding and the object-
    /// existence probe that interactive capture depends on.
    #[test]
    #[ignore]
    fn portal_session_lifecycle_smoke() {
        let portal = ScreenCast::new().expect("connect to the portal");
        let session = portal.create_session(&|| false).expect("create a session");
        assert!(session
            .path()
            .as_str()
            .contains("/org/freedesktop/portal/desktop/session/"));
        assert!(session.alive(), "a new portal session is not visible");
        assert!(!session.is_closed());
        let conn = portal.conn.clone();
        let path = session.path().as_str().to_owned();
        drop(session);

        let closed = SessionGuard::new(conn, &path).expect("rebuild the closed session path");
        assert!(
            !closed.alive(),
            "the closed portal session is still visible"
        );
    }

    fn response_waiter_threads() -> usize {
        std::fs::read_dir("/proc/self/task")
            .expect("list this process's threads")
            .filter_map(|entry| std::fs::read_to_string(entry.ok()?.path().join("comm")).ok())
            .filter(|name| name.trim_end() == "sona-portal-rsp")
            .count()
    }

    /// Real session bus, no portal call: `cargo test --lib cancelling_a_request -- --ignored`.
    /// The request path is never answered. Closing the per-attempt connection must still
    /// make the blocking signal iterator end, rather than leak one thread per cancel.
    #[test]
    #[ignore]
    fn cancelling_a_request_releases_its_response_waiter() {
        let conn = Connection::session().expect("connect to the session bus");
        let request = request_proxy(&conn, "never_answered").expect("make the request proxy");
        let recv = response_receiver::<Results>(&request).expect("subscribe for a response");
        let deadline = Instant::now() + Duration::from_secs(2);
        while response_waiter_threads() == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(response_waiter_threads(), 1);

        let outcome = receive_response::<Results>(&conn, &request, recv, &|| true);
        assert!(outcome.is_err());

        let deadline = Instant::now() + Duration::from_secs(2);
        while response_waiter_threads() != 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(response_waiter_threads(), 0);
    }

    #[test]
    fn a_pick_is_exactly_one_stream_of_the_requested_kind() {
        let (node, picked) =
            exactly_one_stream(response(vec![stream(Some(SOURCE_MONITOR))]), SOURCE_MONITOR)
                .expect("one monitor stream");
        assert_eq!(node, 77);
        assert_eq!(picked.pipewire_serial, Some(99));

        assert!(
            exactly_one_stream(response(vec![stream(Some(SOURCE_WINDOW))]), SOURCE_MONITOR)
                .is_err()
        );
        assert!(exactly_one_stream(response(vec![]), SOURCE_MONITOR).is_err());
        assert!(exactly_one_stream(
            response(vec![
                stream(Some(SOURCE_MONITOR)),
                stream(Some(SOURCE_MONITOR))
            ]),
            SOURCE_MONITOR,
        )
        .is_err());
        assert!(exactly_one_stream(
            StartResponse {
                streams: None,
                restore_token: None,
            },
            SOURCE_MONITOR,
        )
        .is_err());
    }
}
