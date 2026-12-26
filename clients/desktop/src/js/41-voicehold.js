// ═══════════════════════════════════════════════════════════════════════════════
// Holding the microphone button: what the finger does while it records. Lifting it ends the
// recording; slid to the left it is thrown away; slid up it goes on by itself, hands free.
// And the level of what is being recorded, as bars. (Recording itself: 40-voice.js.)
// ═══════════════════════════════════════════════════════════════════════════════
// Mic supports both gestures: a quick TAP starts recording and leaves the bar up for a
// manual stop/send; a PRESS-AND-HOLD records only while held and drops to preview on
// release. Pointer events cover mouse, touch and pen alike.
const HOLD_MS = 350;
const HOLD_CANCEL = 110, HOLD_LOCK = 72; // how far, px
const micHold = { id: null, at: 0, x: 0, y: 0, timer: 0 };
function endHold() {
  clearTimeout(micHold.timer);
  micHold.id = null;
  const bar = $('#th-voicebar');
  bar.classList.remove('held');
  bar.style.removeProperty('--slid');
}
$('#th-mic').addEventListener('pointerdown', (e) => {
  e.preventDefault();
  if (!cur.peer || cur.keyChanged || vrec) return;
  Object.assign(micHold, { id: e.pointerId, at: Date.now(), x: e.clientX, y: e.clientY });
  try { $('#th-mic').setPointerCapture(e.pointerId); } catch (_) {}
  micHold.timer = setTimeout(() => $('#th-voicebar').classList.add('held'), HOLD_MS);
  startVoice();
});
// (On the window: the bar takes the button's place, and not every webview goes on telling a
// button that is not shown.)
window.addEventListener('pointermove', (e) => {
  if (e.pointerId !== micHold.id || Date.now() - micHold.at < HOLD_MS) return;
  const left = micHold.x - e.clientX, up = micHold.y - e.clientY;
  if (left > HOLD_CANCEL) {
    endHold(); buzz(20); cancelVoice(); toast('Recording discarded');
  } else if (up > HOLD_LOCK && up > left) {
    endHold(); buzz(20); // it records on, with the bar's own buttons
  } else {
    $('#th-voicebar').style.setProperty('--slid', String(Math.max(0, Math.min(1, left / HOLD_CANCEL))));
  }
});
window.addEventListener('pointerup', (e) => {
  if (e.pointerId !== micHold.id) return;
  const held = Date.now() - micHold.at;
  endHold();
  // Held past the threshold ⇒ push-to-talk: stop into preview. Short tap ⇒ keep
  // recording so stop/send stay under the user's control.
  if (held >= HOLD_MS && vrec && !vrec.starting && !vrec.blob) stopVoice();
});
window.addEventListener('pointercancel', (e) => { if (e.pointerId === micHold.id) endHold(); });

// ── The level ───────────────────────────────────────────────────────────────────
// The last few seconds, newest at the right: whether the microphone hears anything is seen
// while recording, not after. Only the bars' height changes.
const LEVEL_BARS = 28;
$('#vb-level').replaceChildren(...Array.from({ length: LEVEL_BARS }, () => document.createElement('i')));
function paintLevel(peaks) {
  const bars = $('#vb-level').children, from = peaks.length - LEVEL_BARS;
  for (let i = 0; i < LEVEL_BARS; i++) {
    const v = peaks[from + i] || 0; // 0..128, and speech is mostly under 50
    bars[i].style.transform = `scaleY(${Math.max(0.08, Math.min(1, Math.sqrt(v / 90))).toFixed(2)})`;
  }
}
