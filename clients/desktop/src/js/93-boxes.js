// ═══════════════════════════════════════════════════════════════════════════════
// A camera or a screen nobody here watches yet is a box in the call's grid, in a 1:1 call as
// in a group: whose it is in its corner, a very blurry preview, "Watch" in the middle. A click
// anywhere on it watches it and lets go of the one before (94-watch.js); a right-click or a
// long press has its menu.
//
// The preview is all that is sent for somebody who has not asked: 64 numbers every other
// second, the lowest frequencies of the picture (client-core's media/preview.rs). There is
// nothing sharper in it that this page could be made to show. An older version sends none: its
// box has the person's colour and a sign of what it is.
//
// A group's boxes are tiles among the people (92-people.js); a 1:1 call's are the stage's own
// tiles (86-callstage.js), which this file lays out while nothing is watched.
// ═══════════════════════════════════════════════════════════════════════════════

// ── The preview ──────────────────────────────────────────────────────────────────────
const previews = new Map(); // stream key → { aspect, coef }
const PREVIEW_LONG = 64, PREVIEW_SHORT = 40; // drawn this small, and smoothed up by the page
const PREVIEW_STEPS = 12, PREVIEW_STEP_MS = 55; // from one to the next

// The shell's `preview`, and each one `call_status` lists.
function previewSaid(key, p) {
  if (!key || typeof p.data !== 'string') return;
  let bytes;
  try { bytes = Uint8Array.from(atob(p.data), (c) => c.charCodeAt(0)); } catch { return; }
  if (bytes.length !== 64) return;
  const coef = Float32Array.from(bytes, (b, i) => {
    const mean = i === 0 ? 1 : i === 40 || i === 52 ? 2 : 3;
    return (b - 128) / 127 / mean;
  });
  previews.set(key, { aspect: clampN(Number(p.aspect) || 16 / 9, 0.2, 5), coef });
  const v = veilOf(key);
  if (v) showPreview(v);
}

const cosines = (n, most) => Array.from({ length: most }, (_, u) => (
  Float32Array.from({ length: n }, (_, x) => Math.cos((Math.PI * u * (x + 0.5)) / n))));
const COS_LONG = cosines(PREVIEW_LONG, 8), COS_SHORT = cosines(PREVIEW_SHORT, 8);

// One plane out of its `cu`×`cv` numbers at `at`.
function previewPlane(coef, at, cu, cv, w, h, tall) {
  const [across, down] = tall ? [COS_SHORT, COS_LONG] : [COS_LONG, COS_SHORT];
  const out = new Float32Array(w * h), row = new Float32Array(w);
  for (let v = 0; v < cv; v++) {
    row.fill(0);
    for (let u = 0; u < cu; u++) {
      const c = coef[at + v * cu + u];
      if (c) for (let x = 0; x < w; x++) row[x] += c * across[u][x];
    }
    for (let y = 0; y < h; y++) for (let x = 0; x < w; x++) out[y * w + x] += row[x] * down[v][y];
  }
  return out;
}

function drawPreview(v) {
  if (typeof ImageData !== 'function' || !v.now) return;
  const { tall } = v;
  const [w, h] = tall ? [PREVIEW_SHORT, PREVIEW_LONG] : [PREVIEW_LONG, PREVIEW_SHORT];
  const [lu, lv, cu, cv] = tall ? [5, 8, 3, 4] : [8, 5, 4, 3];
  const Y = previewPlane(v.now, 0, lu, lv, w, h, tall);
  const U = previewPlane(v.now, 40, cu, cv, w, h, tall), V = previewPlane(v.now, 52, cu, cv, w, h, tall);
  const px = new Uint8ClampedArray(w * h * 4);
  for (let i = 0, o = 0; i < Y.length; i++, o += 4) {
    // (As 79 paints a picture, a little darker: the button and the name lie on it.)
    const y = 1.1643 * (Y[i] - 0.0625) * 0.86, r = V[i], b = U[i];
    px[o] = 255 * (y + 1.5958 * r);
    px[o + 1] = 255 * (y - 0.39173 * b - 0.8129 * r);
    px[o + 2] = 255 * (y + 2.017 * b);
    px[o + 3] = 255;
  }
  if (v.canvas.width !== w || v.canvas.height !== h) { v.canvas.width = w; v.canvas.height = h; }
  v.canvas.getContext('2d').putImageData(new ImageData(px, w, h), 0, 0);
}

// The newest one there is, by a soft step from the one on screen.
function showPreview(v) {
  const p = previews.get(v.key);
  v.el.classList.toggle('has-pic', !!p);
  if (!p) return;
  const tall = p.aspect < 1;
  clearTimeout(v.timer);
  const still = !v.now || v.tall !== tall || !v.el.isConnected || document.visibilityState === 'hidden'
    || window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  if (still) {
    v.tall = tall;
    v.now = p.coef;
    drawPreview(v);
    return;
  }
  const from = v.now;
  let n = 0;
  const step = () => {
    const part = ++n / PREVIEW_STEPS;
    v.now = n >= PREVIEW_STEPS ? p.coef : from.map((c, i) => c + (p.coef[i] - c) * part);
    drawPreview(v);
    if (n < PREVIEW_STEPS) v.timer = setTimeout(step, PREVIEW_STEP_MS);
  };
  step();
}

// ── What lies on a box ───────────────────────────────────────────────────────────────
// One for each tile that can be a box: the preview (or the sign), and "Watch". Shown by the
// tile's classes (boxes.css). The tile itself is what is pressed.
function makeVeil(el) {
  const veil = document.createElement('span');
  veil.className = 'veil';
  veil.setAttribute('aria-hidden', 'true');
  veil.innerHTML = '<canvas class="veil-pic" width="64" height="40"></canvas><span class="veil-none"></span>'
    + `<span class="veil-go">${icon('eye')}<span>Watch</span></span>`;
  el.prepend(veil);
  return { el: veil, canvas: $('canvas', veil), none: $('.veil-none', veil), key: null, now: null, tall: false, timer: 0 };
}
const kindOfKey = (key) => key.slice(key.lastIndexOf(':') + 1);

// The stream it stands for; null: none, and nothing of the last one stays in it.
function veilFor(v, key) {
  if (v.key === key) return;
  v.key = key;
  clearTimeout(v.timer);
  v.now = null;
  if (!key) { v.el.classList.remove('has-pic'); v.canvas.width = 1; return; }
  v.none.innerHTML = icon(SHOWN[kindOfKey(key)].icon);
  showPreview(v);
}
function veilOf(key) {
  const t = vtiles.get(key);
  if (t && t.veil && t.veil.key === key) return t.veil;
  for (const p of folk.tiles.values()) if (p.veil && p.veil.key === key) return p.veil;
  return null;
}
// Where a stream is on this page: its tile on the stage, or its box.
function streamEl(key) {
  const t = vtiles.get(key);
  if (t && !t.el.hidden) return t.el;
  for (const p of folk.tiles.values()) if (p.veil && p.veil.key === key && !p.el.hidden) return p.el;
  return null;
}

// ── The other person's, in a 1:1 call ────────────────────────────────────────────────
const PEER_KEYS = STREAM_KINDS.map((k) => `peer:${k}`);
for (const key of PEER_KEYS) dressWatched(vtiles.get(key));
// Theirs, on, and not watched.
function unwatched(key) {
  const t = vtiles.get(key);
  return !!t && t.owner === 'peer' && !!t.track && t.live && watch.key !== key;
}
const peerOn = (kind) => (kind === 'camera' ? callUi.peerCam : callUi.peerScr);

// Their tiles as the call has it: one that is on has a tile, watched or not.
function peerTiles() {
  let changed = false;
  for (const key of PEER_KEYS) {
    const t = vtiles.get(key);
    const on = !callUi.group && callUi.mode === 'connected' && !callUi.away && peerOn(t.kind);
    if (!on && !callUi.reconnecting) { previews.delete(key); watch.told.delete(key); }
    if (setTileLive(t, on)) changed = true;
    paintPeerTile(t);
  }
  return changed;
}

function paintPeerTile(t) {
  const ask = unwatched(t.key), bare = t.live && !t.pic;
  veilFor(t.veil, ask || bare ? t.key : null);
  t.el.classList.toggle('vt-ask', ask);
  t.el.classList.toggle('vt-nopic', bare && !ask);
  t.awayNote.hidden = ask || !bare;
  if (bare && !ask) setText(t.awayNote.lastElementChild, `starting ${callWho() || 'their'}'s ${t.kind}…`);
  if (callUi.username) t.el.style.setProperty('--av-h', hue(callUi.username));
}

// From setWatch: what is not watched any more leaves the page, picture and room; what is now
// begins with nothing.
function peerWatchChanged() {
  for (const key of PEER_KEYS) {
    const t = vtiles.get(key);
    if (!t.pic && watch.key !== key) { paintPeerTile(t); continue; }
    t.pic = false;
    if (yuvTiles[t.track]) yuvTiles[t.track].clear();
    forgetRoom(t.track);
    if (watch.key === key) trackCameOn(t.track);
    paintPeerTile(t);
  }
}
// A frame of the one that is watched was painted (86).
function peerPicture(t) {
  if (t.pic) return;
  t.pic = true;
  paintPeerTile(t);
  refitStage(); // its own shape, where the preview had another
}

// The shell's `peer_track`.
function peerTrack(kind, on) {
  const key = `peer:${kind}`;
  if (!on && watch.key === key) vtiles.get(key).pic = false;
  if (peerTiles()) updateVideoStage();
  // Not on screen where they would see its box: once, a line, with the way to it.
  if (!on || !callUi.collapsed || callUi.away || watch.key === key || watch.told.has(key)) return;
  watch.told.set(key, 1);
  const who = callWho();
  watchLine(key, kind === 'camera' ? `${who} turned their camera on` : `${who} is sharing a screen`);
}

// The channel says a track of theirs has ended. It says so too when we stop watching one, so
// it is asked for; the event (or this answer) takes the box away.
async function peerTracksNow() {
  try {
    const { active } = await invoke('call_status') || {};
    if (!active || callUi.group || callUi.mode !== 'connected') return;
    peerFromStatus(active);
  } catch { /* the event will do */ }
}
// `call_status` of a 1:1 call: what of theirs is on, what is watched, the previews there are.
function peerFromStatus(active) {
  callUi.peerCam = !!active.peer_camera;
  callUi.peerScr = !!active.peer_screen;
  for (const p of Array.isArray(active.previews) ? active.previews : []) previewSaid(`peer:${p.stream}`, p);
  for (const kind of STREAM_KINDS) peerSees(kind, Array.isArray(active.watched) && active.watched.includes(kind));
  peerTiles();
  if (!watch.waiting) setWatch(watchKeyOf(active.watching && { stream: active.watching.stream || active.watching }));
  layoutStage(false);
  setCallButtons();
}
// Whether they watch ours: the eye on our own tile. (An older version does not say.)
function peerSees(kind, on) {
  const el = reachEls[kind];
  el.classList.toggle('vt-eye', on);
  if (callUi.group) return;
  el.hidden = !on;
  if (on) [el.children[0].children[0], el.children[0].children[1]].forEach((e) => setText(e, `${callWho()} is watching`));
  if (on) setText(el.children[0].lastChild.lastChild, 'watching');
  for (const e of [el.children[1], el.children[2]]) e.hidden = true;
}

// ── A 1:1 call's grid ────────────────────────────────────────────────────────────────
// While nothing has the stage and something of theirs could: their boxes, side by side or one
// over the other, with their picture beside a screen when their camera is off.
const BOX_SHAPE = { min: 4 / 3, wideMin: 16 / 9, max: 16 / 9, maxW: 760, maxH: 430 };
const ONE_BOX = { ...BOX_SHAPE, maxW: 960, maxH: 540 };
const boxed = (live) => live.filter((k) => unwatched(k) || k === 'peer:avatar')
  .sort((a, b) => (a === 'peer:screen') - (b === 'peer:screen')); // they, then what they share
function layoutBoxes(keys, area, boxes) {
  const gap = area.w < 500 ? PT_GAP : PT_GAP + 4;
  const fit = packPeople(keys.length, area.w, area.h, keys.length > 1 ? BOX_SHAPE : ONE_BOX, gap);
  if (!fit) return;
  rowsOf(keys.length, fit, area, gap).forEach((b, i) => boxes.set(keys[i], b));
}

// ── Menus ────────────────────────────────────────────────────────────────────────────
function peerWatchItems() {
  return PEER_KEYS.filter((k) => vtiles.get(k).live).map((key) => watchItem(key));
}
async function peerBoxMenu(key) {
  const [title, ...voice] = await voiceMenuItems() || [];
  if (!title) return null;
  return [{ ...title, label: `${callWho()}'s ${kindOfKey(key)}` }, ...peerWatchItems(), { kind: 'sep' }, ...voice];
}
