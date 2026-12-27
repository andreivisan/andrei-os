/* Files on cards and pictures for the assistant: choose, drop or paste them, and
 * look at the pictures. */
'use strict';

const isPicture = (f) => f.width != null;
const originalOf = (f) => `/files/${f.hash}/original/${encodeURIComponent(f.name)}`;
// PDFs have a preview too, but are read in a tab of their own
const inViewer = (f) => isPicture(f) && f.mime.startsWith('image/');
function sizeOf(bytes) {
  const i = Math.min(Math.floor(Math.log2(Math.max(bytes, 1)) / 10), 3);
  return `${(bytes / 1024 ** i).toFixed(i > 1 ? 1 : 0)} ${['B', 'KB', 'MB', 'GB'][i]}`;
}

// ---- the card editor: `card.files` has what the server knows, or, on a card
// that does not exist yet, {file, url} waiting for it
function showFiles() {
  const list = card.files || [];
  $('[data-file-count]').textContent = list.length || '';
  $('[data-files]').replaceChildren(...list.map(fileTile),
    el('button', { type: 'button', class: 'file file--add', onclick: () => $('[data-file-input]').click() }, icon('plus'), el('span', {}, list.length ? 'Add' : 'Add, drop or paste')));
}
function fileTile(f) {
  const name = f.file?.name || f.name;
  const picture = f.url || (isPicture(f) && `/files/${f.hash}/preview`);
  const body = picture
    ? [el('img', { src: picture, alt: name, draggable: 'false' })]
    : [icon('file'), el('span', { class: 'file__name' }, name), el('span', { class: 'meta' }, sizeOf(f.file?.size ?? f.size))];
  const open = f.hash && !inViewer(f)
    ? el('a', { class: 'file__open', href: originalOf(f), target: '_blank', rel: 'noopener', title: name }, ...body)
    : el('button', { type: 'button', class: 'file__open', title: name, onclick: () => { if (f.hash) { view(f); } } }, ...body);
  return el('div', { class: `file${picture ? ' file--picture' : ''}${f.busy ? ' is-busy' : ''}` }, open,
    f.cover ? el('span', { class: 'file__cover' }, 'Cover') : null,
    f.busy ? null : el('button', { type: 'button', class: 'file__remove', 'aria-label': `Remove ${name}`, onclick: () => removeFile(f) }, icon('close')));
}
/** Pictures shown from memory have an address that has to be given back. */
function dropStaged() {
  for (const f of card.files || []) { if (f.url) { URL.revokeObjectURL(f.url); } }
  card.files = [];
}
const staged = (file) => ({ file, url: /^image\/(png|jpeg|gif|webp|avif|svg\+xml)$/.test(file.type) ? URL.createObjectURL(file) : null });

/** Put files on the open card. A new card keeps them until it is saved. */
async function takeFiles(files) {
  const waiting = [...files].map(staged);
  if (!waiting.length) { return; }
  card.files.push(...waiting);
  if (!card.id) { showFiles(); return; }
  const { id } = card;
  waiting.forEach((w) => { w.busy = true; });
  showFiles();
  card.changed = true;
  for (const w of waiting) { // in order: the first picture becomes the cover
    const saved = await uploadOne(id, w.file).catch((err) => { fail(err); return null; });
    if (w.url) { URL.revokeObjectURL(w.url); }
    if (card.id !== id) { continue; } // another card is open by now
    card.files = card.files.flatMap((f) => (f === w ? (saved ? [saved] : []) : [f]));
    showFiles();
  }
}
async function uploadOne(id, file) {
  const r = await fetch(`/api/tasks/${id}/files`, {
    method: 'POST', body: file,
    headers: { 'X-Requested-With': 'fetch', 'X-File-Name': encodeURIComponent(file.name || 'picture.png'), 'Content-Type': 'application/octet-stream' },
  });
  const data = await r.json().catch(() => ({}));
  pages.clear();
  peeked.id = null;
  if (!r.ok) { throw new Error(`${file.name}: ${data.error || r.statusText}`); }
  return data;
}
/** One after the other, so they keep their order and the first becomes the cover. */
async function uploadAll(id, files) {
  let n = 0;
  for (const f of files) { try { await uploadOne(id, f); n += 1; } catch (err) { fail(err); } }
  return n;
}
async function removeFile(f) {
  card.files = card.files.filter((x) => x !== f);
  if (!f.hash) { if (f.url) { URL.revokeObjectURL(f.url); } showFiles(); return; }
  const { id } = card;
  const again = async () => { if (card.id === id && taskDialog.open) { await loadCard(); } else { refresh(); } };
  showFiles();
  card.changed = true;
  try {
    await api('DELETE', `/api/files/${f.id}`);
    if (f.cover) { await again(); } // another one took over
    toast(`Removed: ${f.name}`, { action: 'Undo', run: () => api('POST', `/api/files/${f.id}/restore`).then(again).catch(fail) });
  } catch (err) { fail(err); again(); }
}
on('change', '[data-file-input]', (e, i) => { takeFiles([...i.files]); i.value = ''; });

// ---- pictures, large
const viewer = $('#viewer');
const viewerImg = $('[data-viewer-img]');
let viewing = null;
let shown = []; // what the arrows go through
/** A file of the open card, or a picture from a chat: { src, name }. */
function view(f, among = card.files.filter(inViewer)) {
  viewing = f;
  shown = among;
  // the preview is there at once, the real one follows
  const full = f.src || (['image/heic', 'image/tiff'].includes(f.mime) ? `/files/${f.hash}/large` : originalOf(f));
  viewerImg.src = f.src || `/files/${f.hash}/preview`;
  viewerImg.alt = f.name;
  const real = new Image();
  real.src = full;
  real.decode().then(() => { if (viewing === f) { viewerImg.src = full; } }).catch(() => {});
  $('[data-viewer-name]').textContent = shown.length > 1 ? `${f.name} · ${shown.indexOf(f) + 1} of ${shown.length}` : f.name;
  $('[data-viewer-cover]').textContent = f.cover ? 'Hide on card' : 'Show on card';
  $('[data-viewer-original]').href = f.src || originalOf(f);
  $$('[data-viewer-cover], [data-viewer-original], [data-viewer-remove]').forEach((b) => { b.hidden = !f.hash; });
  $$('[data-viewer-step]').forEach((b) => { b.hidden = shown.length < 2; });
  if (!viewer.open) { viewer.showModal(); }
}
function step(by) {
  if (shown.length > 1) { view(shown[(shown.indexOf(viewing) + by + shown.length) % shown.length], shown); }
}
on('click', '[data-viewer-step]', (e, b) => step(Number(b.dataset.viewerStep)));
viewer.addEventListener('keydown', (e) => { const by = { ArrowLeft: -1, ArrowRight: 1 }[e.key]; if (by) { e.preventDefault(); step(by); } });
viewer.addEventListener('click', (e) => { if (e.target === viewer || e.target === viewerImg) { viewer.close(); } });
viewer.addEventListener('close', () => { viewing = null; viewerImg.removeAttribute('src'); });
on('click', '[data-viewer-cover]', async () => {
  const f = viewing;
  try {
    await api('PATCH', `/api/files/${f.id}`, { cover: !f.cover });
    card.changed = true;
    const cover = !f.cover;
    card.files.forEach((x) => { x.cover = x === f && cover; });
    showFiles();
    view(f);
  } catch (err) { fail(err); }
});
on('click', '[data-viewer-remove]', () => { const f = viewing; viewer.close(); removeFile(f); });

// ---- pictures for the assistant. They go up as soon as they are added, so that
// they are ready when the question is. Each is {name, img, sent}: `sent` gives
// what the server keeps.
const PICTURES = 8;
const PICTURE_MB = 60;
const tray = $('[data-tray]');
const pictureUrl = (p) => `/api/assistant/pictures/${p.id}`;
const looksLikePicture = (f) => (f.type.startsWith('image/') && f.type !== 'image/svg+xml') || /\.hei[cf]$/i.test(f.name);

/** Tell why, if the chosen model has no eyes for what is attached. */
function cannotSee() {
  const model = models.find((m) => m.id === modelSelect.value);
  if (!attached.length || model?.vision !== false) { return false; }
  const others = models.filter((m) => m.vision).map((m) => m.name.replace(/:latest$/, ''));
  fail(new Error(`${model.name.replace(/:latest$/, '')} cannot look at pictures. ${others.length ? `Pick one that can: ${others.join(', ')}.` : 'Install a model that can, such as qwen3-vl.'}`));
  return true;
}
function showTray() {
  tray.hidden = !attached.length;
  tray.replaceChildren(...attached.map((p) => el('div', { class: `file file--picture${p.id ? '' : ' is-busy'}` },
    el('button', { type: 'button', class: 'file__open', title: p.name, onclick: () => viewPicture(p, attached) }, p.img),
    el('button', { type: 'button', class: 'file__remove', 'aria-label': `Remove ${p.name}`, onclick: () => { attached = attached.filter((x) => x !== p); showTray(); composer.elements.message.focus(); } }, icon('close')))));
}
function viewPicture(p, among) {
  const all = among.filter((x) => x.id).map((x) => ({ of: x, src: pictureUrl(x), name: x.name || 'Picture' }));
  const f = all.find((x) => x.of === p);
  if (f) { view(f, all); }
}
/** Pictures above a question: new ones, or {id, width, height} from an earlier chat. */
function pictureRow(pictures) {
  return el('div', { class: `shots${pictures.length > 1 ? ' shots--many' : ''}` }, ...pictures.map((p) => {
    const shot = el('button', { type: 'button', class: 'shot', 'aria-label': 'Look at the picture', onclick: () => viewPicture(p, pictures) },
      p.img || el('img', { src: pictureUrl(p), alt: '' }));
    // its place is kept before it is loaded, so the chat does not jump
    const size = ({ width, height }) => { shot.style.setProperty('--w', width); shot.style.setProperty('--h', height); };
    if (p.width) { size(p); } else { p.sent.then(size, () => {}); }
    return shot;
  }));
}
async function sendPicture(file) {
  if (file.size > PICTURE_MB * 1024 ** 2) { throw new Error(`too big (${PICTURE_MB} MB at most)`); }
  const r = await fetch('/api/assistant/pictures', { method: 'POST', body: file, headers: { 'X-Requested-With': 'fetch', 'Content-Type': 'application/octet-stream' } });
  const kept = await r.json().catch(() => ({}));
  if (!r.ok) { throw new Error(kept.error || r.statusText); }
  return kept;
}
/** `fresh`: about something new, as when you ask on Home. */
async function showAssistant(files, fresh = false) {
  let pictures = files.filter(looksLikePicture);
  if (pictures.length < files.length) { fail(new Error('The assistant looks at pictures only. Other files can go on a card.')); }
  const room = PICTURES - attached.length;
  if (pictures.length > room) { fail(new Error(`${PICTURES} pictures at most in one message.`)); pictures = pictures.slice(0, room); }
  if (!pictures.length) { return; }
  if (fresh) { chatLoaded = true; await openChat(null); }
  if (!assistantOpen()) { toggleAssistant(true); } else { composer.elements.message.focus({ preventScroll: true }); }
  for (const file of pictures) {
    const { url } = staged(file); // what the browser can show itself is there at once
    const p = { name: file.name || 'Picture', img: el('img', { alt: file.name || '', draggable: 'false', src: url }) };
    p.sent = sendPicture(file);
    p.sent.then(async (kept) => {
      Object.assign(p, kept);
      const ready = new Image(); // swapped only when it is decoded, so nothing flickers
      ready.src = pictureUrl(p);
      await ready.decode().catch(() => {});
      p.img.src = ready.src;
    }, (err) => {
      // once it is on its way with a question, the chat says so
      if (attached.includes(p)) { attached = attached.filter((x) => x !== p); fail(new Error(`${p.name}: ${err.message}`)); }
    }).finally(() => { if (url) { URL.revokeObjectURL(url); } showTray(); });
    attached.push(p);
  }
  showTray();
  cannotSee();
}
on('click', '[data-picture-add]', () => $('[data-picture-input]').click());
on('change', '[data-picture-input]', (e, i) => { showAssistant([...i.files]); i.value = ''; });

// ---- drop and paste, anywhere
const overAssistant = (e) => (e.target.closest?.('.assistant, [data-ask]') || null);
const carriesFiles = (e) => !dragging && e.dataTransfer?.types.includes('Files') && (!$('[data-expenses]') || overAssistant(e));
/** Where files let go here would end up: the open card, the assistant, a card, a column (as a new card), or a new task. */
function fileTarget(e) {
  if (taskDialog.open) { return taskDialog; }
  if ($('dialog[open]')) { return null; }
  if (overAssistant(e)) { return overAssistant(e); }
  return e.target.closest?.('[data-card], [data-task-id]') || e.target.closest?.('[data-column]') || e.target.closest?.('.canvas');
}
let over = null;
function markTarget(t) { if (t !== over) { over?.classList.remove('takes-files'); t?.classList.add('takes-files'); over = t; } }
document.addEventListener('dragover', (e) => {
  if (!carriesFiles(e)) { return; }
  e.preventDefault(); // or the browser would open the file instead of this app
  const t = fileTarget(e);
  e.dataTransfer.dropEffect = t ? 'copy' : 'none';
  markTarget(t);
});
document.addEventListener('dragleave', (e) => { if (!e.relatedTarget) { markTarget(null); } });
document.addEventListener('drop', async (e) => {
  if (!carriesFiles(e)) { return; }
  e.preventDefault();
  const t = fileTarget(e);
  const files = [...e.dataTransfer.files];
  markTarget(null);
  if (!t || !files.length) { return; }
  if (t === taskDialog) { takeFiles(files); return; }
  if (t.matches('.assistant, [data-ask]')) { showAssistant(files, t !== panel); return; }
  const { taskId, title, column, name } = t.dataset;
  if (taskId) {
    const n = await uploadAll(taskId, files);
    if (n) { toast(`Added to ${title || 'the task'}`, { action: 'Open', run: () => openTask({ id: taskId }) }); refresh(); }
    return;
  }
  openTask({ ...taskDefaults(), files, column: column && { id: column, name } });
});
document.addEventListener('paste', (e) => {
  const files = [...(e.clipboardData?.files || [])];
  if (!files.length) { return; }
  if (overAssistant(e) && !$('dialog[open]')) {
    // copied cells and the like come as text and as a picture of it: the text is meant
    if (!e.clipboardData.getData('text/plain')) { e.preventDefault(); showAssistant(files, overAssistant(e) !== panel); }
    return;
  }
  if ($('[data-expenses]')) { return; }
  if (taskDialog.open && !viewer.open) { e.preventDefault(); takeFiles(files); return; }
  // a copied picture anywhere else is the start of an idea
  if ($('dialog[open]') || e.target.closest?.('input, textarea') || !files.some((f) => f.type.startsWith('image/'))) { return; }
  e.preventDefault();
  openTask({ ...taskDefaults(), files });
});
