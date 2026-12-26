// The screen of message requests (its row in the chat list and the count: 20-chats.js).
async function openRequests() {
  show('requests');
  await loadRequests();
  // Mark viewed AFTER the render, so this visit still shows what was new.
  invoke('mark_requests_seen').catch(() => {});
}

async function loadRequests() {
  let reqs = [];
  try { reqs = await invoke('message_requests'); } catch (e) { toast(say(e), 'err'); }
  const list = $('#rq-list');
  list.innerHTML = '';
  $('#rq-empty').hidden = reqs.length > 0;
  for (const r of reqs) list.appendChild(rqRow(r));
}

// Meta line: what the requester tried, without ever showing withheld content.
function rqMeta(r) {
  const bits = [];
  if (r.withheld) bits.push(`${r.withheld} message${r.withheld > 1 ? 's' : ''} waiting`);
  if (r.calls) bits.push(`tried to call${r.calls > 1 ? ' ×' + r.calls : ''}`);
  if (r.invites.length) bits.push(r.invites.length === 1 ? `invited you to “${r.invites[0]}”` : `${r.invites.length} group invites`);
  return bits.join(' · ') || 'wants to chat with you';
}

function rqRow(r) {
  const row = document.createElement('div');
  row.className = 'req-row' + (r.unseen ? ' fresh' : '');
  const av = document.createElement('div');
  av.className = 'avatar';
  av.style.setProperty('--av-h', hue(r.username));
  av.innerHTML = avatarInner(r.avatar, r.username, false);
  const body = document.createElement('div');
  body.className = 'req-rowbody';
  const top = document.createElement('div');
  top.className = 'conv-top';
  const name = document.createElement('span');
  name.className = 'conv-name';
  name.textContent = r.username;
  if (r.unseen) { const d = document.createElement('i'); d.className = 'reqdot inline'; name.appendChild(d); }
  const time = document.createElement('span');
  time.className = 'conv-time';
  time.textContent = r.last ? `${relday(r.last)} · ${hhmm(r.last)}` : '';
  top.append(name, time);
  const line = document.createElement('div');
  line.className = 'req-line';
  // The preview only exists in "message travels along" mode; withheld content shows
  // as a count, never as text. Built as DOM — never innerHTML of message text.
  if (r.preview) line.textContent = r.preview;
  else { line.textContent = rqMeta(r); line.classList.add('muted'); }
  const acts = document.createElement('div');
  acts.className = 'req-actions';
  const button = (label, cls, fn) => {
    const b = document.createElement('button');
    b.type = 'button';
    b.className = 'btn btn-sm ' + cls;
    b.textContent = label;
    b.setAttribute('aria-label', `${label} the request from ${r.username}`);
    b.onclick = () => fn(b);
    return b;
  };
  // Turned down: it is gone from the list once the app has it so, and the rest moves up.
  const turnDown = async (block, says) => {
    for (const b of acts.children) b.disabled = true;
    try {
      await invoke('decline_msg_request', { key: r.key, block });
      toast(says, 'ok');
      requestGoes(row);
    } catch (e) { toast(say(e), 'err'); loadRequests(); }
  };
  acts.append(
    button('Accept', 'req-accept', async (b) => {
      busy(b, true, 'Accepting…');
      try {
        const peer = await invoke('accept_msg_request', { key: r.key });
        toast(`${r.username} can message you now`, 'ok');
        openThread(r.username, peer, r.username);
      } catch (e) { busy(b, false); toast(say(e), 'err'); loadRequests(); }
    }),
    button('Delete', 'btn-ghost', () => turnDown(false, 'Request deleted. They are not told')),
    button('Block', 'btn-ghost req-block', async () => {
      if (await confirmModal(`Block ${r.username}?`,
        'The request goes away, and nothing they send reaches you any more. They are not told.',
        'Block')) turnDown(true, `${r.username} is blocked`);
    }),
  );
  body.append(top, line, acts);
  row.append(av, body);
  return row;
}
// The card slides out, and those below it take its place.
function requestGoes(row) {
  row.inert = true;
  moveOnce(row, [{ transform: 'none', opacity: 1 }, { transform: 'translateX(56px)', opacity: 0 }], MOVE_OUT, {
    ease: 'ease-in', holds: true,
    then: () => {
      const list = $('#rq-list');
      if (row.parentNode === list) glideRows(list, () => row.remove());
      $('#rq-empty').hidden = !!list.childElementCount;
    },
  });
  loadChats(); // the count in the list beside it
}
$('#rq-back').onclick = () => navBack('chats');
