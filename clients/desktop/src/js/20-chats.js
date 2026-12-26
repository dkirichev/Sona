// ═══════════════════════════════════════════════════════════════════════════════
// Chats list
// ═══════════════════════════════════════════════════════════════════════════════
async function openChats() { show('chats'); invoke('set_open_chat', { peer: null }).catch(() => {}); stopTyping(); await loadChats(); }
$('#ch-new').onclick = () => {
  const card = openModal(
    `<button class="modal-x" id="mo-x" aria-label="Close">${icon('x')}</button>
     <h3>Start something</h3>
     <div class="modal-list">
       <button id="mo-chat">${icon('chat')}New chat<em>message a username</em></button>
       <button id="mo-group">${icon('users')}New group<em>you + your contacts</em></button>
       <button id="mo-note">${icon('bookmark')}Note to self<em>only you see it</em></button>
     </div>`);
  card.querySelector('#mo-x').onclick = closeModal;
  card.querySelector('#mo-chat').onclick = () => { closeModal(); $('#nc-user').value = ''; show('newchat'); setTimeout(() => $('#nc-user').focus(), 250); };
  card.querySelector('#mo-group').onclick = () => { closeModal(); openNewGroup(); };
  card.querySelector('#mo-note').onclick = () => { closeModal(); openNote(); };
};

const isMuted = (c) => c.muted_until && c.muted_until > Math.floor(Date.now() / 1000);

// ── Incoming typing indicators (B): each entry expires ~6s after the last refresh.
// Value carries WHO types (groups have many senders); 1:1 leaves `name` unset.
const typingState = new Map(); // conversation id (peer key or group id) -> { exp, name }
function isTyping(id) {
  const e = typingState.get(id);
  if (!e) return false;
  if (e.exp < Date.now()) { typingState.delete(id); return false; }
  return true;
}
function typingName(id) {
  const e = typingState.get(id);
  return (isTyping(id) && e.name) || '';
}
function applyTyping(peer, group, on, who) {
  const id = group || peer;
  if (!id) return;
  if (on) typingState.set(id, { exp: Date.now() + 6000, name: group ? who || '' : '' });
  else {
    // Told with every message: mostly nobody was typing. And in a group the one who stopped,
    // or whose message came, may not be the one shown.
    const shown = typingState.get(id);
    if (!shown || (group && who && shown.name && shown.name !== who)) return;
    typingState.delete(id);
  }
  refreshTypingUi(id);
}
// Update the in-thread "..." bubble and the chat-list row for a conversation's typing
// state. The bubble sits at the bottom-left of the message list (modern-messenger
// style) and vanishes when the peer stops.
function refreshTypingUi(id) {
  if (cur.peer === id) { updateTypingBubble(); paintHeadLine(); }
  const row = $(`#ch-list .conv[data-peer="${CSS.escape(id)}"]`);
  if (row) {
    const last = row.querySelector('.conv-last');
    const c = lastConvs.find((x) => x.peer === id);
    if (last && c) last.innerHTML = convPreview(c);
  }
}
// The "peer is typing" bubble: always the LAST element of the thread, so repaints must
// re-call this (renderThread/renderGroupThread do). Follows the scroll rule of new
// messages: only auto-scrolls when the user is already at the bottom. In a group it
// carries the typist's name — dots alone can't say who, there are many senders.
function updateTypingBubble() {
  const box = $('#th-thread');
  const existing = $('#th-typing');
  if (!cur.peer || !isTyping(cur.peer)) { if (existing) existing.remove(); return; }
  const who = typingName(cur.peer);
  if (existing) {
    const label = existing.querySelector('.sender');
    if (who && label) { label.textContent = who; paintWho(label, who); }
    else if (who && !label) {
      const s = document.createElement('span');
      s.className = 'sender'; s.textContent = who; paintWho(s, who);
      existing.prepend(s);
    } else if (!who && label) label.remove();
    if (box.lastElementChild !== existing) box.appendChild(existing);
    return;
  }
  const nearBottom = atEnd(box);
  const el = document.createElement('div');
  el.id = 'th-typing';
  el.className = 'bubble in typing-bubble';
  el.innerHTML = '<span class="typing-dots"><i></i><i></i><i></i></span>';
  if (who) {
    const s = document.createElement('span');
    s.className = 'sender'; s.textContent = who; paintWho(s, who);
    el.prepend(s);
  }
  box.appendChild(el);
  if (nearBottom) box.scrollTop = box.scrollHeight;
}
// Re-check expiries periodically so a stale "typing…" clears even without a stop frame.
setInterval(() => { for (const [id, e] of typingState) if (e.exp < Date.now()) { typingState.delete(id); refreshTypingUi(id); } }, 2000);

let archivedOpen = false;
// A row's second line: who is typing, else what was said last.
// What was begun there and not sent. (Not in the chat that is open: it stands in its field.)
const convKey = (c) => (c.kind === 'group' ? 'group:' + c.peer : 'chat:' + c.username);
function draftIn(c) {
  if (current === 'thread' && cur.peer === c.peer) return '';
  const d = drafts.get(convKey(c));
  return d ? d.text.trim() || (d.queue && d.queue.length ? 'Attachment' : '') : '';
}
function convPreview(c) {
  if (isTyping(c.peer)) {
    const typist = typingName(c.peer);
    return `<span class="typing-preview">${typist ? escapeHtml(typist) + ' is ' : ''}typing…</span>`;
  }
  const draft = draftIn(c);
  if (draft) return `<span class="draft">Draft: </span>${escapeHtml(stripMarkers(draft.slice(0, 200)))}`;
  if (!c.has_messages) return '<span class="me">No messages yet</span>';
  const attText = IMG_EXT.test(c.last_body || '') ? 'Sent an image' : 'Sent a file';
  const bodyText = c.last_voice ? 'Voice message' : c.last_attachment ? attText : stripMarkers(c.last_body || '');
  return (c.last_outgoing ? '<span class="me">You: </span>' : '') + escapeHtml(bodyText);
}
function convRow(c) {
  const display = c.nickname || c.username;
  const row = document.createElement('div');
  const unreadBadge = c.unread || (c.manual_unread ? 1 : 0);
  row.className = 'conv' + ((unreadBadge || c.manual_unread) ? ' unread' : '');
  row.dataset.peer = c.peer;
  const badge = unreadBadge
    ? `<span class="unread-badge${isMuted(c) ? ' muted' : ''}">${c.unread > 99 ? '99+' : (c.unread || '')}</span>` : '';
  const notSentMark = c.not_sent
    ? '<span class="conv-notsent" role="img" aria-label="A message was not sent" title="A message was not sent">!</span>' : '';
  const tchip = c.timer_secs ? `<span class="av-timer">${icon('clock')}${tlabel(c.timer_secs)}</span>` : '';
  const flags =
    (c.pinned ? `<span class="conv-flags">${icon('pin')}</span>` : '') +
    (isMuted(c) ? `<span class="conv-flags">${icon('belloff')}</span>` : '') +
    (c.blocked ? `<span class="conv-flags">${icon('block')}</span>` : '');
  const avInner = c.note ? icon('bookmark') : avatarInner(c.avatar, display, c.kind === 'group');
  row.innerHTML =
    `<div class="avatar" data-hue="${escapeHtml(c.kind === 'group' ? c.peer : c.username)}">${avInner}${tchip}</div>
     <div class="conv-body">
       <div class="conv-top">
         <span class="conv-name"><span class="conv-who">${escapeHtml(display)}</span>${c.verified ? `<span class="verify-mini">${icon('shield')}</span>` : ''}${flags}</span>
         <span class="conv-time">${listTime(c.last_ts)}</span>
       </div>
       <div class="conv-bottom">
         <span class="conv-last">${convPreview(c)}</span>${notSentMark}${badge}
       </div>
     </div>`;
  paintHues(row);
  row.tabIndex = 0;
  row.setAttribute('role', 'button');
  row.onclick = () => (c.note ? openNote() : c.kind === 'group' ? openGroup(c.peer, c.username) : openThread(c.username, c.peer, display));
  row.onkeydown = (e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); row.click(); } };
  const menu = (x, y) => showCtx(x, y, rowMenu(c));
  row.oncontextmenu = (e) => { e.preventDefault(); menu(e.clientX, e.clientY); };
  onHold(row, menu);
  if (TOUCH_UI) wireRowSwipe(row, c);
  return row;
}

// The chat list as the app has it. Its pictures are asked for once each and kept: they are most
// of the answer by far, and the list is loaded again for every few messages. A row has its
// picture as `avatar` all the same, but not where the row is compared or written down.
const convPictures = new Map(); // tag -> data URI
async function conversationsNow() {
  const convs = await invoke('conversations', { lean: true });
  const tags = new Set(convs.map((c) => c.avatar_tag).filter(Boolean));
  const missing = [...tags].filter((t) => !convPictures.has(t));
  if (missing.length) {
    try {
      const got = await invoke('conversation_pictures', { tags: missing });
      for (const t in got) convPictures.set(t, got[t]);
    } catch (_) { /* rows without them until the next time */ }
  }
  for (const t of convPictures.keys()) if (!tags.has(t)) convPictures.delete(t);
  for (const c of convs) {
    Object.defineProperty(c, 'avatar', { value: convPictures.get(c.avatar_tag) || null, enumerable: false });
  }
  return convs;
}
async function loadChats() {
  let convs = [], known = false;
  const asked = scrubs;
  try { convs = await conversationsNow(); known = true; } catch (e) { toast(say(e), 'err'); }
  await refreshReqBadge();
  if (asked !== scrubs) { convPictures.clear(); return; } // locked meanwhile: nothing of it comes back
  lastConvs = convs;
  paintHeadPhoto();
  const list = $('#ch-list');
  $('#ch-empty').hidden = convs.length > 0 || reqBadge.count > 0;
  if ($('#ch-me').textContent !== myName) $('#ch-me').textContent = myName;
  const q = ($('#ch-search').value || '').trim().toLowerCase();
  const match = (c) => !q || (c.nickname || c.username).toLowerCase().includes(q) || c.username.toLowerCase().includes(q);
  const active = convs.filter((c) => !c.archived && match(c));
  const archived = convs.filter((c) => c.archived && match(c));
  // Reconciled like the thread (see 30-thread.js): every sync repaints this list,
  // and wiping it re-decoded every avatar — a visible blink in the desktop sidebar.
  // The signature folds in state that lives OUTSIDE the conversation view but
  // changes a row's rendering: mute, and the typing preview read at build time.
  const rowItem = (c) => ({
    // (A contact can be here under two names, with one key.)
    key: 'c:' + c.kind + ':' + (c.peer || '') + (c.kind === 'group' ? '' : ':' + c.username),
    sig: JSON.stringify(c) + '|' + !!c.avatar + '|' + isMuted(c) + '|' + isTyping(c.peer) + ':' + typingName(c.peer)
      + '|' + (c.last_ts ? daysAgo(new Date(c.last_ts * 1000)) : '') + '|' + draftIn(c),
    build: () => convRow(c),
  });
  const items = [];
  // Requests entry point: pinned above the chats whenever something waits. Hidden
  // while searching (the search filters chats), and gone entirely in open mode.
  if (!q && reqBadge.enabled && reqBadge.count > 0) {
    items.push({ key: 'req', sig: JSON.stringify(reqBadge), build: requestsEntryRow });
  }
  for (const c of active) items.push(rowItem(c));
  if (archived.length) {
    items.push({
      key: 'ahead', sig: archivedOpen + ':' + archived.length,
      build: () => {
        const head = document.createElement('button');
        head.className = 'archived-head';
        head.innerHTML = `${icon(archivedOpen ? 'downchev' : 'up')}<span>Archived (${archived.length})</span>`;
        head.onclick = () => { archivedOpen = !archivedOpen; loadChats(); };
        return head;
      },
    });
    if (archivedOpen) for (const c of archived) items.push(rowItem(c));
  }
  // Those that go up or down glide there — unless they are only being typed for in the search,
  // or a busy chat has them change places over and over.
  const calm = performance.now() - listedAt > POP_APART;
  listedAt = performance.now();
  if (q || q !== listed || !calm || rowsStream()) reconcileThread(list, items);
  else glideRows(list, () => reconcileThread(list, items), (el) => el.dataset.rkey);
  listed = q;
  markOpenConv();
  scheduleGlobalHits(q); // content hits render below the name matches
  if (known) followOpenThread(convs);
}
let lastConvs = [];
let listed = null; // what the list was filtered by when it was painted last
let listedAt = -1e9; // and when
// The chat that is open beside the list (it shows on a wide window: states.css).
function markOpenConv() {
  const open = ['thread', 'chatsettings', 'groupsettings'].includes(current) ? cur.peer : null;
  for (const row of $$('#ch-list .conv')) {
    const on = !!open && row.dataset.peer === open;
    row.classList.toggle('open', on);
    if (on) row.setAttribute('aria-current', 'true'); else row.removeAttribute('aria-current');
  }
}
// (The list beside an open thread, on a wide window: 85-sync.js.)
$('#ch-search').addEventListener('input', loadChats);
// Escape, and Back on a phone, end a search before anything else. False: there was none.
function endListSearch() {
  if (!$('#ch-search').value) return false;
  $('#ch-search').value = '';
  loadChats();
  return true;
}
$('#ch-search').addEventListener('keydown', (e) => { if (e.key === 'Escape' && endListSearch()) e.preventDefault(); });

// ── Global message search ─────────────────────────────────────────────────────────
// The chat-list search field filters conversation NAMES instantly; from 2 characters
// it also searches every conversation's message CONTENT (backend scan over the
// decrypted in-memory history — the relay never sees plaintext, so search can only
// be local). Hits render as a "Messages" section under the name matches; tapping one
// opens the thread anchored on that message.
let ghSeq = 0;
let ghTimer = null;
function scheduleGlobalHits(q) {
  clearTimeout(ghTimer);
  ghSeq++; // invalidate any in-flight query
  if (q.length < 2) return; // the list repaint already dropped the old section
  ghTimer = setTimeout(() => renderGlobalHits(q), 220);
}
async function renderGlobalHits(q) {
  const my = ++ghSeq;
  let hits = [];
  try { hits = await invoke('search_messages', { query: q, limit: 60 }); } catch (_) {}
  // Stale (newer keystroke or a cleared/changed field): drop silently. No screen
  // check — on wide layouts the chat list is a sidebar while a thread is open.
  if (my !== ghSeq) return;
  if (($('#ch-search').value || '').trim().toLowerCase() !== q) return;
  $('#ch-ghits')?.remove();
  if (!hits.length) return;
  const wrap = document.createElement('div');
  wrap.id = 'ch-ghits';
  const head = document.createElement('div');
  head.className = 'ghits-head';
  head.innerHTML = `${icon('search')}<span>Messages</span><em>${hits.length}${hits.length >= 60 ? '+' : ''}</em>`;
  wrap.appendChild(head);
  for (const h of hits) wrap.appendChild(hitRow(h, q));
  $('#ch-list').appendChild(wrap);
}
// Snippet with the matched substring highlighted (built as DOM — never innerHTML of
// message text).
function snippetNode(sn, q) {
  const span = document.createElement('span');
  span.className = 'ghit-snippet';
  const i = sn.toLowerCase().indexOf(q);
  if (i < 0) { span.textContent = sn; return span; }
  span.append(sn.slice(0, i));
  const mk = document.createElement('mark');
  mk.textContent = sn.slice(i, i + q.length);
  span.append(mk, sn.slice(i + q.length));
  return span;
}
function hitRow(h, q) {
  const row = document.createElement('div');
  row.className = 'ghit';
  row.tabIndex = 0;
  row.setAttribute('role', 'button');
  const conv = lastConvs.find((c) => c.peer === h.peer);
  const av = document.createElement('div');
  av.className = 'avatar';
  av.style.setProperty('--av-h', hue(h.kind === 'group' ? h.peer : (h.username || h.peer)));
  av.innerHTML = h.kind === 'note' ? icon('bookmark') : avatarInner(conv && conv.avatar, h.title, h.kind === 'group');
  const body = document.createElement('div');
  body.className = 'ghit-body';
  const top = document.createElement('div');
  top.className = 'ghit-top';
  const name = document.createElement('span');
  name.className = 'ghit-name';
  name.textContent = h.title;
  const time = document.createElement('span');
  time.className = 'ghit-time';
  time.textContent = relday(h.sent_at) + ' · ' + hhmm(h.sent_at);
  top.append(name, time);
  const line = document.createElement('div');
  line.className = 'ghit-line';
  const who = h.mine ? 'You: ' : h.sender ? h.sender + ': ' : '';
  if (who) {
    const w = document.createElement('span');
    w.className = 'ghit-who';
    w.textContent = who;
    line.appendChild(w);
  }
  if (h.voice || h.attachment) {
    const a = document.createElement('span');
    a.className = 'ghit-att';
    a.textContent = h.voice ? '🎤 ' : '📎 ';
    line.appendChild(a);
  }
  line.appendChild(snippetNode(h.snippet, q));
  body.append(top, line);
  row.append(av, body);
  row.onclick = async () => {
    if (h.kind === 'note') await openNote();
    else if (h.kind === 'group') await openGroup(h.peer, h.title);
    else await openThread(h.username, h.peer, h.title);
    jumpToMsg(h.msg_id); // anchors the render window back to the hit if needed
  };
  row.onkeydown = (e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); row.click(); } };
  return row;
}

// ── Message requests ──────────────────────────────────────────────────────────────
// Strangers knock here first (the Rust gate holds everything back until an accept).
// The entry row lives at the top of the chat list; a pulsing red dot marks unseen
// activity. Accept opens the chat; Delete forgets quietly; Block keeps dropping.
let reqBadge = { count: 0, unseen: 0, enabled: true };
async function refreshReqBadge() {
  try { reqBadge = await invoke('request_badge'); }
  catch (_) { reqBadge = { count: 0, unseen: 0, enabled: true }; }
}
function requestsEntryRow() {
  const row = document.createElement('button');
  row.type = 'button';
  row.className = 'req-entry' + (reqBadge.unseen ? ' hot' : '');
  row.innerHTML =
    `<span class="req-ico">${icon('users')}${reqBadge.unseen ? '<i class="reqdot"></i>' : ''}</span>
     <span class="req-body">
       <b>Message requests</b>
       <em>${reqBadge.count === 1 ? '1 person wants' : reqBadge.count + ' people want'} to chat with you</em>
     </span>
     <span class="req-count">${reqBadge.count}</span>`;
  row.onclick = openRequests;
  return row;
}

// Right-click / long-press menu for a chat-list row.
function rowMenu(c) {
  if (c.note) {
    // Note-to-self: no mute/block/nickname surface — just wipe.
    return [{
      label: 'Delete notes…', icon: 'trash', danger: true,
      fn: async () => {
        if (!(await confirmModal('Delete your notes?', 'Every note is deleted, on all your devices.', 'Delete'))) return;
        try { await invoke('delete_chat', { username: NOTE_PEER, peer: NOTE_PEER, forBoth: false }); clearMediaCaches(); loadChats(); }
        catch (e) { toast(say(e), 'err'); }
      },
    }];
  }
  if (c.kind === 'group') {
    const gflip = async (cmd, args) => { try { await invoke(cmd, args); loadChats(); } catch (e) { toast(say(e), 'err'); } };
    return [{
      label: c.pinned ? 'Unpin' : 'Pin', icon: 'pin',
      fn: () => gflip('set_group_pinned', { groupId: c.peer, pinned: !c.pinned }),
    }, {
      id: 'read', label: (c.unread || c.manual_unread) ? 'Mark read' : 'Mark unread', icon: 'check',
      fn: async () => {
        try {
          if (c.unread || c.manual_unread) {
            await invoke('mark_group_seen', { groupId: c.peer });
            await invoke('set_group_unread', { groupId: c.peer, unread: false });
          } else {
            await invoke('set_group_unread', { groupId: c.peer, unread: true });
          }
          loadChats();
        } catch (e) { toast(say(e), 'err'); }
      },
    }, {
      id: 'archive', label: c.archived ? 'Unarchive' : 'Archive', icon: 'down',
      fn: () => gflip('set_group_archived', { groupId: c.peer, archived: !c.archived }),
    }, {
      label: isMuted(c) ? 'Unmute' : 'Mute…', icon: isMuted(c) ? 'bell' : 'belloff',
      fn: () => (isMuted(c) ? unmute({ kind: 'group', id: c.peer }) : muteModal({ kind: 'group', id: c.peer, name: c.username })),
    }, {
      label: 'Leave group…', icon: 'block', danger: true,
      fn: async () => {
        if (!(await confirmModal('Leave group?', `The other members of "${c.username}" are told you left, and the group is removed from your devices.`, 'Leave group'))) return;
        try { await invoke('leave_group', { groupId: c.peer }); loadChats(); } catch (e) { toast(say(e), 'err'); }
      },
    }, {
      label: 'Delete for me', icon: 'trash', danger: true,
      fn: async () => {
        if (!(await confirmModal('Delete group?', `"${c.username}" and its messages are removed from your devices. Nobody is told, and the other members keep their copies.`, 'Delete group'))) return;
        try { await invoke('delete_group', { groupId: c.peer }); loadChats(); } catch (e) { toast(say(e), 'err'); }
      },
    }];
  }
  const flip = async (cmd, args, ok) => { try { await invoke(cmd, args); if (ok) toast(ok, 'ok'); loadChats(); } catch (e) { toast(say(e), 'err'); } };
  return [
    {
      label: c.pinned ? 'Unpin' : 'Pin', icon: 'pin',
      fn: () => flip('set_pinned', { username: c.username, pinned: !c.pinned }),
    },
    {
      id: 'read', label: (c.unread || c.manual_unread) ? 'Mark read' : 'Mark unread', icon: 'check',
      fn: async () => {
        try {
          if (c.unread || c.manual_unread) {
            // The badge is the real unseen-message count plus the manual flag —
            // clear BOTH (set_unread alone left the count, so "Mark read" looked
            // dead). mark_seen returns with the count cleared; the receipts (if the
            // privacy pref lets them out) go behind it.
            await invoke('mark_seen', { username: c.username, peer: c.peer });
            await invoke('set_unread', { username: c.username, unread: false });
          } else {
            await invoke('set_unread', { username: c.username, unread: true });
          }
          loadChats();
        } catch (e) { toast(say(e), 'err'); }
      },
    },
    {
      id: 'archive', label: c.archived ? 'Unarchive' : 'Archive', icon: 'down',
      fn: () => flip('set_archived', { username: c.username, archived: !c.archived }),
    },
    {
      label: isMuted(c) ? 'Unmute' : 'Mute…', icon: isMuted(c) ? 'bell' : 'belloff',
      fn: () => (isMuted(c) ? unmute({ kind: 'chat', id: c.username }) : muteModal({ kind: 'chat', id: c.username, name: c.nickname || c.username })),
    },
    {
      label: 'Delete chat…', icon: 'trash', danger: true,
      fn: () => deleteChatModal(c.username, c.peer),
    },
  ];
}

async function unmute(target) {
  try {
    if (target.kind === 'group') await invoke('set_group_muted', { groupId: target.id, until: null });
    else await invoke('set_muted', { username: target.id, until: null });
    loadChats();
  } catch (e) { toast(say(e), 'err'); }
}

// Mute: explicit duration choice. `target` = {kind:'chat'|'group', id, name}.
function muteModal(target, after) {
  const username = target.name;
  const opts = [['1 hour', 3600], ['8 hours', 8 * 3600], ['1 day', 86400], ['1 week', 7 * 86400], ['Forever', null]];
  const card = openModal(
    `<h3>Mute ${escapeHtml(username)}</h3><p>No unread highlights from this chat until then.</p>
     <div class="modal-list">${opts.map(([l], i) => `<button data-i="${i}">${icon('belloff')}${l}</button>`).join('')}</div>
     <button class="btn btn-ghost btn-sm" id="mo-no">Cancel</button>`);
  card.querySelectorAll('[data-i]').forEach((b) => {
    b.onclick = async () => {
      const secs = opts[Number(b.dataset.i)][1];
      const until = secs === null ? 253370764800 : Math.floor(Date.now() / 1000) + secs; // null = year 9999
      closeModal();
      try {
        if (target.kind === 'group') await invoke('set_group_muted', { groupId: target.id, until });
        else await invoke('set_muted', { username: target.id, until });
        loadChats(); if (after) after();
      } catch (e) { toast(say(e), 'err'); }
    };
  });
  card.querySelector('#mo-no').onclick = closeModal;
}

// Delete: explicit, and "for both" is a separate explicit choice.
function deleteChatModal(username, peer, after) {
  const card = openModal(
    `<h3>Delete chat with ${escapeHtml(username)}?</h3>
     <p>It is deleted on all your devices. “Delete for both” also asks theirs to delete it.
        They may have read or saved it already.</p>
     <button class="btn btn-danger" id="mo-me">Delete for me</button>
     <button class="btn btn-danger" id="mo-both">Delete for both</button>
     <button class="btn btn-ghost btn-sm" id="mo-no">Cancel</button>`);
  const doDelete = async (forBoth) => {
    closeModal();
    try {
      await invoke('delete_chat', { username, peer, forBoth });
      clearMediaCaches(); // the deleted thread's decrypted media must not linger in RAM
      toast('Chat deleted', 'ok');
      show('chats'); loadChats();
      if (after) after();
    } catch (e) { toast(say(e), 'err'); }
  };
  card.querySelector('#mo-me').onclick = () => doDelete(false);
  card.querySelector('#mo-both').onclick = () => doDelete(true);
  card.querySelector('#mo-no').onclick = closeModal;
}

