// ═══════════════════════════════════════════════════════════════════════════════
// Files on their way: the ones chosen, above the field until they are sent, and the sending.
// Split from 40-voice.js (no-monolith).
// ═══════════════════════════════════════════════════════════════════════════════
// ── Attachment queue: drag-drop, paste, multi-select. Files sit in a chip strip above
// the composer until Send; a caption typed alongside rides the FIRST attachment (E).
let attachQueue = []; // { file, name, isImage, thumb }
function renderQueue() {
  const q = $('#th-queue');
  q.replaceChildren(...attachQueue.map((it) => it.tile || (it.tile = queueTile(it))));
  q.hidden = attachQueue.length === 0;
  updateCmp(); // queued files count as "composing" — the main button becomes send
}
// A picture as itself, anything else as its name. Several go in the order they stand in, which
// is changed by dragging one, or with the arrow keys.
function queueTile(it) {
  const el = document.createElement('div');
  el.className = 'aq-tile' + (it.thumb ? ' pic' : '');
  el.tabIndex = 0;
  el.setAttribute('role', 'group');
  el.setAttribute('aria-label', it.name);
  el.title = it.name;
  if (it.thumb) {
    const img = document.createElement('img');
    img.alt = ''; img.draggable = false;
    img.src = it.thumb;
    el.append(img);
  } else {
    el.innerHTML = `<span class="aq-ico">${icon('file')}</span>`;
    const name = document.createElement('span');
    name.className = 'aq-name'; name.textContent = it.name;
    el.append(name);
  }
  const rm = document.createElement('button');
  rm.className = 'aq-rm'; rm.type = 'button'; rm.innerHTML = icon('x');
  rm.title = 'Remove'; rm.setAttribute('aria-label', `Remove ${it.name}`);
  rm.onclick = () => dropQueued(it);
  el.append(rm);
  el.onkeydown = (e) => {
    const by = { ArrowLeft: -1, ArrowRight: 1 }[e.key];
    if (e.key === 'Delete') dropQueued(it);
    else if (!by || !swapQueued(it, by)) return;
    e.preventDefault();
  };
  wireQueueDrag(el, it);
  return el;
}
function dropQueued(it) {
  const i = attachQueue.indexOf(it);
  if (i < 0) return;
  if (it.thumb) URL.revokeObjectURL(it.thumb);
  attachQueue.splice(i, 1);
  renderQueue();
}
// `it` changes places with its neighbour, before (-1) or after it (1). It is the neighbour that
// is moved in the page: `it` may be under a finger, and one taken out of the page is let go.
function swapQueued(it, by) {
  const i = attachQueue.indexOf(it), other = attachQueue[i + by];
  if (i < 0 || !other) return false;
  attachQueue[i] = other;
  attachQueue[i + by] = it;
  const was = other.tile.offsetLeft;
  if (by < 0) it.tile.after(other.tile); else it.tile.before(other.tile);
  moveOnce(other.tile, [{ transform: `translateX(${was - other.tile.offsetLeft}px)` }, { transform: 'none' }], 160);
  return true;
}
// (By pointer: a webview's own drag and drop is taken by the shell, for files. A finger holds a
// tile for a moment first, as sliding over them scrolls the row.)
const QUEUE_HOLD_MS = 250;
function wireQueueDrag(el, it) {
  let id = null, sx = 0, grab = 0, on = false, hold = 0;
  const take = () => {
    on = true;
    el.classList.add('dragged');
    try { el.setPointerCapture(id); } catch (_) {}
  };
  el.addEventListener('pointerdown', (e) => {
    if (e.button || e.target.closest('.aq-rm') || attachQueue.length < 2) return;
    id = e.pointerId; sx = e.clientX; on = false;
    grab = e.clientX - el.getBoundingClientRect().left;
    if (e.pointerType === 'touch') hold = setTimeout(() => { if (id !== null) { take(); buzz(); } }, QUEUE_HOLD_MS);
  });
  el.addEventListener('pointermove', (e) => {
    if (e.pointerId !== id) return;
    if (!on) {
      if (Math.abs(e.clientX - sx) < 6) return;
      if (e.pointerType === 'touch') { clearTimeout(hold); id = null; return; } // it scrolls
      take();
    }
    // The pointer past the middle of a neighbour: they change places, and the tile stays under it.
    const i = attachQueue.indexOf(it), at = el.offsetLeft + grab + (e.clientX - sx);
    const by = [-1, 1].find((n) => {
      const t = attachQueue[i + n];
      return t && (n < 0) === (at < t.tile.offsetLeft + t.tile.offsetWidth / 2);
    });
    if (by) {
      const was = el.offsetLeft;
      swapQueued(it, by);
      sx += el.offsetLeft - was;
    }
    el.style.transform = `translateX(${e.clientX - sx}px)`;
  });
  const end = (e) => {
    if (e.pointerId !== id) return;
    clearTimeout(hold);
    id = null;
    if (!on) return;
    on = false;
    const from = el.style.transform || 'none';
    el.classList.remove('dragged');
    el.style.transform = '';
    moveOnce(el, [{ transform: from }, { transform: 'none' }], 160);
  };
  el.addEventListener('pointerup', end);
  el.addEventListener('pointercancel', end);
  el.addEventListener('touchmove', (e) => { if (on && e.cancelable) e.preventDefault(); }, { passive: false });
}
// A file the system gave us and will not let us read, now or later: Android's photo picker does
// that with the first picture ever chosen on a phone. Chosen again, it is fine.
const FILE_GONE = 'This file couldn’t be read. Please choose it once more.';
const fileGone = async (f) => f instanceof Blob && f.slice(0, 1).arrayBuffer().then(() => false, () => true);
function enqueueFiles(files) {
  if (editing) return toast('Save or cancel the edit first', 'err');
  for (const f of files) {
    if (f.size > 10 * 1024 * 1024) { toast(`"${f.name}" is over 10 MB`, 'err'); continue; }
    const isImage = (f.type || '').startsWith('image/') || IMG_EXT.test(f.name || '');
    // Snapshot the bytes NOW, while the picker's grant on the underlying file is
    // fresh. A queued File read later (after earlier uploads, or after the activity
    // cycled behind the picker) can throw NotReadableError on Android — the
    // content-provider reference behind the File object does not live forever.
    const bytes = f.arrayBuffer();
    const it = { file: f, bytes, name: f.name || 'image.png', isImage, thumb: isImage ? URL.createObjectURL(f) : null };
    // Said while it can still be chosen again, not after "send". (Sent already: said there.)
    bytes.catch(async () => {
      if (!(await fileGone(f)) || !attachQueue.includes(it)) return;
      if (it.thumb) URL.revokeObjectURL(it.thumb);
      attachQueue.splice(attachQueue.indexOf(it), 1);
      renderQueue();
      toast(FILE_GONE, 'err');
    });
    attachQueue.push(it);
  }
  renderQueue();
  $('#th-input').focus();
}
function clearQueue() {
  for (const it of attachQueue) if (it.thumb) URL.revokeObjectURL(it.thumb);
  attachQueue = [];
  renderQueue();
}
// One attachment over the E2E pipeline, with an optimistic bubble. On failure the file
// is parked as a red Retry/Discard bubble (the File object stays in memory) — used by
// both the queue send and the failed-bubble Retry. Returns 'key_changed' when the 1:1
// send aborted on a key change (the caller stops its loop).
async function sendOneFile(it, cap, rt) {
  const isGroup = cur.kind === 'group';
  const peer = cur.peer, username = cur.username;
  const sentFromKey = draftKey();
  const box = $('#th-thread');
  // A picture is shown as itself while it goes, with its size known: its place is kept.
  const preview = it.isImage && it.file ? URL.createObjectURL(it.file) : null;
  if (preview && !it.px) { const img = new Image(); const got = picLoaded(img); img.src = preview; it.px = await got; }
  const here = () => cur.peer === peer; // (they may have gone elsewhere while it was looked at)
  const optimistic = bubble({ direction: 'outgoing', body: it.name, sent_at: Math.floor(Date.now() / 1000), attachment: true, caption: cap,
    preview: it.px ? preview : null, pic: it.px }, true);
  if (here()) { rise(optimistic); box.appendChild(optimistic); box.scrollTop = box.scrollHeight; }
  try {
    // Prefer the bytes snapshotted at enqueue time; if that read itself failed,
    // fall back to a fresh read of the File (its grant may still be alive).
    const buf = it.bytes
      ? await it.bytes.catch(() => it.file.arrayBuffer())
      : await it.file.arrayBuffer();
    const b64 = toB64(new Uint8Array(buf));
    const sent = await invoke('send_file', {
      username: isGroup ? '' : username,
      groupId: isGroup ? peer : null,
      filename: it.name, dataB64: b64, caption: cap, px: it.px || null, replyTo: rt || null,
    });
    // Our own picture is at hand: it is not fetched from the relay to be shown.
    if (it.px && sent && sent.msg_id) {
      imgCache.set(sent.msg_id, `data:${mimeFor(it.name)};base64,${b64}`);
      picSizes.set(sent.msg_id, it.px);
    }
  } catch (err) {
    optimistic.remove();
    if (!isGroup && say(err) === 'KEY_CHANGED') { openThread(username, peer); return 'key_changed'; }
    noteFailedSend({ kind: 'file', file: it.file, bytes: it.bytes, name: it.name, isImage: it.isImage, px: it.px, caption: cap, replyTo: rt || null }, sentFromKey);
    toast(`Send failed for "${it.name}": ` + say(err), 'err');
  } finally {
    if (preview) setTimeout(() => URL.revokeObjectURL(preview), 5000); // (its bubble is painted over soon)
  }
  return 'done';
}
// Send the queued files sequentially over the existing attachment path; caption on the 1st.
// One bad upload parks itself for Retry and must not eat the files after it.
async function sendQueue(caption) {
  if (cur.keyChanged) { toast('Verify the new key first', 'err'); return; }
  const items = attachQueue.slice(), rt = takeReply(); // (the first is the answer, as it has the text)
  clearQueue();
  const isGroup = cur.kind === 'group';
  const peer = cur.peer;
  for (let i = 0; i < items.length; i++) {
    const cap = i === 0 ? (caption || null) : null;
    if ((await sendOneFile(items[i], cap, i === 0 ? rt : null)) === 'key_changed') return;
  }
  if (cur.peer === peer) await (isGroup ? renderGroupThread(peer) : renderThread(peer));
  loadChats();
}

