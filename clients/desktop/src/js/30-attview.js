// ═══════════════════════════════════════════════════════════════════════════════
// What a message carries, as it is shown: a picture, a video, a file. Split from 30-thread.js
// (no-monolith).
// ═══════════════════════════════════════════════════════════════════════════════
const IMG_EXT = /\.(png|jpe?g|gif|webp|avif|bmp)$/i;
const VIDEO_EXT = /\.(mp4|webm|mov|m4v|3gpp?|ogv)$/i;
function mimeFor(name) {
  const ext = (name.split('.').pop() || '').toLowerCase();
  return { png: 'image/png', jpg: 'image/jpeg', jpeg: 'image/jpeg', gif: 'image/gif',
           webp: 'image/webp', avif: 'image/avif', bmp: 'image/bmp' }[ext] || 'application/octet-stream';
}
function videoMime(name) {
  const ext = (String(name).split('.').pop() || '').toLowerCase();
  return { mp4: 'video/mp4', webm: 'video/webm', mov: 'video/quicktime', m4v: 'video/x-m4v',
           '3gp': 'video/3gpp', '3gpp': 'video/3gpp', ogv: 'video/ogg' }[ext] || 'video/mp4';
}
// Decrypt a video attachment to a session-lifetime blob URL (cached — a replay or a
// gallery open never re-downloads).
async function loadVideoUrl(peer, m) {
  let url = vidCache.get(m.msg_id);
  if (url) return url;
  const b64 = await invoke('fetch_attachment', { peer, msgId: m.msg_id });
  const bin = atob(b64);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  url = URL.createObjectURL(new Blob([bytes], { type: videoMime(m.body) }));
  vidCache.set(m.msg_id, url);
  return url;
}

// An attachment bubble: images decrypt + preview inline; videos get an inline player
// behind a tap-to-play tile (decrypting every video on render would hammer the relay);
// anything else is a file chip. Clicking a chip saves the decrypted file to Downloads.
function renderAttachment(el, m, time, uploading) {
  const name = m.body || 'file';
  if (VIDEO_EXT.test(name) && !uploading) {
    el.innerHTML =
      `<button type="button" class="att-vid" title="${escapeHtml(name)}">
         <span class="att-vid-play">${icon('play')}</span>
         <span class="att-vid-name">${escapeHtml(name)}</span>
       </button>${time}`;
    const peer = cur.peer;
    const tile = el.querySelector('.att-vid');
    tile.onclick = async (e) => {
      e.stopPropagation();
      tile.disabled = true;
      tile.querySelector('.att-vid-play').innerHTML = '<span class="spinner-sm"></span>';
      try {
        const url = await loadVideoUrl(peer, m);
        stopNowPlaying(); // a voice note must not talk over the video
        const wrap = document.createElement('div');
        wrap.className = 'att-vidwrap';
        const v = document.createElement('video');
        v.className = 'att-video';
        v.controls = true;
        v.playsInline = true;
        v.autoplay = true;
        v.src = url;
        wrap.appendChild(v);
        // The webview's native fullscreen control is dead on some platforms (no
        // fullscreen plumbing in the shell), so ship our own: expand into the
        // full-viewport video overlay, continuing from the inline position.
        const fs = document.createElement('button');
        fs.type = 'button'; fs.className = 'icon-btn att-vid-fs'; fs.title = 'Fullscreen';
        fs.innerHTML = icon('expand');
        fs.onclick = (e) => {
          e.stopPropagation();
          const at = v.currentTime;
          const paused = v.paused;
          v.pause();
          openVidbox(url, peer, m.msg_id);
          const bv = $('#vb2-video');
          const seek = () => { bv.currentTime = at; if (paused) bv.pause(); };
          if (bv.readyState >= 1) seek();
          else bv.addEventListener('loadedmetadata', seek, { once: true });
        };
        wrap.appendChild(fs);
        tile.replaceWith(wrap);
      } catch (err) {
        tile.disabled = false;
        tile.querySelector('.att-vid-play').innerHTML = icon('play');
        toast('Video failed: ' + say(err), 'err');
      }
    };
    return;
  }
  if (IMG_EXT.test(name) && (!uploading || m.preview)) return pictureIn(el, m, time);
  el.innerHTML = `${fileChipHtml(name, uploading ? 'encrypting & uploading…' : 'tap to save as…')}${time}`;
  if (!uploading) wireChip(el, m);
}

// ── A picture in its bubble ─────────────────────────────────────────────────────
// Its place is kept before it is there, if its size is known: from the message (`pic`), or from
// the last time it was shown. If not, the thread is held where it was as it comes.
const PIC_MAX = { w: 260, h: 300 }, PIC_LEAST = 44;
const picSizes = new Map(); // msg_id -> [width, height]
function picSize(w, h) {
  const k = Math.min(1, PIC_MAX.w / w, PIC_MAX.h / h);
  return [Math.max(PIC_LEAST, Math.round(w * k)), Math.max(PIC_LEAST, Math.round(h * k))];
}
function sizePic(node, size) {
  if (!size) return;
  const [w, h] = picSize(...size);
  node.style.width = `${w}px`;
  node.style.aspectRatio = `${w} / ${h}`;
  node.classList.add('sized');
}
// The size a picture turns out to have; null if it cannot be shown. (Not every webview says
// so of one it cannot read: it is not waited for without end.)
const picLoaded = (img) => new Promise((r) => {
  const done = () => { clearTimeout(late); img.onload = img.onerror = null; r(img.naturalWidth ? [img.naturalWidth, img.naturalHeight] : null); };
  const late = setTimeout(done, 3000);
  img.onload = img.onerror = done;
});
function pictureIn(el, m, time) {
  const name = m.body || 'file', peer = cur.peer;
  const size = m.pic || picSizes.get(m.msg_id);
  const make = (src) => {
    const img = document.createElement('img');
    img.className = 'att-img';
    img.alt = '';
    sizePic(img, size);
    img.src = src;
    return img;
  };
  if (m.preview) { // ours, on its way: what was chosen, at once
    el.innerHTML = `<span class="att-sending"></span>${time}`;
    el.firstChild.append(make(m.preview));
    return;
  }
  const open = (img) => {
    img.title = name + ' — click to view';
    img.onclick = () => openLightbox(img.src, peer, m.msg_id, img);
  };
  const have = imgCache.get(m.msg_id);
  if (have) { // shown before: drawn with the frame it comes in, so that a repaint does not blink
    el.innerHTML = time;
    const img = make(have);
    img.decoding = 'sync';
    open(img);
    el.prepend(img);
    return;
  }
  const load = async (old) => {
    const holder = document.createElement('div');
    holder.className = 'att-loading';
    holder.innerHTML = '<span class="spinner-sm"></span>';
    sizePic(holder, size);
    old.replaceWith(holder);
    const put = (node) => { if (holder.isConnected || !el.isConnected) holdPlace(() => holder.replaceWith(node)); };
    try {
      const src = `data:${mimeFor(name)};base64,` + await invoke('fetch_attachment', { peer, msgId: m.msg_id });
      imgCache.set(m.msg_id, src);
      const img = make(src);
      const got = await picLoaded(img);
      if (got) picSizes.set(m.msg_id, got);
      if (!size) sizePic(img, got);
      open(img);
      put(img);
    } catch (e) {
      const chip = document.createElement('div');
      const never = /cannot be shown/.test(say(e)); // (too large to draw, or no picture at all)
      chip.innerHTML = fileChipHtml(name, never ? 'cannot be shown — tap to save' : 'download failed — tap to retry');
      chip.onclick = () => (never ? saveAtt(peer, m.msg_id) : load(chip));
      put(chip);
    }
  };
  el.innerHTML = `<div></div>${time}`;
  load(el.firstChild);
}
function fileChipHtml(name, sub) {
  return `<span class="att-chip"><span class="att-ico">${icon('file')}</span><span><span class="att-name">${escapeHtml(name)}</span><span class="att-sub">${escapeHtml(sub)}</span></span></span>`;
}
function wireChip(el, m) {
  const chip = el.querySelector('.att-chip');
  if (chip) chip.onclick = () => saveAtt(cur.peer, m.msg_id);
}
async function saveAtt(peer, msgId) {
  try {
    const path = await invoke('save_attachment', { peer, msgId }); // native Save-As dialog
    if (path) toast('Saved to ' + path, 'ok'); // null = user cancelled
  } catch (e) { toast('Save failed: ' + say(e), 'err'); }
}
