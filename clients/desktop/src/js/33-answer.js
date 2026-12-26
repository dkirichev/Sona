// ═══════════════════════════════════════════════════════════════════════════════
// What the message field is for just now: an answer to a message, or a message of ours
// being changed. Each has its bar above the field. (No-monolith: beside 33-msg-actions.js.)
// ═══════════════════════════════════════════════════════════════════════════════

// ── Answering ───────────────────────────────────────────────────────────────────
let replyTo = null;
let replyWho = null; // whose it is: { name, seed } (no seed: our own)
function startReply(m) {
  if (editing) endEdit(); // one thing at a time
  replyTo = m.msg_id;
  replyWho = m.direction === 'outgoing' ? { name: 'yourself' }
    : cur.kind === 'group' ? { name: m.sender_name || 'them', seed: m.sender_name || '' }
      : { name: cur.display || cur.username, seed: cur.username };
  $('#th-replytext').textContent = m.sticker ? 'Sticker' : m.voice ? '🎤 Voice message' : m.attachment ? '📎 ' + m.body : stripMarkers(m.body);
  showReplyBar();
  $('#th-input').focus();
}
function showReplyBar() {
  const name = $('#th-replyname');
  name.textContent = replyWho ? replyWho.name : 'a message';
  paintWho(name, replyWho && replyWho.seed);
  $('#th-replybar').hidden = false;
}
function clearReply() { replyTo = null; replyWho = null; $('#th-replybar').hidden = true; }
$('#th-replycancel').onclick = clearReply;
$('#th-replyjump').onclick = () => { if (replyTo) jumpToMsg(replyTo); };

// Somebody's name in their colour, the one their avatar has.
function paintWho(el, seed) {
  el.classList.toggle('who', !!seed);
  if (seed) el.style.setProperty('--who', hue(seed)); else el.style.removeProperty('--who');
}

// ── Changing a message ──────────────────────────────────────────────────────────
// In the message field itself, where a line break is a line break. What was being written
// there waits as the chat's draft, and is back when the edit is saved or given up.
const EDIT_SECS = 300; // how long after sending (the app checks it as well)
let editing = null; // { m, key, kind, peer, username }
const mayEdit = (m) => m.direction === 'outgoing' && !m.attachment && !m.sticker && !m.system
  && (notOut(m) || Math.floor(Date.now() / 1000) - m.sent_at <= EDIT_SECS);
function startEdit(m, text) {
  if (editing) endEdit();
  saveDraft();
  clearReply();
  editing = { m, key: draftKey(), kind: cur.kind, peer: cur.peer, username: cur.username };
  $('#th-edithint').textContent = notOut(m) ? 'It has not been sent yet, and goes out the way you leave it here.'
    : `Possible until ${hhmm(m.sent_at + EDIT_SECS)}. ${cur.note ? 'Your other devices show it too' : cur.kind === 'group' ? 'Every member sees it' : 'Both sides see it'}.`;
  $('#th-editbar').hidden = false;
  $('#th-form').classList.add('editing');
  $('#th-main .cm-send').innerHTML = icon('check');
  $('#th-main').setAttribute('aria-label', 'Save the edit');
  const inp = $('#th-input');
  inp.value = text == null ? m.body : text;
  fitInput();
  updateCmp();
  inp.focus();
  inp.setSelectionRange(inp.value.length, inp.value.length);
  paintMarks();
}
function endEdit() {
  if (!editing) return;
  const { key } = editing;
  editing = null;
  $('#th-editbar').hidden = true;
  $('#th-form').classList.remove('editing');
  $('#th-main .cm-send').innerHTML = icon('send');
  $('#th-main').setAttribute('aria-label', 'Send or attach');
  // (Their username may have changed meanwhile, and with it what the draft is known by.)
  const now = draftKey();
  if (now && now !== key && drafts.has(key)) { drafts.set(now, drafts.get(key)); drafts.delete(key); }
  restoreDraft();
  updateCmp();
  paintMarks();
}
$('#th-editcancel').onclick = () => { endEdit(); if (!TOUCH_UI) $('#th-input').focus(); };
$('#th-editjump').onclick = () => { if (editing) jumpToMsg(editing.m.msg_id); };

async function saveEdit() {
  const text = $('#th-input').value.trim();
  if (!editing || !text) return;
  if (await tooLong(text) || !editing) return; // it stays where it was written
  // (The conversation it was begun in: `cur` may have moved by the time the call returns.)
  const { m, kind, peer, username } = editing;
  endEdit();
  if (text === m.body) return;
  try {
    if (kind === 'group') await invoke('edit_group_message', { groupId: peer, msgId: m.msg_id, text });
    else await invoke('edit_message', { username, peer, msgId: m.msg_id, text });
    if (cur.peer === peer) await (kind === 'group' ? renderGroupThread : renderThread)(peer);
    loadChats();
  } catch (e) {
    toast(say(e), 'err');
    // What was typed is not lost with it, while it can still be tried again.
    if (cur.peer === peer && !editing && mayEdit(m)) startEdit(m, text);
  }
}
