// ═══════════════════════════════════════════════════════════════════════════════
// The open chat's header, and whether we can be reached. (Split from 30-thread.js.)
//
// The second line says one thing at a time, the most urgent first: something is wrong with
// their key or their account, it is being checked, somebody is typing, and else what the chat
// is — verified or not, who is in the group.
// ═══════════════════════════════════════════════════════════════════════════════
function headLine() {
  if (cur.stranger) return ['They asked to chat'];
  if (cur.gone) return ['Account no longer exists'];
  if (cur.keyChanged) return ['Key changed. Please verify', 'bad'];
  if (isTyping(cur.peer)) {
    const who = typingName(cur.peer);
    return [who ? `${who} is typing…` : 'typing…', 'typing'];
  }
  if (cur.checking) return ['Checking their key…', 'busy'];
  if (cur.note) return ['Only you can see this'];
  if (cur.kind === 'group') {
    const me = (myName || '').toLowerCase();
    const others = (cur.members || []).filter((u) => u.toLowerCase() !== me);
    return [[...others, ...(cur.left || !others.length ? [] : ['you'])].join(', ')];
  }
  return cur.verified ? ['Verified', 'verified'] : ['Not verified yet'];
}
function paintHeadLine() {
  const el = $('#th-sub');
  const [text, how = ''] = headLine();
  const sig = how + '|' + text;
  if (el.dataset.is === sig && el.firstChild) return;
  el.dataset.is = sig;
  el.className = 'bar-peer-sub' + (how ? ' ' + how : '');
  el.textContent = text;
  if (how === 'busy') el.insertAdjacentHTML('afterbegin', '<span class="spinner-sm"></span> ');
  if (how === 'verified') el.insertAdjacentHTML('afterbegin', icon('shield'));
}

// A new photo of theirs reaches the header with the list that brings it. (A group's comes with
// its thread.)
function paintHeadPhoto() {
  if (cur.kind !== 'chat' || cur.note || !cur.username) return;
  const c = lastConvs.find((x) => x.kind === 'chat' && x.username === cur.username);
  if (!c || (c.avatar || null) === (cur.avatar || null)) return;
  cur.avatar = c.avatar || null;
  setAvatarEl($('#th-avatar'), cur.avatar, cur.display || cur.username, false, cur.username);
}

// ── No connection ───────────────────────────────────────────────────────────────
// Said over the message field, where it matters: what is sent now goes out later, by itself.
// Not for a moment's gap, which is over before it is read.
const OFFLINE_AFTER = 3000;
let offlineTimer = 0;
let connUp = null; // as the app last said; null: not yet
function offlineSoon() {
  if (offlineTimer || !$('#th-offline').hidden) return;
  offlineTimer = setTimeout(() => { offlineTimer = 0; $('#th-offline').hidden = false; }, OFFLINE_AFTER);
}
function onlineAgain() {
  clearTimeout(offlineTimer); offlineTimer = 0;
  $('#th-offline').hidden = true;
}
// Something asked of the network failed: that says it all, if we are offline.
function sayOffline(e) {
  if (!connUp && sayNet(e) === 'No connection') $('#th-offline').hidden = false;
  else toast(sayNet(e), 'err');
}
document.addEventListener('DOMContentLoaded', () => {
  if (!CALL_WINDOW) listen('conn', (ev) => { connUp = !!ev.payload; if (connUp) onlineAgain(); else offlineSoon(); });
}, { once: true });
