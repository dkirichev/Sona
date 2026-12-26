// ═══════════════════════════════════════════════════════════════════════════════
// Several messages at once: picking them in the thread, and what can be done with them —
// copied, forwarded (to several people as well), deleted.
// ═══════════════════════════════════════════════════════════════════════════════
let picked = null; // while picking: msg_id -> message

function startPicking(m) {
  if (notOut(m)) return;
  if (editing) endEdit();
  closeCmpPanel();
  picked = new Map([[m.msg_id, m]]);
  $('.screen[data-screen="thread"]').classList.add('picking');
  $('#th-pickbar').hidden = false;
  paintPicked();
}
function endPicking() {
  if (!picked) return;
  picked = null;
  $('.screen[data-screen="thread"]').classList.remove('picking');
  $('#th-pickbar').hidden = true;
  for (const b of $$('#th-thread .bubble')) {
    b.classList.remove('picked');
    b.removeAttribute('role'); b.removeAttribute('aria-checked'); b.removeAttribute('tabindex');
  }
}
function togglePick(m) {
  if (!m || notOut(m)) return;
  if (picked.has(m.msg_id)) picked.delete(m.msg_id); else picked.set(m.msg_id, m);
  if (picked.size) paintPicked(); else endPicking();
}
// (One that was deleted meanwhile, here or by whoever wrote it, is not picked any more.)
function paintPicked() {
  const here = new Set();
  for (const b of $$('#th-thread .bubble')) {
    if (!b.msg) continue;
    const on = picked.has(b.dataset.msgId);
    here.add(b.dataset.msgId);
    b.classList.toggle('picked', on);
    b.setAttribute('role', 'checkbox'); b.setAttribute('aria-checked', String(on)); b.tabIndex = 0;
  }
  for (const id of [...picked.keys()]) if (!here.has(id)) picked.delete(id);
  if (!picked.size) return endPicking();
  $('#th-pickcount').textContent = `${picked.size} selected`;
  $('#th-pickcopy').hidden = !pickedInOrder().some(hasWords);
}
const hasWords = (m) => !!(m.caption || (!m.attachment && !m.sticker && m.body));
// As they stand in the thread, not as they were tapped.
const pickedInOrder = () => $$('#th-thread .bubble').map((b) => picked.get(b.dataset.msgId)).filter(Boolean);

// While picking, a message is only ever picked: not its links, pictures or buttons.
$('#th-thread').addEventListener('click', (e) => {
  const b = e.target.closest('.bubble');
  if (!picked) {
    // (Ctrl and a click, as in any list on a desktop.)
    if (!b || !b.msg || !(e.ctrlKey || e.metaKey) || TOUCH_UI || notOut(b.msg)) return;
    startPicking(b.msg);
  } else if (b) togglePick(b.msg);
  e.preventDefault(); e.stopPropagation();
}, true);
$('#th-thread').addEventListener('keydown', (e) => {
  if (!picked || (e.key !== 'Enter' && e.key !== ' ')) return;
  const b = e.target.closest('.bubble');
  if (b) { e.preventDefault(); togglePick(b.msg); }
});
$('#th-pickx').onclick = endPicking;
$('#th-pickcopy').onclick = async () => {
  const text = pickedInOrder().filter(hasWords).map((m) => (m.attachment ? m.caption : m.body)).join('\n');
  endPicking();
  try { await navigator.clipboard.writeText(text); toast('Copied', 'ok'); }
  catch (_) { toast('Copy failed', 'err'); }
};
$('#th-pickfwd').onclick = () => forwardModal(pickedInOrder());
$('#th-pickdel').onclick = () => deleteMsgsModal(pickedInOrder());

// ── Deleting, one or several ────────────────────────────────────────────────────
function deleteMsgsModal(msgs) {
  if (!msgs.length) return;
  const { kind, peer, username, left } = cur; // the thread the modal was opened in
  const isGroup = kind === 'group', n = msgs.length;
  // Note thread: there is no "everyone" — a note is yours, on all your devices.
  const note = cur.note && !msgs.some((m) => m.system);
  const mine = !cur.note && !(isGroup && left) && msgs.every((m) => m.direction === 'outgoing');
  const what = n === 1 ? ['it', 'message'] : ['them', `${n} messages`];
  const theirs = isGroup ? 'every member’s devices' : 'theirs';
  const says = mine ? `“For me” deletes ${what[0]} on all your devices. “For everyone” also asks ${theirs} to. They may have read or saved ${what[0]} already.`
    : note ? 'Deleted here and on your other devices.' : 'Deleted on your devices only.';
  const card = openModal(
    `<h3>Delete ${what[1]}?</h3>
     <p>${says}</p>
     <button class="btn btn-danger" id="mo-me">${note ? 'Delete' : 'Delete for me'}</button>
     ${mine ? '<button class="btn btn-danger" id="mo-all">Delete for everyone</button>' : ''}
     <button class="btn btn-ghost btn-sm" id="mo-no">Cancel</button>`);
  const go = async (all) => {
    closeModal();
    endPicking();
    let failed = 0, why;
    for (const m of msgs) {
      const msgId = m.msg_id;
      try {
        if (isGroup) await invoke(all ? 'delete_group_message_everyone' : 'delete_group_message', { groupId: peer, msgId });
        else await invoke(all || note ? 'delete_message_everyone' : 'delete_message', { username, peer, msgId });
        purgeMediaCache(msgId);
      } catch (e) { failed++; why = e; }
    }
    if (failed) toast((n > 1 ? `${failed} of ${n} could not be deleted: ` : '') + say(why), 'err');
    if (cur.peer === peer) (isGroup ? renderGroupThread : renderThread)(peer);
    loadChats();
  };
  card.querySelector('#mo-me').onclick = () => go(false);
  const all = card.querySelector('#mo-all');
  if (all) all.onclick = () => go(true);
  card.querySelector('#mo-no').onclick = closeModal;
}

// ── Forwarding ──────────────────────────────────────────────────────────────────
// Anything (text, file, picture, voice) to any chats, groups, or note-to-self, with one
// "Send". The app names the encrypted file it already has at the relay and marks the message
// as forwarded, so nothing is uploaded again.
async function forwardModal(msgs) {
  if (!msgs.length) return;
  let convs;
  try { convs = await conversationsNow(); } catch (e) { return toast(say(e), 'err'); }
  const all = [
    { key: 'note', name: 'Note to self', seed: NOTE_PEER, note: true, dst: { dstUsername: null, dstGroup: null } },
    ...convs.filter((c) => !c.note && !c.blocked && (c.kind === 'chat' || c.kind === 'group')).map((c) => (c.kind === 'group'
      ? { key: 'g:' + c.peer, name: c.username, seed: c.peer, group: true, avatar: c.avatar, dst: { dstUsername: null, dstGroup: c.peer } }
      : { key: 'c:' + c.username, name: c.nickname || c.username, also: c.username, seed: c.username, avatar: c.avatar, dst: { dstUsername: c.username, dstGroup: null } })),
  ];
  const src = { srcPeer: cur.kind === 'chat' ? cur.peer : null, srcGroup: cur.kind === 'group' ? cur.peer : null };
  const to = new Map(); // key -> one of `all`, in the order they were ticked
  const card = openModal(
    `<h3>Forward ${msgs.length > 1 ? msgs.length + ' messages ' : ''}to…</h3>
     <div class="fw-chips" id="fw-chips" hidden></div>
     <input id="fw-q" type="search" placeholder="Search" autocomplete="off" ${TOUCH_UI ? 'tabindex="-1"' : ''} />
     <div class="fw-list" id="fw-list" role="group" aria-label="Chats"></div>
     <button class="btn" id="fw-send" disabled>Send</button>
     <button class="btn btn-ghost btn-sm" id="mo-no">Cancel</button>`);
  const list = card.querySelector('#fw-list'), chips = card.querySelector('#fw-chips');
  const q = card.querySelector('#fw-q'), send = card.querySelector('#fw-send');
  const rows = new Map();
  for (const t of all) {
    const b = document.createElement('button');
    b.type = 'button';
    b.className = 'member-row';
    b.setAttribute('role', 'checkbox');
    b.innerHTML = `<div class="avatar" data-hue="${escapeHtml(t.seed)}">${t.note ? icon('bookmark') : avatarInner(t.avatar, t.name, t.group)}</div>
      <span class="gs-mname">${escapeHtml(t.name)}</span><span class="check">${icon('check')}</span>`;
    paintHues(b);
    b.onclick = () => { if (to.has(t.key)) to.delete(t.key); else to.set(t.key, t); paint(); };
    rows.set(t.key, b);
    list.appendChild(b);
  }
  const paint = () => {
    for (const [key, b] of rows) { b.classList.toggle('sel', to.has(key)); b.setAttribute('aria-checked', String(to.has(key))); }
    chips.replaceChildren(...[...to.values()].map((t) => {
      const c = document.createElement('button');
      c.type = 'button'; c.className = 'fw-chip';
      c.setAttribute('aria-label', `Not to ${t.name}`);
      c.innerHTML = `<span>${escapeHtml(t.name)}</span>${icon('x')}`;
      c.onclick = () => { to.delete(t.key); paint(); };
      return c;
    }));
    chips.hidden = !to.size;
    chips.scrollLeft = chips.scrollWidth;
    send.disabled = !to.size;
    send.textContent = to.size === 1 ? `Send to ${ell25([...to.values()][0].name)}` : to.size ? `Send to ${to.size}` : 'Send';
  };
  q.oninput = () => {
    const w = q.value.trim().toLowerCase();
    for (const t of all) rows.get(t.key).hidden = !!w && !`${t.name} ${t.also || ''}`.toLowerCase().includes(w);
  };
  q.onkeydown = (e) => {
    if (e.key !== 'Enter') return;
    e.preventDefault();
    const only = all.filter((t) => !rows.get(t.key).hidden);
    if (q.value.trim() && only.length) { rows.get(only[0].key).click(); q.value = ''; q.oninput(); } else if (to.size) send.click();
  };
  send.onclick = async () => {
    const targets = [...to.values()];
    closeModal();
    endPicking();
    const failed = [];
    let why;
    // One after the other: in each chat they arrive in the order they have here.
    for (const t of targets) {
      for (const m of msgs) {
        try { await invoke('forward_message', { ...src, msgId: m.msg_id, ...t.dst }); }
        catch (e) { why = e; if (!failed.includes(t.name)) failed.push(t.name); }
      }
    }
    if (failed.length) toast(`Not forwarded to ${failed.join(', ')}: ${say(why)}`, 'err');
    else toast(`Forwarded to ${targets.length === 1 ? targets[0].name : targets.length + ' chats'}`, 'ok');
    loadChats();
    if (cur.peer) await (cur.kind === 'group' ? renderGroupThread(cur.peer) : renderThread(cur.peer));
  };
  card.querySelector('#mo-no').onclick = closeModal;
  paint();
}
