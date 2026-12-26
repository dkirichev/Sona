// ═══════════════════════════════════════════════════════════════════════════════
// Swiping a row of the chat list (touch): to the right it is marked read or unread, to the
// left it is archived. What will happen is written beside the row as it moves, and is felt
// when letting go would do it. (The same two are in the row's menu, as before.)
// ═══════════════════════════════════════════════════════════════════════════════
const ROW_ARM = 72, ROW_MAX = 104;
function wireRowSwipe(row, c) {
  const items = rowMenu(c);
  const does = { right: items.find((i) => i.id === 'read'), left: items.find((i) => i.id === 'archive') };
  if (!does.right && !does.left) return;
  let sx = null, sy = null, side = null, armed = false, tag = null;
  const rest = () => {
    if (side) {
      const from = row.style.transform, gone = tag;
      row.style.transform = '';
      row.classList.remove('swiping', 'armed');
      moveOnce(row, [{ transform: from || 'none' }, { transform: 'none' }], 180, { then: () => gone.remove() });
    }
    sx = null; side = null; armed = false; tag = null;
  };
  row.addEventListener('touchstart', (e) => {
    sx = null;
    if (e.touches.length !== 1 || side) return;
    sx = e.touches[0].clientX; sy = e.touches[0].clientY;
  }, { passive: true });
  row.addEventListener('touchmove', (e) => {
    if (sx === null) return;
    const mx = e.touches[0].clientX - sx, my = e.touches[0].clientY - sy;
    if (!side) {
      if (Math.hypot(mx, my) < 14) return; // undecided yet
      const to = mx > 0 ? 'right' : 'left';
      if (Math.abs(my) > Math.abs(mx) * 0.6 || !does[to]) { sx = null; return; } // a scroll
      side = to;
      row.classList.add('swiping');
      tag = document.createElement('span');
      tag.className = 'row-does ' + side;
      tag.innerHTML = `${icon(does[side].icon)}<span>${escapeHtml(does[side].label)}</span>`;
      row.appendChild(tag);
    }
    if (e.cancelable) e.preventDefault(); // ours now: the list must not scroll under it
    const way = side === 'right' ? 1 : -1, d = Math.max(0, mx * way);
    const x = Math.min(d <= ROW_ARM ? d : ROW_ARM + (d - ROW_ARM) * 0.3, ROW_MAX);
    row.style.transform = `translateX(${x * way}px)`;
    tag.style.opacity = Math.min(1, x / ROW_ARM);
    if ((x >= ROW_ARM) !== armed) { armed = !armed; row.classList.toggle('armed', armed); if (armed) buzz(); }
  }, { passive: false });
  row.addEventListener('touchend', () => {
    const go = armed && does[side];
    rest();
    if (go) go.fn();
  });
  row.addEventListener('touchcancel', rest);
}
