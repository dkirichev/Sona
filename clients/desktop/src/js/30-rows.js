// ═══════════════════════════════════════════════════════════════════════════════
// The rows of a thread: what belongs together, and a repaint that touches only what changed.
// Split from 30-thread.js (no-monolith).
// ═══════════════════════════════════════════════════════════════════════════════
// Consecutive same-sender bubbles within this window cluster together (G).
const GROUP_WINDOW = 300;
function sameCluster(a, b) {
  if (!a || !b || a.system || b.system) return false;
  if (a.direction !== b.direction || a.mine !== b.mine) return false;
  if ((a.sender_name || '') !== (b.sender_name || '')) return false; // a group: one member's run
  if (relday(a.sent_at) !== relday(b.sent_at)) return false;
  return Math.abs((a.sent_at || 0) - (b.sent_at || 0)) <= GROUP_WINDOW;
}
// ── Flicker-free repaint ────────────────────────────────────────────────────────
// Every sync event repaints the open thread. Wiping innerHTML re-created every node:
// animated GIFs restarted, images re-decoded, players reset — the pane visibly
// blinked on each receipt/reaction/arrival. Instead the thread is RECONCILED: each
// row carries a key (message id) and a content signature (serialized message view +
// cluster position); rows whose signature is unchanged keep their live DOM node,
// changed ones are rebuilt in place, and ordering is fixed with minimal moves. The
// common case during active chatting — one appended bubble, one tick flip — is two
// DOM ops and zero flicker.
//
// Unkeyed strays (optimistic bubbles, failed-send rows — both re-added by their
// owners right after every repaint) are dropped; the typing bubble survives because
// updateTypingBubble re-anchors the SAME node to the end afterwards.
//
// A new row's entrance (`pop`) is for one that comes by itself: with messages streaming in,
// each would have the pane drawn again and again for the whole of it. Nor has the row of a
// message whose "sending" bubble stood in its place: that one had it.
const POP_APART = 700;
let rowsCameAt = -POP_APART;
const rowsStream = () => performance.now() - rowsCameAt < POP_APART;
function reconcileThread(box, items) {
  const want = new Set(items.map((it) => it.key));
  // One taken out of the middle (deleted, here or by whoever wrote it): it is gone at once, and
  // the rows beside it close the gap. (Not the oldest: those only left the window.)
  let kept = false, hole = false;
  for (const el of box.id === 'th-thread' ? box.children : []) {
    if (!el.dataset.rkey || !el.dataset.rkey.startsWith('m:')) continue;
    if (want.has(el.dataset.rkey)) kept = true; else hole = hole || kept;
  }
  if (hole && !rowsStream()) glideRows(box, () => putRows(box, items, want), (el) => el.dataset.rkey || el, GAP_MS);
  else putRows(box, items, want);
}
const GAP_MS = 160;
function putRows(box, items, want) {
  let typing = null, sent = null;
  for (const el of [...box.children]) {
    if (el.id === 'th-typing') { typing = el; continue; }
    if (el.dataset.rkey && want.has(el.dataset.rkey)) continue;
    if (!sent && !el.dataset.rkey && el.matches('.bubble.out:not(.failed)')) sent = el;
    el.remove();
  }
  const streaming = rowsStream();
  const have = new Map();
  for (const el of box.children) if (el.dataset.rkey) have.set(el.dataset.rkey, el);
  const nodes = items.map((it) => {
    const old = have.get(it.key);
    if (old && old.dataset.rsig === it.sig) return old;
    const el = it.build();
    el.dataset.rkey = it.key;
    el.dataset.rsig = it.sig;
    if (it.at) el.dataset.at = it.at;
    if (old) {
      // In-place rebuild (a tick flip, a reaction): no entrance animation — only
      // genuinely NEW rows get the pop, or the whole pane appears to blink.
      el.style.animation = 'none';
      old.replaceWith(el);
      goOn(old, el);
    } else {
      if (streaming || (sent && el.classList.contains('out'))) el.style.animation = 'none';
      if (sent && el.classList.contains('out')) riseOn(sent, el);
      if (box.id === 'th-thread') rowsCameAt = performance.now();
    }
    return el;
  });
  // Order pass: walk expected vs actual; an append-mostly repaint takes the fast
  // path (zero moves). What comes after all of them goes above the typing bubble.
  let ptr = box.firstElementChild;
  for (const el of nodes) {
    while (ptr && ptr.id === 'th-typing') ptr = ptr.nextElementSibling;
    if (el === ptr) { ptr = ptr.nextElementSibling; continue; }
    box.insertBefore(el, ptr || typing);
  }
}
// A bubble in the place of the one that showed the same message before: what was moving goes
// on from there, and what the message now has that it had not is seen coming.
function goOn(old, el) {
  riseOn(old, el);
  if (rowsStream()) return;
  popReactions(old, el);
  if (old.dataset.st === 'sent' && (el.dataset.st === 'delivered' || el.dataset.st === 'seen')) {
    const tick = el.querySelector('.tick');
    if (tick) tick.classList.add('second'); // the second one slides in beside the first
  }
}
const chipsOf = (el) => new Map($$('.react-chip[data-n]', el).map((c) => [c.dataset.emoji, c]));
function popReactions(old, el) {
  const had = chipsOf(old);
  for (const [emoji, chip] of chipsOf(el)) {
    const was = had.get(emoji);
    if (!was || Number(was.dataset.n) < Number(chip.dataset.n)) pop(chip);
  }
}

// A message of ours rises out of the field as it is sent. The bubble put up at once is soon
// replaced by the recorded one, and that one by the one with its tick: each takes the
// movement over where it is.
const RISE_MS = 200;
function rise(el) {
  if (rowsStream() || !mayMove()) { el.style.animation = 'none'; return; }
  el.roseAt = performance.now();
  el.style.animation = `rise ${RISE_MS}ms cubic-bezier(.2,.9,.25,1.15)`;
}
function riseOn(old, el) {
  const past = old.roseAt ? performance.now() - old.roseAt : RISE_MS;
  if (past >= RISE_MS) return;
  el.roseAt = old.roseAt;
  el.style.animation = `rise ${RISE_MS}ms cubic-bezier(.2,.9,.25,1.15) -${Math.round(past)}ms`;
}
// Where what is new begins, or -1. Decided when the chat is opened, and when something comes that
// is not seen coming: the window is not in front, or the reader is further up. Whoever watches a
// message arrive needs no line over it. It stays where it is until the user writes something.
function newFrom(msgs) {
  const id = (m) => m.msg_id || m.sent_at;
  const at = msgs.findIndex((m) => id(m) === cur.newFrom);
  const last = msgs[msgs.length - 1];
  if (last && last.direction === 'outgoing') { cur.newFrom = null; return -1; }
  if (at >= 0 && msgs[at].unread) return at;
  const first = msgs.findIndex((m) => m.unread);
  const watched = cur.lastCount != null && threadOnScreen() && atEnd($('#th-thread'));
  if (first < 0 || watched) return at;
  cur.newFrom = id(msgs[first]);
  cur.toNew = true; // to be brought into view, once
  return first;
}
// Build the reconciler's item list from a message window (in the core's order): day
// separators, the unread divider, system chips, and bubbles — `mkBubble(m, grp)` builds a
// bubble, `extraSig` folds state that changes one without being in the message (the group
// roster, for mentions). A slow sender clock prints an earlier time lower down, so the
// day separators follow the latest time so far (never past now) and never go back.
function threadItems(msgs, mkBubble, extraSig) {
  const items = [];
  let lastDay = '', dayTs = 0;
  const firstNew = newFrom(msgs);
  for (let i = 0; i < msgs.length; i++) {
    const m = msgs[i];
    const day = relday(dayTs = Math.max(dayTs, Math.min(m.sent_at || 0, Date.now() / 1000)));
    if (day !== lastDay) {
      items.push({
        key: 'd:' + new Date(dayTs * 1000).toDateString(), sig: day,
        build: () => {
          const sep = document.createElement('div');
          sep.className = 'daysep'; sep.dataset.day = day; sep.textContent = day;
          return sep;
        },
      });
      lastDay = day;
    }
    if (i === firstNew && firstNew > 0) {
      items.push({
        key: 'unread', sig: String(m.msg_id || m.sent_at),
        build: () => {
          const div = document.createElement('div');
          div.className = 'unread-div'; div.textContent = 'new messages';
          return div;
        },
      });
    }
    const key = m.msg_id ? 'm:' + m.msg_id : 'x:' + m.sent_at + ':' + i;
    const grp = m.system ? '' : groupPos(m, msgs[i - 1], msgs[i + 1]);
    // (`unread` places the divider and shows in no row: being read is nothing to draw one for.)
    const sig = JSON.stringify({ ...m, unread: undefined }) + '|' + grp + (extraSig || '');
    items.push({ key, sig, at: m.sent_at, build: m.system ? () => sysChip(m) : () => mkBubble(m, grp) });
  }
  return items;
}

function groupPos(m, prev, next) {
  const withPrev = sameCluster(m, prev), withNext = sameCluster(m, next);
  if (withPrev && withNext) return 'grp-mid';
  if (!withPrev && withNext) return 'grp-top';
  if (withPrev && !withNext) return 'grp-bot';
  return '';
}
function sysChip(m) {
  const el = document.createElement('div');
  // Call-history chips (body carries the 📞 marker) get their own look: phone icon,
  // outcome text, and the time-of-day — a missed call stays discoverable in the
  // timeline long after its toast/notification is gone.
  if (m.body.startsWith('📞')) {
    el.className = 'sysmsg callchip' + (/Missed|Declined|Unanswered/.test(m.body) ? ' bad' : '');
    el.innerHTML = `<span class="cc-ico">${icon('phone')}</span>`;
    const tx = document.createElement('span');
    tx.textContent = m.body.replace(/^📞\s*/, '');
    const time = document.createElement('span');
    time.className = 'cc-time';
    time.textContent = hhmm(m.sent_at);
    el.append(tx, time);
    return el;
  }
  el.className = 'sysmsg';
  el.textContent = m.body;
  return el;
}
