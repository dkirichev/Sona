// ═══════════════════════════════════════════════════════════════════════════════
// Call video tiles: the WebGL I420 painter and the per-track canvases it owns.
// Split out of 80-calls.js, which is overlay state and button wiring — this is the
// GPU-side paint path and shares nothing with it but `tileFor`.
// ═══════════════════════════════════════════════════════════════════════════════
// ── WebGL I420 painter ────────────────────────────────────────────────────────────
// Decoded peer frames arrive as raw I420 planes over a Tauri IPC channel; a tiny
// fragment shader does YUV→RGB on the GPU so even 1080p screen shares paint cheaply.
class YuvCanvas {
  constructor(canvas) {
    this.canvas = canvas;
    // A WebGL context is not forever. Any GPU driver reset — Windows TDR, a driver
    // update, an unrelated application hanging the GPU — invalidates every D3D11 device
    // on the machine, and the webview's WebGL context dies with them. That is not
    // hypothetical: it took a call's video to a permanently black tile while the audio
    // carried on, because a lost context keeps accepting draw calls and silently draws
    // nothing. `preventDefault` on the loss event is what makes the browser willing to
    // restore it at all; the restore then rebuilds the program and textures from
    // scratch, and the peer's next frame (20 a second) repaints. Nothing above needs to
    // know it happened.
    canvas.addEventListener('webglcontextlost', (e) => {
      e.preventDefault();
      this.gl = null;
      console.warn('call video: WebGL context lost (GPU reset?) — awaiting restore');
    });
    canvas.addEventListener('webglcontextrestored', () => {
      console.warn('call video: WebGL context restored');
      this._init();
    });
    this._init();
  }

  _init() {
    const canvas = this.canvas;
    const gl = canvas.getContext('webgl', { preserveDrawingBuffer: false });
    this.gl = gl;
    if (!gl) return; // painted never; tile stays black (webgl unavailable)
    // Force a resize on the next paint: after a restore the drawing buffer is new and
    // the cached dimensions would otherwise suppress the viewport setup.
    this.canvas.width = 1;
    this.canvas.height = 1;
    const vs = 'attribute vec2 p;varying vec2 t;void main(){t=vec2((p.x+1.)/2.,(1.-p.y)/2.);gl_Position=vec4(p,0.,1.);}';
    const fs = 'precision mediump float;varying vec2 t;uniform sampler2D y,u,v;' +
      'void main(){float Y=1.1643*(texture2D(y,t).r-0.0625);float U=texture2D(u,t).r-0.5;float V=texture2D(v,t).r-0.5;' +
      'gl_FragColor=vec4(Y+1.5958*V,Y-0.39173*U-0.8129*V,Y+2.017*U,1.);}';
    const sh = (type, src) => {
      const h = gl.createShader(type);
      gl.shaderSource(h, src); gl.compileShader(h);
      return h;
    };
    const prog = gl.createProgram();
    gl.attachShader(prog, sh(gl.VERTEX_SHADER, vs));
    gl.attachShader(prog, sh(gl.FRAGMENT_SHADER, fs));
    gl.linkProgram(prog); gl.useProgram(prog);
    const quad = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, quad);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, -1, 1, 1, 1]), gl.STATIC_DRAW);
    const loc = gl.getAttribLocation(prog, 'p');
    gl.enableVertexAttribArray(loc);
    gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);
    this.tex = ['y', 'u', 'v'].map((n, i) => {
      const t = gl.createTexture();
      gl.activeTexture(gl.TEXTURE0 + i);
      gl.bindTexture(gl.TEXTURE_2D, t);
      for (const [k, w] of [['TEXTURE_MIN_FILTER', 'LINEAR'], ['TEXTURE_MAG_FILTER', 'LINEAR'],
        ['TEXTURE_WRAP_S', 'CLAMP_TO_EDGE'], ['TEXTURE_WRAP_T', 'CLAMP_TO_EDGE']]) {
        gl.texParameteri(gl.TEXTURE_2D, gl[k], gl[w]);
      }
      gl.uniform1i(gl.getUniformLocation(prog, n), i);
      return t;
    });
    gl.pixelStorei(gl.UNPACK_ALIGNMENT, 1);
  }
  paint(w, h, bytes) {
    const gl = this.gl;
    // `isContextLost` as well as the null check: the loss event is delivered on a later
    // task, so between the GPU reset and the handler running there is a window where the
    // context is dead but still looks usable. Uploading three planes of a 1080p frame
    // into it every 50 ms for that window is pure waste.
    if (!gl || gl.isContextLost()) return;
    if (this.canvas.width !== w || this.canvas.height !== h) {
      this.canvas.width = w; this.canvas.height = h;
      gl.viewport(0, 0, w, h);
      // The picture's aspect may have changed with its size: refit the tile (its box
      // depends on the aspect, not on the size), and with it the overlay controls that
      // sit on its corner — see fitTiles and positionStreamControls.
      fitTiles();
    }
    const ysz = w * h, csz = ysz >> 2, cw = w >> 1, ch = h >> 1;
    const planes = [[w, h, bytes.subarray(0, ysz)], [cw, ch, bytes.subarray(ysz, ysz + csz)],
      [cw, ch, bytes.subarray(ysz + csz, ysz + 2 * csz)]];
    planes.forEach(([pw, ph, data], i) => {
      gl.activeTexture(gl.TEXTURE0 + i);
      gl.bindTexture(gl.TEXTURE_2D, this.tex[i]);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.LUMINANCE, pw, ph, 0, gl.LUMINANCE, gl.UNSIGNED_BYTE, data);
    });
    gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
  }
  // Forget the picture. Resizing the canvas is what actually does it — that drops the
  // drawing buffer and reallocates it as transparent black — and it hands a 1080p
  // share's worth of GPU memory back at the same time. `paint` resizes again on the
  // next frame, so nothing else has to know this happened.
  clear() {
    if (!this.gl) return;
    this.canvas.width = 1;
    this.canvas.height = 1;
    this.gl.viewport(0, 0, 1, 1);
  }
}
const yuvTiles = {}; // track id → YuvCanvas (1 = peer camera, 2 = peer screen, 101/102 = self)

function tileFor(track) {
  const el = { 1: $('#cv-camera'), 2: $('#cv-screen'), 101: $('#cv-self-cam'), 102: $('#cv-self-scr') }[track];
  if (!yuvTiles[track]) yuvTiles[track] = new YuvCanvas(el);
  return { el, painter: yuvTiles[track] };
}

// ── Tile geometry ───────────────────────────────────────────────────────────────────
// The share tile's box on screen depends on the stage and the picture's aspect ratio,
// never on its resolution. Left to itself a canvas is laid out at its bitmap's size
// (capped by max-width/max-height), so a 960-wide share was a small tile on a large stage
// and every change of the stream's width — the sender changes it with the content, the
// backend with what the page keeps up with — made the tile jump. Instead the share is the
// largest box of its picture's aspect that fits the room it has (what fullscreen does
// with object-fit, but with the box hugging the picture, so the rounded corners, the
// shadow and the overlay controls stay on the picture rather than on the letterbox). The
// size is handed to CSS as --fit-w/--fit-h (see `.call-video .cv-screen`); fullscreen
// keeps its own CSS sizing. The camera keeps the sizing it always had — its bitmap's
// size, capped by the stage; a thumbnail beside a share — because a camera does not
// change resolution with its content, and a 640×480 camera blown up to fill a large
// stage is not what anyone asked for.
let tileGap = 0; // the stage's flex gap, read when the layout is (re)fitted

// Outside fullscreen the share tile is no wider than this many CSS pixels — the size a
// share always had on screen while frames were capped at 1280 (a canvas is shown at its
// bitmap's size), now whatever the stream's width. Why a cap at all: how much the page
// pays to show a picture follows how large the picture is on screen, not how many pixels
// it carries, and the one page we could measure (local rig, WebKitGTK compositing in
// software) painted 20 of 20 frames at 1280@20 into a 1280×720 tile but 12 of 20 into a
// stage-sized 2160×1215 one. The normal call layout does not take on a cost that was
// never paid before on an assumption; fullscreen, which always filled the screen, still
// does. Remove the cap once a stage-sized tile is measured on a GPU-composited page (the
// installed app on real hardware) losing no frames against a 1280×720 one.
const SHARE_TILE_MAX_W = 1280;

// The room a peer tile has, in CSS pixels: [w, h]. The stage is that room — fullscreen it
// is the screen, in the call layout it is the stage, collapsed it is the corner bubble —
// less the camera thumbnail when the camera rides beside a share, and for the share
// outside fullscreen at most SHARE_TILE_MAX_W wide.
function tileBox(track) {
  const stage = $('#call-video');
  const full = stage.classList.contains('full');
  let w = stage.clientWidth, h = stage.clientHeight;
  if (stage.classList.contains('both') && !full) {
    const cam = $('#cv-camera');
    if (track === 1) return [cam.clientWidth, cam.clientHeight]; // the thumbnail itself
    // The share has the rest of the row — or of the column, on a narrow window.
    if (window.matchMedia('(max-width: 700px)').matches) h = Math.max(0, h - cam.offsetHeight - tileGap);
    else w = Math.max(0, w - cam.offsetWidth - tileGap);
  }
  if (track === 2 && !full) w = Math.min(w, SHARE_TILE_MAX_W);
  return [w, h];
}

// The same room in device pixels: what the backend sizes the frames it sends us by (see
// call_frame_ack). Sent with every acknowledgement, so it follows the layout live.
function tileRoom(track) {
  const [w, h] = tileBox(track);
  const dpr = window.devicePixelRatio || 1;
  return [Math.round(w * dpr), Math.round(h * dpr)];
}

// Size the share tile from its room and its picture's aspect. Cheap and idempotent:
// called whenever the layout or the picture's aspect may have changed.
function fitTiles() {
  const stage = $('#call-video');
  tileGap = parseFloat(getComputedStyle(stage).columnGap) || 0;
  const el = $('#cv-screen');
  const bw = el.width, bh = el.height;
  let w = '', h = ''; // no picture yet (or a cleared one, 1×1): CSS alone
  if (!el.hidden && bw >= 16 && bh >= 16) {
    const [rw, rh] = tileBox(2);
    const fw = Math.min(rw, (rh * bw) / bh);
    w = `${Math.floor(fw)}px`;
    h = `${Math.floor((fw * bh) / bw)}px`;
  }
  if (el.style.getPropertyValue('--fit-w') !== w) el.style.setProperty('--fit-w', w);
  if (el.style.getPropertyValue('--fit-h') !== h) el.style.setProperty('--fit-h', h);
  if (typeof positionStreamControls === 'function') positionStreamControls();
}

// The stage's size changes with the window, fullscreen and the corner bubble; the camera
// tile's with its picture (and beside a share it takes room from it). Neither depends on
// the share fitted beside them, so this cannot feed back on itself.
if (typeof ResizeObserver === 'function') {
  const ro = new ResizeObserver(() => fitTiles());
  ro.observe($('#call-video'));
  ro.observe($('#cv-camera'));
}

// Wipe every tile. Hiding one is not enough: a hidden canvas keeps the last frame it
// was given, so the next thing to reveal it shows the *previous* call's picture — which
// is how the peer's shared screen ended up behind the ringing state of the call after
// it. It is also somebody's screen sitting in GPU memory long after they stopped
// sharing it, which is not ours to keep.
function clearTiles() {
  Object.values(yuvTiles).forEach((t) => t.clear());
}

// ── Peer track on/off, across three transports that do not agree on order ──────────
// A track stopping is announced twice: as a `peer_track` app event, and as a zero-sized
// frame on the media channel. Neither is ordered against the frames themselves (see
// onMediaFrame). So "off" is recorded as a timestamp and frames for that track are
// ignored until the peer says it is on again — an explicit `peer_track on` clears it
// immediately, and the window is only a backstop for the case where that is late too.
const OFF_GUARD_MS = 1500;
// How long a visible tile may go without a frame before it is taken down anyway.
//
// Long, and on purpose just behind the backend's own last resort (PEER_TRACK_TIMEOUT in
// client-core's media.rs, 40 s — which arrives here as a `peer_track off` and takes the
// tile down the proper way). A track that is *on* can be silent for a good while with
// nothing wrong: a sender steering by the voice holds its video while a queue drains,
// rests for up to half a minute at a time on a link too small for it, and sends one
// frame every two seconds while it cannot hear back. This used to be 2.5 s, from when
// video came at a fixed rate whatever the link; at that, every one of those designed
// pauses hid the picture, dropped the next second and a half of frames, and told the
// rest of the UI the peer had stopped sharing while the backend still said they had not.
const STALE_TILE_MS = 45000;
const trackOffAt = { 1: 0, 2: 0 };
const lastFrameAt = { 1: 0, 2: 0 };

// Take down any tile that has stopped receiving. The off signals remain the fast path —
// this only catches the case where one never arrives.
function reapStaleTiles() {
  if (callUi.mode !== 'connected') return;
  for (const track of [1, 2]) {
    const el = { 1: $('#cv-camera'), 2: $('#cv-screen') }[track];
    if (el.hidden) continue;
    const last = lastFrameAt[track] || 0;
    if (last && Date.now() - last > STALE_TILE_MS) trackWentOff(track);
  }
}
function offGuardActive(track) {
  const t = trackOffAt[track] || 0;
  return t !== 0 && Date.now() - t < OFF_GUARD_MS;
}
function trackWentOff(track) {
  trackOffAt[track] = Date.now();
  const { el, painter } = tileFor(track);
  el.hidden = true;
  // Drop the picture as well as the tile: a hidden canvas keeps its last frame, and that
  // frame is somebody's screen sitting in GPU memory after they stopped sharing it.
  painter.clear();
  // The track is off, so the flags that describe it must say so too.
  //
  // Taking the tile down without this was worse than the bug it fixed: the watchdog hid a
  // stopped share correctly, `peerScr` stayed true because the control message it depends
  // on never arrived, and the share button stayed greyed out for the rest of the call —
  // nobody could share at all. Whatever evidence is good enough to remove the picture is
  // good enough to update the state behind it.
  if (track === 1) callUi.peerCam = false;
  if (track === 2) callUi.peerScr = false;
  updateVideoStage();
  setCallButtons();
}
function trackCameOn(track) {
  trackOffAt[track] = 0;
  lastFrameAt[track] = Date.now(); // don't reap a track that has only just been announced
}

// Show the video stage when any peer tile is live; drop back to the avatar card
// when both are off.
let stageTiles = '';
function updateVideoStage() {
  const cam = !$('#cv-camera').hidden, scr = !$('#cv-screen').hidden;
  $('#call-video').hidden = !(cam || scr);
  $('#callui').classList.toggle('has-video', cam || scr);
  $('#call-video').classList.toggle('both', cam && scr);
  // A tile appearing or going changes the room the others have (see fitTiles). This runs
  // with every frame; the refit only when the set of tiles actually changed.
  if (stageTiles !== `${cam}${scr}`) { stageTiles = `${cam}${scr}`; fitTiles(); }
  // The bubble shows the peer's video when there is one, the avatar otherwise.
  $('#cm-avatar').hidden = cam || scr;
  // Overlay controls (three dots / fullscreen) follow the picture they belong to.
  if (typeof syncCallMenus === 'function') syncCallMenus();
}
