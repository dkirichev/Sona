// ── The chats on their way to a device that was linked ────────────────────────────
// On the new device: a line above the chat list that says how far they have come, gone when all
// are here. The newest messages are there from the start, so nothing waits for it. On the
// primary: how each device it linked is doing, in the list of devices.
let handover = { coming: false };

const many = (n) => n.toLocaleString('en-US');

function handoverText(h) {
  if (h.password) return 'Your chats are here. Tap to open them with your password.';
  if (!h.total) return h.quiet ? 'Your chats come once Sona is open on your other device' : 'Getting your chats…';
  const how = `${many(h.got)} of ${many(h.total)}`;
  return h.quiet ? `Older messages: ${how}. Open Sona on your other device.` : `Getting your chats… ${how}`;
}

function renderHandover(h) {
  handover = h || { coming: false };
  const row = $('#ch-handover');
  row.hidden = !handover.coming;
  $('#se-resync').disabled = handover.coming && !handover.password;
  $('#se-resync-text').textContent = !handover.coming ? 'Get my chats again'
    : handover.password ? 'Open my chats with my password' : handoverText(handover);
  if (row.hidden) return;
  $('#ch-handover-text').textContent = handoverText(handover);
  $('#ch-handover-bar').style.width = handover.total
    ? `${Math.round(100 * handover.got / handover.total)}%` : '0';
}

async function refreshHandover() {
  try { renderHandover(await invoke('handover_status')); } catch (_) { /* as it was */ }
}

listen('handover', (ev) => {
  const was = handover.coming;
  renderHandover(ev.payload);
  if (was && !handover.coming && current !== 'settings') toast('All your chats are here', 'ok');
});
// Whether it has gone quiet, only the clock tells.
setInterval(() => { if (handover.coming) refreshHandover(); }, 15000);

async function openHandover() {
  if (!handover.password) return;
  const password = await passwordPrompt('Open your chats',
    'Your other device sent them locked with your account password.');
  if (!password) return;
  try { await invoke('handover_open', { accountPassword: password }); }
  catch (e) { toast(sayNet(e), 'err'); }
  refreshHandover();
}
$('#ch-handover').onclick = openHandover;

// Linked device: everything once more, should something be missing.
$('#se-resync').onclick = async () => {
  if (handover.password) return openHandover();
  if (!(await confirmModal('Get your chats again?',
    'Your primary device sends everything it has once more. Nothing here is lost, and what you ' +
    'deleted on this device may come back.', 'Get them'))) return;
  try {
    await invoke('handover_again');
    toast('Asked your primary device', 'ok');
  } catch (e) { toast(sayNet(e), 'err'); }
  refreshHandover();
};

// Primary: a device linked by an older version asks for its chats: the password decides.
listen('resync_request', async (ev) => {
  const { sender_key, provisioning_id, link_secret_b64, parts } = ev.payload || {};
  if (!provisioning_id) return;
  const password = await passwordPrompt('Send your chats to your other device?',
    'One of your devices is asking for them. Your password protects them on the way.');
  if (!password) return;
  try {
    await invoke('fulfill_resync_cmd', {
      senderKey: sender_key, provisioningId: provisioning_id,
      linkSecretB64: link_secret_b64, accountPassword: password, parts: !!parts,
    });
    toast('Your chats are on their way', 'ok');
  } catch (e) { toast(say(e), 'err'); }
});

// Why a new device could not be approved.
function sayApproval(e) {
  const why = String(e);
  if (why.includes('proof-of-possession')) return 'This code was made for another username. Check the one typed on the new device.';
  if (why.includes('device limit')) return 'Your account has as many devices as it can. Revoke one first.';
  if (why.includes('unreadable link code')) return 'That is not a link code.';
  return sayNet(e);
}

// A device in the list of the primary that linked it (`state` of list_devices).
let handoverOut = null; // how far the chats that go out are
function handingNote(state) {
  if (!state) return '';
  return `<em class="dev-handing" data-state="${escapeHtml(state)}">${escapeHtml(handingText(state))}</em>`;
}
function handingText(state) {
  if (state === 'waiting') return 'Not opened yet. If it stays that way, it is removed by itself.';
  return handoverOut && handoverOut.total
    ? `Sending your chats… ${many(handoverOut.sent)} of ${many(handoverOut.total)}`
    : 'Sending your chats…';
}
listen('handover_out', (ev) => {
  handoverOut = ev.payload;
  for (const el of $$('.dev-handing[data-state="sending"]')) el.textContent = handingText('sending');
});
listen('devices', () => { handoverOut = null; if (current === 'settings') renderDevices(); });
