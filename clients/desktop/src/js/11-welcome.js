// ═══════════════════════════════════════════════════════════════════════════════
// Joining: an invite (scanned or pasted) first, an address for those who have one. And what
// the first screens share: an error under its field, Enter, and the PIN that is offered later.
// ═══════════════════════════════════════════════════════════════════════════════

// What is wrong, under the field it is about ('' = nothing any more).
function fieldErr(id, text) {
  const el = $(id);
  el.textContent = text || '';
  el.hidden = !text;
}
// Something typed was wrong: seen once, and felt where a device can.
function shake(el) {
  moveOnce(el, [0, -7, 6, -4, 2, 0].map((x) => ({ transform: `translateX(${x}px)` })), 280, { ease: 'ease-out' });
  buzz(30);
}
// Enter goes to the next of these fields that is still empty, and with none left presses the button.
function enterPresses(ids, button) {
  const seen = (el) => !el.closest('[hidden]') && !el.closest('details:not([open])');
  ids.forEach((id, i) => $(id).addEventListener('keydown', (e) => {
    if (e.key !== 'Enter' || e.isComposing) return;
    e.preventDefault();
    const next = ids.slice(i + 1).map((x) => $(x)).find((el) => seen(el) && !el.value);
    if (next) next.focus(); else $(button).click();
  }));
}

// ── The address: a scheme beside a bare host[:port] ─────────────────────────────
// (A full URL that is pasted moves its scheme into the dropdown.)
function relayUrl() {
  return $('#cx-scheme').value + $('#cx-server').value.trim().replace(/\/+$/, '');
}
// Shared access token for private relays (ACCESS_MODE=token/stealth). Empty = open relay.
function relayToken() {
  const t = $('#cx-token').value.trim();
  return t || null;
}

// Copy text to the clipboard (Tauri webview async API, execCommand fallback).
async function copyText(text) {
  try {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      await navigator.clipboard.writeText(text);
    } else {
      const ta = document.createElement('textarea');
      ta.value = text; document.body.appendChild(ta); ta.select();
      document.execCommand('copy'); ta.remove();
    }
    return true;
  } catch (_) { return false; }
}

// ── Invites ─────────────────────────────────────────────────────────────────────
// One QR or one paste has everything a new member needs: the relay's address, its Key
// Transparency key to pin, for a private relay the shared access token, and (written by hand,
// by whoever runs a relay that asks for one) a registration code. Made in Settings.
//   {"sona":"invite","v":1,"url":…,"kt":…,"token"?:…,"code"?:…}
// It comes through other apps, so it is looked for inside whatever was pasted, and quotes that
// a phone made "typographic" on the way are taken for what they were.
function parseInvite(text) {
  const t = String(text);
  const from = t.indexOf('{'), to = t.lastIndexOf('}');
  if (from < 0 || to < from || to - from > 4096) return null;
  try {
    const o = JSON.parse(t.slice(from, to + 1).replace(/[\u201c\u201d\u201e]/g, '"'));
    if (o.sona !== 'invite' || o.v !== 1) return null;
    if (typeof o.url !== 'string' || !/^https?:\/\/[^\s/]/i.test(o.url)) return null;
    if (typeof o.kt !== 'string' || !o.kt) return null;
    if (o.token != null && typeof o.token !== 'string') return null;
    if (o.code != null && typeof o.code !== 'string') return null;
    return o;
  } catch (_) { return null; }
}
// Fills everything in and says whose it is. Nothing is asked of that address before "Join".
function applyInvite(inv) {
  const m = /^(https?:\/\/)(.*)$/i.exec(inv.url.trim().replace(/\/+$/, ''));
  $('#cx-scheme').value = m[1].toLowerCase();
  $('#cx-server').value = m[2];
  $('#cx-pin').value = inv.kt;
  $('#cx-token').value = inv.token || '';
  $('#cr-invite').value = inv.code || '';
  $('#cx-host').textContent = m[2];
  $('#cx-invite').value = ''; // (it may have the token in it)
  for (const id of ['#cx-invite-err', '#cx-join-err', '#cx-err']) fieldErr(id, '');
  $('#cx-ask').hidden = true;
  $('#cx-found').hidden = false;
  $('#cx-own').open = false;
  syncOnionUi();
  $('#cx-join').focus();
}
// Back to asking, with nothing left of the invite that was there.
function forgetInvite() {
  for (const id of ['#cx-server', '#cx-pin', '#cx-token', '#cr-invite', '#cx-invite']) $(id).value = '';
  $('#cx-scheme').value = 'https://';
  $('#cx-found').hidden = true;
  $('#cx-ask').hidden = false;
  syncOnionUi();
}
$('#cx-other').onclick = () => { forgetInvite(); $('#cx-invite').focus(); };
$('#cx-scan').onclick = async () => {
  try {
    const text = await scanQr((t) => !!parseInvite(t), 'Point the camera at the invite');
    if (text) applyInvite(parseInvite(text));
  } catch (e) { toast(say(e), 'err'); }
};
const NO_INVITE = 'This is not an invite. Copy all of it and paste it again.';
$('#cx-invite').addEventListener('input', () => {
  const inv = parseInvite($('#cx-invite').value);
  if (inv) applyInvite(inv); else fieldErr('#cx-invite-err', '');
});
$('#cx-invite').addEventListener('change', () => {
  fieldErr('#cx-invite-err', $('#cx-invite').value.trim() ? NO_INVITE : '');
});
$('#cx-invite').addEventListener('keydown', (e) => {
  if (e.key !== 'Enter') return;
  e.preventDefault();
  if ($('#cx-invite').value.trim()) fieldErr('#cx-invite-err', NO_INVITE);
});
$('#cx-join').onclick = async () => {
  const btn = $('#cx-join');
  fieldErr('#cx-join-err', '');
  busy(btn, true, 'Joining…');
  try {
    await applyConnectProxy();
    await finishConfigure(relayUrl(), $('#cx-pin').value.trim());
  } catch (e) { fieldErr('#cx-join-err', say(e)); } finally { busy(btn, false); }
};

// ── The screen, each time it is shown ───────────────────────────────────────────
let prefilledPin = ''; // the key of the relay we are on: not the key of another one
async function prefillConnect() {
  $('#cx-back').hidden = !BACK_TO.connect;
  $('#cx-scan').hidden = !canScan();
  $('#cx-invite-label').textContent = canScan() ? 'Or paste it' : 'Paste your invite';
  for (const id of ['#cx-invite-err', '#cx-join-err', '#cx-err']) fieldErr(id, '');
  const greet = (title, lede) => { $('#cx-title').textContent = title; $('#cx-lede').textContent = lede; };
  if (!BACK_TO.connect) greet('Welcome to Sona', 'Private messages and calls. Somebody who uses Sona can invite you.');
  else greet('Connect again', 'Scan or paste a new invite, or change the address below.');
  // The proxy in force, so the field shows what the first request will actually use.
  if (!$('#cx-proxy').value.trim()) {
    try { $('#cx-proxy').value = (await invoke('socks_proxy')) || ''; } catch (_) {}
  }
  // Set up already (another relay is wanted, or a new token): the address and its key as they
  // are, so that only what changed is typed. The token is left empty: the old one may be dead.
  const el = $('#cx-server');
  if (BACK_TO.connect) $('#cx-own').open = true;
  if (el.value.trim()) return; // never over something that was typed
  try {
    const inv = parseInvite(await invoke('relay_invite'));
    if (!inv || el.value.trim()) return;
    const m = /^(https?:\/\/)(.*)$/i.exec(inv.url);
    $('#cx-scheme').value = m[1].toLowerCase();
    el.value = m[2];
    if (!$('#cx-pin').value.trim()) $('#cx-pin').value = prefilledPin = inv.kt;
    syncOnionUi();
  } catch (_) { /* not set up yet */ }
}
$('#cx-back').onclick = () => { if (BACK_TO.connect) navBack(BACK_TO.connect); };
$('#cx-server').addEventListener('input', () => {
  const el = $('#cx-server');
  fieldErr('#cx-err', '');
  const inv = parseInvite(el.value); // a whole invite, pasted here
  if (inv) return applyInvite(inv);
  const m = /^(https?:\/\/)/i.exec(el.value);
  if (m) {
    $('#cx-scheme').value = m[1].toLowerCase();
    el.value = el.value.slice(m[1].length);
  }
  if (prefilledPin && $('#cx-pin').value === prefilledPin) $('#cx-pin').value = '';
  prefilledPin = '';
});

// ── Onion relays ────────────────────────────────────────────────────────────────
// An onion service is its own encrypted, authenticated channel, so its address is
// http:// — there is no certificate authority for .onion and nothing for TLS to add.
// Typing one selects that scheme and says what it needs (Tor running); the backend
// routes it through Tor regardless of what is chosen here.
const isOnionHost = (host) => /^[^/]*\.onion(:\d+)?(\/|$)/i.test(String(host).trim());
function syncOnionUi() {
  const onion = isOnionHost($('#cx-server').value);
  $('#cx-onion-hint').hidden = !onion;
  if (onion) $('#cx-scheme').value = 'http://';
}
$('#cx-server').addEventListener('input', syncOnionUi);
$('#cx-server').addEventListener('change', syncOnionUi);
// A proxy typed on the connect screen has to be in force BEFORE the first request —
// that request is what would otherwise reveal this device's address to the relay.
// Left empty, whatever is already set (or the onion default) stands.
async function applyConnectProxy() {
  const proxy = $('#cx-proxy').value.trim();
  if (proxy) await invoke('set_socks_proxy', { proxy });
}
// Why an address did not answer as one of ours, in terms of what can be done about it.
function relayErr(e) {
  const n = statusOf(e);
  if (isOnionHost($('#cx-server').value) && !n) {
    return `No answer. Is Tor (or Orbot) running? Sona expects it on ${$('#cx-proxy').value.trim() || '127.0.0.1:9050'}.`;
  }
  if (n === 401) return 'This relay is private. Ask for an invite, or enter its access token under Advanced.';
  if (n === 404) return 'There is no Sona at this address, or it is private and needs an invite.';
  if (n || sayNet(e) !== 'No connection') return say(e);
  return 'No answer from this address. Check it, and your connection.';
}

$('#cx-fetch').onclick = async () => {
  if (!$('#cx-server').value.trim()) return fieldErr('#cx-err', 'Enter the address first.');
  try {
    await applyConnectProxy();
    $('#cx-pin').value = await invoke('fetch_kt_pubkey', { baseUrl: relayUrl(), accessToken: relayToken() });
    $('#cx-fetch-hint').hidden = false;
  } catch (e) { fieldErr('#cx-err', relayErr(e)); }
};
async function finishConfigure(url, pin) {
  await invoke('configure', { baseUrl: url, pinnedKtKey: pin, accessToken: relayToken() });
  $('#cx-found').hidden = true; // the invite is used: whoever comes back here is asked again
  $('#cx-ask').hidden = false;
  const st = await invoke('app_status');
  if (st.linking && !st.has_vault) return goOnLinking(); // (12-link.js)
  if (!st.has_vault) return show('create');
  await refreshSec(); // which ways to unlock there are
  renderUnlock();
  show('unlock');
}
$('#cx-continue').onclick = async () => {
  const url = relayUrl();
  const failed = (e) => fieldErr('#cx-err', say(e));
  fieldErr('#cx-err', '');
  if (!$('#cx-server').value.trim()) return fieldErr('#cx-err', 'Enter the address.');
  const pastedPin = $('#cx-pin').value.trim();
  try { await applyConnectProxy(); } catch (e) { return failed(e); }
  // Power path: a key was pasted under Advanced — trust the user's out-of-band value.
  if (pastedPin) return finishConfigure(url, pastedPin).catch(failed);
  // Default path: fetch the key and show a fingerprint confirm step first.
  const btn = $('#cx-continue');
  busy(btn, true, 'Connecting…');
  let key;
  try { key = await invoke('fetch_kt_pubkey', { baseUrl: url, accessToken: relayToken() }); }
  catch (e) { return fieldErr('#cx-err', relayErr(e)); } finally { busy(btn, false); }
  const fpr = await keyFingerprint(key).catch(() => key);
  const card = openModal(
    `<h3>Is this the right relay?</h3>
     <p>Compare this code with whoever runs it. It is how Sona notices if the relay ever
        gives you a false key for somebody, so <strong>do not skip this</strong>.</p>
     <p class="hint mono fingerprint">${escapeHtml(fpr)}</p>
     <button class="btn" id="mo-ok">It matches</button>
     <button class="btn btn-ghost btn-sm" id="mo-no">Cancel</button>`);
  card.querySelector('#mo-ok').onclick = () => { closeModal(); finishConfigure(url, key).catch(failed); };
  card.querySelector('#mo-no').onclick = closeModal;
};
enterPresses(['#cx-server'], '#cx-continue');
enterPresses(['#cx-token'], '#cx-continue');
enterPresses(['#cx-proxy'], '#cx-continue');

// ── A new account ───────────────────────────────────────────────────────────────
// What the relay's refusal means here, under the field it is about.
function createFailed(e) {
  const n = statusOf(e);
  if (n === 409) {
    fieldErr('#cr-user-err', 'That username is taken. Try another.');
    $('#cr-user').focus(); $('#cr-user').select();
  } else if (n === 403) {
    $('#cr-invite-wrap').hidden = false;
    fieldErr('#cr-invite-err', $('#cr-invite').value.trim()
      ? 'This invite code is not valid, or it was used already.' : 'You need an invite code to join here.');
    $('#cr-invite').focus();
  } else if (n === 401 || n === 404) {
    fieldErr('#cr-err', 'The relay did not let you in. Ask for a new invite.');
  } else if (n === 429) {
    fieldErr('#cr-err', 'Too many people are joining right now. Try again in a minute.');
  } else if (/^username /.test(say(e))) {
    fieldErr('#cr-user-err', say(e));
    $('#cr-user').focus();
  } else {
    fieldErr('#cr-err', sayNet(e));
  }
}
$('#cr-user').addEventListener('input', () => fieldErr('#cr-user-err', ''));
$('#cr-invite').addEventListener('input', () => fieldErr('#cr-invite-err', ''));
enterPresses(['#cr-user', '#cr-invite', '#cr-pass', '#cr-pass2'], '#cr-create');

// ── The PIN, later ──────────────────────────────────────────────────────────────
// A new account used to be met with two questions about unlocking before it had seen a single
// chat. They come at the next unlock instead, the first time that the password has to be typed
// again — which is when a PIN is worth something, and when the password is in hand. Marked by
// what made the account here, so nobody who has said "Not now" before is asked again.
const QUICK_DUE = 'sona-quick-unlock-due';
function quickUnlockDue(due = true) {
  try { if (due) localStorage.setItem(QUICK_DUE, '1'); else localStorage.removeItem(QUICK_DUE); } catch (_) {}
}
async function offerQuickUnlock(password) {
  let due = false;
  try { due = localStorage.getItem(QUICK_DUE) === '1'; } catch (_) {}
  if (!due || callUi.mode || current === 'unlock') return; // (a call goes first: at the next unlock)
  quickUnlockDue(false);
  await suggestQuickUnlock(password); // 70-applock.js
}
