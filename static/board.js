/* Tasks and project boards: the card editor, drag and drop, columns, sprints. */
'use strict';

// ------------------------------------------------------------------ card editor
const taskForm = $('[data-task-form]');
const taskDialog = $('#task-dialog');
const card = { id: null, board: null, changed: false, pending: new Map(), timer: 0, saving: Promise.resolve() };
const STATUS = [['todo', 'To do'], ['doing', 'Doing'], ['done', 'Done']];

/** With an id: edit that task, every change saves itself. Without: a new one. */
async function openTask({ id = null, ...d } = {}) {
  Object.assign(card, { id: id && Number(id), board: null, changed: false });
  card.pending.clear();
  dropStaged();
  try {
    if (id) { fillCard(await peek(id)); peeked.id = null; } else { fillCard({ task: { title: d.title || '', notes: '', status: 'todo', project_id: d.project, area: d.area } }); }
  } catch (err) { fail(err); return; }
  if (d.column) { taskForm.elements.place.replaceChildren(el('option', { value: `column:${d.column.id}` }, d.column.name)); }
  if (d.files) { takeFiles(d.files); }
  if (!taskDialog.open) { taskDialog.showModal(); }
  taskForm.scrollTop = 0;
  if (!id) { taskForm.elements.title.focus(); } else { document.activeElement.blur(); }
}

async function loadCard() { fillCard(await api('GET', `/api/tasks/${card.id}`)); }

function fillCard({ task: t, board = null, column, checklist = [], log = [], files = [], archived = false, created = '', focused = '' }) {
  const f = taskForm.elements;
  card.board = board;
  card.archived = archived;
  card.labels = new Set((t.labels || []).map((l) => l.id));
  f.title.value = t.title;
  f.notes.value = t.notes || '';
  f.place.replaceChildren(...(board ? board.columns.map((c) => el('option', { value: `column:${c.id}` }, c.name)) : STATUS.map(([k, l]) => el('option', { value: `status:${k}` }, l))));
  f.place.value = board ? `column:${column}` : `status:${t.status}`;
  $('[data-place-label]').textContent = board ? 'Column' : 'Status';
  f.target.value = t.project_id ? `project:${t.project_id}` : t.area ? `area:${t.area}` : '';
  f.due_date.value = t.due_date || '';
  f.due_time.value = t.due_time || '';
  f.points.value = t.points ?? '';
  f.blocked.value = t.blocked || '';
  f.pomodoros.value = t.pomodoros ?? '';
  $('[data-card-sessions]').textContent = t.focused || 0;
  $('[data-card-focused]').textContent = focused || '';
  card.files = files;
  showFiles();
  showTimer(); // its button on this card
  const sprints = board?.sprints || [];
  f.sprint.replaceChildren(el('option', { value: '' }, 'None'), ...sprints.map((s) => el('option', { value: s.id }, s.name)));
  if (t.sprint_id && !sprints.some((s) => s.id === t.sprint_id)) { f.sprint.append(el('option', { value: t.sprint_id }, 'A finished one')); }
  f.sprint.value = t.sprint_id || '';
  const from = t.source_label || 'AndreiOS';
  const more = from.startsWith('Reminders') ? '. Finishing it here also completes it there.' : ', from a checklist.';
  const source = $('[data-task-source]');
  source.hidden = from === 'AndreiOS';
  source.textContent = `From ${from}${t.list ? ` · ${t.list}` : ''}${more}`;
  $('[data-task-created]').textContent = created ? `Added ${created}` : '';
  $('[data-task-submit]').textContent = card.id ? 'Done' : 'Add';
  $('[data-task-archive]').textContent = archived ? 'Restore' : 'Archive';
  $$('[data-existing]', taskForm).forEach((n) => { n.hidden = !card.id; });
  $$('[data-new-only]', taskForm).forEach((n) => { n.hidden = Boolean(card.id); });
  $$('[data-on-board]', taskForm).forEach((n) => { n.hidden = !board; });
  $('[data-checklist]').replaceChildren(...checklist.map(checkRow));
  countChecks();
  $('[data-activity]').replaceChildren(...log.map(logRow));
  showLabels();
}

/** Send a change of the open card. They go out one after another. */
function saveCard(patch) {
  const { id } = card;
  card.changed = true;
  card.saving = card.saving.then(() => api('PATCH', `/api/tasks/${id}`, patch));
  const done = card.saving;
  card.saving = done.catch(fail);
  return done;
}
/** Text is saved shortly after the last key, and always when the editor closes. */
function saveText() {
  clearTimeout(card.timer);
  const patch = Object.fromEntries(card.pending);
  card.pending.clear();
  if (patch.title !== undefined && !patch.title.trim()) { delete patch.title; }
  if (Object.keys(patch).length) { saveCard(patch).catch(() => {}); }
}
const decimal = (v) => (v.trim() === '' ? null : Number(v.trim().replace(',', '.')));

function targetPatch(value) {
  const [kind, id] = value.split(':');
  return kind === 'project' ? { project_id: Number(id) } : kind === 'area' ? { area: id } : { project_id: null, area: null };
}
function placePatch(value) {
  const [kind, id] = value.split(':');
  return kind === 'column' ? { column_id: Number(id) } : { status: id };
}
taskForm.addEventListener('input', (e) => {
  if (!card.id || !['title', 'notes'].includes(e.target.name)) { return; }
  card.pending.set(e.target.name, e.target.value);
  clearTimeout(card.timer);
  card.timer = setTimeout(saveText, 700);
});
taskForm.addEventListener('change', async (e) => {
  const { name, value } = e.target;
  if (!card.id || !name) { return; }
  if (name === 'title' || name === 'notes') { saveText(); return; }
  const patch = {
    place: () => placePatch(value), target: () => targetPatch(value), points: () => ({ points: decimal(value) }),
    sprint: () => ({ sprint_id: Number(value) || null }), blocked: () => ({ blocked: value.trim() || null }),
    pomodoros: () => ({ pomodoros: decimal(value) }),
    due_date: () => ({ due_date: value || null }), due_time: () => ({ due_time: value || null }),
  }[name]?.();
  if (!patch) { return; }
  try {
    await saveCard(patch);
    if (name === 'target' || name === 'place') { saveText(); await card.saving; await loadCard(); } // another board, or a line in the log
  } catch { loadCard().catch(fail); } // show what is saved
});
taskForm.elements.title.addEventListener('keydown', (e) => {
  if (e.key === 'Enter' && !e.isComposing) { e.preventDefault(); taskForm.requestSubmit(); }
});
taskForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  if (card.id) { taskDialog.close(); return; }
  const f = taskForm.elements;
  const body = {
    title: f.title.value, notes: f.notes.value, due_date: f.due_date.value || null, due_time: f.due_time.value || null,
    ...targetPatch(f.target.value), ...placePatch(f.place.value),
  };
  try {
    const { id } = await api('POST', '/api/tasks', body);
    const files = card.files.map((s) => s.file);
    taskDialog.close();
    if (files.length) { await uploadAll(id, files); }
    refresh();
  } catch (err) { fail(err); }
});
taskDialog.addEventListener('close', async () => {
  if (!card.id) { dropStaged(); return; }
  // a field that still has the cursor has not reported its change yet
  const { blocked, points, pomodoros } = taskForm.elements;
  if ([blocked, points, pomodoros].includes(document.activeElement)) { document.activeElement.blur(); }
  saveText();
  await card.saving;
  if (card.changed) { card.changed = false; refresh(); }
});

// ---- checklist
function countChecks() {
  const all = $$('[data-checklist] input[type=checkbox]');
  $('[data-check-count]').textContent = all.length ? `${all.filter((c) => c.checked).length} of ${all.length}` : '';
}
const changed = (p) => p.then((r) => { card.changed = true; return r; }).catch(fail);
function checkRow(c) {
  const row = el('div', { class: 'check' },
    el('input', { type: 'checkbox', checked: c.done, 'aria-label': `Done: ${c.text}`, onchange: (e) => { countChecks(); changed(api('PATCH', `/api/checklist/${c.id}`, { done: e.target.checked })); } }),
    el('input', { value: c.text, 'aria-label': 'Item', autocomplete: 'off', onchange: (e) => { if (e.target.value.trim()) { changed(api('PATCH', `/api/checklist/${c.id}`, { text: e.target.value })); } } }),
    el('button', { type: 'button', class: 'ghost', 'aria-label': `Remove ${c.text}`, onclick: () => changed(api('DELETE', `/api/checklist/${c.id}`)).then(() => { row.remove(); countChecks(); }) }, icon('close')));
  return row;
}
/** An input whose Enter adds something and stays ready for the next. */
function onEnter(sel, run) {
  $(sel).addEventListener('keydown', async (e) => {
    if (e.key !== 'Enter' || e.isComposing) { return; }
    e.preventDefault();
    const text = e.target.value.trim();
    if (!text) { return; }
    e.target.value = '';
    try { await run(text); card.changed = true; } catch (err) { e.target.value = text; fail(err); }
  });
}
onEnter('[data-check-add]', async (text) => {
  const { id } = await api('POST', `/api/tasks/${card.id}/checklist`, { text });
  $('[data-checklist]').append(checkRow({ id, text, done: false }));
  countChecks();
});

// ---- comments and history
function logRow(l) {
  const row = el('div', { class: `log log--${l.kind}` }, el('span', { class: 'log__text' }, l.kind === 'moved' ? `Moved: ${l.body}` : l.body), el('span', { class: 'meta' }, l.at));
  if (l.kind === 'comment') {
    row.append(el('button', { type: 'button', class: 'ghost', 'aria-label': 'Delete comment', onclick: () => changed(api('DELETE', `/api/comments/${l.id}`)).then(() => row.remove()) }, icon('close')));
  }
  return row;
}
onEnter('[data-comment-add]', async (text) => {
  const { id } = await api('POST', `/api/tasks/${card.id}/comments`, { text });
  $('[data-activity]').prepend(logRow({ id, kind: 'comment', body: text, at: 'now' }));
});

// ---- labels
function showLabels() {
  $('[data-card-labels]').replaceChildren(...(card.board?.labels || []).map((l) => el('button', {
    type: 'button', class: `lab-toggle c-${l.color}`, 'aria-pressed': String(card.labels.has(l.id)),
    onclick: () => {
      if (!card.labels.delete(l.id)) { card.labels.add(l.id); }
      showLabels();
      if (card.id) { saveCard({ labels: [...card.labels] }).catch(() => {}); }
    },
  }, l.name)));
  $('[data-labels-edit]').hidden = !card.board?.labels.length;
}
async function reloadLabels() { card.board.labels = (await api('GET', `/api/tasks/${card.id}`)).board.labels; showLabels(); }
onEnter('[data-label-add]', async (name) => {
  const { id } = await api('POST', `/api/projects/${card.board.id}/labels`, { name });
  card.labels.add(id);
  await saveCard({ labels: [...card.labels] });
  await reloadLabels();
});
on('click', '[data-labels-edit]', () => {
  $('[data-label-list]').replaceChildren(...card.board.labels.map((l) => {
    const send = (body) => changed(api('PATCH', `/api/labels/${l.id}`, Object.assign(l, body)).then(reloadLabels));
    const row = el('div', { class: 'label-row' },
      el('input', { value: l.name, 'aria-label': 'Name', onchange: (e) => { if (e.target.value.trim()) { send({ name: e.target.value.trim() }); } } }),
      el('span', { class: 'swatches', role: 'group', 'aria-label': 'Colour' }, ...[1, 2, 3, 4, 5, 6, 7].map((c) => el('button', {
        type: 'button', class: `swatch c-${c}`, 'aria-label': `Colour ${c}`, 'aria-pressed': String(c === l.color),
        onclick: (e) => { $$('.swatch', row).forEach((s) => s.setAttribute('aria-pressed', String(s === e.target))); send({ color: c }); },
      }))),
      el('button', { type: 'button', class: 'ghost', 'aria-label': `Delete ${l.name}`, onclick: () => {
        if (!confirm(`Delete the label “${l.name}” from every card?`)) { return; }
        changed(api('DELETE', `/api/labels/${l.id}`).then(() => { card.labels.delete(l.id); row.remove(); return reloadLabels(); }));
      } }, icon('close')));
    return row;
  }));
  $('#labels-dialog').showModal();
});

// ---- copy, archive, delete
const archive = (id, archived) => api('PATCH', `/api/tasks/${id}`, { archived });
on('click', '[data-task-copy]', async () => {
  saveText();
  await card.saving;
  try {
    const { id } = await api('POST', `/api/tasks/${card.id}/copy`);
    card.changed = true;
    taskDialog.close();
    toast('Copied', { action: 'Open', run: () => openTask({ id }) });
  } catch (err) { fail(err); }
});
on('click', '[data-task-archive]', async () => {
  const { id, archived } = card;
  try {
    await archive(id, !archived);
    card.changed = true;
    taskDialog.close();
    if (!archived) { toast('Archived', { action: 'Undo', run: () => archive(id, false).then(() => refresh()).catch(fail) }); }
  } catch (err) { fail(err); }
});
on('click', '[data-task-unarchive]', (e, b) => archive(b.closest('[data-task-id]').dataset.taskId, false).then(() => refresh()).catch(fail));
on('click', '[data-task-delete]', async () => {
  const { id } = card;
  const title = taskForm.elements.title.value;
  try {
    await api('DELETE', `/api/tasks/${id}`);
    card.pending.clear();
    card.changed = true;
    taskDialog.close();
    toast(`Deleted: ${title}`, { action: 'Undo', run: () => api('POST', `/api/tasks/${id}/restore`).then(() => refresh()).catch(fail) });
  } catch (err) { fail(err); }
});

on('click', '[data-task-open]', (e, b) => openTask({ id: b.closest('[data-task-id]').dataset.taskId }));
on('click', '.task-card', (e, c) => { if (!e.target.closest('button, a')) { openTask({ id: c.dataset.taskId }); } });

// ------------------------------------------------------------------ drag and drop
// Anything with [data-card] can be dropped on a [data-drop] surface. That says
// which field it sets (column_id or sprint_id) and to what.
function startDrag(e, node, box = node) {
  dragging = { node: box, card: node === box, parent: box.parentNode, next: box.nextElementSibling, dropped: false };
  e.dataTransfer.effectAllowed = 'move';
  e.dataTransfer.setData('text/plain', box.dataset.title || box.dataset.name || '');
  if (node !== box) { const r = box.getBoundingClientRect(); e.dataTransfer.setDragImage(box, e.clientX - r.left, e.clientY - r.top); }
  requestAnimationFrame(() => box.classList.add('is-dragging')); // after the drag image is taken
}
on('dragstart', '[data-card]', (e, c) => startDrag(e, c));
on('dragstart', '[data-column-head]', (e, h) => startDrag(e, h, h.closest('[data-column]')));
document.addEventListener('dragend', () => {
  if (!dragging) { return; }
  const { node, parent, next, dropped } = dragging;
  node.classList.remove('is-dragging');
  $$('.is-over').forEach((z) => z.classList.remove('is-over'));
  if (!dropped) { parent.insertBefore(node, next?.parentNode === parent ? next : null); } // let go outside, or Escape
  dragging = null;
});

/** Put the dragged thing before the first neighbour whose middle is past the pointer. */
function placeIn(zone, siblings, past) {
  const { node } = dragging;
  const next = siblings.filter((s) => s !== node && s.offsetParent).find(past) || null;
  const end = next || $(':scope > .add-column', zone);
  if (node.parentNode !== zone || node.nextElementSibling !== end) { zone.insertBefore(node, end); }
}
/** Scroll what the pointer is near the edge of; dragover repeats while it rests. */
function edgeScroll(box, at, from, to, axis) {
  const speed = at < from + 48 ? -14 : at > to - 48 ? 14 : 0;
  if (box && speed) { box[axis] += speed; }
}
document.addEventListener('dragover', (e) => {
  if (!dragging) { return; }
  const board = e.target.closest?.('[data-board]');
  if (board) { const r = board.getBoundingClientRect(); edgeScroll(board, e.clientX, r.left, r.right, 'scrollLeft'); }
  if (!dragging.card) {
    if (!board) { return; }
    e.preventDefault();
    placeIn(board, $$('[data-column]', board), (c) => { const r = c.getBoundingClientRect(); return e.clientX < r.left + r.width / 2; });
    return;
  }
  const surface = e.target.closest?.('[data-drop]');
  if (!surface) { return; }
  e.preventDefault();
  const zone = $('[data-dropzone]', surface);
  $$('.is-over').forEach((z) => z !== zone && z.classList.remove('is-over'));
  zone.classList.add('is-over');
  const box = board ? zone : $('.canvas');
  const r = box.getBoundingClientRect();
  edgeScroll(box, e.clientY, r.top, r.bottom, 'scrollTop');
  placeIn(zone, $$('[data-card]', zone), (c) => { const b = c.getBoundingClientRect(); return e.clientY < b.top + b.height / 2; });
});
document.addEventListener('drop', (e) => {
  if (!dragging || !e.target.closest?.('[data-drop], [data-board]')) { return; }
  e.preventDefault();
  const { node, card: isCard } = dragging;
  dragging.dropped = true;
  if (isCard) { saveCardPlace(node); } else { saveColumnPlace(node); }
});

const idOf = (n) => (n?.matches?.('[data-card]') ? Number(n.dataset.taskId) : undefined);
async function saveCardPlace(node) {
  const surface = node.closest('[data-drop]');
  const body = { [surface.dataset.drop]: Number(surface.dataset.value) || null, after: idOf(node.previousElementSibling), before: idOf(node.nextElementSibling) };
  $$('[data-column]').forEach((c) => {
    const n = $$('[data-card]', c).length + Number(c.dataset.older);
    $('[data-count]', c).textContent = c.dataset.limit ? `${n} / ${c.dataset.limit}` : n;
  });
  try { await api('PATCH', `/api/tasks/${node.dataset.taskId}`, body); } catch (err) { fail(err); }
  await refresh();
}
async function saveColumnPlace(node) {
  const index = $$('[data-column]').indexOf(node);
  try { await api('PATCH', `/api/columns/${node.dataset.column}`, { index }); } catch (err) { fail(err); }
  await refresh();
}

// Without a mouse: arrows walk between cards, with Shift they carry the card.
document.addEventListener('keydown', (e) => {
  const at = e.target;
  if (!at.matches?.('[data-card]') || e.metaKey || e.ctrlKey || e.altKey) { return; }
  if (e.key === 'Enter') { e.preventDefault(); openTask({ id: at.dataset.taskId }); return; }
  if (e.key === 'f') { e.preventDefault(); focusOn(at.dataset.taskId); return; }
  const step = { ArrowUp: [0, -1], ArrowDown: [0, 1], ArrowLeft: [-1, 0], ArrowRight: [1, 0] }[e.key];
  if (!step) { return; }
  e.preventDefault();
  const zones = $$('[data-dropzone]');
  const zone = at.closest('[data-dropzone]');
  const cards = (z) => $$('[data-card]', z).filter((c) => c.offsetParent);
  const i = cards(zone).indexOf(at);
  // in the backlog, sections are above each other: down from the last goes on in the next
  const vertical = !at.closest('[data-board]');
  const leaves = step[1] && (step[1] < 0 ? i === 0 : i === cards(zone).length - 1);
  const over = step[0] || (vertical && leaves ? step[1] : 0);
  const to = zones[zones.indexOf(zone) + over];
  if (!to) { return; }
  if (!e.shiftKey) {
    const list = cards(to);
    const next = over ? list[vertical && step[1] < 0 ? list.length - 1 : Math.min(i, list.length - 1)] : list[i + step[1]];
    next?.focus();
    return;
  }
  if (over) {
    const list = cards(to);
    to.insertBefore(at, vertical ? (step[1] < 0 ? null : list[0] || null) : list[i] || null);
  } else {
    const other = cards(zone)[i + step[1]];
    if (!other) { return; }
    if (step[1] < 0) { other.before(at); } else { other.after(at); }
  }
  at.focus();
  at.scrollIntoView({ block: 'nearest', inline: 'nearest' });
  saveCardPlace(at);
});

// ------------------------------------------------------------------ filter the board
// Kept here and applied again after every refresh.
const filter = { project: null, text: '', labels: new Set() };
function filterCards() {
  const input = $('[data-card-filter]');
  if (!input) { return; }
  const project = $('[data-project]').dataset.project;
  if (filter.project !== project) { Object.assign(filter, { project, text: '', labels: new Set() }); }
  if (input.value !== filter.text) { input.value = filter.text; }
  $$('[data-label-filter]').forEach((b) => b.setAttribute('aria-pressed', String(filter.labels.has(b.dataset.labelFilter))));
  const words = filter.text.toLowerCase().split(/\s+/).filter(Boolean);
  const older = $('[data-older-link]');
  if (older && (words.length || filter.labels.size)) { visit(older.getAttribute('href'), { replace: true }); return; } // look through all of them
  $$('[data-board] [data-card]').forEach((c) => {
    const text = `${c.dataset.title} ${c.dataset.notes}`.toLowerCase();
    const labels = c.dataset.labels.split(' ');
    c.hidden = !words.every((w) => text.includes(w)) || (filter.labels.size > 0 && !labels.some((l) => filter.labels.has(l)));
  });
}
on('input', '[data-card-filter]', (e, i) => { filter.text = i.value; filterCards(); });
on('click', '[data-label-filter]', (e, b) => {
  const id = b.dataset.labelFilter;
  if (!filter.labels.delete(id)) { filter.labels.add(id); }
  filterCards();
});
document.addEventListener('swapped', filterCards);

// ------------------------------------------------------------------ columns
on('submit', '[data-add-column]', async (e, f) => {
  e.preventDefault();
  const name = f.elements.name.value.trim();
  if (!name) { return; }
  try { await api('POST', `/api/projects/${f.dataset.addColumn}/columns`, { name }); refresh({ clearField: true }); } catch (err) { fail(err); }
});
const columnForm = $('[data-column-form]');
const closeAndRefresh = (dialog) => { $(dialog).close(); return refresh(); };
on('click', '[data-column-edit]', (e, b) => {
  const c = b.closest('[data-column]').dataset;
  const f = columnForm.elements;
  f.id.value = c.column;
  f.name.value = c.name;
  f.status.value = c.status;
  f.limit.value = c.limit;
  $('#column-dialog').showModal();
});
columnForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  const f = columnForm.elements;
  try {
    await api('PATCH', `/api/columns/${f.id.value}`, { name: f.name.value, status: f.status.value, wip_limit: Number(f.limit.value) || null });
    closeAndRefresh('#column-dialog');
  } catch (err) { fail(err); }
});
on('click', '[data-column-move]', async (e, b) => {
  const id = columnForm.elements.id.value;
  const index = $$('[data-column]').findIndex((c) => c.dataset.column === id) + Number(b.dataset.columnMove);
  if (index < 0) { return; }
  try { await api('PATCH', `/api/columns/${id}`, { index }); refresh(); } catch (err) { fail(err); }
});
on('click', '[data-column-archive]', async () => {
  try {
    const { ids } = await api('POST', `/api/columns/${columnForm.elements.id.value}/archive`);
    closeAndRefresh('#column-dialog');
    if (ids.length) { toast(`Archived ${ids.length} card${ids.length > 1 ? 's' : ''}`, { action: 'Undo', run: () => Promise.all(ids.map((id) => archive(id, false))).then(() => refresh()).catch(fail) }); }
  } catch (err) { fail(err); }
});
on('click', '[data-column-delete]', async () => {
  try { await api('DELETE', `/api/columns/${columnForm.elements.id.value}`); closeAndRefresh('#column-dialog'); } catch (err) { fail(err); }
});

// ------------------------------------------------------------------ sprints
const sprintForm = $('[data-sprint-form]');
const isoDay = (d) => d.toLocaleDateString('sv'); // sv: YYYY-MM-DD
function openSprint(s) {
  const f = sprintForm.elements;
  for (const k of ['id', 'name', 'goal', 'starts_on', 'ends_on']) { f[k].value = s[k] || ''; }
  $('[data-sprint-delete]').hidden = !s.id;
  $('#sprint-dialog').showModal();
  f.name.select();
}
on('click', '[data-sprint-new]', (e, b) => {
  // two weeks, right after the last one planned
  const last = $$('[data-sprint]').map((s) => s.dataset.to).sort().at(-1);
  const start = new Date();
  if (last && last >= isoDay(start)) { start.setTime(new Date(`${last}T12:00`).getTime() + 864e5); }
  const end = new Date(start.getTime() + 13 * 864e5);
  openSprint({ name: `Sprint ${b.dataset.sprintNew}`, starts_on: isoDay(start), ends_on: isoDay(end) });
});
on('click', '[data-sprint-edit]', (e, b) => {
  const { sprint, name, goal, from, to } = b.closest('[data-sprint]').dataset;
  openSprint({ id: sprint, name, goal, starts_on: from, ends_on: to });
});
sprintForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  const { id, ...body } = Object.fromEntries(new FormData(sprintForm));
  try {
    await (id ? api('PATCH', `/api/sprints/${id}`, body) : api('POST', `/api/projects/${$('[data-project]').dataset.project}/sprints`, body));
    closeAndRefresh('#sprint-dialog');
  } catch (err) { fail(err); }
});
on('click', '[data-sprint-delete]', async () => {
  if (!confirm('Delete this sprint? Its cards go back to the backlog.')) { return; }
  try { await api('DELETE', `/api/sprints/${sprintForm.elements.id.value}`); closeAndRefresh('#sprint-dialog'); } catch (err) { fail(err); }
});
const finishForm = $('[data-finish-form]');
on('click', '[data-sprint-close]', (e, b) => {
  const { sprint, name, left } = b.closest('[data-sprint]').dataset;
  const f = finishForm.elements;
  f.id.value = sprint;
  $('#finish-dialog-title').textContent = `Finish ${name}`;
  $('[data-finish-left]').textContent = left === '1' ? 'Move the unfinished card to' : `Move the ${left} unfinished cards to`;
  f.next.closest('.field').hidden = left === '0';
  const others = $$('[data-sprint]').filter((s) => s.dataset.sprint !== sprint);
  f.next.replaceChildren(...others.map((s) => el('option', { value: s.dataset.sprint }, s.dataset.name)), el('option', { value: '' }, 'Backlog'));
  $('#finish-dialog').showModal();
});
finishForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  const f = finishForm.elements;
  try { await api('POST', `/api/sprints/${f.id.value}/close`, { next: Number(f.next.value) || null }); closeAndRefresh('#finish-dialog'); } catch (err) { fail(err); }
});
on('change', '[data-points]', async (e, i) => {
  try { await api('PATCH', `/api/tasks/${i.closest('[data-task-id]').dataset.taskId}`, { points: decimal(i.value) }); } catch (err) { fail(err); }
  refresh();
});

filterCards();
