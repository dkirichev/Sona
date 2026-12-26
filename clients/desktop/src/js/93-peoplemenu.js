// ═══════════════════════════════════════════════════════════════════════════════
// What a click, a right-click or a long press on somebody's tile in a group call opens
// (92-people.js): how loud this device plays them, muting them for us, their camera and screen. The
// same popover as every other call menu (83-callmenus.js), and like those a listener's own
// business: nothing here is sent, and nobody learns they were turned down.
// ═══════════════════════════════════════════════════════════════════════════════
const personMenuKey = (u) => `person:${u}`;
const isPersonMenu = (key) => typeof key === 'string' && key.startsWith('person:');

// Every way into the menu, on the tile itself: a plain click too where there is nothing to watch,
// and the dots that show under a pointer say so. On a box a click watches (93-boxes.js).
function wirePerson(t) {
  const open = (x, y, opts) => openPersonMenu(t.u, x, y, { ...opts, tile: t });
  const box = () => folk.as !== 'pill' && t.veil && t.veil.key;
  t.el.addEventListener('click', (e) => {
    e.stopPropagation();
    const dots = e.target.closest('.pt-menu');
    // A second click on the same tile closes what the first one opened.
    if (dots) open(...underButton(dots), { toggle: true });
    else if (box()) { closeVolMenu(); watchKey(t.veil.key); }
    else open(e.clientX, e.clientY, { toggle: true });
  });
  t.el.addEventListener('contextmenu', (e) => {
    e.preventDefault();
    e.stopPropagation();
    open(e.clientX, e.clientY);
  });
  t.el.addEventListener('keydown', (e) => {
    if ((e.key !== 'Enter' && e.key !== ' ') || e.target !== t.el) return;
    e.preventDefault();
    if (box()) { watchKey(t.veil.key); return; }
    const r = t.el.getBoundingClientRect();
    open(r.left + 12, r.top + 12, { toggle: true });
  });
  // Pressed with a mouse, a tile does not keep the focus ring a keyboard gives it.
  t.el.addEventListener('mousedown', (e) => e.preventDefault());
  onHold(t.el, (x, y) => open(x, y));
}

async function openPersonMenu(u, x, y, opts = {}) {
  const key = personMenuKey(u);
  if (volState.open === key && opts.toggle) return closeVolMenu();
  const items = u === ME ? myItems() : await personItems(u);
  // The levels took a round trip: is there still a tile to hang this on?
  const t = opts.tile && folk.tiles.get(opts.tile.id) === opts.tile ? opts.tile : folk.tiles.get(u);
  if (!t || !callUi.mode || callUi.collapsed || callUi.away || !folk.as) return;
  openVolMenu(x, y, key, items, t.el);
}

async function personItems(u) {
  let v = { gain: 100, muted: false, max: 200, saved: true };
  try { v = (await invoke('call_voice_volume', { username: u })) || v; } catch { /* defaults */ }
  const items = [{ kind: 'title', label: u }];
  // First their camera and screen, to watch or to stop, and the screen's sound while it is heard.
  items.push(...streamItems(u));
  if (watch.key === memberKey(u, 'screen')) items.push(...await shareSoundItems(u));
  if (items.length > 1) items.push({ kind: 'sep' });
  items.push(
    silenceItem(u, v.muted),
    {
      kind: 'slider', id: 'voice', label: 'Voice volume', value: v.gain, max: v.max, disabled: v.muted,
      fn: (n) => setPersonGain(u, n),
    },
  );
  if (v.saved === false) items.push({ kind: 'note', label: 'Not in your contacts — kept until Sona is closed' });
  if (gshare.ready && callUi.cameraOn && gshare.cams.get(u) === false) items.push({ kind: 'note', label: "Can't see your camera (older version)" });
  return items;
}

// Ours: the two switches a call has, where the pointer already is.
function myItems() {
  const items = [{ kind: 'title', label: 'You' }];
  if (callUi.mode === 'connected') {
    items.push({ kind: 'item', label: callUi.muted ? 'Unmute microphone' : 'Mute microphone',
      icon: callUi.muted ? 'micoff' : 'mic', fn: () => $('#call-mute').click() });
  }
  if (callUi.cameraOn) items.push(...reachNotes('camera'), ...flipItems(), { kind: 'item', label: 'Turn camera off', icon: 'camoff', danger: true, fn: () => $('#call-cam').click() });
  if (callUi.screenOn) items.push(...reachNotes('screen'), { kind: 'item', label: 'Stop screen share', icon: 'stopsq', danger: true, fn: () => setScreenShare(false) });
  items.push({ kind: 'item', label: 'Call settings', icon: 'gear', fn: () => $('#call-gear').click() });
  return items;
}

// Not heard by us for the rest of this call; everybody else goes on hearing them. Also on
// the menu of their share (89), beside the same slider.
function silenceItem(u, muted) {
  return {
    kind: 'check',
    label: muted ? 'Unmute for me' : 'Mute for me',
    labelFor: (on) => (on ? 'Unmute for me' : 'Mute for me'),
    icon: 'voloff',
    on: muted,
    fn: (on) => {
      dimSlider('voice', on);
      personLevel(u, { silenced: on });
      invoke('call_set_voice_muted', { username: u, muted: on })
        .catch((e) => { toast(say(e), 'err'); personLevel(u, { silenced: !on }); });
    },
  };
}
// Saved against the contact, as in a 1:1 call.
function setPersonGain(u, n) {
  personLevel(u, { gain: n });
  invoke('call_set_voice_gain', { username: u, percent: n }).catch(() => {});
}
function dimSlider(id, on) {
  const sl = $(`#volmenu .volslider[data-id="${id}"]`);
  if (sl) sl.classList.toggle('off', on);
}
