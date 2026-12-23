// ═══════════════════════════════════════════════════════════════════════════════
// The cut of a sticker: how much of each pixel is kept, and what is done to that.
//
// Plain arithmetic on arrays: no page, no canvas. 97-stickeredit.js draws it and turns
// fingers and mice into calls. Coordinates are the picture's own pixels throughout.
// ═══════════════════════════════════════════════════════════════════════════════

// What undoing may cost: so many steps, and so many bytes of masks.
const CUT_UNDO_STEPS = 80;
const CUT_UNDO_BYTES = 64 * 1024 * 1024;

class StickerCut {
  constructor(w, h) {
    this.w = w;
    this.h = h;
    this.mask = new Uint8Array(w * h).fill(255); // 255: kept, 0: gone
    this.done = [];   // steps to undo, the last one last: { x, y, w, h, was }
    this.undone = []; // …and to do again
    this.base = null; // the mask as it was before the stroke that is being drawn
    this.touched = null;
  }

  get canUndo() { return this.done.length > 0; }
  get canRedo() { return this.undone.length > 0; }
  get last() { return this.done[this.done.length - 1]; } // the last thing done

  // ── A stroke: begin, any number of segments, end ──────────────────────────────
  begin() { this.base = this.mask.slice(); this.touched = null; }

  // One straight piece of a stroke, `r` pixels to either side with a soft rim. Restoring
  // keeps, erasing takes away; a place gone over twice is no different from once. Returns
  // the rectangle that changed.
  segment(x0, y0, x1, y1, r, keep) {
    const len = Math.hypot(x1 - x0, y1 - y0);
    // Long pieces are drawn in short ones: the box around a long diagonal is mostly empty.
    const parts = Math.max(1, Math.ceil(len / Math.max(8, r * 1.5)));
    let all = null;
    for (let i = 0; i < parts; i++) {
      const a = i / parts, b = (i + 1) / parts;
      all = joinRect(all, this.capsule(
        x0 + (x1 - x0) * a, y0 + (y1 - y0) * a, x0 + (x1 - x0) * b, y0 + (y1 - y0) * b, r, keep,
      ));
    }
    this.touched = joinRect(this.touched, all);
    return all;
  }

  capsule(x0, y0, x1, y1, r, keep) {
    const rim = Math.max(1, r * 0.22);
    const reach = r + 1;
    const ax = Math.max(0, Math.floor(Math.min(x0, x1) - reach));
    const ay = Math.max(0, Math.floor(Math.min(y0, y1) - reach));
    const bx = Math.min(this.w, Math.ceil(Math.max(x0, x1) + reach) + 1);
    const by = Math.min(this.h, Math.ceil(Math.max(y0, y1) + reach) + 1);
    if (ax >= bx || ay >= by) return null;
    const dx = x1 - x0, dy = y1 - y0, dd = dx * dx + dy * dy;
    const inner = Math.max(0, r - rim), inner2 = inner * inner, outer2 = r * r;
    const mask = this.mask;
    for (let y = ay; y < by; y++) {
      const py = y + 0.5 - y0;
      let i = y * this.w + ax;
      for (let x = ax; x < bx; x++, i++) {
        const px = x + 0.5 - x0;
        const t = dd > 0 ? Math.max(0, Math.min(1, (px * dx + py * dy) / dd)) : 0;
        const ex = px - t * dx, ey = py - t * dy, d2 = ex * ex + ey * ey;
        if (d2 >= outer2) continue;
        const cover = d2 <= inner2 ? 255 : (r - Math.sqrt(d2)) / rim * 255;
        if (keep) { if (mask[i] < cover) mask[i] = cover; }
        else if (mask[i] > 255 - cover) mask[i] = 255 - cover;
      }
    }
    return { x: ax, y: ay, w: bx - ax, h: by - ay };
  }

  // The stroke is over: it can be undone in one step.
  end() {
    if (this.base && this.touched) this.note(this.touched, this.base);
    this.base = this.touched = null;
  }

  // The stroke is not to be: as if it had not begun. Returns what changed.
  abandon() {
    const box = this.touched;
    if (this.base && box) this.mask.set(this.base);
    this.base = this.touched = null;
    return box;
  }

  // ── Whole masks ───────────────────────────────────────────────────────────────
  // Take `next` for the mask, in one step that can be undone. False: it is that already.
  replace(next) {
    if (sameMask(next, this.mask)) return false;
    const before = this.mask;
    this.mask = next;
    this.note(this.all(), before);
    return true;
  }
  all() { return { x: 0, y: 0, w: this.w, h: this.h }; }

  // Somebody drew around something (`inside`: 255 within the line, 0 without). What is
  // still to be seen within the line stays, the rest goes; where there is next to nothing
  // to be seen within it, they are pointing at something that was taken away, and all of it
  // comes back. Says which it was: 'part' (some of it had been cut before, and stays as it
  // was cut), 'all' (all that is within the line, uncut), or '' (nothing changed).
  around(inside) {
    let area = 0, kept = 0;
    for (let i = 0; i < inside.length; i++) {
      if (inside[i] < 128) continue;
      area++;
      if (this.mask[i] >= 128) kept++;
    }
    if (!area) return '';
    if (kept / area < 0.15) return this.replace(inside.slice()) ? 'all' : '';
    const next = new Uint8Array(inside.length);
    for (let i = 0; i < next.length; i++) next[i] = Math.min(inside[i], this.mask[i]);
    if (!this.replace(next)) return '';
    return kept / area > 0.97 ? 'all' : 'part';
  }

  // ── Undo ──────────────────────────────────────────────────────────────────────
  note(box, before) {
    const was = new Uint8Array(box.w * box.h);
    for (let y = 0; y < box.h; y++) {
      const from = (box.y + y) * this.w + box.x;
      was.set(before.subarray(from, from + box.w), y * box.w);
    }
    this.undone = [];
    this.done.push({ ...box, was });
    let bytes = 0;
    for (let i = this.done.length - 1; i >= 0; i--) {
      bytes += this.done[i].was.length;
      if (bytes > CUT_UNDO_BYTES || this.done.length - i > CUT_UNDO_STEPS) {
        this.done.splice(0, i + 1);
        break;
      }
    }
  }
  undo() { return this.step(this.done, this.undone); }
  redo() { return this.step(this.undone, this.done); }
  // Exchange a step's pixels with the mask's. Returns the rectangle that changed.
  step(from, to) {
    const s = from.pop();
    if (!s) return null;
    for (let y = 0; y < s.h; y++) {
      const at = (s.y + y) * this.w + s.x;
      const now = this.mask.slice(at, at + s.w);
      this.mask.set(s.was.subarray(y * s.w, (y + 1) * s.w), at);
      s.was.set(now, y * s.w);
    }
    to.push(s);
    return s;
  }
}

// Is `a` the mask `b`, or `b` everywhere?
function sameMask(a, b) {
  const one = typeof b === 'number';
  for (let i = 0; i < a.length; i++) if (a[i] !== (one ? b : b[i])) return false;
  return true;
}

function joinRect(a, b) {
  if (!a || !b) return a || b;
  const x = Math.min(a.x, b.x), y = Math.min(a.y, b.y);
  return {
    x, y,
    w: Math.max(a.x + a.w, b.x + b.w) - x,
    h: Math.max(a.y + a.h, b.y + b.h) - y,
  };
}

// The rectangle around everything visible in `alpha` (`w` × `h`, one value a pixel, every
// `step`-th byte of the array from `at`), or null if nothing is.
function visibleRect(alpha, w, h, step = 1, at = 0) {
  let x0 = w, y0 = h, x1 = -1, y1 = -1;
  for (let y = 0; y < h; y++) {
    let i = y * w * step + at;
    for (let x = 0; x < w; x++, i += step) {
      if (alpha[i] < 8) continue;
      if (x < x0) x0 = x;
      if (x > x1) x1 = x;
      if (y < y0) y0 = y;
      y1 = y;
    }
  }
  return x1 < 0 ? null : { x: x0, y: y0, w: x1 - x0 + 1, h: y1 - y0 + 1 };
}

// How wide a sticker's white outline is, for one whose longer side is `side`. (As the shell
// draws it on the finished one: cutout/outline.rs.)
const outlineWidth = (side) => Math.max(1.5, side * 0.02);

// The squared distance of every pixel to the nearest one that is solid in `alpha`: the exact
// one, in two passes of parabolas (Felzenszwalb and Huttenlocher), a few milliseconds for
// what is on a screen.
function distances(alpha, w, h) {
  const FAR = 1e12;
  const d = new Float64Array(w * h);
  for (let i = 0; i < d.length; i++) d[i] = alpha[i] >= 128 ? 0 : FAR;
  const n = Math.max(w, h);
  const f = new Float64Array(n), z = new Float64Array(n + 1), v = new Int32Array(n);
  const line = (at, step, len) => {
    for (let i = 0; i < len; i++) f[i] = d[at + i * step];
    let k = 0;
    v[0] = 0; z[0] = -Infinity; z[1] = Infinity;
    for (let q = 1; q < len; q++) {
      let s = ((f[q] + q * q) - (f[v[k]] + v[k] * v[k])) / (2 * q - 2 * v[k]);
      while (s <= z[k]) {
        k--;
        s = ((f[q] + q * q) - (f[v[k]] + v[k] * v[k])) / (2 * q - 2 * v[k]);
      }
      k++;
      v[k] = q; z[k] = s; z[k + 1] = Infinity;
    }
    k = 0;
    for (let q = 0; q < len; q++) {
      while (z[k + 1] < q) k++;
      const e = q - v[k];
      d[at + q * step] = e * e + f[v[k]];
    }
  };
  for (let x = 0; x < w; x++) line(x, w, h);
  for (let y = 0; y < h; y++) line(y * w, 1, w);
  return d;
}

// The outline of `alpha` (`w` × `h`): how white each pixel is, `r` pixels out from the
// solid part and all of it within, with a smooth edge.
function outlineOf(alpha, w, h, r) {
  const d = distances(alpha, w, h);
  const out = new Uint8ClampedArray(w * h);
  for (let i = 0; i < out.length; i++) out[i] = (r + 0.5 - Math.sqrt(d[i])) * 255;
  return out;
}
