// ═══════════════════════════════════════════════════════════════════════════════
// What is marked in the open thread: the message whose menu is open, the one being changed,
// the ones picked, the words searched for. A repaint may put a new bubble in an old one's
// place, so a mark belongs to the message, not to the bubble, and is put back after each.
// ═══════════════════════════════════════════════════════════════════════════════
const bubbleOf = (msgId) => $(`#th-thread .bubble[data-msg-id="${CSS.escape(msgId)}"]`);

function markOne(cls, msgId) {
  const el = msgId ? bubbleOf(msgId) : null;
  for (const had of $$(`#th-thread .bubble.${cls}`)) if (had !== el) had.classList.remove(cls);
  if (el) el.classList.add(cls);
}
function paintMarks() {
  markOne('menu-on', menuFor);
  markOne('is-editing', editing && editing.peer === cur.peer ? editing.m.msg_id : null);
  if (picked) paintPicked();
  if (searching()) findAgain();
}

// The message a menu was opened on, for as long as the menu is there (`menuFor`, 00-core.js).
function menuOn(msgId) { menuFor = msgId || null; markOne('menu-on', menuFor); }

// ── The words searched for ──────────────────────────────────────────────────────
// Painted over the text, not put into it: the bubbles stay as they are. (CSS Custom
// Highlight. A webview without it shows the outline of the current match alone, as before.)
const findable = '.msg-text, .caption, .att-name, .quote';
const canPaintWords = typeof Highlight === 'function' && typeof CSS !== 'undefined' && !!CSS.highlights;
function wordRanges(bubbles, q) {
  const out = [];
  for (const b of bubbles) for (const box of $$(findable, b)) {
    const walk = document.createTreeWalker(box, NodeFilter.SHOW_TEXT);
    for (let n; (n = walk.nextNode());) {
      const text = n.data.toLowerCase();
      if (text.length !== n.data.length) continue; // (a letter that is two in lower case)
      for (let i = text.indexOf(q); i >= 0; i = text.indexOf(q, i + q.length)) {
        const r = document.createRange();
        r.setStart(n, i); r.setEnd(n, i + q.length);
        out.push(r);
      }
    }
  }
  return out;
}
function paintWords(q, all, now) {
  if (!canPaintWords) return;
  CSS.highlights.delete('find'); CSS.highlights.delete('find-now');
  if (!q || !all.length) return;
  CSS.highlights.set('find', new Highlight(...wordRanges(all.filter((b) => b !== now), q)));
  if (now) CSS.highlights.set('find-now', new Highlight(...wordRanges([now], q)));
}
