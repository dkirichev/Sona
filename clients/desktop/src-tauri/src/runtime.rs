use crate::*;

/// Connection-state events come only from the MAIN mailbox loop — alias (former
/// username) drains reconnect on their own and must not flap the UI indicator. Also
/// keeps the Android foreground-service status text truthful (Connected ↔
/// Reconnecting) — see `Engine::conn`.
pub(crate) fn emit_conn(alias: &Option<String>, up: bool) {
    eng().conn(alias.is_none(), up);
}

/// Spawn the disappearing-messages reaper: delete every message whose `delete_at`
/// passed, re-seal history, and nudge the UI to repaint. Runs once immediately (so
/// messages that expired while the app was closed/locked never render after unlock),
/// then every tick until the session's stop signal fires.
pub(crate) fn spawn_reaper(
    inner: Arc<Mutex<Session>>,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
) {
    eng().spawn(async move {
        // The call-control store's periodic sweep rides this loop rather than owning a
        // task of its own: it needs the same session lock and the same lifetime, and it
        // runs orders of magnitude less often than the reaper tick.
        let mut next_call_cleanup = now_secs();
        loop {
            let (removed, chats) = {
                let mut s = inner.lock().await;
                if s.account.is_some() {
                    let (n, chats) = s.history.reap_with_chats(now_secs());
                    if n > 0 {
                        let _ = s.persist();
                    }
                    if now_secs() >= next_call_cleanup {
                        next_call_cleanup = now_secs().saturating_add(CALL_CLEANUP_TICK_SECS);
                        cleanup_call_store(&mut s);
                    }
                    (n, chats)
                } else {
                    (0, Vec::new())
                }
            };
            if removed > 0 {
                // Expired content must not outlive its timer in the OS shade either.
                eng().on_reaped(&chats);
                eng().emit("sync", ());
            }
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(REAPER_TICK_SECS)) => {}
                _ = stop_rx.changed() => break,
            }
        }
    });
}

/// Spawn the live-delivery task: keep one authenticated WebSocket open and deliver events
/// as they arrive (backlog first, then real time).
///
/// Locking discipline (this is what keeps chat snappy and loses nothing):
/// * The socket wait (`next_frame`) happens **without** the session lock — cancel-safe,
///   no timeout tricks, so a frame can never be dropped after it was decrypted.
/// * The lock is taken only to decrypt + apply + re-seal (all fast; the vault re-seal
///   uses the cached key, no KDF).
/// * The ack and the "delivered" receipt POST go out **after** the lock is released.
///
/// Emits `sync` after every applied event and `conn` (bool) on connection state changes.
/// Exits when the session's stop signal fires (lock / replaced by a new unlock).
pub(crate) fn spawn_subscriber(inner: &Arc<Mutex<Session>>, s: &mut Session) {
    // Replace any previous task's stop handle; the old tasks see `true` and exit.
    if let Some(old) = s.stop.take() {
        let _ = old.send(true);
    }
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    s.stop = Some(stop_tx);
    let Some(client) = s.client.clone() else {
        return;
    };
    // Android: keep the process (and this delivery task) alive while backgrounded via
    // the foreground service — unless the user chose push-only delivery (mode P: the
    // relay wakes the device instead). No-op on desktop (the tray keeps the process).
    if s.prefs.delivery_mode != "p" {
        delivery_service::set_background_delivery(true);
    }
    eng().set_conn_state(notifier::ConnState::Reconnecting);
    // Delivery is live from here on — make sure OS notifications may actually show
    // (Android 13+ needs a runtime grant; a no-op everywhere it's already granted).
    // Through the attached UI when there is one (the request needs an activity to
    // show its dialog); a headless start simply skips it — the grant survives.
    if let Some(app) = eng().ui_handle() {
        eng().spawn_blocking(move || {
            use tauri_plugin_notification::{NotificationExt as _, PermissionState};
            let n = app.notification();
            if !matches!(n.permission_state(), Ok(PermissionState::Granted)) {
                let _ = n.request_permission();
            }
        });
    }
    // Main mailbox. A primary/legacy device drains its account mailbox; a **linked**
    // device drains its own device mailbox (the account mailbox belongs to the primary and
    // its directory record carries the primary's key, so a linked device can't auth it).
    let main_hash = if s.history.is_primary_device() {
        None
    } else if let Some(account) = s.account.as_ref() {
        client
            .device_mailbox(account.account_id(), &s.history.self_device_id())
            .ok()
    } else {
        None
    };
    let _ = spawn_delivery_loop(
        inner.clone(),
        client.clone(),
        stop_rx.clone(),
        main_hash,
        None,
        false,
    );
    // Disappearing-messages reaper: lives and dies with this session's delivery tasks.
    spawn_reaper(inner.clone(), stop_rx.clone());
    // What is still to be sent: once now (anything a previous run left behind, typed or
    // sealed), then every 30s while unlocked and whenever there is a sign the network is back.
    // Each pass on its own task: one may wait out a refusal for minutes, the next still starts
    // on time.
    {
        let inner = inner.clone();
        let client = client.clone();
        let mut stop = stop_rx.clone();
        eng().spawn(async move {
            loop {
                {
                    let (inner, client) = (inner.clone(), client.clone());
                    eng().spawn(async move { cmd::queue::resume(&inner, &client).await });
                }
                tokio::select! {
                    _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {}
                    _ = eng().network_back() => {}
                    // Own-device copies queued behind others, by whatever path sealed them.
                    _ = client.own_copies_queued() => {}
                    _ = stop.changed() => break,
                }
            }
        });
    }
    // …plus one drain loop per former username: after a rename, peers that haven't seen
    // the notice yet still deliver to the old hash — same keys, so the signed challenge
    // still authenticates, and frames decode identically.
    for former in s.history.previous_usernames() {
        let hash = identity_hash_for(former);
        let _ = spawn_delivery_loop(
            inner.clone(),
            client.clone(),
            stop_rx.clone(),
            Some(hash.clone()),
            Some(hash),
            false,
        );
    }
}

/// What to do about a relay `revoked` claim, decided by [`verify_revoked_claim`].
pub(crate) enum RevokedVerdict {
    /// KT-confirmed: really removed from the account — lock out.
    Revoked,
    /// Still in the account; this device just moved mailboxes (promotion/demotion). A
    /// fresh subscriber was spawned on the current identity — the stale loop must exit.
    Moved,
    /// Verification failed (network/rollback) — treat as transient and retry; a
    /// server-asserted frame alone must never lock the account out.
    Inconclusive,
}

/// The relay claimed this device was revoked (mid-stream `revoked` frame, or auth landing
/// on a missing directory record). The claim is unauthenticated — verify it against the KT
/// log before persisting a lockout. A device that was just promoted to primary (or demoted
/// to a fresh linked id) merely moved mailboxes: fix up state and restart delivery instead
/// of locking the user out of a healthy account.
pub(crate) async fn verify_revoked_claim(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
) -> RevokedVerdict {
    let mut s = inner.lock().await;
    let verdict = {
        let sess = &mut *s;
        let Some(account) = sess.account.as_ref() else {
            return RevokedVerdict::Inconclusive;
        };
        client
            .verify_device_revocation(account, &mut sess.history)
            .await
    };
    match verdict {
        Ok(RevocationCheck::StillActive) => {
            let _ = s.persist();
            spawn_subscriber(inner, &mut s);
            RevokedVerdict::Moved
        }
        Ok(RevocationCheck::Revoked) => {
            s.history.set_revoked(true);
            // The account no longer recognizes this device: its call-control identity is
            // dead too (the relay drops the shelf on revocation, and no peer would verify
            // a binding for a device that is off the roster).
            wipe_call_identity(&mut s);
            let _ = s.persist();
            RevokedVerdict::Revoked
        }
        Err(_) => RevokedVerdict::Inconclusive,
    }
}

/// Drop guard: signals the engine when a drain loop ends, on EVERY exit path — the
/// shortService must always be released, even on a panic inside the loop.
pub(crate) struct DrainGuard;

impl Drop for DrainGuard {
    fn drop(&mut self) {
        eng().drain_done();
    }
}

/// One delivery loop over one mailbox.
/// * `subscribe_hash`: `None` = the account's own mailbox (`subscribe`); `Some(hash)` = an
///   explicit mailbox — a **linked device's** device mailbox, or a former username's.
/// * `alias`: `None` = the primary/main connection (drives the UI `conn` indicator);
///   `Some` = a secondary drain (former username) that must not toggle the main indicator.
/// * `drain`: push-wake mode — flush the backlog, hang on ~15 s for stragglers, then
///   disconnect and release the shortService (docs/NOTIFICATIONS.md §6.4). Everything downstream
///   (decrypt, poison acks, notif decisions, ring) is the same code either way: one
///   pipeline, two lifetimes. A drain loop never retries a failed connect — the next
///   wake (or app open) re-drains; retrying would burn the shortService budget.
pub(crate) fn spawn_delivery_loop(
    inner: Arc<Mutex<Session>>,
    client: Arc<Client>,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
    subscribe_hash: Option<String>,
    alias: Option<String>,
    drain: bool,
) -> tokio::task::JoinHandle<()> {
    if drain {
        eng().drain_started();
    }
    eng().spawn(async move {
        use std::time::Duration;
        // Reconnect policy: exponential 1→60 s with ±30 % jitter, reset on success,
        // cut short by a connectivity-change nudge (see `Engine::backoff_sleep`). The
        // fixed 2 s pauses on the revoked-claim paths are deliberate and unchanged.
        let mut backoff = engine::Backoff::new();
        // Ensures drain bookkeeping runs on EVERY exit path of this task.
        let _drain_guard = drain.then(|| DrainGuard);
        // A call being resumed makes this socket prove itself (see `delivery_link`).
        let mut urgent_rx = crate::delivery_link::watch();
        // Nor are the connections of its requests what they were once the network changed.
        let _told = (alias.is_none()).then(|| crate::delivery_link::tell_of_network(&client));
        let mut doubts = (client.doubts(), tokio::time::Instant::now());
        let (mailbox, main) = (subscribe_hash.clone(), alias.is_none());
        let mut beside = crate::delivery_beside::Beside::new(&inner, &client, mailbox, main).await;
        let mut was_away = false;
        'reconnect: loop {
            if *stop_rx.borrow() {
                break;
            }
            // (Re)establish the subscription. The lock is held for the signature only — never
            // across the network, where a dead path can hang for minutes.
            let begun = tokio::time::Instant::now();
            let sub = crate::delivery_link::subscribe(&inner, &client, subscribe_hash.as_deref());
            let Some(sub) = sub.await else {
                break;
            };
            let mut sub = match sub {
                Ok(sub) => sub,
                // Auth landed on a missing directory record: the relay says this mailbox
                // was revoked. Verify against the KT log (see `verify_revoked_claim`) —
                // this is also how a device that was revoked while offline discovers the
                // lockout, and how a freshly promoted/demoted device whose old mailbox
                // died finds its way onto the new one.
                Err(client_core::ClientError::DeviceRevoked)
                    if alias.is_none() && !drain && !*stop_rx.borrow() =>
                {
                    // Brief pause first: a hostile/confused relay repeating the claim
                    // must not drive KT verification in a tight loop, and during a
                    // primary transfer it gives the roster publish time to settle.
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                        _ = stop_rx.changed() => break 'reconnect,
                    }
                    match verify_revoked_claim(&inner, &client).await {
                        RevokedVerdict::Moved => break 'reconnect,
                        RevokedVerdict::Revoked => {
                            emit_conn(&alias, false);
                            eng().emit("revoked", ());
                            break 'reconnect;
                        }
                        RevokedVerdict::Inconclusive => {
                            emit_conn(&alias, false);
                            tokio::select! {
                                _ = tokio::time::sleep(Duration::from_secs(2)) => continue 'reconnect,
                                _ = stop_rx.changed() => break 'reconnect,
                            }
                        }
                    }
                }
                // The relay's access gate refused us: the operator rotated the shared
                // access token (or evicted this member). Terminal for this loop —
                // retrying with the stale token can never succeed, it would just be
                // backoff noise. The main connection tells the UI, which sends the
                // user to the "relay access changed" screen to reconnect with a fresh
                // token; secondary drains just end quietly.
                Err(client_core::ClientError::AccessDenied) => {
                    emit_conn(&alias, false);
                    if alias.is_none() && !drain {
                        eng().emit("relay_access_denied", ());
                    }
                    break 'reconnect;
                }
                Err(_) => {
                    if drain {
                        break 'reconnect; // next wake re-drains
                    }
                    was_away = true;
                    emit_conn(&alias, false);
                    tokio::select! {
                        _ = eng().backoff_sleep(backoff.next_delay()) => continue 'reconnect,
                        _ = stop_rx.changed() => break 'reconnect,
                    }
                }
            };
            backoff.reset();
            emit_conn(&alias, true);
            if alias.is_none() {
                // Where the platform says nothing (a desktop), this is the word that it is back.
                if std::mem::replace(&mut was_away, true) {
                    client.network_back(begun);
                }
                crate::attr_heal::look_again(&inner, &client);
            }

            crate::delivery_link::opened(&mut doubts);
            beside.opened();
            // The relay's clock, for the call deadlines in the frames to come (`call/route.rs`).
            sync_clock_on_connect(&client, drain, alias.is_none()).await;

            // Drain mode: disconnect after the backlog is flushed and the socket has
            // been idle this long (the `ready` frame itself resets the timer, so the
            // window starts once the flush is done).
            let drain_idle = Duration::from_secs(15);

            // Read and not taken yet: what a call's signal ended a batch before.
            let mut frames = std::collections::VecDeque::new();
            // How the socket ended, while more was read from it: told once that is handled.
            let mut ended = None;
            let mut unacked = crate::receive::Unacked::new();
            let mut idle_from = tokio::time::Instant::now();
            // What waited for this device while it was away, until it has all of it.
            let (mut came, mut here) = (0, false);
            loop {
                if frames.is_empty() {
                    // Wait for a frame with NO lock held (cancel-safe, so select is fine —
                    // and the timeouts below can only ever cancel the WAIT, never a
                    // decrypted-but-unacked frame).
                    let frame = tokio::select! {
                        f = beside.next_frame(&mut sub, &mut urgent_rx, &mut doubts, &inner),
                            if ended.is_none() => f,
                        _ = std::future::ready(()), if ended.is_some() => {
                            ended.take().unwrap_or(Ok(None))
                        }
                        _ = tokio::time::sleep_until(unacked.by), if !unacked.is_empty() => {
                            // Nothing else came along to save it with.
                            if unacked.settle(&inner, &client, &mut sub).await.is_err() {
                                emit_conn(&alias, false);
                                continue 'reconnect;
                            }
                            continue;
                        }
                        _ = tokio::time::sleep_until(idle_from + drain_idle), if drain => {
                            // Backlog flushed and nothing new: this wake is served.
                            unacked.last(&inner, &client, &mut sub).await;
                            sub.close().await;
                            break 'reconnect;
                        }
                        _ = stop_rx.changed() => {
                            unacked.last(&inner, &client, &mut sub).await;
                            sub.close().await;
                            break 'reconnect;
                        }
                    };
                    match frame {
                        Ok(Some(t)) => frames.push_back(t),
                        // Clean close or socket error: reconnect (a drain gives up — the
                        // next wake re-drains).
                        _ => {
                            if drain {
                                break 'reconnect;
                            }
                            drop(sub); // what is asked of it (`delivery_link::caught_up`) is over
                            emit_conn(&alias, false);
                            tokio::select! {
                                _ = eng().backoff_sleep(backoff.next_delay()) => continue 'reconnect,
                                _ = stop_rx.changed() => break 'reconnect,
                            }
                        }
                    }
                }
                // Whatever else has arrived already goes with it.
                while frames.len() < crate::receive::BATCH && ended.is_none() {
                    match sub.arrived() {
                        Some(Ok(Some(t))) => frames.push_back(t),
                        Some(end) => ended = Some(end),
                        None => break,
                    }
                }

                // A stepped wall clock or a sleep makes that reading stale mid-connection.
                refresh_stale_clock(&client, !drain && alias.is_none()).await;

                // Short critical section: decrypt, apply, prepare the receipts.
                let taken = {
                    let mut s = inner.lock().await;
                    came += frames.len();
                    let taken = crate::receive::take(&mut s, &client, &mut frames);
                    came -= frames.len();
                    let up = alias.is_none() && taken.as_ref().is_some_and(|t| t.caught_up);
                    if up {
                        cmd::own::begin(&inner, &mut s, came);
                        here = true;
                        s.caught_up = Some(crate::delivery_link::CaughtUp {
                            unlock: s.unlock_seq,
                            heard: sub.heard(),
                        });
                        cmd::handover::take_back(&inner, &s);
                        // What was done to a group may have waited for this.
                        for group in s.history.groups_to_tell() {
                            cmd::queue::kick(&inner, &group, true);
                        }
                    }
                    if taken.as_ref().is_some_and(|t| t.news) {
                        cmd::own::follow(&inner, &mut s, here);
                        crate::group_look::kick(&inner, &client, &mut s);
                    }
                    if up || taken.as_ref().is_some_and(|t| t.news) {
                        crate::group_list::kick(&inner, &client, &mut s);
                    }
                    taken
                };
                let Some(mut taken) = taken else {
                    sub.close().await;
                    break 'reconnect;
                };
                // Before the message that ends it is painted.
                for t in taken.after.iter_mut().filter_map(|a| a.typing.take()) {
                    eng().emit(
                        "typing",
                        serde_json::json!({
                            "peer": t.peer, "group": t.group, "typing": t.typing, "who": t.who,
                        }),
                    );
                }
                // It shows at once…
                taken.shows.tell();
                // Something addressed to us arrived that we could not open. Surface it so a
                // silently-dead conversation is diagnosable instead of looking like silence.
                if taken.undecryptable {
                    use crate::opened::{say_unless_it_comes, SAY_UNOPENED_AFTER as AFTER};
                    let (inner, ids) = (inner.clone(), std::mem::take(&mut taken.unopened));
                    eng().spawn(async move { say_unless_it_comes(&inner, ids, AFTER).await });
                }
                // …and is acknowledged, and answered, once it is on the disk.
                unacked.add(&mut taken);
                let mut alive = true;
                if taken.at_once || unacked.overdue() {
                    alive = unacked.settle(&inner, &client, &mut sub).await.is_ok();
                }
                // Forwards, and receipts behind something else, were queued above; a drain posts
                // them (and any other due outbox traffic) once they are on the disk — a failure
                // leaves them for the next pass. Spawned: its posts may wait out a refusal, the
                // next frame must not.
                if taken.queued {
                    spawn_outbox_drain(inner.clone(), client.clone(), 0);
                }
                for (convo, group) in &taken.owed {
                    cmd::queue::kick(&inner, convo, *group);
                }
                if taken.untold {
                    cmd::changes::kick(&inner);
                }
                crate::attr_heal::file_renamed(&inner, &client, taken.new_names);
                for after in taken.after {
                    if let Some(plan) = after.notif {
                        notify_now(&plan);
                    }
                    if let Some(name) = after.older_list {
                        cmd::lists::look_up(&inner, &mut *inner.lock().await, name);
                    }
                    if after.handover {
                        cmd::handover::kick(&inner, &mut *inner.lock().await);
                        // (The list of devices no longer says "Not opened yet".)
                        eng().emit("devices", ());
                    }
                    if let Some((sender_key, provisioning_id, link_secret_b64, parts)) =
                        after.resync
                    {
                        eng().emit(
                            "resync_request",
                            serde_json::json!({
                                "sender_key": sender_key,
                                "provisioning_id": provisioning_id,
                                "link_secret_b64": link_secret_b64,
                                "parts": parts,
                            }),
                        );
                    }
                    if after.promotion_offered {
                        // Content stays in Rust; the UI only needs to prompt for the accept.
                        eng().emit("primary_transfer", ());
                    }
                    if let Some(uname) = after.attr_resolve {
                        let inner2 = inner.clone();
                        let client2 = client.clone();
                        tokio::spawn(async move {
                            resolve_attr_and_replay(&inner2, &client2, &uname).await;
                        });
                    }
                    if let Some(sig) = after.call_signal {
                        handle_call_signal(&inner, &client, sig).await;
                    }
                }
                if taken.end == Some(crate::receive::End::Revoked) {
                    sub.close().await;
                    // A former-username drain just stops (mailbox gone), a push drain
                    // gives up (the next full start verifies), and a superseded loop
                    // (stop already signaled — e.g. this device just accepted a primary
                    // transfer and respawned delivery) must not touch state.
                    if alias.is_some() || drain || *stop_rx.borrow() {
                        break 'reconnect;
                    }
                    // Same rate-limit as the auth-time path: never let repeated relay
                    // claims drive verification in a tight loop.
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                        _ = stop_rx.changed() => break 'reconnect,
                    }
                    match verify_revoked_claim(&inner, &client).await {
                        RevokedVerdict::Moved => break 'reconnect,
                        RevokedVerdict::Revoked => {
                            emit_conn(&alias, false);
                            eng().emit("revoked", ());
                            break 'reconnect;
                        }
                        RevokedVerdict::Inconclusive => {
                            emit_conn(&alias, false);
                            tokio::select! {
                                _ = tokio::time::sleep(Duration::from_secs(2)) => continue 'reconnect,
                                _ = stop_rx.changed() => break 'reconnect,
                            }
                        }
                    }
                }
                if taken.end == Some(crate::receive::End::AuthFailed) {
                    // A former-username drain that stops authenticating usually means
                    // the released name's grace ran out and someone else claimed it —
                    // its directory record now carries their keys. Confirm against the
                    // KT log (never on relay say-so) and drop the alias for good.
                    if let Some(alias_hash) = &alias {
                        let mut s = inner.lock().await;
                        let taken_over = match s.account.as_ref() {
                            Some(account) => {
                                let mine: Option<String> = s
                                    .history
                                    .previous_usernames()
                                    .iter()
                                    .find(|u| &identity_hash_for(u) == alias_hash)
                                    .cloned();
                                match mine {
                                    Some(name) => {
                                        match client.owns_username(account, &name).await {
                                            Ok(false) => {
                                                s.history.remove_previous_username(&name);
                                                let _ = s.persist();
                                                true
                                            }
                                            _ => false, // still ours / inconclusive: retry
                                        }
                                    }
                                    None => true, // not in our alias list — nothing to drain
                                }
                            }
                            None => false,
                        };
                        if taken_over {
                            sub.close().await;
                            break 'reconnect;
                        }
                    }
                    if drain {
                        break 'reconnect;
                    }
                    emit_conn(&alias, false);
                    tokio::select! {
                        _ = eng().backoff_sleep(backoff.next_delay()) => continue 'reconnect,
                        _ = stop_rx.changed() => break 'reconnect,
                    }
                }

                if !alive {
                    // Not acknowledged as far as we know: it comes again, and is known then.
                    emit_conn(&alias, false);
                    continue 'reconnect;
                }
                idle_from = tokio::time::Instant::now();
            }
        }
        emit_conn(&alias, false);
    })
}
