// ═══════════════════════════════════════════════════════════════════════════════
// Making a sticker: the picture opens at once, what it is of is looked for meanwhile, and
// the background fades away. Whoever does not like the cut mends it with a brush, or draws
// around what they want.
//
// On the stage lies the "sheet", the size of the picture in its own pixels, moved and
// scaled as a whole by one CSS transform: zooming draws nothing. On it, from the bottom:
// the checkerboard, the whole picture (faint while mending, else unseen), the white
// outline, the cut, and the line being drawn around something. A brush only ever touches
// the cut, and of that only the pixels it went over (96-stickercut.js has the arithmetic).
// ═══════════════════════════════════════════════════════════════════════════════

// The longest side the picture is worked on at, and one too small to draw on is blown up to.
const MAKER_SIDE = 1280, MAKER_LEAST = 320;
// The outline and the previews are worked out on a small copy: this many pixels a side.
const MAKER_SMALL = 360;
const MAKER_HINTS = {
  none: 'Looks good? Save it. Or fix it with the tools.',
  erase: 'Paint over what should go',
  restore: 'Paint over what should come back',
  trace: 'Draw around what you want to keep',
};

let maker = null; // the sticker being made (see openStickerMaker), or null
let makersOpened = 0;

const stickerMakerOpen = () => !!maker;
const calm = () => window.matchMedia('(prefers-reduced-motion: reduce)').matches;

function makerDom() {
  let el = $('#stkmaker');
  if (el) return el;
  el = document.createElement('div');
  el.id = 'stkmaker';
  el.hidden = true;
  el.innerHTML = `
    <div class="mk-panel" tabindex="-1" role="dialog" aria-modal="true" aria-label="New sticker">
      <header class="mk-head">
        <button class="icon-btn" type="button" id="mk-close" aria-label="Close">${icon('x')}</button>
        <b>New sticker</b>
        <button class="icon-btn" type="button" id="mk-undo" aria-label="Undo" title="Undo (Ctrl+Z)">${icon('undo')}</button>
        <button class="icon-btn" type="button" id="mk-redo" aria-label="Redo" title="Redo (Ctrl+Shift+Z)">${icon('redo')}</button>
      </header>
      <div class="mk-stage" id="mk-stage">
        <div class="mk-sheet" id="mk-sheet">
          <canvas class="mk-whole" id="mk-whole"></canvas>
          <canvas class="mk-line" id="mk-line"></canvas>
          <canvas class="mk-cut" id="mk-cut"></canvas>
          <svg class="mk-trace" id="mk-trace" aria-hidden="true"><path class="mk-t1"/><path class="mk-t2"/></svg>
          <div class="mk-shine" id="mk-shine" hidden></div>
        </div>
        <div class="mk-ring" id="mk-ring" hidden></div>
        <canvas class="mk-loupe" id="mk-loupe" width="220" height="220" hidden></canvas>
        <div class="mk-say" id="mk-say" role="status" hidden></div>
        <button class="icon-btn mk-eye" type="button" id="mk-eye" aria-label="Show what is cut away" title="Show what is cut away">${icon('eye')}</button>
        <div class="mk-bad" id="mk-bad" hidden>
          ${icon('image')}<p></p><button class="btn btn-sm" type="button" id="mk-other">Choose another picture</button>
        </div>
      </div>
      <div class="mk-side">
        <div class="mk-tools" role="group" aria-label="Tools">
          <button type="button" class="mk-tool" data-tool="erase">${icon('erase')}<span>Erase</span></button>
          <button type="button" class="mk-tool" data-tool="restore">${icon('restore')}<span>Restore</span></button>
          <button type="button" class="mk-tool" data-tool="trace">${icon('trace')}<span>Trace</span></button>
        </div>
        <div class="mk-row">
          <p class="mk-hint" id="mk-hint"></p>
          <label class="mk-size" id="mk-size" hidden>
            <i class="mk-dot"></i><input type="range" min="8" max="120" step="1" id="mk-brush" aria-label="Brush size" /><i class="mk-dot big"></i>
          </label>
        </div>
        <div class="mk-chips">
          <button type="button" class="mk-chip" id="mk-auto">${icon('wand')}Auto cut</button>
          <button type="button" class="mk-chip" id="mk-reset">${icon('image')}Whole photo</button>
          <button type="button" class="mk-chip" id="mk-outline" aria-pressed="true">${icon('check')}Outline</button>
        </div>
        <div class="mk-foot">
          <div class="mk-look" aria-hidden="true"><canvas id="mk-look"></canvas><span>${hhmm(Date.now() / 1000)}${icon('checks')}</span></div>
          <button class="btn btn-ghost" type="button" id="mk-save">Save</button>
          <button class="btn" type="button" id="mk-send">Save &amp; send</button>
        </div>
      </div>
    </div>`;
  document.body.appendChild(el);
  wireMaker(el);
  return el;
}

// ── Opening ─────────────────────────────────────────────────────────────────────
// `source`: a File, or the address of a picture (a data URL), or a promise of either.
async function openStickerMaker(source) {
  if (maker) return;
  closeCmpPanelKeyboard();
  const el = makerDom();
  const m = maker = {
    nth: ++makersOpened,  // (its number is all that may outlive it: it has the picture)
    chat: draftKey(),     // where "Save & send" sends to
    w: 0, h: 0,
    cut: null,            // StickerCut
    own: null,            // the picture's own transparency, if it has any
    pixels: null,         // ImageData: the picture, its alpha what is kept
    auto: null,           // the mask that was proposed
    search: 'no',         // 'no' | 'on' | 'done' | 'none'
    tool: 'none',
    faint: false, faintChosen: false, // what is cut away shows faintly
    brush: TOUCH_UI ? 44 : 34,        // across, on the screen
    outline: true,
    view: { s: 1, x: 0, y: 0, fit: 1 },
    opener: document.activeElement,
  };
  el.hidden = false;
  el.classList.add('opening');
  $('#mk-bad').hidden = true;
  el.classList.remove('bad');
  $('#mk-brush').value = m.brush;
  $('#mk-stage').classList.remove('ready');
  makerSay('Opening…', true);
  paintMaker();
  el.querySelector('.mk-panel').focus({ preventScroll: true });
  let pic;
  try { pic = await readPicture(await source); }
  catch (e) {
    if (maker === m) makerCannot(e);
    return;
  }
  if (maker !== m) return;
  startMaker(m, pic);
}
// A phone's keyboard must not come up under the maker.
function closeCmpPanelKeyboard() { const i = $('#th-input'); if (document.activeElement === i) i.blur(); }

// Read a picture into a canvas no larger than is worked on. The browser turns it the way it
// was taken, draws a moving one's first frame, and an SVG at whatever size it is asked for.
async function readPicture(source) {
  const url = typeof source === 'string' ? source : URL.createObjectURL(source);
  try {
    const img = new Image();
    await new Promise((ok, no) => {
      img.onload = ok;
      img.onerror = () => no(new Error('unreadable'));
      img.src = url;
    }).catch(async (e) => { throw (await fileGone(source)) ? new Error(FILE_GONE) : e; });
    let w = img.naturalWidth, h = img.naturalHeight;
    const drawn = /svg/i.test(source.type || '') || /^data:image\/svg/i.test(url);
    if (!w || !h) w = h = MAKER_SIDE; // an SVG that says nothing of its size
    const long = Math.max(w, h);
    const k = drawn ? MAKER_SIDE / long
      : long > MAKER_SIDE ? MAKER_SIDE / long : Math.max(1, MAKER_LEAST / long);
    w = Math.max(1, Math.round(w * k));
    h = Math.max(1, Math.round(h * k));
    const c = document.createElement('canvas');
    c.width = w; c.height = h;
    const g = c.getContext('2d', { willReadFrequently: true });
    g.imageSmoothingQuality = 'high';
    g.drawImage(img, 0, 0, w, h);
    return { w, h, data: g.getImageData(0, 0, w, h) };
  } finally {
    if (typeof source !== 'string') URL.revokeObjectURL(url);
  }
}
function makerCannot(e) {
  makerSay('');
  const box = $('#mk-bad');
  box.hidden = false;
  $('#stkmaker').classList.add('bad');
  box.querySelector('p').textContent = e && e.message === 'unreadable'
    ? 'Sona can’t open this picture. Try a JPEG or PNG.'
    : e && e.message === FILE_GONE ? FILE_GONE
    : 'This picture can’t be opened: ' + say(e);
  paintMaker();
}

function startMaker(m, pic) {
  Object.assign(m, { w: pic.w, h: pic.h, pixels: pic.data, cut: new StickerCut(pic.w, pic.h) });
  for (const id of ['#mk-whole', '#mk-cut']) { $(id).width = m.w; $(id).height = m.h; }
  const sheet = $('#mk-sheet');
  sheet.style.width = m.w + 'px';
  sheet.style.height = m.h + 'px';
  $('#mk-trace').setAttribute('viewBox', `0 0 ${m.w} ${m.h}`);
  $('#mk-whole').getContext('2d').putImageData(pic.data, 0, 0);
  const small = Math.min(1, MAKER_SMALL / Math.max(m.w, m.h));
  m.small = { w: Math.max(1, Math.round(m.w * small)), h: Math.max(1, Math.round(m.h * small)) };
  m.scratch = document.createElement('canvas');
  // A picture that is cut out already keeps its own outline.
  const px = pic.data.data;
  let clear = 0;
  for (let i = 3; i < px.length; i += 4) if (px[i] < 16) clear++;
  if (clear > m.w * m.h * 0.02) {
    m.own = new Uint8Array(m.w * m.h);
    for (let i = 0; i < m.own.length; i++) m.own[i] = px[i * 4 + 3];
  }
  fitMaker();
  repaintCut(m.cut.all());
  makerSay('');
  $('#mk-stage').classList.add('ready');
  $('#stkmaker').classList.remove('opening');
  if (m.own) { m.search = 'done'; m.auto = m.cut.mask.slice(); } else findSubject(m);
  afterCut();
}

// ── The proposal ────────────────────────────────────────────────────────────────
async function findSubject(m) {
  m.search = 'on';
  makerSay('Finding the subject…', true);
  $('#mk-shine').hidden = false;
  paintMaker();
  const alpha = await askFind(m);
  if (maker !== m) return;
  $('#mk-shine').hidden = true;
  if (!alpha) {
    m.search = 'none';
    if (m.tool === 'none') pickTool('trace');
    makerSay('Couldn’t find a clear subject.');
    afterCut();
    return;
  }
  m.search = 'done';
  m.auto = alpha;
  if (m.cut.canUndo || m.cut.canRedo || m.drawing) { // they began by hand: theirs stays
    makerSay('Found the subject. Tap “Auto cut” to use it.', false, 4000);
    paintMaker();
    return;
  }
  makerSay('');
  m.cut.mask = alpha.slice(); // the proposal is where one starts: nothing to undo
  const whole = $('#mk-whole');
  if (!calm()) {
    // The background fades away from around the cut.
    whole.style.transition = 'none';
    whole.style.opacity = 1;
    whole.style.visibility = 'visible';
    void whole.offsetWidth;
    whole.style.transition = '';
  }
  repaintCut(m.cut.all());
  afterCut();
  paintMaker();
}

// Hand the picture to the shell, with (`drawn`) one more byte for every pixel or (`outline`)
// the wish for a white border. As it is; Android's webview cannot, and sends base64.
function sendPicture(cmd, { drawn, outline } = {}) {
  const { w, h, pixels: { data } } = maker;
  let bytes = new Uint8Array(data.buffer);
  if (drawn) {
    bytes = new Uint8Array(w * h * 5);
    bytes.set(data);
    bytes.set(drawn, w * h * 4);
  }
  if (IS_ANDROID) return invoke(cmd, { w, h, outline: !!outline, rgba: toB64(bytes) });
  const headers = { 'x-width': String(w), 'x-height': String(h) };
  if (outline) headers['x-outline'] = '1';
  return invoke(cmd, bytes, { headers });
}
// How much of each pixel belongs to what the shell found, or null.
async function askFind(m, more) {
  try {
    const bytes = asBytes(await sendPicture('sticker_find', more));
    if (bytes[0] === 1 && bytes.length === m.w * m.h + 1) return bytes.slice(1);
  } catch (e) { console.warn('sticker_find', e); }
  return null;
}

// ── Painting ────────────────────────────────────────────────────────────────────
// Bring the cut on the sheet up to date within `box`.
function repaintCut(box) {
  if (!box || !box.w || !box.h) return;
  const { cut: { mask }, own, pixels, w } = maker;
  const px = pixels.data;
  for (let y = box.y; y < box.y + box.h; y++) {
    let i = y * w + box.x;
    for (let x = 0; x < box.w; x++, i++) px[i * 4 + 3] = own ? mask[i] * own[i] / 255 : mask[i];
  }
  $('#mk-cut').getContext('2d').putImageData(pixels, 0, 0, box.x, box.y, box.w, box.h);
}

// The mask has a new shape: the outline and the previews follow, on a small copy — at most
// every so often while a brush is moving.
let afterCutTimer = null;
function afterCut(soon) {
  if (soon) {
    if (!afterCutTimer) afterCutTimer = setTimeout(() => { afterCutTimer = null; if (maker) afterCut(); }, 90);
    return;
  }
  clearTimeout(afterCutTimer); afterCutTimer = null;
  const m = maker;
  if (!m || !m.cut) return;
  // Which of the two it could go back to it is already.
  if (!m.drawing) m.is = m.auto && sameMask(m.cut.mask, m.auto) ? 'auto' : sameMask(m.cut.mask, 255) ? 'whole' : null;
  const { w, h } = m.small;
  const c = m.scratch;
  if (c.width !== w || c.height !== h) { c.width = w; c.height = h; }
  const g = c.getContext('2d', { willReadFrequently: true });
  g.clearRect(0, 0, w, h);
  g.imageSmoothingQuality = 'high';
  g.drawImage($('#mk-cut'), 0, 0, w, h);
  const px = g.getImageData(0, 0, w, h).data;
  const box = visibleRect(px, w, h, 4, 3);
  m.empty = !box;
  const line = $('#mk-line');
  // Room for an outline that goes past the picture's edge.
  const r = box ? outlineWidth(Math.max(box.w, box.h)) : 0;
  const pad = Math.ceil(r) + 1, W = w + 2 * pad, H = h + 2 * pad;
  if (line.width !== W || line.height !== H) { line.width = W; line.height = H; }
  const lg = line.getContext('2d');
  lg.clearRect(0, 0, W, H);
  if (box && m.outline) {
    const alpha = new Uint8Array(W * H);
    for (let y = 0; y < h; y++) for (let x = 0; x < w; x++) alpha[(y + pad) * W + pad + x] = px[(y * w + x) * 4 + 3];
    const white = outlineOf(alpha, W, H, r);
    const out = lg.createImageData(W, H);
    out.data.fill(255);
    for (let i = 0; i < white.length; i++) out.data[i * 4 + 3] = white[i];
    lg.putImageData(out, 0, 0);
  }
  const k = m.w / w;
  Object.assign(line.style, { left: -pad * k + 'px', top: -pad * k + 'px', width: W * k + 'px', height: H * k + 'px' });
  const look = $('#mk-look'), side = 256;
  look.width = look.height = side;
  if (box) {
    const lk = look.getContext('2d');
    lk.imageSmoothingQuality = 'high';
    const s = (side - 8) / (Math.max(box.w, box.h) + (m.outline ? 2 * r : 0));
    const x = side / 2 - (box.x + box.w / 2) * s, y = side / 2 - (box.y + box.h / 2) * s;
    lk.drawImage(line, x - pad * s, y - pad * s, W * s, H * s);
    lk.drawImage(c, x, y, w * s, h * s);
  }
  paintMaker();
}

// The controls, as things stand.
function paintMaker() {
  const m = maker;
  if (!m) return;
  const ready = !!m.cut;
  $('#mk-undo').disabled = !(ready && m.cut.canUndo);
  $('#mk-redo').disabled = !(ready && m.cut.canRedo);
  for (const t of $$('.mk-tool')) {
    t.disabled = !ready;
    t.setAttribute('aria-pressed', String(t.dataset.tool === m.tool));
  }
  const brush = m.tool === 'erase' || m.tool === 'restore';
  $('#mk-size').hidden = !brush;
  $('#mk-hint').hidden = brush;
  $('#mk-hint').textContent = !ready ? '' : m.empty ? 'Nothing is left. Undo, or go back to the whole photo.'
    : m.search === 'on' && m.tool === 'none' ? 'You can also start by hand now' : MAKER_HINTS[m.tool];
  $('#mk-auto').disabled = !ready || m.search === 'on' || m.is === 'auto';
  $('#mk-reset').disabled = !ready || m.is === 'whole';
  $('#mk-outline').disabled = !ready;
  $('#mk-outline').setAttribute('aria-pressed', String(m.outline));
  $('#mk-eye').hidden = !ready;
  $('#mk-eye').setAttribute('aria-pressed', String(m.faint));
  $('#mk-stage').classList.toggle('faint', m.faint);
  $('#mk-stage').dataset.tool = m.tool;
  // While nothing is cut, the picture is just that, and until it is known whether something
  // will be there is nothing to save.
  const uncut = ready && !m.cut.canUndo && (m.search === 'on' || m.search === 'none');
  $('#mk-stage').classList.toggle('uncut', uncut);
  const ok = ready && !(uncut && m.search === 'on') && !m.empty && !m.busy;
  $('#mk-save').disabled = !ok;
  $('#mk-send').disabled = !ok;
  if (ready) $('#mk-whole').style.opacity = $('#mk-whole').style.visibility = '';
}

let makerSayTimer = null;
function makerSay(text, working, ms) {
  clearTimeout(makerSayTimer);
  const s = $('#mk-say');
  s.hidden = !text;
  s.textContent = text;
  s.classList.toggle('working', !!working);
  if (ms) makerSayTimer = setTimeout(() => { s.hidden = true; }, ms);
}

function pickTool(tool) {
  const m = maker;
  if (!m || !m.cut) return;
  m.tool = m.tool === tool ? 'none' : tool;
  // Restoring and drawing around need what was cut away to be seen, unless they chose.
  if (!m.faintChosen) m.faint = m.tool === 'restore' || m.tool === 'trace';
  if (m.search !== 'on') makerSay('');
  $('#mk-ring').hidden = true;
  paintMaker();
}

// ── Zoom and pan ────────────────────────────────────────────────────────────────
function placeSheet() {
  const { x, y, s } = maker.view;
  const sheet = $('#mk-sheet');
  sheet.style.transform = `translate(${x}px, ${y}px) scale(${s})`;
  sheet.style.setProperty('--mk-px', 1 / s + 'px'); // one screen pixel, on the sheet
  $('#mk-stage').classList.toggle('zoomed', s > maker.view.fit * 1.01);
}
// The whole picture, as large as it goes (a small one not blown up beyond recognition).
function fitMaker() {
  const m = maker;
  if (!m || !m.w) return;
  const r = $('#mk-stage').getBoundingClientRect();
  if (!r.width || !r.height) return;
  const room = 16;
  const s = Math.max(0.02, Math.min((r.width - 2 * room) / m.w, (r.height - 2 * room) / m.h, 4));
  m.view = { s, fit: s, x: (r.width - m.w * s) / 2, y: (r.height - m.h * s) / 2 };
  placeSheet();
}
function zoomMaker(by, cx, cy) {
  const v = maker.view;
  const s = Math.max(v.fit, Math.min(v.s * by, Math.max(v.fit * 10, 4)));
  v.x = cx - (cx - v.x) * (s / v.s);
  v.y = cy - (cy - v.y) * (s / v.s);
  v.s = s;
  keepSheetInSight();
}
// It may be moved about, not lost: some of it stays in the middle of the stage, and fitted
// it stays where it is.
function keepSheetInSight() {
  const m = maker, v = m.view;
  const r = $('#mk-stage').getBoundingClientRect();
  const axis = (at, size, view) => (size <= view
    ? (view - size) / 2
    : Math.max(view * 0.6 - size, Math.min(view * 0.4, at)));
  v.x = axis(v.x, m.w * v.s, r.width);
  v.y = axis(v.y, m.h * v.s, r.height);
  placeSheet();
}

// ── Fingers, mice, pens ─────────────────────────────────────────────────────────
function wireMaker(el) {
  const stage = $('#mk-stage'), ring = $('#mk-ring');
  const down = new Map(); // pointers on the stage: id -> { x, y }
  let act = null;         // what they are doing: { kind: 'brush' | 'trace' | 'pan' | 'pinch', … }
  let space = false, frame = 0, tap = null, mine = 0;
  const at = (e) => { const r = stage.getBoundingClientRect(); return { x: e.clientX - r.left, y: e.clientY - r.top }; };
  const onSheet = (p) => { const v = maker.view; return { x: (p.x - v.x) / v.s, y: (p.y - v.y) / v.s }; };

  const showRing = (p) => {
    const brush = maker && (maker.tool === 'erase' || maker.tool === 'restore');
    ring.hidden = !brush || !p;
    if (ring.hidden) return;
    ring.style.width = ring.style.height = maker.brush + 'px';
    ring.style.transform = `translate(${p.x - maker.brush / 2}px, ${p.y - maker.brush / 2}px)`;
  };

  // A finger covers what it is doing: a round window in the corner it is not in shows it.
  const loupe = $('#mk-loupe');
  const showLoupe = (p) => {
    loupe.hidden = !p;
    if (!p) return;
    const m = maker, r = stage.getBoundingClientRect(), side = 220, g = loupe.getContext('2d');
    if (loupe.width !== side) loupe.width = loupe.height = side; // (the last maker emptied it as it closed)
    loupe.classList.toggle('right', p.x < r.width / 2 && p.y < 190);
    const q = onSheet(p), k = m.view.s * 1.5 * (side / 110); // half as large again as on the stage
    const at = (c, x, y, w, h) => g.drawImage(c, side / 2 + (x - q.x) * k, side / 2 + (y - q.y) * k, w * k, h * k);
    g.fillStyle = '#12181d';
    g.fillRect(0, 0, side, side);
    if (m.faint) { g.globalAlpha = 0.28; at($('#mk-whole'), 0, 0, m.w, m.h); g.globalAlpha = 1; }
    const line = $('#mk-line'), px = (v) => parseFloat(v);
    if (line.width > 1 && !stage.classList.contains('uncut')) at(line, px(line.style.left), px(line.style.top), px(line.style.width), px(line.style.height));
    at($('#mk-cut'), 0, 0, m.w, m.h);
    g.lineWidth = 3;
    g.strokeStyle = '#fff';
    g.beginPath();
    if (act && act.kind === 'trace') for (const t of act.points) g.lineTo(side / 2 + (t.x - q.x) * k, side / 2 + (t.y - q.y) * k);
    else g.arc(side / 2, side / 2, m.brush / 2 / m.view.s * k, 0, 7);
    g.stroke();
  };

  // Points come faster than frames: what came since the last one is drawn in one go.
  const draw = () => {
    frame = 0;
    const m = maker;
    if (!m || !act) return;
    if (act.kind === 'brush' && act.todo.length) {
      const r = maker.brush / 2 / m.view.s, keep = m.tool === 'restore';
      let box = null;
      for (const p of act.todo) {
        box = joinRect(box, m.cut.segment(act.last.x, act.last.y, p.x, p.y, r, keep));
        act.last = p;
      }
      act.todo = [];
      repaintCut(box);
      afterCut(true);
    } else if (act.kind === 'trace') {
      showTrace(tracePath(act.points));
    }
    if (act.finger) showLoupe(act.finger);
  };
  const soon = () => { if (!frame) frame = requestAnimationFrame(draw); };

  // (Times are the events' own: a page that is behind must not take two taps for one.)
  const beginStroke = (p, since) => {
    const m = maker, q = onSheet(p);
    m.drawing = true;
    if (m.tool === 'trace') { act = { kind: 'trace', points: [q], from: p }; return; }
    m.cut.begin();
    act = { kind: 'brush', last: q, todo: [q], since };
    makerSay(m.search === 'on' ? 'Finding the subject…' : '', m.search === 'on');
    soon();
  };
  const endStroke = () => {
    const m = maker;
    if (!act) return;
    m.drawing = false;
    if (act.kind === 'brush') {
      draw();
      m.cut.end();
      afterCut();
    } else if (act.kind === 'trace') {
      finishTrace(act.points);
    }
    act = null;
    showLoupe(null);
  };
  const dropStroke = () => {
    maker.drawing = false;
    showLoupe(null);
    if (act && act.kind === 'brush') { repaintCut(maker.cut.abandon()); afterCut(); }
    showTrace('');
    act = null;
  };

  stage.addEventListener('pointerdown', (e) => {
    const m = maker;
    if (!m || !m.cut || e.target.closest('button')) return;
    // (Whatever a maker that was closed under a finger left.)
    if (m.nth !== mine) { mine = m.nth; act = tap = null; down.clear(); }
    if (e.pointerType === 'mouse' && e.button !== 0 && e.button !== 1) return;
    e.preventDefault();
    try { stage.setPointerCapture(e.pointerId); } catch (_) {}
    const p = at(e);
    down.set(e.pointerId, p);
    if (down.size === 2) {
      // A second finger: they are zooming. What the first one has painted so far it painted
      // while the hand was coming down.
      if (act && act.kind === 'brush' && e.timeStamp - act.since > 350) endStroke(); else dropStroke();
      const [a, b] = [...down.values()];
      act = { kind: 'pinch', d: Math.hypot(a.x - b.x, a.y - b.y), x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 };
      showRing(null);
      return;
    }
    if (down.size > 2) return;
    // Twice in one place, zoomed in: the whole picture again. (The first tap's dab goes.)
    const twice = tap && e.timeStamp - tap.t < 300 && Math.hypot(p.x - tap.x, p.y - tap.y) < 14;
    if (twice && m.view.s > m.view.fit * 1.01) {
      if (tap.dabbed && m.cut.canUndo) { repaintCut(m.cut.undo()); m.cut.undone.pop(); afterCut(); }
      tap = null;
      fitMaker();
      return;
    }
    tap = { x: p.x, y: p.y, t: e.timeStamp, dabbed: false };
    if (e.button === 1 || space || m.tool === 'none') act = { kind: 'pan', x: p.x, y: p.y };
    else beginStroke(p, e.timeStamp);
    if (e.pointerType === 'touch' && act.kind !== 'pan') { act.finger = p; soon(); }
    showRing(act.kind === 'brush' ? p : null);
  });
  stage.addEventListener('pointermove', (e) => {
    const m = maker;
    if (!m || !m.cut) return;
    const p = at(e);
    if (!down.has(e.pointerId)) { if (e.pointerType !== 'touch') showRing(p); return; }
    const was = down.get(e.pointerId);
    down.set(e.pointerId, p);
    if (tap && Math.hypot(p.x - tap.x, p.y - tap.y) > 8) tap = null;
    if (!act) return;
    if (act.kind === 'pinch' && down.size === 2) {
      const [a, b] = [...down.values()];
      const d = Math.hypot(a.x - b.x, a.y - b.y), x = (a.x + b.x) / 2, y = (a.y + b.y) / 2;
      m.view.x += x - act.x;
      m.view.y += y - act.y;
      zoomMaker(act.d > 0 ? d / act.d : 1, x, y);
      Object.assign(act, { d, x, y });
    } else if (act.kind === 'pan') {
      m.view.x += p.x - was.x;
      m.view.y += p.y - was.y;
      keepSheetInSight();
    } else if (act.kind === 'brush' || act.kind === 'trace') {
      const r = stage.getBoundingClientRect();
      const all = (e.getCoalescedEvents && e.getCoalescedEvents()) || [];
      for (const c of all.length ? all : [e]) {
        const q = onSheet({ x: c.clientX - r.left, y: c.clientY - r.top });
        if (act.kind === 'brush') { act.todo.push(q); continue; }
        const last = act.points[act.points.length - 1];
        if (Math.hypot(q.x - last.x, q.y - last.y) * m.view.s > 2) act.points.push(q);
      }
      if (act.kind === 'brush') showRing(p);
      if (act.finger) act.finger = p;
      soon();
    }
  });
  const up = (e) => {
    if (!down.delete(e.pointerId) || !maker) return;
    if (act && act.kind === 'pinch') { if (!down.size) act = null; return; }
    if (e.type === 'pointercancel') dropStroke();
    else {
      if (tap && act && act.kind === 'brush') tap.dabbed = true;
      endStroke();
    }
    if (e.pointerType === 'touch') showRing(null);
  };
  stage.addEventListener('pointerup', up);
  stage.addEventListener('pointercancel', up);
  stage.addEventListener('pointerleave', () => { if (!down.size) showRing(null); });
  stage.addEventListener('contextmenu', (e) => e.preventDefault());
  stage.addEventListener('wheel', (e) => {
    e.preventDefault();
    if (!maker || !maker.cut) return;
    const p = at(e);
    // A wheel's notch, or a trackpad's many small steps.
    const by = Math.exp(-Math.max(-60, Math.min(60, e.deltaMode ? e.deltaY * 16 : e.deltaY)) * (e.ctrlKey ? 0.01 : 0.004));
    zoomMaker(by, p.x, p.y);
  }, { passive: false });
  if (typeof ResizeObserver !== 'undefined') new ResizeObserver(() => { if (maker && maker.w) fitMaker(); }).observe(stage);

  // ── Buttons ───────────────────────────────────────────────────────────────────
  $('#mk-close').onclick = leaveStickerMaker;
  $('#mk-undo').onclick = () => makerStep('undo');
  $('#mk-redo').onclick = () => makerStep('redo');
  $$('.mk-tool', el).forEach((t) => { t.onclick = () => pickTool(t.dataset.tool); });
  // A button that was clicked does not keep the keys: the space bar is for moving the picture.
  const panel = el.querySelector('.mk-panel');
  panel.addEventListener('click', (e) => { if (e.detail && maker && e.target.closest('button')) panel.focus({ preventScroll: true }); });
  const size = (px) => {
    maker.brush = Math.max(8, Math.min(120, px));
    $('#mk-brush').value = maker.brush;
    const r = stage.getBoundingClientRect();
    showRing({ x: r.width / 2, y: r.height / 2 });
  };
  $('#mk-brush').oninput = () => size(Number($('#mk-brush').value));
  $('#mk-brush').onchange = () => { if (TOUCH_UI) showRing(null); };
  $('#mk-eye').onclick = () => { maker.faint = !maker.faint; maker.faintChosen = true; paintMaker(); };
  $('#mk-outline').onclick = () => { maker.outline = !maker.outline; afterCut(); };
  $('#mk-reset').onclick = () => {
    const m = maker;
    makerSay(m.search === 'on' ? 'Finding the subject…' : '', m.search === 'on');
    if (m.cut.replace(new Uint8Array(m.w * m.h).fill(255))) { repaintCut(m.cut.all()); afterCut(); }
  };
  $('#mk-auto').onclick = () => {
    const m = maker;
    if (!m.auto) return makerSay('Couldn’t find a clear subject. Draw around it.', false, 4000);
    makerSay('');
    if (m.cut.replace(m.auto.slice())) { repaintCut(m.cut.all()); afterCut(); }
  };
  $('#mk-other').onclick = () => { closeStickerMaker(); pickStickerPicture(); };
  $('#mk-save').onclick = () => saveSticker(false);
  $('#mk-send').onclick = () => saveSticker(true);

  // ── Keys ──────────────────────────────────────────────────────────────────────
  // In the capture phase: while this is open, no key reaches the chat under it. Escape goes
  // the way of every other overlay's (99-boot.js, routeBack).
  document.addEventListener('keydown', (e) => {
    if (!maker || !$('#modal').hidden) return;
    const mod = e.ctrlKey || e.metaKey, key = e.key.toLowerCase();
    if (e.key === 'Escape' || e.key === 'Tab') return keepTab(e, el);
    e.stopPropagation();
    if (mod && (key === 'z' || key === 'y')) {
      e.preventDefault();
      makerStep(key === 'y' || e.shiftKey ? 'redo' : 'undo');
    } else if (!mod && (e.key === '[' || e.key === ']')) {
      if (maker.cut) size(maker.brush * (e.key === ']' ? 1.15 : 1 / 1.15));
    } else if (e.key === ' ' && !e.target.closest('button')) {
      e.preventDefault();
      space = true;
      stage.classList.add('grab');
    }
  }, true);
  document.addEventListener('keyup', (e) => { if (e.key === ' ') { space = false; stage.classList.remove('grab'); } }, true);
}
// Tab goes round within the maker.
function keepTab(e, el) {
  if (e.key !== 'Tab') return;
  const all = $$('button, input', el).filter((b) => !b.disabled && b.offsetParent);
  const i = all.indexOf(document.activeElement);
  const next = e.shiftKey ? (i <= 0 ? all.length - 1 : i - 1) : (i + 1) % all.length;
  e.preventDefault(); e.stopPropagation();
  if (all[next]) all[next].focus();
}
function makerStep(which) {
  if (!maker || !maker.cut || maker.drawing) return; // (not in the middle of a stroke)
  const box = maker.cut[which]();
  if (box) { repaintCut(box); afterCut(); }
}

// ── Drawing around something ────────────────────────────────────────────────────
// The line as a path, its corners rounded.
function tracePath(points) {
  if (points.length < 2) return '';
  const f = (n) => n.toFixed(1);
  let d = `M${f(points[0].x)} ${f(points[0].y)}`;
  for (let i = 1; i < points.length - 1; i++) {
    const a = points[i], b = points[i + 1];
    d += `Q${f(a.x)} ${f(a.y)} ${f((a.x + b.x) / 2)} ${f((a.y + b.y) / 2)}`;
  }
  const end = points[points.length - 1];
  return d + `L${f(end.x)} ${f(end.y)}`;
}
function showTrace(d) {
  const t = $('#mk-trace');
  t.classList.toggle('on', !!d);
  for (const p of $$('path', t)) p.setAttribute('d', d);
}
function finishTrace(points) {
  const m = maker;
  showTrace('');
  const xs = points.map((p) => p.x), ys = points.map((p) => p.y);
  const span = Math.max(Math.max(...xs) - Math.min(...xs), Math.max(...ys) - Math.min(...ys)) * m.view.s;
  if (points.length < 3 || span < 24) { // a tap, or a dot
    makerSay('Draw a line all the way around it.', false, 2500);
    return;
  }
  const c = document.createElement('canvas');
  c.width = m.w; c.height = m.h;
  const g = c.getContext('2d', { willReadFrequently: true });
  g.fill(new Path2D(tracePath(points) + 'Z'));
  const px = g.getImageData(0, 0, m.w, m.h).data;
  const inside = new Uint8Array(m.w * m.h);
  for (let i = 0; i < inside.length; i++) inside[i] = px[i * 4 + 3];
  const what = m.cut.around(inside);
  if (!what) return;
  makerSay(m.search === 'on' ? 'Finding the subject…' : '', m.search === 'on');
  repaintCut(m.cut.all());
  afterCut();
  if (what === 'all') cutWithin(m, inside);
}
// The line is drawn by hand; what is within it has edges of its own. They are looked for, and
// the cut taken back to them, unless anything else was done meanwhile. One undo gives back
// exactly what was drawn.
async function cutWithin(m, inside) {
  const step = m.cut.last;
  makerSay('Cutting it out…', true);
  const alpha = await askFind(m, { drawn: inside });
  if (maker !== m) return;
  if (m.cut.last !== step || m.drawing) return makerSay('');
  if (!alpha || !m.cut.replace(alpha)) return makerSay('');
  makerSay('Cut out along its edges. Undo keeps your line.', false, 4000);
  repaintCut(m.cut.all());
  afterCut();
}

// ── Saving, leaving ─────────────────────────────────────────────────────────────
async function saveSticker(send) {
  const m = maker;
  if (!m || m.busy) return;
  const btn = send ? $('#mk-send') : $('#mk-save');
  m.busy = true;
  paintMaker();
  busy(btn, true, send ? 'Sending…' : 'Saving…');
  let st = null;
  try { st = await sendPicture('sticker_save', { outline: m.outline }); }
  catch (e) { toast('Not saved: ' + say(e), 'err'); }
  busy(btn, false);
  m.busy = false;
  if (maker !== m) return; // locked meanwhile
  if (!st) { paintMaker(); return; }
  closeStickerMaker();
  if (stickerTabOpen()) stickerPaneShow();
  if (!send) toast('Added to your stickers', 'ok');
  else if (draftKey() === m.chat) sendStickerMessage(st, takeReply());
  else toast('Saved to your stickers', 'ok');
}

// Asked to close (Escape, Back, the cross): not without a question if work would be lost.
function leaveStickerMaker() {
  const m = maker;
  if (!m || m.busy) return;
  if (!(m.cut && m.cut.canUndo)) return closeStickerMaker();
  const card = openModal(`<h3>Discard this sticker?</h3><p>What you cut by hand will be lost.</p>
    <button class="btn" type="button" id="mo-no">Keep editing</button>
    <button class="btn btn-danger" type="button" id="mo-yes">Discard</button>`);
  card.querySelector('#mo-no').onclick = closeModal;
  card.querySelector('#mo-yes').onclick = () => { closeModal(); if (maker === m) closeStickerMaker(); };
}
function closeStickerMaker() {
  const m = maker;
  if (!m) return;
  maker = null;
  clearTimeout(afterCutTimer); afterCutTimer = null;
  makerSay('');
  showTrace('');
  $('#mk-shine').hidden = true;
  const el = $('#stkmaker');
  el.hidden = true;
  // Nothing of the picture stays behind in the page.
  for (const c of $$('canvas', el)) { c.width = 1; c.height = 1; }
  if (m.opener && m.opener.isConnected && !TOUCH_UI) try { m.opener.focus(); } catch (_) {}
}
