/* The focus timer. The server knows when it was started; this only shows the
 * time left, and asks again when that has run out. */
'use strict';

const timerPill = $('.timer-pill');
const timerPanel = $('#timer');
const PHASES = { focus: 'Focus', short: 'Short break', long: 'Long break' };
let timer = {};
let ticking = 0;
let asked = false; // the server has been told that time is up

function setTimer(t) {
  if (t.at < timer.at) { showTimer(); return; } // from a page fetched before the last change
  const was = timer;
  if (was.phase && was.task && was.task.id === card.id) { card.spent = spentNow(); }
  timer = { ...timer, ...t };
  asked = false;
  showTimer();
  if (was.running && was.phase !== t.phase && was.at + was.left <= t.at) { rang(was.phase); }
  // time has gone into the log, maybe from the widget or another window
  if (was.phase === 'focus' && was.task && (t.phase !== 'focus' || t.task?.id !== was.task.id)) { refresh({ background: true }); }
}
/** A phase has ended by itself. */
function rang(phase) {
  if (phase !== 'focus') { toast('The break is over', { action: 'Start', run: () => timerDo({ action: 'resume' }) }); return; }
  toast(`Done. Take ${Math.round(timer.length / 60000)} minutes off.`);
}
const timeLeft = () => (timer.running ? Math.max(0, timer.at + timer.left - Date.now()) : timer.left);
/** Seconds ever spent on the timer's task, this session included. */
function spentNow() {
  const since = timer.running && timer.phase === 'focus' ? Math.min(Date.now() - timer.at, timer.left) : 0;
  return Math.floor(((timer.spent || 0) + Math.max(0, since)) / 1000);
}
/** "40 s", "45 min", "3 h 20 min", as `focus::spent` on the server. */
function duration(s) {
  const m = Math.floor(s / 60);
  return s && !m ? `${s} s` : m < 60 ? `${m} min` : `${Math.floor(m / 60)} h${m % 60 ? ` ${m % 60} min` : ''}`;
}
/** "24:59"; rounded up, so it starts on 25:00 and ends when it shows 0:00. */
function clock(ms) { const s = Math.ceil(ms / 1000); return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`; }

function showTimer() {
  const { phase, running, task, settings, done = 0 } = timer;
  const waiting = phase && !running && timer.left === timer.length;
  timerPill.classList.toggle('is-on', Boolean(phase));
  document.body.dataset.phase = phase === 'focus' ? 'focus' : phase ? 'break' : '';
  $('[data-timer-task]').textContent = !phase ? '' : phase !== 'focus' ? 'Break' : waiting ? 'Ready?' : task?.title || '';
  $('[data-timer-phase]').textContent = !phase || waiting ? 'Ready to focus' : running ? PHASES[phase] : 'Paused';
  $('[data-timer-choose]').textContent = task?.title || 'Choose a task';
  $('[data-timer-choose]').classList.toggle('is-empty', !task);
  $('[data-timer-open]').hidden = !task;
  const rest = phase && phase !== 'focus';
  const [name, sign] = !phase || waiting ? ['Start', 'play'] : rest ? ['Skip the break', 'skip'] : running ? ['Pause', 'pause'] : ['Go on', 'play'];
  const main = $('[data-timer-main]');
  main.title = name;
  main.setAttribute('aria-label', name);
  $('use', main).setAttribute('href', `#i-${sign}`);
  $('[data-timer-stop]').hidden = !phase;
  // One dot per session. The current one is stretched and fills up; in a break
  // it is the last finished one, and it runs empty. (The widget does the same.)
  const every = settings?.every || 4;
  const full = rest && done && done % every === 0 ? every : done % every;
  const current = !phase ? -1 : rest ? full - 1 : full;
  $('[data-timer-dots]').replaceChildren(...Array.from({ length: every }, (_, i) => el('i', { class: i === current ? 'is-now' : i < full ? 'is-done' : '' })));
  markFocused();
  spentShown = null;
  tick();
}
/** The time spent on the timer's task, wherever it is on the page, on the open
 *  card and in the panel. The server counts what is in the log; the session that
 *  is going on is added here. */
let spentShown = null;
function showSpent() {
  const id = timer.phase && timer.task?.id;
  const time = id ? duration(spentNow()) : '';
  if (time === spentShown) { return; }
  spentShown = time;
  $('[data-timer-spent]').textContent = time && `${time} on this task`;
  $('[data-card-spent]').textContent = (id && id === card.id ? time : duration(card.spent)).replace(/^0 min$/, 'Nothing yet');
  if (!id || time === '0 min') { return; }
  $$(`.canvas [data-task-id="${id}"] [data-spent]`).forEach((n) => {
    const text = [time, n.dataset.spent].filter(Boolean).join(' · ');
    if (n.textContent !== text) { n.replaceChildren(icon('timer'), text); }
  });
}
/** The task being worked on, wherever it is on the page, and the open card's button. */
function markFocused() {
  const id = timer.phase === 'focus' && timer.running && timer.task?.id;
  const mark = (n, on) => { n.classList.toggle('is-focused', on); $('[data-focus-start] use', n)?.setAttribute('href', on ? '#i-pause' : '#i-play'); };
  $$('.is-focused').forEach((n) => { if (n.dataset.taskId !== String(id)) { mark(n, false); } });
  if (id) { $$(`.canvas [data-task-id="${id}"]`).forEach((n) => mark(n, true)); }
  const b = $('[data-focus-card]');
  const here_ = id && id === card.id;
  b.classList.toggle('btn--primary', Boolean(here_));
  $('span', b).textContent = here_ ? 'Pause' : 'Start';
  $('use', b).setAttribute('href', here_ ? '#i-pause' : '#i-play');
}
function tick() {
  clearTimeout(ticking);
  const ms = timeLeft();
  const text = clock(ms ?? 0);
  const part = timer.phase ? 1 - ms / timer.length : 0;
  timerPill.style.setProperty('--part', part.toFixed(4));
  timerPanel.style.setProperty('--part', part.toFixed(4));
  $$('[data-timer-left]').forEach((n) => { const v = n.closest('.timer-pill') && !timer.phase ? '' : text; if (n.textContent !== v) { n.textContent = v; } });
  showSpent();
  const prefix = timer.running ? `${text} ` : '';
  if (prefix !== titlePrefix) { setTitle(pageTitle, prefix); }
  if (!timer.running) { return; }
  if (ms <= 0) { timeUp(); return; }
  ticking = setTimeout(tick, (ms % 1000) + 15); // just after the next whole second
}
async function timeUp() {
  if (asked) { return; }
  asked = true;
  const was = timer.phase;
  try {
    const t = await api('GET', '/api/focus');
    if (t.running && t.phase === was && t.left <= 0) { throw new Error('not yet'); }
    setTimer(t);
  } catch { ticking = setTimeout(() => { asked = false; tick(); }, 1000); }
}
async function timerDo(body) {
  try {
    setTimer(await api('POST', '/api/focus', body));
    showWeek();
    return true;
  } catch (err) { fail(err); return false; }
}
async function loadTimer() { try { setTimer(await api('GET', '/api/focus')); showWeek(); } catch { /* the server is restarting */ } }

/** Follow the timer while this page can be seen, and tell the server whether it
 *  has the focus: when no page has, the timer floats above the other apps. */
let live = null;
let following = '';
function follow() {
  const now = document.hidden ? '' : String(document.hasFocus());
  if (now === following) { return; }
  following = now;
  live?.close();
  live = now ? new EventSource(`/api/focus/live?focused=${now}`) : null;
  if (live) { live.onmessage = (e) => setTimer(JSON.parse(e.data)); }
}
for (const e of ['focus', 'blur', 'pageshow']) { addEventListener(e, follow); }
addEventListener('pagehide', () => { live?.close(); following = ''; });
document.addEventListener('visibilitychange', follow);

/** From a card or a row: start on it, or pause when it is the one running. */
function focusOn(id) {
  const same = timer.phase === 'focus' && timer.task?.id === Number(id);
  return timerDo(same && timer.running ? { action: 'pause' } : same && timer.left < timer.length ? { action: 'resume' } : { action: 'start', task_id: Number(id) });
}
on('click', '[data-focus-start]', (e, b) => { focusOn(b.closest('[data-task-id]').dataset.taskId); });
on('click', '[data-focus-card]', () => focusOn(card.id));

on('click', '[data-timer-main]', () => {
  const { phase, running, task } = timer;
  if (!phase) { timerDo({ action: 'start', task_id: task?.id ?? null }); return; }
  timerDo(phase !== 'focus' ? { action: 'start', task_id: task?.id ?? null } : { action: running ? 'pause' : 'resume' });
});
on('click', '[data-timer-stop]', () => timerDo({ action: 'stop' }));
on('click', '[data-timer-open]', () => { timerPanel.hidePopover(); openTask({ id: timer.task.id }); });
on('click', '[data-timer-choose]', () => {
  timerPanel.hidePopover();
  const run = async (t) => {
    if (timer.phase) { await timerDo({ action: 'assign', task_id: t?.id ?? null }); } else { timer.task = t && { id: t.id, title: t.title }; showTimer(); }
    timerPanel.showPopover();
  };
  openPalette({ tasks: { run, none: 'No task' }, placeholder: 'What will you focus on?' });
});
function openTimer() { timerPanel.showPopover(); }
timerPanel.addEventListener('beforetoggle', (e) => { if (e.newState === 'open') { loadTimer(); } });

// ---- the last seven days
function showWeek() {
  const { week = [] } = timer;
  if (!week.length) { return; }
  const top = Math.max(...week.map((d) => d.seconds), 1);
  const today = week.at(-1);
  $('[data-timer-week]').replaceChildren(
    el('p', {}, el('b', {}, today.seconds ? duration(today.seconds) : 'Nothing yet'), ' today', today.finished ? `, ${today.finished} session${today.finished > 1 ? 's' : ''}` : ''),
    el('div', { class: 'week' }, ...week.map((d, i) => el('span', {
      class: `week__day${i === 6 ? ' is-today' : ''}`, tabindex: 0, role: 'img',
      'aria-label': `${new Date(`${d.day}T12:00`).toLocaleDateString('en', { weekday: 'long' })}: ${duration(d.seconds)}`,
      'data-value': d.seconds ? duration(d.seconds) : 'none',
    }, el('i', { style: `height:${d.seconds ? Math.max(6, d.seconds / top * 100) : 0}%` }), el('small', {}, new Date(`${d.day}T12:00`).toLocaleDateString('en', { weekday: 'narrow' }))))));
}

// ---- lengths
const timerSettings = $('[data-timer-settings]');
timerPanel.addEventListener('toggle', (e) => {
  if (e.newState !== 'open') { return; }
  const f = timerSettings.elements;
  for (const k of ['focus', 'short', 'long', 'every']) { f[k].value = timer.settings[k]; }
  for (const k of ['sound', 'widget']) { f[k].checked = timer.settings[k]; }
});
timerSettings.addEventListener('submit', (e) => e.preventDefault());
timerSettings.addEventListener('change', async () => {
  if (!timerSettings.reportValidity()) { return; }
  const f = timerSettings.elements;
  const s = Object.fromEntries(['focus', 'short', 'long', 'every'].map((k) => [k, Number(f[k].value)]));
  try { setTimer(await api('PUT', '/api/focus/settings', { ...s, sound: f.sound.checked, widget: f.widget.checked })); } catch (err) { fail(err); }
});

document.addEventListener('keydown', (e) => {
  if (e.key !== 'f' || e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey || $('dialog[open]') || e.target.closest('input, textarea, select, [data-card]')) { return; }
  e.preventDefault();
  timerPanel.togglePopover();
});
// every page brings the timer's state along: another window may have changed it
document.addEventListener('swapped', (e) => {
  const t = $('[data-timer]', e.detail)?.dataset.timer;
  if (t) { setTimer(JSON.parse(t)); }
});
setTimer(JSON.parse(timerPill.dataset.timer));
follow();
