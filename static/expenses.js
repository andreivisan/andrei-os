/* Expenses: uploading spreadsheets, and changes to categories and payments. */
'use strict';

const importForm = $('[data-import-form]');
const importBody = $('[data-import-body]');
const importGo = $('[data-import-go]');
let upload = null; // {name, data, mapping, replace} of the file being looked at

function base64(file) {
  return new Promise((done, failed) => {
    const r = new FileReader();
    r.onload = () => done(r.result.slice(r.result.indexOf(',') + 1));
    r.onerror = () => failed(new Error('The file could not be read'));
    r.readAsDataURL(file);
  });
}

async function takeFile(file) {
  if (!file) { return; }
  if (file.size > 20 * 1024 * 1024) { fail(new Error('This file is too big (20 MB at most)')); return; }
  try {
    upload = { name: file.name, data: await base64(file), mapping: {}, replace: null };
    await preview();
  } catch (err) { fail(err); }
}

/** Ask the server what it makes of the file, and show that before anything is saved. */
async function preview() {
  const p = await api('POST', '/api/expenses/preview', { ...upload, replace: false });
  upload.replace ??= p.newer;
  const fresh = p.count - p.known;
  $('#import-dialog-title').textContent = p.name;
  importGo.textContent = p.known ? 'Import' : `Import ${p.count}`;
  importGo.disabled = false;
  importBody.replaceChildren(
    el('p', {}, `${p.count} ${p.count === 1 ? 'payment' : 'payments'}, ${p.from} to ${p.to}.`,
      p.known ? ` ${fresh ? `${p.known} are already here and will not be added twice.` : 'All of them are already here.'}` : ''),
    ...p.skipped.map(([why, n]) => el('p', { class: 'is-overdue' }, `${n} ${n === 1 ? 'row' : 'rows'} ${why} left out.`)),
    sampleTable(p),
    el('div', {}, el('h3', { class: 'label' }, 'Categories', el('span', { class: 'count' }, p.category_count)),
      el('div', { class: 'chips' }, ...p.categories.map((c) => el('span', { class: 'chip' }, `${c.name} ${c.total}`)))),
    ...(p.earlier ? [replaceBox(p)] : []),
    settings(p),
  );
  const dialog = $('#import-dialog');
  if (!dialog.open) { dialog.showModal(); }
}
function sampleTable(p) {
  return el('div', { class: 'table-wrap' }, el('table', { class: 'sample' },
    el('thead', {}, el('tr', {}, ...['Date', 'Description', 'Category', 'Spent'].map((h) => el('th', {}, h)))),
    el('tbody', {}, ...p.sample.map((s) => el('tr', {}, el('td', {}, s.day), el('td', {}, s.description || '–'), el('td', {}, s.category || '–'), el('td', {}, `${s.amount} ${s.currency}`))))));
}
function replaceBox(p) {
  const { when, payments, shared } = p.earlier;
  return el('label', { class: 'option' }, el('input', { type: 'checkbox', checked: upload.replace, onchange: (e) => { upload.replace = e.target.checked; } }),
    el('span', {}, 'This is a newer version of the file from ', when,
      el('span', { class: 'meta' }, shared === payments ? `All ${payments} payments that came from it are in this one too.` : `${shared} of the ${payments} payments that came from it are in this one. The others will be removed.`)));
}
/** The columns as understood, to correct them. */
function settings(p) {
  const again = async (change) => {
    const before = upload.mapping;
    upload.mapping = { ...p.mapping, sheets: before.sheets, ...change };
    try { await preview(); } catch (err) { upload.mapping = before; fail(err); preview().catch(fail); }
  };
  const column = (key, label, optional) => el('label', { class: 'field' }, el('span', {}, label),
    el('select', { onchange: (e) => again({ [key]: e.target.value }) },
      ...(optional || !p.mapping[key] ? [el('option', { value: '' }, 'None')] : []),
      ...p.columns.map((c) => el('option', { value: c, selected: c === p.mapping[key] }, c))));
  const sheets = p.sheets.filter((s) => s.entries);
  const used = () => sheets.filter((s) => s.used).map((s) => s.name);
  return el('details', { class: 'fold', open: importBody.querySelector('details')?.open }, el('summary', { class: 'link-btn' }, 'Something looks wrong?'),
    el('div', { class: 'stack' },
      ...(p.is_list ? [el('div', { class: 'field-grid' }, column('date', 'Date'), column('amount', 'Amount'), column('category', 'Category', true),
        column('description', 'Description', true), column('income', 'Money received', true), column('currency', 'Currency', true))] : []),
      el('div', { class: 'field-grid' }, el('label', { class: 'field' }, el('span', {}, 'Currency when not given'),
        el('input', { value: p.mapping.unit || '', maxlength: 3, onchange: (e) => again({ unit: e.target.value }) }))),
      el('label', { class: 'option' }, el('input', { type: 'checkbox', checked: p.mapping.negative, onchange: (e) => again({ negative: e.target.checked }) }), 'Spending is written with a minus'),
      ...(sheets.length > 1 ? sheets.map((s) => el('label', { class: 'option' }, el('input', { type: 'checkbox', checked: s.used, onchange: (e) => {
        s.used = e.target.checked;
        if (!used().length) { s.used = e.target.checked = true; return; }
        upload.mapping.sheets = used();
        again({ sheets: used() });
      } }), `Sheet “${s.name}”, ${s.entries} payments`)) : [])));
}
importForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  importGo.disabled = true;
  try {
    const { saved, month } = await api('POST', '/api/expenses/import', { ...upload, replace: Boolean(upload.replace) });
    $('#import-dialog').close();
    const parts = [[saved.added, 'added'], [saved.changed, 'updated'], [saved.removed, 'removed']].filter(([n]) => n).map(([n, what]) => `${n} ${what}`);
    toast(parts.length ? `Payments: ${parts.join(', ')}` : 'Nothing new in this file');
    visit(`/expenses?month=${month}`);
  } catch (err) { importGo.disabled = false; fail(err); }
});
$('#import-dialog').addEventListener('close', () => { upload = null; importBody.replaceChildren(); });

on('click', '[data-expense-upload]', () => $('[data-expense-file]').click());
on('change', '[data-expense-file]', (e, i) => { takeFile(i.files[0]); i.value = ''; });
// drop a file anywhere on the page
const hasFile = (e) => $('[data-expenses]') && !overAssistant(e) && e.dataTransfer?.types.includes('Files');
document.addEventListener('dragover', (e) => { const here = Boolean(hasFile(e)); document.body.classList.toggle('is-dropping', here); if (here) { e.preventDefault(); } });
document.addEventListener('dragleave', (e) => { if (!e.relatedTarget) { document.body.classList.remove('is-dropping'); } });
document.addEventListener('drop', (e) => {
  document.body.classList.remove('is-dropping');
  if (hasFile(e)) { e.preventDefault(); takeFile(e.dataTransfer.files[0]); }
});

on('click', '[data-import-remove]', async (e, b) => {
  if (!confirm(`Remove “${b.dataset.name}” and its ${b.dataset.count} payments? You can upload it again.`)) { return; }
  try { await api('DELETE', `/api/expenses/imports/${b.dataset.importRemove}`); refresh(); } catch (err) { fail(err); }
});

// ------------------------------------------------------------------ one payment
const expenseForm = $('[data-expense-form]');
/** "1.234,50", "1,234.50" and "1234.5" alike: the last separator is the decimal one unless three digits follow. */
function number(v) {
  const t = v.trim().replace(/[\s'’]/g, '');
  const i = Math.max(t.lastIndexOf(','), t.lastIndexOf('.'));
  const plain = (x) => x.replace(/[.,]/g, '');
  return Number(i < 0 || t.length - i > 3 ? plain(t) : `${plain(t.slice(0, i))}.${t.slice(i + 1)}`);
}
on('click', '[data-expense-new]', () => {
  expenseForm.reset();
  expenseForm.elements.day.value = $('[data-expenses]').dataset.today;
  $('#expense-dialog').showModal();
  expenseForm.elements.amount.focus();
});
expenseForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  const v = Object.fromEntries(new FormData(expenseForm));
  const amount = number(v.amount);
  if (!amount) { fail(new Error('The amount is not a number')); return; }
  try {
    await api('POST', '/api/expenses', { ...v, amount });
    $('#expense-dialog').close();
    visit(`/expenses?month=${v.day.slice(0, 7)}`);
  } catch (err) { fail(err); }
});
on('click', '[data-expense-delete]', (e, b) => api('DELETE', `/api/expenses/${b.closest('[data-expense]').dataset.expense}`).then(() => refresh()).catch(fail));

on('click', '[data-recategorise]', (e, b) => {
  const { expense } = b.closest('[data-expense]').dataset;
  const select = el('select', { class: 'pay__cat', 'aria-label': 'Category' }, $('[data-category-options]').content.cloneNode(true), el('option', { value: 'new' }, 'New category…'));
  select.value = b.dataset.recategorise;
  const back = () => { if (select.isConnected) { select.replaceWith(b); } };
  select.addEventListener('blur', back);
  select.addEventListener('change', async () => {
    const category = select.value === 'new' ? prompt('Name of the new category')?.trim() : select.selectedOptions[0].textContent;
    if (!category) { back(); return; }
    const move = (like) => api('PATCH', `/api/expenses/${expense}`, { category, like });
    try {
      const { alike } = await move(false);
      await refresh();
      toast(`Now in ${category}`, alike ? { action: `Also move ${alike} like it`, run: () => move(true).then(() => refresh()).catch(fail) } : {});
    } catch (err) { back(); fail(err); }
  });
  b.replaceWith(select);
  select.focus();
  try { select.showPicker(); } catch { /* it is focused: Space opens it */ }
});

// ------------------------------------------------------------------ categories
const categoryForm = $('[data-category-form]');
on('click', '[data-category-edit]', (e, b) => {
  const f = categoryForm.elements;
  f.id.value = b.dataset.categoryEdit;
  f.name.value = b.dataset.name;
  f.kind.value = b.dataset.kind;
  f.budget.value = b.dataset.budget;
  $('#category-dialog').showModal();
  f.budget.focus();
});
categoryForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  const f = categoryForm.elements;
  const budget = f.budget.value.trim() ? number(f.budget.value) : null;
  if (Number.isNaN(budget)) { fail(new Error('The budget is not a number')); return; }
  try {
    await api('PATCH', `/api/expenses/categories/${f.id.value}`, { name: f.name.value, kind: f.kind.value, budget });
    $('#category-dialog').close();
    refresh();
  } catch (err) { fail(err); }
});

