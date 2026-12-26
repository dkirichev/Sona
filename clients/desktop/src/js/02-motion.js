// ═══════════════════════════════════════════════════════════════════════════════
// How things move. Everything that is moved from script goes through here, so that three rules
// hold in one place:
//   • only position, size and opacity (the Linux webview draws the whole pane again for each
//     step), once, short: nothing here repeats, and closing is quicker than opening;
//   • nothing moves for somebody who asked their system for less motion, or in a window
//     nobody sees;
//   • what is closed IS closed from the first moment (`hidden` is set at once, whoever asks),
//     only its picture lingers — and a lock takes that away too (`stopMotion`).
// ═══════════════════════════════════════════════════════════════════════════════
const MOVE_OUT = 140; // the longest that anything takes to go
const EASE_OUT = 'cubic-bezier(.2,.8,.2,1)';
const lessMotion = window.matchMedia('(prefers-reduced-motion: reduce)');
const mayMove = () => !lessMotion.matches && document.visibilityState !== 'hidden' && typeof Element.prototype.animate === 'function';

// What is moving now: each can be brought to its end at once.
const moving = new Set();
// Bring everything that moves to its end, now (the app locks), or only `el`.
function stopMotion(el) {
  for (const m of [...moving]) if (!el || m.el === el) m.end();
}

// Play `frames` on `el` once. `then` runs once, when it is over or brought to its end — at once
// if nothing may move. (By a clock of its own: a webview that never says "finished" must not
// leave a closed dialog standing.)
function moveOnce(el, frames, ms, { ease = EASE_OUT, then = null, holds = false } = {}) {
  if (!mayMove()) { if (then) then(); return; }
  let anim = null;
  try { anim = el.animate(frames, { duration: ms, easing: ease, fill: holds ? 'forwards' : 'none' }); } catch (_) { /* shown as it is */ }
  const m = {
    el,
    end() {
      if (!moving.delete(m)) return;
      clearTimeout(m.timer);
      try { if (then) then(); } finally { try { if (anim) anim.cancel(); } catch (_) {} }
    },
  };
  m.timer = setTimeout(m.end, ms);
  moving.add(m);
}

// Shut `el` and let it be seen going. To everybody who asks it is shut from this moment
// (`el.hidden`), takes no click and no key; it is only still drawn for as long as it takes.
// `then` is for what has to wait for that (emptying it), and runs before it is shown again.
//   'fade'    it fades                          'sink'   it fades and sinks a little (a menu)
//   'dialog'  a dim layer fades, its card sinks 'sheet'  the same, its sheet slides down
// (The card or sheet: its last child. What is placed by a `transform` of its own: 'fade'.)
const goesOut = {
  fade: (el) => [[el, [{ opacity: 1 }, { opacity: 0 }]]],
  sink: (el) => [[el, [{ opacity: 1, transform: 'none' }, { opacity: 0, transform: 'translateY(4px) scale(.97)' }]]],
  dialog: (el) => [...goesOut.fade(el), [el.lastElementChild, [{ transform: 'none' }, { transform: 'translateY(10px) scale(.97)' }]]],
  sheet: (el) => [...goesOut.fade(el), [el.lastElementChild, [{ transform: 'none' }, { transform: 'translateY(100%)' }]]],
};
function leave(el, how = 'fade', then = null) {
  if (!el) return;
  if (el.hidden) { // already shut, or going: what waits, waits for the same end
    if (then) { if (el.leaving) el.leaving.push(then); else then(); }
    return;
  }
  const drawn = mayMove() ? getComputedStyle(el).display : 'none';
  if (el.contains(document.activeElement)) document.activeElement.blur();
  el.hidden = true;
  if (drawn === 'none') { if (then) then(); return; }
  const after = el.leaving = then ? [then] : [];
  el.style.setProperty('display', drawn, 'important'); // over what `hidden` says
  el.inert = true;
  const [first, ...rest] = goesOut[how](el);
  for (const [part, frames] of rest) if (part) moveOnce(part, frames, MOVE_OUT, { ease: 'ease-in', holds: true });
  moveOnce(first[0], first[1], MOVE_OUT, {
    ease: 'ease-in', holds: true,
    then: () => {
      el.style.removeProperty('display');
      el.inert = false;
      el.leaving = null;
      if (el.hidden) after.forEach((f) => f()); // (shown again meanwhile: it is somebody else's now)
      for (const [part] of rest) if (part) stopMotion(part);
    },
  });
}
// Show what may still be going: that is over first, with all that waited for it.
function comeBack(el) {
  stopMotion(el);
  el.hidden = false;
}

// A small thing that is new and wants to be noticed (a reaction).
function pop(el) {
  moveOnce(el, [{ transform: 'scale(.6)' }, { transform: 'scale(1.12)', offset: 0.6 }, { transform: 'none' }], 220);
}

// `el` out of the place `from` (a rectangle on the screen) into its own, or — `back` — from its
// own into that one: a photo out of its bubble, a call out of its corner.
function growFrom(el, from, { ms = 220, back = false, then = null } = {}) {
  const to = el.getBoundingClientRect();
  if (!from || !from.width || !to.width || !to.height) { if (then) then(); return; }
  const dx = from.left + from.width / 2 - (to.left + to.width / 2), dy = from.top + from.height / 2 - (to.top + to.height / 2);
  const small = { transformOrigin: '50% 50%', transform: `translate(${dx}px, ${dy}px) scale(${from.width / to.width}, ${from.height / to.height})` };
  const own = { transformOrigin: '50% 50%', transform: 'none' };
  moveOnce(el, back ? [own, small] : [small, own], ms, { ease: back ? 'ease-in' : EASE_OUT, then, holds: back });
}

// Do `change` to the children of `box`, and let those glide that it put elsewhere (one that is
// new is just there). Measured is only what is on screen before or after. `key(el)` says which
// child is the same one, if the change puts another element in its place.
function glideRows(box, change, key = (el) => el, ms = 200) {
  if (!mayMove() || !box.clientHeight) { change(); return; }
  for (const el of box.children) stopMotion(el); // measured where they belong, not on their way
  const places = () => {
    const at = new Map(), top = box.scrollTop, end = top + box.clientHeight;
    for (const el of box.children) {
      const y = el.offsetTop - box.offsetTop;
      at.set(key(el), { el, y: y - top, seen: y + el.offsetHeight > top && y < end });
    }
    return at;
  };
  const was = places();
  change();
  const most = box.clientHeight;
  const paper = getComputedStyle(box).getPropertyValue('--glide-bg').trim(); // rows one can see through
  for (const [k, now] of places()) {
    const old = was.get(k);
    if (!old || old.y === now.y || !(old.seen || now.seen)) continue;
    // (One from far below comes from just under the edge, not from where nobody looked.)
    const dy = Math.max(-most, Math.min(most, old.y - now.y));
    // (The one going up passes over the others.)
    const over = paper && dy > 0 ? { zIndex: 1, backgroundColor: paper } : {};
    moveOnce(now.el, [{ transform: `translateY(${dy}px)`, ...over }, { transform: 'none', ...over }], ms);
  }
}

// A short tap in the hand, where the device has one. (An Android webview says "no" with a
// thrown error if the app may not.)
function buzz(ms = 10) {
  if (navigator.vibrate) try { navigator.vibrate(ms); } catch (_) { /* then not */ }
}

// ── The caret of a field that is gone ─────────────────────────────────────────
// A field that is hidden while somebody types in it loses the keyboard, not its caret: the
// Linux webview goes on blinking it where nobody sees it, and wakes for that forty times a
// second for as long as the window is the one in use. So the caret goes with the field: when
// the screen changes (`show`), and when the field alone is hidden.
let typedIn = null; // the field that had the keyboard last
function dropCaret() {
  const f = typedIn;
  if (!f || (f.isConnected && !f.closest('[inert]') && f.getClientRects().length)) return;
  const at = window.getSelection();
  if (at && at.type === 'Caret') at.removeAllRanges(); // (each field remembers its own place in its text)
}
const fieldSight = typeof ResizeObserver === 'function' ? new ResizeObserver(dropCaret) : null;
document.addEventListener('focus', (e) => {
  if (!(e.target instanceof Element) || !e.target.matches('input, textarea')) return;
  typedIn = e.target;
  if (fieldSight) { fieldSight.disconnect(); fieldSight.observe(typedIn); }
}, true);
