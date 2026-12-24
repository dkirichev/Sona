// ═══════════════════════════════════════════════════════════════════════════════
// Open-source licenses: what Sona is made of, who wrote it, and on which terms.
// licenses.json is written by packaging/licenses/collect.py; it is read when the list is
// opened, and a text is put on the page when its row is.
// ═══════════════════════════════════════════════════════════════════════════════

async function openLicenses() {
  const system = IS_ANDROID ? 'android' : /windows/i.test(navigator.userAgent) ? 'windows' : 'linux';
  let data;
  try {
    data = await (await fetch('licenses.json')).json();
  } catch (_) { toast('The list could not be read', 'err'); return; }
  const parts = data.parts.filter((p) => p.in.includes(system));
  const rows = parts.map((p) => `<details><summary>${escapeHtml(`${p.name} ${p.version}`.trim())}<em>${escapeHtml(p.license)}</em></summary></details>`);
  const card = openModal(
    `<h3>Open-source licenses</h3>
     <p>Sona is free software under the GNU GPL, version 3 or later, and it is made with the
       work of others. Open a line for its license.</p>
     <div class="licenses">${rows.join('')}</div>
     <button class="btn btn-ghost btn-sm" id="mo-no">Close</button>`);
  $$('details', card).forEach((row, i) => {
    row.addEventListener('toggle', () => {
      if (!row.open || row.children.length > 1) return;
      const text = document.createElement('pre');
      text.textContent = [parts[i].url, ...parts[i].texts.map((t) => data.texts[t])].join('\n\n');
      row.append(text);
    });
  });
  card.querySelector('#mo-no').onclick = closeModal;
}
$('#se-licenses').onclick = openLicenses;
