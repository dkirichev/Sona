// ═══════════════════════════════════════════════════════════════════════════════
// Repainting for what the app says is new (`sync`): what of it is on screen, how often, and
// what waits until somebody looks. Split out of 80-calls.js (no-monolith ratchet).
// ═══════════════════════════════════════════════════════════════════════════════

// A "seen" receipt is a promise the user actually LOOKED at the message. A thread
// left open behind a minimized / backgrounded window (taskbar, another virtual
// desktop, screen off) is NOT looked at — sending a read receipt then is a lie the
// sender sees as two blue ticks. Only ack as seen when the window is genuinely on
// screen and focused; otherwise the receipt waits for the next real focus.
function threadOnScreen() {
  return document.visibilityState === 'visible' && document.hasFocus();
}
// Every message is several syncs (recorded, sent, delivered, seen), and in a fast chat they
// come quicker than a repaint of the whole thread is worth: up to three are painted as they
// come — a quiet chat waits for nothing — and from then on one every SYNC_GAP, for all that
// came meanwhile. What a sent message has painted counts too. It goes by the clock alone: a
// command of the app that never answers holds nothing up.
const SYNC_GAP = 160;
// Nobody sees a window that is hidden: what is new there is painted as it is shown again. Not
// left out altogether, in case the system is wrong about "hidden".
const HIDDEN_GAP = 5000;
let syncDue = 0; // when the next one would be due, had all come SYNC_GAP apart
let syncTimer = 0;
// What the repaint is for: the conversations named by the syncs since the last one, and
// whether one of them named none — then it may be anything.
const syncAbout = new Set();
let syncAll = false;
function countRepaint() { syncDue = Math.max(syncDue, performance.now()) + SYNC_GAP; }
const pageHidden = () => document.visibilityState === 'hidden';
function onSync(ev) {
  const about = ev && ev.payload && ev.payload.convos;
  if (about) about.forEach((c) => syncAbout.add(c)); else syncAll = true;
  if (syncTimer) return;
  const wait = pageHidden() ? HIDDEN_GAP : syncDue - 2 * SYNC_GAP - performance.now();
  if (wait > 0) syncTimer = setTimeout(paintSync, wait);
  else paintSync();
}
async function paintSync() {
  syncTimer = 0;
  countRepaint();
  // (Or it shows something nobody told them we read: it was not on screen when that came.)
  const all = syncAll, here = all || syncAbout.has(cur.peer) || (cur.unseen && threadOnScreen());
  syncAll = false; syncAbout.clear();
  if (current === 'chats') loadChats();
  else if (current === 'requests') loadRequests();
  else if (current === 'thread' && cur.peer && !cur.keyChanged && here) {
    paintOpenThread();
    // (With the list beside it, that brings the rows: `loadChats`.)
    if (all && !listBeside()) {
      try { followOpenThread(await invoke('conversations', { lean: true })); } catch (_) {}
    }
  }
  refreshListBeside();
}
// The open chat may have been given another name, verified, blocked or deleted on another of our
// devices.
function followOpenThread(rows) {
  const mine = cur;
  if (current !== 'thread' || !mine.peer || mine.note) return;
  // (Somebody can be here under two names, with one key.)
  const its = rows.filter((x) => x.peer === mine.peer);
  const c = its.find((x) => x.username === mine.username) || its[0];
  if (!c) {
    // Not in the list yet; or there with another key than the one they have now.
    if (mine.listed !== mine.peer) return;
    clearMediaCaches();
    show('chats'); loadChats();
    return;
  }
  mine.listed = mine.peer;
  if (c.kind === 'group') return; // (its name and members come with its thread)
  const called = c.nickname || mine.username; // (another username: `goesBy`)
  if (mine.display !== called) {
    mine.display = called;
    $('#th-name').textContent = ell25(mine.display);
  }
  mine.blocked = !!c.blocked;
  $('#th-blocked').hidden = !mine.blocked;
  if (mine.verified !== c.verified && mine.safety) { mine.verified = c.verified; updateBadge(); }
}
async function paintOpenThread() {
  const mine = cur, seeable = threadOnScreen();
  await (cur.kind === 'group' ? renderGroupThread : renderThread)(cur.peer);
  // Open AND on screen: ack as seen, if anything is to be.
  if (seeable && cur === mine && !cur.keyChanged && cur.unseen !== false) seenHere();
}
function seenHere() {
  const mine = cur;
  const told = cur.kind === 'group' ? invoke('mark_group_seen', { groupId: cur.peer }) : markSeen();
  // (`false`: the app knows of no window of ours in front. It is asked again with the next sync.)
  told.then((done) => { if (done !== false) mine.unseen = false; clearBadgeBeside(); }).catch(() => {});
}
// Shown again: what came meanwhile, now.
document.addEventListener('visibilitychange', () => {
  if (pageHidden() || !syncTimer) return;
  clearTimeout(syncTimer);
  paintSync();
});
// Coming back to a thread that received messages while the window was hidden/blurred
// (where the repaint deliberately withheld the receipt) — ack them now that they're seen.
window.addEventListener('focus', () => {
  if (current !== 'thread' || !cur.peer || cur.keyChanged || !threadOnScreen()) return;
  seenHere();
});

// On wide layouts the list stays on screen beside the thread, the requests and the
// settings pages, and has to be as live as they are: without this its previews, times,
// order and badges stood still for as long as a thread was open. The first sync in a while
// shows there at once, or nearly: the badge of the message just read is not painted first.
// In a fast chat, whose thread is open anyway, the list follows every LIST_GAP. Not
// while the list is being searched: a repaint drops the message hits under it and searches
// everything again, under the user's pointer. Clearing the search loads the list.
const LIST_GAP = 500, LIST_SOON = 40;
let listTimer = 0;
let listPainted = -LIST_GAP;
let besideBusy = false;
let besideAgain = false;
const listBeside = () => wideMq.matches && MAIN_SCREENS.has(current) && !$('#ch-search').value.trim();
function refreshListBeside() {
  if (listTimer || !listBeside()) return;
  listTimer = setTimeout(paintListBeside, Math.max(LIST_SOON, listPainted + LIST_GAP - performance.now()));
}
// One at a time, and one more if something came meanwhile.
async function paintListBeside() {
  listTimer = 0;
  if (!listBeside()) return;
  listPainted = performance.now();
  besideAgain = true;
  if (besideBusy) return;
  besideBusy = true;
  try {
    while (besideAgain) { besideAgain = false; await loadChats(); }
  } finally { besideBusy = false; }
}
// The open thread was just marked read: its row must not keep a badge from before that.
function clearBadgeBeside() {
  if (besideBusy || lastConvs.some((c) => c.peer === cur.peer && c.unread)) refreshListBeside();
}
