//! The desktop's screen-cast portal (`org.freedesktop.portal.ScreenCast`), over D-Bus.
//!
//! The portal is the security boundary on Wayland: it alone knows what can be shared, it
//! asks the user, and what comes back is one PipeWire stream of the one thing they chose.
//! Every share is a session of its own on a bus connection of its own. The portal ends
//! what a connection asked for when the connection goes, so however this process stops
//! using it — cleanly, by a crash, by being killed — nothing stays captured.
//!
//! Its calls answer twice: the method returns at once with the path of a `Request`, and
//! the outcome comes later as that request's `Response` signal, possibly before the method
//! has even returned. So the listening starts before the first call.

use std::collections::HashMap;
use std::future::Future;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use zbus::message::Type as Kind;
use zbus::zvariant::{DeserializeDict, ObjectPath, OwnedObjectPath, OwnedValue, Type, Value};
use zbus::{AsyncDrop, Connection, MatchRule, Message, MessageStream};

const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const ROOT: &str = "/org/freedesktop/portal/desktop";
const SCREENCAST: &str = "org.freedesktop.portal.ScreenCast";
const REQUEST: &str = "org.freedesktop.portal.Request";
const SESSION: &str = "org.freedesktop.portal.Session";
const DBUS: &str = "org.freedesktop.DBus";
const BUS: &str = "/org/freedesktop/DBus";

/// Bits of the portal's source types.
const MONITOR: u32 = 1;
const WINDOW: u32 = 2;
/// The cursor mode in which the compositor draws the pointer into the picture.
const CURSOR_EMBEDDED: u32 = 2;

/// How long anything but the user may take. The first call can start the portal and its
/// backend, which on a cold desktop is seconds.
const ANSWER: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 15 });
/// How long letting go may take, after which closing the connection does it.
const GOODBYE: Duration = Duration::from_secs(2);

/// Why there is no stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum No {
    /// The user closed the desktop's dialog, or refused.
    Cancelled,
    Failed(String),
}

fn failed(what: &str) -> impl Fn(zbus::Error) -> No + '_ {
    move |e| No::Failed(format!("{what} failed: {e}"))
}

async fn within<T>(what: &str, f: impl Future<Output = Result<T, No>>) -> Result<T, No> {
    match tokio::time::timeout(ANSWER, f).await {
        Ok(r) => r,
        Err(_) => Err(No::Failed(format!("{what} does not answer."))),
    }
}

/// The one stream a session came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Picked {
    pub node: u32,
    pub serial: Option<u64>,
    /// A window, as opposed to a whole screen.
    pub window: bool,
    /// In the compositor's units, which on a scaled screen are not pixels.
    pub size: Option<(u32, u32)>,
}

#[derive(DeserializeDict, Type, Debug)]
#[zvariant(signature = "dict")]
struct StreamInfo {
    size: Option<(i32, i32)>,
    source_type: Option<u32>,
    // From version 6 of the portal.
    #[zvariant(rename = "pipewire-serial")]
    pipewire_serial: Option<u64>,
}

#[derive(DeserializeDict, Type, Debug)]
#[zvariant(signature = "dict")]
struct Started {
    streams: Option<Vec<(u32, StreamInfo)>>,
}

/// One stream was asked for (`multiple` is false). With none there is nothing to show, and
/// with several, guessing which one the user meant is not ours to do.
fn only_stream(started: Started) -> Result<Picked, No> {
    let mut streams = started.streams.unwrap_or_default();
    match (streams.pop(), streams.len()) {
        (Some((node, info)), 0) => Ok(Picked {
            node,
            serial: info.pipewire_serial,
            window: info.source_type == Some(WINDOW),
            size: info.size.and_then(|(w, h)| {
                let side = |n: i32| u32::try_from(n).ok().filter(|n| *n > 0);
                side(w).zip(side(h))
            }),
        }),
        (_, n) => Err(No::Failed(format!(
            "Your desktop shared {} things instead of one.",
            if n == 0 { 0 } else { n + 1 }
        ))),
    }
}

/// A `Response`: its code, checked before anything in it is looked at (a refusal carries
/// no results, and complaining about what is missing from it would hide that).
fn outcome(message: &Message) -> Result<(), No> {
    let body = message.body();
    let (code, _): (u32, HashMap<String, OwnedValue>) = body
        .deserialize()
        .map_err(failed("The desktop portal's answer"))?;
    match code {
        0 => Ok(()),
        1 => Err(No::Cancelled),
        _ => Err(No::Failed(
            "Your desktop could not start the screen share.".into(),
        )),
    }
}

/// A connection to the portal, and the session on it once there is one.
pub(super) struct Portal {
    conn: Connection,
    /// The portal's own bus name (`:1.42`), not the well-known one: only its owner's
    /// signals are believed, and one that took its place meanwhile is not asked about a
    /// session it knows nothing of.
    owner: String,
    /// Everything the portal says to us: `Response`s, and the session's `Closed`.
    signals: MessageStream,
    /// The portal's name changing hands, which is its process ending.
    owners: MessageStream,
    /// A request still waiting for the user, to be taken back if we stop waiting.
    asking: Option<OwnedObjectPath>,
    session: Option<OwnedObjectPath>,
}

impl Portal {
    pub(super) async fn connect() -> Result<Portal, No> {
        let conn = within("The session bus", async {
            let conn = Connection::session().await;
            conn.map_err(failed("The session bus"))
        });
        Portal::on(conn.await?).await
    }

    /// On a connection made for it: closing the portal closes it.
    async fn on(conn: Connection) -> Result<Portal, No> {
        within("The desktop portal", async {
            // Started if it is not running (the bus starts it on demand), then by the name
            // of whoever that is.
            let to = Some(DBUS);
            let _ = conn
                .call_method(to, BUS, to, "StartServiceByName", &(DESKTOP, 0u32))
                .await;
            let owner: String = conn
                .call_method(to, BUS, to, "GetNameOwner", &DESKTOP)
                .await
                .and_then(|reply| reply.body().deserialize())
                .map_err(failed("Finding xdg-desktop-portal"))?;
            let rule = MatchRule::builder()
                .msg_type(Kind::Signal)
                .sender(owner.clone())
                .and_then(|r| r.path_namespace(ROOT))
                .map_err(failed("The desktop portal"))?
                .build();
            let signals = MessageStream::for_match_rule(rule, &conn, None)
                .await
                .map_err(failed("The desktop portal"))?;
            let rule = MatchRule::builder()
                .msg_type(Kind::Signal)
                .sender(DBUS)
                .and_then(|r| r.member("NameOwnerChanged"))
                .and_then(|r| r.arg(0, owner.clone()))
                .map_err(failed("The desktop portal"))?
                .build();
            let owners = MessageStream::for_match_rule(rule, &conn, None)
                .await
                .map_err(failed("The desktop portal"))?;
            Ok(Portal {
                conn,
                owner,
                signals,
                owners,
                asking: None,
                session: None,
            })
        })
        .await
    }

    async fn property(&self, name: &str) -> Result<u32, No> {
        let what = "The portal's screen sharing";
        let reply = self
            .conn
            .call_method(
                Some(self.owner.as_str()),
                ROOT,
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &(SCREENCAST, name),
            )
            .await
            .map_err(failed(what))?;
        let value: OwnedValue = reply.body().deserialize().map_err(failed(what))?;
        u32::try_from(value).map_err(|e| failed(what)(e.into()))
    }

    /// The kinds of source on offer, never empty. (A portal without a backend that can
    /// capture either lacks the interface or offers nothing.)
    pub(super) async fn sources(&self) -> Result<u32, No> {
        within("The desktop portal", async {
            match self.property("AvailableSourceTypes").await? & (MONITOR | WINDOW) {
                0 => Err(No::Failed(
                    "This desktop's portal offers nothing to share.".into(),
                )),
                types => Ok(types),
            }
        })
        .await
    }

    /// Our name as the portal writes it into the paths it makes for us.
    fn me(&self) -> String {
        let name = self.conn.unique_name().map(|n| n.as_str()).unwrap_or("");
        name.trim_start_matches(':').replace('.', "_")
    }

    /// Call `method`, whose request is named by `token`, and wait for its `Response`.
    /// `args` are built around the token by the caller.
    async fn request<B>(&mut self, method: &str, token: &str, args: &B) -> Result<Message, No>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        let what = "The desktop portal";
        let expected = format!("{ROOT}/request/{}/{token}", self.me());
        let expected = ObjectPath::try_from(expected).map_err(|e| failed(what)(e.into()))?;
        self.asking = Some(expected.into());
        let reply = self
            .conn
            .call_method(
                Some(self.owner.as_str()),
                ROOT,
                Some(SCREENCAST),
                method,
                args,
            )
            .await
            .map_err(failed(what))?;
        // The path is the one asked for on every portal since 0.9; the one it says is the
        // one that counts.
        let path: OwnedObjectPath = reply.body().deserialize().map_err(failed(what))?;
        self.asking = Some(path.clone());
        loop {
            let message = tokio::select! {
                m = self.signals.next() => m,
                _ = self.owners.next() => None,
            };
            let message = message
                .ok_or_else(|| No::Failed(format!("{what} went away.")))?
                .map_err(failed(what))?;
            if !self.says(&message, &path, REQUEST, "Response") {
                continue;
            }
            self.asking = None;
            outcome(&message)?;
            return Ok(message);
        }
    }

    /// Is this the portal, saying `member` about `path`? The match rule has the bus filter
    /// broadcasts, but a signal sent to us alone is delivered whoever sent it.
    fn says(&self, m: &Message, path: &OwnedObjectPath, interface: &str, member: &str) -> bool {
        let h = m.header();
        h.sender().is_some_and(|s| s.as_str() == self.owner)
            && h.path().is_some_and(|p| p == &**path)
            && h.interface().is_some_and(|i| i.as_str() == interface)
            && h.member().is_some_and(|n| n.as_str() == member)
    }

    /// The whole sequence: a session, what may be chosen in it, and the desktop's dialog.
    /// Waits for the user for as long as they take; dropped meanwhile, [`Portal::close`]
    /// takes the question back.
    pub(super) async fn pick(&mut self, types: u32) -> Result<Picked, No> {
        let what = "The desktop portal";
        let session_token = token();
        let t = token();
        let options = HashMap::from([
            ("handle_token", Value::from(t.as_str())),
            ("session_handle_token", Value::from(session_token.as_str())),
        ]);
        let made = within(what, self.request("CreateSession", &t, &(options,))).await?;
        let (_, mut made): (u32, HashMap<String, OwnedValue>) =
            made.body().deserialize().map_err(failed(what))?;
        // Documented as a string though it is a path; both have been seen.
        let handle = made.remove("session_handle").map(Value::from);
        let handle = match handle {
            Some(Value::Str(s)) => ObjectPath::try_from(s.to_string()).ok(),
            Some(Value::ObjectPath(p)) => Some(p.into_owned()),
            _ => None,
        };
        let session: OwnedObjectPath = handle
            .ok_or_else(|| No::Failed(format!("{what} made no session.")))?
            .into();
        self.session = Some(session.clone());

        let cursors = within(what, self.property("AvailableCursorModes")).await;
        let t = token();
        let mut options = HashMap::from([
            ("handle_token", Value::from(t.as_str())),
            ("types", Value::from(types)),
            ("multiple", Value::from(false)),
        ]);
        if cursors.unwrap_or(0) & CURSOR_EMBEDDED != 0 {
            options.insert("cursor_mode", Value::from(CURSOR_EMBEDDED));
        }
        let args = (&session, options);
        // Not bounded: this is where the wlroots and Hyprland portals ask the user, before
        // they answer it (KDE's and GNOME's ask in `Start`).
        self.request("SelectSources", &t, &args).await?;

        let t = token();
        let options = HashMap::from([("handle_token", Value::from(t.as_str()))]);
        // No parent window is named: ours has no handle to give without the compositor's
        // help, and every backend shows its dialog without one.
        let started = self.request("Start", &t, &(&session, "", options)).await?;
        let (_, started): (u32, Started) = started.body().deserialize().map_err(failed(what))?;
        only_stream(started)
    }

    /// A PipeWire connection on which this session's stream is all there is.
    pub(super) async fn remote(&self) -> Result<OwnedFd, No> {
        let what = "The desktop's PipeWire connection";
        let session = self.session.as_ref();
        let session = session.ok_or_else(|| No::Failed(format!("{what} needs a session.")))?;
        within(what, async {
            let options: HashMap<&str, Value> = HashMap::new();
            let reply = self
                .conn
                .call_method(
                    Some(self.owner.as_str()),
                    ROOT,
                    Some(SCREENCAST),
                    "OpenPipeWireRemote",
                    &(session, options),
                )
                .await
                .map_err(failed(what))?;
            let fd: zbus::zvariant::OwnedFd = reply.body().deserialize().map_err(failed(what))?;
            Ok(fd.into())
        })
        .await
    }

    /// Returns when the desktop has ended the session: "stop sharing" in its indicator, or
    /// the portal itself gone, and with it the only thing that could still end it.
    pub(super) async fn closed(&mut self) {
        let Some(session) = self.session.clone() else {
            return;
        };
        loop {
            tokio::select! {
                m = self.signals.next() => match m {
                    Some(Ok(m)) if self.says(&m, &session, SESSION, "Closed") => return,
                    Some(_) => {}
                    None => return, // the bus is gone
                },
                _ = self.owners.next() => return,
            }
        }
    }

    /// Let go of everything: the question if it is still open (its dialog closes), the
    /// session (the desktop's indicator goes), the connection.
    pub(super) async fn close(self) {
        let calls = async {
            for (path, interface) in [(&self.asking, REQUEST), (&self.session, SESSION)] {
                if let Some(path) = path {
                    let to = Some(self.owner.as_str());
                    let _ = self
                        .conn
                        .call_method(to, path, Some(interface), "Close", &())
                        .await;
                }
            }
        };
        let _ = tokio::time::timeout(GOODBYE, calls).await;
        // The bus is told to stop sending us signals while the connection still works.
        // Left to the streams' own drop, that is a task for the connection's executor,
        // which ends with the connection: a task it never gets to holds the connection,
        // and its socket, for good.
        let Portal {
            conn,
            signals,
            owners,
            ..
        } = self;
        let unsubscribe = async {
            signals.async_drop().await;
            owners.async_drop().await;
        };
        let _ = tokio::time::timeout(GOODBYE, unsubscribe).await;
        let _ = tokio::time::timeout(GOODBYE, conn.close()).await;
    }
}

/// A name for a request or a session, new each time. It need not be secret: the paths made
/// of it begin with our bus name, and only the portal's word is taken about them.
fn token() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    format!("sona{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

#[cfg(test)]
#[path = "portal_tests.rs"]
mod desktop_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(node: u32, kind: Option<u32>, size: Option<(i32, i32)>) -> (u32, StreamInfo) {
        (
            node,
            StreamInfo {
                size,
                source_type: kind,
                pipewire_serial: Some(99),
            },
        )
    }

    #[test]
    fn a_share_is_exactly_one_stream() {
        let started = |streams| Started { streams };
        let one = only_stream(started(Some(vec![stream(
            77,
            Some(WINDOW),
            Some((1920, 1080)),
        )])));
        assert_eq!(
            one,
            Ok(Picked {
                node: 77,
                serial: Some(99),
                window: true,
                size: Some((1920, 1080)),
            })
        );
        // An old portal says neither kind nor size, and a size can be nonsense.
        let old = only_stream(started(Some(vec![stream(7, None, None)]))).unwrap();
        assert!(!old.window && old.size.is_none());
        let odd = only_stream(started(Some(vec![stream(7, Some(MONITOR), Some((-1, 9)))])));
        assert_eq!(odd.unwrap().size, None);
        for streams in [
            None,
            Some(vec![]),
            Some(vec![stream(1, None, None), stream(2, None, None)]),
        ] {
            assert!(only_stream(started(streams)).is_err());
        }
    }

    #[test]
    fn a_refusal_is_not_read_as_a_broken_answer() {
        let answer = |code: u32| {
            let results: HashMap<&str, Value> = HashMap::new();
            Message::signal(ROOT, REQUEST, "Response")
                .and_then(|m| m.build(&(code, results)))
                .expect("a signal")
        };
        assert_eq!(outcome(&answer(0)), Ok(()));
        assert_eq!(outcome(&answer(1)), Err(No::Cancelled));
        assert!(matches!(outcome(&answer(2)), Err(No::Failed(_))));
        let odd = Message::signal(ROOT, REQUEST, "Response")
            .and_then(|m| m.build(&"what"))
            .expect("a signal");
        assert!(matches!(outcome(&odd), Err(No::Failed(_))));
    }
}
