// ═══════════════════════════════════════════════════════════════════════════════
// Thread
// ═══════════════════════════════════════════════════════════════════════════════
let cur = { kind: 'chat', peer: null, username: null, verified: false, safety: '', keyChanged: false, timer: null, blocked: false };

// ── Per-chat drafts ────────────────────────────────────────────────────────────
// Composer text, reply state and queued attachments are saved per conversation and
// restored on reopen — switching chats can never send chat A's draft into chat B.
// In-memory only: a draft never touches disk. It survives a lock (see scrubDecryptedUi)
// — it is the user's own unsent text, and an idle lock eating it would be a bug.
const drafts = new Map(); // draft key -> { text, replyTo, replyWho, replyText, queue }
function draftKey() {
  if (!cur.username && !cur.peer) return null;
  return cur.kind === 'group' ? 'group:' + cur.peer : 'chat:' + cur.username;
}
function saveDraft() {
  const key = draftKey();
  if (!key || cur.parked) return;
  endPicking(); // (called whenever this chat is left)
  if (editing) endEdit(); // the draft was put away when that began, and is what is kept
  const text = $('#th-input').value;
  const queue = attachQueue.slice();
  attachQueue = [];
  renderQueue();
  if (text.trim() || replyTo || queue.length) {
    drafts.set(key, { text, replyTo, replyWho, replyText: $('#th-replytext').textContent, queue });
  } else {
    drafts.delete(key);
  }
  $('#th-input').value = '';
  $('#th-input').style.height = 'auto';
  updateCmp(); // the queue emptied above ran it too early — the input just cleared
}
function restoreDraft() {
  closeCmpPanel(); // a chat switch never inherits the previous chat's emoji/GIF panel
  const d = drafts.get(draftKey());
  const inp = $('#th-input');
  inp.value = d ? d.text : '';
  fitInput();
  attachQueue = d && d.queue ? d.queue.slice() : [];
  renderQueue();
  if (d && d.replyTo) {
    replyTo = d.replyTo;
    replyWho = d.replyWho;
    $('#th-replytext').textContent = d.replyText || '';
    showReplyBar();
  } else {
    clearReply();
  }
}

// ── Pinned-messages banner ──────────────────────────────────────────────────────
// `curPins` = the open thread's pinned messages, oldest→newest. The banner shows one;
// tapping jumps to it and cycles to the next (Telegram-style), the chevron opens the
// full list. Re-fed on every render (renderThread / renderGroupThread).
let curPins = [];
let pinCursor = 0;
function updatePinBar(pins) {
  curPins = pins;
  if (pinCursor >= pins.length) pinCursor = Math.max(0, pins.length - 1);
  const bar = $('#th-pinbar');
  bar.hidden = !pins.length;
  if (!pins.length) return;
  const m = pins[pinCursor];
  $('#th-pinlabel').textContent = pins.length > 1 ? `Pinned ${pinCursor + 1}/${pins.length}` : 'Pinned';
  $('#th-pintext').textContent = m.voice ? '🎤 Voice message' : m.attachment ? '📎 ' + m.body : stripMarkers(m.body);
}
$('#th-pinbar').onclick = (e) => {
  if (e.target.closest('#th-pinlist')) { e.stopPropagation(); pinnedListModal(); return; }
  if (!curPins.length) return;
  jumpToMsg(curPins[pinCursor].msg_id);
  pinCursor = (pinCursor + 1) % curPins.length; // next tap surfaces the next pin
  updatePinBar(curPins);
};

// ── Note-to-self ────────────────────────────────────────────────────────────────
// A local conversation under the reserved NOTE_PEER key: no contact, no KT resolve, no
// receipts/typing/calls — notes self-sync to your own other devices and nothing else.
async function openNote() {
  saveDraft();
  threadWin.delete(NOTE_PEER); // fresh open: back to the default window
  cur = { kind: 'chat', peer: NOTE_PEER, username: NOTE_PEER, display: 'Note to self', verified: false, safety: '', keyChanged: false, timer: null, blocked: false, note: true };
  cur.avatar = null;
  const av = $('#th-avatar');
  av.innerHTML = icon('bookmark');
  av.style.setProperty('--av-h', hue(NOTE_PEER));
  show('thread');
  $('#th-name').textContent = 'Note to self';
  paintHeadLine();
  $('#th-keychange').hidden = true;
  $('#th-searchbar').hidden = true;
  $('#th-timerchip').hidden = true;
  $('#th-blocked').hidden = true;
  $('#th-left').hidden = true;
  $('#th-knock').hidden = true;
  $('#th-form').style.display = '';
  $('#th-mic').hidden = false;
  $('#th-call').hidden = true; // you can't ring yourself
  cancelVoice();
  stopNowPlaying();
  restoreDraft();
  const mine = cur;
  await renderThread(NOTE_PEER); // callers may jump to a message right after
  if (cur !== mine) return; // another thread was opened meanwhile
  invoke('set_open_chat', { peer: NOTE_PEER }).catch(() => {});
  if (!IS_ANDROID) $('#th-input').focus();
}

// "Request to chat": an explicit knock — the recipient's request screen shows a row
// without the sender having to compose a first message.
$('#th-knockbtn').onclick = async () => {
  const btn = $('#th-knockbtn');
  const username = cur.username;
  busy(btn, true, 'Sending…');
  try {
    await invoke('send_chat_request', { username });
    busy(btn, false);
    toast('Message request sent', 'ok');
    $('#th-knock').hidden = true;
    if (cur.username === username && cur.peer) await renderThread(cur.peer); // system chip
    loadChats();
  } catch (e) { busy(btn, false); toast(say(e), 'err'); }
};

// In-app back buttons pop history so the state stack stays aligned with the UI
// (the popstate handler does the actual navigation).
// (The arrow leaves the chat also while a message is being answered: the draft keeps that. It
// does not keep a voice message: one that is still being recorded stops first, as on Back.)
$('#th-back').onclick = () => (replyTo && !(vrec && !vrec.blob) ? navBack(BACK_TO.thread) : history.back());
$('#nc-back').onclick = () => history.back();
$('#se-back').onclick = () => history.back();

$('#nc-start').onclick = async () => {
  const u = $('#nc-user').value.trim();
  if (!u) return toast('Enter a username', 'err');
  openThread(u, null); // thread header shows its own verifying spinner
};
$('#nc-user').addEventListener('keydown', (e) => { if (e.key === 'Enter') $('#nc-start').click(); });

// A group thread reuses the thread screen; chat-only chrome hides itself.
async function openGroup(groupId, name) {
  saveDraft(); // park the previous chat's composer state before switching
  threadWin.delete(groupId); // fresh open: back to the default window
  cur = { kind: 'group', peer: groupId, username: name, verified: false, safety: '', keyChanged: false, timer: null, blocked: false, left: false };
  cur.avatar = (lastConvs.find((x) => x.kind === 'group' && x.peer === groupId) || {}).avatar || null;
  setAvatarEl($('#th-avatar'), cur.avatar, name, true, groupId);
  show('thread');
  // (The timer badge rides the avatar, chat-list style, instead of a chip eating header width.)
  $('#th-name').textContent = ell25(name);
  paintHeadLine();
  $('#th-keychange').hidden = true;
  $('#th-timerchip').hidden = true;
  $('#th-blocked').hidden = true;
  $('#th-left').hidden = true;
  $('#th-knock').hidden = true;
  $('#th-pinbar').hidden = true;
  if (!gifOk) probeGif(); // unlock-time probe may have raced the network — retry
  $('#th-mic').hidden = false;
  $('#th-call').hidden = false; // group voice call (mesh; voice-only)
  paintGroupCallBtn(false); // until the thread says a call of it runs
  cancelVoice();
  stopNowPlaying();
  restoreDraft();
  const mine = cur;
  await renderGroupThread(groupId);
  // Another thread was opened meanwhile: it is the open one, and this one was not read.
  if (cur !== mine) return;
  invoke('set_open_chat', { peer: groupId }).catch(() => {});
  try { await invoke('mark_group_seen', { groupId }); } catch (_) {}
  if (cur !== mine) return;
  invoke('clear_group_unread_on_open', { groupId }).then(loadChats).catch(() => {});
  // Mobile: never autofocus on open — it pops the keyboard over the thread the user
  // came to read. Tapping the composer is the "I want to type" signal.
  if (!IS_ANDROID) $('#th-input').focus();
}

async function renderGroupThread(groupId, anchor) {
  let t;
  const said = runningSaid;
  try {
    t = await invoke('group_thread', { groupId, limit: winFor(groupId), anchor: anchor || null, haveAvatar: cur.avatarTag || null });
  } catch (e) { return; }
  // The answer of a thread that is no longer the open one must not be painted into the one
  // that is, nor written into `cur`: a group's name there became the username the next
  // message, call or block of the chat opened since went to.
  if (cur.kind !== 'group' || cur.peer !== groupId) return;
  curMore = t.more;
  keepWin(groupId, t.messages);
  cur.unseen = t.unseen;
  cur.username = t.name;
  setText($('#th-name'), ell25(t.name));
  cur.members = t.members; // roster for @mention autocomplete + highlighting
  cur.isAdmin = !!t.is_admin;
  cur.admin = t.admin || null;
  // (By a username they had before as well: older messages have that one.)
  const mset = new Set([...t.members, ...(t.former || [])].map((u) => u.toLowerCase()));
  cur.myFormer = new Set((t.my_former || []).map((u) => u.toLowerCase()));
  // Left (or removed): the thread stays readable, everything that sends is hidden.
  cur.left = !!t.left;
  paintHeadLine();
  $('#th-left').hidden = !cur.left;
  $('#th-form').style.display = cur.left ? 'none' : '';
  $('#th-mic').hidden = cur.left;
  $('#th-call').hidden = cur.left;
  // "Join call" (90-groupcall.js) — unless the shell has said otherwise since this was read.
  if (said === runningSaid) paintGroupCallBtn(!!t.call_running && !cur.left);
  // Group disappearing timer: badge over the avatar, chat-list style (no header chip).
  cur.timer = t.timer_secs ?? null;
  $('#th-timerchip').hidden = true;
  // (Only if it changed: a picture put there anew is decoded anew. The one we have is not sent
  // again, only named.)
  const head = JSON.stringify([t.avatar_tag, t.name, cur.timer]);
  if (cur.head !== head) {
    cur.head = head;
    if (t.avatar || !t.avatar_tag) cur.avatar = t.avatar || null;
    cur.avatarTag = t.avatar_tag;
    setAvatarEl($('#th-avatar'), cur.avatar, t.name, true, groupId);
    paintGroupAvatarTimer();
  }
  const box = $('#th-thread');
  const nearBottom = atEnd(box) || !box.childElementCount;
  const keep = box.scrollTop;
  const rows = t.messages.map((m) => ({ ...m, direction: m.mine ? 'outgoing' : 'incoming' }));
  // Roster in the signature: a membership change re-renders bubbles because it can
  // re-color @mention chips, even though the messages themselves didn't change.
  box.classList.add('group');
  reconcileThread(box, threadItems(rows, (m, grp) => groupBubble(m, grp, mset), '|' + [...mset].join(',') + '|' + facesNow(t.members)));
  const dividerEl = box.querySelector('.unread-div');
  renderFailedSends(box);
  countNew(t.total, nearBottom);
  if (dividerEl && nearBottom && cur.toNew) {
    dividerEl.scrollIntoView({ block: 'center' });
    newSinceScroll = 0;
  } else {
    box.scrollTop = nearBottom ? box.scrollHeight : keep;
  }
  cur.toNew = false;
  updateTypingBubble(); // repaint wiped it; the bubble is always the last element
  updateJumpFab();
  updateStickyDate();
  paintMarks();
  updatePinBar(t.pinned); // window-independent — a pin renders in the banner however old
}

// Timer badge over the header avatar for groups — same look as the chat list's.
function paintGroupAvatarTimer() {
  const av = $('#th-avatar');
  av.querySelectorAll('.av-timer').forEach((n) => n.remove());
  if (cur.kind === 'group' && cur.timer) {
    av.insertAdjacentHTML('beforeend', `<span class="av-timer">${icon('clock')}${tlabel(cur.timer)}</span>`);
  }
}

// What a message answers, above it: a press goes there.
function quoteOf(m) {
  const q = document.createElement('span');
  q.className = 'quote'; q.dataset.jump = m.reply_to_id;
  q.textContent = m.reply_preview || '';
  q.onclick = (e) => { e.stopPropagation(); jumpToMsg(q.dataset.jump); };
  return q;
}
function fwdTag() {
  const tag = document.createElement('span');
  tag.className = 'fwd-tag';
  tag.innerHTML = `${icon('send')}Forwarded`;
  return tag;
}

// One group-chat bubble (the 1:1 equivalent is `bubble()` below). `mset` is the
// lowercase roster set for @mention highlighting.
function groupBubble(m, grp, mset) {
  const el = document.createElement('div');
  el.className = 'bubble ' + (m.mine ? 'out' : 'in') + (grp ? ' ' + grp : '');
  el.dataset.msgId = m.msg_id || '';
  el.dataset.st = m.status || '';
  // Sender name only on the first bubble of a cluster (not for our own).
  const senderSpan = (!m.mine && (grp === '' || grp === 'grp-top')) ? (() => {
    const who = document.createElement('span');
    who.className = 'sender'; who.textContent = m.sender_name;
    paintWho(who, m.sender_name);
    return who;
  })() : null;
  // Groups have no receipts, so "mine" tops out at a single sent tick — honest, and
  // it still separates "handed to the relay" from the optimistic spinner.
  const edited = m.edited ? '<span class="edited-tag">edited</span>' : '';
  const meta = m.mine && m.status !== 'failed' ? statusIcon(m.status || 'sent') : '';
  const pinMark = m.pinned ? `<span class="pin-mark">${icon('pin')}</span>` : '';
  const timeHtml = (notOut(m) || grp === '' || grp === 'grp-bot') ? `<span class="t">${pinMark}${edited}${hhmm(m.sent_at)}${meta}</span>` : (pinMark || edited ? `<span class="t">${pinMark}${edited}</span>` : '');
  if (m.attachment) {
    // Same renderers as 1:1 (image preview / file chip / voice player); they fetch
    // through cur.peer, which is the group id here — attachment_ref resolves both.
    // They own el.innerHTML, so the sender label is prepended after.
    (m.voice ? renderVoice : renderAttachment)(el, m, timeHtml, false);
    if (m.reply_to_id) el.prepend(quoteOf(m));
    if (m.forwarded) el.prepend(fwdTag());
    if (senderSpan) el.prepend(senderSpan);
    if (m.caption) {
      const cap = document.createElement('div');
      cap.className = 'caption';
      cap.appendChild(formatText(m.caption, mset));
      el.appendChild(cap);
    }
  } else {
    if (senderSpan) el.appendChild(senderSpan);
    if (m.forwarded) el.appendChild(fwdTag());
    if (m.reply_to_id) el.appendChild(quoteOf(m));
    const tx = document.createElement('span');
    tx.className = 'msg-text';
    tx.appendChild(formatText(m.body, mset));
    el.appendChild(m.sticker ? stickerInThread(el, m) : tx);
    if (timeHtml) el.insertAdjacentHTML('beforeend', timeHtml);
  }
  if (m.delete_at && !notOut(m)) el.appendChild(expiryBadge(m.delete_at)); // its time runs once it is out
  renderReactions(el, m);
  // Full message actions in groups — the same hover icons / long-press sheet /
  // context menu as 1:1 (msgMenu routes each action to the group backend).
  if (m.msg_id) wireMsgActions(el, m);
  if (m.status === 'failed') failedRow(el, m);
  // Their face beside the last of a run, on the side they write from.
  if (!m.mine && (grp === '' || grp === 'grp-bot')) el.appendChild(faceOf(m.sender_name));
  return el;
}
// The photos we have of a group's people: their own chats with us have them.
const faceRow = (name) => lastConvs.find((c) => c.kind === 'chat' && c.username === name);
const facesNow = (members) => members.map((u) => (faceRow(u) || {}).avatar_tag || '').join(',');
function faceOf(name) {
  const av = document.createElement('span');
  av.className = 'avatar av-msg';
  av.setAttribute('aria-hidden', 'true');
  setAvatarEl(av, (faceRow(name) || {}).avatar, name, false, name);
  return av;
}

async function openThread(username, knownPeer, display) {
  saveDraft(); // park the previous chat's composer state before switching
  if (knownPeer) threadWin.delete(knownPeer); // fresh open: back to the default window
  cur = { kind: 'chat', peer: knownPeer, username, display: display || username, verified: false, safety: '', keyChanged: false, timer: null, blocked: false };
  const row = lastConvs.find((x) => x.kind === 'chat' && x.username === username) || {};
  cur.avatar = row.avatar || null;
  cur.verified = !!row.verified; // as last known, until the check below has been made
  cur.checking = true;
  setAvatarEl($('#th-avatar'), cur.avatar, cur.display, false, username);
  show('thread');
  $('#th-left').hidden = true;
  $('#th-knock').hidden = true;
  $('#th-pinbar').hidden = true;
  $('#th-form').style.display = '';
  if (!gifOk) probeGif(); // unlock-time probe may have raced the network — retry
  $('#th-mic').hidden = false;
  $('#th-call').hidden = false;
  paintGroupCallBtn(false);
  cancelVoice();
  stopNowPlaying();
  restoreDraft();
  $('#th-name').textContent = ell25(cur.display);
  paintHeadLine();
  $('#th-keychange').hidden = true;
  $('#th-searchbar').hidden = true;
  $('#th-timerchip').hidden = true;
  // Everything below waits for the backend: if another thread is opened meanwhile, what
  // comes back belongs to this one and must not be written into that one (`cur !== mine`).
  const mine = cur;
  if (knownPeer) await renderThread(knownPeer); else $('#th-thread').innerHTML = '';
  if (cur !== mine) return;
  if (knownPeer && username === knownPeer) return blockedStranger();
  // Re-resolve the contact (KT-verified) — establishes/refreshes the session, and detects
  // a key change before we ever show a composer the user trusts.
  try {
    const r = await invoke('open_chat', { username: cur.username });
    if (cur !== mine) return;
    cur.peer = r.peer;
    cur.safety = r.safety_number;
    cur.verified = r.verified;
    cur.checking = false;
    onlineAgain();
    if (r.status === 'key_changed') {
      cur.keyChanged = true;
      $('#th-kc-num').textContent = spaced(r.safety_number);
      $('#th-keychange').hidden = false;
      paintHeadLine();
    } else {
      updateBadge();
      await renderThread(r.peer);
      if (cur !== mine) return;
      markSeen(); // tell the sender we opened it
      invoke('set_open_chat', { peer: r.peer }).catch(() => {});
      invoke('clear_unread_on_open', { username: cur.username }).catch(() => {});
      loadChats(); // clear the unread badge in the list behind this screen
      // Mobile: no autofocus (keyboard would pop over the thread); tap to type.
      if (!IS_ANDROID) $('#th-input').focus();
      // Blocked contact? Show the banner (their traffic is being dropped).
      try {
        const c = (await invoke('conversations', { lean: true })).find((x) => x.kind === 'chat' && x.username === cur.username);
        if (cur !== mine) return;
        cur.listed = c && c.peer;
        cur.blocked = !!(c && c.blocked);
        $('#th-blocked').hidden = !cur.blocked;
        if (cur.blocked) $('#th-knock').hidden = true;
      } catch (_) {}
    }
  } catch (e) {
    if (cur !== mine) return;
    cur.checking = false;
    // No such account: for a brand-new chat (typed in "new chat") don't leave a dead
    // thread open — go back to the form so a typo is a two-second fix. For an
    // existing chat (deleted/released account) keep the history visible with a note.
    if (/doesn't exist/.test(say(e))) {
      if (!knownPeer) {
        show('newchat');
        toast(`No user named “${username}”`, 'err');
        const inp = $('#nc-user');
        inp.focus(); inp.select();
        return;
      }
      cur.gone = true;
      paintHeadLine();
      return;
    }
    paintHeadLine();
    sayOffline(e);
  }
}

// Somebody who was blocked from their request: there is a key and no username, so nobody to look
// up or to write to. Only the way back is offered; lifting the block forgets them.
function blockedStranger() {
  Object.assign(cur, { blocked: true, stranger: true, checking: false, listed: cur.peer });
  $('#th-blocked').hidden = false;
  for (const id of ['#th-knock', '#th-call', '#th-offline']) $(id).hidden = true;
  $('#th-form').style.display = 'none';
  paintHeadLine();
}

function updateBadge() {
  paintHeadLine();
  const b = $('#th-badge');
  b.className = 'badge ' + (cur.verified ? 'verified' : 'unverified');
  b.innerHTML = cur.verified ? icon('shield') + ' Verified' : 'Not verified yet';
}

function syncTimerUi() {
  const chip = $('#th-timerchip');
  chip.hidden = !cur.timer;
  if (cur.timer) $('#th-timerchip-label').textContent = tlabel(cur.timer);
  $$('#th-timeropts .topt').forEach((b) => {
    const secs = b.dataset.secs ? Number(b.dataset.secs) : null;
    b.classList.toggle('on', secs === (cur.timer ?? null));
  });
}

// The contact changed their username while the chat is open: what is sent from here on goes to
// the name they have now. A nickname stays what the chat is called.
function goesBy(name) {
  const named = cur.display !== cur.username;
  cur.username = name;
  if (named) return;
  cur.display = name;
  setText($('#th-name'), ell25(name));
  setAvatarEl($('#th-avatar'), cur.avatar, name, false, name);
}

async function renderThread(peer, anchor) {
  let msgs = [], total = 0, pins = [];
  try {
    const t = await invoke('thread', { peer, username: cur.username, limit: winFor(peer), anchor: anchor || null });
    // Not the open thread any more (see `renderGroupThread`).
    if (cur.kind !== 'chat' || cur.peer !== peer) return;
    msgs = t.messages;
    total = t.total;
    pins = t.pinned;
    curMore = t.more;
    cur.unseen = t.unseen;
    keepWin(peer, msgs);
    cur.timer = t.timer_secs ?? null;
    if (t.renamed_to) goesBy(t.renamed_to);
    syncTimerUi();
  } catch (e) { return; }
  // Brand-new 1:1 chat (nothing ever sent): offer an explicit "Request to chat" so a
  // knock reaches their request screen without the sender having to compose anything.
  $('#th-knock').hidden = !(cur.kind === 'chat' && !cur.note && !cur.blocked && !cur.keyChanged && total === 0 && !msgs.length);
  const box = $('#th-thread');
  // Keep the reading position unless the user is already near the bottom (or it's a
  // fresh open) — a repaint must never yank them away from what they're reading.
  const nearBottom = atEnd(box) || !box.childElementCount;
  const keep = box.scrollTop;
  box.classList.remove('group');
  reconcileThread(box, threadItems(msgs, (m, grp) => bubble(m, false, grp)));
  const dividerEl = box.querySelector('.unread-div');
  renderFailedSends(box);
  countNew(total, nearBottom);
  // On open with unread present, land on the divider, not the very bottom.
  if (dividerEl && nearBottom && cur.toNew) {
    dividerEl.scrollIntoView({ block: 'center' });
    newSinceScroll = 0;
  } else if (nearBottom) {
    box.scrollTop = box.scrollHeight;
    newSinceScroll = 0;
  } else {
    box.scrollTop = keep;
  }
  cur.toNew = false;
  updateTypingBubble(); // repaint wiped it; the bubble is always the last element
  updateJumpFab();
  updateStickyDate();
  paintMarks();
  updatePinBar(pins); // window-independent — a pin renders in the banner however old
}
function bubble(m, optimistic, grpPos = '') {
  const el = document.createElement('div');
  el.className = 'bubble ' + (m.direction === 'outgoing' ? 'out' : 'in') + (grpPos ? ' ' + grpPos : '');
  el.dataset.msgId = m.msg_id || '';
  el.dataset.st = m.status || '';
  el.dataset.ts = m.sent_at || 0;
  const edited = m.edited ? '<span class="edited-tag">edited</span>' : '';
  const meta = m.direction === 'outgoing' && m.status !== 'failed' ? statusIcon(m.status, optimistic) : '';
  const pinMark = m.pinned ? `<span class="pin-mark">${icon('pin')}</span>` : '';
  // Timestamp only on the last bubble of a cluster (or a standalone one).
  const showTime = optimistic || notOut(m) || grpPos === '' || grpPos === 'grp-bot';
  const time = showTime ? `<span class="t">${pinMark}${edited}${hhmm(m.sent_at)}${meta}</span>` : (pinMark || edited ? `<span class="t">${pinMark}${edited}</span>` : '');
  if (m.attachment && m.voice) {
    renderVoice(el, m, time, optimistic);
  } else if (m.attachment) {
    renderAttachment(el, m, time, optimistic);
  } else {
    if (m.reply_to_id) el.appendChild(quoteOf(m));
    const tx = document.createElement('span');
    tx.className = 'msg-text';
    tx.appendChild(formatText(m.body));
    el.appendChild(m.sticker ? stickerInThread(el, m) : tx);
    if (time) el.insertAdjacentHTML('beforeend', time);
  }
  if (m.attachment && m.reply_to_id) el.prepend(quoteOf(m));
  if (m.forwarded) el.prepend(fwdTag()); // (what an attachment is drawn by empties the bubble first)
  // Caption under an attachment, in the same bubble.
  if (m.caption) {
    const cap = document.createElement('div');
    cap.className = 'caption';
    cap.appendChild(formatText(m.caption));
    el.appendChild(cap);
  }
  // Disappearing message: per-message countdown badge (removed live at expiry).
  if (m.delete_at && !notOut(m)) el.appendChild(expiryBadge(m.delete_at)); // its time runs once it is out
  if (!optimistic) renderReactions(el, m);
  if (!optimistic && m.msg_id && cur.kind === 'chat') wireMsgActions(el, m);
  if (m.status === 'failed') failedRow(el, m);
  return el;
}

// ── Disappearing-message countdown ────────────────────────────────────────────────
// Remaining time, short form ("3d" / "5h" / "12m"), rounded up. Minute granularity
// minimum — no seconds ticking away in the badge; the bubble still vanishes at the
// exact expiry second.
function fmtLeft(s) {
  if (s >= 86400) return Math.ceil(s / 86400) + 'd';
  if (s >= 3600) return Math.ceil(s / 3600) + 'h';
  return Math.max(1, Math.ceil(s / 60)) + 'm';
}
// Per-message countdown badge (ticked by the global 1s timer below).
function expiryBadge(deleteAt) {
  const ex = document.createElement('span');
  ex.className = 'expiry';
  ex.dataset.deleteAt = deleteAt;
  ex.title = 'Disappearing message';
  ex.innerHTML = icon('clock') + '<span class="expiry-left"></span>';
  ex.querySelector('.expiry-left').textContent = fmtLeft(deleteAt - Math.floor(Date.now() / 1000));
  return ex;
}
// One global 1s ticker: refresh every badge and drop bubbles the moment they expire.
// The backend reaper deletes them from the sealed history on its own tick; this only
// makes the vanish instant on screen.
setInterval(() => {
  const now = Math.floor(Date.now() / 1000);
  const over = [];
  $$('#th-thread .expiry').forEach((ex) => {
    const left = Number(ex.dataset.deleteAt || 0) - now;
    if (left <= 0) {
      const b = ex.closest('.bubble');
      if (b) over.push(b);
      return;
    }
    const t = ex.querySelector('.expiry-left');
    if (t) setText(t, fmtLeft(left));
  });
  if (over.length) glideRows($('#th-thread'), () => over.forEach((b) => b.remove()), undefined, GAP_MS);
}, 1000);

async function jumpToMsg(msgId) {
  const find = () => $(`#th-thread .bubble[data-msg-id="${CSS.escape(msgId)}"]`);
  let t = find();
  // Not rendered but older history exists: re-render anchored on the target (the
  // backend extends the window back to it), then jump.
  if (!t && curMore && cur.peer) {
    await (cur.kind === 'group' ? renderGroupThread(cur.peer, msgId) : renderThread(cur.peer, msgId));
    t = find();
  }
  if (!t) return toast('Original message is gone', 'err');
  t.scrollIntoView({ block: 'center', behavior: 'smooth' });
  t.classList.add('hl');
  setTimeout(() => t.classList.remove('hl'), 1200);
}
