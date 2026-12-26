// ── This device joins an account that lives on another one ────────────────────────
// Username and password, then a code for the other device to scan. From there on this one goes
// on by itself: it looks every few seconds whether it was approved, and opens the chats as soon
// as the first of them are here (the rest follow: 13-handover.js). The shell keeps the code
// until then, so an app that was put away or closed goes on with the same one.
let linkCode = '';     // the code on the screen
let linkTimer = null;
let linkResumed = false; // the form asks for the password only: a code was made before

function linkPart(id) {
  for (const part of ['#lk-form', '#lk-codebox', '#lk-again']) $(part).hidden = part !== id;
}

function linkForm(resumed) {
  linkResumed = resumed;
  $('#lk-userfield').hidden = resumed;
  $('#lk-fresh').hidden = !resumed;
  $('#lk-gen').textContent = resumed ? 'Continue' : 'Show my code';
  $('#lk-lede').textContent = resumed
    ? 'You were linking this device to your account. Type your account password to go on.'
    : 'Your chats and groups come over from your other device. Have it at hand: it has to approve this one.';
  $('#lk-pass').value = '';
  linkPart('#lk-form');
}

// From the first screens. A code that is still good is shown again.
function openLink() {
  if (linkCode) { linkPart('#lk-codebox'); linkWaits(); } else linkForm(false);
  show('link');
}
// The app was closed while it waited.
function goOnLinking() {
  linkForm(true);
  current = 'create'; // where Back goes from here (see `show`)
  show('link');
}

$('#un-link').onclick = () => openLink();
$('#cr-link').onclick = () => openLink();
$('#lk-back').onclick = () => history.back();

async function linkOver() {
  clearTimeout(linkTimer);
  linkCode = '';
  $('#lk-code').value = '';
  $('#lk-qr').innerHTML = '';
  try { await invoke('link_cancel'); } catch (_) {}
  linkForm(false);
}
$('#lk-fresh').onclick = linkOver;
$('#lk-over').onclick = linkOver;

// Render the link code as a QR (inline SVG from the vendored encoder — no remote
// assets). ~500-byte payload → auto version, error-correction M.
function renderLinkQr(code) {
  const box = $('#lk-qr');
  try {
    const qr = qrcode(0, 'M');
    qr.addData(code, 'Byte');
    qr.make();
    box.innerHTML = qr.createSvgTag({ cellSize: 4, margin: 0, scalable: true, alt: { text: 'device link code' } });
    return true;
  } catch (_) {
    box.innerHTML = ''; // payload too dense for a QR — text code remains
    return false;
  }
}

// Toggle between the QR (default) and the copyable text code.
function linkShowText(showText) {
  $('#lk-qr').hidden = showText;
  $('#lk-code').hidden = !showText;
  $('#lk-copy').hidden = !showText;
  $('#lk-toggle').textContent = showText ? 'Show it as a QR code' : 'Show it as text';
}
$('#lk-toggle').onclick = () => linkShowText($('#lk-code').hidden);

$('#lk-gen').onclick = async () => {
  const username = $('#lk-user').value.trim();
  const password = $('#lk-pass').value;
  if (!linkResumed && !username) return toast('Enter your account username', 'err');
  if (!password) return toast('Enter your account password', 'err');
  const btn = $('#lk-gen');
  busy(btn, true, 'One moment…');
  try {
    linkCode = linkResumed
      ? await invoke('link_resume', { password })
      : await invoke('link_start', { username, password });
    $('#lk-pass').value = '';
    $('#lk-code').value = linkCode;
    linkShowText(!renderLinkQr(linkCode));
    const fpr = $('#lk-fpr');
    fpr.hidden = true;
    try {
      fpr.textContent = 'Device key: ' + await keyFingerprint(JSON.parse(linkCode).record.identity_key);
      fpr.hidden = false;
    } catch (_) {}
    linkPart('#lk-codebox');
    // (A small phone is still scrolled to where the password was, and the code's top is cut off.)
    $('#lk-codebox').scrollIntoView({ block: 'start' });
    linkWaits();
  } catch (e) { toast(say(e), 'err'); } finally { busy(btn, false); }
};
for (const [field, button] of [['#lk-user', '#lk-gen'], ['#lk-pass', '#lk-gen'], ['#lk-pass2', '#lk-open']]) {
  $(field).addEventListener('keydown', (e) => { if (e.key === 'Enter') $(button).click(); });
}
$('#lk-copy').onclick = async () => {
  toast((await copyText($('#lk-code').value)) ? 'Code copied' : 'Select the code and copy it', 'ok');
};

function linkSays(text) { $('#lk-waittext').textContent = text; }

// Look now, and again in a moment, for as long as the code is on the screen.
function linkWaits() {
  linkSays('Waiting for your other device…');
  clearTimeout(linkTimer);
  linkTimer = setTimeout(linkLook, 1500);
}
async function linkLook() {
  if (!linkCode || current !== 'link' || $('#lk-codebox').hidden) return;
  const code = linkCode;
  let res = null;
  try {
    res = await invoke('link_look', { password: null });
    linkSays('Waiting for your other device…');
  } catch (e) {
    if (code !== linkCode) return;
    if (String(e).includes('approved for another account')) {
      return linkSays('This code was approved on another account. Start over for a new one.');
    }
    linkSays(sayNet(e) === 'No connection' ? 'No connection. Trying again…' : 'Trying again…');
  }
  if (code !== linkCode) return;
  if (res && res.state === 'done') return linked();
  if (res && res.state === 'password') {
    linkPart('#lk-again');
    $('#lk-pass2').value = '';
    $('#lk-pass2').focus();
    return;
  }
  linkTimer = setTimeout(linkLook, 2000);
}
// Back from another app, where the other device may have been: at once.
document.addEventListener('visibilitychange', () => {
  if (document.visibilityState !== 'visible' || !linkCode || current !== 'link') return;
  clearTimeout(linkTimer);
  linkLook();
});

$('#lk-open').onclick = async () => {
  const password = $('#lk-pass2').value;
  if (!password) return toast('Enter your account password', 'err');
  const btn = $('#lk-open');
  busy(btn, true, 'Opening…');
  try {
    const res = await invoke('link_look', { password });
    if (res.state === 'done') await linked();
    else toast('That is not your account password', 'err');
  } catch (e) { toast(sayNet(e), 'err'); } finally { busy(btn, false); }
};

async function linked() {
  linkCode = '';
  linkResumed = false;
  $('#lk-pass2').value = '';
  $('#lk-code').value = '';
  $('#lk-qr').innerHTML = '';
  toast('This device is linked', 'ok');
  await afterUnlock();
  quickUnlockDue(); // a PIN is offered at the next unlock (11-welcome.js)
}
