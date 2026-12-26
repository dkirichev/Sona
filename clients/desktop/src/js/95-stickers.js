// ═══════════════════════════════════════════════════════════════════════════════
// Stickers: the panel's tab with the user's own, a sticker in a thread, the larger view.
// Making one: 97-stickeredit.js. The pictures live with the app, sealed, on this device;
// here they are data URLs for as long as the session lasts.
// ═══════════════════════════════════════════════════════════════════════════════

Object.assign(ICONS, {
  sticker: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M20.5 13V7a3.5 3.5 0 0 0-3.5-3.5H7A3.5 3.5 0 0 0 3.5 7v10A3.5 3.5 0 0 0 7 20.5h6z"/><path d="M20.5 13H16a3 3 0 0 0-3 3v4.5"/><path d="M8.5 9.5h.01M14.5 9.5h.01M8.8 13c.9.9 1.9 1.3 3 1.2"/></svg>',
  erase: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M8.5 20H20M4.6 15.4l9.8-9.8a2 2 0 0 1 2.8 0l3.2 3.2a2 2 0 0 1 0 2.8L12 20H8.5l-3.9-3.9a.5.5 0 0 1 0-.7z"/><path d="M9.5 10.5l6 6"/></svg>',
  restore: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M9.5 13.5L18.6 4.4a1.7 1.7 0 0 1 2.4 2.4L12 16"/><path d="M10 13.4a3.6 3.6 0 0 0-5.1 2c-.5 1.5-.9 2.7-2.4 3.6 1.5 1.3 6.5 2 8.7-.300a3.6 3.6 0 0 0-1.2-5.300z"/></svg>',
  trace: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M7.2 16.400C4.7 15.3 3 13.4 3 11c0-3.9 4-7 9-7s9 3.1 9 7-4 7-9 7c-.9 0-1.7-.1-2.5-.3" stroke-dasharray="3.2 3"/><circle cx="7.6" cy="17.6" r="2"/><path d="M7.6 19.600c0 1.2-.7 1.9-1.9 2.2"/></svg>',
  undo: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M8 5L4 9l4 4"/><path d="M4 9h10a6 6 0 0 1 0 12h-3"/></svg>',
  redo: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M16 5l4 4-4 4"/><path d="M20 9H10a6 6 0 0 0 0 12h3"/></svg>',
  wand: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M4 20L14.5 9.500M12.5 7.500l4 4"/><path d="M18 3v4M16 5h4M8 3v3M6.5 4.500h3M20 14v3M18.5 15.500h3"/></svg>',
  eye: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12z"/><circle cx="12" cy="12" r="2.8"/></svg>',
  star: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 4v14M6 10l6-6 6 6M5 21h14"/></svg>',
});
$('#cpt-stickers').innerHTML = icon('sticker');

// ── Pictures ────────────────────────────────────────────────────────────────────
const stickerCache = new LruCache({ max: 800, budget: 24 * 1024 * 1024, cost: (v) => v.length }); // id -> data URL
const stickerAsked = new Map(); // id -> the answer being waited for

// Bytes from the shell: an ArrayBuffer, or — over the slower of the two ways a webview has
// of asking it — a plain list of numbers.
const asBytes = (r) => (r instanceof ArrayBuffer ? new Uint8Array(r) : Uint8Array.from(r || []));

// A sticker's picture as a data URL; null if it is not on this device.
function stickerUrl(id) {
  if (stickerAsked.has(id)) return stickerAsked.get(id);
  const asked = invoke('sticker_image', { id }).then((r) => {
    const bytes = asBytes(r);
    if (!bytes.length) return null;
    const url = 'data:image/webp;base64,' + toB64(bytes);
    stickerCache.set(id, url);
    return url;
  }).finally(() => stickerAsked.delete(id));
  stickerAsked.set(id, asked);
  return asked;
}

// Put `st`'s picture into `img`: at once if it is at hand, and drawn with the frame it comes
// in, so that a repaint does not blink.
function fillSticker(img, st, onGone) {
  const url = stickerCache.get(st.id);
  if (url) { img.decoding = 'sync'; img.src = url; return; }
  stickerUrl(st.id).then((got) => (got ? (img.src = got) : onGone && onGone()), () => onGone && onGone());
}

function forgetStickerPictures() { stickerCache.clear(); }

// ── In a thread ─────────────────────────────────────────────────────────────────
// No bubble around it: the picture itself, its longer side this long (a small one is not
// blown up much), with its place kept before it is there.
const STICKER_IN_THREAD = 180;
function stickerSize(st, side) {
  const k = Math.min(2, side / Math.max(st.w, st.h));
  return [Math.max(1, Math.round(st.w * k)), Math.max(1, Math.round(st.h * k))];
}
function stickerInThread(el, m) {
  el.classList.add('is-sticker');
  const b = document.createElement('button');
  b.type = 'button';
  b.className = 'stk';
  b.setAttribute('aria-label', 'Sticker');
  const img = document.createElement('img');
  [img.width, img.height] = stickerSize(m.sticker, STICKER_IN_THREAD);
  img.alt = '';
  img.draggable = false;
  b.appendChild(img);
  b.onclick = (e) => { e.stopPropagation(); if (img.src) openStickerView(m.sticker); };
  fillSticker(img, m.sticker, () => {
    // A chat handed to a linked device brings its stickers' names, not their pictures.
    const gone = document.createElement('span');
    gone.className = 'stk-gone';
    gone.innerHTML = `${icon('sticker')}<span>Sticker<small>not on this device</small></span>`;
    b.replaceWith(gone);
  });
  return b;
}

// ── The larger view ─────────────────────────────────────────────────────────────
async function openStickerView(st) {
  let view = $('#stkview');
  if (!view) {
    view = document.createElement('div');
    view.id = 'stkview';
    view.setAttribute('role', 'dialog');
    view.setAttribute('aria-label', 'Sticker');
    view.innerHTML = '<button class="icon-btn" type="button" id="stkview-x" aria-label="Close">' + icon('x')
      + '</button><img alt="" draggable="false" /><button class="btn" type="button" id="stkview-add"></button>';
    document.body.appendChild(view);
    view.onclick = (e) => { if (e.target.id !== 'stkview-add') closeStickerView(); };
  }
  const img = view.querySelector('img');
  [img.width, img.height] = stickerSize(st, 420);
  img.removeAttribute('src');
  fillSticker(img, st, closeStickerView);
  view.hidden = false;
  const add = view.querySelector('#stkview-add');
  add.style.visibility = 'hidden';
  const mine = (await myStickers()).some((s) => s.id === st.id);
  if (view.hidden) return;
  add.style.visibility = '';
  add.disabled = mine;
  add.innerHTML = mine ? `${icon('check')}In your stickers` : 'Add to my stickers';
  add.onclick = async () => { if (await keepSticker(st)) closeStickerView(); };
  if (!TOUCH_UI) add.focus();
}
const stickerViewOpen = () => !!$('#stkview') && !$('#stkview').hidden;
function closeStickerView() {
  const view = $('#stkview');
  if (!view) return;
  view.hidden = true;
  view.querySelector('img').removeAttribute('src');
}

// ── The user's own ──────────────────────────────────────────────────────────────
async function myStickers() {
  try { return (await invoke('stickers')) || []; } catch (_) { return []; }
}
async function keepSticker(st) {
  try {
    await invoke('sticker_add', { id: st.id });
    toast('Added to your stickers', 'ok');
    if (stickerTabOpen()) stickerPaneShow();
    return true;
  } catch (e) { toast(say(e), 'err'); return false; }
}

const stickerTabOpen = () => cmpPanelOpen() && cmpTab === 'stickers';

// Tiles come into view with their pictures: hundreds are not decoded for the few on screen.
const stickerSight = typeof IntersectionObserver === 'undefined' ? null
  : new IntersectionObserver((seen) => {
    for (const s of seen) {
      if (!s.isIntersecting) continue;
      stickerSight.unobserve(s.target);
      fillSticker(s.target.querySelector('img'), s.target.sticker);
    }
  }, { rootMargin: '200px' });

let stickerPaneSeq = 0;
async function stickerPaneShow() {
  const my = ++stickerPaneSeq;
  const list = await myStickers();
  if (my !== stickerPaneSeq) return;
  const grid = $('#cps-grid');
  $('#cps-empty').hidden = list.length > 0;
  grid.hidden = !list.length;
  const have = new Map([...grid.querySelectorAll('.stk-tile')].map((t) => [t.sticker.id, t]));
  const tiles = list.map((st) => {
    const old = have.get(st.id);
    if (old) return old;
    const t = document.createElement('button');
    t.type = 'button';
    t.className = 'stk-tile';
    t.sticker = st;
    t.setAttribute('aria-label', 'Send this sticker');
    const img = document.createElement('img');
    img.alt = '';
    img.draggable = false;
    t.appendChild(img);
    t.onclick = () => sendStickerMessage(st, takeReply());
    const menu = (x, y) => showCtx(x, y, stickerTileMenu(st));
    t.oncontextmenu = (e) => { e.preventDefault(); e.stopPropagation(); menu(e.clientX, e.clientY); };
    onHold(t, menu);
    if (stickerSight) stickerSight.observe(t); else fillSticker(img, st);
    return t;
  });
  grid.replaceChildren($('#cps-new') || newStickerTile(), ...tiles);
}
function newStickerTile() {
  const b = document.createElement('button');
  b.type = 'button';
  b.id = 'cps-new';
  b.className = 'stk-new';
  b.innerHTML = `${icon('plus')}<span>New sticker</span>`;
  b.onclick = pickStickerPicture;
  return b;
}
$('#cps-first').onclick = pickStickerPicture;

function stickerTileMenu(st) {
  return [
    { label: 'Send', icon: 'send', fn: () => sendStickerMessage(st, takeReply()) },
    {
      label: 'Move to front', icon: 'star',
      fn: async () => {
        try { await invoke('sticker_front', { id: st.id }); } catch (e) { toast(say(e), 'err'); }
        stickerPaneShow();
        $('#cps-grid').scrollTop = 0;
      },
    },
    {
      label: 'Delete', icon: 'trash', danger: true,
      fn: async () => {
        if (!(await confirmModal('Delete this sticker?', 'It leaves your stickers on this device. Chats that show it keep it.', 'Delete'))) return;
        try { await invoke('sticker_delete', { id: st.id }); } catch (e) { toast(say(e), 'err'); }
        stickerPaneShow();
      },
    },
  ];
}

// A message's menu: what a sticker adds to it, and what a picture does.
function stickerMsgItems(m) {
  if (m.sticker) return [{ label: 'Add to my stickers', icon: 'sticker', fn: () => keepSticker(m.sticker) }];
  if (!m.attachment || !IMG_EXT.test(m.body || '')) return [];
  const { peer } = cur;
  return [{
    label: 'Make a sticker', icon: 'sticker',
    fn: () => openStickerMaker(imgCache.get(m.msg_id) || invoke('fetch_attachment', { peer, msgId: m.msg_id })
      .then((b64) => `data:${mimeFor(m.body)};base64,${b64}`)),
  }];
}

// ── Choosing a picture ──────────────────────────────────────────────────────────
// (Kept: a file input nothing refers to can be collected while its dialog is open.)
let stickerFile = null;
function pickStickerPicture() {
  if (!stickerFile) {
    stickerFile = document.createElement('input');
    stickerFile.type = 'file';
    stickerFile.accept = 'image/*';
    stickerFile.onchange = () => {
      const f = stickerFile.files && stickerFile.files[0];
      stickerFile.value = '';
      if (f) openStickerMaker(f);
    };
  }
  stickerFile.click();
}

// A picture was pasted, or dropped on the panel (`at`: where, if that is known), while the
// stickers are open: it is to become one. False: it is not for us — several at once are
// attachments.
const isPicture = (f) => /^image\//.test(f.type || '') || IMG_EXT.test(f.name || '');
function stickerTakes(files, at) {
  if (!stickerTabOpen() || stickerMakerOpen() || files.length !== 1 || !isPicture(files[0])) return false;
  if (at) {
    const r = $('#cmp-panel').getBoundingClientRect();
    if (at.y < r.top || at.x < r.left || at.x > r.right) return false;
  }
  openStickerMaker(files[0]);
  return true;
}

// ── Sending ─────────────────────────────────────────────────────────────────────
function takeReply() {
  const rt = replyTo;
  clearReply();
  return rt;
}
// As a text is sent (32-sending.js): shown at once, recorded by the app, on its way from
// then on.
async function sendStickerMessage(st, rt) {
  const { kind, peer, username } = cur;
  if (!peer || cur.keyChanged || cur.left) return;
  const isGroup = kind === 'group';
  const from = draftKey(); // it belongs to this chat, wherever the user is when it fails
  const box = $('#th-thread');
  const shown = bubble({ direction: 'outgoing', body: 'Sticker', sticker: st, sent_at: Math.floor(Date.now() / 1000) }, true);
  rise(shown);
  box.appendChild(shown);
  box.scrollTop = box.scrollHeight;
  notePendingSend(from, shown);
  const repaint = async () => { if (cur.peer === peer) await (isGroup ? renderGroupThread(peer) : renderThread(peer)); };
  try {
    await invoke('send_sticker', { username: isGroup ? '' : username, groupId: isGroup ? peer : null, id: st.id, replyTo: rt || null });
    dropPendingSend(from, shown, true);
    await repaint();
    shown.remove();
    loadChats();
  } catch (err) {
    dropPendingSend(from, shown);
    if (say(err) === 'KEY_CHANGED') return openThread(username, peer);
    noteFailedSend({ kind: 'sticker', sticker: st, replyTo: rt || null }, from);
    await repaint();
    toast('Not sent: ' + say(err), 'err');
  }
}
