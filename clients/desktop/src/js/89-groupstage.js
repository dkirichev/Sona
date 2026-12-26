// ═══════════════════════════════════════════════════════════════════════════════
// Members' cameras and screens in a group call: which are on, whose stream each channel id
// is, and the tile of the one that is watched. Everybody hears that a camera is on or a
// screen is shared; the picture comes only to who asks for it, one stream at a time —
// asking and stopping are 94-watch.js. The stage is the one a 1:1 call uses
// (86-callstage.js); this file feeds it a group's tiles and rules. The people in the call
// — the member list, a member who is reconnecting, a reload mid-call — are 90-groupcall.js.
//
// Nothing here happens until the shell says the call carries video (`video_ready` on the
// `group_call` event). Without that — the feature off — a group call is voice-only.
// ═══════════════════════════════════════════════════════════════════════════════

const gshare = {
  ready: false, // the shell said this call carries cameras and shares
  bound: false, // the media channel was bound for this call
  streams: new Map(), // channel id → { id, key, username, kind, since, served, away, … }
  idKey: new Map(), // channel id → the key it was last bound to (outlives the stream)
  caps: new Map(), // username → whether their device can see shares (false: older version)
  cams: new Map(), // the same for cameras
  reach: { screen: null, camera: null }, // who has ours: { watchers, seen, cant, limited } (usernames)
  held: {}, // id → { w, h, data, at }: a frame for an id nobody has named yet
  away: new Map(), // username → { at, backTimer }: their leg dropped, the shell is recovering it
  limitedSaid: { screen: false, camera: false }, // told that our connection cannot carry it
  tick: 0, // counts the shell's events below; a `call_status` asked at tick n predates any later one
  touched: new Map(), // what an event last changed ('stream:<key>', 'id:<n>', 'peer:<username>', 'reach', 'watch') → its tick
};
// The shell said something about `what` (see 90's resync: a `call_status` answer older
// than this does not undo it).
function groupTouch(what) { gshare.touched.set(what, ++gshare.tick); }
const groupTouchedSince = (what, asked) => asked !== undefined && (gshare.touched.get(what) || 0) > asked;
// A frame that came before the event naming its owner is shown if the event follows
// within this long; older than that it would be a stale picture.
const UNBOUND_HOLD_MS = 2000;
// The channel's off marker does not say why a picture stopped; the events do, and the two
// travel apart. The last picture stays up this long for the reason to come: "dropped" keeps
// it under "reconnecting…", an end takes the tile down, and with neither the tile goes back
// to waiting for a picture. The shell holds a drop's "dropped" for up to 500 ms
// (`group_pump::DROP_GRACE`, so a leave or the call's end that follows at once is said
// instead): keep this above that.
const OFF_WAIT_MS = 800;

// Keyed by the person, never by the channel's number. The "@" keeps a member called
// "peer" or "self" clear of the 1:1 tiles' keys.
const memberKey = (username, kind) => `@${username}:${kind}`;
const streamByKey = (key) => [...gshare.streams.values()].find((s) => s.key === key) || null;
const STREAM_KINDS = ['screen', 'camera'];

// ── The group's card ─────────────────────────────────────────────────────────────────
// The 1:1 avatar tile's twin: the people, as a thumbnail, while a stream of ours has the
// stage and nobody's is watched. It has no menu — there is no single person behind it.
buildTile({ key: GROUP_CARD, owner: 'group', kind: 'avatar', track: 0 });
vtiles.get(GROUP_CARD).menu.hidden = true;

function groupCardLive() {
  if (!callUi.group) return false;
  for (const s of gshare.streams.values()) if (tileLive(s.key)) return false;
  return vtiles.get('self:screen').live || vtiles.get('self:camera').live;
}

// What has the stage when nobody picked: what is watched, else the people. Ours are small
// tiles beside either, unless picked.
const groupFocusOrder = () => [...(watch.key ? [watch.key] : []), GROUP_CARD, 'self:screen', 'self:camera'];

// ── Canvases ─────────────────────────────────────────────────────────────────────────
// A page holds 16 WebGL contexts at most; the seventeenth takes the oldest one's, which
// is never given back. Releasing one does not reliably free its place: WebKitGTK — the
// Linux app's engine — went on counting a context after `loseContext()` and the canvas
// removed (8 kept + 9 made and released evicted a kept one, with half a second between
// each; Chromium freed the place at once). What is watched changes all call long, so a
// member's canvas is not thrown away with its tile: its picture and textures are (`park`),
// and the canvas waits here for the next stream watched. One is watched at a time, so a
// call takes one context (two while tiles change hands), beside the four a 1:1 call's keep.
const glPool = [];
const GL_POOL_MAX = 2;
// A context lost under a live stream (the GPU reset, or the page ran out of contexts
// after all) is given this long to come back by itself before the tile gets a new canvas.
const GL_REVIVE_MS = 1000;

function takeCanvas() {
  while (glPool.length) {
    const c = glPool.pop();
    if (!c.painter || (c.painter.gl && !c.painter.gl.isContextLost())) return c;
  }
  const canvas = document.createElement('canvas');
  canvas.className = 'vt-pic';
  canvas.addEventListener('webglcontextlost', () => setTimeout(() => reviveCanvas(canvas), GL_REVIVE_MS));
  return { canvas, painter: null };
}

function parkCanvas(canvas, painter) {
  canvas.remove();
  if (painter && (!painter.gl || painter.gl.isContextLost())) return; // dead: nothing to keep
  if (painter) painter.park();
  if (glPool.length < GL_POOL_MAX) { glPool.push({ canvas, painter }); return; }
  const lose = painter && painter.gl && painter.gl.getExtension('WEBGL_lose_context');
  if (lose) lose.loseContext();
}

function reviveCanvas(canvas) {
  const i = glPool.findIndex((c) => c.canvas === canvas);
  if (i >= 0) { glPool.splice(i, 1); return; } // a parked one: just never hand it out
  for (const s of gshare.streams.values()) {
    const t = vtiles.get(s.key);
    if (!t || t.canvas !== canvas) continue;
    const p = yuvTiles[s.id];
    if (p && p.gl && !p.gl.isContextLost()) return; // it came back by itself
    // Once per stream in a while: a page truly out of contexts would otherwise trade
    // tiles back and forth, each new canvas taking the next one's place.
    const now = Date.now();
    if (t.revivedAt && now - t.revivedAt < 10000) return;
    t.revivedAt = now;
    console.warn(`call video: a group stream lost its WebGL context — new canvas for ${s.id}`);
    const fresh = takeCanvas();
    // A canvas nobody has painted keeps the picture's shape until the next frame, so a
    // layout meanwhile does not reshape the tile (a pooled one has a painter that sizes it).
    if (!fresh.painter) { fresh.canvas.width = canvas.width; fresh.canvas.height = canvas.height; }
    canvas.replaceWith(fresh.canvas);
    t.canvas = fresh.canvas;
    if (fresh.painter) yuvTiles[s.id] = fresh.painter;
    else delete yuvTiles[s.id]; // the next frame makes one (tileFor)
    return;
  }
}

// What lies on somebody's stream here, besides its picture: for a member's as it is watched,
// and for the other person's in a 1:1 call (93-boxes.js).
function dressWatched(t) {
  t.veil = makeVeil(t.el); // (93-boxes.js)
  // Top-left, on the stage only: a connection is the reason the picture is small and slow.
  t.flag = document.createElement('span');
  t.flag.className = 'vt-flag';
  t.flag.hidden = true;
  t.el.appendChild(t.flag);
  // Before the first picture, and over the frozen one while their leg is being brought back.
  t.awayNote = document.createElement('span');
  t.awayNote.className = 'vt-note vt-awaynote';
  t.awayNote.innerHTML = '<span class="spinner-sm"></span><span></span>';
  t.el.appendChild(t.awayNote);
  // The way back to the people, first of the tile's buttons and said in words.
  t.stop = document.createElement('button');
  t.stop.type = 'button';
  t.stop.className = 'cv-ctl vt-stop';
  t.stop.innerHTML = `${icon('x')}<span>Stop<span class="vt-stop-more"> watching</span></span>`;
  t.stop.title = 'Stop watching';
  t.stop.setAttribute('aria-label', 'Stop watching');
  $('.vt-ctls', t.el).prepend(t.stop);
}

// ── The watched stream's tile ────────────────────────────────────────────────────────
// Built when the user asks for the stream, up at once — "starting…" until its picture is
// there — and gone when they stop: a stream nobody watches here has no tile, no canvas and
// no picture in memory.
function bindStream(s) {
  buildTile({ key: s.key, owner: 'member', member: s.username, kind: s.kind, track: s.id });
  const t = vtiles.get(s.key);
  dressWatched(t);
  const { canvas, painter } = takeCanvas();
  t.canvas.replaceWith(canvas);
  t.canvas = canvas;
  if (painter) yuvTiles[s.id] = painter;
  if (typeof onHold === 'function') onHold(t.el, (x, y) => { if (!callUi.collapsed) openTileMenu(t.key, x, y); });
  s.pic = false;
  t.blank = true; // its shape is not known before its first picture
  const off = trackOffAt[s.id];
  trackCameOn(s.id);
  if (Date.now() < s.oldUntil) trackOffAt[s.id] = off; // what still comes is the previous owner's
  setTileLive(t, true);
  paintWaiting(s);
  paintHeld(s);
}

// What lies over the watched stream's tile instead of (or over) its picture.
function paintWaiting(s) {
  const t = vtiles.get(s.key);
  if (!t) return;
  const note = s.away ? 'reconnecting…' : s.pic ? ''
    : `starting ${s.username}'s ${s.kind}…`;
  t.el.classList.toggle('vt-away', !!s.away);
  t.el.classList.toggle('vt-nopic', !s.pic);
  veilFor(t.veil, s.pic ? null : s.key); // what its box had, until there is a picture
  t.awayNote.hidden = !note;
  if (note) setText(t.awayNote.lastElementChild, note);
}

function dropTile(t) {
  clearTimeout(t.startTimer);
  if (volState.open === t.key) closeVolMenu();
  if (t.anim) { t.anim.cancel(); t.anim = null; }
  t.live = false;
  vtiles.delete(t.key);
  if (vtileOf[t.track] === t) delete vtileOf[t.track];
  parkCanvas(t.canvas, yuvTiles[t.track]);
  delete yuvTiles[t.track];
  t.el.remove();
  delete lastFrameAt[t.track];
  forgetRoom(t.track);
}

// What the page last said about an id goes with its tile, so the stream watched again
// hears where it stands instead of being taken as settled.
function forgetRoom(id) {
  delete roomSent[id];
  delete tileRooms[id];
  roomDue.delete(id);
  tileThumbs[id] = true;
}

function holdUnbound(id, w, h, data) {
  // (An id whose stream is known and has no tile is not watched: a late frame of one that was.)
  if (!callUi.group || callUi.mode !== 'connected' || gshare.streams.has(id) || offGuardActive(id)) return;
  const now = Date.now();
  // A frame is megabytes: none is kept past the point it could be shown.
  for (const k of Object.keys(gshare.held)) if (now - gshare.held[k].at > UNBOUND_HOLD_MS) delete gshare.held[k];
  gshare.held[id] = { w, h, data, at: now };
}

function paintHeld(s) {
  const f = gshare.held[s.id];
  delete gshare.held[s.id];
  if (!f || Date.now() - f.at > UNBOUND_HOLD_MS || callUi.mode !== 'connected') return;
  const { painter } = tileFor(s.id);
  lastFrameAt[s.id] = Date.now();
  painter.paint(f.w, f.h, f.data);
  groupFrameSeen(s.id);
}

// ── A member's stream ────────────────────────────────────────────────────────────────
// `resync`: from call_status, which may still list a stream whose member is reconnecting —
// that is no sign the stream is back.
function memberStreamOn(p, resync) {
  const id = Number(p.id);
  const kind = p.stream || 'screen';
  if (!isGroupId(id) || !p.username || !STREAM_KINDS.includes(kind)) return;
  const key = memberKey(p.username, kind);
  let s = gshare.streams.get(id);
  // An id stays with its member while they are in the call; once they leave, the shell may
  // hand it to someone else. A stream on it that is still up is taken down first, as is
  // this one on another id — never two tiles for one, nor one for two. (On another id while
  // reconnecting: their other device, back; what is watched goes on with it.)
  if (s && s.key !== key) { groupStreamDown(id); s = null; }
  for (const o of [...gshare.streams.values()]) if (o.key === key && o.id !== id) groupStreamDown(o.id);
  // Changing hands, the id keeps the off guard its last stream left: whatever arrives for
  // it inside that window is the previous owner's, late, and is not this stream's picture.
  const prev = gshare.idKey.get(id);
  const handover = !s && !!prev && prev !== key;
  if (!s) {
    const since = Number(p.since) || Date.now();
    s = { id, key, username: p.username, kind, since, served: null, away: 0, offAt: 0, pic: false,
      // Until then an off marker on this id is the previous owner's too.
      oldUntil: handover ? (trackOffAt[id] || 0) + OFF_GUARD_MS : 0 };
    gshare.streams.set(id, s);
    gshare.idKey.set(id, key);
    bindGroupChannel();
    // Watched before it dropped, or in the other window: its picture comes by itself.
    watchShow();
    if (!resync) watchNews(s);
    else watch.told.set(key, since); // on before this page was here: no news when their leg is back
    paintMembers();
  } else if (!resync) {
    trackOffAt[id] = 0;
    // The shell says the track is on again: their leg is back (or the off was not one).
    if (s.away || s.offAt) streamBack(s);
  }
  // Announced on their leg: whatever we thought of their leg, it is up.
  if (!resync && typeof memberBack === 'function') memberBack(p.username, kind);
  setServed(s, p.served);
}

// A member's stream ended: its tile goes, if it was watched, and its mark on theirs.
function groupStreamDown(id) {
  const s = gshare.streams.get(id);
  trackOffAt[id] = Date.now();
  delete gshare.held[id];
  if (!s) return;
  clearTimeout(s.offTimer);
  clearTimeout(s.backTimer);
  gshare.streams.delete(id);
  watchNewsOver(s.key);
  previews.delete(s.key);
  const t = vtiles.get(s.key);
  // Everything the page knew about this id goes with it. A later stream on the same id —
  // the same member back, or someone else — starts from nothing.
  if (t) dropTile(t);
  paintMembers();
  if (t) layoutStage(true);
}

// The channel's off marker for a group id (79's trackWentOff). Frames after it are
// stragglers; the stream itself is the event's to end (see OFF_WAIT_MS) — a marker comes
// with every change of what is watched, too.
function groupMarkerOff(id) {
  const s = gshare.streams.get(id);
  if (s && Date.now() < s.oldUntil) return; // the previous owner's marker
  trackOffAt[id] = Date.now();
  delete gshare.held[id];
  if (!s || !vtiles.has(s.key) || s.away || s.offAt) return;
  if (gshare.away.has(s.username)) { streamAway(s); return; } // their leg is known to be down
  s.offAt = Date.now();
  s.offTimer = setTimeout(() => {
    if (gshare.streams.get(id) === s && s.offAt && !s.away) noPicture(s);
  }, OFF_WAIT_MS);
}

// Still watched, and nothing coming: no old picture stays up as if it were live.
function noPicture(s) {
  s.offAt = 0;
  s.pic = false;
  if (yuvTiles[s.id]) yuvTiles[s.id].clear();
  paintWaiting(s);
  stageSoon(false);
}

// Their leg dropped and the shell is bringing it back: the tile stays where it is, with
// its last picture under "reconnecting…", keeping the stage and any pick or fullscreen.
function streamAway(s) {
  if (s.away) return;
  s.away = Date.now();
  s.offAt = 0;
  clearTimeout(s.offTimer);
  trackOffAt[s.id] = Date.now(); // the last frames of the old leg are not the stream back
  paintWaiting(s);
  paintTileLabels(stageFocus.key);
  paintMembers();
}

function streamBack(s) {
  s.away = 0;
  s.offAt = 0;
  clearTimeout(s.offTimer);
  clearTimeout(s.backTimer);
  paintWaiting(s);
  // Say where it stands again: a new leg starts from what it is told.
  delete roomSent[s.id];
  stageSoon(false);
  paintMembers();
}

// A frame of the watched stream was painted (86's frame path): whatever we thought, it flows.
function groupFrameSeen(id) {
  const s = gshare.streams.get(id);
  if (!s) return;
  if (s.away || s.offAt) streamBack(s);
  if (s.pic) return;
  s.pic = true;
  vtiles.get(s.key).blank = false;
  paintWaiting(s);
  stageSoon(false); // the picture's own shape
}

// No frame for STALE_TILE_MS (79's reaper): what is on the screen is not live any more. The
// tile waits for the next one. Not while reconnecting: that says so already.
function groupStreamStale(id) {
  const s = gshare.streams.get(id);
  lastFrameAt[id] = 0;
  if (s && !s.away) noPicture(s);
}

// How the watched stream comes: whole, or held small because a connection is too slow.
function setServed(s, served) {
  const v = served === 'full' || served === 'thumb' || served === 'reduced' ? served : null;
  if (s.served === v) return;
  s.served = v;
  paintTileLabels(stageFocus.key);
}

// ── Events ───────────────────────────────────────────────────────────────────────────
// Whether this group call carries cameras and shares: only the group's own `video_ready` says so.
const groupShareReady = () => gshare.ready;

function bindGroupChannel() {
  if (gshare.bound) return;
  gshare.bound = true;
  bindMediaChannel();
}

function setGroupReady(on) {
  const was = gshare.ready;
  gshare.ready = on;
  callUi.videoReady = on;
  if (on) bindGroupChannel();
  else if (was) {
    // The call stopped carrying video (its media engine went): nothing of it is coming,
    // and nothing of ours is going.
    for (const s of [...gshare.streams.values()]) groupStreamDown(s.id);
    setWatch(null);
    gshare.away.clear();
    if (callUi.screenOn) invoke('call_set_screen', { on: false, source: null }).catch(() => {});
    if (callUi.cameraOn) invoke('call_set_camera', { on: false }).catch(() => {});
    callUi.screenOn = callUi.screenAudioOn = callUi.cameraOn = false;
    updateSelfStage();
  }
  setCallButtons();
  refreshScreenAudioAvail(); // whether share audio is on offer, and the buttons again
  if (typeof paintMembers === 'function') paintMembers();
}

const names = (v) => (Array.isArray(v) ? v.filter((u) => typeof u === 'string') : []);
const reachOf = (r) => (r ? { watchers: names(r.watchers), seen: names(r.seen), cant: names(r.cant), limited: names(r.limited) } : null);

function onGroupStageEvent(p) {
  switch (p.kind) {
    case 'video_ready': setGroupReady(!!p.ready); break;
    // The one source for members' streams: on (and its `served` updates) and off.
    case 'member_stream':
      if (p.username) groupTouch('stream:' + memberKey(p.username, p.stream || 'screen'));
      if (isGroupId(Number(p.id))) groupTouch('id:' + Number(p.id));
      if (p.on) memberStreamOn(p);
      else memberStreamOff(p);
      break;
    case 'watching': watchSaid(p); break; // 94-watch.js
    case 'preview': if (p.username) previewSaid(memberKey(p.username, p.stream), p); break; // 93-boxes.js
    case 'share_reach': {
      const kind = p.stream === 'camera' ? 'camera' : 'screen';
      groupTouch('reach');
      gshare.reach[kind] = reachOf(p);
      sayLimited(kind);
      paintTileLabels(stageFocus.key);
      paintMembers();
      break;
    }
    case 'media_rebind': if (gshare.bound) bindMediaChannel(); break;
  }
}

function memberStreamOff(p) {
  const id = Number(p.id);
  // By owner first: an id may have changed hands since, and the previous owner's "off" is
  // not the new one's.
  const s = p.username ? streamByKey(memberKey(p.username, p.stream || 'screen')) : gshare.streams.get(id);
  if (s) {
    // Their leg went: the stream waits for it (see streamAway).
    if (p.reason === 'dropped' && gshare.ready) streamAway(s);
    else groupStreamDown(s.id);
  } else if (isGroupId(id) && !gshare.streams.has(id)) {
    trackOffAt[id] = Date.now();
    delete gshare.held[id];
  }
}

// ── Who has ours ─────────────────────────────────────────────────────────────────────
const people = (n) => `${n} ${n === 1 ? 'person' : 'people'}`;
// "theo", "theo and ines", "theo, ines and 3 others".
function nameList(who, most = 3) {
  if (who.length > most) return `${who.slice(0, most - 1).join(', ')} and ${who.length - most + 1} others`;
  return who.length < 2 ? who.join('') : `${who.slice(0, -1).join(', ')} and ${who[who.length - 1]}`;
}
// Ours goes on: who watched it the last time says nothing about now. (Before the shell is asked,
// whose first word on it may be here ahead of its answer.)
function forgetReach(kind) { gshare.reach[kind] = null; }
const watchedBy = (r) => (r.watchers.length ? `Watched by ${nameList(r.watchers)}` : 'Nobody is watching');

// The sender hears once, as a notice, that their own upload is the limit — the line on
// their tile stays while it lasts, but that tile is usually a thumbnail.
const ourWord = { screen: 'share', camera: 'camera' };
function sayLimited(kind) {
  if (callUi.away) return; // said by the call's own window (91-callwin.js)
  const on = kind === 'camera' ? callUi.cameraOn : callUi.screenOn;
  const n = on && gshare.reach[kind] ? gshare.reach[kind].limited.length : 0;
  if (!on) gshare.limitedSaid[kind] = false;
  if (!n || gshare.limitedSaid[kind]) return;
  gshare.limitedSaid[kind] = true;
  toast(`Your connection can't carry your ${ourWord[kind]} to ${people(n)}`, 'err');
}

const REDUCED_FLAG = 'Slow connection — showing a preview, retrying';
// The lines on our own tiles, made once, on tiles that never go away. On a thumbnail the
// short forms (see the CSS).
const reachEls = Object.fromEntries(STREAM_KINDS.map((kind) => {
  const el = document.createElement('span');
  el.className = 'vt-reach';
  el.hidden = true;
  el.innerHTML = '<span class="vt-reach-seen"><span class="vt-reach-long"></span><span class="vt-reach-short"></span>'
    + `<span class="vt-reach-slim">${icon('eye')}<span></span></span></span>`
    + '<span class="vt-reach-cant"></span>'
    + '<span class="vt-reach-lim"><span class="vt-reach-long"></span><span class="vt-reach-short"></span></span>';
  vtiles.get(`self:${kind}`).el.appendChild(el);
  return [kind, el];
}));

// Called by paintTileLabels for every tile on screen, in a group call only.
function paintGroupLabels(t, focus) {
  if (t.flag) {
    const s = gshare.streams.get(t.track);
    const flag = s && t.key === focus && !s.away && (s.served === 'reduced' || s.served === 'thumb') ? REDUCED_FLAG : '';
    setText(t.flag, flag);
    t.flag.hidden = !flag;
  }
  if (t.owner !== 'self') return;
  const r = gshare.reach[t.kind];
  const el = reachEls[t.kind];
  el.hidden = !r;
  if (!r) return;
  const [seen, cant, lim] = el.children;
  setText(seen.firstChild, watchedBy(r));
  setText(seen.children[1], r.watchers.length > 2 ? `${r.watchers.length} are watching` : watchedBy(r));
  // The eye for "watched by" where the sentence has no room (a phone's thumbnail).
  setText(seen.lastChild.lastChild, r.watchers.length > 2 ? r.watchers.length : r.watchers.join(', ') || 'nobody');
  cant.hidden = !r.cant.length;
  setText(cant, r.cant.length ? `${nameList(r.cant)} can't see it (older version)` : '');
  lim.hidden = !r.limited.length;
  setText(lim.firstChild, r.limited.length ? `Your connection can't carry it to ${nameList(r.limited)}` : '');
  setText(lim.lastChild, r.limited.length ? `Slow for ${r.limited.length}` : '');
}

// Thumbnails lie over the stage's tile in fullscreen and on a phone, and two of them can
// span the width there: the tile's name would be under them. It moves up above
// the row instead — only when they actually meet.
function liftStageTag(boxes, mode, focus) {
  let lift = 0;
  const t = focus && vtiles.get(focus);
  const b = t && boxes.get(focus);
  const tag = t && $('.vt-tag', t.el);
  if (tag && b && mode !== 'bubble') {
    const x0 = b.x + tag.offsetLeft, x1 = x0 + tag.offsetWidth;
    const y1 = b.y + tag.offsetTop + tag.offsetHeight, y0 = y1 - tag.offsetHeight;
    let top = Infinity;
    for (const [k, o] of boxes) {
      if (k !== focus && o.x < x1 && o.x + o.w > x0 && o.y < y1 && o.y + o.h > y0) top = Math.min(top, o.y);
    }
    if (top < Infinity) lift = Math.ceil(y1 - top + 8);
  }
  for (const u of vtiles.values()) {
    const want = u === t ? lift : 0;
    if ((u.lift || 0) === want) continue;
    u.lift = want;
    $('.vt-tag', u.el).style.transform = want ? `translateY(-${want}px)` : '';
  }
}

// ── Menus ────────────────────────────────────────────────────────────────────────────
// The watched stream: its sound if it is a screen, the member's voice, fullscreen, stop.
// Ours: who has it.
async function groupTileMenuItems(key) {
  if (key === 'self:screen' || key === 'self:camera') return groupSelfItems(key);
  const s = streamByKey(key);
  if (!s) return null; // the group's card: nobody single to point at
  const username = s.username;
  let vv = { gain: 100, muted: false, max: 200 };
  try { vv = (await invoke('call_voice_volume', { username })) || vv; } catch { /* defaults */ }
  return [
    { kind: 'title', label: `${username}'s ${s.kind}` },
    ...(s.kind === 'screen' ? [...await shareSoundItems(username), { kind: 'sep' }] : []),
    silenceItem(username, vv.muted),
    {
      kind: 'slider',
      id: 'voice',
      label: 'Voice volume',
      value: vv.gain,
      max: vv.max,
      disabled: vv.muted,
      // Saved against the contact, as in a 1:1 call.
      fn: (n) => setPersonGain(username, n),
    },
    { kind: 'sep' },
    ...streamItems(username),
    fullscreenItem(key),
  ];
}

function groupSelfItems(key) {
  const kind = key === 'self:camera' ? 'camera' : 'screen';
  const [title, ...rest] = kind === 'camera' ? selfCameraMenuItems() : selfShareMenuItems();
  return [title, ...reachNotes(kind), ...rest];
}
// Who has ours, by name.
function reachNotes(kind) {
  const r = gshare.reach[kind];
  if (!r) return [];
  const notes = [r.watchers.length ? `Watched by ${r.watchers.join(', ')}` : 'Nobody is watching'];
  // An older version asks for a small picture of a share by itself.
  const small = r.seen.filter((u) => !r.watchers.includes(u));
  if (small.length) notes.push(`Small preview: ${small.join(', ')} (older version)`);
  if (r.cant.length) notes.push(`Can't see your ${ourWord[kind]}: ${r.cant.join(', ')} (older version)`);
  if (r.limited.length) notes.push(`Your connection can't carry your ${ourWord[kind]} to ${r.limited.join(', ')}`);
  return notes.map((label) => ({ kind: 'note', label }));
}

// ── Call end ─────────────────────────────────────────────────────────────────────────
// From resetStage: the call ended. The watched tile goes, its canvas to the pool.
function resetGroupStage() {
  for (const s of gshare.streams.values()) {
    clearTimeout(s.offTimer);
    clearTimeout(s.backTimer);
    const t = vtiles.get(s.key);
    if (t) dropTile(t);
  }
  for (const a of gshare.away.values()) clearTimeout(a.backTimer);
  for (const m of [gshare.streams, gshare.idKey, gshare.caps, gshare.cams, gshare.away, gshare.touched]) m.clear();
  gshare.held = {};
  gshare.reach = { screen: null, camera: null };
  gshare.limitedSaid = { screen: false, camera: false };
  gshare.ready = false;
  gshare.bound = false;
  for (const k of Object.keys(trackOffAt)) if (isGroupId(Number(k))) delete trackOffAt[k];
  for (const k of Object.keys(lastFrameAt)) if (isGroupId(Number(k))) delete lastFrameAt[k];
  for (const el of Object.values(reachEls)) el.hidden = true;
  resetWatch();
  resetPeople();
  liftStageTag(new Map(), 'strip', null); // every name back where a 1:1 call has it
}
