// Movie Sniper UI (main thread). All media work happens in worker.js.
import { estimateSize, videoBitrate } from './policy.js';
import { OV, OV_STYLES, overlayActive } from './overlay.js';

const $ = (id) => document.getElementById(id);
const el = {
  layout: $('layout'), viewer: $('viewer'), empty: $('empty'), video: $('video'), fallback: $('fallback'),
  cropLayer: $('cropLayer'), cropBox: $('cropBox'), busy: $('busy'), busyText: $('busyText'),
  playBtn: $('playBtn'), prevFrame: $('prevFrame'), nextFrame: $('nextFrame'), toIn: $('toIn'), toOut: $('toOut'),
  curTime: $('curTime'), totTime: $('totTime'), frameNo: $('frameNo'), setIn: $('setIn'), setOut: $('setOut'), loop: $('loop'),
  timeline: $('timeline'), thumbs: $('thumbs'), ticks: $('ticks'), shadeL: $('shadeL'), shadeR: $('shadeR'), sel: $('sel'),
  hIn: $('hIn'), hOut: $('hOut'), playhead: $('playhead'),
  inTime: $('inTime'), outTime: $('outTime'), selDur: $('selDur'), resetTrim: $('resetTrim'),
  cropOn: $('cropOn'), cropControls: $('cropControls'), aspectSeg: $('aspectSeg'), cx: $('cx'), cy: $('cy'), cw: $('cw'), ch: $('ch'), resetCrop: $('resetCrop'),
  audioSeg: $('audioSeg'), audioHint: $('audioHint'),
  speed: $('speed'), speedOut: $('speedOut'), speedSeg: $('speedSeg'),
  fileName: $('fileName'), extLabel: $('extLabel'), modeBadge: $('modeBadge'), modeText: $('modeText'), quality: $('quality'), resolution: $('resolution'),
  sizeVal: $('sizeVal'), sizeDelta: $('sizeDelta'),
  estimate: $('estimate'), planError: $('planError'),
  saveBtn: $('saveBtn'), saveLabel: $('saveLabel'), progress: $('progress'), progBar: $('progBar'), progText: $('progText'), cancelBtn: $('cancelBtn'),
  infoCard: $('infoCard'), infoBody: $('infoBody'), fileInput: $('fileInput'), openBtn: $('openBtn'), themeBtn: $('themeBtn'),
  fileLabel: $('fileLabel'), dropOverlay: $('dropOverlay'), toast: $('toast'),
  textLayer: $('textLayer'), textList: $('textList'), addText: $('addText'), textCard: $('textCard'),
};

// ------------------------------------------------------------------ state
const S = {
  file: null, info: null, caps: null, frameTimes: null, keyframes: null,
  vtrack: null, dur: 0, dispW: 0, dispH: 0,
  inT: 0, outT: 0, speed: 1, audio: 'keep',
  cropOn: false, crop: null, aspect: 'free',
  baseName: 'video', userNamed: false, ext: 'mp4',
  summary: null, planOk: false, exporting: false, fallback: false,
  thumbGen: 0, objectUrl: null,
  overlays: [], selOv: null,
};

// ------------------------------------------------------------------ worker RPC
// The single-file (offline) build provides the worker as a Blob URL.
function spawnWorker() {
  const w = window.__MSNIP_WORKER_URL
    ? new Worker(window.__MSNIP_WORKER_URL)
    : new Worker(new URL('./worker.js', import.meta.url), { type: 'module' });
  w.onmessage = onWorkerMessage;
  w.onerror = (e) => { toast('Worker failed to start: ' + (e.message || 'unknown error'), true); };
  return w;
}
let nextId = 1;
const pending = new Map();
const listeners = new Map();
function onWorkerMessage(ev) {
  const m = ev.data;
  if (m.type === 'log') { console.warn('[worker] ' + m.text); return; }
  const l = listeners.get(m.id);
  if (l && (m.type === 'thumb' || m.type === 'progress')) { l(m); return; }
  const p = pending.get(m.id);
  if (!p) return;
  if (m.type === 'error') { pending.delete(m.id); listeners.delete(m.id); p.reject(new Error(m.message)); return; }
  if (m.type === 'cancelled') { pending.delete(m.id); listeners.delete(m.id); p.reject(Object.assign(new Error('cancelled'), { cancelled: true })); return; }
  pending.delete(m.id); listeners.delete(m.id);
  p.resolve(m);
}
let worker = spawnWorker();
// Last resort for cancel: stop the worker outright and start a fresh one with
// the same file (re-opening only reads the index, so it takes milliseconds).
async function restartWorker() {
  worker.terminate();
  for (const [id, p] of pending) p.reject(Object.assign(new Error('cancelled'), { cancelled: true }));
  pending.clear(); listeners.clear();
  worker = spawnWorker();
  if (S.file) {
    try { await call('open', { file: S.file }); requestThumbs(); } catch (e) { toast('Could not reopen the file: ' + e.message, true); }
  }
}
function call(type, payload = {}, onEvent, transfer) {
  const id = nextId++;
  if (onEvent) listeners.set(id, onEvent);
  return new Promise((resolve, reject) => {
    pending.set(id, { resolve, reject });
    worker.postMessage({ type, id, ...payload }, transfer || []);
  });
}

// ------------------------------------------------------------------ helpers
function fmtTime(t, ms = true) {
  if (!isFinite(t) || t < 0) t = 0;
  const h = Math.floor(t / 3600), m = Math.floor((t % 3600) / 60), s = t % 60;
  const ss = ms ? s.toFixed(3).padStart(6, '0') : String(Math.floor(s)).padStart(2, '0');
  return `${String(h).padStart(2, '0')}:${String(m).padStart(2, '0')}:${ss}`;
}
function parseTime(str) {
  const p = String(str).trim().split(':').map(Number);
  if (!p.length || p.some((x) => !isFinite(x) || x < 0)) return NaN;
  let t = 0;
  for (const x of p) t = t * 60 + x;
  return t;
}
function fmtBytes(b) {
  if (!isFinite(b)) return '–';
  const u = ['B', 'KB', 'MB', 'GB', 'TB'];
  let i = 0;
  while (b >= 1000 && i < u.length - 1) { b /= 1000; i++; }
  return `${b.toFixed(i ? (b < 10 ? 2 : 1) : 0)} ${u[i]}`;
}
function fmtRate(b) { return b >= 1e6 ? `${(b / 1e6).toFixed(2)} Mb/s` : `${(b / 1e3).toFixed(0)} kb/s`; }
function esc(s) { return String(s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])); }
let toastTimer = 0;
function toast(msg, err = false, ms = 4200) {
  el.toast.textContent = msg;
  el.toast.classList.toggle('err', err);
  el.toast.classList.add('show');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.toast.classList.remove('show'), ms);
}
const clamp = (v, a, b) => Math.min(b, Math.max(a, v));

// Frame snapping using the exact frame start times from the demuxer.
function frameIndexAt(t) {
  const ft = S.frameTimes;
  if (!ft || !ft.length) return -1;
  let lo = 0, hi = ft.length - 1;
  if (t < ft[0]) return 0;
  while (lo < hi) { const mid = (lo + hi + 1) >> 1; if (ft[mid] <= t + 1e-6) lo = mid; else hi = mid - 1; }
  return lo;
}
function frameStart(i) { return S.frameTimes[clamp(i, 0, S.frameTimes.length - 1)]; }
function frameEnd(i) { return i + 1 < S.frameTimes.length ? S.frameTimes[i + 1] : S.dur; }
function snapIn(t) { if (!S.frameTimes?.length) return clamp(t, 0, S.dur); return frameStart(frameIndexAt(t)); }
function snapOut(t) {
  if (!S.frameTimes?.length) return clamp(t, 0, S.dur);
  const ft = S.frameTimes;
  // Smallest frame start >= t (end boundary), else the end of the video.
  let lo = 0, hi = ft.length;
  while (lo < hi) { const mid = (lo + hi) >> 1; if (ft[mid] < t - 1e-6) lo = mid + 1; else hi = mid; }
  return lo < ft.length ? ft[lo] : S.dur;
}

// ------------------------------------------------------------------ theme
function currentTheme() {
  const t = document.documentElement.dataset.theme;
  if (t) return t;
  return matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
}
el.themeBtn.addEventListener('click', () => {
  const next = currentTheme() === 'dark' ? 'light' : 'dark';
  document.documentElement.dataset.theme = next;
  try { localStorage.setItem('msnip-theme', next); } catch {}
  drawTicks();
});

// ------------------------------------------------------------------ opening files
el.openBtn.addEventListener('click', () => el.fileInput.click());
el.empty.addEventListener('click', () => el.fileInput.click());
el.fileInput.addEventListener('change', () => { const f = el.fileInput.files[0]; if (f) openFile(f); el.fileInput.value = ''; });
let dragDepth = 0;
window.addEventListener('dragenter', (e) => { if ([...(e.dataTransfer?.types || [])].includes('Files')) { e.preventDefault(); dragDepth++; el.dropOverlay.hidden = false; } });
window.addEventListener('dragover', (e) => { if ([...(e.dataTransfer?.types || [])].includes('Files')) e.preventDefault(); });
window.addEventListener('dragleave', () => { dragDepth = Math.max(0, dragDepth - 1); if (!dragDepth) el.dropOverlay.hidden = true; });
window.addEventListener('drop', (e) => {
  e.preventDefault(); dragDepth = 0; el.dropOverlay.hidden = true;
  const f = e.dataTransfer?.files?.[0];
  if (f) openFile(f);
});

async function openFile(file) {
  if (S.exporting) { toast('Wait for the current save to finish.', true); return; }
  el.busy.hidden = false; el.busyText.textContent = 'Reading file…';
  try {
    const r = await call('open', { file });
    S.file = file; S.info = r.info; S.caps = r.caps;
    S.frameTimes = r.frameTimes; S.keyframes = r.keyframes;
    S.vtrack = r.info.video_track;
    S.dur = r.info.duration;
    const vt = S.vtrack != null ? r.info.tracks[S.vtrack] : null;
    S.dispW = vt ? Math.round(vt.display_width) : 0;
    S.dispH = vt ? Math.round(vt.display_height) : 0;
    S.inT = 0; S.outT = S.dur;
    S.cropOn = false; S.crop = null; S.aspect = 'free';
    S.overlays = []; S.selOv = null;
    S.speed = 1; S.audio = r.info.tracks.some((t) => t.kind === 'video') ? 'keep' : 'only';
    const dot = file.name.lastIndexOf('.');
    S.baseName = (dot > 0 ? file.name.slice(0, dot) : file.name) + '_snip';
    S.userNamed = false;
    el.fileName.value = S.baseName;
    el.resolution.value = '';
    el.quality.value = 'original';
    el.fileLabel.textContent = `${file.name} · ${fmtBytes(file.size)}`;
    el.fileLabel.title = file.name;
    document.title = `${file.name} · Movie Sniper`;
    setupPreview();
    syncControls();
    renderTextList();
    renderInfo();
    requestThumbs();
    drawTicks();
    schedulePlan();
    if (r.info.warnings.length) toast(r.info.warnings[0], false, 6000);
  } catch (e) {
    toast(friendlyOpenError(e.message), true, 8000);
  } finally {
    el.busy.hidden = true;
  }
}

function friendlyOpenError(msg) {
  if (/not an MP4|no 'moov'|garbage/i.test(msg)) {
    return `This file can't be opened: ${msg}. Movie Sniper supports MP4, MOV, M4V and M4A (ISO media) files.`;
  }
  return 'Could not open the file: ' + msg;
}

// ------------------------------------------------------------------ preview
function setupPreview() {
  const v = el.video;
  if (S.objectUrl) URL.revokeObjectURL(S.objectUrl);
  S.objectUrl = URL.createObjectURL(S.file);
  S.fallback = false;
  el.empty.hidden = true;
  el.fallback.hidden = true;
  v.hidden = false;
  v.src = S.objectUrl;
  v.currentTime = 0;
  if (S.dispW && S.dispH) el.viewer.style.aspectRatio = `${S.dispW} / ${S.dispH}`;
  else el.viewer.style.aspectRatio = '16 / 9';
  el.totTime.textContent = fmtTime(S.dur);
  updateTimeUI();
}

el.video.addEventListener('error', () => {
  if (!S.file) return;
  // The browser can't play this file natively: show decoded frames instead.
  S.fallback = true;
  el.video.hidden = true;
  if (S.vtrack != null && S.caps?.videoDecode) {
    el.fallback.hidden = false;
    toast('Your browser cannot play this video directly; showing still frames for navigation.', false, 6000);
    showFallbackFrame(S.inT);
  } else {
    toast('This video cannot be previewed in this browser, but it can still be trimmed losslessly.', false, 7000);
  }
});
el.video.addEventListener('loadedmetadata', () => layoutCrop());

let fbTime = 0, fbBusy = false, fbWanted = null;
async function showFallbackFrame(t) {
  fbTime = t; fbWanted = t;
  updateTimeUI();
  if (fbBusy) return;
  fbBusy = true;
  try {
    while (fbWanted !== null) {
      const want = fbWanted; fbWanted = null;
      const r = await call('frameAt', { t: want });
      if (r.bitmap) {
        const c = el.fallback;
        c.width = r.bitmap.width; c.height = r.bitmap.height;
        c.getContext('2d').drawImage(r.bitmap, 0, 0);
        r.bitmap.close();
      }
    }
  } catch {} finally { fbBusy = false; }
}

function now() { return S.fallback ? fbTime : el.video.currentTime; }
function seek(t) {
  t = clamp(t, 0, S.dur);
  if (S.fallback) { showFallbackFrame(t); return; }
  el.video.currentTime = t;
  updateTimeUI();
}
// Seek to a frame by index; lands in the middle of the frame to avoid rounding onto the previous one.
function seekFrame(i) {
  if (!S.frameTimes?.length) { seek(now() + (i > 0 ? 1 / 30 : -1 / 30)); return; }
  i = clamp(i, 0, S.frameTimes.length - 1);
  const a = frameStart(i), b = frameEnd(i);
  seek(S.fallback ? a : a + Math.min(0.5 * (b - a), 0.004));
}

function togglePlay() {
  if (!S.file || S.fallback) return;
  const v = el.video;
  if (v.paused) {
    if (v.currentTime < S.inT - 0.01 || v.currentTime >= S.outT - 0.01) v.currentTime = S.inT;
    v.play().catch(() => {});
  } else v.pause();
}
el.playBtn.addEventListener('click', togglePlay);
el.video.addEventListener('play', () => el.playBtn.classList.add('playing'));
el.video.addEventListener('pause', () => el.playBtn.classList.remove('playing'));
el.video.addEventListener('seeked', updateTimeUI);
el.video.addEventListener('timeupdate', updateTimeUI);
function tick() {
  const v = el.video;
  if (!v.paused && !S.fallback) {
    if (v.currentTime >= S.outT - 0.005) {
      if (el.loop.checked) v.currentTime = S.inT; else { v.pause(); v.currentTime = Math.max(S.inT, S.outT - 0.001); }
    }
    updateTimeUI();
  }
  requestAnimationFrame(tick);
}
requestAnimationFrame(tick);

el.prevFrame.addEventListener('click', () => seekFrame(frameIndexAt(now()) - 1));
el.nextFrame.addEventListener('click', () => seekFrame(frameIndexAt(now()) + 1));
el.toIn.addEventListener('click', () => seek(S.inT + (S.fallback ? 0 : 0.001)));
el.toOut.addEventListener('click', () => { const i = frameIndexAt(S.outT - 1e-4); seekFrame(i); });
el.setIn.addEventListener('click', () => setIn(snapIn(now())));
el.setOut.addEventListener('click', () => {
  const i = frameIndexAt(now());
  setOut(i >= 0 ? frameEnd(i) : now());
});

function setIn(t) {
  if (!S.file) return;
  t = clamp(snapIn(t), 0, S.dur);
  if (t >= S.outT) { toast('The start must be before the end.', true); return; }
  S.inT = t; trimChanged();
}
function setOut(t) {
  if (!S.file) return;
  t = clamp(snapOut(t), 0, S.dur);
  if (t <= S.inT) { toast('The end must be after the start.', true); return; }
  S.outT = t; trimChanged();
}
function trimChanged() { updateTrimUI(); schedulePlan(); }

el.inTime.addEventListener('change', () => { const t = parseTime(el.inTime.value); if (isFinite(t)) setIn(t); updateTrimUI(); });
el.outTime.addEventListener('change', () => { const t = parseTime(el.outTime.value); if (isFinite(t)) setOut(t); updateTrimUI(); });
el.resetTrim.addEventListener('click', () => { if (!S.file) return; S.inT = 0; S.outT = S.dur; trimChanged(); });

function updateTimeUI() {
  const t = now();
  renderTextLayer();
  el.curTime.textContent = fmtTime(t);
  const i = frameIndexAt(t);
  el.frameNo.textContent = i >= 0 ? `frame ${i + 1} / ${S.frameTimes.length}` : '';
  const w = el.timeline.clientWidth;
  el.playhead.style.left = (S.dur ? (t / S.dur) * w : 0) + 'px';
}
function updateTrimUI() {
  const w = el.timeline.clientWidth;
  const x0 = S.dur ? (S.inT / S.dur) * w : 0;
  const x1 = S.dur ? (S.outT / S.dur) * w : w;
  el.shadeL.style.width = x0 + 'px';
  el.shadeR.style.width = Math.max(0, w - x1) + 'px';
  el.sel.style.left = x0 + 'px';
  el.sel.style.width = Math.max(0, x1 - x0) + 'px';
  if (document.activeElement !== el.inTime) el.inTime.value = fmtTime(S.inT);
  if (document.activeElement !== el.outTime) el.outTime.value = fmtTime(S.outT);
  const d = S.outT - S.inT;
  el.selDur.textContent = S.speed !== 1 ? `${fmtTime(d / S.speed)}` : fmtTime(d);
  el.selDur.title = S.speed !== 1 ? `${fmtTime(d)} of source at ${S.speed}×` : '';
}

// ------------------------------------------------------------------ timeline
function timeAtX(clientX) {
  const r = el.timeline.getBoundingClientRect();
  return clamp((clientX - r.left) / r.width, 0, 1) * S.dur;
}
function dragOn(target, onMove) {
  target.addEventListener('pointerdown', (e) => {
    if (!S.file || e.button !== 0) return;
    e.preventDefault(); e.stopPropagation();
    target.setPointerCapture(e.pointerId);
    onMove(e);
    const mv = (ev) => onMove(ev);
    const up = () => { target.removeEventListener('pointermove', mv); target.removeEventListener('pointerup', up); target.removeEventListener('pointercancel', up); };
    target.addEventListener('pointermove', mv);
    target.addEventListener('pointerup', up);
    target.addEventListener('pointercancel', up);
  });
}
dragOn(el.timeline, (e) => { if (!el.video.paused) el.video.pause(); seek(timeAtX(e.clientX)); });
dragOn(el.hIn, (e) => {
  const t = snapIn(timeAtX(e.clientX));
  if (t < S.outT) { S.inT = t; updateTrimUI(); seek(t + (S.fallback ? 0 : 0.001)); schedulePlan(); }
});
dragOn(el.hOut, (e) => {
  const t = snapOut(timeAtX(e.clientX));
  if (t > S.inT) { S.outT = t; updateTrimUI(); seekFrame(frameIndexAt(t - 1e-4)); schedulePlan(); }
});

function sizeCanvas(c) {
  const dpr = window.devicePixelRatio || 1;
  const w = Math.max(1, Math.round(c.clientWidth * dpr)), h = Math.max(1, Math.round(c.clientHeight * dpr));
  if (c.width !== w || c.height !== h) { c.width = w; c.height = h; }
  return dpr;
}

function drawTicks() {
  const c = el.ticks;
  sizeCanvas(c);
  const g = c.getContext('2d');
  g.clearRect(0, 0, c.width, c.height);
  const kf = S.keyframes;
  if (!kf || !S.dur) return;
  g.fillStyle = getComputedStyle(document.documentElement).getPropertyValue('--accent').trim() || '#e8930c';
  const n = kf.length / 2;
  const step = Math.max(1, Math.floor(n / (c.width / 2)));
  for (let i = 0; i < n; i += step) {
    const x = Math.round((kf[i * 2] / S.dur) * c.width);
    g.fillRect(x, 0, Math.max(1, Math.round(window.devicePixelRatio || 1)), c.height);
  }
}

let thumbSlots = [];
function requestThumbs() {
  const c = el.thumbs;
  const dpr = sizeCanvas(c);
  const g = c.getContext('2d');
  g.fillStyle = getComputedStyle(document.documentElement).getPropertyValue('--surface-2');
  g.clearRect(0, 0, c.width, c.height);
  if (!S.file || S.vtrack == null) return;
  const h = c.height;
  const aspect = S.dispW && S.dispH ? S.dispW / S.dispH : 16 / 9;
  const tw = Math.max(8, h * aspect);
  const count = Math.max(1, Math.min(80, Math.ceil(c.width / tw)));
  const gen = ++S.thumbGen;
  thumbSlots = new Array(count).fill(null);
  const slotW = c.width / count;
  call('thumbs', { count, height: Math.round(h), gen }, (m) => {
    if (gen !== S.thumbGen || m.type !== 'thumb') { m.bitmap?.close(); return; }
    thumbSlots[m.slot] = m.bitmap;
    // Fill this slot and any following empty slots (keyframes may be sparse).
    for (let i = m.slot; i < count && (i === m.slot || !thumbSlots[i]); i++) drawSlot(i, m.bitmap, slotW, h);
  }).then((r) => { if (r.unsupported && gen === S.thumbGen) drawNoThumbs(); }).catch(() => {});
  void dpr;
}
function drawSlot(i, bmp, slotW, h) {
  const g = el.thumbs.getContext('2d');
  const x = Math.floor(i * slotW);
  const w = Math.ceil(slotW);
  // cover-fit the bitmap into the slot
  const s = Math.max(w / bmp.width, h / bmp.height);
  const sw = w / s, sh = h / s;
  g.drawImage(bmp, (bmp.width - sw) / 2, (bmp.height - sh) / 2, sw, sh, x, 0, w, h);
}
function drawNoThumbs() {
  const c = el.thumbs, g = c.getContext('2d');
  g.fillStyle = getComputedStyle(document.documentElement).getPropertyValue('--text-2');
  g.font = `${Math.round(12 * (window.devicePixelRatio || 1))}px system-ui`;
  g.fillText('Thumbnails are not available for this codec in this browser', 12, c.height / 2 + 4);
}

let resizeTimer = 0;
new ResizeObserver(() => {
  updateTrimUI(); updateTimeUI(); layoutCrop(); drawTicks();
  clearTimeout(resizeTimer);
  resizeTimer = setTimeout(requestThumbs, 200);
}).observe(el.timeline);
new ResizeObserver(() => layoutCrop()).observe(el.viewer);

// ------------------------------------------------------------------ crop
function contentRect() {
  // Where the video picture sits inside the viewer (object-fit: contain).
  const vw = el.viewer.clientWidth, vh = el.viewer.clientHeight;
  const a = S.dispW / S.dispH;
  let w = vw, h = vw / a;
  if (h > vh) { h = vh; w = vh * a; }
  return { x: (vw - w) / 2, y: (vh - h) / 2, w, h, scale: w / S.dispW };
}
function fullCrop() { return { x: 0, y: 0, w: S.dispW & ~1, h: S.dispH & ~1 }; }
function aspectValue() {
  if (S.aspect === 'free') return null;
  if (S.aspect === 'src') return S.dispW / S.dispH;
  const [a, b] = S.aspect.split(':').map(Number);
  return a / b;
}
function normCrop(c) {
  const W = S.dispW, H = S.dispH;
  let { x, y, w, h } = c;
  w = clamp(w, 16, W); h = clamp(h, 16, H);
  const ar = aspectValue();
  if (ar) {
    if (w / h > ar) w = h * ar; else h = w / ar;
    if (w > W) { w = W; h = w / ar; }
    if (h > H) { h = H; w = h * ar; }
  }
  x = clamp(x, 0, W - w); y = clamp(y, 0, H - h);
  // Even integers (required by 4:2:0 video).
  const r = { x: Math.round(x / 2) * 2, y: Math.round(y / 2) * 2, w: Math.max(2, Math.floor(w / 2) * 2), h: Math.max(2, Math.floor(h / 2) * 2) };
  if (r.x + r.w > W) r.x = Math.max(0, (W - r.w) & ~1);
  if (r.y + r.h > H) r.y = Math.max(0, (H - r.h) & ~1);
  return r;
}
function layoutCrop() {
  renderTextLayer();
  const show = S.file && S.cropOn && S.dispW > 0 && S.audio !== 'only';
  el.cropLayer.hidden = !show;
  if (!show) return;
  const r = contentRect();
  const c = S.crop;
  Object.assign(el.cropBox.style, {
    left: r.x + c.x * r.scale + 'px', top: r.y + c.y * r.scale + 'px',
    width: c.w * r.scale + 'px', height: c.h * r.scale + 'px',
  });
}
function cropChanged() {
  layoutCrop();
  updateResolutionOptions();
  for (const k of ['x', 'y', 'w', 'h']) { const inp = el['c' + k]; if (document.activeElement !== inp) inp.value = S.crop ? S.crop[k] : ''; }
  schedulePlan();
}
el.cropOn.addEventListener('change', () => {
  if (!S.file || S.dispW === 0) { el.cropOn.checked = false; return; }
  S.cropOn = el.cropOn.checked;
  if (S.cropOn && !S.crop) S.crop = fullCrop();
  el.cropControls.setAttribute('aria-disabled', String(!S.cropOn));
  cropChanged();
});
el.aspectSeg.addEventListener('click', (e) => {
  const b = e.target.closest('button'); if (!b) return;
  S.aspect = b.dataset.a;
  for (const x of el.aspectSeg.children) x.classList.toggle('on', x === b);
  if (S.crop) {
    const cx = S.crop.x + S.crop.w / 2, cy = S.crop.y + S.crop.h / 2;
    let c = normCrop({ x: 0, y: 0, w: S.dispW, h: S.dispH });
    c = normCrop({ x: cx - c.w / 2, y: cy - c.h / 2, w: c.w, h: c.h });
    S.crop = c;
  }
  cropChanged();
});
el.resetCrop.addEventListener('click', () => {
  S.aspect = 'free';
  for (const x of el.aspectSeg.children) x.classList.toggle('on', x.dataset.a === 'free');
  S.crop = fullCrop(); cropChanged();
});
for (const k of ['x', 'y', 'w', 'h']) {
  el['c' + k].addEventListener('change', () => {
    if (!S.crop) return;
    const v = Number(el['c' + k].value);
    if (!isFinite(v)) return;
    S.crop = normCrop({ ...S.crop, [k]: v }); cropChanged();
  });
}
el.cropBox.addEventListener('pointerdown', (e) => {
  if (e.button !== 0) return;
  e.preventDefault();
  const handle = e.target.dataset?.h || null;
  const start = { ...S.crop };
  const sx = e.clientX, sy = e.clientY;
  const r = contentRect();
  el.cropBox.setPointerCapture(e.pointerId);
  const move = (ev) => {
    const dx = (ev.clientX - sx) / r.scale, dy = (ev.clientY - sy) / r.scale;
    if (!handle) S.crop = normCrop({ ...start, x: start.x + dx, y: start.y + dy });
    else {
      const W = S.dispW, H = S.dispH, MIN = 16;
      let x0 = start.x, y0 = start.y, x1 = start.x + start.w, y1 = start.y + start.h;
      if (handle.includes('w')) x0 = clamp(start.x + dx, 0, x1 - MIN);
      if (handle.includes('e')) x1 = clamp(x1 + dx, x0 + MIN, W);
      if (handle.includes('n')) y0 = clamp(start.y + dy, 0, y1 - MIN);
      if (handle.includes('s')) y1 = clamp(y1 + dy, y0 + MIN, H);
      let w = x1 - x0, h = y1 - y0;
      const ar = aspectValue();
      if (ar) {
        if (handle === 'n' || handle === 's') w = h * ar;
        else if (handle === 'e' || handle === 'w') h = w / ar;
        else if (w / h > ar) w = h * ar; else h = w / ar;
        const maxW = handle.includes('w') ? x1 : W - x0;
        const maxH = handle.includes('n') ? y1 : H - y0;
        if (w > maxW) { w = maxW; h = w / ar; }
        if (h > maxH) { h = maxH; w = h * ar; }
        if (handle.includes('w')) x0 = x1 - w;
        if (handle.includes('n')) y0 = y1 - h;
      }
      S.crop = normCrop({ x: x0, y: y0, w, h });
    }
    cropChanged();
  };
  const up = () => { el.cropBox.removeEventListener('pointermove', move); el.cropBox.removeEventListener('pointerup', up); el.cropBox.removeEventListener('pointercancel', up); };
  el.cropBox.addEventListener('pointermove', move);
  el.cropBox.addEventListener('pointerup', up);
  el.cropBox.addEventListener('pointercancel', up);
});

// ------------------------------------------------------------------ text overlays
let ovSeq = 1;
function newOverlay(extra = {}) {
  const size = Math.max(12, Math.round(S.dispH * 0.06));
  const n = S.overlays.length;
  const y = clamp(Math.round(S.dispH * 0.8 - n * size * 1.9), 0, Math.max(0, S.dispH - size * 2));
  return { id: ovSeq++, text: 'Text', x: Math.round(S.dispW * 0.05), y, size, color: '#ffffff', style: 'shadow', start: 0, end: S.dur, ...extra };
}
el.addText.addEventListener('click', () => {
  if (!S.file || S.vtrack == null) return;
  const o = newOverlay();
  S.overlays.push(o);
  S.selOv = o.id;
  renderTextList(); renderTextLayer(); schedulePlan();
  el.textList.querySelector(`[data-id="${o.id}"] textarea`)?.select();
});
const ovById = (id) => S.overlays.find((o) => o.id === Number(id));
function renderTextList() {
  el.textList.innerHTML = S.overlays.map((o, i) => `
    <div class="text-item${o.id === S.selOv ? ' picked' : ''}" data-id="${o.id}">
      <textarea rows="2" data-k="text" aria-label="Text ${i + 1}" spellcheck="false">${esc(o.text)}</textarea>
      <div class="row">
        <label>Size<input type="number" data-k="size" min="4" step="1" value="${o.size}"></label>
        <label>Color<input type="color" data-k="color" value="${esc(o.color)}"></label>
        <label>Style<select data-k="style">${Object.entries(OV_STYLES).map(([k, v]) => `<option value="${k}"${k === o.style ? ' selected' : ''}>${v}</option>`).join('')}</select></label>
        <button class="del" type="button" data-act="del" title="Delete this text" aria-label="Delete text ${i + 1}">✕</button>
      </div>
      <div class="row">
        <label>X<input type="number" data-k="x" step="1" value="${Math.round(o.x)}"></label>
        <label>Y<input type="number" data-k="y" step="1" value="${Math.round(o.y)}"></label>
      </div>
      <div class="row">
        <label>From<span class="t-time"><input class="mono" data-k="start" value="${fmtTime(o.start)}" spellcheck="false"><button type="button" data-act="startNow" title="Start at the current frame">now</button></span></label>
        <label>To<span class="t-time"><input class="mono" data-k="end" value="${fmtTime(o.end)}" spellcheck="false"><button type="button" data-act="endNow" title="End after the current frame">now</button></span></label>
      </div>
    </div>`).join('');
}
function selectOverlay(id) {
  if (S.selOv === id) return;
  S.selOv = id;
  for (const it of el.textList.children) it.classList.toggle('picked', Number(it.dataset.id) === id);
  renderTextLayer();
}
el.textList.addEventListener('input', (e) => {
  const it = e.target.closest('.text-item'); const o = it && ovById(it.dataset.id);
  if (!o || e.target.dataset.k !== 'text') return;
  const had = o.text.trim() !== '';
  o.text = e.target.value;
  renderTextLayer();
  if (had !== (o.text.trim() !== '')) schedulePlan();
});
el.textList.addEventListener('change', (e) => {
  const it = e.target.closest('.text-item'); const o = it && ovById(it.dataset.id);
  const k = e.target.dataset.k;
  if (!o || !k || k === 'text') return;
  const v = e.target.value;
  if (k === 'size') { const n = Number(v); if (n >= 4) o.size = Math.round(n); e.target.value = o.size; }
  else if (k === 'x' || k === 'y') { const n = Number(v); if (isFinite(n)) o[k] = Math.round(n); e.target.value = o[k]; }
  else if (k === 'color') o.color = v;
  else if (k === 'style') o.style = v;
  else if (k === 'start' || k === 'end') {
    const t = parseTime(v);
    if (isFinite(t)) {
      if (k === 'start' && t < o.end) o.start = clamp(snapIn(t), 0, S.dur);
      if (k === 'end' && t > o.start) o.end = clamp(snapOut(t), 0, S.dur);
    }
    e.target.value = fmtTime(o[k]);
  }
  renderTextLayer();
});
el.textList.addEventListener('click', (e) => {
  const it = e.target.closest('.text-item'); const o = it && ovById(it.dataset.id);
  if (!o) return;
  selectOverlay(o.id);
  const act = e.target.closest('button')?.dataset.act;
  if (act === 'del') {
    S.overlays = S.overlays.filter((x) => x !== o);
    if (S.selOv === o.id) S.selOv = null;
    renderTextList(); renderTextLayer(); schedulePlan();
  } else if (act === 'startNow' || act === 'endNow') {
    const i = frameIndexAt(now());
    if (act === 'startNow') { const t = i >= 0 ? frameStart(i) : now(); if (t < o.end) o.start = t; }
    else { const t = i >= 0 ? frameEnd(i) : now(); if (t > o.start) o.end = t; }
    it.querySelector('[data-k="start"]').value = fmtTime(o.start);
    it.querySelector('[data-k="end"]').value = fmtTime(o.end);
    renderTextLayer();
  }
});
el.textList.addEventListener('focusin', (e) => { const it = e.target.closest('.text-item'); if (it) selectOverlay(Number(it.dataset.id)); });

// Live preview: same layout constants as the renderer (overlay.js).
function renderTextLayer() {
  const layer = el.textLayer;
  if (!S.file || !S.dispW || S.audio === 'only' || el.video.hidden && el.fallback.hidden) { layer.replaceChildren(); return; }
  const r = contentRect();
  const t = now();
  const keep = new Set();
  for (const o of S.overlays) {
    const active = overlayActive(o, t);
    if (!o.text.trim() || (!active && o.id !== S.selOv)) continue;
    keep.add(String(o.id));
    let d = layer.querySelector(`[data-id="${o.id}"]`);
    if (!d) {
      d = document.createElement('div');
      d.className = 'ov';
      d.dataset.id = o.id;
      d.addEventListener('pointerdown', ovDragStart);
      layer.appendChild(d);
    }
    if (d.textContent !== o.text) d.textContent = o.text;
    const fs = o.size * r.scale;
    Object.assign(d.style, {
      left: r.x + o.x * r.scale + 'px', top: r.y + o.y * r.scale + 'px',
      fontSize: fs + 'px', padding: fs * OV.pad + 'px', color: o.color,
      background: o.style === 'box' ? OV.box : 'transparent',
      textShadow: o.style === 'shadow' ? `0 0 ${(fs * OV.blur) / 2}px ${OV.shadow}, 0 0 ${(fs * OV.blur) / 2}px ${OV.shadow}` : 'none',
    });
    d.classList.toggle('picked', o.id === S.selOv);
    d.classList.toggle('inactive', !active);
    d.title = active ? 'Drag to move' : `Shown from ${fmtTime(o.start)} to ${fmtTime(o.end)}`;
  }
  for (const d of [...layer.children]) if (!keep.has(d.dataset.id)) d.remove();
}
function ovDragStart(e) {
  if (e.button !== 0) return;
  e.preventDefault(); e.stopPropagation();
  const d = e.currentTarget, o = ovById(d.dataset.id);
  if (!o) return;
  selectOverlay(o.id);
  const r = contentRect();
  const sx = e.clientX, sy = e.clientY, ox = o.x, oy = o.y;
  d.setPointerCapture(e.pointerId);
  const item = el.textList.querySelector(`[data-id="${o.id}"]`);
  const move = (ev) => {
    o.x = Math.round(clamp(ox + (ev.clientX - sx) / r.scale, -o.size, S.dispW - 4));
    o.y = Math.round(clamp(oy + (ev.clientY - sy) / r.scale, -o.size, S.dispH - 4));
    if (item) { item.querySelector('[data-k="x"]').value = o.x; item.querySelector('[data-k="y"]').value = o.y; }
    renderTextLayer();
  };
  const up = () => { d.removeEventListener('pointermove', move); d.removeEventListener('pointerup', up); d.removeEventListener('pointercancel', up); };
  d.addEventListener('pointermove', move);
  d.addEventListener('pointerup', up);
  d.addEventListener('pointercancel', up);
}

// ------------------------------------------------------------------ audio & speed
const AUDIO_HINTS = {
  keep: 'Keeps the original audio.',
  mute: 'Removes the audio track from the output.',
  only: 'Detaches the audio: saves only the soundtrack as an .m4a file.',
};
el.audioSeg.addEventListener('click', (e) => {
  const b = e.target.closest('button'); if (!b || !S.file) return;
  const hasAudio = S.info.tracks.some((t) => t.kind === 'audio');
  const hasVideo = S.vtrack != null;
  if (!hasAudio && b.dataset.v !== 'mute') { toast('This file has no audio track.', true); return; }
  if (!hasVideo && b.dataset.v !== 'only') { toast('This file has no video track.', true); return; }
  S.audio = b.dataset.v;
  syncControls(); schedulePlan();
});
// Slider: logarithmic between 0.25× and 4×.
const speedFromSlider = (v) => Math.pow(2, (v / 1000) * 4 - 2);
const sliderFromSpeed = (s) => Math.round(((Math.log2(s) + 2) / 4) * 1000);
function setSpeed(s) {
  s = Math.round(clamp(s, 0.25, 4) * 100) / 100;
  S.speed = s;
  el.speedOut.textContent = s.toFixed(2) + '×';
  el.speed.value = sliderFromSpeed(s);
  for (const b of el.speedSeg.children) b.classList.toggle('on', Number(b.dataset.s) === s);
  if (!S.fallback) { el.video.playbackRate = s; el.video.preservesPitch = true; }
  updateTrimUI(); schedulePlan();
}
el.speed.addEventListener('input', () => {
  let s = speedFromSlider(Number(el.speed.value));
  for (const p of [0.25, 0.5, 1, 1.5, 2, 4]) if (Math.abs(Math.log2(s / p)) < 0.04) s = p; // gentle detents
  setSpeed(s);
});
el.speedSeg.addEventListener('click', (e) => { const b = e.target.closest('button'); if (b) setSpeed(Number(b.dataset.s)); });

function syncControls() {
  for (const b of el.audioSeg.children) b.classList.toggle('on', b.dataset.v === S.audio);
  el.audioHint.textContent = AUDIO_HINTS[S.audio];
  el.textCard.setAttribute('aria-disabled', String(!S.file || S.vtrack == null || S.audio === 'only'));
  el.video.muted = S.audio === 'mute';
  el.cropOn.checked = S.cropOn;
  el.cropControls.setAttribute('aria-disabled', String(!S.cropOn));
  for (const x of el.aspectSeg.children) x.classList.toggle('on', x.dataset.a === S.aspect);
  setSpeed(S.speed);
  cropChanged();
  updateTrimUI();
}

// ------------------------------------------------------------------ filename
el.fileName.addEventListener('input', () => {
  S.userNamed = true;
  let v = el.fileName.value;
  // If the user typed the extension, keep it out of the base name.
  const m = v.match(/\.(mp4|mov|m4a|m4v)$/i);
  if (m) v = v.slice(0, -m[0].length);
  S.baseName = v;
});
function outputName() {
  const base = (S.baseName || 'video').replace(/[\\/:*?"<>|]+/g, '_').trim() || 'video';
  return `${base}.${S.ext}`;
}

// ------------------------------------------------------------------ planning
function settings() {
  const crop = S.cropOn && S.crop && S.audio !== 'only' ? S.crop : null;
  const quality = el.quality.value;
  const resolution = Number(el.resolution.value) || null;
  const overlays = S.audio === 'only' ? [] : S.overlays.filter((o) => o.text.trim() !== '').map(({ id, ...o }) => o);
  const st = { start: S.inT, end: S.outT, speed: S.speed, audio: S.audio, crop, resolution, reencode: quality !== 'original' || overlays.length > 0, quality, overlays };
  if (window.__msnipTest?.simulate) st.simulate = window.__msnipTest.simulate;
  return st;
}
let planTimer = 0, planSeq = 0;
function schedulePlan() { clearTimeout(planTimer); planTimer = setTimeout(plan, 120); }
el.quality.addEventListener('change', schedulePlan);
el.resolution.addEventListener('change', schedulePlan);
async function plan() {
  if (!S.file) return;
  const seq = ++planSeq;
  try {
    const r = await call('plan', { settings: settings() });
    if (seq !== planSeq) return;
    S.summary = r.summary; S.planOk = true;
    el.planError.hidden = true;
    renderPlan();
  } catch (e) {
    if (seq !== planSeq) return;
    S.summary = null; S.planOk = false;
    el.planError.hidden = false;
    el.planError.textContent = e.message;
    el.modeBadge.className = 'mode';
    el.modeText.textContent = 'Cannot save with these settings';
    el.estimate.textContent = '';
  }
  el.saveBtn.disabled = !S.planOk || S.exporting;
}
function fmtMB(b) {
  const mb = b / 1e6;
  const t = mb >= 100 ? mb.toFixed(0) : mb >= 10 ? mb.toFixed(1) : mb.toFixed(2);
  return `${Number(t).toLocaleString(undefined, { maximumFractionDigits: 2 })} MB`;
}
function currentEstimate() {
  if (!S.summary) return null;
  const q = el.quality.value === 'original' ? 'high' : el.quality.value;
  return estimateSize(S.summary, q);
}
function renderPlan() {
  const sm = S.summary;
  S.ext = sm.ext;
  el.extLabel.textContent = '.' + sm.ext;
  const enc = sm.tracks.filter((t) => t.action === 'encode');
  const vJob = sm.jobs.find((j) => j.kind === 'video');
  const aEnc = enc.find((t) => t.kind === 'audio');
  if (!enc.length) {
    el.modeBadge.className = 'mode fast';
    el.modeText.textContent = 'Lossless fast copy (no re-encoding)';
  } else {
    el.modeBadge.className = 'mode slow';
    const parts = [];
    if (vJob) {
      const why = [];
      if (S.cropOn && S.crop) why.push('crop');
      if (vJob.out_width !== vJob.crop_w || vJob.out_height !== vJob.crop_h) why.push('resize');
      if (el.quality.value !== 'original') why.push('compress');
      if (S.audio !== 'only' && S.overlays.some((o) => o.text.trim())) why.push('text');
      parts.push(`re-encode video${why.length ? ' (' + why.join(', ') + ')' : ''}`);
    } else if (sm.tracks.some((t) => t.kind === 'video')) parts.push('copy video losslessly');
    if (aEnc) parts.push('re-encode audio (speed)');
    const s = parts.join(', ');
    el.modeText.textContent = s.charAt(0).toUpperCase() + s.slice(1);
  }
  const est = currentEstimate();
  el.sizeVal.textContent = (est.exact ? '' : '≈ ') + fmtMB(est.bytes);
  const ratio = est.bytes / S.file.size;
  const pct = Math.round((ratio - 1) * 100);
  el.sizeDelta.className = 'size-delta ' + (pct < 0 ? 'down' : pct > 0 ? 'up' : '');
  el.sizeDelta.innerHTML = `${pct > 0 ? '+' : pct < 0 ? '−' : '±'}${Math.abs(pct)}% vs. source<br><span class="dim">${esc(fmtMB(S.file.size))}</span>`;
  const bits = [];
  if (sm.out_display) bits.push(`${sm.out_display[0]}×${sm.out_display[1]}`);
  bits.push(`length ${fmtTime(sm.duration)}`);
  if (vJob) bits.push(`video ${(videoBitrate(vJob, el.quality.value === 'original' ? 'high' : el.quality.value, sm.speed) / 1e6).toFixed(1)} Mb/s`);
  if (!est.exact) bits.push('re-encoded parts are estimates (±20%)');
  el.estimate.textContent = bits.join(' · ') + (sm.notes.length ? ' · ' + sm.notes.join('; ') : '');
}

// Resolution choices: standard short-side sizes below the current picture.
const RES_STEPS = [2160, 1440, 1080, 720, 540, 480, 360, 240];
function updateResolutionOptions() {
  const sel = el.resolution;
  const prev = sel.value;
  const w = S.cropOn && S.crop ? S.crop.w : S.dispW;
  const h = S.cropOn && S.crop ? S.crop.h : S.dispH;
  const short = Math.min(w, h);
  const opts = [`<option value="">Original${w && h ? ` (${w}×${h})` : ''}</option>`];
  for (const r of RES_STEPS) {
    if (r >= short - 1) continue;
    const f = r / short;
    const ow = Math.max(2, Math.round((w * f) / 2) * 2), oh = Math.max(2, Math.round((h * f) / 2) * 2);
    opts.push(`<option value="${r}">${r}p (${ow}×${oh})</option>`);
  }
  sel.innerHTML = opts.join('');
  sel.value = [...sel.options].some((o) => o.value === prev) ? prev : '';
  const noVideo = !S.file || S.vtrack == null || S.audio === 'only';
  sel.disabled = noVideo;
  el.quality.disabled = noVideo;
}

// ------------------------------------------------------------------ saving
const OPFS_PREFIX = 'msnip-out-';
async function cleanupOpfs() {
  try {
    const root = await navigator.storage.getDirectory();
    for await (const [name] of root.entries()) if (name.startsWith(OPFS_PREFIX)) await root.removeEntry(name).catch(() => {});
  } catch {}
}
cleanupOpfs();

let exportId = 0;
let exportCallId = 0;
const memBlobs = new Map(); // in-memory results (fallback when no file system is available)
el.saveBtn.addEventListener('click', save);
async function save() {
  if (!S.file || !S.planOk || S.exporting) return;
  const name = outputName();
  let target;
  if (window.showSaveFilePicker) {
    try {
      const types = S.ext === 'm4a'
        ? [{ description: 'Audio', accept: { 'audio/mp4': ['.m4a'] } }]
        : S.ext === 'mov' ? [{ description: 'QuickTime movie', accept: { 'video/quicktime': ['.mov'] } }]
        : [{ description: 'MP4 video', accept: { 'video/mp4': ['.mp4'] } }];
      const handle = await window.showSaveFilePicker({ suggestedName: name, types });
      target = { kind: 'handle', handle };
    } catch (e) {
      if (e.name === 'AbortError') return;
      target = null;
    }
  }
  if (!target) {
    await cleanupOpfs();
    target = { kind: 'opfs', name: OPFS_PREFIX + Date.now() + '.' + S.ext };
  }
  return runExport(target, name);
}

async function runExport(target, name) {
  S.exporting = true;
  el.saveBtn.disabled = true;
  el.saveLabel.textContent = 'Saving…';
  el.progress.hidden = false;
  el.progBar.style.width = '0%';
  el.progText.textContent = 'Starting…';
  if (!el.video.paused) el.video.pause();
  try {
    exportCallId = nextId;
    const r = await call('export', { settings: settings(), target }, (m) => {
      if (m.type !== 'progress') return;
      el.progBar.style.width = (m.frac * 100).toFixed(1) + '%';
      el.progText.textContent = `${m.label} · ${(m.frac * 100).toFixed(0)}% · ${m.elapsed.toFixed(1)} s`;
    });
    exportId++;
    if (r.target === 'memory') memBlobs.set(r.name, r.blob);
    if (r.target === 'memory' && !window.__msnipTest) {
      const url = URL.createObjectURL(r.blob);
      const a = document.createElement('a');
      a.href = url; a.download = name; document.body.appendChild(a); a.click(); a.remove();
      setTimeout(() => { URL.revokeObjectURL(url); memBlobs.delete(r.name); }, 120000);
    }
    if (r.target === 'opfs' && !window.__msnipTest) {
      const root = await navigator.storage.getDirectory();
      const f = await (await root.getFileHandle(r.name)).getFile();
      const url = URL.createObjectURL(f);
      const a = document.createElement('a');
      a.href = url; a.download = name; document.body.appendChild(a); a.click(); a.remove();
      setTimeout(() => URL.revokeObjectURL(url), 120000);
    }
    el.progBar.style.width = '100%';
    toast(`Saved ${name} · ${fmtBytes(r.size)} in ${r.seconds.toFixed(1)} s${r.fellBack ? ' (the chosen location could not be written; downloaded instead)' : ''}`);
    return r;
  } catch (e) {
    if (e.cancelled) toast('Save cancelled.');
    else toast('Save failed: ' + e.message, true, 9000);
    if (window.__msnipTest) throw e;
  } finally {
    S.exporting = false;
    el.saveLabel.textContent = 'Save';
    el.saveBtn.disabled = !S.planOk;
    setTimeout(() => { if (!S.exporting) el.progress.hidden = true; }, 1500);
  }
}
el.cancelBtn.addEventListener('click', () => {
  if (!S.exporting) return;
  el.progText.textContent = 'Cancelling…';
  worker.postMessage({ type: 'cancel' });
  const id = exportCallId;
  setTimeout(() => { if (S.exporting && pending.has(id)) restartWorker(); }, 1500);
});

// ------------------------------------------------------------------ info panel
function renderInfo() {
  const i = S.info;
  const rows = (pairs) => '<table>' + pairs.filter((p) => p[1] !== undefined && p[1] !== null && p[1] !== '').map(([k, v]) => `<tr><td>${esc(k)}</td><td>${v}</td></tr>`).join('') + '</table>';
  let h = '<h3>File</h3>' + rows([
    ['Name', esc(S.file.name)],
    ['Size', `${fmtBytes(i.file_size)} (${i.file_size.toLocaleString()} bytes)`],
    ['Container', esc(i.format)],
    ['Brands', esc([i.major_brand, ...i.compatible_brands.filter((b) => b !== i.major_brand)].join(', '))],
    ['Duration', `${fmtTime(i.duration)} (${i.duration.toFixed(3)} s)`],
    ['Overall bitrate', fmtRate(i.overall_bitrate)],
    ['Created', i.creation_time_unix ? esc(new Date(i.creation_time_unix * 1000).toLocaleString()) : ''],
    ['Fast start', i.fast_start ? 'yes (index at the beginning)' : 'no (index at the end)'],
    ['Fragmented', i.fragmented ? 'yes' : ''],
    ...i.tags.map(([k, v]) => [k, esc(v)]),
  ]);
  for (const t of i.tracks) {
    const c = t.codec;
    const dec = t.kind === 'video' ? S.caps?.videoDecode : S.caps?.audioDecode?.find((a) => a.index === t.index)?.ok;
    const decTag = t.kind === 'other' ? '' : `<span class="tag ${dec ? 'ok' : 'no'}">${dec ? 'decodable' : 'no browser decoder'}</span>`;
    h += `<h3>Track ${t.id} · ${esc(t.kind)} ${decTag}</h3>`;
    const gop = t.sync_samples ? (t.samples / t.sync_samples) : 0;
    if (t.kind === 'video') {
      h += rows([
        ['Codec', esc(c.name)],
        ['Codec string', c.webcodecs ? `<span class="mono">${esc(c.webcodecs)}</span>` : esc(c.fourcc)],
        ['Coded size', `${c.width} × ${c.height}`],
        ['Display size', `${Math.round(t.display_width)} × ${Math.round(t.display_height)}`],
        ['Rotation', t.rotation ? `${t.rotation}° clockwise` : ''],
        ['Pixel aspect', c.pasp && c.pasp[0] !== c.pasp[1] ? `${c.pasp[0]}:${c.pasp[1]}` : ''],
        ['Frame rate', `${t.fps.toFixed(3)} fps${t.vfr ? ' (variable)' : ''}`],
        ['Frames', t.samples.toLocaleString()],
        ['Keyframes', `${t.sync_samples.toLocaleString()}${gop ? ` (every ${gop.toFixed(1)} frames)` : ''}`],
        ['Bit depth', c.bit_depth ? `${c.bit_depth}-bit` : ''],
        ['Chroma', esc(c.chroma || '')],
        ['Color', esc(c.color || '')],
        ['Full range', c.full_range === null || c.full_range === undefined ? '' : (c.full_range ? 'yes' : 'no')],
        ['HDR', esc(c.hdr || '')],
        ['Bitrate', fmtRate(t.bitrate)],
        ['Stream size', fmtBytes(t.bytes)],
        ['Duration', `${t.duration.toFixed(3)} s`],
        ['Starts at', t.start ? `${t.start.toFixed(3)} s` : ''],
        ['Timescale', String(t.timescale)],
        ['Language', t.language !== 'und' ? esc(t.language) : ''],
        ['Handler', esc(t.handler_name)],
        ...c.details.map(([k, v]) => [k, esc(v)]),
      ]);
    } else if (t.kind === 'audio') {
      h += rows([
        ['Codec', esc(c.name)],
        ['Codec string', c.webcodecs ? `<span class="mono">${esc(c.webcodecs)}</span>` : esc(c.fourcc)],
        ['Channels', String(c.channels)],
        ['Sample rate', `${c.sample_rate.toLocaleString()} Hz`],
        ['Sample size', c.pcm ? `${c.pcm.bits}-bit${c.pcm.float ? ' float' : ''}` : ''],
        ['Bitrate', fmtRate(t.bitrate)],
        ['Stream size', fmtBytes(t.bytes)],
        ['Duration', `${t.duration.toFixed(3)} s`],
        ['Starts at', t.start ? `${t.start.toFixed(3)} s` : ''],
        ['Language', t.language !== 'und' ? esc(t.language) : ''],
        ['Handler', esc(t.handler_name)],
        ['Enabled', t.enabled ? '' : 'no'],
      ]);
    } else {
      h += rows([['Type', esc(c.name)], ['Handler', esc(t.handler_name)], ['Note', 'not included in the output']]);
    }
  }
  if (i.warnings.length) h += '<h3>Warnings</h3>' + i.warnings.map((w) => `<p class="warn">${esc(w)}</p>`).join('');
  el.infoBody.innerHTML = h;
  el.infoCard.open = true;
}

// ------------------------------------------------------------------ keyboard
window.addEventListener('keydown', (e) => {
  if (!S.file || e.metaKey || e.ctrlKey || e.altKey) return;
  const tag = document.activeElement?.tagName;
  if (tag === 'INPUT' || tag === 'SELECT' || tag === 'TEXTAREA') return;
  const k = e.key;
  if (k === ' ') { e.preventDefault(); togglePlay(); }
  else if (k === 'ArrowLeft') { e.preventDefault(); seekFrame(frameIndexAt(now()) - (e.shiftKey ? 10 : 1)); }
  else if (k === 'ArrowRight') { e.preventDefault(); seekFrame(frameIndexAt(now()) + (e.shiftKey ? 10 : 1)); }
  else if (k === 'i' || k === 'I') el.setIn.click();
  else if (k === 'o' || k === 'O') el.setOut.click();
  else if (k === 'Home') el.toIn.click();
  else if (k === 'End') el.toOut.click();
  else if (k === 'c' || k === 'C') { el.cropOn.click(); }
});

// ------------------------------------------------------------------ test hook
// Enabled with ?test: lets automated tests export into the origin-private
// file system and read the result back.
if (new URLSearchParams(location.search).has('test')) {
  window.__msnipTest = {
    state: S,
    openFile,
    set(opts) {
      if (opts.start !== undefined) S.inT = opts.start;
      if (opts.end !== undefined) S.outT = opts.end;
      if (opts.speed !== undefined) setSpeed(opts.speed);
      if (opts.audio !== undefined) S.audio = opts.audio;
      if (opts.crop !== undefined) { S.cropOn = !!opts.crop; S.crop = opts.crop; }
      syncControls();
      if (opts.overlays !== undefined) { S.overlays = opts.overlays.map((o) => newOverlay(o)); renderTextList(); renderTextLayer(); }
      if (opts.quality !== undefined) el.quality.value = String(opts.quality);
      if (opts.resolution !== undefined) el.resolution.value = opts.resolution ? String(opts.resolution) : '';
      return plan().then(() => ({ summary: S.summary, ok: S.planOk, error: el.planError.hidden ? null : el.planError.textContent, estimate: currentEstimate(), resolutionOptions: [...el.resolution.options].map((o) => o.value) }));
    },
    async export() {
      const name = OPFS_PREFIX + Date.now() + '.' + S.ext;
      const r = await runExport({ kind: 'opfs', name }, outputName());
      return { name: r.target === 'memory' ? r.name : name, size: r.size, seconds: r.seconds, summary: r.summary, target: r.target };
    },
    // Starts an export, clicks Cancel after `afterMs`, resolves with the outcome.
    async exportAndCancel(afterMs) {
      const name = OPFS_PREFIX + Date.now() + '.' + S.ext;
      const t0 = performance.now();
      const run = runExport({ kind: 'opfs', name }, outputName()).then(() => 'finished', (e) => (e.cancelled ? 'cancelled' : 'error: ' + e.message));
      await new Promise((r) => setTimeout(r, afterMs));
      el.cancelBtn.click();
      const outcome = await run;
      return { outcome, ms: performance.now() - t0 - afterMs };
    },
    // Exercises the File System Access writer (the Chrome "Save as" path)
    // with an OPFS file handle.
    async exportHandle() {
      const name = OPFS_PREFIX + 'h' + Date.now() + '.' + S.ext;
      const root = await navigator.storage.getDirectory();
      const handle = await root.getFileHandle(name, { create: true });
      const r = await runExport({ kind: 'handle', handle }, outputName());
      return { name: r.target === 'handle' ? name : r.name, size: r.size, seconds: r.seconds, summary: r.summary, target: r.target, fellBack: r.fellBack };
    },
    async read(name, off, len) {
      const f = memBlobs.has(name) ? memBlobs.get(name) : await (await (await navigator.storage.getDirectory()).getFileHandle(name)).getFile();
      const buf = new Uint8Array(await f.slice(off, off + len).arrayBuffer());
      let s = '';
      for (let i = 0; i < buf.length; i += 0x8000) s += String.fromCharCode.apply(null, buf.subarray(i, i + 0x8000));
      return btoa(s);
    },
    async remove(name) {
      if (memBlobs.delete(name)) return;
      const root = await navigator.storage.getDirectory(); await root.removeEntry(name);
    },
    thumbsDrawn: () => thumbSlots.filter(Boolean).length,
  };
}
