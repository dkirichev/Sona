// ═══════════════════════════════════════════════════════════════════════════════
// Boot: decide the first screen.
// ═══════════════════════════════════════════════════════════════════════════════
let sec = null;        // last security_status snapshot (unlock methods, timers)
let remindPin = false; // this open crossed the PIN-reminder threshold

async function refreshSec() {
  try { sec = await invoke('security_status'); } catch (_) { /* keep the old snapshot */ }
  return sec;
}

async function boot() {
  try {
    const st = await invoke('app_status');
    if (!st.configured) return show('connect');
    try { remindPin = await invoke('note_app_open'); } catch (_) {}
    if (st.unlocked) return st.revoked ? showRevoked() : afterUnlock();
    if (st.linking && !st.has_vault) return goOnLinking(); // closed while its code was shown
    if (!st.has_vault) return show('create');
    await refreshSec();
    // Auto-unlock (opt-in): no prompt at all when the device key opens the wrapped blob.
    try {
      if (await invoke('try_auto_unlock')) return afterUnlock();
    } catch (_) {}
    renderUnlock();
    show('unlock');
    // Fingerprint enabled? Offer it immediately; cancelling falls back to PIN/password.
    if (sec && sec.bio_enabled) bioUnlock();
  } catch (e) {
    toast(say(e), 'err');
    show('connect');
  }
}

// Every successful unlock lands here: open the app, arm the idle lock, run the
// periodic PIN reminder if this open crossed the threshold.
async function afterUnlock() {
  await refreshSec();
  try { myName = (await invoke('app_status')).account_id || ''; } catch (_) {}
  await openChats();
  try { await handleNavigate(await invoke('take_pending_intent')); } catch (_) {}
  gifAsked = false;
  probeGif(); // fire-and-forget capability probe (shows the composer GIF button)
  resyncCall();
  resumeDemotionWatch(); // primary transfer offered before a restart? (fire-and-forget)
  refreshHandover(); // chats still on their way to this device
  refitMyAvatar(); // fire-and-forget
  if (remindPin && sec && sec.pin_set) {
    remindPin = false;
    pinReminderModal();
  }
}

// ── Create account ───────────────────────────────────────────────────────────────
const crPass = $('#cr-pass');
const crPass2 = $('#cr-pass2');
// Both strength AND repeat must pass: there is no password reset — a typo'd
// password seals the vault behind a string the user can't reproduce.
function crMatchState() {
  const m = $('#cr-match');
  if (!crPass2.value) { m.textContent = ''; m.className = 'strength-reqs'; return false; }
  const ok = crPass2.value === crPass.value;
  m.textContent = ok ? 'Passwords match.' : 'Passwords do not match.';
  m.className = 'strength-reqs' + (ok ? ' ok' : '');
  return ok;
}
crPass.addEventListener('input', async () => {
  const pw = crPass.value;
  const bar = $('#cr-bar'), reqs = $('#cr-reqs');
  if (!pw) { bar.style.width = '0'; reqs.textContent = ''; crMatchState(); $('#cr-create').disabled = true; return; }
  const r = await invoke('password_strength', { password: pw });
  const filled = Math.max(1, 5 - r.problems.length);
  bar.style.width = (filled / 5 * 100) + '%';
  bar.style.background = r.acceptable ? 'var(--brand)' : filled >= 3 ? '#f59e0b' : 'var(--danger)';
  reqs.className = 'strength-reqs' + (r.acceptable ? ' ok' : '');
  reqs.textContent = r.acceptable ? 'Strong enough.' : 'Needs: ' + r.problems.join(', ');
  $('#cr-create').disabled = !r.acceptable || !$('#cr-user').value.trim() || !crMatchState();
});
crPass2.addEventListener('input', () => crPass.dispatchEvent(new Event('input')));
$('#cr-user').addEventListener('input', () => crPass.dispatchEvent(new Event('input')));
$('#cr-create').onclick = async () => {
  const btn = $('#cr-create');
  for (const id of ['#cr-user-err', '#cr-invite-err', '#cr-err']) fieldErr(id, '');
  busy(btn, true, 'Creating your account…');
  try {
    await invoke('create_account', {
      username: $('#cr-user').value.trim(),
      password: crPass.value,
      inviteCode: $('#cr-invite').value.trim() || null,
    });
    crPass.value = '';
    crPass2.value = '';
    $('#cr-invite').value = '';
    quickUnlockDue(); // a PIN is offered at the next unlock (11-welcome.js)
    await afterUnlock(); // it is open: all that goes with that, our own name included
  } catch (e) { createFailed(e); } finally {
    busy(btn, false);
    crPass.dispatchEvent(new Event('input')); // may it be pressed? (with the fields empty: no)
  }
};

// ── Unlock ────────────────────────────────────────────────────────────────────────
// The lock screen offers whatever quick-unlock methods exist (PIN, fingerprint) and
// keeps the password one tap away. `sec` decides what to show.
function renderUnlock() {
  const hasPin = !!(sec && sec.pin_set);
  const hasBio = !!(sec && sec.bio_enabled);
  $('#un-pin-area').hidden = !hasPin;
  $('#un-bio-btn').hidden = !hasBio;
  $('#un-pass-area').hidden = hasPin; // password stays reachable via the switch below
  $('#un-switch').hidden = !hasPin;
  $('#un-switch').textContent = 'Use password instead';
  $('#un-pin').value = '';
  $('#un-pass').value = '';
  fieldErr('#un-pin-err', '');
  fieldErr('#un-pass-err', '');
}
// The cursor where the typing goes. (Not under a fingerprint prompt: a phone would bring its
// keyboard up behind it.)
function focusUnlock() {
  if (sec && sec.bio_enabled) return;
  ($('#un-pin-area').hidden ? $('#un-pass') : $('#un-pin')).focus();
}
$('#un-switch').onclick = () => {
  const showingPin = !$('#un-pin-area').hidden;
  $('#un-pin-area').hidden = showingPin;
  $('#un-pass-area').hidden = !showingPin;
  $('#un-switch').textContent = showingPin ? 'Use PIN instead' : 'Use password instead';
  (showingPin ? $('#un-pass') : $('#un-pin')).focus();
};

$('#un-unlock').onclick = unlockNow;
$('#un-pass').addEventListener('keydown', (e) => { if (e.key === 'Enter') unlockNow(); });
let wrongPasswords = 0; // in a row
async function unlockNow() {
  const btn = $('#un-unlock'), field = $('#un-pass');
  const password = field.value;
  if (!password) return field.focus();
  if (btn.disabled) return; // one try at a time, also with Enter
  fieldErr('#un-pass-err', '');
  busy(btn, true, 'Unlocking…'); // Argon2 takes a moment by design — show it
  try {
    await invoke('unlock', { password });
  } catch (e) {
    const wrong = /^wrong password/.test(say(e));
    if (wrong) wrongPasswords++;
    // The vault cannot tell a wrong password from damage, and it is nearly always the password.
    fieldErr('#un-pass-err', !wrong ? say(e)
      : wrongPasswords < 4 ? 'Wrong password'
        : 'Wrong password. If you are sure that it is right, what is stored on this device may be damaged.');
    shake(field);
    field.focus(); field.select();
    return;
  } finally { busy(btn, false); }
  wrongPasswords = 0;
  field.value = '';
  await afterUnlock();
  offerQuickUnlock(password);
}

$('#un-pin-btn').onclick = pinUnlockNow;
$('#un-pin').addEventListener('keydown', (e) => { if (e.key === 'Enter') pinUnlockNow(); });
async function pinUnlockNow() {
  const pin = $('#un-pin').value;
  const btn = $('#un-pin-btn');
  if (!pin || btn.disabled) return;
  fieldErr('#un-pin-err', '');
  busy(btn, true, 'Unlocking…');
  try {
    await invoke('unlock_pin', { pin });
    $('#un-pin').value = '';
    afterUnlock();
  } catch (e) {
    // The counter may have wiped the PIN blob — re-render so password takes over.
    await refreshSec();
    renderUnlock();
    fieldErr($('#un-pin-area').hidden ? '#un-pass-err' : '#un-pin-err', pinSays(e));
    shake($('#un-pin-area').hidden ? $('#un-pass') : $('#un-pin'));
    focusUnlock();
  } finally { busy(btn, false); }
}

// "wrong PIN — 3 attempts left", as a sentence.
function pinSays(e) {
  const m = /^wrong PIN — (\d+) attempts? left/.exec(say(e));
  if (m) return `Wrong PIN. ${m[1]} ${m[1] === '1' ? 'try' : 'tries'} left`;
  return /^too many wrong PINs/.test(say(e)) ? 'Too many wrong PINs. Use your password' : say(e);
}

$('#un-bio-btn').onclick = bioUnlock;
// One prompt at a time: the OS dialog is modal, and asking again while it is up either
// throws or stacks a second one.
let bioPromptUp = false;
async function bioUnlock() {
  if (bioPromptUp) return;
  bioPromptUp = true;
  try {
    await invoke('unlock_bio');
    afterUnlock();
  } catch (_) { /* cancelled or invalidated — PIN/password remain on screen */ }
  finally { bioPromptUp = false; }
}

// E-11 — coming back to a locked app offers the fingerprint, instead of leaving a button
// to find.
//
// Only `boot()` did this, so it fired exactly once, on a cold start. Every other way of
// arriving at the lock screen — the app was already running and the user brought it
// forward, the idle timer locked it while it was in the background, or (the case that
// matters) an answered call brought the app forward to open the vault — left the user
// looking at a screen that could have asked and did not.
//
// `visibilitychange` is the right hook rather than `doLock`, and the distinction is
// deliberate: a *manual* lock does not change visibility, so tapping Lock is never
// answered by an instant "please authenticate", which would be the app arguing with a
// decision the user just made. Returning to the app is a different act, and that is what
// this listens for.
document.addEventListener('visibilitychange', () => {
  if (document.visibilityState !== 'visible') return;
  if (current !== 'unlock') return;
  if (!(sec && sec.bio_enabled)) return;
  bioUnlock();
});

// A short human-checkable fingerprint of a device identity key: the first 8 bytes of
// SHA-256, hex-grouped. Shown under the QR on the new device AND on the primary after
// scan/paste, so the user can confirm the code wasn't swapped in transit.
async function keyFingerprint(identityKeyB64) {
  try {
    const data = new TextEncoder().encode('sona-device-fpr|' + identityKeyB64);
    const digest = await crypto.subtle.digest('SHA-256', data);
    const hex = [...new Uint8Array(digest)].slice(0, 8)
      .map((b) => b.toString(16).padStart(2, '0')).join('');
    return (hex.match(/.{4}/g) || [hex]).join(' ');
  } catch (_) {
    // No SubtleCrypto (shouldn't happen in the Tauri webview) — show the key head raw.
    return identityKeyB64.slice(0, 19);
  }
}

// ── Idle auto-lock: any input counts as activity; the timer is a security setting ──
let lastActivity = Date.now();
['pointerdown', 'keydown', 'touchstart', 'wheel'].forEach((ev) =>
  // (The first touch after a long time is not activity: the device may have slept meanwhile.)
  document.addEventListener(ev, () => { if (idleTooLong()) lockIfIdle(); else lastActivity = Date.now(); }, { passive: true }));
const notInside = () => ['loading', 'connect', 'create', 'unlock'].includes(current);
const idleTooLong = () => !!sec && !!sec.lock_after_secs && !notInside() &&
  Date.now() - lastActivity >= sec.lock_after_secs * 1000;
setInterval(lockIfIdle, 5000);
async function lockIfIdle() {
  if (notInside()) { lastActivity = Date.now(); return; } // (it counts from the unlock)
  if (!sec || !sec.lock_after_secs) return;
  // A call in progress is not an idle app — the shell's own auto-lock waits calls out for
  // the same reason. Somebody watching a share, or a call running in its own window while
  // this one sits untouched, must not be hung up by the lock; the delay counts from the
  // call's end.
  // But a call the page only believes in (an end it missed) must not keep the lock off for
  // ever: once the delay has run out, the shell says whether there is a call; with none,
  // the stale call screen goes and the app locks as usual.
  const inCall = typeof callUi !== 'undefined' && !!callUi.mode;
  if (!inCall && idleWasCall) { idleWasCall = false; lastActivity = Date.now(); }
  if (inCall) idleWasCall = true; // the delay counts from the call's end, however short
  if (Date.now() - lastActivity < sec.lock_after_secs * 1000) return;
  if (inCall) {
    if (await shellHasCall()) { lastActivity = Date.now(); return; }
    if (callUi.mode) hideCall();
  }
  if (idleLocking) return;
  idleLocking = true;
  try { await doLock(true); } finally { idleLocking = false; }
}
let idleWasCall = false, idleLocking = false;
// Any call the shell holds — ringing, joining, running or reconnecting, 1:1 or group.
// Unknown (the command failed): treated as a call, the safe side for a call in progress.
async function shellHasCall() {
  try {
    const st = await invoke('call_status');
    return !!st && ['active', 'incoming', 'claiming', 'reconnecting', 'group_active', 'group_incoming', 'group_claiming'].some((k) => st[k]);
  } catch (_) { return true; }
}

async function doLock(auto) {
  try { await invoke('lock'); } catch (e) { return toast(say(e), 'err'); }
  // Locking ends any call (the shell hangs it up before the keys go): its overlay goes
  // too, or the unlock finds a "connected" call with nobody in it.
  if (callUi.mode) hideCall();
  closeModal(); hideCtx(); closeLightbox();
  if (!$('#scanui').hidden) $('#scan-cancel').click(); // the camera goes off
  // Locking drops the keys — drop the decrypted media this session cached too
  // (clear() runs each cache's onEvict: blob URLs revoked, audio released).
  clearMediaCaches();
  scrubDecryptedUi();
  await refreshSec();
  renderUnlock();
  show('unlock');
  if (auto) toast('Locked after inactivity');
}

// Locking drops the keys in the backend; this drops what they decrypted from the page.
//
// The screens are not destroyed when another one is shown — they are faded out and
// left in place. So behind the lock screen the open conversation, every chat-list
// preview, the pinned-message bar, the request list and the search box were all still
// in the document as plain text: there for anything that reads a window's contents
// rather than its pixels (the accessibility tree, a screen reader, a page inspector),
// and for as long as the app stayed locked. Everything removed here is rebuilt from
// the vault by the ordinary render path after the next unlock.
//
// Unsent text is the user's own and is kept: the composer is stashed as a draft (in
// memory, never on disk) and comes back when the conversation is reopened.
let scrubs = 0;
function scrubDecryptedUi() {
  scrubs++;
  try { closeMsgSheet(); closeMsel(); closeLightbox(); closeVidbox(); } catch (_) {}
  try { stopMotion(); } catch (_) {} // what is still being seen off is gone now
  try { stopTyping(); } catch (_) {}
  try { saveDraft(); } catch (_) {}
  try { clearReply(); } catch (_) {}
  try { closeStickerMaker(); closeStickerView(); } catch (_) {}
  // Lists and pictures: emptied. Each is filled again when its screen is next opened.
  for (const id of ['#th-thread', '#cps-grid', '#ch-list', '#rq-list', '#gs-members', '#ng-members',
    '#cs-qr', '#nc-recent', '#th-avatar', '#cs-avatar', '#gs-avatar']) {
    const box = $(id);
    if (box) box.replaceChildren();
  }
  // Names, safety numbers and the like: blanked (leaf text nodes only — never an
  // element that owns other elements).
  for (const id of ['#th-pintext', '#th-replytext', '#th-replyname', '#th-edithint', '#th-pickcount', '#th-name', '#th-sub', '#th-kc-num',
    '#th-safetynum', '#cs-name', '#cs-username', '#cs-nick-state', '#gs-name', '#gs-count', '#ch-me', '#se-user']) {
    const el = $(id);
    if (el && !el.firstElementChild) el.textContent = '';
  }
  for (const id of ['#nc-user', '#ng-name', '#ch-search']) {
    const el = $(id);
    if (el) el.value = '';
  }
  const pinbar = $('#th-pinbar');
  if (pinbar) pinbar.hidden = true;
  lastConvs = [];
  convPictures.clear();
  curPins = [];
  typingState.clear();
  // No conversation is open any more; a sync that lands while locked has nothing to
  // repaint into.
  cur = { kind: 'chat', peer: null, username: null, verified: false, safety: '', keyChanged: false, timer: null, blocked: false };
}

// ── PIN reminder (every Nth open, so the PIN isn't forgotten) ─────────────────────
function pinReminderModal() {
  const card = openModal(
    `<h3>Quick PIN check</h3>
     <p>Enter your unlock PIN so it stays in memory — yours, not the phone's. Wrong
        entries count against the ${sec ? sec.pin_attempts_left : 5}-attempt limit.</p>
     <input id="mo-pin" type="password" inputmode="numeric" maxlength="8" autocomplete="off" placeholder="PIN" />
     <button class="btn" id="mo-ok">Verify</button>
     <button class="btn btn-ghost btn-sm" id="mo-later">Later</button>`);
  const pinEl = card.querySelector('#mo-pin');
  setTimeout(() => pinEl.focus(), 100);
  const go = async () => {
    const pin = pinEl.value;
    if (!pin) return;
    try {
      await invoke('verify_pin', { pin });
      closeModal();
      toast('PIN confirmed', 'ok');
    } catch (e) {
      pinEl.value = '';
      toast(say(e), 'err');
      if (String(say(e)).includes('disabled')) closeModal();
    }
  };
  card.querySelector('#mo-ok').onclick = go;
  pinEl.addEventListener('keydown', (e) => { if (e.key === 'Enter') go(); });
  card.querySelector('#mo-later').onclick = closeModal;
}

