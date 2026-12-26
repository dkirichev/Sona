// ═══════════════════════════════════════════════════════════════════════════════
// Watching in a call: one camera or screen at a time, and only when asked for, in a group as
// in a 1:1 call (where it is the other person's). Everybody hears that a camera is on or a
// screen is shared (89-groupstage.js) and has a box for it (93-boxes.js), and nobody's stage is
// taken: a click on the box puts that one on it, another switches, "Stop watching" brings the
// people back.
//
// What this device watches is the shell's to know (`watching`: the event, `call_status`),
// so it holds in every window, over a reload and while a member's connection is being
// brought back. A click is shown at once and the shell asked; what it says stands.
// ═══════════════════════════════════════════════════════════════════════════════
const watch = {
  key: null, // the watched stream's key (89's memberKey), or null
  asks: 0, // our requests, counted: only the last one's answer matters
  waiting: 0, // requests the shell has not answered yet
  heard: null, // the last `watching` event that came meanwhile
  told: new Map(), // stream key → the `since` it was announced with
  news: null, // the stream the line on screen is about
  from: null, // stream key → where it was on screen as what is watched changes (86, 92)
  rests: false, // the watched camera is not sent for the moment: the phone is put away
};
const watchKeyOf = (w) => (!w ? null : !callUi.group ? (w.stream ? `peer:${w.stream}` : null)
  : w.username ? memberKey(w.username, w.stream || 'screen') : null);
const memberOfKey = (key) => key.slice(1, key.lastIndexOf(':'));
// The stream is on.
const keyOn = (key) => (callUi.group ? !!streamByKey(key) : !!vtiles.get(key) && vtiles.get(key).live);

function askShell(key) {
  if (!callUi.group) return invoke('call_watch', { stream: key ? kindOfKey(key) : null });
  return invoke('group_call_watch', key ? { username: memberOfKey(key), stream: kindOfKey(key) } : { username: null });
}

// Watch `kind` ('camera' | 'screen') of a member; without one, stop watching.
const watchStream = (username, kind) => watchKey(username ? memberKey(username, kind) : null);

async function watchKey(key) {
  const was = watch.key, { group } = callUi;
  const n = ++watch.asks;
  watch.waiting++;
  // A picture asked for from the corner bubble, or from under our own on the stage.
  if (key) stageFocus.pick = null;
  setWatch(key);
  let now = null, failed = null;
  try { now = await askShell(key); }
  catch (e) { failed = e; }
  watch.waiting--;
  if (n !== watch.asks || callUi.group !== group || !callUi.mode) return;
  const heard = watch.heard;
  watch.heard = null;
  groupTouch('watch');
  if (failed) {
    // It ended as it was clicked, or there is no call: nothing changed.
    toast(say(failed), 'err');
    setWatch(was && keyOn(was) ? was : null);
  } else setWatch(watchKeyOf(now));
  // What came between says something else than the answer, or there was none: ask.
  if (failed || (heard && watchKeyOf(heard) !== watchKeyOf(now))) (group ? groupResync : peerTracksNow)();
}

// The shell's `watching`: at every change, our own request's too.
function watchSaid(p) {
  if (watch.rests) return; // (our own word for it; it is still the one that is watched)
  groupTouch('watch');
  if (watch.waiting) { watch.heard = p; return; } // (the answer to the last request decides)
  setWatch(watchKeyOf(p));
}

// The stage follows: the watched stream has it, fullscreen goes from one to the next, and
// with nothing watched the people are back.
function setWatch(key) {
  if (watch.key === key) { watchShow(); return; }
  const was = watch.key;
  // From the box it was to the stage, and back: each grows out of where it is now.
  watch.from = new Map();
  for (const k of [was, key]) {
    const el = k && !callUi.collapsed && streamEl(k);
    if (el) watch.from.set(k, el.getBoundingClientRect());
  }
  watch.key = key;
  if (stageFocus.pick === was) stageFocus.pick = null; // (one of ours that was picked stays: only a click takes the stage)
  if (volState.fullscreen && (key || volState.fullscreen === was)) volState.fullscreen = key && keyOn(key) ? key : null;
  if (!callUi.group) peerWatchChanged();
  watchShow();
  paintMembers();
  layoutStage(true);
  watch.from = null;
}

// The one tile a member's stream has here: the watched one's, while it is on, in the window
// that shows the call.
function watchShow() {
  let changed = false;
  for (const t of [...vtiles.values()]) {
    if (t.owner === 'member' && (t.key !== watch.key || callUi.away || !streamByKey(t.key))) { dropTile(t); changed = true; }
  }
  const s = !callUi.away && watch.key && streamByKey(watch.key);
  if (s && !vtiles.has(s.key)) { bindStream(s); changed = true; }
  if (changed) layoutStage(true);
}

// A phone put away, or with another app on its screen: a camera nobody looks at is not sent for,
// and comes again with Sona. (A shared screen goes on: it may have sound.)
document.addEventListener('visibilitychange', () => {
  if (!IS_ANDROID || !callUi.mode) return;
  const { key } = watch, on = !!key && keyOn(key);
  if (document.visibilityState === 'hidden') {
    if (!on || kindOfKey(key) !== 'camera' || watch.rests) return;
    watch.rests = true;
    askShell(null).catch(() => {});
  } else if (watch.rests) {
    watch.rests = false;
    if (on) watchKey(key); else setWatch(null); // (it ended meanwhile)
  }
});

// A member's streams that are on, the screen first.
const streamsOf = (username) => STREAM_KINDS.map((k) => streamByKey(memberKey(username, k))).filter(Boolean);

// ── Somebody starts ──────────────────────────────────────────────────────────────────
// Their tile says it for as long as it is so; once, a line says it wherever the user is in
// the app, with the way to it. Not for what is already watched, not a second time for the
// same start (their connection back, their other device), and in one window only.
const WATCH_NEWS_MS = 8000;
function watchNews(s) {
  if (watch.told.get(s.key) === s.since) return;
  watch.told.set(s.key, s.since);
  if (watch.key === s.key || callUi.away || callUi.mode !== 'connected') return;
  watchLine(s.key, s.kind === 'camera' ? `${s.username} turned their camera on` : `${s.username} is sharing a screen`);
}
function watchLine(key, text) {
  const { group } = callUi;
  actionToast(text, 'Watch', () => {
    if (callUi.group !== group || !keyOn(key)) return; // over meanwhile
    if (callUi.collapsed) foldCall(false);
    watchKey(key);
  }, WATCH_NEWS_MS);
  watch.news = key;
}
// It ended before anybody pressed it: the line goes with it.
function watchNewsOver(key) {
  if (watch.news !== key) return;
  watch.news = null;
  const t = $('#toast');
  if (t.classList.contains('act') && t.classList.contains('show')) t.className = 'toast';
}

// ── On a member's tile ───────────────────────────────────────────────────────────────
// (92-people.js draws them.) What is on, in words; the way to it is its box (93-boxes.js).
const SHOWN = { screen: { icon: 'screen', on: 'Sharing a screen', word: 'Screen' }, camera: { icon: 'cam', on: 'Camera on', word: 'Camera' } };
// `brief`: for a tile with no room for the whole of it.
const marked = (kinds) => (kinds.length > 1 ? { text: 'Screen and camera', brief: 'Both' }
  : { text: SHOWN[kinds[0]].on, brief: SHOWN[kinds[0]].word });
function streamMark(username) {
  const on = streamsOf(username);
  if (!on.length) return null;
  const seen = on.find((s) => watch.key === s.key);
  if (seen) return { text: 'Watching', icon: 'eye', cls: 'live watched', about: `watching their ${seen.kind}` };
  return { ...marked(on.map((s) => s.kind)), icon: SHOWN[on[0].kind].icon, cls: 'live' };
}

// ── In the menus ─────────────────────────────────────────────────────────────────────
// A member's streams, on their tile's menu and on the stage's.
const streamItems = (username) => streamsOf(username).map((s) => watchItem(s.key));
const watchItem = (key) => (watch.key === key
  ? { kind: 'item', label: 'Stop watching', icon: 'x', fn: () => watchKey(null) }
  : { kind: 'item', label: `Watch their ${kindOfKey(key)}`, icon: SHOWN[kindOfKey(key)].icon, fn: () => watchKey(key) });

// The sound of a member's screen: how loud it is here.
async function shareSoundItems(username) {
  let v = { gain: 50, muted: false, max: 100 };
  try { v = (await invoke('call_share_volume', { username })) || v; } catch { /* defaults */ }
  return [
    {
      kind: 'check', label: v.muted ? 'Unmute stream' : 'Mute stream',
      labelFor: (on) => (on ? 'Unmute stream' : 'Mute stream'), icon: 'voloff', on: v.muted,
      fn: (on) => {
        invoke('call_set_share_muted', { muted: on, username }).catch((e) => toast(say(e), 'err'));
        dimSlider('share', on);
      },
    },
    {
      kind: 'slider', id: 'share', label: 'Stream volume', value: v.gain, max: v.max, disabled: v.muted,
      fn: (n) => invoke('call_set_share_gain', { percent: n, username }).catch(() => {}),
    },
  ];
}

// ── Call end ─────────────────────────────────────────────────────────────────────────
function resetWatch() {
  watchNewsOver(watch.news);
  watch.asks++; // an answer still on its way is about a call that is over
  Object.assign(watch, { key: null, heard: null, news: null, rests: false, from: null });
  watch.told.clear();
  previews.clear();
}
