// ═══════════════════════════════════════════════════════════════════════════════
// The people in a group call, a tile each — ourselves included: their picture (or initial,
// on their colour), their name, a ring while they are speaking, a crossed microphone while
// they are muted, and in words whatever is not simply "in the call": ringing, connecting,
// reconnecting, left, declined.
//
// With nothing shared the tiles are the call's screen, a grid that refits to how many they
// are and to the window. While somebody's share has the stage (86/89) they move to a strip
// beside or under it, whichever leaves the picture larger; over a stage that is the whole
// window — fullscreen, a call's own window — they are a row of faces that fades with the
// other controls; folded into the corner, up to four faces stand for the call. What a click
// on somebody opens is 93-peoplemenu.js.
//
// Where the people come from: the shell's events (peer_connected, peer_left, peer_declined,
// speaking — 80 and 90 hand them on) for what just happened, and `call_status` for the whole
// picture (`members`: who is ringing or on their way, how loud each is played here). Asked
// after every event, and every other second while somebody is still on their way.
// ═══════════════════════════════════════════════════════════════════════════════

const folk = {
  groupId: null, // the call's group, once known
  me: null, // our username
  faces: new Map(), // username → picture (a data: URI) or null, for everybody the group has
  who: new Map(), // username → { state, since, gain, silenced } as `call_status` last had it
  speaking: new Set(), // usernames; ourselves as ME
  gone: new Map(), // username → { word, until }: just left or declined, said for a moment
  tiles: new Map(), // username (ourselves: ME) → tile
  as: '', // how they are laid out: 'grid' | 'aside' | 'pill' | ''
  asked: false, // `call_status` has said who is in this call
  ringing: false, // we are ringing the whole group: everybody has a tile before it does
  pullTimer: 0, goneTimer: 0,
};
// Our own tile's key: no username has a space.
const ME = ' me';
// How long "left", "declined" or "no answer" stays on a tile before it goes.
const GONE_MS = 4000;
const PEOPLE_POLL_MS = 2000;
const COMING = ['ringing', 'connecting'];

// ── Who is in it ─────────────────────────────────────────────────────────────────────
// Which group the call is of: its members' names and pictures are asked for once.
function peopleGroup(id) {
  if (!id || folk.groupId === id) return;
  folk.groupId = id;
  invoke('group_call_faces', { groupId: id }).then((f) => {
    if (!f || folk.groupId !== id) return;
    folk.me = f.me.username;
    folk.faces = new Map([[ME, f.me.avatar], ...f.members.map((m) => [m.username, m.avatar])]);
    for (const t of folk.tiles.values()) t.face = undefined; // drawn again
    paintMembers();
  }).catch(() => {}); // initials do
}

// The word on somebody's tile. `null`: no tile.
function personState(u) {
  if (u === ME) return 'in';
  if (gshare.away.has(u)) return 'reconnecting';
  if (callUi.peers.has(u)) return 'in';
  const gone = folk.gone.get(u);
  if (gone) return gone.word;
  const w = folk.who.get(u);
  // (Heard, by a status that ran ahead of its event.)
  if (w) return stuck(w) ? null : w.state === 'in' ? 'connecting' : w.state;
  // A call of ours being set up: everybody it is about to ring, nothing said yet.
  return folk.ringing && !folk.asked && folk.faces.has(u) ? '' : null;
}

// On their way in for longer than that ever takes — they answered and their device went
// before it was heard: no word of it comes, and they are not kept waiting for on screen.
const CONNECTING_MS = 60000;
const stuck = (w) => w.state === 'connecting' && Date.now() - w.since > CONNECTING_MS;

function peopleNow() {
  const names = new Set([...callUi.peers, ...gshare.away.keys(), ...folk.gone.keys(), ...folk.who.keys()]);
  if (folk.ringing && !folk.asked) for (const u of folk.faces.keys()) if (u !== ME) names.add(u);
  return [...names].filter((u) => personState(u) !== null).sort((a, b) => a.localeCompare(b));
}

// We are on our way into a call of group `id`. `ringing`: one we start (else we get into a
// running one, where only those believed in it have a place). A way in that found the call
// over and starts a fresh one begins again: nothing said of the old one holds.
function peopleStarting(id, ringing) {
  if (ringing && !folk.ringing) {
    folk.asked = false;
    folk.who.clear();
  }
  folk.ringing = ringing;
  peopleGroup(id);
}

// The call screen shows people: a group call, unless it is only ringing at us (that is
// about the group, as a 1:1 ring is about the caller).
const peopleShown = () => callUi.group && !!callUi.mode && callUi.mode !== 'incoming';

// From 90's groupPeerChanged: somebody came, left, dropped or declined.
function personChanged(p) {
  if (!peopleShown()) return; // a word that was still on its way when the call ended
  const u = p.username;
  if (p.kind === 'peer_connected') {
    folk.gone.delete(u);
    const w = folk.who.get(u) || { gain: 100, silenced: false };
    folk.who.set(u, { ...w, state: 'in' });
  } else {
    folk.speaking.delete(u);
    const wasIn = callUi.everPeers.has(u);
    if (p.kind === 'peer_declined') personGone(u, wasIn ? 'left' : p.busy ? 'busy' : 'declined');
    else if (p.reason === 'left') personGone(u, 'left');
    else if (p.reason === 'lost') personGone(u, 'lost');
    // Without a reason (group sharing off) or "dropped": the shell knows whether it is
    // bringing them back.
    else if (!gshare.away.has(u)) folk.who.set(u, { gain: 100, silenced: false, ...folk.who.get(u), state: 'reconnecting' });
  }
  pullPeopleSoon();
}

function personGone(u, word) {
  folk.who.delete(u);
  folk.gone.set(u, { word, until: Date.now() + GONE_MS });
  armGone();
}
function armGone() {
  clearTimeout(folk.goneTimer);
  if (!folk.gone.size) return;
  const next = Math.min(...[...folk.gone.values()].map((g) => g.until));
  folk.goneTimer = setTimeout(() => {
    const now = Date.now();
    for (const [u, g] of [...folk.gone]) if (g.until <= now) folk.gone.delete(u);
    paintMembers();
    armGone();
  }, Math.max(50, next - Date.now()));
}

// The shell's `speaking`: a change, never a level.
function peopleSpeaking(p) {
  const u = p.me ? ME : p.username;
  if (!u) return;
  groupTouch('speak:' + u);
  if (p.on) folk.speaking.add(u); else folk.speaking.delete(u);
  paintSpeaking(u);
}

// ── What the shell has ───────────────────────────────────────────────────────────────
function pullPeopleSoon(ms = 120) {
  clearTimeout(folk.pullTimer);
  folk.pullTimer = setTimeout(pullPeople, ms);
}
async function pullPeople() {
  // (With the call in its own window that page asks; this one asks again when it is back.)
  if (!peopleShown() || callUi.away) return;
  const asked = gshare.tick;
  let st = null;
  try { st = await invoke('call_status'); } catch (_) { /* asked again below */ }
  if (!peopleShown() || callUi.away) return;
  const g = st && (st.group_active || st.group_claiming);
  if (g) {
    peopleGroup(g.group_id);
    if (Array.isArray(g.members)) peopleFromStatus(g, asked);
  }
  // (No call there yet: it is being set up.)
  if (!folk.asked || !g) pullPeopleSoon(PEOPLE_POLL_MS);
}

// `asked` as in 90's resync: what an event said since the answer was taken stands.
function peopleFromStatus(g, asked) {
  folk.asked = true;
  const listed = new Set();
  for (const m of g.members) {
    if (!m || !m.username) continue;
    listed.add(m.username);
    const was = folk.who.get(m.username);
    const kept = groupTouchedSince('peer:' + m.username, asked);
    if (kept && !was) continue;
    const state = kept ? was.state : m.state;
    // A level just moved here is newer than the answer too.
    const level = was && groupTouchedSince('level:' + m.username, asked) ? was : m;
    folk.who.set(m.username, { state, gain: level.gain, silenced: !!level.silenced,
      since: was && was.state === state ? was.since : Date.now() });
    if (!kept) {
      folk.gone.delete(m.username); // on their way (back) in after all
      // Heard, and no event of it reached this page (it was loading): in the call.
      if (m.state === 'in') { callUi.peers.add(m.username); callUi.everPeers.add(m.username); }
    }
    if (!groupTouchedSince('speak:' + m.username, asked)) setSpeaking(m.username, !!m.speaking);
  }
  if (!groupTouchedSince('speak:' + ME, asked)) setSpeaking(ME, !!g.speaking);
  for (const [u, w] of [...folk.who]) {
    if (listed.has(u) || groupTouchedSince('peer:' + u, asked)) continue;
    folk.who.delete(u);
    if (w.state === 'ringing' && callUi.mode === 'connected') personGone(u, 'no answer');
  }
  paintMembers();
  // Somebody is still on their way, or on their way back: how that ends may be no event.
  if ([...folk.who.values()].some((w) => w.state !== 'in' && !stuck(w))) pullPeopleSoon(PEOPLE_POLL_MS);
}
function setSpeaking(u, on) {
  if (on) folk.speaking.add(u); else folk.speaking.delete(u);
}

// The listener's own level for somebody, moved in a menu here: their tile says so at once.
function personLevel(u, change) {
  const w = folk.who.get(u);
  if (!w) return;
  Object.assign(w, change);
  groupTouch('level:' + u);
  paintMembers();
}

// ── The tiles ────────────────────────────────────────────────────────────────────────
// Built once per person and kept while they are shown: a menu, a long press or the ring's
// transition survives whatever else is repainted.
function buildPerson(u) {
  const el = document.createElement('div');
  el.className = 'pt';
  el.dataset.person = u === ME ? '' : u;
  el.tabIndex = 0;
  el.setAttribute('role', 'button');
  el.setAttribute('aria-haspopup', 'menu');
  el.innerHTML = '<span class="pt-face"><span class="avatar pt-av"></span>'
    + `<span class="pt-mic" hidden>${icon('micoff')}</span></span>`
    + '<span class="pt-words"><span class="pt-name"></span><span class="pt-mark" hidden></span></span>'
    + '<span class="pt-vol" hidden></span>'
    + `<button class="cv-ctl pt-menu" type="button" tabindex="-1" aria-label="Options">${icon('dots')}</button>`;
  const t = { u, el, face: undefined, geo: '', shape: '', anim: null,
    av: $('.pt-av', el), mic: $('.pt-mic', el), name: $('.pt-name', el), mark: $('.pt-mark', el), vol: $('.pt-vol', el) };
  if (u === ME) { el.classList.add('pt-me'); $('#call-people').insertBefore(el, $('#people-hint')); }
  else {
    t.li = document.createElement('li');
    t.li.appendChild(el);
    $('#call-members').appendChild(t.li);
  }
  wirePerson(t);
  folk.tiles.set(u, t);
  return t;
}
function dropPerson(t) {
  if (volState.open === personMenuKey(t.u)) closeVolMenu();
  if (t.anim) t.anim.cancel();
  (t.li || t.el).remove();
  folk.tiles.delete(t.u);
}

// What is written on somebody's tile besides their name.
const WORDS = {
  reconnecting: 'reconnecting…', ringing: 'ringing…', connecting: 'connecting…', left: 'left',
  lost: 'lost connection', declined: 'declined', busy: 'busy', 'no answer': 'no answer',
};
function personMark(u, state) {
  if (WORDS[state]) return { text: WORDS[state], cls: COMING.includes(state) ? 'coming' : state === 'reconnecting' ? 'away' : 'gone' };
  if (u === ME) return callUi.screenOn ? { text: 'sharing', cls: 'live' } : null;
  if (gshare.ready && gshare.caps.get(u) === false) return { text: "can't see shares (update)", cls: 'old' };
  if (streamByKey(memberKey(u, 'screen'))) return { text: 'sharing', cls: 'live' };
  return null;
}

// Every tile as things stand: called on every change (from 80, 89 and 90 too), writes only
// what differs, and lays the stage out again when somebody came or went.
function paintMembers() {
  const show = peopleShown();
  const names = show ? [...peopleNow(), ME] : [];
  $('#call-members').hidden = names.length < 2;
  let moved = false;
  for (const t of [...folk.tiles.values()]) if (!names.includes(t.u)) { dropPerson(t); moved = true; }
  for (const u of names) {
    if (!folk.tiles.has(u)) { buildPerson(u); moved = true; }
    paintPerson(folk.tiles.get(u));
  }
  // In the order they are shown, for a keyboard and a screen reader too.
  names.forEach((u, i) => {
    const { li } = folk.tiles.get(u);
    const at = $('#call-members').children[i];
    if (li && at !== li) $('#call-members').insertBefore(li, at || null);
  });
  paintMiniFaces();
  if (moved && callUi.mode && !callUi.away) layoutStage(true);
}

function paintPerson(t) {
  const { u, el } = t;
  const name = u === ME ? 'You' : u;
  const face = folk.faces.get(u) || null;
  if (t.face !== face) {
    t.face = face;
    setAvatarEl(t.av, face, u === ME ? folk.me || 'You' : u, false);
    el.style.setProperty('--av-h', hue(u === ME ? folk.me || 'You' : u));
  }
  setText(t.name, name);
  const state = personState(u);
  const mark = personMark(u, state);
  const said = mark ? mark.cls + mark.text : '';
  if (t.said !== said) {
    t.said = said;
    t.mark.hidden = !mark;
    t.mark.innerHTML = !mark ? '' : (mark.cls === 'away' ? '<span class="spinner-sm"></span>' : mark.cls === 'live' ? icon('screen') : '')
      + `<span>${escapeHtml(mark.text)}</span>`;
    for (const c of ['coming', 'away', 'gone', 'old', 'live']) el.classList.toggle(`pt-${c}`, !!mark && mark.cls === c);
  }
  el.classList.toggle('pt-dim', state !== 'in');
  // Their microphone, when their device says (an older version does not: nothing is shown).
  const muted = u === ME ? callUi.muted : memberMuted(u);
  t.mic.hidden = !(muted && state === 'in');
  el.classList.toggle('pt-muted', !t.mic.hidden);
  // How they are played here: silenced, or at another level than they send.
  const w = folk.who.get(u);
  const level = u === ME || !w ? '' : w.silenced ? 'off' : w.gain !== 100 ? `${w.gain}%` : '';
  t.vol.hidden = !level;
  if (t.vol.dataset.is !== level) {
    t.vol.dataset.is = level;
    t.vol.classList.toggle('off', level === 'off');
    t.vol.innerHTML = icon(level === 'off' ? 'voloff' : 'vol');
    t.vol.dataset.level = level === 'off' ? 'muted for you' : level;
  }
  const about = [name, mark && mark.text, muted && 'microphone muted', level === 'off' ? 'muted for you' : level && `played at ${level}`]
    .filter(Boolean).join(', ');
  if (el.getAttribute('aria-label') !== about) { el.setAttribute('aria-label', about); el.title = about; }
  paintSpeaking(u);
}

function paintSpeaking(u) {
  const t = folk.tiles.get(u);
  const on = folk.speaking.has(u) && personState(u) === 'in' && !(u === ME && callUi.muted);
  if (t) t.el.classList.toggle('speaking', on);
  const face = [...$('#cm-faces').children].find((f) => f.dataset.person === u);
  if (face) face.classList.toggle('speaking', on);
}

// The corner bubble's stand-in for a picture: the others' faces, those in the call first,
// four of them at most (the last place says how many more).
const MINI_FACES = 4;
function paintMiniFaces() {
  const box = $('#cm-faces');
  const others = peopleShown() ? peopleNow().filter((u) => personState(u) === 'in' || personState(u) === 'reconnecting') : [];
  const shown = others.length > MINI_FACES ? others.slice(0, MINI_FACES - 1) : others;
  const more = others.length - shown.length;
  const sig = JSON.stringify([shown, more, shown.map((u) => !!folk.faces.get(u))]);
  if (box.dataset.sig !== sig) {
    box.dataset.sig = sig;
    box.innerHTML = '';
    for (const u of shown) {
      const f = document.createElement('span');
      f.className = 'avatar';
      f.dataset.person = u;
      setAvatarEl(f, folk.faces.get(u), u, false);
      f.insertAdjacentHTML('beforeend', `<span class="cm-mic" hidden>${icon('micoff')}</span>`);
      box.appendChild(f);
    }
    if (more) {
      const f = document.createElement('span');
      f.className = 'cm-more';
      f.textContent = `+${more}`;
      box.appendChild(f);
    }
  }
  for (const f of box.children) {
    if (!f.dataset.person) continue;
    const here = personState(f.dataset.person) === 'in';
    f.classList.toggle('cm-dim', !here);
    $('.cm-mic', f).hidden = !(here && memberMuted(f.dataset.person));
  }
  for (const u of shown) paintSpeaking(u);
  miniFaces();
}
// Faces in the bubble while it has no picture to show; with nobody there, the group's letter.
function miniFaces() {
  const on = !!$('#cm-faces').children.length && callUi.group;
  const pic = [...vtiles.values()].some((t) => t.live && isRemoteStream(t.key));
  $('#cm-faces').hidden = !on || pic;
  $('#cm-avatar').hidden = on || pic;
  if (callUi.group) miniMuted(pic);
}
// With a picture in the bubble there are no faces to carry it: who is muted, by name, or how
// many are, where a 1:1 call's bubble says "Muted" (92-callmute.js).
function miniMuted(pic) {
  const who = pic && peopleShown() ? peopleNow().filter((u) => personState(u) === 'in' && memberMuted(u)) : [];
  const el = $('#cm-muted');
  el.hidden = !who.length;
  if (!who.length) return;
  setText(el.lastElementChild, who.length === 1 ? who[0] : `${who.length} muted`);
  el.title = `${who.join(', ')} ${who.length === 1 ? 'is' : 'are'} muted`;
}

// ── Where they go ────────────────────────────────────────────────────────────────────
const PT_GAP = 10;
// A person's tile in the grid: no wider than a 16:9 card, taller than wide only on a screen
// that is, and never so large that two people fill a big monitor.
const GRID_SHAPE = { min: 0.82, wideMin: 1.2, max: 16 / 9, maxW: 620, maxH: 400 };
// The grid again in what a share leaves of the screen: as wide as the room allows.
const ASIDE_SHAPE = { min: 0.82, max: 2.4, maxW: 260, maxH: 170 };
// Beside a share: a row of face and name; without room for names, faces alone.
const ASIDE_ROW_W = 158, ASIDE_ROW_H = 58, ASIDE_MIN_H = 41;
// Under it: the same row, a face over its name, or the face alone.
const UNDER_ROW_W = 128, UNDER_COL_W = 68, UNDER_COL_H = 84, UNDER_FACE = 50;

// The arrangement of `n` tiles in w×h that makes them largest.
function packPeople(n, w, h, shape, gap) {
  let best = null;
  const min = w > h && shape.wideMin ? shape.wideMin : shape.min;
  for (let cols = 1; cols <= n; cols++) {
    const rows = Math.ceil(n / cols);
    const cw = (w - gap * (cols - 1)) / cols, ch = (h - gap * (rows - 1)) / rows;
    if (cw <= 0 || ch <= 0) continue;
    const tw = Math.min(cw, ch * shape.max, shape.maxW);
    const th = Math.min(ch, tw / min, shape.maxH);
    // Of two alike, the one with fewer empty places in its last row.
    const score = tw * th * (1 - 0.04 * (cols * rows - n));
    if (!best || score > best.score) best = { cols, rows, w: Math.floor(tw), h: Math.floor(th), score };
  }
  return best;
}

// `n` boxes in rows of `cols`, centred in the area — a short last row under the middle.
function rowsOf(n, { cols, rows, w, h }, area, gap) {
  const boxes = [];
  const top = area.y + (area.h - rows * h - (rows - 1) * gap) / 2;
  for (let i = 0; i < n; i++) {
    const row = Math.floor(i / cols);
    const inRow = Math.min(cols, n - row * cols);
    const left = area.x + (area.w - inRow * w - (inRow - 1) * gap) / 2;
    boxes.push({ x: Math.round(left + (i % cols) * (w + gap)), y: Math.round(top + row * (h + gap)), w, h });
  }
  return boxes;
}

// From layoutStage, before the streams are placed: a share of aspect `a` has the stage in a
// W×H room, `thumbH` of it wanted for thumbnails under the picture. Where the people go so
// that the picture stays as large as it can — beside it or under it — and the room left for
// the streams, which start at the room's top left either way. Null: nobody to place (or no
// room at all: they are the row of faces over the picture).
function peopleAside(W, H, a, maxW, thumbH) {
  const n = folk.tiles.size;
  if (!peopleShown() || !n) return null;
  const pic = (w, h) => Math.max(0, Math.min(w, maxW, h * a));
  let best = null;
  const weigh = (side, need, cols, named) => {
    const w = side === 'beside' ? W - need - PT_GAP : W;
    const h = (side === 'under' ? H - need - PT_GAP : H) - thumbH;
    if (w < 140 || h < 90) return;
    const pw = pic(w, h);
    // Names are worth a somewhat smaller picture.
    const score = pw * (named ? 1 : 0.93);
    if (!best || score > best.score + 0.5) best = { side, need, cols, rows: Math.ceil(n / cols), named, pw, score };
  };
  // (More columns than two only on a stage much wider than high: a phone held sideways.)
  for (const cols of [1, 2, 3, 4]) {
    const rows = Math.ceil(n / cols);
    if (cols > n || (cols > 2 && W < 2.5 * H)) break;
    if ((H - (rows - 1) * PT_GAP) / rows < ASIDE_MIN_H) continue;
    weigh('beside', cols * ASIDE_ROW_W + (cols - 1) * PT_GAP, cols, true);
    weigh('beside', cols * UNDER_FACE + (cols - 1) * PT_GAP, cols, false);
  }
  for (const rows of [1, 2]) {
    const cols = Math.ceil(n / rows);
    const cw = (W - (cols - 1) * PT_GAP) / cols;
    const tall = (h) => rows * h + (rows - 1) * PT_GAP;
    if (cw >= UNDER_ROW_W) weigh('under', tall(ASIDE_ROW_H - 4), cols, true);
    else if (cw >= UNDER_COL_W) weigh('under', tall(UNDER_COL_H), cols, true);
    if (cw >= ASIDE_MIN_H) weigh('under', tall(UNDER_FACE), cols, false);
  }
  if (!best) return null;
  const { side, need, pw } = best;
  const ph = pw / a;
  // What the picture cannot use is the people's: a share across a phone held upright has
  // half the screen under it, and there they get their grid back.
  if (side === 'under') {
    const free = Math.floor(H - thumbH - ph - PT_GAP);
    const h = Math.max(need, Math.min(free, 3 * 150));
    const area = { x: 0, y: H - h, w: W, h };
    const grid = h > need * 1.4 && packPeople(n, W, h, ASIDE_SHAPE, PT_GAP);
    const fit = grid && grid.h >= UNDER_COL_H ? grid : under(n, best.cols, W, need, best.rows, best.named);
    return { side, w: W, h: H - h - PT_GAP, area, fit, thumbH };
  }
  const free = Math.floor(W - pw - PT_GAP);
  const w = Math.max(need, Math.min(free, best.cols * 230));
  const grid = w > need * 1.5 && packPeople(n, w, H, ASIDE_SHAPE, PT_GAP);
  const fit = grid && grid.h >= UNDER_COL_H ? grid
    : { cols: best.cols, rows: best.rows, w: best.named ? Math.min(230, Math.floor((w - (best.cols - 1) * PT_GAP) / best.cols)) : UNDER_FACE,
      h: Math.floor(Math.min(best.named ? ASIDE_ROW_H : UNDER_FACE, (H - (best.rows - 1) * PT_GAP) / best.rows)) };
  return { side, w: W - w - PT_GAP, h: H, area: { x: W - w, y: 0, w, h: H }, fit, thumbH };
}
function under(n, cols, W, need, rows, named) {
  const w = Math.floor((W - (cols - 1) * PT_GAP) / cols);
  return { cols, rows, w: named ? Math.min(w, w >= UNDER_ROW_W ? 200 : 110) : Math.min(w, UNDER_FACE),
    h: Math.floor((need - (rows - 1) * PT_GAP) / rows) };
}

// From layoutStage, once the streams are placed: the people's turn. `aside`: the plan
// above, or null; `covered`: a stream has the stage; `boxes`: where the streams went.
function layoutPeople(mode, covered, aside, boxes, motion) {
  const P = $('#call-people');
  const on = peopleShown() && mode !== 'bubble' && !callUi.away;
  $('#callui').classList.toggle('folk', on);
  // Over a stage that is the whole window (or one with no room beside it), faces only.
  const over = covered && (mode === 'window' || mode === 'full' || !aside);
  const as = !on || (covered && !over && !aside) ? '' : over ? 'pill' : covered ? 'aside' : 'grid';
  P.hidden = !as;
  folk.as = as;
  if (!as) return;
  const order = [...folk.tiles.values()].sort((a, b) => (a.u === ME) - (b.u === ME) || a.u.localeCompare(b.u));
  // A window too small even for the grid has the faces instead.
  const faces = () => {
    P.dataset.as = folk.as = 'pill';
    P.classList.toggle('over-full', mode === 'full');
    for (const t of order) { setShape(t, 'mini', 32); t.geo = ''; for (const k of ['left', 'top', 'width', 'height']) t.el.style[k] = ''; }
  };
  const first = new Map();
  if (motion) for (const t of folk.tiles.values()) if (t.geo) first.set(t, t.el.getBoundingClientRect());
  if (as === 'pill') { faces(); return; }
  if (P.dataset.as !== as) P.dataset.as = as;
  P.classList.remove('over-full');
  const cs = getComputedStyle(P);
  const pl = parseFloat(cs.paddingLeft) || 0, pt = parseFloat(cs.paddingTop) || 0;
  const W = Math.max(0, P.clientWidth - pl - (parseFloat(cs.paddingRight) || 0));
  const H = Math.max(0, P.clientHeight - pt - (parseFloat(cs.paddingBottom) || 0));
  let area, fit;
  if (as === 'aside') {
    area = aside.area;
    fit = aside.fit;
  } else {
    area = gridArea(mode, W, H, pl, pt, boxes);
    fit = packPeople(order.length, area.w, area.h, GRID_SHAPE, area.w < 500 ? PT_GAP : PT_GAP + 2);
  }
  if (!fit || fit.h < 36 || fit.w < 36) { faces(); return; }
  const gap = as === 'aside' || area.w < 500 ? PT_GAP : PT_GAP + 2;
  const at = rowsOf(order.length, fit, { ...area, x: area.x + pl, y: area.y + pt }, gap);
  order.forEach((t, i) => placePerson(t, at[i]));
  if (motion) for (const t of order) glide(t, first.get(t));
}

// The room the grid has: all of the stage above our own thumbnails, and in a call's own
// window clear of its header and its floating bar.
function gridArea(mode, W, H, pl, pt, boxes) {
  const area = { x: 0, y: 0, w: W, h: H };
  if (mode === 'window') {
    const s = safeInsets();
    const short = H < 420;
    area.x = 16 + s.left; area.w = W - 32 - s.left - s.right;
    area.y = (short ? 46 : 64) + s.top;
    area.h = H - area.y - (short ? CALLWIN_BAR_ROOM_SHORT : CALLWIN_BAR_ROOM) - 10 - s.bottom;
  }
  let top = Infinity;
  for (const b of boxes.values()) top = Math.min(top, b.y - pt);
  if (top < area.y + area.h) area.h = Math.max(60, top - PT_GAP - area.y);
  // One line under the tiles says what the call is; in a small room it would cost too much.
  const hint = $('#people-hint');
  const shares = boxes.size > 0;
  const alone = folk.tiles.size < 2 && callUi.mode === 'connected';
  setText(hint, alone ? "You're the only one here"
    : area.w < 420 ? 'End-to-end encrypted · no IP shared' : 'End-to-end encrypted · routed through your relay · no IP shared');
  hint.hidden = (area.h < 300 || shares) && !alone;
  if (!hint.hidden) {
    area.h -= 26;
    hint.style.top = `${Math.round(pt + area.y + area.h + 8)}px`;
  }
  return area;
}

// A tile's inner layout goes by its box: a card, a low card, a face beside its name, a face
// over its name, or the face alone. (Beside a share a tile may be wider than a card.)
function placePerson(t, b) {
  const s = t.el.style;
  t.el.classList.toggle('pt-tight', b.w < 180);
  const geo = `${b.x},${b.y},${b.w},${b.h}`;
  if (t.geo !== geo) {
    t.geo = geo;
    s.left = `${b.x}px`; s.top = `${b.y}px`; s.width = `${b.w}px`; s.height = `${b.h}px`;
  }
  // (A card keeps room for a word between the face and the name in its corner; a low one has
  // both under the face instead.)
  if (b.h >= 170 && b.w >= 120) setShape(t, 'card', Math.round(Math.min(b.h * 0.46, b.h - 104, b.w * 0.46, 120)));
  else if (b.h >= 100 && b.w >= 90) setShape(t, 'snug', Math.round(Math.min(b.h - 60, b.w * 0.5, 76)));
  else if (b.w >= 120) setShape(t, 'row', Math.max(28, Math.min(40, Math.round(b.h * 0.62))));
  else if (b.h >= 70 && b.w >= UNDER_COL_W - 2) setShape(t, 'col', b.h >= 80 ? 38 : 34);
  else setShape(t, 'mini', Math.max(32, Math.min(44, Math.round(Math.min(b.w, b.h) - 10))));
}
function setShape(t, shape, face) {
  if (t.shape !== shape) {
    if (t.shape) t.el.classList.remove(`pt-${t.shape}`);
    t.el.classList.add(`pt-${shape}`);
    t.shape = shape;
  }
  if (t.size !== face) { t.size = face; t.el.style.setProperty('--pa', `${face}px`); }
}

// From where it was to where it is (as 86's placeTiles moves the streams).
function glide(t, from) {
  if (t.anim) { t.anim.cancel(); t.anim = null; }
  const b = t.el.getBoundingClientRect();
  if (!b.width || !b.height) return;
  if (!from || !from.width) {
    t.anim = t.el.animate([{ opacity: 0, transform: 'scale(.94)' }, { opacity: 1, transform: 'none' }], { duration: 160, easing: 'ease-out' });
    return;
  }
  const dx = from.left - b.left, dy = from.top - b.top, sx = from.width / b.width, sy = from.height / b.height;
  if (Math.abs(dx) < 0.5 && Math.abs(dy) < 0.5 && Math.abs(sx - 1) < 0.005 && Math.abs(sy - 1) < 0.005) return;
  t.anim = t.el.animate([{ transform: `translate(${dx}px, ${dy}px) scale(${sx}, ${sy})` }, { transform: 'none' }],
    { duration: SWAP_MS, easing: 'cubic-bezier(.2, .8, .25, 1)' });
}

// With no stream up the stage's own element has no size to watch: the people's does.
if (typeof ResizeObserver === 'function') {
  new ResizeObserver(() => { if (folk.as && $('#call-video').hidden) layoutStage(false); }).observe($('#call-people'));
}

// ── Call end ─────────────────────────────────────────────────────────────────────────
// From 89's resetGroupStage: nobody of this call is carried into the next.
function resetPeople() {
  clearTimeout(folk.pullTimer);
  clearTimeout(folk.goneTimer);
  folk.groupId = null;
  folk.asked = false;
  folk.ringing = false;
  for (const m of [folk.faces, folk.who, folk.speaking, folk.gone]) m.clear();
  paintMembers();
}
