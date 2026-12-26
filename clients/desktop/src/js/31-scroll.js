// ═══════════════════════════════════════════════════════════════════════════════
// Thread scrolling: the windowed-history pager, jump-to-bottom FAB and sticky date.
// Split out of 30-thread.js (no-monolith ratchet); shares its `cur`/render globals.
// ═══════════════════════════════════════════════════════════════════════════════

// ── Windowed history ───────────────────────────────────────────────────────────
// Only the newest N messages render (the backend extends the window to the first
// unread and any jump anchor). Scrolling to the top pages older history in; the
// window resets on every fresh open, so a years-long thread never repaints whole
// on a sync. In-chat search grows the window to everything for its lifetime.
const THREAD_PAGE = 60;
const threadWin = new Map(); // conversation id (peer/group) -> current window size
let curMore = false;         // older messages exist above the rendered window
let loadingEarlier = false;
function winFor(id) { return threadWin.get(id) || THREAD_PAGE; }
// More came than was asked for: an anchor or the first unread lay further back. That is a
// real window growth — keep it across repaints. What is not out yet is not one: the app adds
// it after the newest N, and counted in, every message sent would widen the window, and with
// it the cost of every repaint, for as long as the thread is open.
function keepWin(id, msgs) {
  if (msgs.filter((m) => !notOut(m)).length > winFor(id)) threadWin.set(id, msgs.length);
}
// Page older history in, keeping the viewport anchored on what the user is reading.
async function loadEarlier() {
  const peer = cur.peer;
  if (!peer || loadingEarlier || !curMore) return;
  loadingEarlier = true;
  try {
    threadWin.set(peer, winFor(peer) + THREAD_PAGE);
    const box = $('#th-thread');
    const prevH = box.scrollHeight, prevTop = box.scrollTop;
    await (cur.kind === 'group' ? renderGroupThread(peer) : renderThread(peer));
    box.scrollTop = box.scrollHeight - prevH + prevTop; // no jump: same message stays put
  } finally {
    loadingEarlier = false;
  }
}

// ── Staying where the reader is ─────────────────────────────────────────────────
// At the end of the thread, or near enough that what comes next is meant to be seen.
const atEnd = (box) => box.scrollHeight - box.scrollTop - box.clientHeight < 80;
// Something in the thread is about to change its height (a picture that has come): whoever
// was at the end stays at the end, and whoever reads further up keeps the line they are on.
// (A webview may do the second by itself: it is measured, not assumed.)
function holdPlace(change) {
  const box = $('#th-thread');
  const end = atEnd(box), top = box.getBoundingClientRect().top;
  const line = end ? null : [...box.children].find((c) => c.getBoundingClientRect().bottom > top);
  const was = line ? line.getBoundingClientRect().bottom : 0;
  change();
  if (end) box.scrollTop = box.scrollHeight;
  else if (line && line.isConnected) box.scrollTop += line.getBoundingClientRect().bottom - was;
}
// The same when it is the thread's own room that changes: a reply bar, a recording, the emoji
// panel, a keyboard, a longer text in the field. (By then it has: where the reader was is
// known from the last scroll.)
let wasAtEnd = true;
if (typeof ResizeObserver === 'function') {
  new ResizeObserver(() => {
    const box = $('#th-thread');
    if (wasAtEnd && box.clientHeight) box.scrollTop = box.scrollHeight;
    updateJumpFab();
  }).observe($('#th-thread'));
}

// Jump-to-bottom FAB + count of messages that arrived while scrolled up (G).
let newSinceScroll = 0;
// `total`: how many the conversation has (not the window: paging older ones in is not new).
function countNew(total, nearBottom) {
  if (cur.lastCount == null) newSinceScroll = 0; // just opened: what was counted was another chat's
  if (!nearBottom && cur.lastCount != null && total > cur.lastCount) newSinceScroll += total - cur.lastCount;
  cur.lastCount = total;
}
function threadScrolledUp() {
  const box = $('#th-thread');
  return box.scrollHeight - box.scrollTop - box.clientHeight > 120;
}
function updateJumpFab() {
  const fab = $('#th-jump');
  if (!fab) return;
  const up = threadScrolledUp();
  fab.hidden = !up;
  if (!up) newSinceScroll = 0;
  const badge = $('#th-jumpcount');
  if (badge) { badge.hidden = newSinceScroll === 0; setText(badge, newSinceScroll > 99 ? '99+' : String(newSinceScroll)); }
}
// Sticky date header reflecting the topmost visible day separator (G): shown while scrolling.
function updateStickyDate() {
  const box = $('#th-thread');
  const sticky = $('#th-stickydate');
  if (!sticky) return;
  const seps = $$('.daysep', box);
  let label = '';
  const top = box.getBoundingClientRect().top;
  for (const s of seps) {
    if (s.getBoundingClientRect().top - top < 24) label = s.dataset.day || s.textContent;
    else break;
  }
  // At the top of the messages, under the bar and whatever is shown below it (a pin, a notice).
  const at = box.offsetTop + 8 + 'px';
  if (sticky.style.top !== at) sticky.style.top = at;
  if (label) setText(sticky, label);
  else sticky.classList.remove('show');
  return !!label;
}
let stickyHideTimer;
function onThreadScroll() {
  wasAtEnd = atEnd($('#th-thread'));
  updateJumpFab();
  // Somebody looks through what was said before: not at the end, where every new message scrolls.
  if (updateStickyDate() && threadScrolledUp()) $('#th-stickydate').classList.add('show');
  if ($('#th-thread').scrollTop < 300) loadEarlier(); // near the top: page older history in
  clearTimeout(stickyHideTimer);
  stickyHideTimer = setTimeout(() => { const s = $('#th-stickydate'); if (s) s.classList.remove('show'); }, 1400);
}
$('#th-thread').addEventListener('scroll', onThreadScroll, { passive: true });
$('#th-jump').onclick = () => {
  const box = $('#th-thread');
  box.scrollTo({ top: box.scrollHeight, behavior: 'smooth' });
  newSinceScroll = 0; updateJumpFab();
};
