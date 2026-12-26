// ═══════════════════════════════════════════════════════════════════════════════
// Settings as a short menu: each row opens one section, Back returns to the menu. The sections
// are all in the page (index.html, `.set-sec`), and their rows are painted by the files they
// belong to, whether or not they are open.
// ═══════════════════════════════════════════════════════════════════════════════
let openSec = null; // the section that is open, or null: the menu
function showSection(name) {
  openSec = name;
  $('#se-menu').hidden = !!name;
  $$('.set-sec').forEach((s) => { s.hidden = s.dataset.sec !== name; });
  const row = name && $(`#se-menu [data-open="${name}"]`);
  $('#se-title').textContent = row ? row.dataset.title : 'Settings';
  $('[data-screen="settings"] .pane').scrollTop = 0;
}
// Back out of a section, to its row in the menu. False if none is open.
function leaveSection() {
  if (!openSec) return false;
  const was = openSec;
  showSection(null);
  $(`#se-menu [data-open="${was}"]`).focus();
  return true;
}
$$('#se-menu [data-open]').forEach((b) => {
  b.dataset.title = b.textContent.trim();
  b.onclick = () => {
    showSection(b.dataset.open);
    $('#se-back').focus(); // from there, Tab goes into the section
  };
});

// A row that is a switch: how it stands, for the eye and for a screen reader.
function setSwitch(id, on) { $(id).setAttribute('aria-checked', on ? 'true' : 'false'); }

// What a heading is about, behind its ⓘ.
$$('.infobtn').forEach((b) => {
  b.onclick = () => {
    const hint = $('#' + b.getAttribute('aria-controls'));
    hint.hidden = !hint.hidden;
    b.setAttribute('aria-expanded', String(!hint.hidden));
  };
});

// ── Invite someone: what they scan or paste on their first screen (11-welcome.js) ─
$('#se-relay-qr').onclick = async () => {
  let text;
  try { text = await invoke('relay_invite'); } catch (e) { return toast(say(e), 'err'); }
  const secret = !!(parseInvite(text) || {}).token;
  const card = openModal(
    `<h3>Invite someone</h3>
     <p>They scan this when they open Sona for the first time, or paste it as text.</p>
     <div class="invite-qr" id="mo-invite-qr"></div>
     ${secret ? '<p class="hint"><strong>Only for people you trust:</strong> this relay is private, and its access token is inside.</p>' : ''}
     <button class="btn" id="mo-invite-copy">Copy as text</button>
     <button class="btn btn-ghost btn-sm" id="mo-no">Close</button>`);
  qrInto(card.querySelector('#mo-invite-qr'), text, 'invite');
  card.querySelector('#mo-invite-copy').onclick = async () => {
    const ok = await copyText(text);
    toast(ok ? 'Invite copied' : 'Could not copy it', ok ? 'ok' : 'err');
  };
  card.querySelector('#mo-no').onclick = closeModal;
};
