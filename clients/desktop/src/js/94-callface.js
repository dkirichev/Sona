// ═══════════════════════════════════════════════════════════════════════════════
// The other person in a 1:1 call, wherever the call is on screen (the call screen, its bar,
// the corner bubble, the card of a call in its own window): the picture and the name this
// device has for them, and a green ring while they are speaking. And the call folding into
// its corner and growing out of it again.
// ═══════════════════════════════════════════════════════════════════════════════
const callFace = { username: null, display: null, avatar: null, asking: null };

// The name to show for whom we are in a call with: the user's own for a contact, else the
// username; a group's name. (`callUi.username` is what the shell is told.)
const callWho = () => (!callUi.group && callFace.username === callUi.username && callFace.display) || callUi.username;

const CALL_AVATARS = ['#call-avatar', '#cm-avatar', '#call-baravatar', '#cm-awayav'];

// From paintCallId (80), with the name to show.
function paintCallFace(name) {
  const u = callUi.group ? null : callUi.username;
  if (u && callFace.username !== u) askCallFace(u);
  const known = !!u && callFace.username === u;
  for (const id of CALL_AVATARS) setAvatarEl($(id), known ? callFace.avatar : null, name, false, u || name);
  setText($('#call-idlename'), u ? name : '');
}

function callFaceKnown(c) {
  Object.assign(callFace, { username: c.username, display: c.display || c.username, avatar: c.avatar || null });
}

function askCallFace(username) {
  if (callFace.asking === username) return;
  callFace.asking = username;
  invoke('call_face', { username }).then((f) => {
    if (!f || callUi.group || callUi.username !== username) return;
    callFaceKnown({ username, ...f });
    paintCallId();
    paintPeerMuted(); // "… is muted" by the same name
    paintTileLabels(stageFocus.key);
  }).catch(() => {}) // the initial does (locked, while it rings)
    .finally(() => { if (callFace.asking === username) callFace.asking = null; });
}

// The shell's `speaking` of a 1:1 call: a change, never a level.
function peerSpeaking(on) {
  const now = on && callUi.mode === 'connected' && !callUi.reconnecting;
  for (const id of ['#callui', '#call-video', '#callmini']) $(id).classList.toggle('peer-speaking', now);
}

function resetCallFace() {
  peerSpeaking(false);
  Object.assign(callFace, { username: null, display: null, avatar: null, asking: null });
  // No picture of anybody stays in the page after the call (a lock ends it too).
  for (const el of [...CALL_AVATARS.map((id) => $(id)), vtiles.get('peer:avatar').avatar]) el.textContent = '';
  setText($('#call-idlename'), '');
}

// ── Into the corner and out of it ────────────────────────────────────────────────────
// By the user's own hand only: a call that ends, locks or moves to its window just goes.
const FOLD_MS = 200;
function foldCall(on) {
  const small = $('#callmini'), big = $('#callui');
  const from = on || small.hidden ? null : small.getBoundingClientRect();
  setCollapsed(on);
  if (!callUi.mode || callUi.away || callUi.collapsed !== on) return;
  if (!on) {
    growFrom(big, from, { ms: FOLD_MS });
    return;
  }
  // The bubble has its place by a transform of its own: it comes into it from the middle of
  // the window, larger, and is there.
  const own = small.style.transform, r = small.getBoundingClientRect();
  if (!own || !r.width) return;
  const x = (window.innerWidth - r.width) / 2, y = (window.innerHeight - r.height) / 2;
  const part = (a, b) => Math.round(a + (b - a) * 0.4); // most of the way already
  moveOnce(small, [
    { opacity: 0, transform: `translate(${part(r.left, x)}px, ${part(r.top, y)}px) scale(1.6)` },
    { opacity: 1, transform: own },
  ], FOLD_MS);
}
