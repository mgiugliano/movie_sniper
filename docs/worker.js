// Movie Sniper worker: owns the Rust/WASM core, reads the file lazily with
// FileReaderSync (never loading it whole), drives WebCodecs for thumbnails and
// re-encoding, and streams the output to disk.

import init, { Session, Stretch, Resample, pcm_decode, opus_preskip } from './pkg/msnip_core.js';
import { videoBitrate, audioBitrate, outputFps } from './policy.js';
import { drawOverlay, displayToOutput, overlayActive } from './overlay.js';

let file = null;
let sess = null;
let info = null;
let cancelled = false;
const reader = new FileReaderSync();

// Called synchronously from Rust: fill `buf` with file bytes at `offset`.
self.msReadAt = (offset, buf) => {
  const ab = reader.readAsArrayBuffer(file.slice(offset, offset + buf.length));
  if (ab.byteLength !== buf.length) throw new Error('short read');
  buf.set(new Uint8Array(ab));
};

// The single-file (offline) build embeds the WebAssembly bytes.
const ready = init(self.__MSNIP_WASM ? { module_or_path: self.__MSNIP_WASM } : undefined);

function post(msg, transfer) { self.postMessage(msg, transfer || []); }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

let thumbGen = 0; // latest thumbnail request; older runs stop early
self.onmessage = async (ev) => {
  const m = ev.data;
  if (m.type === 'thumbs') thumbGen = m.gen;
  if (m.type === 'open') thumbGen = -1; // stop thumbnail runs of the previous file
  try {
    await ready;
    switch (m.type) {
      case 'open': return await openFile(m);
      case 'thumbs': return await makeThumbs(m);
      case 'frameAt': return await frameAt(m);
      case 'plan': return planOnly(m);
      case 'export': cancelled = false; cancelSignal = makeCancelSignal(); return await doExport(m);
      case 'cancel': cancelled = true; cancelSignal.fire(); return;
    }
  } catch (e) {
    post({ type: 'error', id: m.id, req: m.type, message: errMsg(e) });
  }
};

function errMsg(e) {
  if (!e) return 'unknown error';
  if (typeof e === 'string') return e;
  return e.message || String(e);
}

// --------------------------------------------------------------------- open
async function openFile(m) {
  if (sess) { sess.free(); sess = null; }
  file = m.file;
  const t0 = performance.now();
  sess = new Session(file.size);
  info = JSON.parse(sess.info_json());
  const v = info.video_track;
  let frameTimes = null, keyframes = null;
  if (v != null) {
    frameTimes = sess.frame_times(v);
    keyframes = sess.keyframes(v);
  }
  const caps = await probeCaps();
  post({ type: 'opened', id: m.id, info, frameTimes, keyframes, caps, ms: performance.now() - t0 },
    [frameTimes?.buffer, keyframes?.buffer].filter(Boolean));
}

async function probeCaps() {
  const out = { videoDecode: null, audioDecode: [] };
  const v = info.video_track;
  if (v != null) {
    const t = info.tracks[v];
    out.videoDecode = !!(t.codec.webcodecs && await videoDecodable(v));
  }
  for (const t of info.tracks) {
    if (t.kind !== 'audio') continue;
    let ok = !!t.codec.pcm;
    if (!ok && t.codec.webcodecs && typeof AudioDecoder !== 'undefined') {
      try {
        const cfg = audioDecoderConfig(t.index);
        ok = (await AudioDecoder.isConfigSupported(cfg)).supported;
      } catch { ok = false; }
    }
    out.audioDecode.push({ index: t.index, ok });
  }
  return out;
}

function videoDecoderConfig(track) {
  const t = info.tracks[track];
  const cfg = { codec: t.codec.webcodecs, codedWidth: t.codec.width, codedHeight: t.codec.height };
  const d = sess.description(track);
  if (d && !/^(vp09|vp8|av01)/.test(t.codec.webcodecs)) cfg.description = d;
  return cfg;
}

async function videoDecodable(track) {
  if (typeof VideoDecoder === 'undefined') return false;
  try { return (await VideoDecoder.isConfigSupported(videoDecoderConfig(track))).supported; }
  catch { return false; }
}

function audioDecoderConfig(track) {
  const t = info.tracks[track];
  const cfg = { codec: t.codec.webcodecs, sampleRate: t.codec.sample_rate, numberOfChannels: t.codec.channels };
  const d = sess.description(track);
  if (d) cfg.description = d;
  return cfg;
}

// --------------------------------------------------------------- thumbnails
function drawRotated(frame, rotation, h) {
  const fw = frame.displayWidth, fh = frame.displayHeight;
  const rot = ((rotation % 360) + 360) % 360;
  const sideways = rot === 90 || rot === 270;
  const outH = h;
  const outW = Math.max(1, Math.round(h * (sideways ? fh / fw : fw / fh)));
  const c = new OffscreenCanvas(outW, outH);
  const g = c.getContext('2d');
  g.translate(outW / 2, outH / 2);
  g.rotate(rot * Math.PI / 180);
  const dw = sideways ? outH : outW, dh = sideways ? outW : outH;
  g.drawImage(frame, -dw / 2, -dh / 2, dw, dh);
  return c.transferToImageBitmap();
}

function chunkFor(track, idx, meta, base) {
  const o = (idx - base) * 5;
  return new EncodedVideoChunk({
    type: meta[o + 2] ? 'key' : 'delta',
    timestamp: Math.round(meta[o]),
    duration: Math.round(meta[o + 1]),
    data: sess.read_sample(track, idx),
  });
}

async function makeThumbs(m) {
  const v = info.video_track;
  if (v == null) return post({ type: 'thumbsDone', id: m.id });
  const t = info.tracks[v];
  const kf = sess.keyframes(v); // [t, idx, ...]
  const nk = kf.length / 2;
  if (!nk || !(await videoDecodable(v))) return post({ type: 'thumbsDone', id: m.id, unsupported: true });
  // Pick evenly spaced keyframes (unique).
  const picks = [];
  const used = new Set();
  for (let i = 0; i < m.count; i++) {
    const target = info.duration * (i + 0.5) / m.count;
    let lo = 0, hi = nk - 1;
    while (lo < hi) { const mid = (lo + hi + 1) >> 1; if (kf[mid * 2] <= target) lo = mid; else hi = mid - 1; }
    if (!used.has(lo)) { used.add(lo); picks.push({ slot: i, t: kf[lo * 2], idx: kf[lo * 2 + 1] }); }
  }
  let current = null;
  const dec = new VideoDecoder({
    output: (frame) => {
      const p = current;
      try {
        if (p) {
          const bmp = drawRotated(frame, t.rotation, m.height);
          post({ type: 'thumb', id: m.id, slot: p.slot, t: p.t, bitmap: bmp }, [bmp]);
          p.done = true;
        }
      } catch (e) { post({ type: 'log', text: 'thumbnail draw failed: ' + errMsg(e) }); }
      finally { frame.close(); }
    },
    error: (e) => post({ type: 'log', text: 'thumbnail decoder error: ' + errMsg(e) }),
  });
  dec.configure(videoDecoderConfig(v));
  const mySess = sess;
  for (const p of picks) {
    if (m.gen !== thumbGen || sess !== mySess) break;
    current = p;
    const meta = sess.sample_meta(v, p.idx, p.idx);
    try {
      dec.decode(chunkFor(v, p.idx, meta, p.idx));
      await dec.flush();
    } catch (e) {
      // Some decoders need more than one frame; skip this thumbnail.
      post({ type: 'log', text: 'thumbnail decode failed: ' + errMsg(e) });
      if (dec.state === 'closed') break;
    }
  }
  if (dec.state !== 'closed') dec.close();
  post({ type: 'thumbsDone', id: m.id });
}

// Decodes the frame displayed at time t (fallback preview when <video> can't play).
async function frameAt(m) {
  const v = info.video_track;
  if (v == null || !(await videoDecodable(v))) return post({ type: 'frame', id: m.id, bitmap: null });
  const kf = sess.keyframes(v);
  const nk = kf.length / 2;
  let lo = 0, hi = nk - 1;
  while (lo < hi) { const mid = (lo + hi + 1) >> 1; if (kf[mid * 2] <= m.t) lo = mid; else hi = mid - 1; }
  const start = kf[lo * 2 + 1];
  const t = info.tracks[v];
  const total = t.samples;
  let best = null;
  const dec = new VideoDecoder({
    output: (f) => {
      const pt = f.timestamp / 1e6;
      if (pt <= m.t + 1e-6 && (!best || pt >= best.pt)) { best?.frame.close(); best = { pt, frame: f }; }
      else f.close();
    },
    error: () => {},
  });
  dec.configure(videoDecoderConfig(v));
  const last = Math.min(total - 1, start + 600);
  const meta = sess.sample_meta(v, start, last);
  for (let i = start; i <= last; i++) {
    const o = (i - start) * 5;
    if (i > start && meta[o + 2] && meta[o] / 1e6 > m.t) break;
    dec.decode(chunkFor(v, i, meta, start));
    if (meta[o] / 1e6 > m.t + 1.0) break;
  }
  try { await dec.flush(); } catch {}
  dec.close();
  let bmp = null;
  if (best) { bmp = drawRotated(best.frame, t.rotation, Math.min(1080, best.frame.displayHeight)); best.frame.close(); }
  post({ type: 'frame', id: m.id, bitmap: bmp }, bmp ? [bmp] : []);
}

// ------------------------------------------------------------------ planning
function planOnly(m) {
  let job = null;
  try {
    job = sess.export(JSON.stringify(m.settings));
    post({ type: 'planned', id: m.id, summary: JSON.parse(job.summary_json()) });
  } finally { job?.free(); }
}

// -------------------------------------------------------------------- output
class HandleWriter {
  constructor(handle) { this.handle = handle; }
  async open() { this.w = await this.handle.createWritable(); }
  async write(u8) { if (u8.byteLength) await this.w.write(u8); }
  async writeAt(pos, u8) { await this.w.write({ type: 'write', position: pos, data: u8 }); }
  async close() { await this.w.close(); }
  async abort() { try { await this.w.abort(); } catch {} }
}

class OpfsWriter {
  constructor(name) { this.name = name; this.pos = 0; }
  async open() {
    const root = await navigator.storage.getDirectory();
    const fh = await root.getFileHandle(this.name, { create: true });
    this.h = await fh.createSyncAccessHandle();
    this.h.truncate(0);
  }
  async write(u8) {
    let off = 0;
    while (off < u8.byteLength) {
      const n = this.h.write(u8.subarray(off), { at: this.pos });
      if (n <= 0) throw new Error('write failed (disk full?)');
      off += n; this.pos += n;
    }
  }
  async writeAt(pos, u8) { this.h.write(u8, { at: pos }); }
  async close() { this.h.flush(); this.h.close(); }
  async abort() {
    try { this.h.close(); } catch {}
    try { const root = await navigator.storage.getDirectory(); await root.removeEntry(this.name); } catch {}
  }
}

// Last resort (e.g. Firefox/Safari on a page opened from file://, where the
// private file system is unavailable): build the file in memory as a Blob.
class MemWriter {
  constructor() { this.parts = []; this.pos = 0; }
  async open() {}
  async write(u8) { if (u8.byteLength) { this.parts.push(u8); this.pos += u8.byteLength; } }
  async writeAt(pos, u8) {
    let base = 0;
    for (const part of this.parts) {
      const end = base + part.byteLength;
      for (let i = 0; i < u8.byteLength; i++) {
        const p = pos + i;
        if (p >= base && p < end) part[p - base] = u8[i];
      }
      base = end;
      if (base >= pos + u8.byteLength) break;
    }
  }
  async close() { this.blob = new Blob(this.parts, { type: 'application/octet-stream' }); this.parts = []; }
  async abort() { this.parts = []; }
}

class Progress {
  constructor(id, weights) { this.id = id; this.w = weights; this.v = {}; this.last = 0; this.t0 = performance.now(); }
  set(phase, frac, label, force = false) {
    this.v[phase] = Math.min(1, Math.max(0, frac));
    const now = performance.now();
    if (!force && now - this.last < 100 && frac < 1) return;
    this.last = now;
    let tot = 0, sum = 0;
    for (const k in this.w) { tot += this.w[k]; sum += this.w[k] * (this.v[k] || 0); }
    post({ type: 'progress', id: this.id, frac: tot ? sum / tot : 0, label, elapsed: (now - this.t0) / 1000 });
  }
}

function checkCancel() { if (cancelled) throw new Error('cancelled'); }

// A promise that rejects when the user cancels; every long wait races with it
// so a codec that never answers cannot block cancellation.
function makeCancelSignal() {
  let fire;
  const promise = new Promise((_, reject) => { fire = () => reject(new Error('cancelled')); });
  promise.catch(() => {});
  return { promise, fire };
}
let cancelSignal = makeCancelSignal();
function cancellable(p) { return Promise.race([p, cancelSignal.promise]); }
function withTimeout(p, ms, what) {
  let t;
  return Promise.race([p, cancelSignal.promise, new Promise((_, rej) => { t = setTimeout(() => rej(new Error(what + ' did not respond')), ms); })]).finally(() => clearTimeout(t));
}

// Waits while `busy()` is true, so the codec queues stay short. Never waits
// forever: some encoders (seen in Safari) hold output until flush(), so if
// nothing moves for `stallMs` we stop waiting and keep feeding.
// Returns true if it gave up because nothing moved: the caller then stops
// throttling on that encoder's queue for the rest of the job.
async function backpressure(busy, progress, onTick, stallMs = 300) {
  let last = progress(), since = performance.now();
  while (busy()) {
    checkCancel();
    await sleep(1);
    if (onTick) await onTick();
    const v = progress();
    if (v !== last) { last = v; since = performance.now(); }
    else if (performance.now() - since > stallMs) return true;
  }
  return false;
}

// Executes queued write operations from the Rust export job.
async function drainOps(job, writer, external, prog, copyTotal, copied) {
  for (;;) {
    const k = job.next_op();
    if (k === 0) return copied;
    if (k === 1) await writer.write(job.op_bytes());
    else if (k === 2) {
      const src = job.op_src(), len = job.op_len();
      const CH = 16 << 20;
      for (let off = 0; off < len; off += CH) {
        checkCancel();
        const n = Math.min(CH, len - off);
        const ab = reader.readAsArrayBuffer(file.slice(src + off, src + off + n));
        await writer.write(new Uint8Array(ab));
        copied += n;
        if (prog && copyTotal) prog.set('copy', copied / copyTotal, 'Copying');
      }
    } else if (k === 3) await writer.writeAt(job.op_pos(), job.op_bytes());
    else if (k === 4) {
      if (!external) throw new Error('internal: unexpected external op');
      await writer.write(external);
      external = null;
    }
  }
}

// Test-only codec simulations (enabled by the ?test page hook):
//  'hold': encoders keep all output until flush() and report a full queue,
//          like some Safari versions; 'hang': encoder flush() never resolves.
const RealAudioEncoder = self.AudioEncoder, RealVideoEncoder = self.VideoEncoder;
function simulateCodecs(mode) {
  if (!RealAudioEncoder) return;
  const wrap = (Real) => class extends Real {
    constructor(init) {
      const held = [];
      super({ output: (c, md) => (mode === 'hold' ? held.push([c, md]) : init.output(c, md)), error: init.error });
      this._held = held; this._out = init.output;
    }
    get encodeQueueSize() { return mode === 'hold' ? 1000 : super.encodeQueueSize; }
    async flush() {
      if (mode === 'hang') return new Promise(() => {});
      await super.flush();
      for (const [c, md] of this._held.splice(0)) this._out(c, md);
    }
  };
  self.AudioEncoder = mode ? wrap(RealAudioEncoder) : RealAudioEncoder;
  self.VideoEncoder = mode ? wrap(RealVideoEncoder) : RealVideoEncoder;
}

async function doExport(m) {
  const settings = m.settings;
  simulateCodecs(settings.simulate || null);
  const job = sess.export(JSON.stringify(settings));
  const summary = JSON.parse(job.summary_json());
  summary.quality = settings.quality in { high: 1, balanced: 1, small: 1 } ? settings.quality : 'high';
  summary.overlays = (Array.isArray(settings.overlays) ? settings.overlays : []).filter((o) => String(o.text ?? '').trim() !== '');
  let writer = m.target.kind === 'handle' ? new HandleWriter(m.target.handle) : new OpfsWriter(m.target.name);
  let target = m.target.kind, outName = m.target.name;
  const hasVideoJob = summary.jobs.some((j) => j.kind === 'video');
  const audioJobs = summary.jobs.filter((j) => j.kind === 'audio');
  const weights = { copy: Math.max(1, summary.copy_bytes / 50e6) };
  for (const a of audioJobs) weights['a' + a.out] = Math.max(1, summary.duration / 20);
  if (hasVideoJob) weights.video = Math.max(1, summary.duration * 2);
  const prog = new Progress(m.id, weights);
  const t0 = performance.now();
  let opened = false;
  try {
    // 1. Encoded audio is produced first and held in memory (small).
    for (const a of audioJobs) { checkCancel(); await encodeAudio(a, job, summary, prog); }
    try {
      await writer.open();
    } catch (e) {
      // The chosen file could not be opened for writing: fall back to the
      // browser's private storage, then to memory; both end with a download.
      try {
        if (target !== 'handle') throw e;
        outName = 'msnip-out-' + Date.now() + '.' + summary.ext;
        writer = new OpfsWriter(outName);
        target = 'opfs';
        await writer.open();
      } catch {
        writer = new MemWriter();
        target = 'memory';
        outName = 'mem:' + Date.now();
        await writer.open();
      }
    }
    opened = true;
    let copied = 0;
    if (!hasVideoJob) {
      job.plan();
      copied = await drainOps(job, writer, null, prog, summary.copy_bytes, 0);
    } else {
      job.stream_begin();
      const vj = summary.jobs.find((j) => j.kind === 'video');
      await encodeVideo(vj, job, summary, writer, prog);
      job.stream_finish();
      await drainOps(job, writer, null, null, 0, 0);
    }
    const size = job.output_size();
    await writer.close();
    prog.set('copy', 1, 'Done');
    post({ type: 'exported', id: m.id, size, seconds: (performance.now() - t0) / 1000, summary, target, name: outName, fellBack: target !== m.target.kind, blob: writer.blob || null });
  } catch (e) {
    if (opened) await writer.abort();
    const msg = errMsg(e);
    post({ type: msg === 'cancelled' ? 'cancelled' : 'error', id: m.id, req: 'export', message: msg });
  } finally {
    job.free();
  }
}

// --------------------------------------------------------- audio re-encoding
async function pickAudioEncoder(channels, sr) {
  if (typeof AudioEncoder === 'undefined') throw new Error('this browser has no WebCodecs audio encoder');
  const chOpts = channels > 2 ? [channels, 2] : [channels];
  const cands = [];
  for (const ch of chOpts) {
    const br = audioBitrate(ch);
    if (sr === 44100 || sr === 48000) cands.push({ codec: 'mp4a.40.2', sampleRate: sr, numberOfChannels: ch, bitrate: br });
    cands.push({ codec: 'mp4a.40.2', sampleRate: 48000, numberOfChannels: ch, bitrate: br });
    cands.push({ codec: 'opus', sampleRate: 48000, numberOfChannels: ch, bitrate: Math.min(256000, 48000 * ch + 32000) });
  }
  for (const c of cands) {
    try { if ((await AudioEncoder.isConfigSupported(c)).supported) return c; } catch {}
  }
  throw new Error('no supported audio encoder (AAC or Opus) found in this browser');
}

function downmix(planar, frames, inCh, outCh) {
  if (inCh === outCh) return planar;
  const out = new Float32Array(frames * outCh);
  if (outCh === 1) {
    for (let c = 0; c < inCh; c++) for (let i = 0; i < frames; i++) out[i] += planar[c * frames + i] / inCh;
    return out;
  }
  // To stereo. 5.1 (L R C LFE Ls Rs) uses ITU coefficients; other layouts alternate L/R.
  const L = out.subarray(0, frames), R = out.subarray(frames, 2 * frames);
  const g = (c) => planar.subarray(c * frames, (c + 1) * frames);
  if (inCh === 1) { L.set(g(0)); R.set(g(0)); return out; }
  if (inCh === 6) {
    const a = 0.7071, n = 1 / (1 + a + a);
    const [l, r, c, , ls, rs] = [0, 1, 2, 3, 4, 5].map(g);
    for (let i = 0; i < frames; i++) { L[i] = (l[i] + a * c[i] + a * ls[i]) * n; R[i] = (r[i] + a * c[i] + a * rs[i]) * n; }
    return out;
  }
  const nl = Math.ceil(inCh / 2), nr = Math.floor(inCh / 2);
  for (let c = 0; c < inCh; c++) { const s = g(c); const d = c % 2 ? R : L; const k = c % 2 ? nr : nl; for (let i = 0; i < frames; i++) d[i] += s[i] / k; }
  return out;
}

// Measures the encoder's priming delay (in samples) by encoding an impulse and
// decoding it again. WebCodecs chunk timestamps do not report priming, and it
// differs between platforms (e.g. 2112 samples for AAC on macOS).
const delayCache = new Map();
async function measureEncoderDelay(enc) {
  const key = JSON.stringify(enc);
  if (delayCache.has(key)) return delayCache.get(key);
  const sr = enc.sampleRate, ch = enc.numberOfChannels, N = Math.round(sr * 0.5), at = Math.round(sr * 0.1);
  const chunks = [];
  let cfg = null;
  const e = new AudioEncoder({ output: (c, md) => { if (md?.decoderConfig) cfg = md.decoderConfig; const d = new Uint8Array(c.byteLength); c.copyTo(d); chunks.push({ ts: c.timestamp, dur: c.duration, d }); }, error: () => {} });
  e.configure(enc);
  const data = new Float32Array(N * ch);
  for (let c = 0; c < ch; c++) for (let i = 0; i < 24; i++) data[c * N + at + i] = 0.9;
  const ad = new AudioData({ format: 'f32-planar', sampleRate: sr, numberOfFrames: N, numberOfChannels: ch, timestamp: 0, data });
  e.encode(ad); ad.close();
  try { await withTimeout(e.flush(), 5000, 'the audio encoder'); } finally { if (e.state !== 'closed') e.close(); }
  let delay = 0;
  try {
    const out = [];
    const d = new AudioDecoder({ output: (a) => { const x = new Float32Array(a.numberOfFrames); a.copyTo(x, { planeIndex: 0, format: 'f32-planar' }); out.push(x); a.close(); }, error: () => {} });
    const dc = { codec: enc.codec, sampleRate: sr, numberOfChannels: ch };
    if (cfg?.description) dc.description = cfg.description;
    d.configure(dc);
    for (const c of chunks) d.decode(new EncodedAudioChunk({ type: 'key', timestamp: c.ts, duration: c.dur, data: c.d }));
    try { await withTimeout(d.flush(), 5000, 'the audio decoder'); } finally { if (d.state !== 'closed') d.close(); }
    let pos = 0, found = -1;
    for (const x of out) { const k = x.findIndex((v) => Math.abs(v) > 0.3); if (k >= 0) { found = pos + k; break; } pos += x.length; }
    if (found >= 0) delay = Math.max(0, found - at);
    // Allow for the small group delay of the codec filter bank.
    delay = Math.round(delay);
  } catch (err) { if (cancelled) throw err; delay = 0; }
  delayCache.set(key, delay);
  return delay;
}

async function encodeAudio(aj, job, summary, prog) {
  const t = info.tracks[aj.src];
  const inCh = aj.channels || 2;
  const inSr = aj.sample_rate;
  const speed = summary.speed;
  const s = summary.start, e = summary.end;
  const audioEnd = t.start + t.duration;
  const wantIn = Math.max(0, Math.round((Math.min(e, audioEnd) - s) * inSr));
  prog.set('a' + aj.out, 0, 'Preparing the audio encoder', true);
  const enc = await cancellable(pickAudioEncoder(inCh, inSr));
  const outCh = enc.numberOfChannels, outSr = enc.sampleRate;
  const resampler = outSr !== inSr ? new Resample(outCh, inSr, outSr) : null;
  // Opus: WebCodecs decoders apply the OpusHead pre-skip themselves, so the
  // calibration measures 0 and the pre-skip from the description is used.
  prog.set('a' + aj.out, 0, 'Calibrating the audio encoder', true);
  const calibrated = enc.codec === 'opus' ? 0 : await measureEncoderDelay(enc);
  const outTotal = Math.round(Math.round(wantIn * outSr / inSr) / speed);
  const stretch = new Stretch(outCh, outSr, speed);
  let configured = false;
  let failure = null;
  let audioOut = 0, audioDecoded = 0;
  let encHolds = false; // encoder that only emits on flush (seen in Safari)
  const encoder = new AudioEncoder({
    output: (chunk, md) => {
      try {
        if (!configured) {
          const desc = md?.decoderConfig?.description ? new Uint8Array(md.decoderConfig.description instanceof ArrayBuffer ? md.decoderConfig.description : md.decoderConfig.description.buffer.slice(md.decoderConfig.description.byteOffset, md.decoderConfig.description.byteOffset + md.decoderConfig.description.byteLength)) : undefined;
          let mediaTime = calibrated;
          if (enc.codec === 'opus') mediaTime = desc ? opus_preskip(desc) : 312;
          job.set_audio_config(aj.out, enc.codec, desc, outCh, outSr, enc.bitrate, mediaTime, outTotal / outSr);
          configured = true;
        }
        audioOut++;
        const buf = new Uint8Array(chunk.byteLength);
        chunk.copyTo(buf);
        job.add_audio(aj.out, buf, chunk.timestamp, chunk.duration ?? 0);
      } catch (err) { failure = err; }
    },
    error: (err) => { failure = err; },
  });
  encoder.configure(enc);
  let outFrames = 0;
  const pushOut = () => {
    const planar = stretch.take();
    const n = planar.length / outCh;
    if (!n) return;
    const ad = new AudioData({ format: 'f32-planar', sampleRate: outSr, numberOfFrames: n, numberOfChannels: outCh, timestamp: Math.round(outFrames / outSr * 1e6), data: planar });
    outFrames += n;
    encoder.encode(ad);
    ad.close();
  };
  const feed = (planar, frames) => {
    let p = downmix(planar, frames, inCh, outCh);
    let n = frames;
    if (resampler) { resampler.push(p, n); p = resampler.take(); n = p.length / outCh; }
    if (n) stretch.push(p, n);
    pushOut();
  };
  // Sample-accurate trimming: position (in input samples) relative to `s`.
  let pos = null;
  let fed = 0;
  const consume = (planar, frames, tsUs) => {
    const p0 = Math.round((tsUs / 1e6 - s) * inSr);
    if (pos === null || Math.abs(p0 - pos) > inSr * 0.05) pos = p0; // (re)anchor on gaps
    const a = Math.max(0, -pos), b = Math.min(frames, wantIn - pos);
    pos += frames;
    if (b <= a) return;
    const n = b - a;
    let sub;
    if (a === 0 && n === frames) sub = planar;
    else {
      sub = new Float32Array(n * inCh);
      for (let c = 0; c < inCh; c++) sub.set(planar.subarray(c * frames + a, c * frames + b), c * n);
    }
    fed += n;
    feed(sub, n);
  };
  const meta = sess.sample_meta(aj.src, aj.first, aj.last);
  const count = aj.last - aj.first + 1;
  if (aj.pcm) {
    for (let i = 0; i < count; i++) {
      checkCancel();
      const o = i * 5;
      const bytes = sess.read_sample(aj.src, aj.first + i);
      const planar = pcm_decode(bytes, aj.pcm.bits, aj.pcm.float, aj.pcm.big_endian, aj.pcm.signed, inCh);
      consume(planar, planar.length / inCh, meta[o]);
      if (failure) throw failure;
      if (!encHolds && await backpressure(() => encoder.encodeQueueSize > 16, () => audioOut)) encHolds = true;
      prog.set('a' + aj.out, i / count, 'Re-encoding audio');
    }
  } else {
    const decoded = [];
    const dec = new AudioDecoder({
      output: (ad) => { audioDecoded++; decoded.push(ad); },
      error: (err) => { failure = err; },
    });
    dec.configure(audioDecoderConfig(aj.src));
    const handle = () => {
      while (decoded.length) {
        const ad = decoded.shift();
        const frames = ad.numberOfFrames, ch = ad.numberOfChannels;
        const planar = new Float32Array(frames * inCh);
        for (let c = 0; c < inCh; c++) {
          const src = Math.min(c, ch - 1);
          ad.copyTo(planar.subarray(c * frames, (c + 1) * frames), { planeIndex: src, format: 'f32-planar' });
        }
        const ts = ad.timestamp;
        ad.close();
        consume(planar, frames, ts);
      }
    };
    for (let i = 0; i < count; i++) {
      checkCancel();
      const o = i * 5;
      dec.decode(new EncodedAudioChunk({ type: 'key', timestamp: Math.round(meta[o]), duration: Math.round(meta[o + 1]), data: sess.read_sample(aj.src, aj.first + i) }));
      if (await backpressure(() => dec.decodeQueueSize > 32 || (!encHolds && encoder.encodeQueueSize > 32), () => audioOut + audioDecoded, () => handle())) encHolds = true;
      handle();
      if (failure) throw failure;
      prog.set('a' + aj.out, i / count, 'Re-encoding audio');
    }
    await withTimeout(dec.flush(), 30000, 'the audio decoder');
    handle();
    dec.close();
  }
  // Pad with silence if the source audio ended early within the selection.
  if (fed < wantIn) {
    const missing = wantIn - fed;
    if (missing > 0) feed(new Float32Array(missing * inCh), missing);
  }
  if (resampler) { resampler.finish(); const p = resampler.take(); if (p.length) stretch.push(p, p.length / outCh); }
  stretch.finish();
  pushOut();
  prog.set('a' + aj.out, 0.99, 'Finishing the audio', true);
  await withTimeout(encoder.flush(), 60000, 'the audio encoder');
  encoder.close();
  stretch.free(); resampler?.free();
  if (failure) throw failure;
  if (!configured) throw new Error('the audio encoder produced no output');
  prog.set('a' + aj.out, 1, 'Re-encoding audio');
}

// --------------------------------------------------------- video re-encoding
const AVC_LEVELS = [[30, 1620, 40500], [31, 3600, 108000], [32, 5120, 216000], [40, 8192, 245760], [42, 8704, 522240], [50, 22080, 589824], [51, 36864, 983040], [52, 36864, 2073600], [60, 139264, 4177920], [61, 139264, 8355840], [62, 139264, 16711680]];

async function pickVideoEncoder(w, h, fps, bitrate) {
  if (typeof VideoEncoder === 'undefined') throw new Error('this browser has no WebCodecs video encoder');
  const mbs = Math.ceil(w / 16) * Math.ceil(h / 16);
  const levels = AVC_LEVELS.filter(([, fs, rate]) => mbs <= fs && mbs * fps <= rate);
  const cands = [];
  for (const [lv] of levels.slice(0, 3)) {
    const hex = lv.toString(16).padStart(2, '0');
    cands.push({ codec: 'avc1.6400' + hex, avc: { format: 'avc' } });
    cands.push({ codec: 'avc1.4d00' + hex, avc: { format: 'avc' } });
  }
  for (const l of [93, 120, 123, 150, 153, 156, 180]) cands.push({ codec: `hvc1.1.6.L${l}.B0`, hevc: { format: 'hevc' } });
  cands.push({ codec: 'vp09.00.40.08' }, { codec: 'vp09.00.50.08' }, { codec: 'av01.0.08M.08' }, { codec: 'av01.0.12M.08' });
  for (const c of cands) {
    const cfg = { ...c, width: w, height: h, bitrate, framerate: fps, bitrateMode: 'variable', latencyMode: 'quality', hardwareAcceleration: 'no-preference' };
    try { if ((await VideoEncoder.isConfigSupported(cfg)).supported) return cfg; } catch {}
  }
  throw new Error(`no video encoder supports ${w}×${h} in this browser`);
}

async function encodeVideo(vj, job, summary, writer, prog) {
  const t = info.tracks[vj.src];
  const s = summary.start, e = summary.end, speed = summary.speed;
  const w = vj.crop_w, h = vj.crop_h; // cropped region (coded pixels)
  const ow = vj.out_width || w, oh = vj.out_height || h; // encoded size
  const scaling = ow !== w || oh !== h;
  const overlays = summary.overlays || [];
  // Resizing and text both go through a GPU canvas.
  const useCanvas = scaling || overlays.length > 0;
  const srcFps = vj.fps || 30;
  const outFps = outputFps(vj, speed);
  const bitrate = videoBitrate(vj, summary.quality, speed);
  prog.set('video', 0, 'Preparing the video encoder', true);
  const cfg = await cancellable(pickVideoEncoder(ow, oh, outFps, bitrate));
  // Downscaling runs on the GPU through a 2D canvas.
  const canvas = useCanvas ? new OffscreenCanvas(ow, oh) : null;
  const ctx = canvas ? canvas.getContext('2d', { alpha: false }) : null;
  if (ctx) { ctx.imageSmoothingEnabled = true; ctx.imageSmoothingQuality = 'high'; }
  // Text is positioned in source display pixels; map them onto the encoded picture.
  const srcT = info.tracks[vj.src];
  const sideways = srcT.rotation === 90 || srcT.rotation === 270;
  const textM = displayToOutput({
    rotation: srcT.rotation,
    preW: sideways ? srcT.display_height : srcT.display_width,
    preH: sideways ? srcT.display_width : srcT.display_height,
    codedW: vj.coded_width, codedH: vj.coded_height,
    cropX: vj.crop_x, cropY: vj.crop_y, cropW: w, cropH: h, outW: ow, outH: oh,
  });
  const textScale = Math.hypot(textM[0], textM[1]);
  const pasp = t.codec.pasp || [1, 1];
  let configured = false;
  let failure = null;
  const outQ = [];
  const encoder = new VideoEncoder({
    output: (chunk, md) => {
      try {
        if (!configured) {
          const d = md?.decoderConfig?.description;
          const desc = d ? new Uint8Array(d instanceof ArrayBuffer ? d : d.buffer.slice(d.byteOffset, d.byteOffset + d.byteLength)) : undefined;
          job.set_video_config(vj.out, md?.decoderConfig?.codec || cfg.codec, desc, ow, oh, pasp[0], pasp[1], summary.duration);
          configured = true;
        }
        videoOut++;
        const buf = new Uint8Array(chunk.byteLength);
        chunk.copyTo(buf);
        outQ.push({ buf, ts: chunk.timestamp, dur: chunk.duration ?? Math.round(1e6 / outFps), key: chunk.type === 'key' });
      } catch (err) { failure = err; }
    },
    error: (err) => { failure = err; },
  });
  encoder.configure(cfg);
  const total = vj.last - vj.first + 1;
  let lastSlot = -1;
  let lastKeyUs = -Infinity;
  const frameDurUs = 1e6 / srcFps;
  // Frames are processed strictly in order through a promise chain:
  // copy the crop rectangle out of the decoded frame in its native pixel
  // layout (no format conversion), release the decoded frame, encode the copy.
  // Handing GPU-backed frames straight to some hardware encoders silently
  // changes the video range (limited -> full) without signaling it.
  let chain = Promise.resolve();
  let inFlight = 0, videoOut = 0, videoDecoded = 0;
  let encHolds = false; // encoder that only emits on flush (seen in Safari)
  const encodeOne = async (frame) => {
    try {
      const pt = frame.timestamp / 1e6;
      const dur = (frame.duration ?? frameDurUs) / 1e6;
      if (!(pt + dur > s + 1e-6 && pt < e - 1e-6)) return;
      const outT = Math.max(0, pt - s) / speed;
      if (speed > 1) {
        const slot = Math.floor(outT * outFps + 1e-6);
        if (slot <= lastSlot) return;
        lastSlot = slot;
      }
      const vr = frame.visibleRect || { x: 0, y: 0 };
      const rect = { x: vr.x + vj.crop_x, y: vr.y + vj.crop_y, width: w, height: h };
      const timestamp = Math.round(outT * 1e6);
      const duration = Math.round((speed > 1 ? 1 / outFps : dur / speed) * 1e6);
      let f2;
      if (useCanvas) {
        // drawImage addresses the frame in its visible/display coordinates.
        const kx = frame.displayWidth / (vr.width || frame.displayWidth);
        const ky = frame.displayHeight / (vr.height || frame.displayHeight);
        ctx.setTransform(1, 0, 0, 1, 0, 0);
        ctx.drawImage(frame, vj.crop_x * kx, vj.crop_y * ky, w * kx, h * ky, 0, 0, ow, oh);
        const active = overlays.filter((o) => overlayActive(o, pt));
        if (active.length) {
          ctx.setTransform(...textM);
          for (const o of active) drawOverlay(ctx, o, textScale);
          ctx.setTransform(1, 0, 0, 1, 0, 0);
        }
        f2 = new VideoFrame(canvas, { timestamp, duration });
      } else if (frame.format) {
        const buf = new Uint8Array(frame.allocationSize({ rect }));
        const layout = await frame.copyTo(buf, { rect });
        f2 = new VideoFrame(buf, {
          format: frame.format, codedWidth: w, codedHeight: h, layout, timestamp, duration,
          colorSpace: frame.colorSpace?.toJSON ? frame.colorSpace.toJSON() : undefined,
        });
      } else {
        // Opaque frame (no CPU-readable format): crop by reference.
        f2 = new VideoFrame(frame, { visibleRect: rect, timestamp, duration });
      }
      frame.close();
      frame = null;
      const key = timestamp - lastKeyUs >= 2e6;
      if (key) lastKeyUs = timestamp;
      encoder.encode(f2, { keyFrame: key });
      f2.close();
    } catch (err) { failure = err; }
    finally { frame?.close(); inFlight--; }
  };
  const decoder = new VideoDecoder({
    output: (frame) => {
      videoDecoded++;
      inFlight++;
      chain = chain.then(() => encodeOne(frame));
    },
    error: (err) => { failure = err; },
  });
  decoder.configure(videoDecoderConfig(vj.src));
  let copied = 0;
  const flushOut = async () => {
    while (outQ.length) {
      const c = outQ.shift();
      job.stream_video(vj.out, c.buf.byteLength, c.ts, c.dur, c.key);
      copied = await drainOps(job, writer, c.buf, null, 0, copied);
    }
  };
  const BATCH = 64;
  for (let b = vj.first; b <= vj.last; b += BATCH) {
    const bl = Math.min(vj.last, b + BATCH - 1);
    const meta = sess.sample_meta(vj.src, b, bl);
    for (let i = b; i <= bl; i++) {
      checkCancel();
      if (failure) throw failure;
      decoder.decode(chunkFor(vj.src, i, meta, b));
      if (await backpressure(() => !failure && (decoder.decodeQueueSize > 6 || (!encHolds && encoder.encodeQueueSize > 6) || inFlight > 6), () => videoOut + videoDecoded, flushOut)) encHolds = true;
      if (failure) throw failure;
      await flushOut();
      prog.set('video', (i - vj.first) / total, 'Re-encoding video');
    }
  }
  prog.set('video', 0.99, 'Finishing the video', true);
  await withTimeout(decoder.flush(), 60000, 'the video decoder');
  decoder.close();
  await cancellable(chain);
  await withTimeout(encoder.flush(), 120000, 'the video encoder');
  encoder.close();
  if (failure) throw failure;
  await flushOut();
  if (!configured) throw new Error('the video encoder produced no output');
  prog.set('video', 1, 'Re-encoding video');
}
