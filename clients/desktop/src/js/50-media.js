// ── GIFs: search through the relay's privacy proxy (the GIF provider never sees this
//    client's IP — not for search, not for previews, not for the send). ─────────────
let gifOk = false; // relay capability; probed at unlock, re-probed until the relay answers
let gifAsked = false; // it answered, yes or no: nothing to ask again until the next unlock
let gifProbing = false;
// The probe is one HTTP GET. On Android a quick unlock (PIN/fingerprint/auto) lands
// here milliseconds after process start, before the network stack is ready — a single
// failed probe must not hide the GIF button for the whole session, so retry with
// backoff and re-probe on thread open until the relay has answered. A relay that answers
// "no GIFs here" has answered: it used to be asked four times per unlock and per thread.
async function probeGif() {
  if (gifOk || gifAsked || gifProbing) return;
  gifProbing = true;
  try {
    for (let i = 0; i < 4 && !gifAsked; i++) {
      if (i) await new Promise((r) => setTimeout(r, 2000 * i));
      try { gifOk = await invoke('gif_available'); gifAsked = true; } catch (_) { /* not reached */ }
    }
  } finally { gifProbing = false; }
  // The GIF surface is a tab inside the composer's emoji/GIF panel — a probe that
  // lands while the panel is already open reveals the tab in place.
  if (gifOk && cmpPanelOpen()) $('#cpt-gif').hidden = false;
}
$('#th-file').onchange = () => {
  const files = [...$('#th-file').files];
  $('#th-file').value = '';
  if (!files.length) return;
  // Android may hand them over a moment after the picker closed, and another chat be open.
  if (!cur.username || draftKey() !== pickedFor) return toast('Not attached: this is not the chat it was chosen for', 'err');
  enqueueFiles(files);
};

// ── Drag-and-drop a file onto the window → attachment queue ─────────────────────
//
// On desktop the SHELL takes the drop, not the page (Tauri's native drag-and-drop,
// which is the window default — `dragDropEnabled` must stay unset in tauri.conf.json).
// The page cannot do it: WebKitGTK, the Linux webview, hands a page a dragged file as
// a `text/uri-list` and never as `Files`, with `dataTransfer.files` empty even on
// `drop` — so an HTML5 drop zone never fires there, and the webview's own default for
// a dropped file is to *load it*, which replaced the whole app with the picture (or
// pasted the path into the composer). The native handler is given real paths by the
// toolkit before the webview is involved, tells us with `tauri://drag-*` events, and
// the file is then read by the backend (`dropped_file`, which only ever reads a path
// the toolkit reported for that drop). Same path on Windows and Linux.
//
// The files join the same queue the picker and paste feed: any type, 10 MB each.
const DROP_IMG_MIME = {
  png: 'image/png', jpg: 'image/jpeg', jpeg: 'image/jpeg', gif: 'image/gif',
  webp: 'image/webp', avif: 'image/avif', bmp: 'image/bmp',
};
function b64ToBytes(b64) {
  const bin = atob(b64);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}
(() => {
  const overlay = $('#th-drop');
  const hideDrop = () => { overlay.hidden = true; };
  const showDrop = () => {
    overlay.querySelector('span').textContent = stickerTabOpen() ? 'Drop to attach, or onto your stickers to make one' : 'Drop to attach';
    overlay.hidden = false;
  };
  // A conversation is open and it is the screen being looked at (not Settings, not
  // the lock screen — locking clears `cur`).
  const threadOpen = () => current === 'thread' && !!cur.peer;
  const canAttach = () => threadOpen() && !cur.keyChanged && !cur.left;
  // The native handler reports whatever the drag's URI list held, so a dragged link
  // or an image dragged from inside the page arrives here too. Only an absolute local
  // path is a file: /unix/path, C:\windows\path, \\server\share.
  const isFilePath = (p) => typeof p === 'string'
    && (p.startsWith('/') || /^[A-Za-z]:[\\/]/.test(p) || p.startsWith('\\\\'));
  const isWebLink = (p) => typeof p === 'string' && /^https?:\/\/\S+$/i.test(p);
  const baseName = (p) => p.replace(/[\\/]+$/, '').split(/[\\/]/).pop() || 'file';

  async function attachDropped(paths, at) {
    if (!threadOpen()) {
      // Signed in but no chat open: say where it goes. Anywhere else (locked,
      // onboarding) a drop is simply not for us.
      if (ORDER.indexOf(current) >= ORDER.indexOf('chats')) toast('Open a chat first, then drop the file on it');
      return;
    }
    if (cur.keyChanged) { toast('Verify the new key first', 'err'); return; }
    if (cur.left) { toast("You're no longer in this group", 'err'); return; }
    const into = draftKey();
    const files = [];
    for (const p of paths) {
      try {
        const f = await invoke('dropped_file', { path: p });
        const ext = ((/\.([A-Za-z0-9]+)$/.exec(f.name) || [])[1] || '').toLowerCase();
        files.push(new File([b64ToBytes(f.data_b64)], f.name, { type: DROP_IMG_MIME[ext] || '' }));
      } catch (e) {
        toast(`Can't attach "${baseName(p)}": ${say(e)}`, 'err');
      }
    }
    // The reads were async — only queue into the conversation they were dropped on.
    if (files.length && threadOpen() && draftKey() === into && !stickerTakes(files, at)) enqueueFiles(files);
  }

  listen('tauri://drag-enter', (ev) => {
    if (((ev.payload && ev.payload.paths) || []).some(isFilePath) && canAttach()) showDrop();
  });
  listen('tauri://drag-leave', hideDrop);
  listen('tauri://drag-drop', (ev) => {
    hideDrop();
    const dropped = (ev.payload && ev.payload.paths) || [];
    const paths = dropped.filter(isFilePath);
    // (Where, in this page's own pixels: GTK says it in those already.)
    const pos = ev.payload && ev.payload.position, k = /Linux/.test(navigator.userAgent) ? 1 : devicePixelRatio;
    const at = pos && { x: pos.x / k, y: pos.y / k };
    if (paths.length) { attachDropped(paths, at); return; }
    // A link dragged in from a browser: the native handler swallowed the drop, so put
    // the address where the webview would have — in the message being written.
    const links = dropped.filter(isWebLink);
    if (links.length && canAttach()) {
      const inp = $('#th-input');
      const lead = inp.value && !/\s$/.test(inp.value.slice(0, inp.selectionStart ?? inp.value.length)) ? ' ' : '';
      insertAtCaret(inp, lead + links.join(' '));
      inp.focus();
    }
  });

  // Webviews that DO give the page real File objects (Android, or any shell running
  // without the native handler) take the ordinary HTML5 route. On desktop these never
  // fire for a file — the native handler has the drop — and a drag that carries no
  // `Files` is deliberately left alone: cancelling it would tell the toolkit the
  // window refuses the drop, and the native handler would then never be given it.
  const hasFiles = (e) => [...((e.dataTransfer && e.dataTransfer.types) || [])].includes('Files');
  window.addEventListener('dragover', (e) => {
    if (!hasFiles(e)) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = canAttach() ? 'copy' : 'none';
    if (canAttach()) showDrop();
  });
  window.addEventListener('dragleave', (e) => {
    if (hasFiles(e) && !e.relatedTarget) hideDrop(); // left the window, not just an element
  });
  window.addEventListener('drop', (e) => {
    if (!hasFiles(e)) return;
    e.preventDefault(); hideDrop();
    if (!canAttach()) return;
    const files = [...((e.dataTransfer && e.dataTransfer.files) || [])];
    if (files.length && !stickerTakes(files, { x: e.clientX, y: e.clientY })) enqueueFiles(files);
  });
  window.addEventListener('dragend', hideDrop);
})();

// Paste an image (or any file) from the clipboard → enqueue. This is also how
// keyboard GIF/sticker insertion arrives on Android: Chromium translates the IME's
// commitContent into a paste event carrying the image as a clipboard file.
//
// Two extraction paths, because webviews genuinely differ: Chromium delivers the
// image in the paste event itself (files/items); WebKitGTK (the Linux desktop
// webview) fires the paste event with NO file payload for images — there the async
// clipboard API works, and we're inside the paste gesture it requires.
function filesFromClipboardEvent(e) {
  const out = [...(e.clipboardData?.files || [])];
  if (!out.length) {
    for (const it of e.clipboardData?.items || []) {
      if (it.kind === 'file') {
        const f = it.getAsFile();
        if (f) out.push(f);
      }
    }
  }
  return out;
}
async function readClipboardImages() {
  try {
    const items = await navigator.clipboard.read();
    const out = [];
    for (const item of items) {
      const type = (item.types || []).find((t) => t.startsWith('image/'));
      if (!type) continue;
      const blob = await item.getType(type);
      const ext = type.split('/')[1].replace('+xml', '');
      out.push(new File([blob], `pasted.${ext}`, { type }));
    }
    return out;
  } catch (_) {
    return []; // unsupported or denied: the sync path already had its chance
  }
}
function acceptPastedFiles(files) {
  if (cur.keyChanged) { toast('Verify the new key first', 'err'); return; }
  if (cur.left) { toast("You're no longer in this group", 'err'); return; }
  if (stickerTakes(files)) return;
  enqueueFiles(files);
}
// Android tier-3: the WebView never exposes clipboard images to JS in a textarea
// (empty paste events, clipboard.read() denied), so ask the native side to read the
// system clipboard directly. Runs only from an explicit paste gesture.
async function nativeClipboardImage() {
  if (!IS_ANDROID) return [];
  try {
    const r = await invoke('clipboard_image');
    if (!r || !r.b64) return [];
    return [new File([b64ToBytes(r.b64)], r.name || 'pasted.png', { type: r.mime || 'image/png' })];
  } catch (_) { return []; }
}
function handleClipboardPaste(e) {
  if (!cur.peer || stickerMakerOpen()) return; // no thread open, or one covered by the maker
  const files = filesFromClipboardEvent(e);
  if (files.length) {
    e.preventDefault();
    acceptPastedFiles(files);
    return;
  }
  // Nothing in the event: async fallbacks. No preventDefault — if the clipboard
  // turns out to be plain text, the default paste must still land.
  (async () => {
    let imgs = await readClipboardImages();
    if (!imgs.length) imgs = await nativeClipboardImage();
    if (!imgs.length) return;
    acceptPastedFiles(imgs);
    // Pasting an image-only clip can leave its content:// URI as text in the
    // composer (the paste menu coerces) — wipe that residue, keep real text.
    const inp = $('#th-input');
    if (/^content:\/\/\S*$/.test(inp.value.trim())) {
      inp.value = '';
      inp.style.height = 'auto';
    }
  })();
}
$('#th-input').addEventListener('paste', handleClipboardPaste);
// Desktop muscle memory: Ctrl+V with the thread (not the composer) focused still
// pastes the screenshot. Skip when the composer already handled it, and never steal
// pastes from other text fields (search, settings inputs…).
document.addEventListener('paste', (e) => {
  const t = e.target;
  if (t === $('#th-input') || (t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA'))) return;
  const thread = document.querySelector('.screen[data-screen="thread"]');
  if (!thread || !thread.classList.contains('is-active')) return;
  handleClipboardPaste(e);
});

// ── Outgoing typing indicator (B): throttle to ~1 send / 4s while typing, plus an
// explicit stop on send/idle. Backend drops it entirely when the privacy toggle is off.
let typingSentAt = 0;
let typingStopTimer = null;
function sendTypingSignal(typing) {
  const peer = cur.peer, username = cur.username, kind = cur.kind;
  if (!peer || peer === NOTE_PEER) return; // notes have no audience
  if (kind === 'group') invoke('set_group_typing', { groupId: peer, typing }).catch(() => {});
  else invoke('set_typing', { username, peer, typing }).catch(() => {});
}
function onComposerActivity() {
  const now = Date.now();
  if (now - typingSentAt > 4000) { typingSentAt = now; sendTypingSignal(true); }
  clearTimeout(typingStopTimer);
  typingStopTimer = setTimeout(stopTyping, 5000);
}
function stopTyping() {
  clearTimeout(typingStopTimer);
  if (typingSentAt) { typingSentAt = 0; sendTypingSignal(false); }
}

// Composer.
const input = $('#th-input');
// As high as what is written, up to six lines.
function fitInput() {
  input.style.height = 'auto';
  input.style.height = Math.min(input.scrollHeight, 120) + 'px';
}
input.addEventListener('input', () => {
  fitInput();
  if (editing) return; // a message being changed is not one being written
  if (input.value.trim()) onComposerActivity(); else stopTyping();
});
// Enter sends, on a keyboard. On a phone it is a new line, and the button beside it sends —
// unless the setting says otherwise.
const ENTER_KEY = 'sona-enter';
function enterSends() {
  const set = localStorage.getItem(ENTER_KEY);
  return set === null ? !TOUCH_UI : set === 'send';
}
function paintEnter() {
  input.setAttribute('enterkeyhint', enterSends() ? 'send' : 'enter');
  $('#se-enter').setAttribute('aria-checked', String(enterSends()));
}
// (Its row in the settings: `#se-enter` of index.html; put beside "typing" if there is none.)
(() => {
  let row = $('#se-enter');
  if (!row) {
    row = document.createElement('button');
    row.type = 'button';
    row.className = 'rowbtn';
    row.id = 'se-enter';
    row.setAttribute('role', 'switch');
    row.innerHTML = `<span class="rowico">${icon('keyboard')}</span>Enter key sends<i class="cset-switch"></i>`;
    $('#se-typing').after(row);
  }
  row.onclick = () => { localStorage.setItem(ENTER_KEY, enterSends() ? 'line' : 'send'); paintEnter(); };
  paintEnter();
})();
input.addEventListener('keydown', (e) => {
  if (e.key !== 'Enter' || e.isComposing) return; // (it ends a word being composed, in some scripts)
  if (e.ctrlKey || e.metaKey || (enterSends() && !e.shiftKey)) { e.preventDefault(); $('#th-form').requestSubmit(); }
});
$('#th-form').onsubmit = async (e) => {
  e.preventDefault();
  if (editing) return saveEdit();
  const text = input.value.trim();
  if (!text && !attachQueue.length) return;
  if (await tooLong(text) || input.value.trim() !== text) return; // it stays where it was written
  // Attachments queued? Send them (with this text as caption) instead of a plain message.
  if (attachQueue.length) { input.value = ''; input.style.height = 'auto'; stopTyping(); return sendQueue(text); }
  if (!text) return;
  input.value = ''; input.style.height = 'auto';
  updateCmp(); // programmatic clear fires no input event — reset to the idle chrome
  stopTyping();
  const rt = replyTo;
  clearReply();
  await sendTextMessage(text, rt);
};

