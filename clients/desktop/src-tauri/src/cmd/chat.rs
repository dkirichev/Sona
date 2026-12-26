use crate::*;
use client_core::history::{Change, GroupNews};

/// The chat list: one row per pinned contact (address book), newest activity first. `lean`: its
/// pictures only by their tags ([`cmd::pictures`]).
#[tauri::command]
pub async fn conversations(
    state: tauri::State<'_, AppState>,
    lean: Option<bool>,
) -> Result<Vec<ConvView>, String> {
    chat_list(&mut *state.inner.lock().await, lean.unwrap_or_default())
}

pub(crate) fn chat_list(s: &mut Session, lean: bool) -> Result<Vec<ConvView>, String> {
    // Reap first so an expired message can never surface as a chat-list preview (the
    // periodic reaper may not have ticked yet right after unlock).
    if s.account.is_some() && s.history.reap(now_secs()) > 0 {
        s.persist()?;
    }
    let s = &*s;
    let my_key = s
        .account
        .as_ref()
        .map(|a| a.ratchet_ref().identity_key())
        .unwrap_or_default();
    let group_mine =
        |sender: Option<&str>| sender.is_some_and(|key| key == my_key || s.history.is_ours(key));
    let mut out: Vec<ConvView> = s
        .history
        .contact_pins()
        // Pending message requests live in the requests list, never in the chat list.
        .filter(|(_, pin)| pin.request.is_none())
        .map(|(username, pin)| {
            let peer = pin.identity_key.clone();
            let last = s.history.last_message(&peer);
            let (avatar, avatar_tag) = cmd::pictures::in_row(&pin.avatar, lean);
            ConvView {
                kind: "chat",
                username: username.clone(),
                last_body: last.map(|m| m.text().to_string()).unwrap_or_default(),
                last_ts: last.map(StoredMessage::shown_at).unwrap_or(0),
                last_arrived: last.map(StoredMessage::arrived_at).unwrap_or(0),
                last_outgoing: matches!(last.map(|m| m.direction), Some(Direction::Outgoing)),
                verified: pin.verified,
                timer_secs: s.history.timer(&peer),
                has_messages: last.is_some(),
                not_sent: false,
                unread: s.history.unread_count(&peer),
                last_attachment: last.is_some_and(|m| m.attachment.is_some()),
                last_voice: last.is_some_and(|m| m.attachment.as_ref().is_some_and(|a| a.voice)),
                pinned: pin.pinned,
                muted_until: pin.muted_until,
                // (Somebody blocked from their request has a key and no username.)
                nickname: (pin.nickname.clone())
                    .or((*username == peer).then(|| "Somebody you blocked".into())),
                blocked: pin.blocked,
                avatar,
                avatar_tag,
                members: 0,
                archived: pin.archived,
                manual_unread: pin.unread,
                note: false,
                peer,
            }
            .with_unsent(&s.history)
        })
        .collect();
    for (group_id, g) in s.history.group_records() {
        let last = g.messages.last();
        let (avatar, avatar_tag) = cmd::pictures::in_row(&g.avatar, lean);
        out.push(ConvView {
            kind: "group",
            peer: group_id.clone(),
            username: g.name.clone(),
            last_body: last.map(|m| m.text().to_string()).unwrap_or_default(),
            last_ts: last.map(StoredMessage::shown_at).unwrap_or(0),
            last_arrived: last.map(StoredMessage::arrived_at).unwrap_or(0),
            last_outgoing: last.is_some_and(|m| group_mine(m.sender.as_deref())),
            verified: false,
            timer_secs: g.disappearing_secs,
            has_messages: last.is_some(),
            not_sent: false,
            unread: s.history.group_unread(group_id),
            last_attachment: last.is_some_and(|m| m.attachment.is_some()),
            last_voice: last.is_some_and(|m| m.attachment.as_ref().is_some_and(|a| a.voice)),
            pinned: g.pinned,
            muted_until: g.muted_until,
            nickname: None,
            blocked: false,
            avatar,
            avatar_tag,
            members: g.members.len(),
            archived: g.archived,
            manual_unread: g.unread,
            note: false,
        });
        if let Some(row) = out.pop() {
            out.push(row.with_unsent(&s.history));
        }
    }
    // Note-to-self: a synthetic row (there is no ContactPin for it). Shown once it has
    // content; the UI can also open it any time from the "+" menu.
    {
        use client_core::NOTE_TO_SELF_PEER;
        let last = s.history.last_message(NOTE_TO_SELF_PEER);
        if last.is_some() {
            out.push(ConvView {
                kind: "chat",
                peer: NOTE_TO_SELF_PEER.to_string(),
                username: NOTE_TO_SELF_PEER.to_string(),
                last_body: last.map(|m| m.text().to_string()).unwrap_or_default(),
                last_ts: last.map(StoredMessage::shown_at).unwrap_or(0),
                last_arrived: last.map(StoredMessage::arrived_at).unwrap_or(0),
                last_outgoing: true,
                verified: false,
                timer_secs: None,
                has_messages: true,
                not_sent: false,
                unread: 0,
                last_attachment: last.is_some_and(|m| m.attachment.is_some()),
                last_voice: last.is_some_and(|m| m.attachment.as_ref().is_some_and(|a| a.voice)),
                pinned: false,
                muted_until: None,
                nickname: Some("Note to self".to_string()),
                blocked: false,
                avatar: None,
                avatar_tag: None,
                members: 0,
                archived: false,
                manual_unread: false,
                note: true,
            });
        }
    }
    // Pinned chats float; everything else by recency. What waited while this device was off all
    // comes within a second or two: of those, as they were sent. (And the same on every device.)
    out.sort_by(|a, b| {
        let recent = |c: &ConvView| (c.pinned, c.last_arrived, c.last_ts);
        let later_first = recent(b).cmp(&recent(a));
        later_first.then_with(|| a.peer.cmp(&b.peer))
    });
    Ok(out)
}

/// `limit` = window size (newest N; `None` = everything). The window auto-extends to
/// the first unread message and to `anchor` (a msg_id the UI must be able to scroll
/// to), so the divider and jump-to-quote/pin always work. `username` is the name the page has
/// the chat open under.
#[tauri::command]
pub async fn thread(
    state: tauri::State<'_, AppState>,
    peer: String,
    username: Option<String>,
    limit: Option<usize>,
    anchor: Option<String>,
) -> Result<ThreadView, String> {
    let mut s = state.inner.lock().await;
    // Reap first: an expired message must never render, even if the periodic reaper
    // hasn't ticked yet (e.g. the first paint right after unlock).
    if s.account.is_some() && s.history.reap(now_secs()) > 0 {
        s.persist()?;
    }
    // 1:1: every non-local reactor is the peer — resolve to their username.
    let peer_name = s
        .history
        .username_for_peer(&peer)
        .unwrap_or_else(|| "Them".to_string());
    let all = s.history.messages(&peer);
    let total = all.len();
    let unread = |m: &StoredMessage| {
        matches!(m.direction, Direction::Incoming) && !m.seen_receipted && !m.system
    };
    let start = window_start(
        total,
        limit,
        all.iter().position(unread),
        anchor
            .as_ref()
            .and_then(|a| all.iter().position(|m| &m.msg_id == a)),
    );
    let start = first_for_failed(&s.history, &peer, all).map_or(start, |i| start.min(i));
    let mut messages: Vec<MsgView> = all[start..].iter().map(Into::into).collect();
    for m in &mut messages {
        resolve_reactors(&mut m.reactions, |_| peer_name.clone());
    }
    // What is not out yet: marked so where it is in the thread, and — not even sealed yet —
    // after everything else, or where it was written if it failed.
    for m in &mut messages {
        if let Some(waiting) = s.history.unsent_by_id(&m.msg_id) {
            m.not_out(waiting);
        }
    }
    let typed = s.history.unsealed(&peer).map(|m| Typed {
        typed_at: m.typed_at,
        failed: m.failed.is_some(),
        row: MsgView::from(m),
    });
    let mut messages = place_typed(messages, &all[start..], start > 0, typed);
    let mut pinned: Vec<MsgView> = all
        .iter()
        .filter(|m| m.pinned && !m.system)
        .map(Into::into)
        .collect();
    // Note-to-self: there is no recipient — you always "received and read" your own
    // note, so every message renders with the seen double-tick instead of a lying
    // single "sent".
    if peer == client_core::NOTE_TO_SELF_PEER {
        for m in messages.iter_mut().chain(pinned.iter_mut()) {
            if m.direction == "outgoing" {
                m.status = "seen";
            }
        }
    }
    Ok(ThreadView {
        messages,
        timer_secs: s.history.timer(&peer),
        total,
        more: start > 0,
        pinned,
        unseen: s.history.unread_count(&peer) > 0,
        renamed_to: username.and_then(|was| goes_by(&s.history, &peer, &was)),
    })
}

/// The name the contact with the key `peer` goes by, if it is no longer `was`. What the page
/// sends goes to a name, and one they gave up may be somebody else's.
pub(super) fn goes_by(history: &History, peer: &str, was: &str) -> Option<String> {
    if history.pinned_contact_key(was) == Some(peer) {
        return None;
    }
    history.username_for_peer(peer).filter(|now| now != was)
}

/// Resolve a contact by username, KT-verified and key-change-aware. On first contact or an
/// unchanged key a session is started and the contact pinned; on a key change nothing is
/// started and the UI is told to warn.
#[tauri::command]
pub async fn open_chat(
    state: tauri::State<'_, AppState>,
    username: String,
) -> Result<OpenChatView, String> {
    open_chat_inner(&state.inner, username).await
}

pub(crate) async fn open_chat_inner(
    inner: &Arc<Mutex<Session>>,
    username: String,
) -> Result<OpenChatView, String> {
    let username = username.trim().to_string();
    if username.is_empty() {
        return Err("enter a username".into());
    }
    // The key-transparency check (and, with no session yet, the discovery) is the page's
    // "verifying key…": the relay asked with the session lock released (see `off_lock`).
    let (snap, known, my_key, has_session) = {
        let s = inner.lock().await;
        let snap = cmd::off_lock::Snapshot::take(&s)?;
        let known = s.history.pinned_contact_key(&username).map(str::to_string);
        let account = s.account.as_ref().ok_or("locked")?;
        ensure_not_self(account, &username, known.as_deref())?;
        let has_session = known
            .as_deref()
            .is_some_and(|k| account.ratchet_ref().has_session(k));
        (
            snap,
            known,
            account.ratchet_ref().identity_key(),
            has_session,
        )
    };
    let check = snap
        .client
        .check_contact(&my_key, &username, known.as_deref(), has_session)
        .await
        .map_err(|e| e.to_string())?;
    if let (None, client_core::ContactCheck::Start { discovered, .. }) = (&known, &check) {
        let key = &discovered.identity_key;
        crate::attr_heal::key_is_free(inner, &snap.client, &username, key).await?;
    }
    let mut s = inner.lock().await;
    snap.holds(&s)?;
    if s.history.pinned_contact_key(&username) != known.as_deref() {
        // Accepted or verified on another screen meanwhile: this answer is about the old pin.
        return Err("this contact changed while it was being checked — open the chat again".into());
    }
    let account = s.account.as_mut().ok_or("locked")?;
    let outcome = snap
        .client
        .finish_contact_check(account, check)
        .map_err(|e| e.to_string())?;
    if let ContactOutcome::New(c) | ContactOutcome::Unchanged(c) = &outcome {
        if c.identity_key == my_key {
            return Err("that's your own account — you can't message yourself".into());
        }
    }
    let view = match outcome {
        ContactOutcome::New(c) => {
            s.history.pin_contact(&c.username, &c.identity_key, false);
            s.history.contact_added_here(&c.username, &c.identity_key);
            OpenChatView {
                status: "new",
                peer: c.identity_key,
                username: c.username,
                safety_number: c.safety_number,
                verified: false,
                previous_key: None,
            }
        }
        ContactOutcome::Unchanged(c) => {
            let verified = s.history.contact_verified(&c.username);
            OpenChatView {
                status: "unchanged",
                peer: c.identity_key,
                username: c.username,
                safety_number: c.safety_number,
                verified,
                previous_key: None,
            }
        }
        ContactOutcome::KeyChanged {
            username,
            previous_identity_key,
            new_identity_key,
            new_safety_number,
        } => OpenChatView {
            status: "key_changed",
            peer: new_identity_key,
            username,
            safety_number: new_safety_number,
            verified: false,
            previous_key: Some(previous_identity_key),
        },
    };
    cmd::own::save_and_tell(inner, &mut s)?;
    Ok(view)
}

/// Accept a contact's changed key: re-pin it (unverified) and establish the session. Only
/// call after the user has compared the new safety number out-of-band.
#[tauri::command]
pub async fn accept_key_change(
    state: tauri::State<'_, AppState>,
    username: String,
) -> Result<OpenChatView, String> {
    let username = username.trim().to_string();
    let now = crate::attr_heal::published_key_is_free(&state.inner, &username).await?;
    let (client, was, change) = {
        let s = state.inner.lock().await;
        let was = s.history.pinned_contact_key(&username).map(str::to_string);
        let keys = was.as_ref().zip(now.as_ref());
        let change = keys.and_then(|(was, now)| s.history.key_change(&username, was, now));
        (s.client.clone().ok_or("not configured")?, was, change)
    };
    if let Some(change) = &change {
        crate::attr_heal::learn_key_change(&state.inner, &client, change, false).await;
    }
    let mut s = state.inner.lock().await;
    let account = s.account.as_mut().ok_or("locked")?;
    let c = client
        .add_contact(account, &username)
        .await
        .map_err(|e| e.to_string())?;
    s.history.pin_contact(&c.username, &c.identity_key, false);
    // What was typed for them and did not go because of the change moves to the conversation
    // with the new key. It is still the user's to send: to a key they have now accepted.
    if let Some(was) = was.filter(|was| *was != c.identity_key) {
        s.history
            .fail_unsent(&was, "their security code had changed");
        s.history.move_unsent(&was, &c.identity_key);
        // The same person on another device: their conversation goes on.
        s.history.carry_conversation(&was, &c.identity_key);
    }
    s.history.record_system(
        &c.identity_key,
        &format!("{}'s security code changed", c.username),
        now_secs(),
    );
    let view = OpenChatView {
        status: "unchanged",
        peer: c.identity_key,
        username: c.username.clone(),
        safety_number: c.safety_number,
        verified: false,
        previous_key: None,
    };
    s.persist()?;
    drop(s);
    // Messages from the new key may sit in the attribution quarantine (they arrived
    // before this accept and could not be attributed) — surface them now.
    crate::attr_heal::resolve_attr_and_replay(&state.inner, &client, &c.username).await;
    Ok(view)
}

/// Mark a contact verified (the user compared safety numbers out-of-band).
#[tauri::command]
pub async fn mark_verified(
    state: tauri::State<'_, AppState>,
    username: String,
    peer: String,
) -> Result<(), String> {
    let mut s = state.inner.lock().await;
    cmd::own::verified(&mut s, username.trim(), peer.trim());
    cmd::own::save_and_tell(&state.inner, &mut s)
}

/// Send a text message to a contact: recorded at once, and on its way from then on
/// (`cmd::queue`). The view returned says "sending".
#[tauri::command]
pub async fn send(
    state: tauri::State<'_, AppState>,
    username: String,
    text: String,
    reply_to: Option<String>,
) -> Result<MsgView, String> {
    send_inner(&state.inner, username, text, reply_to).await
}

/// The send itself, callable without a Tauri `State` — the inline-reply notification
/// action (`notif_action`) sends through the exact same path as the UI.
pub(crate) async fn send_inner(
    inner: &Arc<Mutex<Session>>,
    username: String,
    text: String,
    reply_to: Option<String>,
) -> Result<MsgView, String> {
    if text.trim().is_empty() {
        return Err("empty message".into());
    }
    let draft = cmd::queue::Draft {
        convo: String::new(),
        username: String::new(),
        group: false,
        body: text,
        reply_to,
        attachment: None,
        sticker: None,
        forwarded: false,
    };
    send_to_contact(inner, username.trim(), draft).await
}

/// Send `draft` to `username`, whatever it is; `draft.convo` is filled in here.
pub(crate) async fn send_to_contact(
    inner: &Arc<Mutex<Session>>,
    username: &str,
    mut draft: cmd::queue::Draft,
) -> Result<MsgView, String> {
    let known = |s: &Session| -> Result<Option<String>, String> {
        s.client.as_ref().ok_or("not configured")?;
        let account = s.account.as_ref().ok_or("locked")?;
        let key = s.history.pinned_contact_key(username).map(str::to_string);
        ensure_not_self(account, username, key.as_deref())?;
        if key.as_deref().is_some_and(|k| s.history.peer_blocked(k)) {
            return Err("contact is blocked — unblock them in chat settings first".into());
        }
        Ok(key)
    };
    let mut s = inner.lock().await;
    let peer = match known(&s)? {
        Some(key) => key,
        // Never talked to, never opened: there is no key to file the message under. Find out
        // who they are first (a KT-verified discovery, with the session lock released).
        None => {
            let client = s.client.clone().ok_or("not configured")?;
            drop(s);
            let contact = resolve_call_contact(inner, &client, username).await?;
            let key = &contact.identity_key;
            crate::attr_heal::key_is_free(inner, &client, username, key).await?;
            s = inner.lock().await;
            match known(&s)? {
                Some(key) if key == contact.identity_key => key,
                Some(_) => return Err("KEY_CHANGED".into()),
                None => {
                    s.history
                        .pin_contact(username, &contact.identity_key, false);
                    contact.identity_key
                }
            }
        }
    };
    draft.convo = peer.clone();
    draft.username = username.to_string();
    let recorded = cmd::queue::enqueue(&mut s, draft)?;
    // Writing to a pending requester is consent — the request clears and the chat surfaces on
    // every device (self-sync applies the same rule there). By KEY: pending rows key on
    // identity key (SP-02). (Written with the message.)
    s.history.accept_request_for_key(&peer);
    drop(s);
    Ok(MsgView::from(&recorded.on_its_way(inner).await?))
}

/// Mark the peer's messages in a conversation as seen: send a "seen" receipt over the
/// existing session so the sender's UI shows the read state. Called when the user opens a
/// thread. Covers only messages not already receipted (each receipt goes out exactly
/// once), and the network POST happens with the session lock released. False: not marked, nobody
/// is looking.
#[tauri::command]
pub async fn mark_seen(
    state: tauri::State<'_, AppState>,
    username: String,
    peer: String,
) -> Result<bool, String> {
    // "Seen" claims the user LOOKED at it. The JS gate alone is not enough: WebView2 calls
    // `document.hasFocus()` true even when its window is not foreground, so a background
    // Windows client still marked messages read. Nothing is lost (the UI re-runs this on
    // focus). NOT in `mark_seen_inner`: the notification "mark read" tap IS the user reading.
    if !eng().on_screen() {
        return Ok(false);
    }
    super::receipts::mark_seen_first(&state.inner, username, peer).await?;
    Ok(true)
}

pub(crate) use super::receipts::mark_seen_inner;

/// Send an ephemeral typing signal to a 1:1 peer (or an explicit stop). Best-effort and
/// gated by the "send typing indicators" privacy setting — off ⇒ nothing goes out.
#[tauri::command]
pub async fn set_typing(
    state: tauri::State<'_, AppState>,
    username: String,
    peer: String,
    typing: bool,
) -> Result<(), String> {
    set_typing_inner(&state.inner, username, peer, typing).await
}

/// Post typing signals in their devices' lines — a start and its stop, or the message that
/// follows, must not pass each other — but not for long: a message may be waiting behind.
async fn post_typing(client: &Client, placed: client_core::Placed) {
    let post = client.post_placed(placed);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), post).await;
}

/// Is a message of `convo` still on its way? Typing sealed after it must not get there first.
fn waits(s: &Session, convo: &str) -> bool {
    s.history
        .unsent()
        .iter()
        .any(|m| m.convo == convo && m.failed.is_none())
}

pub(crate) async fn set_typing_inner(
    inner: &Arc<Mutex<Session>>,
    username: String,
    peer: String,
    typing: bool,
) -> Result<(), String> {
    let mut s = inner.lock().await;
    if !s.prefs.send_typing {
        return Ok(());
    }
    let client = s.client.clone().ok_or("not configured")?;
    // The relay is refusing us for rate: a typing signal would take a slot a waiting
    // message needs. The peer's indicator lapses on its own.
    if client.under_rate_pressure()
        || s.history.peer_blocked(peer.trim())
        || waits(&s, peer.trim())
        || client.sends_wait(&s.history, username.trim())
    {
        return Ok(());
    }
    // Only signal to a peer we already have live sessions with — never burn a one-time
    // key or run KT discovery just to say "typing". Multi-device: seal one copy per
    // recipient DEVICE with an existing session (the pinned roster), otherwise a linked
    // device (e.g. the peer's desktop) never sees the indicator.
    let contact = contact_for(username.trim(), peer.trim());
    let sess = &mut *s;
    let Some(account) = sess.account.as_mut() else {
        return Ok(());
    };
    let envelopes = client
        .prepare_typing_fanout(account, &sess.history, &contact, typing)
        .unwrap_or_default();
    if envelopes.is_empty() {
        return Ok(());
    }
    // Typing frames advance the ratchet; on the disk before hitting the network.
    let placed = client.place_now_or_never(&s.history, envelopes);
    let sealed = s.change();
    drop(s);
    sealed.on_disk(inner).await?;
    post_typing(&client, placed).await;
    Ok(())
}

/// Ephemeral group typing signal (or stop), gated by the same privacy setting.
#[tauri::command]
pub async fn set_group_typing(
    state: tauri::State<'_, AppState>,
    group_id: String,
    typing: bool,
) -> Result<(), String> {
    let mut s = state.inner.lock().await;
    if !s.prefs.send_typing {
        return Ok(());
    }
    let client = s.client.clone().ok_or("not configured")?;
    if client.under_rate_pressure() || waits(&s, &group_id) {
        return Ok(()); // as for 1:1 typing
    }
    let Some(g) = s.history.group(&group_id) else {
        return Ok(());
    };
    let group = group_from_record(&group_id, g);
    let behind = |m: &GroupMember| client.sends_wait(&s.history, &m.username);
    if group.members.iter().any(behind) {
        return Ok(());
    }
    let sess = &mut *s;
    let Some(account) = sess.account.as_mut() else {
        return Ok(());
    };
    // Session-gated device fan-out per member (like 1:1 typing): every device of every
    // member we already have a session with sees the indicator; nobody costs network.
    let envelopes = client
        .prepare_group_typing_fanout(account, &sess.history, &group, typing)
        .unwrap_or_default();
    if envelopes.is_empty() {
        return Ok(());
    }
    let placed = client.place_now_or_never(&s.history, envelopes);
    let sealed = s.change();
    drop(s);
    sealed.on_disk(&state.inner).await?;
    post_typing(&client, placed).await;
    Ok(())
}

/// Edit one of our own sent messages (within the 5-minute window): update locally and
/// send the E2E edit so the peer's copy updates too.
#[tauri::command]
pub async fn edit_message(
    state: tauri::State<'_, AppState>,
    username: String,
    peer: String,
    msg_id: String,
    text: String,
) -> Result<(), String> {
    edit_inner(
        &state.inner,
        username.trim(),
        peer.trim(),
        msg_id.trim(),
        text.trim(),
    )
    .await
}

pub(crate) async fn edit_inner(
    inner: &Arc<Mutex<Session>>,
    username: &str,
    peer: &str,
    msg_id: &str,
    text: &str,
) -> Result<(), String> {
    if text.is_empty() {
        return Err("empty message".into());
    }
    cmd::checks::ensure_fits(text)?;
    let mut s = inner.lock().await;
    let client = s.client.clone().ok_or("not configured")?;
    // Nobody has it yet: it goes out as it reads now.
    if s.history.edit_unsealed(msg_id, text) {
        return s.persist();
    }
    if s.history.unsent_by_id(msg_id).is_none() {
        // (One that is not out is changed for when it goes.)
        cmd::checks::ensure_not_blocked(&s, username, peer)?;
    }
    let now = now_secs();
    {
        let m = s.history.message(peer, msg_id).ok_or("no such message")?;
        if m.sticker.is_some() {
            return Err(cmd::stickers::NO_WORDS.into());
        }
        if !matches!(m.direction, Direction::Outgoing) {
            return Err("not your message".into());
        }
        // (One that failed, and that they may have all the same, waits for the user.)
        let failed = s
            .history
            .unsent_by_id(msg_id)
            .is_some_and(|m| m.failed.is_some());
        if now.saturating_sub(m.sent_at) > EDIT_WINDOW_SECS && !failed {
            return Err("edit window (5 min) has passed".into());
        }
    }
    // The edit goes through the durable outbox: behind the message it edits, if that is still
    // on its way, and when the network allows. A note's goes to our own other devices.
    let edit = s.history.new_edit(peer, msg_id, text);
    let note = peer == client_core::NOTE_TO_SELF_PEER;
    if note {
        s.history.tell_of_note_change(edit.clone());
    } else {
        cmd::changes::say(&mut s, username, peer, edit.clone())?;
    }
    let me = cmd::changes::this_device(&s);
    s.history.edit_local(peer, &edit, &me);
    s.persist()?;
    drop(s);
    if note {
        cmd::notes::tell(inner);
        return Ok(());
    }
    cmd::changes::kick(inner);
    spawn_outbox_drain(inner.clone(), client, 0);
    Ok(())
}

/// Delete one message for ourselves, on all our devices. One still on its way does not go out.
#[tauri::command]
pub async fn delete_message(
    state: tauri::State<'_, AppState>,
    peer: String,
    msg_id: String,
) -> Result<(), String> {
    let mut s = state.inner.lock().await;
    cmd::own::delete_message(&mut s, peer.trim(), msg_id.trim());
    cmd::own::save_and_tell(&state.inner, &mut s)
}

/// Delete one of our own messages for everyone: E2E delete request + local removal.
#[tauri::command]
pub async fn delete_message_everyone(
    state: tauri::State<'_, AppState>,
    username: String,
    peer: String,
    msg_id: String,
) -> Result<(), String> {
    delete_everyone_inner(&state.inner, username.trim(), peer.trim(), msg_id.trim()).await
}

pub(crate) async fn delete_everyone_inner(
    inner: &Arc<Mutex<Session>>,
    username: &str,
    peer: &str,
    msg_id: &str,
) -> Result<(), String> {
    let mut s = inner.lock().await;
    let client = s.client.clone().ok_or("not configured")?;
    let waiting = s.history.unsent_by_id(msg_id).is_some();
    if !waiting {
        let m = s.history.message(peer, msg_id).ok_or("no such message")?;
        if !matches!(m.direction, Direction::Outgoing) {
            return Err("not your message".into());
        }
        cmd::checks::ensure_not_blocked(&s, username, peer)?;
    }
    // Still on its way: what has not gone does not go. A copy of it may have got there — then
    // its deletion follows it, as for a message that is out.
    let maybe_there = s.history.cancel_unsent(msg_id).unwrap_or(true);
    let note = peer == client_core::NOTE_TO_SELF_PEER;
    if note {
        // (There is nobody else than our own other devices.)
        s.history.tell_of_note_change(Change::delete(msg_id));
    } else if maybe_there {
        match cmd::changes::say(&mut s, username, peer, Change::delete(msg_id)) {
            Ok(()) => {}
            Err(e) if !waiting => return Err(e),
            // Nobody to say so to: it is taken back all the same.
            Err(e) => crate::diag!("[queue] a deletion could not be sealed: {e}"),
        }
    }
    s.history.delete_message_for_everyone(peer, msg_id);
    s.persist()?;
    let untold = maybe_there && s.history.peer_blocked(peer);
    drop(s);
    if note {
        cmd::notes::tell(inner);
        return Ok(());
    }
    cmd::changes::kick(inner);
    spawn_outbox_drain(inner.clone(), client, 0);
    if untold {
        return Err(format!(
            "Removed here. {username} is blocked and was not told, should a copy have reached them"
        ));
    }
    Ok(())
}

/// Mute (or unmute with `None`) a group, for us alone.
#[tauri::command]
pub async fn set_group_muted(
    state: tauri::State<'_, AppState>,
    group_id: String,
    until: Option<u64>,
) -> Result<(), String> {
    let mut s = state.inner.lock().await;
    if !s.history.set_group_muted(&group_id, until) {
        return Err("no such group".into());
    }
    cmd::own::save_and_tell(&state.inner, &mut s)
}

/// Set (or clear, with `None`) the disappearing-messages timer for a conversation. Syncs
/// the timer to EVERY device of the peer and self-syncs it to our own other devices
/// (multi-device), applies it locally, and drops a system chip. The sealed copies ride
/// the durable outbox, so a network blip or app kill can't leave devices with different
/// timers — they retry until the relay accepts them.
#[tauri::command]
pub async fn set_disappearing(
    state: tauri::State<'_, AppState>,
    username: String,
    peer: String,
    secs: Option<u64>,
) -> Result<(), String> {
    let mut s = state.inner.lock().await;
    let client = s.client.clone().ok_or("not configured")?;
    cmd::checks::ensure_not_blocked(&s, username.trim(), peer.trim())?;
    let contact = contact_for(username.trim(), peer.trim());
    let multi = s.multi_device;
    let sess = &mut *s;
    let account = sess.account.as_mut().ok_or("locked")?;
    let before = sess.history.set_timer_here(peer.trim(), secs);
    if multi {
        let fan = client
            .prepare_timer_fanout(account, &mut sess.history, &contact, secs)
            .await;
        let fan = match fan {
            Ok(fan) => fan,
            Err(e) => {
                sess.history.timer_back(before);
                return Err(e.to_string());
            }
        };
        // All copies due immediately: a timer flip is a rare, single control message,
        // so the self-sync burst-correlation jitter buys nothing here.
        let what = client_core::history::Setting::timer();
        let history = &mut sess.history;
        history.outbox_push_setting(peer.trim(), &what, fan.immediate);
        sess.history.outbox_push(fan.deferred, 0);
    } else {
        // Single-device: one control message over the existing session — no discovery
        // round-trip (and no one-time-key burn) just to flip a timer.
        let told = client.set_disappearing(account, &sess.history, &contact);
        if let Err(e) = told.await {
            sess.history.timer_back(before);
            return Err(e.to_string());
        }
    }
    let label = timer_label(secs);
    s.history.record_system(peer.trim(), &label, now_secs());
    s.persist()?;
    drop(s);
    if multi {
        spawn_outbox_drain(state.inner.clone(), client, 0);
    }
    Ok(())
}

/// Set (or clear, with `None`) the disappearing-messages timer for a GROUP: for every device
/// of every member and our own other devices, with a system chip in the group thread.
#[tauri::command]
pub async fn set_group_disappearing(
    state: tauri::State<'_, AppState>,
    group_id: String,
    secs: Option<u64>,
) -> Result<(), String> {
    set_group_timer_inner(&state.inner, &group_id, secs).await
}

pub(crate) async fn set_group_timer_inner(
    inner: &Arc<Mutex<Session>>,
    group_id: &str,
    secs: Option<u64>,
) -> Result<(), String> {
    cmd::group_news::change(inner, group_id, |s| {
        cmd::group_news::ours(s, group_id)?;
        s.history.set_group_timer(group_id, secs);
        s.history
            .record_group_system(group_id, &timer_label(secs), now_secs());
        cmd::group_news::tell(s, group_id, GroupNews::Timer { secs });
        Ok(())
    })
    .await
}

#[tauri::command]
pub fn set_open_chat(peer: Option<String>) {
    if let Some(p) = &peer {
        // Opening a chat consumes its shade notification.
        eng().clear_chat_notif(p);
    }
    if let Ok(mut g) = eng().open_chat.lock() {
        *g = peer;
    }
}
