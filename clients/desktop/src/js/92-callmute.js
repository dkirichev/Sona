// ═══════════════════════════════════════════════════════════════════════════════
// Who else in the call is muted, and saying so where they are shown.
//
// The shell knows it from the peers' own voice (src-tauri/src/call/peer_mic.rs) and tells
// both of the app's windows: a `peer_muted` event at every change, and `peer_muted` in
// `call_status` for a page that was not there. Three answers, not two: muted, not muted,
// and not known (`null`, or a member who is not listed) — a peer on an older version never
// says. Only "muted" is ever shown.
//
// A 1:1 call shows it on the avatar card, over the other person's video wherever that is
// (the stage, fullscreen, the call's own window), on their tiles' name tags, and in the
// corner bubble and card. A group call's members: `memberMuted(username)`.
// ═══════════════════════════════════════════════════════════════════════════════
const callMics = {
  one: null, // the 1:1 peer: true | false | null
  members: new Map(), // a group call's: username → true | false; not in it: not known
  tick: 0, // counts events, so that an answer asked for before one does not undo it
};
const memberMuted = (username) => callMics.members.get(username) === true;

// `peer_muted`, from either kind of call. (One that comes while the page does not yet know
// which call is up — it is asking — is not kept, only counted: see resyncPeerMuted.)
function peerMuted(p) {
  callMics.tick++;
  if (!!p.username !== !!callUi.group) return;
  const known = typeof p.muted === 'boolean';
  if (!p.username) callMics.one = known ? p.muted : null;
  else if (known) callMics.members.set(p.username, p.muted);
  else callMics.members.delete(p.username);
  paintPeerMuted();
}

// What `call_status` says, asked for when `callMics.tick` was `asked`. `call`: its `active`,
// `reconnecting` or `group_active`. An event since then may be newer than the answer or
// older, so the answer is not believed: asked again until none came between.
async function resyncPeerMuted(call, asked) {
  for (let again = 0; call; again++) {
    if (asked === callMics.tick) {
      const said = call.peer_muted;
      if (callUi.group) callMics.members = new Map(Object.entries(said || {}));
      else callMics.one = typeof said === 'boolean' ? said : null;
      paintPeerMuted();
      return;
    }
    if (again === 5) return; // the next event says it anyway
    asked = callMics.tick;
    let st = null;
    try { st = await invoke('call_status'); } catch (_) { return; }
    if (!st || !callUi.mode) return;
    call = callUi.group ? st.group_active : st.active || st.reconnecting;
  }
}

function resetPeerMuted() {
  callMics.tick++;
  callMics.one = null;
  callMics.members = new Map();
  paintPeerMuted();
}

// Over a picture being watched with nobody touching the controls (they fade: 91-callwin.js)
// it is only the crossed microphone — a share with its sharer muted may run for hours — but
// a mute pressed just then is said in words first.
const MUTED_NEWS_MS = 5000;
let mutedNewsTimer = 0;
function mutedNews() {
  clearTimeout(mutedNewsTimer);
  $('#callui').classList.add('muted-news');
  mutedNewsTimer = setTimeout(() => $('#callui').classList.remove('muted-news'), MUTED_NEWS_MS);
}

function paintPeerMuted() {
  const up = callUi.mode === 'connected' || callUi.reconnecting;
  const on = !callUi.group && !!up && callMics.one === true;
  for (const id of ['#callui', '#call-video', '#callmini']) $(id).classList.toggle('peer-muted', on);
  if (on && $('#call-mutednote').hidden) mutedNews();
  $('#call-mutednote').hidden = !on;
  // (Written only when it changes: the note is announced to a screen reader.)
  for (const el of $$('.muted-note .mn-name')) {
    if (on && el.textContent !== callUi.username) el.textContent = callUi.username;
  }
  $('#call-avmuted').hidden = !on;
  $('#cm-muted').hidden = !on; // (a group call's says who: 92-people.js, below)
  $('#cm-muted').lastElementChild.textContent = 'Muted';
  $('#cm-muted').title = '';
  $('#cm-awaymuted').hidden = !on;
  if (callUi.group) paintMembers();
}
