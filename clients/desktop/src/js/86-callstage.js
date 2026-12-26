// ═══════════════════════════════════════════════════════════════════════════════
// The call stage: every live stream is a tile — the other person's screen and camera, and
// what we send. One tile is focused and has the stage; the others ride in a strip of
// thumbnails, and picking one swaps it in (the Discord model). Both ends of a call may
// share at once, so up to four streams can be up together.
//
// This file decides which tiles exist, where each one goes, which one has the stage and
// how much room each tells the backend it has. 79 paints them, 83 owns their menus and
// fullscreen, 88 turns clicks into picks.
// ═══════════════════════════════════════════════════════════════════════════════

// Streams are keyed by who sends them and what they are, not by the numbers the media
// channel uses: a group call will add owners, and a key that names the person keeps that
// from becoming a new set of special cases. `track` is the channel's id for the stream.
const STAGE_STREAMS = [
  { key: 'peer:screen', owner: 'peer', kind: 'screen', track: 2 },
  { key: 'peer:camera', owner: 'peer', kind: 'camera', track: 1 },
  { key: 'self:screen', owner: 'self', kind: 'screen', track: 102 },
  { key: 'self:camera', owner: 'self', kind: 'camera', track: 101 },
];

// What has the stage when the user has not chosen. Their screen, then their camera, then
// their avatar card, and only then anything of ours.
//
// The avatar is a tile only while we send video and their camera is off, or beside the box of
// their screen. The call is about the other person, so the card with their face stays where it always was and our own share
// sits beside it as a thumbnail — the old self-view, in the new model. Putting our own
// screen on the stage by default instead would fill the window with a picture of the
// window (the share shows the call, which shows the share…), and repaint a large preview
// of something we are looking at directly anyway. One click on the thumbnail still puts
// it on the stage for anyone who wants to check what they are sending; the avatar then
// becomes a thumbnail itself, so the way back is one click too.
const FOCUS_ORDER = ['peer:screen', 'peer:camera', 'peer:avatar', 'self:screen', 'self:camera'];
// Of theirs only what is watched; the rest are boxes (93-boxes.js).
const peerFocusOrder = () => (watch.key ? [watch.key, ...FOCUS_ORDER.filter((k) => k !== watch.key)] : FOCUS_ORDER);
// A group call has its own order — the one stream that is watched, then the group's card,
// then ours (89-groupstage.js) — and the same rules otherwise.
const focusOrder = () => (callUi.group ? groupFocusOrder() : peerFocusOrder());

// The card that stands for whoever we are talking to: the person in a 1:1 call, the group
// in a group call. A tile only while we send video and they send none; on the stage it is
// the avatar card underneath, not a box of its own.
const GROUP_CARD = 'group:card';
const isCardKey = (key) => key === 'peer:avatar' || key === GROUP_CARD;

const vtiles = new Map(); // key → tile
// The floating self-view these tiles replaced kept the corner it was dragged to; nothing
// reads that any more.
localStorage.removeItem('sona-pip-corner');
const vtileOf = {}; // channel track id → tile

// The user's own choice of what has the stage. It sticks until that stream ends — a new
// stream starting, theirs included, never takes the stage away from it — and then the
// default order applies again. `key` is what has the stage now, whoever decided.
const stageFocus = { pick: null, key: null };

// A reconnect takes the other person's tiles down (the backend announces their tracks off
// when the leg drops, so no frozen picture sits there meanwhile) — which ends the stream
// the user had picked or expanded, and on resume the default order would apply and
// fullscreen would be gone. So the choice is remembered across the drop and given back
// when that same stream returns. Forgotten on hang-up, when the user chooses something
// else meanwhile, or when the stream has not come back within the window: the backend's
// resume window (two minutes from the drop) and a little more for the stream to restart.
const RESUME_MS = 130000;
let stageResume = null; // { pick, full, at } while a reconnect is pending
let stageLost = null; // the last pick a stream's end took away: { pick, full, at }

// The call's media leg dropped and the backend is resuming it (80-calls.js, 'reconnecting').
// Which of the two announcements comes first is not fixed, so a pick lost a moment ago to
// the tracks going off counts as the one to keep.
function stageReconnecting() {
  const now = Date.now();
  if (stageResume && now - stageResume.at < RESUME_MS) return; // the same drop, told again
  const was = stageFocus.pick ? { pick: stageFocus.pick, full: volState.fullscreen }
    : stageLost && now - stageLost.at < 5000 ? stageLost : null;
  stageResume = was ? { pick: was.pick, full: was.full, at: now } : null;
}

// The tiles are built once, here, and never replaced: a WebGL context survives its canvas
// being moved (the stage goes into the corner bubble and back) but not the canvas itself
// being swapped for a new one, so each stream keeps one canvas for the life of the page.
function buildTile(spec) {
  const el = document.createElement('div');
  el.className = `vt vt-${spec.kind}`;
  el.dataset.key = spec.key;
  el.hidden = true;
  el.tabIndex = 0;
  el.setAttribute('role', 'button');
  const stream = spec.kind !== 'avatar';
  el.innerHTML =
    (stream ? '<canvas class="vt-pic"></canvas>' : '<span class="avatar"></span>') +
    (spec.owner === 'self'
      ? `<span class="vt-note"><span class="spinner-sm"></span>starting ${spec.kind === 'screen' ? 'share' : 'camera'}…</span>`
      : '') +
    `<span class="vt-tag">${spec.kind === 'screen' ? '<span class="vt-live">Live</span>' : ''}`
    + `${spec.kind === 'camera' && spec.owner === 'peer' ? `<span class="vt-what">${icon('cam')}</span>` : ''}<span class="vt-name"></span>` +
    (spec.owner === 'peer' ? `<span class="vt-micoff" aria-hidden="true">${icon('micoff')}</span>` : '') + '</span>' +
    // Said on whatever has the stage (92-callmute.js).
    (stream ? `<span class="muted-note vt-muted"><span>${icon('micoff')}</span><span class="mn-name"></span> <span>is muted</span></span>` : '') +
    '<span class="vt-ctls">' +
    `<button class="cv-ctl vt-menu" type="button" aria-haspopup="menu" aria-expanded="false">${icon('dots')}</button>` +
    (stream ? `<button class="cv-ctl vt-full" type="button">${icon('full')}</button>` : '') +
    '</span>';
  $('#call-video').appendChild(el);
  const t = {
    ...spec, el, live: false, geo: '', role: '', anim: null, laid: 0,
    canvas: $('canvas', el), note: $('.vt-note', el), name: $('.vt-name', el),
    menu: $('.vt-menu', el), full: $('.vt-full', el), avatar: $('.avatar', el),
  };
  vtiles.set(spec.key, t);
  if (spec.track) vtileOf[spec.track] = t;
}
STAGE_STREAMS.forEach(buildTile);
buildTile({ key: 'peer:avatar', owner: 'peer', kind: 'avatar', track: 0 });

// The canvas and painter behind a track. Painters are made on first use, so a session
// without video never creates a WebGL context.
function tileFor(track) {
  const tile = vtileOf[track];
  if (!yuvTiles[track]) yuvTiles[track] = new YuvCanvas(tile.canvas);
  return { el: tile.el, painter: yuvTiles[track], tile };
}

function tileLive(key) {
  if (key === 'peer:avatar') {
    if (callUi.group || vtiles.get('peer:camera').live || (watch.key && tileLive(watch.key))) return false;
    return ['peer:screen', 'self:screen', 'self:camera'].some((k) => vtiles.get(k).live);
  }
  if (key === GROUP_CARD) return groupCardLive();
  const t = vtiles.get(key);
  return !!t && t.live;
}

// A stream somebody else sends us — never ours, never a card.
function isRemoteStream(key) {
  const t = vtiles.get(key);
  return !!t && !!t.track && t.owner !== 'self';
}

// A tile comes up or goes down. Going down drops its picture with it: a hidden canvas
// keeps its last frame, which is somebody's screen in GPU memory and, worse, what the
// next share would show for a moment under its "starting" note.
function setTileLive(t, on) {
  if (t.live === on) return false;
  t.live = on;
  if (!on && yuvTiles[t.track]) yuvTiles[t.track].clear();
  if (on && t.note) t.note.hidden = false; // ours: the spinner until the first preview frame
  if (on && t.owner === 'self') watchSelfStart(t);
  // The stream the user had chosen is back after a reconnect: so is their choice.
  if (on && stageResume) {
    if (Date.now() - stageResume.at > RESUME_MS) stageResume = null;
    else if (stageResume.pick === t.key && (t.owner !== 'peer' || watch.key === t.key)) {
      stageFocus.pick = t.key;
      if (stageResume.full === t.key && !callUi.collapsed) volState.fullscreen = t.key;
      stageResume = null;
    }
  }
  return true;
}

// Something of ours that never produced a frame is not being sent, whatever the button
// says. Android's screen-share consent can be declined, and the camera permission refused
// or the camera never opened, without the backend hearing of it — and then the button
// stayed lit over a tile reading "starting…" for the rest of the call. Long enough for any
// camera to warm up, and never while the app is in the background (an Android WebView may
// not be handed its frames there) or the call is reconnecting (capture pauses with it).
// Turning a share off is the safe direction to be wrong in.
const SELF_START_MS = 20000;
const TINY_TILE_W = 96; // CSS px: below this a thumbnail's tag carries the name alone
const STRAIT_TILE_W = 340; // below this the stage's buttons stand under each other
const SLIM_TILE_W = 172; // …and below this our own says who watches with an eye and their names
function watchSelfStart(t) {
  clearTimeout(t.startTimer);
  t.startTimer = setTimeout(() => {
    if (!t.live || !t.note || t.note.hidden || callUi.mode !== 'connected') return;
    if (callUi.reconnecting || document.visibilityState !== 'visible') { watchSelfStart(t); return; }
    if (t.kind === 'screen' && callUi.screenOn) {
      setScreenShare(false);
      toast('Screen share did not start — nothing was captured', 'err');
    } else if (t.kind === 'camera' && callUi.cameraOn) {
      $('#call-cam').click();
      toast('Camera did not start', 'err');
    }
  }, SELF_START_MS);
}
// The wait is counted from when the page could last see a frame, not from the tap. Android
// puts its consent dialog (and the camera permission prompt) over the page, which hides
// it; a timer left running from the tap, or re-armed from whenever it happened to fire
// while hidden, could come due a moment after the user said yes — the page visible again,
// capture a second old, no frame through yet — and it turned off a share that had just
// started (consent given 19.8 s after the tap: stopped 0.9 s into the capture).
document.addEventListener('visibilitychange', () => {
  if (document.visibilityState !== 'visible') return;
  for (const t of vtiles.values()) {
    if (t.owner === 'self' && t.live && t.note && !t.note.hidden) watchSelfStart(t);
  }
});

// ── Geometry ─────────────────────────────────────────────────────────────────────────
// Every box here depends on the room and on the picture's aspect ratio, never on its
// resolution: the sender changes the resolution with the content and the backend with what
// the page keeps up with, and a tile sized by it jumped every time either did.

// Outside fullscreen the focused share is no wider than this many CSS pixels — the size a
// share always had on screen while frames were capped at 1280 (a canvas is shown at its
// bitmap's size), now whatever the stream's width. Why a cap at all: how much the page
// pays to show a picture follows how large the picture is on screen, not how many pixels
// it carries, and the one page we could measure (local rig, WebKitGTK compositing in
// software) painted 20 of 20 frames at 1280@20 into a 1280×720 tile but 12 of 20 into a
// stage-sized 2160×1215 one. The normal call layout does not take on a cost that was
// never paid before on an assumption; fullscreen, which always filled the screen, still
// does. Remove the cap once a stage-sized tile is measured on a GPU-composited page (the
// installed app on real hardware) losing no frames against a 1280×720 one.
const SHARE_TILE_MAX_W = 1280;
// A camera on the stage gets a fixed cap of its own rather than its bitmap's size (which
// is what it used to get). A webcam picture blown up to fill a large stage is not what
// anyone asked for, but sizing the box by the frame would make it jump whenever the
// backend changed the frame's size — which it now does with the room the tile reports.
const CAMERA_TILE_MAX_W = 960;
// The room reported for a stream that is on but has no tile on screen (the corner bubble
// shows one stream): small, and never zero, so it keeps coming — slowly — and the
// liveness checks that watch for frames keep working.
const PARKED_ROOM = [160, 90];
// Thumbnails hug their picture's aspect within these bounds; the picture is letterboxed
// inside past them, so one ultrawide window does not make a strip-wide thumbnail.
const THUMB_ASPECT = [3 / 4, 16 / 9];
const STRIP_GAP = 10;
// How tall the thumbnails are: in a row of their own, and over the edge of the picture.
const stripHeight = (h) => clampN(Math.round(h * 0.17), 72, 128);
const overHeight = (side) => clampN(Math.round(side * 0.22), 56, 150);
const SWAP_MS = 190;
const WATCH_MS = 300; // a box to the stage, and back: a longer way
// In a call's own window the control bar floats over the bottom of the picture; the
// thumbnails sit above the band it takes (its height and its gap to the edge).
const CALLWIN_BAR_ROOM = 84;
const CALLWIN_BAR_ROOM_SHORT = 60; // under 420 px of height (callwin.css)
const FULL_BAR_ROOM = 100; // the main window's bar over a group call's fullscreen (people.css)

const clampN = (v, lo, hi) => Math.max(lo, Math.min(hi, v));

function aspectOf(t) {
  if (t.veil && t.veil.key) return previews.has(t.key) ? previews.get(t.key).aspect : 16 / 9; // (no picture yet)
  const c = t.blank ? null : t.canvas; // (a member's stream before its first picture: 89)
  return c && c.width >= 16 && c.height >= 16 ? c.width / c.height : 16 / 9;
}

// The largest box of aspect `a` inside the given room, centred in it.
function fitBox(a, x, y, w, h) {
  const fw = Math.max(0, Math.min(w, h * a));
  const fh = fw / a;
  return { x: Math.round(x + (w - fw) / 2), y: Math.round(y + (h - fh) / 2), w: Math.floor(fw), h: Math.floor(fh) };
}

// A row of thumbnails `th` tall, shrunk as a whole when it would not fit `maxW`.
function thumbRow(keys, th, maxW) {
  const as = keys.map((k) => clampN(aspectOf(vtiles.get(k)), THUMB_ASPECT[0], THUMB_ASPECT[1]));
  const gaps = STRIP_GAP * (keys.length - 1);
  const want = as.reduce((s, a) => s + a * th, 0);
  if (want + gaps > maxW && want > 0) th = Math.max(40, Math.floor((th * (maxW - gaps)) / want));
  const ws = as.map((a) => Math.round(a * th));
  return { th, ws, total: ws.reduce((s, w) => s + w, 0) + gaps };
}

// The room each track's tile has, in CSS pixels, as last laid out — `null` for a stream
// with no tile on screen (parked). Kept in CSS pixels and turned into device pixels only
// when said: the device pixel ratio changes on its own (the window dragged to a monitor
// with another scale, browser zoom) without moving a single CSS box, and a room cached in
// device pixels would go on understating the tile — and the stream with it.
const tileRooms = {};
// Whether each track's tile is a thumbnail — in the strip, parked with no tile, or the
// stream in the corner bubble — as last computed. Said in so many words to the backend,
// which sends a thumbnail small and at most ten frames a second; anything not said to be
// one is sent at full rate however small its tile (the share being watched in a narrow
// window is small too, and must not be throttled for it).
const tileThumbs = {};

// The room a tile has, in device pixels at the current ratio: what the backend sizes the
// frames it sends us by (see call_frame_ack / call_tile_room). Parked is 160×90 device
// pixels, whatever the ratio.
function tileRoom(track) {
  const r = tileRooms[track];
  return r ? cssRoom(r[0], r[1]) : PARKED_ROOM;
}

// ── Reporting the room ───────────────────────────────────────────────────────────────
// A thumbnail tells the backend it is small, and gets a small, slow stream instead of a
// full-size one — which is what keeps the focused share at full frame rate when four
// streams are up. Sent whenever a box changes, at most once per track per frame, always
// the final box (computed, never measured mid-swap). A backend without the command just
// refuses; the acknowledgements carry the same number anyway.
const roomSent = {};
const roomDue = new Map();
let roomFrame = 0;
function setRoom(track, css, thumb) {
  tileRooms[track] = css;
  tileThumbs[track] = thumb;
  // The call is shown in its own window: that page says the rooms, and this one says them
  // all again when the call comes back (resayRooms, after the channel is bound here).
  if (callUi.away) { delete roomSent[track]; roomDue.delete(track); return; }
  const room = tileRoom(track);
  const said = `${room[0]}x${room[1]}${thumb ? ' thumb' : ''}`;
  if (roomSent[track] === said) { roomDue.delete(track); return; }
  roomDue.set(track, { room, thumb, said });
  if (groupHidden()) flushRooms(); // no animation frame comes (see groupHidden)
  else if (!roomFrame) roomFrame = requestAnimationFrame(flushRooms);
}
// A group call whose window is hidden (minimised, the app in the background): no animation
// frame runs until it is shown again, yet what is watched keeps its full stream and
// its sound meanwhile (90's groupUnwatched) — so the stage is laid out, and the shell told,
// at once. A 1:1 call waits for the frame, as it always has.
const groupHidden = () => callUi.group && typeof groupUnwatched === 'function' && groupUnwatched();
function flushRooms() {
  roomFrame = 0;
  for (const [track, { room: [tileW, tileH], thumb, said }] of roomDue) {
    roomSent[track] = said;
    invoke('call_tile_room', { track, tileW, tileH, thumb }).catch(() => {});
  }
  roomDue.clear();
}
// A freshly bound channel starts the backend over — it forgets every room and every
// thumbnail, as after a reload — so say them all again now instead of leaving the strip at
// full size and full rate until something happens to move.
function resayRooms() {
  for (const k of Object.keys(roomSent)) delete roomSent[k];
  for (const k of Object.keys(tileRooms)) setRoom(Number(k), tileRooms[k], tileThumbs[k] === true);
}
function cssRoom(w, h) {
  const dpr = window.devicePixelRatio || 1;
  return [Math.max(1, Math.round(w * dpr)), Math.max(1, Math.round(h * dpr))];
}
// A change of scale moves no CSS box, so neither the layout nor the ResizeObserver hears of
// it: listen for it, and say every room again at the new ratio.
(function watchScale() {
  if (typeof window.matchMedia !== 'function') return;
  const mq = window.matchMedia(`(resolution: ${window.devicePixelRatio || 1}dppx)`);
  if (typeof mq.addEventListener !== 'function') return;
  mq.addEventListener('change', () => { resayRooms(); watchScale(); }, { once: true });
})();

// Layout wanted from the frame path runs on the next animation frame, never inside the
// channel's message handler (see onMediaFrame); several asks in one frame are one layout.
let stageDue = 0;
let stageAnimate = false;
function stageSoon(animate) {
  // Hidden, there is no next frame: what is watched now would stay a thumbnail.
  if (groupHidden()) { layoutStage(false); return; }
  stageAnimate = stageAnimate || animate;
  if (stageDue) return;
  stageDue = requestAnimationFrame(() => {
    const a = stageAnimate;
    stageDue = 0;
    stageAnimate = false;
    layoutStage(a);
  });
}

// ── Layout ───────────────────────────────────────────────────────────────────────────
// Five arrangements, one tile model:
//   strip   — a desktop window: focused tile above, thumbnails in a row below it;
//   compact — a phone-width window, and fullscreen: the focused tile has all the room and
//             small thumbnails sit over its bottom-right edge, like the self-view always did;
//   window  — the call in a window of its own (91-callwin.js): the focused tile edge to
//             edge, thumbnails over its bottom-right edge above the control bar;
//   bubble  — collapsed into the corner: one stream of the other person's, nothing of ours;
// and no tiles at all, where the avatar card is the whole stage as before.
function stageMode() {
  if (callUi.collapsed) return 'bubble';
  // A call's own window is the stage already: its fullscreen is the window's (the system's),
  // with the same layout, header and controls.
  if (CALL_WINDOW) return 'window';
  if (volState.fullscreen) return 'full';
  // A group call on a phone held sideways too: a strip there leaves the stage a third of
  // a short screen.
  if (callUi.group && window.matchMedia('(max-height: 500px)').matches) return 'compact';
  return window.matchMedia('(max-width: 700px)').matches ? 'compact' : 'strip';
}

let stageWasMode = '';
function layoutStage(animate) {
  if (typeof resetWatch !== 'function') return; // (the page is still loading: what this reaches into comes after it)
  const V = $('#call-video');
  // The call is shown in its own window: nothing of it is laid out, painted or said here.
  if (callUi.away) {
    V.hidden = true;
    if (typeof callwinAfterLayout === 'function') callwinAfterLayout();
    return;
  }
  // Where every tile is on screen now, mid-swap included — measured before anything below
  // moves the stage itself (fullscreen takes it out of the call layout), or a zoom into
  // fullscreen would start from the wrong place.
  const motion = animate && typeof V.animate === 'function'
    && !window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  const first = new Map();
  if (motion) for (const t of vtiles.values()) if (!t.el.hidden) first.set(t, t.el.getBoundingClientRect());
  const live = focusOrder().filter(tileLive);
  // A stream that ended cannot keep the stage, fullscreen or the user's pick (remembered
  // for a moment, in case a reconnect is what ended it — see stageReconnecting).
  const fullWas = volState.fullscreen;
  if (callUi.collapsed || (volState.fullscreen && !live.includes(volState.fullscreen))) volState.fullscreen = null;
  if (!stageFocus.pick && fullWas && fullWas === watch.key && !live.includes(fullWas)) stageLost = { pick: fullWas, full: fullWas, at: Date.now() };
  if (stageFocus.pick && !live.includes(stageFocus.pick)) {
    stageLost = { pick: stageFocus.pick, full: fullWas === stageFocus.pick ? fullWas : null, at: Date.now() };
    stageFocus.pick = null;
  }
  // A 1:1 call with something of theirs on and nothing watched: a grid of boxes (93).
  const grid = !callUi.group && !volState.fullscreen && !stageFocus.pick && live.some(unwatched)
    && !live.includes(watch.key) ? boxed(live) : [];
  const focus = volState.fullscreen || stageFocus.pick || (grid.length ? null : live[0]) || null;
  stageFocus.key = focus;
  const mode = stageMode();
  const peerStreams = live.filter((k) => isRemoteStream(k) && !unwatched(k));
  // The bubble shows the stream of theirs that has the stage, else their first one, else
  // their avatar — never our own preview, which would read as their picture at that size.
  const bubbleKey = peerStreams.includes(focus) ? focus : peerStreams[0] || null;
  const strip = live.filter((k) => k !== focus && !grid.includes(k));
  const shown = mode === 'bubble' ? (bubbleKey ? [bubbleKey] : []) : live;

  V.hidden = shown.length === 0;
  V.classList.toggle('full', mode === 'full');
  const ui = $('#callui');
  const covered = !!focus && !isCardKey(focus);
  // A group call's fullscreen in the main window keeps the control bar over the picture
  // (people.css), fading with the rest: mute and End stay in reach, as in a call's own window.
  const fullBar = callUi.group && mode === 'full' && !IS_ANDROID && window.matchMedia('(min-width: 701px)').matches;
  ui.classList.toggle('full-bar', fullBar);
  // The avatar card coming back onto the stage from behind a stream fades in, as a tile
  // would; it does not when it was there all along (our first share only adds a strip).
  const cardBack = !covered && ui.classList.contains('has-video') && live.length > 0;
  ui.classList.toggle('has-tiles', live.length > 0);
  ui.classList.toggle('has-video', covered);
  ui.classList.toggle('boxes', grid.length > 0 && mode !== 'bubble');
  if (cardBack && motion && mode !== 'bubble') {
    $('#call-idle').animate([{ opacity: 0 }, { opacity: 1 }], { duration: 180, easing: 'ease-out' });
  }
  $('#cm-avatar').hidden = peerStreams.length > 0;
  if (callUi.group) miniFaces(); // a group's bubble without a picture shows its people (92)

  const boxes = new Map();
  const rooms = new Map();
  let stripRoom = 0;
  let aside = null; // where a group call's people go while a stream has the stage (92)
  if (shown.length) {
    const cs = getComputedStyle(V);
    const pl = parseFloat(cs.paddingLeft) || 0, pt = parseFloat(cs.paddingTop) || 0;
    let W = Math.max(0, V.clientWidth - pl - (parseFloat(cs.paddingRight) || 0));
    let H = Math.max(0, V.clientHeight - pt - (parseFloat(cs.paddingBottom) || 0));
    if (mode === 'bubble') {
      const t = vtiles.get(bubbleKey);
      boxes.set(bubbleKey, fitBox(aspectOf(t), pl, pt, W, H));
      rooms.set(bubbleKey, [W, H]);
    } else {
      if (callUi.group && covered && (mode === 'strip' || mode === 'compact')) {
        const t = vtiles.get(focus);
        // The thumbnails' own row, as it is about to be laid out: under the picture, or on a
        // short screen over its edge.
        const row = !strip.length || H < 380 ? 0
          : STRIP_GAP + thumbRow(strip, mode === 'strip' ? stripHeight(H) : overHeight(Math.min(W, H)), W).th;
        aside = peopleAside(W, H, aspectOf(t), t.kind === 'screen' ? SHARE_TILE_MAX_W : CAMERA_TILE_MAX_W, row);
        if (aside) { W = aside.w; H = aside.h; }
      }
      let main = { x: pl, y: pt, w: W, h: H };
      if (strip.length && mode === 'strip') {
        const row = thumbRow(strip, stripHeight(H), W);
        let x = pl + Math.round((W - row.total) / 2);
        const y = pt + H - row.th;
        strip.forEach((k, i) => { boxes.set(k, { x, y, w: row.ws[i], h: row.th }); x += row.ws[i] + STRIP_GAP; });
        stripRoom = row.th + STRIP_GAP;
        main = { x: pl, y: pt, w: W, h: H - stripRoom };
      } else if (strip.length) {
        // Over the bottom-right edge, clear of the system bars when the tile is the screen
        // — and, in a call's own window, of its control bar.
        const wide = mode === 'full' || mode === 'window';
        const s = wide ? safeInsets() : { right: 0, bottom: 0, left: 0 };
        const edge = wide ? 18 : 0;
        // A short window's bar is smaller, and so are the thumbnails over its picture.
        const short = mode === 'window' && H < 420;
        const lift = mode === 'window' ? (short ? CALLWIN_BAR_ROOM_SHORT : CALLWIN_BAR_ROOM) : fullBar ? FULL_BAR_ROOM : 0;
        const room = W - s.left - s.right - 2 * edge;
        const row = thumbRow(strip, wide ? clampN(Math.round(Math.min(W, H - lift) * 0.18), short ? 40 : 56, 150)
          : overHeight(Math.min(W, H)), room);
        // (A row of its own, under a picture with a group's people below, is centred like them.)
        let x = aside && aside.thumbH ? pl + Math.round((W - row.total) / 2) : pl + W - s.right - edge - row.total;
        const y = pt + H - s.bottom - edge - lift - row.th;
        strip.forEach((k, i) => { boxes.set(k, { x, y, w: row.ws[i], h: row.th }); x += row.ws[i] + STRIP_GAP; });
        // With people under the picture the thumbnails have a row of their own, not its edge.
        if (aside && aside.thumbH) main = { x: pl, y: pt, w: W, h: H - row.th - STRIP_GAP };
      }
      if (grid.length) {
        // Clear of our own thumbnails, and in a call's own window of its header and its bar.
        const area = mode === 'window' ? windowRoom(W, H) : { ...main };
        for (const k of strip) area.h = Math.min(area.h, boxes.get(k).y - PT_GAP - area.y);
        layoutBoxes(grid, area, boxes);
      }
      for (const k of strip) rooms.set(k, [boxes.get(k).w, boxes.get(k).h]);
      if (focus && !isCardKey(focus)) {
        const t = vtiles.get(focus);
        if (mode === 'full' || mode === 'window') {
          // The whole screen (or window); the picture is letterboxed inside it
          // (object-fit), so the controls sit in the screen's corner, not the picture's.
          boxes.set(focus, { x: 0, y: 0, w: W, h: H });
          rooms.set(focus, [W, H]);
          // Where the picture lies in it, for what is placed on the picture (callwin.css).
          const pic = fitBox(aspectOf(t), 0, 0, W, H);
          t.el.style.setProperty('--pic-x', `${pic.x}px`);
          t.el.style.setProperty('--pic-y', `${pic.y}px`);
        } else {
          const cap = t.kind === 'screen' ? SHARE_TILE_MAX_W : CAMERA_TILE_MAX_W;
          const rw = Math.min(main.w, cap);
          boxes.set(focus, fitBox(aspectOf(t), main.x + (main.w - rw) / 2, main.y, rw, main.h));
          rooms.set(focus, [rw, main.h]);
        }
      }
    }
  }
  // The avatar card stays centred in what is left of the stage above the strip.
  $('#call-stage').style.setProperty('--strip-room', `${stripRoom}px`);

  // A move between the stage and the bubble is a jump between two containers; animating
  // it would fly the tile across the app.
  const bubbleHop = (mode === 'bubble') !== (stageWasMode === 'bubble');
  stageWasMode = mode;
  const moved = placeTiles(boxes, focus, mode, motion && !bubbleHop ? first : null, grid);
  // A tile's menu is placed where the tile was; it does not follow it, so a relayout that
  // moves the tile closes it.
  if (volState.open && moved.has(vtiles.get(volState.open))) closeVolMenu();

  for (const t of vtiles.values()) {
    if (!t.track || !t.live || unwatched(t.key)) continue;
    const r = rooms.get(t.key);
    // Everything but the focused tile is a thumbnail: the strip, anything parked, and the
    // bubble's stream (the bubble is a thumbnail of the call; expanding it makes the stream
    // the focused tile again, and the backend's next frame of it is full size). It is about
    // the pictures this page is handed, never about what is sent or heard.
    const thumb = mode === 'bubble' || t.key !== focus || !r;
    setRoom(t.track, r ? [r[0], r[1]] : null, thumb);
  }
  paintTileLabels(focus);
  // A group call's people, around whatever the streams left them (92).
  if (callUi.group) layoutPeople(mode, covered, aside, boxes, motion && !bubbleHop);
  else if (ui.classList.contains('folk')) layoutPeople(mode, covered, null, boxes, false);
  // A group call's stage tile has its name kept clear of the thumbnails (89).
  if (callUi.group) liftStageTag(boxes, mode, focus);
  if (typeof syncCallMenus === 'function') syncCallMenus();
  // System fullscreen, the pop-out button, the stage's pick for the other window (91).
  if (typeof callwinAfterLayout === 'function') callwinAfterLayout();
}

// Write the final boxes, then play each tile from where it was (`first`, or no motion when
// null) to where it now is (FLIP): the layout changes once, and the motion is a
// compositor-only transform. A tile caught mid-swap starts its next move from wherever it
// had got to.
function placeTiles(boxes, focus, mode, first, grid) {
  const V = $('#call-video');
  const moved = new Set();
  for (const t of vtiles.values()) {
    const b = boxes.get(t.key);
    if (!b) {
      if (!t.el.hidden) moved.add(t);
      t.el.hidden = true;
      t.geo = '';
      if (t.anim) { t.anim.cancel(); t.anim = null; }
      continue;
    }
    t.el.hidden = false;
    const geo = `${b.x},${b.y},${b.w},${b.h}`;
    if (t.geo !== geo) {
      t.geo = geo;
      moved.add(t);
      const s = t.el.style;
      s.left = `${b.x}px`; s.top = `${b.y}px`; s.width = `${b.w}px`; s.height = `${b.h}px`;
    }
    const role = mode === 'bubble' ? 'bubble' : t.key === focus ? 'main' : grid.includes(t.key) ? 'box' : 'thumb';
    if (t.role !== role) {
      t.el.classList.remove(`vt-${t.role}`);
      t.el.classList.add(`vt-${role}`);
      t.role = role;
    }
    // Too narrow for "LIVE" and a name side by side (a phone's thumbnail of a screen read
    // "LIVE Y"): the name is the one that stays.
    t.el.classList.toggle('vt-tiny', role === 'thumb' && b.w < TINY_TILE_W);
    t.el.classList.toggle('vt-slim', role === 'thumb' && b.w < SLIM_TILE_W);
    // An upright camera on a phone held sideways is narrower than its row of buttons.
    t.el.classList.toggle('vt-strait', role === 'main' && b.w < STRAIT_TILE_W);
    t.laid = aspectOf(t);
  }
  if (!first) {
    // Only a tile whose box changed loses its animation: a resize that follows a swap
    // (fullscreen changes the stage's size) must not cut the swap short.
    for (const t of moved) if (t.anim) { t.anim.cancel(); t.anim = null; }
    return moved;
  }
  const v = V.getBoundingClientRect();
  for (const t of vtiles.values()) {
    const b = boxes.get(t.key);
    if (!b || !b.w || !b.h) continue;
    // (A stream of the group that has just come to the stage was a box among the people.)
    const f = first.get(t) || (watch.from && watch.from.get(t.key));
    if (t.anim) { t.anim.cancel(); t.anim = null; }
    if (!f || !f.width) {
      t.anim = t.el.animate([{ opacity: 0, transform: 'scale(.94)' }, { opacity: 1, transform: 'none' }],
        { duration: 160, easing: 'ease-out' });
      continue;
    }
    const dx = f.left - (v.left + b.x), dy = f.top - (v.top + b.y);
    const sx = f.width / b.w, sy = f.height / b.h;
    if (Math.abs(dx) < 0.5 && Math.abs(dy) < 0.5 && Math.abs(sx - 1) < 0.005 && Math.abs(sy - 1) < 0.005) continue;
    t.anim = t.el.animate(
      [{ transform: `translate(${dx}px, ${dy}px) scale(${sx}, ${sy})` }, { transform: 'none' }],
      { duration: watch.from ? WATCH_MS : SWAP_MS, easing: 'cubic-bezier(.2, .8, .25, 1)' });
  }
  return moved;
}

// Names, the "Live" mark and what each tile's buttons say, written only when they change.
function paintTileLabels(focus) {
  for (const t of vtiles.values()) {
    if (t.el.hidden) continue;
    // The person (or group) a tile is: the one we call in a 1:1 call and the group's card
    // are named by the call; a group member's stream by its owner (89-groupstage.js —
    // `owner` stays a role there, as a member may well be called "self").
    const who = t.owner === 'member' ? t.member : callWho() || '';
    const name = t.owner === 'self' ? 'You' : who;
    if (t.name.textContent !== name) t.name.textContent = name;
    const what = t.kind === 'avatar' ? name
      : t.owner === 'self' ? `your ${t.kind}` : `${who}'s ${t.kind}`;
    const label = t.key === focus ? what : `${unwatched(t.key) ? 'Watch' : 'Show'} ${what}`;
    if (t.el.getAttribute('aria-label') !== label) t.el.setAttribute('aria-label', label);
    const menuLabel = t.kind === 'avatar' ? 'Voice options' : `Options for ${what}`;
    if (t.menu.getAttribute('aria-label') !== menuLabel) t.menu.setAttribute('aria-label', menuLabel);
    if (callUi.group) paintGroupLabels(t, focus);
    if (t.full) {
      const on = volState.fullscreen === t.key;
      if (t.full.dataset.on !== String(on)) {
        t.full.dataset.on = String(on);
        t.full.innerHTML = icon(on ? 'unfull' : 'full');
        t.full.setAttribute('aria-label', on ? 'Exit fullscreen' : 'Fullscreen');
        t.full.title = t.full.getAttribute('aria-label');
      }
    }
    if (t.key === GROUP_CARD) {
      if (!t.avatar.firstElementChild) t.avatar.innerHTML = icon('users'); // the way back to the people
    } else if (t.avatar) {
      const src = $('#call-avatar');
      if (t.avatar.innerHTML !== src.innerHTML) t.avatar.innerHTML = src.innerHTML; // (94-callface.js)
      t.el.style.setProperty('--av-h', src.style.getPropertyValue('--av-h'));
      t.avatar.style.setProperty('--av-h', src.style.getPropertyValue('--av-h'));
    }
  }
}

// A picture's aspect changed (79 calls this when a frame of a new size lands): relayout,
// but only if the aspect really moved — a new resolution at the same shape is no change.
function refitStage() {
  for (const t of vtiles.values()) {
    if (!t.el.hidden && t.canvas && Math.abs(aspectOf(t) - t.laid) > 0.002) { stageSoon(false); return; }
  }
}

// The other person's tiles appeared or went (79 and the frame path call this).
function updateVideoStage() { layoutStage(true); }

// Our own tiles follow what we are sending.
function updateSelfStage() {
  const cam = setTileLive(vtiles.get('self:camera'), !!callUi.cameraOn);
  const scr = setTileLive(vtiles.get('self:screen'), !!callUi.screenOn);
  if (cam && callUi.cameraOn) askCameras(); // (94-camflip.js)
  if (callUi.group) paintMembers(); // "sharing", on our own tile in a group call (92)
  else for (const kind of STREAM_KINDS) if (!vtiles.get(`self:${kind}`).live) peerSees(kind, false); // (watched the last time: 93)
  if (cam || scr) layoutStage(true);
}

// The call ended: every tile down, every picture dropped, no pick carried into the next
// call, and every room forgotten so the next call reports its own from scratch.
function resetStage() {
  resetGroupStage(); // a group call's own tiles go first, canvases back to the pool
  for (const t of vtiles.values()) { t.live = false; t.pic = false; }
  clearTiles();
  peerTiles(); // (93: their boxes, and every preview)
  for (const kind of STREAM_KINDS) peerSees(kind, false);
  stageFocus.pick = null;
  for (const k of Object.keys(roomSent)) delete roomSent[k];
  for (const k of Object.keys(tileRooms)) delete tileRooms[k];
  for (const k of Object.keys(tileThumbs)) delete tileThumbs[k];
  roomDue.clear();
  layoutStage(false);
}

// The stage's size changes with the window, fullscreen and the corner bubble.
if (typeof ResizeObserver === 'function') new ResizeObserver(() => layoutStage(false)).observe($('#call-video'));

// ── Frames ───────────────────────────────────────────────────────────────────────────
// One frame from the backend: track(1) || w(2 BE) || h(2 BE) || I420. w=h=0 → off.
// Tracks 1/2 are the peer; 101/102 are the local self-view preview; 3..16 are group
// members' streams (which member is said on the `group_call` event — 89-groupstage.js).
function onMediaFrame(msg) {
  // Tauri's channel calls this *before* it moves on to the next message, so an exception
  // escaping it would park every later message for good: every track frozen, the page's
  // memory growing by each frame sent into it, and nothing to recover it. Nothing escapes:
  // whatever happens to a frame that holds a slot, it is acknowledged, exactly once. And
  // nothing heavy happens here — it validates, paints and acknowledges; the stage is laid
  // out on the next animation frame.
  let owes = null;
  try {
    // The call is shown in its own window: a frame still in this window's channel from
    // before the hand-over is not painted here (the shell wrote off what it was owed).
    if (callUi.away) return;
    let bytes;
    if (msg instanceof ArrayBuffer) bytes = new Uint8Array(msg);
    else if (ArrayBuffer.isView(msg)) bytes = new Uint8Array(msg.buffer, msg.byteOffset, msg.byteLength);
    else bytes = Uint8Array.from(msg); // JSON array fallback
    if (bytes.length < 5) return;
    const track = bytes[0];
    const w = (bytes[1] << 8) | bytes[2], h = (bytes[3] << 8) | bytes[4];
    if (!vtileOf[track]) {
      // A group member's stream the page has not been told about yet — the event saying
      // whose it is travels apart from the frames — or a late one of a stream no longer
      // watched. It holds a slot all the same: it is acknowledged (as parked), and the
      // latest one of an unknown stream kept to show once it is known.
      if (isGroupId(track) && w && h) {
        owes = track;
        tileThumbs[track] = true;
        if (bytes.length >= 5 + (w * h * 3) / 2) holdUnbound(track, w, h, bytes.subarray(5));
      }
      return;
    }
    const self = track === 101 || track === 102;
    // The track-off marker (w = h = 0) is NOT acknowledged: the backend sends it without
    // reserving, precisely because it must never be dropped, so acking it would release a
    // credit that a real frame is still holding and let the backlog through anyway.
    if (!w || !h) { if (!self) trackWentOff(track, true); return; }
    // Every frame from here on is holding a slot the backend reserved for it and sends no
    // more of that track until it hears back — our own previews included (the backend
    // reserves one per preview once it has seen them acknowledged, so a busy page skips
    // previews instead of queueing them). A missed ack costs a stall until it times out.
    owes = track;
    const { tile, painter } = tileFor(track);
    if (bytes.length < 5 + (w * h * 3) / 2) return;
    if (self) {
      // Only a call that is up paints, and only into a tile that is up: a preview frame
      // still crossing the channel when the share stopped must not put the picture back.
      if (callUi.mode !== 'connected' || !tile.live) return;
      if (tile.note && !tile.note.hidden) tile.note.hidden = true; // first frame — capture is live
      painter.paint(w, h, bytes.subarray(5));
      return;
    }
    // Frames that were already in flight when the track stopped must not resurrect the tile.
    //
    // The off marker is five bytes and a 1080p frame is three megabytes, and Tauri splits
    // its channel at one kilobyte: small payloads are handed to the webview directly, large
    // ones through an asynchronous fetch. Two delivery paths, two latencies, and the tiny
    // marker overtakes the frames still crossing the big one. The tile hid and the next
    // straggler unhid it, which is why a stopped share left its last frame on screen for the
    // rest of the call. Ordering cannot be relied on here, so the off is treated as a fact
    // about the track rather than a position in a queue.
    if (offGuardActive(track)) return;
    // Only a connected call has media. Anything arriving outside one is a straggler from
    // the call that just ended: the frame channel is process-wide and outlives any single
    // call, and a frame already queued on it can be delivered after the end-of-call event
    // has been handled. Painting it would re-show the video stage over the avatar card,
    // and it would stay that way until the next call tore it down.
    if (callUi.mode !== 'connected') return;
    // A late one of what is not watched any more: its picture is gone from here.
    if (tile.owner === 'peer' && watch.key !== tile.key) return;
    lastFrameAt[track] = Date.now();
    // Painted before the tile comes up, so the layout (next frame) knows the picture's shape.
    painter.paint(w, h, bytes.subarray(5));
    if (setTileLive(tile, true)) stageSoon(true);
    if (isGroupId(track)) groupFrameSeen(track); // (89)
    else peerPicture(tile); // (93)
  } catch (e) {
    console.error('media frame:', e);
  } finally {
    // After the paint, not before: the point of the acknowledgement is that the webview has
    // done the work, and asking for the next frame first would defeat it. With the room the
    // tile has now, which is what the backend sizes the next frame by.
    if (owes !== null) {
      try {
        const [tileW, tileH] = tileRoom(owes);
        const thumb = tileThumbs[owes] === true; // not yet laid out: not a thumbnail
        invoke('call_frame_ack', { track: owes, tileW, tileH, thumb }).catch(() => {});
      } catch (_) { /* nothing here may escape either */ }
    }
  }
}
