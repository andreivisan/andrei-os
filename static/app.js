/* AndreiOS client. Pages are rendered by the server; this file swaps them in
 * without a full reload (so the assistant keeps talking while you navigate)
 * and adds the interactions. Listeners sit on `document`, so content that is
 * swapped in later works without any set-up. */
'use strict';

// ------------------------------------------------------------------ helpers
const $ = (sel, root = document) => root.querySelector(sel);
const $$ = (sel, root = document) => [...root.querySelectorAll(sel)];
const store = {
  get(k) { try { return sessionStorage.getItem(k); } catch { return null; } },
  set(k, v) { try { v == null ? sessionStorage.removeItem(k) : sessionStorage.setItem(k, v); } catch { /* private mode */ } },
};

/** el('button', {class: 'x', onclick: f}, 'text', child) */
function el(tag, attrs = {}, ...children) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (k.startsWith('on')) { e.addEventListener(k.slice(2), v); } else if (v != null && v !== false) { e.setAttribute(k, v === true ? '' : v); }
  }
  e.append(...children.filter((c) => c != null));
  return e;
}
function icon(name) {
  const t = document.createElement('template');
  t.innerHTML = `<svg class="i"><use href="#i-${name}"/></svg>`;
  return t.content.firstChild;
}

function on(type, sel, fn) {
  document.addEventListener(type, (e) => {
    const t = e.target.closest?.(sel);
    if (t) { fn(e, t); }
  });
}

function toast(msg, { kind, action, run } = {}) {
  const t = el('div', { class: 'toast' + (kind ? ` toast--${kind}` : '') }, msg);
  if (action) { t.append(el('button', { type: 'button', onclick: () => { t.remove(); run(); } }, action)); }
  $('.toasts').append(t);
  setTimeout(() => t.remove(), kind || action ? 8000 : 3000);
}
const fail = (e) => toast(e.message || String(e), { kind: 'error' });

// Same-origin JSON only: the server refuses anything else (CSRF guard).
async function api(method, url, body) {
  const headers = { 'X-Requested-With': 'fetch', Accept: 'application/json' };
  if (body !== undefined) { headers['Content-Type'] = 'application/json'; }
  const r = await fetch(url, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
  const data = await r.json().catch(() => ({}));
  if (!r.ok) { throw new Error(data.error || `${r.status} ${r.statusText}`); }
  if (data.warning) { toast(data.warning, { kind: 'warn' }); }
  if (method !== 'GET') { pages.clear(); peeked.id = null; }
  return data;
}

// ------------------------------------------------------------------ navigation
const pages = new Map(); // url -> {at, page}: what hovering a link fetched
const PREFETCH_TTL = 5000;
let here = location.pathname + location.search;
let turn = 0;
let dragging = null; // set by board.js: a page must not change under a drag
let pageTitle = document.title; // the window's title can also carry the timer
let titlePrefix = '';
function setTitle(title = pageTitle, prefix = titlePrefix) {
  pageTitle = title;
  titlePrefix = prefix;
  document.title = prefix + title;
}

function fetchPage(url) {
  const hit = pages.get(url);
  if (hit && Date.now() - hit.at < PREFETCH_TTL) { return hit.page; }
  const page = fetch(url, { headers: { Accept: 'text/html' } }).then(async (r) => {
    if (!(r.headers.get('content-type') || '').startsWith('text/html')) { throw new Error('not a page'); }
    return { url: r.url, html: await r.text() };
  });
  page.catch(() => pages.delete(url));
  pages.set(url, { at: Date.now(), page });
  return page;
}

/** Show the page in `html`. `same`: it is the page already shown, so only what
 *  is different changes: pictures do not flicker, scrolled things stay put. */
function swapIn(html, same = false) {
  const next = new DOMParser().parseFromString(html, 'text/html');
  if (!$('[data-swap=main]', next)) { return false; }
  const target = $('[name=target]');
  const chosen = target.value;
  for (const old of $$('[data-swap]')) {
    const fresh = $(`[data-swap=${old.dataset.swap}]`, next);
    if (!fresh) { continue; }
    if (same || old.dataset.swap !== 'main') { morphChildren(old, fresh); } else { old.replaceWith(document.adoptNode(fresh)); }
  }
  if (same) { $$('.canvas :is(input, textarea, select)').forEach(asSent); }
  $('[name=target]').value = chosen; // the task dialog may be open
  setTitle(next.title);
  document.dispatchEvent(new CustomEvent('swapped', { detail: next }));
  return true;
}

const keyOf = (n) => n.dataset && (n.dataset.taskId || n.dataset.column || n.dataset.sprint || n.dataset.focusKey);
/** Turn the children of `from` into those of `to`. What has a key is found again wherever it went. */
function morphChildren(from, to) {
  const keyed = new Map();
  for (const c of from.children) { const k = keyOf(c); if (k) { keyed.set(k, c); } }
  let at = from.firstChild;
  for (const want of [...to.childNodes]) {
    const k = keyOf(want);
    const have = k ? keyed.get(k) : at && !keyOf(at) ? at : null;
    if (!have) { from.insertBefore(document.adoptNode(want), at); continue; }
    keyed.delete(k);
    if (have === at) { at = at.nextSibling; } else { from.insertBefore(have, at); }
    morph(have, want);
  }
  while (at) { const next = at.nextSibling; putInstead(at); at = next; }
}
/** Replace or remove a node. If the cursor is in it, leaving can run a handler
 *  that puts something else in its place first: that goes too. */
function putInstead(old, fresh) {
  const mark = new Comment();
  old.before(mark);
  const after = old.nextSibling;
  if (old.contains(document.activeElement)) { document.activeElement.blur(); }
  while (mark.nextSibling && mark.nextSibling !== after) { mark.nextSibling.remove(); }
  if (fresh) { mark.replaceWith(document.adoptNode(fresh)); } else { mark.remove(); }
}
function morph(from, to) {
  if (from.isEqualNode(to)) { return; }
  if (from.nodeName !== to.nodeName) { putInstead(from, to); return; }
  if (from.nodeType !== Node.ELEMENT_NODE) { from.data = to.data; return; }
  for (const { name, value } of [...to.attributes]) { if (from.getAttribute(name) !== value) { from.setAttribute(name, value); } }
  for (const { name } of [...from.attributes]) {
    if (!to.hasAttribute(name) && !(name === 'open' && from.nodeName === 'DETAILS')) { from.removeAttribute(name); } // folds are the reader's
  }
  morphChildren(from, to);
}
/** A field remembers what was typed even when its HTML changes: back to what the server says. */
function asSent(f) {
  if (f.type === 'checkbox') { f.checked = f.defaultChecked; } else if (f.nodeName === 'SELECT') {
    const i = [...f.options].findIndex((o) => o.defaultSelected);
    f.selectedIndex = Math.max(i, 0);
  } else if (f.value !== f.defaultValue) { f.value = f.defaultValue; }
}

/** Go to `url`. `scroll`: where to start on the new page; `push: false` for back/forward. */
async function visit(url, { push = true, scroll = 0, replace = false } = {}) {
  const mine = ++turn;
  let page;
  try { page = await fetchPage(url); } catch { location.href = url; return; }
  if (mine !== turn) { return; } // a later click won
  const to = new URL(page.url);
  const hash = new URL(url, location.href).hash;
  if (push && !replace) { rememberScroll(); }
  const focus = keepFocus();
  if (!swapIn(page.html, to.pathname + to.search === here)) { location.href = url; return; }
  here = to.pathname + to.search;
  if (replace) { history.replaceState({}, '', here); } else if (push) { history.pushState({}, '', here + hash); }
  document.body.classList.remove('side-open');
  const canvas = $('.canvas');
  if (replace) { focus(); } else { canvas.classList.add('is-entering'); }
  if (hash) { document.getElementById(decodeURIComponent(hash.slice(1)))?.scrollIntoView(); } else { canvas.scrollTop = scroll; }
}
const rememberScroll = () => history.replaceState({ scroll: $('.canvas').scrollTop }, '');

/** Text and cursor of the field being typed in, to put back after a swap. */
function keepFocus() {
  const a = document.activeElement;
  const key = a?.dataset?.focusKey;
  if (!key) { return () => {}; }
  const { value, selectionStart: s, selectionEnd: e } = a;
  return (keepText = true) => {
    const n = $(`[data-focus-key="${key}"]`);
    if (!n) { return; }
    if (value === undefined) { n.focus({ preventScroll: true }); return; } // a card, not a field
    if (keepText) { n.value = value; }
    n.focus({ preventScroll: true });
    if (keepText) { n.setSelectionRange(s, e); }
  };
}

/** Show the current page as it is now. In the background it backs off when
 *  that would throw away something half-typed. */
async function refresh({ background = false, clearField = false } = {}) {
  pages.clear();
  const unsaved = () => $$('.canvas :is(input:not([type=hidden], [type=checkbox], [data-card-filter]), textarea)').some((i) => !i.dataset.focusKey && i.value !== i.defaultValue);
  if (background && (unsaved() || dragging)) { return; }
  const mine = ++turn;
  const page = await fetchPage(here).catch(() => null);
  if (!page || mine !== turn || (background && dragging)) { return; }
  const focus = keepFocus();
  const top = $('.canvas').scrollTop;
  const scrolled = $$('.shelf, [data-keep-scroll]').map((s) => [s.scrollLeft, s.scrollTop]);
  if (!swapIn(page.html, true)) { return; }
  $('.canvas').scrollTop = top;
  $$('.shelf, [data-keep-scroll]').forEach((s, i) => { [s.scrollLeft, s.scrollTop] = scrolled[i] || [0, 0]; });
  focus(!clearField);
}
let refreshTimer;
function refreshSoon(ms) { clearTimeout(refreshTimer); refreshTimer = setTimeout(() => refresh({ background: true }), ms); }

/** The link's address when it is a page of this app, otherwise null. */
function pageOf(a) {
  if (!a || a.target || a.hasAttribute('download') || a.origin !== location.origin) { return null; }
  if (/^\/(media|posters|static|api)\//.test(a.pathname)) { return null; }
  return a.pathname + a.search + a.hash;
}

// The sidebar and tabs act when the button goes down, as they do on a Mac: that
// is most of a click's time.
let pressed = null;
document.addEventListener('pointerdown', (e) => {
  pressed = null;
  if (e.button || e.pointerType !== 'mouse' || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) { return; }
  const url = pageOf(e.target.closest(':is(.side, .segmented) a[href]'));
  if (url && url !== here) { pressed = url; visit(url); }
});
document.addEventListener('click', (e) => {
  const was = pressed;
  pressed = null;
  if (was && pageOf(e.target.closest('a[href]')) === was) { e.preventDefault(); return; }
  if (e.defaultPrevented || e.button || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) { return; }
  const a = e.target.closest('a[href]');
  const url = pageOf(a);
  if (!url || (a.hash && a.pathname + a.search === here)) { return; } // same-page anchors scroll by themselves
  e.preventDefault();
  visit(url);
});
// What the pointer rests on is fetched before it is clicked.
let hoverTimer;
document.addEventListener('pointerover', (e) => {
  clearTimeout(hoverTimer);
  const a = e.target.closest('a[href]');
  const url = pageOf(a);
  if (url && !a.hash && !('noPrefetch' in a.dataset) && url !== here) {
    hoverTimer = setTimeout(() => fetchPage(url).catch(() => {}), 20);
    return;
  }
  const id = !a && e.target.closest('[data-card], [data-task-open]')?.closest('[data-task-id]')?.dataset.taskId;
  if (id) { hoverTimer = setTimeout(() => peek(id).catch(() => {}), 20); }
});
/** A task as the editor needs it, fetched at most once in a few seconds. */
let peeked = { id: null, at: 0, data: null };
function peek(id) {
  if (peeked.id === String(id) && Date.now() - peeked.at < PREFETCH_TTL) { return peeked.data; }
  peeked = { id: String(id), at: Date.now(), data: api('GET', `/api/tasks/${id}`) };
  return peeked.data;
}
history.scrollRestoration = 'manual';
addEventListener('popstate', (e) => {
  if (location.pathname + location.search === here) { return; } // only the #anchor changed
  visit(location.pathname + location.search + location.hash, { push: false, scroll: e.state?.scroll || 0 });
});
document.addEventListener('scroll', (e) => {
  if (e.target.classList?.contains('canvas')) { e.target.classList.toggle('is-scrolled', e.target.scrollTop > 56); }
}, { capture: true, passive: true });

on('click', '[data-back]', () => history.back());
on('click', '[data-side-toggle]', () => document.body.classList.toggle('side-open'));
on('click', '[data-dialog-close]', (e, b) => b.closest('dialog').close());
// a click on the backdrop is a click on the dialog itself
document.addEventListener('pointerdown', (e) => { if (e.target.matches?.('dialog.palette')) { e.target.close(); } });

on('change', '[data-filters]', (e, f) => applyFilters(f));
on('input', '[data-filters] input', (e, i) => { clearTimeout(refreshTimer); refreshTimer = setTimeout(() => applyFilters(i.form), 40); });
on('submit', '[data-filters]', (e, f) => { e.preventDefault(); applyFilters(f); });
function applyFilters(f) {
  if (!f.isConnected) { return; }
  const q = new URLSearchParams([...new FormData(f)].filter(([, v]) => v));
  visit(`${f.getAttribute('action')}?${q}`, { replace: true });
}

// ------------------------------------------------------------------ tasks
/** Where a new task belongs, judging by the page. */
function taskDefaults() {
  const area = here.match(/^\/area\/(\w+)/)?.[1];
  return { project: $('[data-project]')?.dataset.project, area };
}

function setDone(id, done) {
  return api('PATCH', `/api/tasks/${id}`, { status: done ? 'done' : 'todo' });
}
on('change', '[data-task-toggle]', async (e, box) => {
  const row = box.closest('[data-task-id]');
  const { taskId: id, title } = row.dataset;
  const done = box.checked;
  row.classList.toggle('is-done', done);
  try {
    await setDone(id, done);
    row.dataset.status = done ? 'done' : 'todo';
    if (done) { toast(`Done: ${title}`, { action: 'Undo', run: () => setDone(id, false).then(() => refresh()).catch(fail) }); }
    refreshSoon(900);
  } catch (err) {
    box.checked = !done;
    row.classList.toggle('is-done', !done);
    fail(err);
  }
});
on('click', '[data-new-task]', () => openTask(taskDefaults()));

on('submit', '[data-add-task]', async (e, f) => {
  e.preventDefault();
  const v = Object.fromEntries(new FormData(f));
  if (!v.title.trim()) { return; }
  for (const k of ['project_id', 'column_id', 'sprint_id']) { if (v[k]) { v[k] = Number(v[k]); } }
  if (v.due_date === 'today') { v.due_date = new Date().toLocaleDateString('sv'); } // sv: YYYY-MM-DD
  try {
    await api('POST', '/api/tasks', v);
    refresh({ clearField: true });
  } catch (err) { fail(err); }
});

// ------------------------------------------------------------------ command palette
const palette = $('#palette');
const paletteInput = $('input', palette);
const paletteList = $('.palette__list');
let palettePick = null; // set while choosing a note for something else
let paletteTasks = null; // {run, none}: the same for a task
let paletteSeq = 0;

function openPalette({ pick = null, tasks = null, placeholder = 'Search notes, tasks, library…' } = {}) {
  palettePick = pick;
  paletteTasks = tasks;
  paletteInput.value = '';
  paletteInput.placeholder = placeholder;
  if (!palette.open) { palette.showModal(); }
  paletteInput.focus();
  search();
}

function hit(iconName, title, sub, run, subNode) {
  return el('button', { type: 'button', class: 'hit', role: 'option', onclick: () => { palette.close(); run(); } },
    icon(iconName), el('span', { class: 'hit__text' }, el('span', {}, title), sub || subNode ? el('span', { class: 'hit__sub' }, subNode || sub) : null));
}
/** The server marks matches with \u0001 and \u0002; everything else is plain text. */
function marked(snippet) {
  const f = document.createDocumentFragment();
  snippet.split('\u0001').forEach((part, i) => {
    const [m, rest] = i ? part.split('\u0002') : [null, part];
    f.append(...(m ? [el('mark', {}, m)] : []), rest ?? '');
  });
  return f;
}
function show(groups) {
  paletteList.replaceChildren(...groups.filter(([, hits]) => hits.length).flatMap(([name, hits]) => [el('div', { class: 'palette__group' }, name), ...hits]));
  select(0);
}
function select(i) {
  const hits = $$('.hit', paletteList);
  hits.forEach((h, n) => { h.classList.toggle('is-active', n === i); h.setAttribute('aria-selected', n === i); });
  hits[i]?.scrollIntoView({ block: 'nearest' });
}

async function search() {
  const q = paletteInput.value.trim();
  const mine = ++paletteSeq;
  if (paletteTasks) {
    const { run, none } = paletteTasks;
    const r = await api('GET', `/api/search?tasks=true&q=${encodeURIComponent(q)}`).catch(() => ({}));
    if (mine !== paletteSeq || !paletteTasks) { return; }
    show([[q ? 'Tasks' : 'Today and next', (r.tasks || []).map((t) => hit('check', t.title, [t.context, t.due_label].filter(Boolean).join(' · '), () => run(t)))],
      ['Or', [hit('close', none, '', () => run(null))]]]);
    return;
  }
  const places = palettePick ? [] : $$('.side .nav a').map((a) => {
    const title = ($('.nav__name', a) || a).textContent.trim();
    return [title, a.getAttribute('href'), $('use', a).getAttribute('href').slice(3)];
  }).filter(([t]) => t.toLowerCase().includes(q.toLowerCase())).map(([t, href, i]) => hit(i, t, '', () => visit(href)));
  const commands = palettePick ? [] : q
    ? [hit('interests', `Ask the assistant: ${q}`, '', () => ask(q)), hit('plus', `New task: ${q}`, '', () => openTask({ ...taskDefaults(), title: q }))]
    : [hit('plus', 'New task', '', () => openTask(taskDefaults())), hit('edit', 'New note', '', () => openNote()), hit('timer', 'Focus timer', '', () => openTimer()), hit('sync', 'Sync now', '', sync)];
  if (!q) { show([['Go to', places], ['Do', commands]]); return; }
  const url = `/api/search?q=${encodeURIComponent(q)}${palettePick ? '' : '&all=true'}`;
  const r = await api('GET', url).catch(() => ({}));
  if (mine !== paletteSeq) { return; }
  const pick = palettePick;
  show([
    ['Notes', (r.results || []).map((n) => hit('wiki', n.title, n.folder, () => (pick ? pick(n.slug) : visit(`/wiki/${n.slug}`)), n.snippet ? marked(n.snippet) : null))],
    ['Go to', places],
    ['Tasks', (r.tasks || []).map((t) => hit('check', t.title, [t.context, t.due_label].filter(Boolean).join(' · '),
      () => openTask({ id: t.id })))],
    ['Library', (r.titles || []).map((t) => hit('library', t.title, t.year, () => visit(`/library/${t.id}`)))],
    ['Do', commands],
  ]);
}
paletteInput.addEventListener('input', search); // an answer takes a few ms: nothing to wait for
palette.addEventListener('keydown', (e) => {
  const hits = $$('.hit', paletteList);
  const i = hits.findIndex((h) => h.classList.contains('is-active'));
  if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
    e.preventDefault();
    if (hits.length) { select((i + (e.key === 'ArrowDown' ? 1 : -1) + hits.length) % hits.length); }
  } else if (e.key === 'Enter') {
    e.preventDefault();
    hits[i]?.click();
  }
});
on('click', '[data-palette]', () => openPalette());
on('click', '[data-pin-note]', (e, b) => openPalette({
  placeholder: 'Link a note to this project…',
  pick: (slug) => api('POST', `/api/projects/${b.dataset.pinNote}/notes`, { slug }).then(() => refresh()).catch(fail),
}));
on('click', '[data-unpin]', (e, b) => api('DELETE', `/api/projects/${b.dataset.project}/notes/${b.dataset.unpin}`).then(() => refresh()).catch(fail));

document.addEventListener('keydown', (e) => {
  const mod = e.metaKey || e.ctrlKey;
  if (mod && !e.shiftKey && !e.altKey && e.key === 'k') { e.preventDefault(); palette.open ? palette.close() : openPalette(); return; }
  if (mod && !e.shiftKey && !e.altKey && e.key === 'j') { e.preventDefault(); toggleAssistant(); return; }
  if (e.key === 'Escape' && !$('dialog[open]') && recording) { recording.cancel(); return; }
  if (e.key === 'Escape' && !$('dialog[open]') && assistantOpen()) { toggleAssistant(false); return; }
  if (mod || e.altKey || $('dialog[open]') || e.target.closest('input, textarea, select, [contenteditable]')) { return; }
  if (e.key === '/') { e.preventDefault(); openPalette(); }
  if (e.key === 'n') { e.preventDefault(); openTask(taskDefaults()); }
});

// ------------------------------------------------------------------ notes written here
const noteForm = $('[data-note-form]');
const noteDialog = $('#note-dialog');
async function openNote({ slug = '', title = '' } = {}) {
  const f = noteForm.elements;
  try {
    const n = slug ? await api('GET', `/api/notes/${slug}`) : { title, markdown: '', folder: '' };
    f.slug.value = slug;
    f.title.value = n.title;
    f.markdown.value = n.markdown.trim();
    f.folder.value = n.folder;
    $('[data-note-folder]').hidden = Boolean(slug);
    $('[data-note-delete]').hidden = !slug;
    noteDialog.showModal();
    (n.title ? f.markdown : f.title).focus();
  } catch (err) { fail(err); }
}
on('click', '[data-note-new]', (e, b) => openNote({ title: b.dataset.noteNew }));
on('click', '[data-note-edit]', (e, b) => openNote({ slug: b.dataset.noteEdit }));
noteForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  const { slug, ...note } = Object.fromEntries(new FormData(noteForm));
  try {
    const r = await (slug ? api('PUT', `/api/notes/${slug}`, note) : api('POST', '/api/notes', note));
    noteDialog.close();
    if (here === `/wiki/${r.slug}`) { refresh(); } else { visit(`/wiki/${r.slug}`); }
  } catch (err) { fail(err); }
});
on('click', '[data-note-delete]', async () => {
  const { slug, title } = noteForm.elements;
  if (!confirm(`Delete “${title.value}”? This cannot be undone.`)) { return; }
  try { await api('DELETE', `/api/notes/${slug.value}`); noteDialog.close(); visit('/wiki'); } catch (err) { fail(err); }
});

// ------------------------------------------------------------------ focus, sync
on('change', '[data-focus-select]', (e, s) => api('POST', '/api/settings/focus', { value: s.value }).then(() => refresh()).catch(fail));
on('click', '[data-set-focus]', (e, b) => api('POST', '/api/settings/focus', { value: b.dataset.setFocus }).then(() => refresh()).catch(fail));

let syncing = false;
async function sync() {
  if (syncing) { return; }
  syncing = true;
  $$('[data-sync]').forEach((b) => b.classList.add('is-busy'));
  try {
    const r = await api('POST', '/api/sync');
    if (r.errors?.length) { toast(r.errors.join(' · '), { kind: 'error' }); } else { toast('Synced'); }
    if (r.warnings?.length) { toast(`${r.warnings.length} warning(s), see the sync log`, { kind: 'warn' }); }
    await refresh({ background: true });
  } catch (err) { fail(err); } finally {
    syncing = false;
    $$('[data-sync]').forEach((b) => b.classList.remove('is-busy'));
  }
}
on('click', '[data-sync]', sync);

// ------------------------------------------------------------------ library
on('click', '[data-add-title]', (e, b) => {
  const f = $('[data-title-form]');
  f.reset();
  f.elements.kind.value = b.dataset.addTitle;
  f.closest('dialog').showModal();
  f.elements.title.focus();
});
on('submit', '[data-title-form]', async (e, f) => {
  e.preventDefault();
  const btn = $('.btn--primary', f);
  btn.disabled = true;
  try { const d = await api('POST', '/api/library', Object.fromEntries(new FormData(f))); visit(`/library/${d.id}`); } catch (err) { btn.disabled = false; fail(err); }
});
const patchItem = (inside, body) => api('PATCH', `/api/library/${inside.closest('[data-item]').dataset.item}`, body);
on('submit', '[data-score-form]', (e, f) => {
  e.preventDefault();
  const v = f.elements.score.value;
  patchItem(f, { user_score: v === '' ? null : Number(v) }).then(() => refresh()).catch(fail);
});
on('change', '[data-item-status]', (e, s) => patchItem(s, { status: s.value || null }).then(() => toast('Saved')).catch(fail));
on('submit', '[data-summary-form]', (e, f) => {
  e.preventDefault();
  patchItem(f, { summary: f.elements.summary.value }).then(() => refresh()).then(() => toast('Saved')).catch(fail);
});
on('submit', '[data-lookup-form]', async (e, f) => {
  e.preventDefault();
  const btn = $('.btn', f);
  btn.disabled = true;
  try { await patchItem(f, { lookup_override: f.elements.lookup.value || null }); refresh(); } catch (err) { btn.disabled = false; fail(err); }
});
on('click', '[data-item-delete]', (e, b) => {
  if (!confirm('Remove this title from the library?')) { return; }
  api('DELETE', `/api/library/${b.closest('[data-item]').dataset.item}`).then(() => visit('/library')).catch(fail);
});

// ------------------------------------------------------------------ assistant
const panel = $('#assistant');
const chat = $('[data-chat]');
const composer = $('[data-composer]');
const modelSelect = $('[data-model]');
const thinkBox = $('[data-think]');
let models = [];
let conversation = Number(store.get('chat')) || null;
let answering = null; // AbortController while an answer is being made
let chatLoaded = false;
let recording = null; // set by voice.js while you speak: { finish(send), cancel() }
let attached = []; // pictures for the next message, see files.js

const assistantOpen = () => document.body.classList.contains('assistant-open');
function toggleAssistant(open = !assistantOpen(), focus = true) {
  document.body.classList.toggle('assistant-open', open);
  panel.inert = !open;
  store.set('assistant', open ? '1' : null);
  if (!open) { recording?.cancel(); return; }
  loadModels();
  if (!chatLoaded) { chatLoaded = true; openChat(conversation); }
  if (focus) { composer.elements.message.focus({ preventScroll: true }); }
}
on('click', '[data-assistant]', () => toggleAssistant());

// Its width is the user's: drag the line on its left, or use the arrow keys on
// it. The stylesheet keeps it within what the window has room for.
const grip = $('[data-grip]');
const WIDTH = 420;
function setPanelWidth(px, save = true) {
  const width = px && Math.max(320, Math.round(px));
  document.documentElement.style.setProperty('--assistant-w', `${width || WIDTH}px`);
  grip.setAttribute('aria-valuenow', Math.round(panel.offsetWidth));
  if (save) { try { width ? localStorage.setItem('assistant-width', width) : localStorage.removeItem('assistant-width'); } catch { /* private mode */ } }
}
grip.addEventListener('pointerdown', (e) => {
  if (e.button) { return; }
  e.preventDefault();
  grip.focus({ preventScroll: true });
  grip.setPointerCapture(e.pointerId);
  document.body.classList.add('is-resizing');
  const from = panel.offsetWidth + e.clientX;
  const move = (m) => setPanelWidth(from - m.clientX, false);
  grip.addEventListener('pointermove', move);
  grip.addEventListener('lostpointercapture', () => {
    grip.removeEventListener('pointermove', move);
    document.body.classList.remove('is-resizing');
    setPanelWidth(panel.offsetWidth); // what it really became, not how far the pointer went
  }, { once: true });
});
grip.addEventListener('dblclick', () => setPanelWidth(null));
grip.addEventListener('keydown', (e) => {
  const by = { ArrowLeft: 32, ArrowRight: -32 }[e.key];
  if (by) { e.preventDefault(); setPanelWidth(panel.offsetWidth + by); }
  if (e.key === 'Home') { e.preventDefault(); setPanelWidth(null); }
});
try { setPanelWidth(Number(localStorage.getItem('assistant-width')) || null, false); } catch { /* private mode */ }

async function loadModels() {
  try {
    const r = await api('GET', '/api/assistant/models');
    models = r.models;
    const servers = Map.groupBy(models, (m) => m.server);
    modelSelect.replaceChildren(...[...servers].map(([server, list]) => el('optgroup', { label: server },
      ...list.map((m) => el('option', { value: m.id, selected: m.id === r.current },
        m.name.replace(/:latest$/, '') + (m.size_gb ? ` · ${m.size_gb} GB` : '') + (m.tools === false ? ' · chat only' : ''))))));
    if (!models.length) { modelSelect.append(el('option', {}, 'No local model running')); }
  } catch { modelSelect.replaceChildren(el('option', {}, 'Models unavailable')); }
  modelSelect.disabled = !models.length;
  showThink();
}
function showThink() { thinkBox.closest('.think').hidden = !models.find((m) => m.id === modelSelect.value)?.thinking; }
modelSelect.addEventListener('change', () => { showThink(); api('PUT', '/api/assistant/model', { id: modelSelect.value }).catch(fail); });
try { thinkBox.checked = localStorage.getItem('think') === '1'; } catch { /* private mode */ }
thinkBox.addEventListener('change', () => { try { localStorage.setItem('think', thinkBox.checked ? '1' : '0'); } catch { /* private mode */ } });

function welcome() {
  const ideas = ['What needs my attention today?', 'Plan my week around my appointments', 'What have I written about lately?'];
  return el('div', { class: 'welcome' },
    el('p', {}, 'Ask about your notes, tasks, calendar and library, or say what to change. It runs on this Mac.'),
    ...ideas.map((t) => el('button', { type: 'button', onclick: () => ask(t) }, t)));
}

function put(node, before) {
  const follow = chat.scrollHeight - chat.scrollTop - chat.clientHeight < 60;
  if (before?.isConnected) { before.before(node); } else if (!node.isConnected) { chat.append(node); }
  if (follow) { chat.scrollTop = chat.scrollHeight; }
  return node;
}
// The server renders answers with the wiki's Markdown renderer, which shows raw HTML as text.
function answerNode(html, node = el('div', { class: 'article__body' })) { node.innerHTML = html; return node; }

function stepNode(s) {
  const node = el('div', { class: `step${s.changed ? ' step--changed' : ''}${s.ok ? '' : ' step--failed'}${s.undone ? ' is-undone' : ''}` },
    icon(s.changed ? 'check' : s.ok ? 'search' : 'close'),
    s.href ? el('a', { class: 'step__label', href: s.href }, s.label) : el('span', { class: 'step__label' }, s.label));
  if (s.changed && !s.undone) {
    const undo = el('button', { type: 'button', class: 'link-btn', onclick: async () => {
      undo.disabled = true;
      try {
        await api('POST', `/api/assistant/undo/${s.id}`);
        node.classList.add('is-undone');
        undo.remove();
        refresh({ background: true });
      } catch (err) { undo.disabled = false; fail(err); }
    } }, 'Undo');
    node.append(undo);
  }
  return node;
}
function questionNode({ text, pictures = [] }) {
  const said = text && el('div', { class: 'msg--user' }, text);
  return pictures.length ? el('div', { class: 'asked' }, pictureRow(pictures), said || null) : said;
}
const itemNode = (i) => (i.t === 'user' ? questionNode(i) : i.t === 'html' ? answerNode(i.html) : stepNode(i));

async function openChat(id) {
  answering?.abort();
  conversation = null;
  let nodes = [welcome()];
  if (id) {
    try { nodes = (await api('GET', `/api/assistant/chats/${id}`)).items.map(itemNode); conversation = id; } catch { /* deleted meanwhile */ }
  }
  store.set('chat', conversation);
  chat.replaceChildren(...nodes);
  chat.scrollTop = chat.scrollHeight;
}
on('click', '[data-chat-new]', () => { openChat(null); composer.elements.message.focus(); });

const history_ = $('[data-chat-history]');
history_.addEventListener('toggle', async () => {
  if (!history_.open) { return; }
  const list = $('.menu__list', history_);
  const { chats = [] } = await api('GET', '/api/assistant/chats').catch(() => ({}));
  list.replaceChildren(...(chats.length ? chats.map((c) => {
    const row = el('div', { class: 'menu__item' },
      el('button', { type: 'button', onclick: () => { history_.open = false; openChat(c.id); } }, c.title),
      el('button', { type: 'button', class: 'ghost', 'aria-label': `Delete chat: ${c.title}`, onclick: async () => {
        try { await api('DELETE', `/api/assistant/chats/${c.id}`); row.remove(); if (c.id === conversation) { openChat(null); } } catch (err) { fail(err); }
      } }, icon('close')));
    return row;
  }) : [el('p', { class: 'empty' }, 'No chats yet')]));
});
document.addEventListener('click', (e) => { if (history_.open && !history_.contains(e.target)) { history_.open = false; } });

/** Open the panel and send a message from anywhere in the app. */
async function ask(text) {
  if (!chatLoaded) { chatLoaded = true; await openChat(null); }
  toggleAssistant(true);
  send(text);
}
on('submit', '[data-ask]', (e, f) => {
  e.preventDefault();
  const text = f.elements.message.value.trim();
  if (!text) { toggleAssistant(true); return; }
  f.reset();
  openChat(null).then(() => ask(text));
});

composer.addEventListener('submit', (e) => {
  e.preventDefault();
  if (recording) { recording.finish(true); return; }
  if (answering) { answering.abort(); return; }
  const text = composer.elements.message.value.trim();
  if ((!text && !attached.length) || cannotSee()) { return; }
  const pictures = attached;
  attached = [];
  showTray();
  composer.reset();
  showThink();
  send(text, pictures);
});
composer.elements.message.addEventListener('keydown', (e) => {
  if (e.key !== 'Enter' || e.shiftKey || e.isComposing) { return; }
  e.preventDefault();
  if (!answering) { composer.requestSubmit(); }
});

async function send(text, pictures = []) {
  if (answering) { return; }
  const mine = answering = new AbortController();
  const think = thinkBox.checked;
  composer.classList.add('is-answering');
  $('.welcome', chat)?.remove();
  put(itemNode({ t: 'user', text, pictures }));
  chat.scrollTop = chat.scrollHeight;
  const status = put(el('div', { class: 'status' }, 'Thinking…'));
  let answer = null;
  let thoughts = null;
  let changed = false;

  const handle = {
    start(e) {
      conversation = e.conversation;
      store.set('chat', conversation);
      if (e.loading) { status.textContent = `Loading ${e.model} into memory…`; }
    },
    think(e) {
      status.textContent = 'Thinking…';
      if (!thoughts) {
        thoughts = el('details', { class: 'reasoning' }, el('summary', {}, 'Reasoning'), el('div', {}));
        put(thoughts, status);
      }
      thoughts.lastChild.append(e.text);
    },
    html(e) {
      status.hidden = true;
      if (!answer) { answer = el('div'); answer.className = 'article__body'; }
      answerNode(e.html, answer);
      put(answer, answer.isConnected ? null : status);
    },
    tool(e) {
      answer = thoughts = null; // what follows is a new part
      put(stepNode(e), status);
      status.hidden = false;
      status.textContent = 'Working…';
      if (e.changed) { changed = true; refresh({ background: true }); }
    },
    done() {},
    error(e) { put(el('div', { class: 'step step--failed' }, icon('close'), el('span', { class: 'step__label' }, e.message)), status); },
  };

  try {
    // on their way since they were added, so mostly there by now
    const seen = await Promise.all(pictures.map((p) => p.sent));
    mine.signal.throwIfAborted();
    const r = await fetch('/api/assistant/chat', {
      method: 'POST', signal: mine.signal,
      headers: { 'Content-Type': 'application/json', 'X-Requested-With': 'fetch' },
      body: JSON.stringify({ conversation, message: text, pictures: seen.map((p) => p.id), think, page: `${pageTitle.replace(/ — AndreiOS$/, '')} (${here})` }),
    });
    if (!r.ok) { throw new Error((await r.json().catch(() => ({}))).error || `${r.status} ${r.statusText}`); }
    const reader = r.body.pipeThrough(new TextDecoderStream()).getReader();
    let rest = '';
    for (;;) {
      const { value, done } = await reader.read();
      if (done) { break; }
      const lines = (rest + value).split('\n');
      rest = lines.pop();
      for (const l of lines) { const e = JSON.parse(l); handle[e.t]?.(e); }
    }
  } catch (err) {
    if (err.name !== 'AbortError') { handle.error(err); }
  } finally {
    status.remove();
    if (answering === mine) { answering = null; composer.classList.remove('is-answering'); }
    if (changed) { refresh({ background: true }); }
    loadModels(); // it is in memory now
  }
}

if (store.get('assistant')) { toggleAssistant(true, false); }
