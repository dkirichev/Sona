// ═══════════════════════════════════════════════════════════════════════════════
// A message's text as it is shown: *bold*, ||spoiler||, @mentions, links. Split from
// 30-thread.js (no-monolith).
// ═══════════════════════════════════════════════════════════════════════════════
// Parse inline markers (*bold* _italic_ `mono` ~strike~ ||spoiler||) into DOM nodes.
// No innerHTML of user text — everything is textContent, so it's escaped by construction.
// Single-level only (no nesting), which is enough and keeps the tokenizer tiny.
const FMT_PATTERNS = [
  { re: /\|\|([\s\S]+?)\|\|/, kind: 'spoiler' },
  { re: /\*([^*\n]+?)\*/, kind: 'b' },
  { re: /_([^_\n]+?)_/, kind: 'i' },
  { re: /~([^~\n]+?)~/, kind: 's' },
  { re: /`([^`\n]+?)`/, kind: 'code' },
];
function fmtNode(kind, inner) {
  if (kind === 'spoiler') {
    const sp = document.createElement('span');
    sp.className = 'spoiler';
    const t = document.createElement('span');
    t.textContent = inner;
    sp.appendChild(t);
    sp.onclick = (e) => { e.stopPropagation(); sp.classList.add('revealed'); };
    return sp;
  }
  const tag = kind === 'b' ? 'strong' : kind === 'i' ? 'em' : kind === 's' ? 's' : 'code';
  const el = document.createElement(tag);
  if (kind === 'code') el.className = 'mono-inline';
  // (A link in it stays one; `code` is shown as it is written.)
  if (kind === 'code') el.textContent = inner; else appendTextWithMentions(el, inner, null);
  return el;
}
// "@" and the name of a member, whatever letters it is made of, where the name ends there: what
// the app goes by as well (`mentions_user`).
const mentionRes = new WeakMap();
function mentionRe(mentions) {
  let re = mentionRes.get(mentions);
  if (!re) {
    const names = [...mentions].sort((a, b) => b.length - a.length).map((n) => n.replace(/[.*+?^${}()|[\]\\/]/g, '\\$&'));
    re = new RegExp(`@(${names.join('|')})(?![\\p{L}\\p{N}_-]|\\.[\\p{L}\\p{N}_])`, 'giu');
    mentionRes.set(mentions, re);
  }
  re.lastIndex = 0;
  return re;
}
// Append `text` as text nodes, upgrading @username tokens that name a real roster
// member (`mentions` = lowercase username set) into highlighted mention chips — our own
// name gets the louder `.me` style. Everything stays textContent (escaped by construction).
function appendTextWithMentions(frag, text, mentions) {
  let from = 0;
  for (const l of linksIn(text)) {
    appendMentions(frag, text.slice(from, l.start), mentions);
    frag.appendChild(linkNode(l));
    from = l.end;
  }
  appendMentions(frag, from ? text.slice(from) : text, mentions);
}
function appendMentions(frag, text, mentions) {
  if (!text) return;
  if (!mentions || !mentions.size || !text.includes('@')) {
    frag.appendChild(document.createTextNode(text));
    return;
  }
  const re = mentionRe(mentions);
  let last = 0, mm;
  while ((mm = re.exec(text))) {
    const name = mm[1].toLowerCase();
    // Not in the middle of a word or an address.
    const before = [...text.slice(Math.max(0, mm.index - 2), mm.index)].pop();
    if (before && /[\p{L}\p{N}_.@-]/u.test(before)) continue;
    if (mm.index > last) frag.appendChild(document.createTextNode(text.slice(last, mm.index)));
    const sp = document.createElement('span');
    const me = name === (myName || '').toLowerCase() || !!(cur.myFormer && cur.myFormer.has(name));
    sp.className = 'mention' + (me ? ' me' : '');
    sp.textContent = mm[0];
    frag.appendChild(sp);
    last = mm.index + mm[0].length;
  }
  if (last < text.length) frag.appendChild(document.createTextNode(text.slice(last)));
}
// Whoever wrote it chose the text, so this takes a time that grows with its length and no faster:
// the links are looked for once, and each marker again only once the text is past the one found.
function formatText(text, mentions) {
  const frag = document.createDocumentFragment();
  const all = String(text);
  const links = linksIn(all);
  // (What stands in an address is part of it: `my_page_1` is not italics.)
  const inLink = new Uint8Array(all.length + 1);
  for (const l of links) inLink.fill(1, l.start + 1, l.end);
  const found = FMT_PATTERNS.map((p) => ({ p, re: new RegExp(p.re.source, 'g'), m: null, from: -1 }));
  let at = 0, link = 0;
  let guard = 0;
  while (at < all.length && guard++ < 5000) {
    let best = null;
    for (const f of found) {
      if (f.from < 0 || (f.m && f.m.index < at)) {
        f.re.lastIndex = f.from = at;
        f.m = f.re.exec(all);
      }
      const m = f.m;
      if (m && !inLink[m.index] && !inLink[m.index + m[0].length] && (!best || m.index < best.m.index)) best = f;
    }
    while (link < links.length && links[link].start < at) link++;
    const next = links[link];
    if (next && (!best || next.start < best.m.index)) {
      appendMentions(frag, all.slice(at, next.start), mentions);
      frag.appendChild(linkNode(next));
      at = next.end;
      continue;
    }
    if (!best) break;
    appendTextWithMentions(frag, all.slice(at, best.m.index), mentions);
    frag.appendChild(fmtNode(best.p.kind, best.m[1]));
    at = best.m.index + best.m[0].length;
  }
  appendTextWithMentions(frag, all.slice(at), mentions);
  return frag;
}
// Strip markers for previews (chat-list last-message line).
function stripMarkers(text) {
  return String(text).replace(/\|\|([\s\S]+?)\|\||[*_~`]([^*_~`\n]+?)[*_~`]/g, (_, a, b) => a || b);
}

// ── Links ───────────────────────────────────────────────────────────────────────
// An address in a message can be tapped: its full address is shown first, and then the
// system's browser opens it. Nothing is ever fetched for one, and only http and https count.
// (No bidirectional marks in it: they turn letters around, and an address reads as another.)
const LINK = /https?:\/\/[^\s<>"`\u200e\u200f\u202a-\u202e\u2066-\u2069]+/gi;
const LINK_MAX = 2048;
function linksIn(text) {
  if (!text.includes('://')) return [];
  const out = [];
  for (const m of text.matchAll(LINK)) {
    const raw = linkRaw(m[0]);
    const url = linkUrl(raw);
    if (url) out.push({ start: m.index, end: m.index + raw.length, raw, url });
  }
  return out;
}
// What follows it in the sentence is not part of it; a bracket is, if it was opened there.
function linkRaw(raw) {
  const count = {};
  for (const c of raw) if ('()[]{}'.includes(c)) count[c] = (count[c] || 0) + 1;
  let end = raw.length;
  for (; end > 0; end--) {
    const last = raw[end - 1];
    const open = { ')': '(', ']': '[', '}': '{' }[last];
    if (!(open ? count[last] > (count[open] || 0) : /[.,;:!?'*_~|]/.test(last))) break;
    if (open) count[last]--;
  }
  return raw.slice(0, end);
}
// (An address with a name before the host, `https://bank.example@other.example`, is there to
// be misread, and is left as text.)
function linkUrl(raw) {
  try {
    const u = new URL(raw);
    return /^https?:$/.test(u.protocol) && u.hostname && !u.username && !u.password && u.href.length <= LINK_MAX ? u : null;
  } catch (_) { return null; }
}
function linkNode({ raw, url }) {
  const a = document.createElement('span');
  a.className = 'link';
  a.setAttribute('role', 'link');
  a.tabIndex = 0;
  a.textContent = raw;
  a.onclick = (e) => {
    e.stopPropagation();
    if (!String(window.getSelection && window.getSelection() || '')) askLink(url, raw); // (not at the end of selecting it)
  };
  a.onkeydown = (e) => { if (e.key === 'Enter') { e.preventDefault(); e.stopPropagation(); askLink(url, raw); } };
  return a;
}
// The host as it is read: as it was written, if all its letters are of one alphabet, else the
// way browsers spell it out (`xn--…`), where an а is not taken for an a.
function hostShown(url, raw) {
  const typed = raw.replace(/^https?:\/\//i, '').split(/[/?#:]/)[0].toLowerCase();
  if (/^[\x00-\x7f]*$/.test(typed)) return url.hostname;
  const alphabets = ['Latin', 'Cyrillic', 'Greek', 'Armenian', 'Hebrew', 'Arabic', 'Devanagari', 'Thai', 'Georgian', 'Hangul', 'Han']
    .filter((s) => new RegExp(`\\p{Script=${s}}`, 'u').test(typed));
  return alphabets.length === 1 && /^[\p{L}\p{M}\p{N}.-]+$/u.test(typed) ? typed : url.hostname;
}
async function askLink(url, raw) {
  let proxy = null;
  try { proxy = await invoke('socks_proxy'); } catch (_) { /* then nothing is said of it */ }
  const host = hostShown(url, raw);
  const odd = host === url.hostname && /(^|\.)xn--/.test(host);
  const card = openModal(
    `<h3>Open this link?</h3>
     <p class="link-full"><span>${escapeHtml(url.protocol)}//</span><b>${escapeHtml(host)}</b><span>${escapeHtml((url.port ? ':' + url.port : '') + url.pathname + url.search + url.hash)}</span></p>
     ${odd ? '<p class="link-warn">This address has letters of other alphabets, and one of them may not be the letter it looks like. It is spelled out here.</p>' : ''}
     ${proxy ? '<p class="link-warn">Sona goes through a proxy. Your browser may not: the site could then see where you are.</p>' : ''}
     <button class="btn" id="mo-open">Open in browser</button>
     <button class="btn btn-ghost btn-sm" id="mo-copy">Copy address</button>
     <button class="btn btn-ghost btn-sm" id="mo-no">Cancel</button>`);
  card.querySelector('#mo-open').onclick = () => {
    closeModal();
    invoke('open_link', { url: url.href }).catch((e) => toast(say(e), 'err'));
  };
  card.querySelector('#mo-copy').onclick = async () => {
    closeModal();
    try { await navigator.clipboard.writeText(url.href); toast('Copied', 'ok'); } catch (_) { toast('Copy failed', 'err'); }
  };
  card.querySelector('#mo-no').onclick = closeModal;
}
