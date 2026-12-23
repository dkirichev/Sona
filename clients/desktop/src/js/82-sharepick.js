// ═══════════════════════════════════════════════════════════════════════════════
// Share picker — which screen, or which window.
//
// Desktop only: nothing leaves the machine until a source is picked here. Android
// keeps its old behaviour, where the share is the whole device and the system's own
// MediaProjection dialog is the consent step, so its share button goes straight
// through to `setScreenShare`.
//
// On Wayland an app cannot see what there is to share: the desktop shows that list
// itself, in a dialog of its own. Opening the picker there opens that dialog, and the
// picker says so, shows what was chosen in it, and keeps its own part: the sound, and
// the Share button. Nothing is sent before that is pressed, on any system.
//
// Owns `#call-share` (the control-bar button), because on desktop starting a share IS
// this flow. `setScreenShare` in 80-calls.js stays the only writer of the track.
// ═══════════════════════════════════════════════════════════════════════════════
// `opened` numbers the times the picker was opened, so that what an earlier opening was
// still waiting for does not land in this one. `system`: the desktop has the list.
// `asking`: its dialog is up. `asked` numbers the times it was put up, likewise.
// `note`: what went wrong with it, or why this desktop has none.
const sharePick = {
  open: false, opened: 0, tab: 'screen', sources: [], sel: null,
  system: false, asking: false, asked: 0, note: null,
};

// The line above the tiles, and the way (back) to the desktop's dialog.
function spRenderSystem() {
  const { system, asking, note, sources } = sharePick;
  $('#sp-system').hidden = !system && !note;
  $('.sp-tabs').hidden = system || !!note;
  $('#sp-grid').classList.toggle('one', system);
  const text = $('#sp-system-text');
  if (asking) {
    text.innerHTML = '<span class="spinner-sm"></span> Choose a screen or a window in the dialog your desktop has opened.';
  } else {
    // (With no desktop's list there may still be one of ours: X11 programs' windows.)
    text.textContent = (note && !system && sources.length ? `${note} Windows of X11 apps can still be shared:` : note)
      || (sources.length ? 'Nobody sees it until you press Share.'
        : 'Nothing chosen yet. Your desktop shows the list of screens and windows itself.');
  }
  const b = $('#sp-choose');
  b.hidden = !system || asking;
  b.textContent = sources.length ? 'Choose something else' : note ? 'Try again' : 'Choose what to share';
}

function spRender() {
  const all = sharePick.system || !!sharePick.note; // one short list, no tabs
  const rows = sharePick.sources.filter((s) => all || s.kind === sharePick.tab);
  const grid = $('#sp-grid');
  // Names and details are window titles — arbitrary text chosen by whatever program
  // opened the window — so they are escaped, and the preview is only emitted when it
  // is the inline PNG the backend is supposed to have produced.
  const thumb = (s) =>
    /^data:image\/png;base64,[A-Za-z0-9+/=]*$/.test(s.thumb || '')
      ? `<img src="${s.thumb}" alt="" draggable="false">`
      : '<span class="sp-noimg">No preview</span>';
  const picked = (s) => sharePick.sel && sharePick.sel.kind === s.kind && sharePick.sel.id === s.id;
  grid.innerHTML = rows
    .map(
      (s) => `<button class="sp-item${picked(s) ? ' sel' : ''}" role="radio"
          aria-checked="${picked(s)}" data-kind="${s.kind}" data-id="${s.id}">
        <span class="sp-thumb">${thumb(s)}<span class="sp-tick" aria-hidden="true"></span></span>
        <span class="sp-name">${escapeHtml(s.name)}</span>
        <span class="sp-detail">${escapeHtml(s.detail || '')}</span>
      </button>`
    )
    .join('');
  const empty = $('#sp-empty');
  empty.hidden = rows.length > 0 || all; // the line above says it instead
  empty.textContent = sharePick.tab === 'window'
    ? 'No open application windows to share.'
    : 'No screens found.';
  grid.querySelectorAll('.sp-item').forEach((b) => {
    b.onclick = () => {
      sharePick.sel = { kind: b.dataset.kind, id: Number(b.dataset.id) };
      spRender();
    };
  });
  // Name the pick on the button. A selection made on one tab stays made when you look
  // at the other — losing it would be worse — but then nothing on screen is
  // highlighted, and an enabled "Share" with no visible selection is a trap. Saying
  // "Share Screen 2" removes the doubt without throwing the choice away.
  const sel = sharePick.sel && sharePick.sources.find((s) => picked(s));
  $('#sp-go').textContent = sel ? `Share ${sel.name}` : 'Share';
  $('#sp-go').disabled = !sel;
  for (const t of $$('.sp-tab')) {
    const on = t.dataset.tab === sharePick.tab;
    t.classList.toggle('on', on);
    t.setAttribute('aria-selected', on ? 'true' : 'false');
  }
  spRenderSystem();
}

// `going`: closed by its Share button. Closed any other way, what the desktop granted (or
// is still asking about) is let go of: the desktop counts it as shared, and says so.
function closeSharePick({ going = false } = {}) {
  if (sharePick.open && sharePick.system && !going) {
    invoke('screen_pick_cancel').catch(() => {});
  }
  sharePick.open = false;
  sharePick.asking = false;
  sharePick.asked++; // an answer still to come is to nobody
  sharePick.sources = [];
  sharePick.sel = null;
  $('#sharepick').hidden = true;
  $('#sp-grid').innerHTML = ''; // drop the preview images; they are megabytes of data URLs
  if (typeof syncShareApps === 'function') syncShareApps(); // its app list is off screen now
}

async function openSharePick() {
  const opened = ++sharePick.opened;
  const gone = () => !sharePick.open || opened !== sharePick.opened;
  sharePick.open = true;
  sharePick.tab = 'screen';
  sharePick.sel = null;
  sharePick.sources = [];
  sharePick.system = false;
  sharePick.asking = false;
  sharePick.note = null;
  spRenderSystem();
  $('#sharepick').hidden = false;
  $('#sp-grid').innerHTML = '';
  $('#sp-empty').hidden = false;
  $('#sp-empty').innerHTML = '<span class="spinner-sm"></span> Looking for screens and windows…';
  $('#sp-go').textContent = 'Share'; // clear the last session's "Share <name>"
  $('#sp-go').disabled = true;
  // The checkbox starts wherever the call-settings switch is, and moves it if changed.
  await refreshScreenAudioAvail();
  if (gone()) return;
  $('#sp-audio').hidden = !callUi.screenAudioAvail;
  setShareAudioPref(shareAudioPref());
  // Focus inside the dialog so Escape reaches its handler (and screen readers land in
  // it) before the enumeration — which takes a moment — finishes.
  $('.sp-card').focus();
  let list;
  try {
    list = await invoke('screen_sources');
  } catch (e) {
    if (gone()) return;
    closeSharePick();
    toast(say(e), 'err');
    return;
  }
  if (gone()) return; // cancelled while we were enumerating
  if (list && list.system) { sharePick.system = true; await spChoose(); return; }
  sharePick.sources = (list && list.sources) || [];
  sharePick.note = (list && list.note) || null;
  // Preselect the primary screen so the obvious choice is one click, not two.
  const first = sharePick.sources.find((s) => s.kind === 'screen' && s.primary)
    || sharePick.sources.find((s) => s.kind === 'screen')
    || sharePick.sources[0];
  if (first) sharePick.sel = { kind: first.kind, id: first.id };
  spRender();
}

// Put up the desktop's dialog and show what was chosen in it. What was chosen before is
// let go of by asking again (the backend holds one at a time).
async function spChoose() {
  const asked = ++sharePick.asked;
  sharePick.asking = true;
  sharePick.sources = [];
  sharePick.sel = null;
  sharePick.note = null;
  spRender();
  let got = null;
  let note = null;
  try { got = await invoke('screen_pick'); } catch (e) { note = say(e); }
  if (!sharePick.open || asked !== sharePick.asked) {
    // The picker closed before the desktop was even asked, and was answered all the same.
    if (got && !sharePick.open && !callUi.screenOn) invoke('screen_pick_cancel').catch(() => {});
    return;
  }
  sharePick.asking = false;
  sharePick.note = note;
  if (got) {
    sharePick.sources = [got];
    sharePick.sel = { kind: got.kind, id: got.id };
  }
  spRender();
}

$('#sp-choose').onclick = () => spChoose();
$$('.sp-tab').forEach((t) => {
  t.onclick = () => { sharePick.tab = t.dataset.tab; spRender(); };
});
$('#sp-x').onclick = () => closeSharePick();
$('#sharepick').addEventListener('click', (e) => {
  if (e.target === $('#sharepick')) closeSharePick();
});
$('#sharepick').addEventListener('keydown', (e) => {
  if (e.key === 'Escape') { e.preventDefault(); closeSharePick(); }
});
$('#sp-audio').onclick = () => setShareAudioPref(!shareAudioPref());
$('#sp-go').onclick = async () => {
  const source = sharePick.sel;
  if (!source) return;
  // The call can end (or the share can be started elsewhere) while the picker is up.
  const going = callUi.mode === 'connected' && !callUi.screenOn;
  closeSharePick({ going });
  if (going) await setScreenShare(true, source);
};

$('#call-share').onclick = async () => {
  if (callUi.screenOn) { await setScreenShare(false); return; }
  // Whether the other person is sharing does not matter: both may share at once.
  if (IS_ANDROID) { await setScreenShare(true); return; }
  await openSharePick();
};

// The window we were sharing was closed. The backend has already stopped sending it (and
// will not substitute the desktop); take the track down like a manual stop. A `reason`
// says when it was something else (e.g. Android's consent declined).
function shareLost(p) {
  if (!callUi.screenOn) return;
  setScreenShare(false);
  toast(p.reason === 'declined' ? 'Screen share was not allowed'
    : p.reason ? 'Screen share ended' : 'Screen share ended — the shared window was closed');
}
