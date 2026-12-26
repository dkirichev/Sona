//! The chats on their way from the primary to a device it linked (`client_core::history::handover`
//! has what goes in which order), on both ends, beside everything else.
//!
//! Neither end holds the session while the relay is asked: the primary's user goes on reading and
//! writing while megabytes go up, the new device's chats are used while older messages come in.
//! Both ends know from the history what is still to do, so a lock, a kill or a lost network
//! costs nothing but time: the next unlock goes on.

use std::collections::HashMap;
use std::time::Duration;

use client_core::history::handover::{HandingState, Run, Taking};
use client_core::multidevice::Next;
use client_core::sticker::Sticker;
use client_core::ClientError;

use super::off_lock::Snapshot;
use crate::news::News;
use crate::stickers::Picture;
use crate::*;

/// The first pause after an attempt that did not get through; it doubles up to the longest.
#[cfg(not(test))]
const FIRST_PAUSE: Duration = Duration::from_secs(2);
#[cfg(test)]
const FIRST_PAUSE: Duration = Duration::from_millis(50);
const LONGEST_PAUSE: Duration = Duration::from_secs(60);
/// Nothing has come for so long while chats are missing: they are asked for again (the relay
/// keeps them for a week, and an older primary may have been closed for good while it sent).
const ASK_AFTER_SECS: u64 = 3600;
/// …and once asked for, not again for so long.
const ASK_AGAIN_SECS: u64 = 24 * 3600;

/// Which unlock's tasks are at work. The one that waits is woken when there is something new.
#[derive(Default)]
pub(crate) struct Tasks {
    handing: Option<u64>,
    taking: Option<u64>,
    hand_wake: Arc<tokio::sync::Notify>,
    take_wake: Arc<tokio::sync::Notify>,
}

/// See to what is to be handed over or taken, if anything is and nobody is at it.
pub(crate) fn kick(inner: &Arc<Mutex<Session>>, s: &mut Session) {
    let unlock = Some(s.unlock_seq);
    s.handover.hand_wake.notify_one();
    s.handover.take_wake.notify_one();
    if to_do(&s.history) && s.handover.handing != unlock {
        s.handover.handing = unlock;
        let (inner, wake) = (inner.clone(), s.handover.hand_wake.clone());
        let Ok(snap) = Snapshot::take(s) else {
            return;
        };
        eng().spawn(async move {
            let ended = hand(&inner, &snap, &wake).await;
            let mut s = inner.lock().await;
            if s.handover.handing == unlock {
                s.handover.handing = None;
                // (Something came up between its last look and this.)
                if ended == Ended::Done && to_do(&s.history) {
                    kick(&inner, &mut s);
                }
            }
        });
    }
    if s.history.takes() && s.handover.taking != unlock {
        s.handover.taking = unlock;
        let (inner, wake) = (inner.clone(), s.handover.take_wake.clone());
        let Ok(snap) = Snapshot::take(s) else {
            return;
        };
        eng().spawn(async move {
            take(&inner, &snap, &wake).await;
            let mut s = inner.lock().await;
            if s.handover.taking == unlock {
                s.handover.taking = None;
            }
        });
    }
}

/// Is there something to be done for a device linked here?
fn to_do(history: &History) -> bool {
    history.handover_due().is_some() || history.next_to_stock().is_some()
}

/// Devices that were approved here and never finished are taken out of the list. Asked each time
/// all that waited for this device was read: a word from them would have been among it.
pub(crate) fn take_back(inner: &Arc<Mutex<Session>>, s: &Session) {
    if !crate::delivery_link::all_is_read(s) {
        return;
    }
    let Ok(snap) = Snapshot::take(s) else {
        return;
    };
    let me = s.account.as_ref().map(|a| a.account_id().to_string());
    let (snap, me) = (Arc::new(snap), me.unwrap_or_default());
    for (device, keyless) in s.history.never_opened(now_secs()) {
        let (inner, snap, me) = (inner.clone(), snap.clone(), me.clone());
        eng().spawn(async move {
            // It may be in use without a word of that having got here: its mail is kept for a
            // month at most, and this device may have been off for longer. One that cannot be
            // asked about stays for now.
            let unused = snap.client.was_never_opened(&me, &device, keyless);
            if !matches!(unused.await, Ok(true)) {
                return;
            }
            match super::devices::revoke(&inner, &device).await {
                Ok(_) => {
                    crate::diag!("[handover] a device that was never opened is unlinked");
                    eng().emit("devices", ());
                }
                // (The next time.)
                Err(e) => crate::diag!("[handover] a device that was never opened: {e}"),
            }
        });
    }
}

#[derive(PartialEq, Eq)]
enum Ended {
    Done,
    /// The relay will not have it, or the session is another: the next unlock tries again.
    Not,
}

/// A pause between attempts: until the network is back, or something new is to be done.
async fn pause(wait: Duration, wake: &tokio::sync::Notify) {
    tokio::select! {
        () = tokio::time::sleep(wait) => {}
        () = eng().network_back() => {}
        () = wake.notified() => {}
    }
}

fn longer(wait: &mut Duration) -> Duration {
    let now = *wait;
    *wait = (*wait * 2).min(LONGEST_PAUSE);
    now
}

/// What an error of the relay's means for a piece of the chats.
enum Refusal {
    Later,
    TooLarge,
    Never,
}

fn refusal(e: &ClientError) -> Refusal {
    match e {
        ClientError::Status(413) => Refusal::TooLarge,
        e if e.will_pass() => Refusal::Later,
        _ => Refusal::Never,
    }
}

/// The end that has the chats: the primary's, or that of a device the primary asked.
async fn hand(inner: &Arc<Mutex<Session>>, snap: &Snapshot, wake: &tokio::sync::Notify) -> Ended {
    loop {
        // First its keys, and with them a session: what comes in after its chats were put
        // together is passed on to it.
        if stock(inner, snap, wake).await.is_err() {
            return Ended::Not;
        }
        let (run, taken) = {
            let mut s = inner.lock().await;
            if snap.holds(&s).is_err() {
                return Ended::Not;
            }
            let Some(due) = s.history.handover_due() else {
                return Ended::Done;
            };
            let Some(mut run) = s.history.begin_handover(now_secs()) else {
                drop(s);
                let wait = Duration::from_secs(due.saturating_sub(now_secs()).max(1));
                tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    () = wake.notified() => {}
                }
                continue;
            };
            run.with_own_stickers(s.my_stickers().unwrap_or_default());
            let stickers = s.sticker_files();
            ((run, stickers), s.change())
        };
        // The run's number is taken for good before anything lies at an id made from it.
        if taken.on_disk(inner).await.is_err() {
            return Ended::Not;
        }
        let (run, stickers) = run;
        match send(inner, snap, wake, run, stickers).await {
            Sent::Out | Sent::Left => {}
            Sent::Not => return Ended::Not,
        }
    }
}

/// The first keys of the devices that were listed, if they did not get to the relay with the list.
async fn stock(
    inner: &Arc<Mutex<Session>>,
    snap: &Snapshot,
    wake: &tokio::sync::Notify,
) -> Result<(), String> {
    let mut wait = FIRST_PAUSE;
    loop {
        let next = {
            let mut s = inner.lock().await;
            snap.holds(&s)?;
            s.history.hand_only_to_ours();
            s.history.next_to_stock()
        };
        let Some((device, keys)) = next else {
            return Ok(());
        };
        let bundle = match snap.client.stock_linked(&keys, false).await {
            Ok(bundle) => bundle,
            Err(e) if matches!(refusal(&e), Refusal::Later) => {
                pause(longer(&mut wait), wake).await;
                continue;
            }
            // It brings some itself.
            Err(e) => {
                crate::diag!("[handover] the first keys of a new device: {e}");
                None
            }
        };
        let mut s = inner.lock().await;
        snap.holds(&s)?;
        let sess = &mut *s;
        if let (Some(account), Some(bundle)) = (sess.account.as_mut(), &bundle) {
            Client::know_linked(account, &sess.history, bundle);
        }
        s.history.stocked(&device);
        s.persist()?;
    }
}

enum Sent {
    Out,
    /// Another run is due instead of this one.
    Left,
    Not,
}

/// All of `run`, part by part.
async fn send(
    inner: &Arc<Mutex<Session>>,
    snap: &Snapshot,
    wake: &tokio::sync::Notify,
    mut run: Run,
    stickers: HashMap<String, Picture>,
) -> Sent {
    let begun = std::time::Instant::now();
    let stickers = Arc::new(stickers);
    let (mut parts, mut bytes) = (0, 0);
    loop {
        let stickers = stickers.clone();
        let sealed = tokio::task::spawn_blocking(move || {
            let piece = run.next_piece(&|s| {
                let webp = stickers.get(&s.hash)?.read()?;
                Some(Arc::new(Sticker {
                    w: s.w,
                    h: s.h,
                    webp,
                }))
            });
            (run, piece)
        });
        let Ok((back, piece)) = sealed.await else {
            return Sent::Not;
        };
        run = back;
        let Some(piece) = piece else {
            break;
        };
        let Ok((id, piece)) = piece else {
            return Sent::Not;
        };
        (parts, bytes) = (parts + 1, bytes + piece.len());
        match put(inner, snap, wake, &run, &id, piece).await {
            Sent::Out => {}
            other => return other,
        }
        if parts == 1 {
            for opener in run.openers() {
                match put(inner, snap, wake, &run, &opener.id, opener.bytes()).await {
                    Sent::Out => {}
                    other => return other,
                }
            }
            let mut s = inner.lock().await;
            if snap.holds(&s).is_err() {
                return Sent::Not;
            }
            s.history.handover_opened(&run);
            let _ = s.change_for_later();
        }
        let (sent, total) = run.progress();
        eng().emit(
            "handover_out",
            serde_json::json!({ "sent": sent, "total": total }),
        );
    }
    let mut s = inner.lock().await;
    if snap.holds(&s).is_err() {
        return Sent::Not;
    }
    s.history.handover_out(&run);
    let out = s.change();
    drop(s);
    let _ = out.on_disk(inner).await;
    crate::diag!(
        "[handover] {parts} parts, {} messages, {bytes} bytes out in {} ms",
        run.progress().1,
        begun.elapsed().as_millis()
    );
    eng().emit("devices", ());
    Sent::Out
}

/// One piece, however long the network is away.
async fn put(
    inner: &Arc<Mutex<Session>>,
    snap: &Snapshot,
    wake: &tokio::sync::Notify,
    run: &Run,
    id: &str,
    piece: Vec<u8>,
) -> Sent {
    let mut wait = FIRST_PAUSE;
    loop {
        {
            let s = inner.lock().await;
            if snap.holds(&s).is_err() {
                return Sent::Not;
            }
            if !s.history.handover_wanted(run) {
                return Sent::Left;
            }
        }
        let e = match snap.client.put_piece(id, piece.clone()).await {
            Ok(()) => return Sent::Out,
            Err(e) => e,
        };
        crate::diag!("[handover] a part of {} bytes: {e}", piece.len());
        match refusal(&e) {
            Refusal::Later => pause(longer(&mut wait), wake).await,
            Refusal::TooLarge => {
                let mut s = inner.lock().await;
                if snap.holds(&s).is_err() || !s.history.handover_in_smaller_parts(run) {
                    return Sent::Not;
                }
                return Sent::Left;
            }
            Refusal::Never => return Sent::Not,
        }
    }
}

/// The end that gets them.
async fn take(inner: &Arc<Mutex<Session>>, snap: &Snapshot, wake: &tokio::sync::Notify) {
    let (mut attempt, mut wait) = (0u32, FIRST_PAUSE);
    loop {
        let taking = {
            let s = inner.lock().await;
            if snap.holds(&s).is_err() || !s.history.takes() {
                return;
            }
            s.history.taking().cloned()
        };
        let Some(taking) = taking else {
            return;
        };
        if !taking.greeted && say(inner, snap, Say::Hello).await.is_err() {
            // (Only the network can be in the way; the chats may come all the same.)
            crate::diag!("[handover] the primary could not be greeted: again later");
        }
        let missing = now_secs().saturating_sub(taking.moved);
        let ask = match taking.asked() {
            None => missing > ASK_AFTER_SECS || !taking.has_key(),
            Some(asked) => !asked.there && missing > ASK_AGAIN_SECS,
        };
        if taking.whole_waits() && ask && say(inner, snap, Say::Again(None)).await.is_ok() {
            continue;
        }
        match snap.client.look_for_part(&taking, attempt).await {
            Ok(Next::Part(mut part)) => {
                let mine = std::mem::take(&mut part.mine);
                let mut stickers = std::mem::take(&mut part.stickers);
                let checked = tokio::task::spawn_blocking(move || {
                    stickers.retain(crate::stickers::can_be_shown);
                    stickers
                });
                let stickers = checked.await.unwrap_or_default();
                let taken = {
                    let mut s = inner.lock().await;
                    if snap.holds(&s).is_err() {
                        return;
                    }
                    let taken = s.history.take_part(*part, now_secs());
                    if taken {
                        s.take_stickers(&stickers, mine);
                        super::own::follow(inner, &mut s, false);
                    }
                    crate::group_list::follow_calls(&mut s);
                    taken.then(|| s.change())
                };
                let Some(change) = taken else {
                    // (Asked for anew meanwhile.)
                    continue;
                };
                let _ = change.on_disk(inner).await;
                News::Anything.tell();
                tell(inner).await;
                (attempt, wait) = (0, FIRST_PAUSE);
            }
            Ok(Next::Password) => {
                let mut s = inner.lock().await;
                if snap.holds(&s).is_err() {
                    return;
                }
                s.history.password_wanted();
                let _ = s.persist();
                drop(s);
                tell(inner).await;
                // Until it is typed.
                wake.notified().await;
            }
            Ok(Next::Nothing) => {
                attempt += 1;
                pause(quiet(&taking, attempt), wake).await;
            }
            Err(e) => {
                crate::diag!("[handover] looking for the next part: {e}");
                pause(longer(&mut wait), wake).await;
            }
        }
    }
}

/// How long to wait after the `attempt`th look that found nothing: while chats are missed, and
/// the primary is most likely at it, briefly.
fn quiet(taking: &Taking, attempt: u32) -> Duration {
    if cfg!(test) {
        return FIRST_PAUSE;
    }
    Duration::from_secs(match (taking.whole_waits(), attempt) {
        (true, ..=5) => 1,
        (true, ..=60) => 4,
        (false, ..=30) => 10,
        (_, ..=200) => 60,
        _ => 600,
    })
}

enum Say {
    Hello,
    /// The chats, please, all of them, or what is new since then.
    Again(Option<u64>),
    /// What is new since then, from our device with this key, which has just been heard.
    Missed(String, u64),
}

/// Something to the primary, over a session begun now if there is none, through the outbox: it
/// goes out once there is a network, also if this device is closed before that.
async fn say(inner: &Arc<Mutex<Session>>, snap: &Snapshot, what: Say) -> Result<(), String> {
    let to = {
        let s = inner.lock().await;
        snap.holds(&s)?;
        let account = s.account.as_ref().ok_or("locked")?;
        let primary = s.history.self_primary_key().unwrap_or_default().to_string();
        let known = Client::knows_primary(account, &s.history);
        let to_primary = !matches!(&what, Say::Missed(..));
        (to_primary && !known).then(|| (account.account_id().to_string(), primary))
    };
    let bundle = match &to {
        Some((me, primary)) => {
            let bundle = snap.client.primary_bundle(me, primary).await;
            Some(bundle.map_err(|e| e.to_string())?)
        }
        None => None,
    };
    let mut s = inner.lock().await;
    snap.holds(&s)?;
    let sess = &mut *s;
    let account = sess.account.as_mut().ok_or("locked")?;
    let said = match what {
        Say::Hello => snap
            .client
            .greeting(account, &mut sess.history, bundle.as_ref()),
        Say::Again(since) => {
            snap.client
                .asking(account, &mut sess.history, bundle.as_ref(), None, since)
        }
        Say::Missed(of, since) => {
            let (history, of) = (&mut sess.history, Some(of.as_str()));
            snap.client.asking(account, history, None, of, Some(since))
        }
    };
    let said = said.map_err(|e| e.to_string())?;
    s.history.outbox_push(vec![said], 0);
    s.persist()?;
    drop(s);
    spawn_outbox_drain(inner.clone(), snap.client.clone(), 0);
    Ok(())
}

/// This device was away for so long that the relay did not keep all that came for it: its primary
/// gives it the last messages again, and what came after `since`. Without the key a device gets when
/// it is linked (it was linked by an older version, or is the primary itself), it asks whichever of
/// our devices answers, which shows that it can give them ([`ask_who_answered`]).
pub(crate) fn ask_since(inner: &Arc<Mutex<Session>>, s: &mut Session, since: u64) {
    if s.history.taking().is_some_and(Taking::whole_waits) {
        return; // (All of it is on its way.)
    }
    if s.history.is_primary_device() || !s.history.taking().is_some_and(Taking::has_key) {
        s.history.note_missed(since);
        return;
    }
    ask(inner, s, Say::Again(Some(since)));
}

/// One of our devices is there that has what this one missed, if it missed something.
pub(crate) fn ask_who_answered(inner: &Arc<Mutex<Session>>, s: &mut Session) {
    if let Some((device, since)) = s.history.whom_to_ask() {
        ask(inner, s, Say::Missed(device, since));
    }
}

fn ask(inner: &Arc<Mutex<Session>>, s: &Session, what: Say) {
    let (Ok(snap), inner) = (Snapshot::take(s), inner.clone()) else {
        return;
    };
    eng().spawn(async move {
        match say(&inner, &snap, what).await {
            Ok(()) => kick(&inner, &mut *inner.lock().await),
            Err(e) => crate::diag!("[handover] what was missed could not be asked for: {e}"),
        }
    });
}

/// How far the chats have come on this device, for the page.
#[derive(Serialize, Default, Clone, PartialEq, Eq, Debug)]
pub(crate) struct HandoverView {
    /// Some of the chats are still to come.
    pub(crate) coming: bool,
    pub(crate) got: u64,
    pub(crate) total: u64,
    /// Nothing has come for a while: the other device is most likely closed.
    pub(crate) quiet: bool,
    /// They are there, and take the password (an older version on the other device).
    pub(crate) password: bool,
}

fn view(s: &Session) -> HandoverView {
    let linked = !s.history.is_primary_device();
    let Some(t) = s.history.taking().filter(|t| linked && t.whole_waits()) else {
        return HandoverView::default();
    };
    HandoverView {
        coming: true,
        got: t.got,
        total: t.total,
        quiet: now_secs().saturating_sub(t.moved) > 45,
        password: t.asked().is_some_and(|a| a.there),
    }
}

async fn tell(inner: &Arc<Mutex<Session>>) {
    let v = view(&*inner.lock().await);
    eng().emit("handover", serde_json::to_value(v).unwrap_or_default());
}

/// How a device that was linked here is doing: "sending", "waiting" (its chats are out, and it
/// was not heard from yet) or "".
pub(crate) fn state_of(history: &History, device_key: &str) -> &'static str {
    match history.handing_to(device_key) {
        Some(HandingState::Sending) => "sending",
        Some(HandingState::Waiting) => "waiting",
        None => "",
    }
}

#[tauri::command]
pub async fn handover_status(state: tauri::State<'_, AppState>) -> Result<HandoverView, String> {
    Ok(view(&*state.inner.lock().await))
}

/// (Linked device) Ask the primary for the chats again.
#[tauri::command]
pub async fn handover_again(state: tauri::State<'_, AppState>) -> Result<(), String> {
    let snap = Snapshot::take(&*state.inner.lock().await)?;
    say(&state.inner, &snap, Say::Again(None)).await?;
    kick(&state.inner, &mut *state.inner.lock().await);
    Ok(())
}

/// (Linked device) What an older version of the primary put down is opened with the password.
#[tauri::command]
pub async fn handover_open(
    state: tauri::State<'_, AppState>,
    account_password: String,
) -> Result<(), String> {
    let mut s = state.inner.lock().await;
    let client = s.client.clone().ok_or("not configured")?;
    client
        .open_asked(&mut s.history, &account_password)
        .await
        .map_err(|e| e.to_string())?;
    s.persist()?;
    kick(&state.inner, &mut s);
    drop(s);
    News::Anything.tell();
    tell(&state.inner).await;
    Ok(())
}
