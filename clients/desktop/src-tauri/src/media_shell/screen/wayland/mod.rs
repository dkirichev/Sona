//! Linux/Wayland backend: the desktop portal's consent, then PipeWire frames.
//!
//! Wayland gives an application neither a list of other windows nor a pixel of them. The
//! desktop's own dialog is where the user chooses, and what it hands back is one stream of
//! the one thing chosen. So here a source is not picked *from a list and then captured*;
//! it is granted, and the grant is the capture:
//!
//! * the share dialog asks for one ([`pick`]) and shows what came back, before anything is
//!   shared with anybody;
//! * pressing Share claims it ([`claim`]), and [`capture_screen`] reads its frames;
//! * it is let go of ([`release`]) when the share stops or its call ends — and not when a
//!   media session does. A call that drops and resumes starts a new capture thread, and
//!   the one thing that thread must not do is put the desktop's dialog up again.
//!
//! A grant lives in one task from the first question to the last goodbye ([`keep`]); the
//! rest of the app holds the end of a channel, and dropping that is what ends it.

mod frames;
#[cfg(test)]
mod live_test;
mod pod;
mod portal;
mod pw;
mod pwffi;

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::{oneshot, watch};

use super::{
    interval, screen_target, still, target_width, thumb_png, ScreenTarget, SCREEN_FPS_INTERVAL,
    TARGET_EPOCH,
};
use crate::media_shell::pixels::screen_to_i420;
use crate::media_shell::SlotShared;
use frames::{End, Frames, RawFrame};
use portal::{No, Portal};

/// Is this a Wayland session? `DISPLAY` says nothing (XWayland sets it). The session type
/// decides where it names one of the two; a compositor started from a text console, as
/// sway and Hyprland often are, inherits `tty` there, and then its socket is the sign.
pub(super) fn active() -> bool {
    let var = |name: &str| std::env::var(name).unwrap_or_default();
    is_wayland(&var("XDG_SESSION_TYPE"), &var("WAYLAND_DISPLAY"))
}

fn is_wayland(session_type: &str, wayland_display: &str) -> bool {
    match session_type.to_ascii_lowercase().as_str() {
        "wayland" => true,
        "x11" => false,
        _ => !wayland_display.is_empty(),
    }
}

/// Who shows the list of things to share.
pub enum Picker {
    /// We do: an X11 session.
    Ours,
    /// The desktop does.
    Desktop,
    /// The desktop would have to and cannot, for this reason. (Windows of X11 programs can
    /// still be captured the X11 way; nothing else can.)
    Missing(String),
}

/// Ask whether this session's portal can share screens. Opens no dialog.
pub async fn picker() -> Picker {
    if !active() {
        return Picker::Ours;
    }
    if let Err(why) = pwffi::api() {
        crate::diag!("[media] wayland: {why}");
        return Picker::Missing(why);
    }
    let asked = async {
        let portal = Portal::connect().await?;
        let offered = portal.sources().await;
        portal.close().await;
        offered
    };
    match asked.await {
        Ok(_) => Picker::Desktop,
        Err(why) => {
            crate::diag!("[media] wayland: no portal that can share screens: {why:?}");
            Picker::Missing(
                "On Wayland it is the desktop that shares screens with apps, and this one does \
                 not offer it. It takes xdg-desktop-portal and its backend for your desktop."
                    .into(),
            )
        }
    }
}

/// What the user chose in the desktop's dialog, for ours to show.
#[derive(serde::Serialize, Clone, Debug)]
pub struct Granted {
    /// `"screen"` or `"window"`.
    pub kind: &'static str,
    pub id: u32,
    pub name: &'static str,
    /// Its size. The desktop does not say what it is called.
    pub detail: String,
    /// As [`super::ScreenSourceView::thumb`].
    pub thumb: String,
}

/// Grants are numbered from here, apart from every X11 id (monitors count from 0, and a
/// window's has its top three bits clear).
const FIRST_ID: u32 = 1 << 31;

/// Is the target something the desktop granted, as opposed to an X11 source?
pub(super) fn granted(target: ScreenTarget) -> Option<u32> {
    match target {
        ScreenTarget::Screen(id) | ScreenTarget::Window(id) if id >= FIRST_ID => Some(id),
        _ => None,
    }
}

/// The grant there is, if any. At most one: the call button that starts a share is the one
/// that stops it, and there is one call.
enum Slot {
    Empty,
    /// The desktop's dialog is up. Dropping the sender takes the question back.
    Asking {
        id: u32,
        _keep: watch::Sender<()>,
    },
    /// Dropping the sender ends the capture and tells the desktop so.
    Holding {
        id: u32,
        frames: Arc<Frames>,
        _keep: watch::Sender<()>,
    },
}

static SLOT: Mutex<Slot> = Mutex::new(Slot::Empty);

fn slot() -> MutexGuard<'static, Slot> {
    SLOT.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Slot {
    /// A share is running on it.
    fn in_use(&self) -> bool {
        matches!(self, Slot::Holding { frames, .. } if frames.is_shared())
    }

    fn frames(&self, wanted: u32) -> Option<Arc<Frames>> {
        match self {
            Slot::Holding { id, frames, .. } if *id == wanted => Some(frames.clone()),
            _ => None,
        }
    }
}

/// How long a source chosen but not shared is kept, with the desktop saying it is being
/// recorded: a dialog nobody came back to, or whose window went away.
const UNCLAIMED: Duration = Duration::from_secs(300);
/// How long the stream may take to agree on a format. It takes a session manager to link
/// it, and on a hand-made desktop there may be none running.
const LINKED: Duration = Duration::from_secs(10);
/// How long to wait for a first picture to show. A share does without one if it must: on
/// wlroots the picture of a screen at rest can be lost while the stream is being linked,
/// and the next comes when something on it moves.
const FIRST_FRAME: Duration = Duration::from_secs(2);

/// Have the user choose something in the desktop's dialog. `Ok(None)` is their "cancel" —
/// or ours: [`release`] while this waits closes the dialog.
pub async fn pick() -> Result<Option<Granted>, String> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let id = FIRST_ID + (NEXT.fetch_add(1, Ordering::Relaxed) & 0xFFFF);
    let (keep_alive, kept) = watch::channel(());
    {
        let mut slot = slot();
        if slot.in_use() {
            return Err("You are already sharing your screen.".into());
        }
        // Whatever was asked or granted before and not shared goes with this.
        *slot = Slot::Asking {
            id,
            _keep: keep_alive,
        };
    }
    let (say, said) = oneshot::channel();
    tokio::spawn(keep(kept, say));
    let answer = said.await.unwrap_or(Err(No::Cancelled));
    let answer = answer.map(|(frames, window, size)| {
        let granted = describe(id, window, size, frames.latest().as_deref());
        (frames, granted)
    });
    let mut slot = slot();
    // Taken back meanwhile: whatever the answer was, nobody is waiting for it.
    let _keep = match std::mem::replace(&mut *slot, Slot::Empty) {
        Slot::Asking { id: asked, _keep } if asked == id => _keep,
        other => {
            *slot = other;
            return Ok(None);
        }
    };
    match answer {
        Ok((frames, granted)) => {
            *slot = Slot::Holding { id, frames, _keep };
            Ok(Some(granted))
        }
        Err(No::Cancelled) => Ok(None),
        Err(No::Failed(why)) => {
            crate::diag!("[media] wayland: nothing to share: {why}");
            Err(why)
        }
    }
}

fn describe(id: u32, window: bool, size: Option<(u32, u32)>, frame: Option<&RawFrame>) -> Granted {
    let size = frame
        .map(|f| (f.width as u32, f.height as u32))
        .or(size)
        .map(|(w, h)| format!("{w}×{h}"));
    Granted {
        kind: if window { "window" } else { "screen" },
        id,
        name: if window { "Window" } else { "Screen" },
        detail: size.unwrap_or_default(),
        thumb: frame
            .map(|f| thumb_png(&f.pixels, f.width, f.height, 4, f.order.offsets()))
            .unwrap_or_default(),
    }
}

/// Start sharing what was granted. Fails if the desktop has taken it back since.
pub fn claim(wanted: u32) -> Result<(), String> {
    let frames = slot().frames(wanted);
    match frames {
        Some(f) if f.claim() => Ok(()),
        _ => Err("Your desktop is no longer sharing that. Choose it again.".into()),
    }
}

/// The share is over, or its call is: nothing stays captured, and a dialog still up closes.
pub fn release() {
    *slot() = Slot::Empty;
}

/// Our own dialog closed without sharing. A share that did start from it is left alone.
pub fn release_unclaimed() {
    let mut slot = slot();
    if !slot.in_use() {
        *slot = Slot::Empty;
    }
}

type Answer = Result<(Arc<Frames>, bool, Option<(u32, u32)>), No>;

/// One grant, from the question to the end of the capture: the portal's session, the
/// PipeWire stream and the task that watches both. Whatever ends it — `kept`'s sender
/// dropped, the desktop, PipeWire, an error on the way — goes through the same few lines
/// at the bottom of these two functions.
async fn keep(mut kept: watch::Receiver<()>, say: oneshot::Sender<Answer>) {
    let mut let_go = std::pin::pin!(async move { while kept.changed().await.is_ok() {} });
    let connected = tokio::select! {
        c = Portal::connect() => c,
        _ = &mut let_go => return,
    };
    let mut portal = match connected {
        Ok(portal) => portal,
        Err(why) => {
            let _ = say.send(Err(why));
            return;
        }
    };
    let frames = Arc::new(Frames::default());
    let opened = tokio::select! {
        o = open(&mut portal, &frames) => Some(o),
        _ = &mut let_go => None,
    };
    let stream = match opened {
        Some(Ok((stream, window, size))) => {
            let _ = say.send(Ok((frames.clone(), window, size)));
            Some(stream)
        }
        Some(Err(why)) => {
            let _ = say.send(Err(why));
            None
        }
        None => None,
    };
    if stream.is_some() {
        let end = tokio::select! {
            _ = &mut let_go => End::Released,
            _ = portal.closed() => End::ByDesktop,
            end = ended(&frames) => end,
            _ = unclaimed(&frames) => End::Released,
        };
        crate::diag!("[media] wayland capture over: {end:?}");
        frames.finish(end);
    }
    // Stopping the stream joins its thread, for as long as one frame takes to copy.
    let _ = tokio::task::spawn_blocking(move || drop(stream)).await;
    portal.close().await;
}

/// From the desktop's dialog to a running stream.
async fn open(
    portal: &mut Portal,
    frames: &Arc<Frames>,
) -> Result<(pw::Stream, bool, Option<(u32, u32)>), No> {
    let types = portal.sources().await?;
    let picked = portal.pick(types).await?;
    crate::diag!("[media] wayland capture: granted {picked:?}");
    let fd = portal.remote().await?;
    let size = picked.size.unwrap_or((1920, 1080));
    let stream = pw::Stream::open(fd, picked.node, picked.serial, size, frames.clone())
        .map_err(No::Failed)?;
    let linked = tokio::time::timeout(LINKED, until(frames, |f| f.is_negotiated())).await;
    match (linked, frames.end()) {
        (_, Some(End::Failed(why))) => return Err(No::Failed(why)),
        (_, Some(_)) => return Err(No::Failed("Your desktop ended the share.".into())),
        (Err(_), None) => {
            return Err(No::Failed(
                "Your desktop sent no picture. Is a PipeWire session manager (WirePlumber) \
                 running?"
                    .into(),
            ))
        }
        (Ok(()), None) => {}
    }
    let _ = tokio::time::timeout(FIRST_FRAME, until(frames, |f| f.latest().is_some())).await;
    Ok((stream, picked.window, picked.size))
}

/// Until `there` holds, or no more is coming.
async fn until(frames: &Frames, there: impl Fn(&Frames) -> bool) {
    while !there(frames) && frames.end().is_none() {
        frames.news.notified().await;
    }
}

async fn ended(frames: &Frames) -> End {
    loop {
        if let Some(end) = frames.end() {
            return end;
        }
        frames.news.notified().await;
    }
}

/// Returns if nobody shares this in time; never, if somebody does.
async fn unclaimed(frames: &Frames) {
    tokio::time::sleep(UNCLAIMED).await;
    if !frames.give_up() {
        std::future::pending::<()>().await;
    }
}

/// Hand a granted source's frames to the encoder, until the share stops or the source is
/// not a granted one any more.
///
/// The desktop sends a frame when something changed, so a screen at rest sends none. The
/// newest is kept, and when the engine asks for another width it is converted again: no
/// frame of the new size would ever come otherwise (the Windows monitor capture does the
/// same, for the same reason).
pub(super) fn capture_screen(
    shared: &SlotShared,
    width: Option<Arc<std::sync::atomic::AtomicU32>>,
) -> Result<(), String> {
    let mut epoch = u64::MAX;
    let mut source: Option<Arc<Frames>> = None;
    // The number of the newest frame taken, the width it was last handed over at, and for
    // which beginning of a share. The frame itself is not held on to in between: whoever
    // holds it keeps its memory from being used for the next.
    let mut seen = 0;
    let mut given = (0, 0);
    let mut due = Instant::now();
    while shared.wanted() {
        let now = TARGET_EPOCH.load(Ordering::SeqCst);
        if now != epoch {
            let Some(id) = granted(screen_target()) else {
                return Ok(()); // the next poll starts the capture this target needs
            };
            (epoch, seen, given) = (now, 0, (0, 0));
            source = slot().frames(id);
            if source.is_none() {
                lost("it is not granted any more");
            }
        }
        let Some(frames) = source.as_ref() else {
            std::thread::sleep(SCREEN_FPS_INTERVAL);
            continue;
        };
        // Also when a share began since: it threw away what was waiting for it, which on a
        // screen at rest was all there would have been.
        let target = (target_width(&width), shared.begun.load(Ordering::SeqCst));
        let raw = match frames.newer(seen, SCREEN_FPS_INTERVAL) {
            Ok(Some((seq, raw))) => {
                seen = seq;
                raw
            }
            Ok(None) if given == target => continue,
            Ok(None) => match frames.latest() {
                Some(raw) => raw,
                None => continue,
            },
            Err(end) => {
                // Nothing more until another target is chosen. Let go by us, the switch is
                // off already; otherwise it goes off now, as the button would turn it off.
                match end {
                    End::Released => {}
                    End::ByDesktop => lost("the desktop ended it"),
                    End::Failed(why) => lost(&why),
                }
                source = None;
                continue;
            }
        };
        let frame = screen_to_i420(&raw.pixels, raw.width, raw.height, raw.order, target.0);
        drop(raw);
        if let Some(f) = frame {
            if still(epoch) {
                shared.publish(f);
            }
        }
        given = target;
        // As often as asked, on a schedule rather than so long after the last: a frame
        // that is waited for is taken when it comes, and one that came early is not lost
        // to a sleep begun a moment before it.
        let every = interval(&width);
        due = (due + every).max(Instant::now() - every);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
    }
    Ok(())
}

fn lost(why: &str) {
    crate::diag!("[media] the shared screen or window is gone: {why}");
    crate::call::capture::capture_lost(crate::call::capture::Lost::Screen, Some("ended"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_shell::pixels::Order;

    #[test]
    fn the_session_type_decides_and_a_console_session_goes_by_its_socket() {
        assert!(is_wayland("wayland", ""));
        assert!(is_wayland("Wayland", "wayland-0"));
        assert!(!is_wayland("x11", "wayland-0"));
        // `sway` typed at a text console.
        assert!(is_wayland("tty", "wayland-1"));
        assert!(!is_wayland("tty", ""));
        assert!(is_wayland("", "wayland-0"));
        assert!(!is_wayland("", ""));
    }

    #[test]
    fn a_grant_is_never_taken_for_an_x11_source() {
        assert_eq!(granted(ScreenTarget::Primary), None);
        assert_eq!(granted(ScreenTarget::Screen(3)), None);
        assert_eq!(granted(ScreenTarget::Window(0x1FFF_FFFF)), None);
        assert_eq!(granted(ScreenTarget::Screen(FIRST_ID)), Some(FIRST_ID));
        assert_eq!(
            granted(ScreenTarget::Window(FIRST_ID + 7)),
            Some(FIRST_ID + 7)
        );
    }

    #[test]
    fn what_was_chosen_is_described_by_its_picture() {
        let frame = RawFrame {
            width: 64,
            height: 32,
            order: Order::Xrgb,
            pixels: vec![0x80; 64 * 32 * 4],
        };
        // The compositor's size is in its own units: the picture's is what is shared.
        let g = describe(FIRST_ID, true, Some((32, 16)), Some(&frame));
        assert_eq!((g.kind, g.detail.as_str()), ("window", "64×32"));
        assert!(g.thumb.starts_with("data:image/png;base64,"));
        let g = describe(FIRST_ID, false, Some((1920, 1080)), None);
        assert_eq!((g.kind, g.detail.as_str()), ("screen", "1920×1080"));
        assert!(g.thumb.is_empty());
    }
}
