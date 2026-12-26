// New chat: the people talked to last, above the field for a new username.
const RECENT_MOST = 8;
function renderRecent() {
  const people = lastConvs
    .filter((c) => c.kind === 'chat' && !c.note && !c.blocked)
    .sort((a, b) => (b.last_ts || 0) - (a.last_ts || 0))
    .slice(0, RECENT_MOST);
  $('#nc-recent').replaceChildren(...people.map((c) => {
    const name = c.nickname || c.username;
    const b = document.createElement('button');
    b.type = 'button';
    b.className = 'nc-person';
    const av = document.createElement('span');
    av.className = 'avatar';
    av.style.setProperty('--av-h', hue(c.username));
    av.innerHTML = avatarInner(c.avatar, name, false);
    const label = document.createElement('span');
    label.className = 'nc-name';
    label.textContent = name;
    b.append(av, label);
    b.onclick = () => openThread(c.username, c.peer, name);
    const item = document.createElement('div');
    item.setAttribute('role', 'listitem');
    item.append(b);
    return item;
  }));
  $('#nc-recent-sec').hidden = !people.length;
  $('#nc-scan').hidden = !canScan();
}
