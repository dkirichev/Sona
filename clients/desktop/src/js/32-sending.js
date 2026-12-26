// ═══════════════════════════════════════════════════════════════════════════════
// Messages of ours that are not out yet.
//
// A sent text is recorded by the app the moment it is sent and goes out by itself: the
// thread the app hands back has it as "sending" (`status`), or "failed" with the reason, and
// nothing about it lives in this page. What does live here: the bubble shown until the app
// has recorded it, and attachments whose upload is under way or failed — a file is not
// recorded before it is at the relay.
// ═══════════════════════════════════════════════════════════════════════════════

const notOut = (m) => m.status === 'sending' || m.status === 'failed';

// A message that will not go out by itself: why, and what can be done about it. Sending it
// again is the same message under the same id — whoever did get it does not get it twice.
// With a copy of it perhaps there already (`in_doubt`; the reason says so), it is not called
// "not sent": deleting it then deletes it at theirs too.
const notSent = (inDoubt) => (inDoubt ? 'Stopped sending' : 'Not sent');
// Why, without the request and its address when all it says is that there is no network.
const whyNot = (why, inDoubt) => (inDoubt ? why : sayNet(why));
function failedRow(el, m) {
  el.classList.add('failed');
  const { kind, peer } = cur; // the thread it is shown in, wherever the user is later
  const repaint = () => {
    if (cur.peer === peer) (kind === 'group' ? renderGroupThread : renderThread)(peer);
    loadChats();
  };
  el.appendChild(failedButtons(
    notSent(m.in_doubt) + (m.failed ? ': ' + whyNot(m.failed, m.in_doubt) : ''),
    ['Retry', async () => {
      try { await invoke('retry_send', { msgId: m.msg_id }); } catch (e) { toast(say(e), 'err'); }
      repaint();
    }],
    ['Delete', () => deleteNotOut(m)],
  ));
}
function failedButtons(why, ...buttons) {
  const row = document.createElement('div');
  row.className = 'failed-row';
  const note = document.createElement('span');
  note.className = 'failed-note';
  note.textContent = why;
  row.appendChild(note);
  for (const [label, fn] of buttons) {
    const b = document.createElement('button');
    b.type = 'button';
    b.className = 'failed-btn';
    b.textContent = label;
    b.onclick = (ev) => { ev.stopPropagation(); fn(); };
    row.appendChild(b);
  }
  return row;
}

// Delete one that is not out: what has not gone does not go. (Should a copy have got to one
// of their devices already, the app has it deleted there.)
async function deleteNotOut(m) {
  const { kind, peer, username } = cur;
  try {
    if (kind === 'group') await invoke('delete_group_message_everyone', { groupId: peer, msgId: m.msg_id });
    else await invoke('delete_message_everyone', { username, peer, msgId: m.msg_id });
    purgeMediaCache(m.msg_id);
  } catch (e) { toast(say(e), 'err'); }
  if (cur.peer === peer) await (kind === 'group' ? renderGroupThread(peer) : renderThread(peer));
  loadChats();
}

// The app gave up on a message: said once, wherever the user is.
function onSendFailed(p) {
  const c = lastConvs.find((x) => x.peer === p.convo && (x.kind === 'group') === !!p.group);
  toast(`${notSent(p.in_doubt)}${c ? ' to ' + (c.nickname || c.username) : ''}: ${whyNot(p.why, p.in_doubt)}`, 'err');
  // Their key changed: the open thread asks for the check a send needs first.
  if (/security code changed/.test(p.why) && current === 'thread' && cur.kind === 'chat'
      && cur.peer === p.convo && !cur.keyChanged) openThread(cur.username, cur.peer, cur.display);
}

// An edit or a deletion that could be told to nobody: here it is made, there it is not.
function onChangeFailed(p) {
  // (A group's change stays put down, and is tried again, unless nobody can ever get it.)
  if (p.group !== undefined) {
    const not = p.never ? 'cannot reach the others' : 'has not reached the others yet';
    return toast(`What you changed in ${p.group || 'a group'} ${not}: ${say(p.why)}`, 'err');
  }
  const c = lastConvs.find((x) => x.peer === p.convo && x.kind !== 'group');
  toast(`Your ${p.what} did not reach ${c ? c.nickname || c.username : 'them'}: ${say(p.why)}`, 'err');
}

// ── Failed uploads (and texts the app could not even record) ───────────────────
// Kept in memory and re-rendered as a red bubble with Retry/Discard where it was sent, the
// conversation going on below it — a repaint must never eat it.
let failedSeq = 0;
const failedSends = new Map(); // draft key -> [{ fid, kind, ... }]
function noteFailedSend(entry, key) {
  key = key || draftKey(); // callers pass the key captured at send time (async races)
  if (!key) return;
  entry.fid = ++failedSeq;
  entry.at = Math.floor(Date.now() / 1000);
  entry.key = key;
  const list = failedSends.get(key) || [];
  list.push(entry);
  failedSends.set(key, list);
}
function dropFailedSend(entry) {
  const list = failedSends.get(entry.key) || [];
  const i = list.findIndex((e) => e.fid === entry.fid);
  if (i >= 0) list.splice(i, 1);
  if (!list.length) failedSends.delete(entry.key);
}
function failedLabel(e) {
  if (e.kind === 'voice') return '🎤 Voice message';
  if (e.kind === 'file') return '📎 ' + e.name;
  if (e.kind === 'sticker') return 'Sticker';
  return e.text;
}
async function retryFailedSend(entry) {
  dropFailedSend(entry);
  if (entry.kind === 'text') return sendTextMessage(entry.text, entry.replyTo);
  if (entry.kind === 'sticker') return sendStickerMessage(entry.sticker, entry.replyTo);
  if (entry.kind === 'file') {
    const r = await sendOneFile({ file: entry.file, bytes: entry.bytes, name: entry.name, isImage: entry.isImage, px: entry.px }, entry.caption || null, entry.replyTo);
    if (r !== 'key_changed' && cur.peer) {
      await (cur.kind === 'group' ? renderGroupThread(cur.peer) : renderThread(cur.peer));
      loadChats();
    }
    return;
  }
  if (entry.kind === 'voice') return sendVoiceBlob(entry);
}
// Append the red failed bubbles for the open conversation (called after every repaint).
function renderFailedSends(box) {
  renderPendingSends(box); // being recorded: last, but for what failed just now
  const list = failedSends.get(draftKey());
  if (!list || !list.length) return;
  for (const e of list) {
    const el = document.createElement('div');
    el.className = 'bubble out failed';
    const tx = document.createElement('span');
    tx.className = 'msg-text';
    tx.textContent = failedLabel(e);
    el.appendChild(tx);
    el.appendChild(failedButtons('Not sent',
      ['Retry', () => { el.remove(); retryFailedSend(e); }],
      ['Discard', () => { dropFailedSend(e); el.remove(); }]));
    box.insertBefore(el, firstAfter(box, e.at));
  }
}
// The first of the rows at the end of the thread that came after `at` (`null`: none did).
function firstAfter(box, at) {
  let first = null;
  for (let r = box.lastElementChild; r; r = r.previousElementSibling) {
    if (!r.dataset.at) continue; // no message: a day, the unread divider, one being recorded
    if (Number(r.dataset.at) <= at) break;
    first = r;
  }
  // A day that begins with it, or the divider above it, belongs to it.
  while (first && first.previousElementSibling && first.previousElementSibling.matches('.daysep, .unread-div')) {
    first = first.previousElementSibling;
  }
  return first;
}

// Texts on their way to the app: it records them at once, unless something holds it up for a
// moment. Their "sending" bubbles are kept here (by origin chat) and put back after each
// repaint — a repaint never eats them.
const pendingSends = new Map(); // draft key -> Set of bubble elements
function notePendingSend(key, el) {
  if (!key) return;
  if (!pendingSends.has(key)) pendingSends.set(key, new Set());
  pendingSends.get(key).add(el);
}
function dropPendingSend(key, el, keepUntilRepaint) {
  const set = pendingSends.get(key);
  if (set) {
    set.delete(el);
    if (!set.size) pendingSends.delete(key);
  }
  // Sent: the repaint that follows replaces the bubble in one step (no blink).
  if (!keepUntilRepaint) el.remove();
}
function renderPendingSends(box) {
  for (const el of pendingSends.get(draftKey()) || []) box.appendChild(el);
}

// Is this more than one message holds? Then the user is told, with the limit, and whoever asked
// keeps the text. (The app knows the limit; no text this short is near it.)
async function tooLong(text) {
  if (text.length < 5000) return false;
  const { peer } = cur;
  const why = await invoke('text_too_long', { text });
  if (why) toast(why, 'err', 7000);
  return !!why || cur.peer !== peer; // gone elsewhere meanwhile: not to be sent there
}

// The text send (composer submit + failed-bubble Retry share it): the app records the
// message and it goes out by itself — returning says it is recorded, not that it is out.
async function sendTextMessage(text, rt) {
  const peer = cur.peer;
  const sentFromKey = draftKey(); // failed entries file under the ORIGIN chat, not wherever the user is later
  const box = $('#th-thread');
  if (peer === NOTE_PEER) {
    // Note-to-self: the local record IS the send — failure here is a real bug, not
    // an offline relay, so no optimistic bubble theater.
    try {
      await invoke('send_note', { text, replyTo: rt || null });
      await renderThread(NOTE_PEER);
      loadChats();
    } catch (err) { toast('Note failed: ' + say(err), 'err'); }
    return;
  }
  const isGroup = cur.kind === 'group';
  const { username } = cur;
  // Shown at once; the thread has it (as "sending") as soon as the app has recorded it.
  const optimistic = bubble({ direction: 'outgoing', body: text, sent_at: Math.floor(Date.now() / 1000) }, true);
  rise(optimistic);
  box.appendChild(optimistic);
  box.scrollTop = box.scrollHeight;
  notePendingSend(sentFromKey, optimistic);
  const repaint = async () => { if (cur.peer === peer) await (isGroup ? renderGroupThread(peer) : renderThread(peer)); };
  try {
    if (isGroup) await invoke('send_group_msg', { groupId: peer, text, replyTo: rt || null });
    else await invoke('send', { username, text, replyTo: rt || null });
    dropPendingSend(sentFromKey, optimistic, true);
    countRepaint();
    await repaint();
    optimistic.remove();
    if (listBeside()) refreshListBeside(); else loadChats();
  } catch (err) {
    dropPendingSend(sentFromKey, optimistic);
    if (say(err) === 'KEY_CHANGED') { input.value = text; updateCmp(); return openThread(username, peer); }
    noteFailedSend({ kind: 'text', text, replyTo: rt || null }, sentFromKey);
    await repaint();
    toast('Not sent: ' + say(err), 'err');
  }
}
