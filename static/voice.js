/* Speaking to the assistant. The browser records and turns that into plain
 * samples; Whisper, inside the server, writes it down. From there it is a
 * message like any other. Shares app.js's scope. */
'use strict';

const VOICE_RATE = 16000; // what Whisper hears
const VOICE_LONGEST = 5 * 60; // seconds; the server takes a little more
const micButton = $('[data-voice]', composer);
const voiceBars = $('[data-voice-bars]');
const voiceTime = $('[data-voice-time]');
const voiceBox = composer.elements.message;
const boxHint = voiceBox.placeholder;

if (!navigator.mediaDevices?.getUserMedia || !window.MediaRecorder) { document.body.classList.add('no-voice'); }

function voiceStage(stage, hint = boxHint) {
  if (stage) { composer.dataset.stage = stage; } else { delete composer.dataset.stage; }
  voiceBox.placeholder = hint;
  const label = stage ? 'Stop, and check the text before sending' : 'Speak';
  micButton.ariaLabel = label;
  micButton.title = stage ? label : `${label} (V)`;
}

/** Bars for the last seconds, the newest on the right. */
function drawBars(bars) {
  const { clientWidth: w, clientHeight: h } = voiceBars;
  const dpr = window.devicePixelRatio || 1;
  if (voiceBars.width !== Math.round(w * dpr)) { voiceBars.width = Math.round(w * dpr); voiceBars.height = Math.round(h * dpr); }
  const g = voiceBars.getContext('2d');
  g.setTransform(dpr, 0, 0, dpr, 0, 0);
  g.clearRect(0, 0, w, h);
  g.fillStyle = getComputedStyle(voiceBars).color;
  for (let x = w - 2.5, i = bars.length - 1; x >= 0; x -= 5, i--) {
    const level = i < 0 ? 0 : Math.min(1, (bars[i] * 7) ** 0.6);
    const tall = Math.max(2.5, level * h);
    g.globalAlpha = i < 0 ? 0.3 : 1;
    g.beginPath();
    g.roundRect(x, (h - tall) / 2, 2.5, tall, 1.25);
    g.fill();
  }
}

const micTrouble = (err) => new Error({
  NotAllowedError: 'The browser may not use the microphone. Allow it with the icon beside the address, and for the browser itself in System Settings → Privacy & Security → Microphone.',
  NotFoundError: 'No microphone found.',
  NotReadableError: 'The microphone is in use by another app.',
}[err.name] || `The microphone did not start: ${err.message}`);

async function toSamples(blob) {
  // decodes at the rate of its context, so this also converts
  const sound = await new OfflineAudioContext(1, 1, VOICE_RATE).decodeAudioData(await blob.arrayBuffer())
    .catch(() => { throw new Error('That was too short to understand'); });
  return Int16Array.from(sound.getChannelData(0), (s) => Math.max(-1, Math.min(1, s)) * 32767);
}

async function listen() {
  if (recording) { return; }
  const request = new AbortController();
  let stream, meterContext, recorder, frame;
  let send = false;
  const release = () => { // also turns off the browser's recording sign
    cancelAnimationFrame(frame);
    stream?.getTracks().forEach((t) => t.stop());
    meterContext?.close();
    meterContext = null;
  };
  const mine = recording = {
    /** Stop listening. `now`: send it, otherwise leave it in the box to check. */
    finish(now) { if (recorder?.state === 'recording') { send = now; recorder.stop(); } },
    cancel() {
      request.abort();
      release();
      if (recording === mine) { recording = null; voiceStage(null); }
    },
  };
  const current = () => recording === mine;
  voiceStage('starting', 'Waiting for the microphone…');
  voiceTime.textContent = '0:00';
  drawBars([]);
  voiceBox.focus({ preventScroll: true });
  // The model loads while you speak. Without one there is no point in speaking.
  api('POST', '/api/assistant/listen').catch((err) => { if (current()) { mine.cancel(); fail(err); } });

  try {
    stream = await navigator.mediaDevices.getUserMedia({ audio: { channelCount: 1 } }).catch((err) => { throw micTrouble(err); });
    if (!current()) { release(); return; }
    const chunks = [];
    recorder = new MediaRecorder(stream);
    recorder.addEventListener('dataavailable', (e) => chunks.push(e.data));
    const stopped = new Promise((done) => { recorder.addEventListener('stop', done); });
    recorder.start();
    voiceStage('listening', 'Listening…');

    meterContext = new AudioContext();
    const meter = meterContext.createAnalyser();
    meter.fftSize = 2048;
    meterContext.createMediaStreamSource(stream).connect(meter);
    const wave = new Float32Array(meter.fftSize);
    const bars = [];
    const from = performance.now();
    let loudest = 0;
    const tick = () => {
      frame = requestAnimationFrame(tick);
      const secs = (performance.now() - from) / 1000;
      if (bars.length >= secs * 20) { return; }
      meter.getFloatTimeDomainData(wave);
      const level = Math.sqrt(wave.reduce((sum, s) => sum + s * s, 0) / wave.length);
      loudest = Math.max(loudest, level);
      while (bars.length < secs * 20) { bars.push(level); }
      drawBars(bars);
      voiceTime.textContent = `${Math.floor(secs / 60)}:${String(Math.floor(secs % 60)).padStart(2, '0')}`;
      if (secs > 3) { voiceBox.placeholder = loudest < 0.002 ? 'I hear nothing. Is the right microphone on?' : 'Listening…'; }
    };
    tick();
    // by itself, also when the window is hidden and nothing is drawn
    const limit = setTimeout(() => mine.finish(false), VOICE_LONGEST * 1000);

    await stopped;
    clearTimeout(limit);
    release();
    if (!current()) { return; }
    voiceStage('writing', 'Writing it down…');
    const r = await fetch('/api/assistant/voice', {
      method: 'POST', signal: request.signal,
      headers: { 'Content-Type': 'application/octet-stream', 'X-Requested-With': 'fetch' },
      body: await toSamples(new Blob(chunks, { type: recorder.mimeType })),
    });
    const said = await r.json().catch(() => ({}));
    if (!r.ok) { throw new Error(said.error || `${r.status} ${r.statusText}`); }
    if (!current()) { return; }
    mine.cancel();
    voiceBox.value = [voiceBox.value.trim(), said.text].filter(Boolean).join(' ');
    if (send && !answering) { composer.requestSubmit(); } else { voiceBox.focus(); }
  } catch (err) {
    if (!current()) { return; }
    mine.cancel();
    fail(err);
  }
}

/** From anywhere in the app. `fresh`: about something new, as when you type on Home. */
async function speak(fresh = false) {
  if (recording) { recording.finish(false); return; }
  if (document.body.classList.contains('no-voice') || (answering && !fresh)) { return; }
  if (fresh) { chatLoaded = true; await openChat(null); }
  if (!assistantOpen()) { toggleAssistant(true); }
  listen();
}
on('click', '[data-voice]', (e, b) => speak(b.dataset.voice === 'new'));
on('click', '[data-voice-cancel]', () => { recording?.cancel(); voiceBox.focus(); });
document.addEventListener('keydown', (e) => {
  if (e.key !== 'v' || e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey || $('dialog[open]') || e.target.closest('input, textarea, select, [contenteditable]')) { return; }
  e.preventDefault();
  speak();
});
