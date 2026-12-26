// ═══════════════════════════════════════════════════════════════════════════════
// "My code": how two people who are together add each other. The QR has the username and the
// account's public key. Whoever scans it has the contact added AND verified in one step — if key
// transparency has that same key for that name (Rust, cmd/mycode.rs); the code alone counts for
// nothing. That is also why it is only ever scanned from a screen, never pasted or opened from a
// picture: "verified" says that the two stood in front of each other.
// ═══════════════════════════════════════════════════════════════════════════════
const canScan = () => !!(navigator.mediaDevices && navigator.mediaDevices.getUserMedia);
const personCode = (name, key) => JSON.stringify({ sona: 'person', v: 1, name, key });
// What was scanned, if it is somebody's code: { name, key }, else null.
function parsePerson(text) {
  if (typeof text !== 'string' || text.length > 512) return null;
  try {
    const o = JSON.parse(text);
    return o && o.sona === 'person' && o.v === 1
      && typeof o.name === 'string' && o.name.length > 0 && o.name.length <= 64
      && typeof o.key === 'string' && /^[A-Za-z0-9+/=_-]{40,64}$/.test(o.key) ? o : null;
  } catch (_) { return null; }
}

// `text` as a QR in `box`; what to say instead if it does not fit into one.
function qrInto(box, text, alt) {
  try {
    const qr = qrcode(0, 'M');
    qr.addData(text, 'Byte');
    qr.make();
    box.innerHTML = qr.createSvgTag({ cellSize: 4, margin: 0, scalable: true, alt: { text: alt } });
  } catch (_) { box.textContent = 'This does not fit into a QR code'; }
}

// A shield whose tick is drawn, once: something was found to be true.
const TICK = '<svg class="tick-drawn" viewBox="0 0 48 48" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M24 5 9 11v11c0 10 6.500 17 15 21 8.500-4 15-11 15-21V11Z"/><path class="tick-line" pathLength="1" d="m16.500 24.500 5.500 5.500 10-11"/></svg>';

async function openMyCode() {
  let me;
  try { me = await invoke('my_code'); } catch (e) { return toast(sayNet(e), 'err'); }
  const card = openModal(
    `<h3>My code</h3>
     <p>Somebody next to you scans this in Sona to add and verify you.</p>
     <div class="invite-qr" id="mo-mycode"></div>
     <p class="code-name">${escapeHtml(me.username)}</p>
     ${canScan() ? '<button class="btn" id="mo-scan">Scan their code</button>' : ''}
     <button class="btn btn-ghost btn-sm" id="mo-copy">Copy username</button>
     <button class="btn btn-ghost btn-sm" id="mo-no">Close</button>`);
  qrInto(card.querySelector('#mo-mycode'), personCode(me.username, me.key), `the code of ${me.username}`);
  const scan = card.querySelector('#mo-scan');
  if (scan) scan.onclick = () => { closeModal(); scanPerson(); };
  card.querySelector('#mo-copy').onclick = () => copyMyName(me.username);
  card.querySelector('#mo-no').onclick = closeModal;
}
async function copyMyName(name) {
  const ok = await copyText(name);
  toast(ok ? 'Username copied' : 'Could not copy it', ok ? 'ok' : 'err');
}

async function scanPerson() {
  let text = null;
  try { text = await scanQr((t) => !!parsePerson(t), 'Point the camera at "My code" on their screen'); }
  catch (e) { return toast(say(e), 'err'); }
  if (text) await addScanned(parsePerson(text));
}

async function addScanned({ name, key }) {
  const asked = scrubs;
  openModal(`<h3>Checking ${escapeHtml(name)}…</h3><div class="spinner code-wait"></div>`);
  let r;
  try { r = await invoke('add_by_code', { username: name, key }); }
  catch (e) {
    if (asked !== scrubs) return; // locked meanwhile
    closeModal();
    const why = sayNet(e);
    return toast(why === 'No connection' ? 'No connection. Nobody was added' : why[0].toUpperCase() + why.slice(1), 'err');
  }
  if (asked !== scrubs) return;
  if (r.status === 'differs') return codeDiffers(name);
  if (r.status === 'key_changed') {
    if (!(await confirmModal(`${name} has a new key`,
      'You knew them by another one: a new phone or a new installation does that. The code you have just scanned and the public log both have the new key. Use it from now on?',
      'Use the new key'))) return;
    try { await invoke('accept_key_change', { username: name }); } catch (e) { return toast(sayNet(e), 'err'); }
    return addScanned({ name, key }); // …and looked at once more, as anybody's
  }
  loadChats();
  const card = openModal(
    `<div class="verify-tick">${TICK}</div>
     <h3 class="code-done">${escapeHtml(name)} is verified</h3>
     <p>Now let them scan yours.</p>
     <button class="btn" id="mo-mine">Show my code</button>
     <button class="btn btn-ghost btn-sm" id="mo-open">Open chat</button>`);
  card.querySelector('#mo-mine').onclick = () => { closeModal(); openMyCode(); };
  card.querySelector('#mo-open').onclick = () => { closeModal(); openThread(name, r.peer); };
  if (current === 'thread' && cur.kind === 'chat' && cur.username === name) openThread(name, r.peer); // (its header knew less)
}
function codeDiffers(name) {
  const card = openModal(
    `<h3>This code does not match</h3>
     <p>It says it is <b>${escapeHtml(name)}</b>, but the public log has another key for that
        name. It may be an old picture of a code, or somebody pretending. Nobody was added and
        nothing was verified.</p>
     <p>Ask them to open <em>My code</em> in Sona now, and scan it from their screen.</p>
     <button class="btn" id="mo-ok">OK</button>`);
  card.querySelector('#mo-ok').onclick = closeModal;
}

// ── Chat settings: the scanner reads the code on their chat's settings, or their "My code" ──
$('#cs-scanverify').onclick = async () => {
  const btn = $('#cs-scanverify'), who = cur;
  let text = null;
  busy(btn, true, 'Opening camera…');
  try { text = await scanQr((t) => looksLikeVerifyCode(t) || !!parsePerson(t), 'Point the camera at the code on their screen'); }
  catch (e) { toast(say(e), 'err'); } finally { busy(btn, false); }
  if (!text || cur !== who || !cur.peer) return;
  const person = parsePerson(text);
  if (person && person.name !== cur.username) {
    return toast(`This is the code of ${person.name}, not of ${cur.username}`, 'err');
  }
  const mine = (cur.safety || '').replace(/\s+/g, '');
  const same = person ? person.key === cur.peer : !!mine && JSON.parse(text).sn === mine;
  if (!same) {
    const card = openModal(
      `<h3>The codes do not match</h3>
       <p>The code you scanned belongs to another key than this chat's. Somebody may be in
          between, or one of you has an old key. Do not send anything sensitive until you have
          both restarted the chat and compared again.</p>
       <button class="btn" id="mo-ok">OK</button>`);
    card.querySelector('#mo-ok').onclick = closeModal;
    return;
  }
  try {
    await invoke('mark_verified', { username: cur.username, peer: cur.peer });
    if (cur !== who) return;
    cur.verified = true;
    updateBadge();
    loadChats();
    const tick = $('#cs-tick');
    tick.innerHTML = TICK;
    tick.hidden = false;
    $('#cs-qr').hidden = true;
    toast('The codes match. Verified', 'ok');
  } catch (e) { toast(say(e), 'err'); }
};

$('#se-mycode').onclick = openMyCode;
$('#ch-mycode').onclick = openMyCode;
$('#nc-mycode').onclick = openMyCode;
$('#nc-scan').onclick = scanPerson;
$('#ch-copyme').onclick = () => copyMyName(myName);
