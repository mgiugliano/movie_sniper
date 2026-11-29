// End-to-end tests: runs the real app (served by the launcher binary) in
// headless Chrome, exports through the UI code path into OPFS, reads the result
// back and verifies it with ffprobe/ffmpeg.
//   node tests/e2e.mjs            (after ./build.sh and tests/gen_media.sh)
import puppeteer from 'puppeteer-core';
import { spawn, execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const media = path.join(root, 'tests/media');
const outDir = path.join(root, 'tests/out');
fs.mkdirSync(outDir, { recursive: true });
const CHROME = process.env.CHROME || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const PORT = 17399;
const only = process.argv[2];

// BASE=https://... runs the suite against a deployed copy instead of the launcher.
const BASE = process.env.BASE || `http://127.0.0.1:${PORT}/`;
const server = process.env.BASE ? null : spawn(path.join(root, 'target/release/movie-sniper'), ['--no-open', '--port', String(PORT)], { stdio: 'ignore' });
for (let i = 0; server; i++) { // wait until the launcher answers
  try { const r = await fetch(BASE); if (r.ok) break; } catch {}
  if (i > 50) throw new Error('app did not respond at ' + BASE);
  await new Promise((r) => setTimeout(r, 100));
}

const browser = await puppeteer.launch({ executablePath: CHROME, headless: true, args: ['--autoplay-policy=no-user-gesture-required', ...(process.env.CHROME_ARG ? [process.env.CHROME_ARG] : [])] });
const page = await browser.newPage();
const logs = [];
page.on('console', (m) => logs.push(`[${m.type()}] ${m.text()}`));
page.on('pageerror', (e) => logs.push(`[pageerror] ${e.message}`));
await page.setViewport({ width: 1400, height: 900 });
await page.goto(BASE + '?test', { waitUntil: 'load' });

const sh = (cmd, args) => execFileSync(cmd, args, { encoding: 'utf8', maxBuffer: 1 << 30 });
const probe = (f) => JSON.parse(sh('ffprobe', ['-v', 'error', '-show_entries', 'format=duration:stream=codec_type,codec_name,width,height,sample_rate,channels,start_time,duration,nb_frames:stream_side_data=rotation', '-of', 'json', f]));
function audioSamples(f) {
  const b = execFileSync('ffmpeg', ['-v', 'error', '-i', f, '-map', '0:a:0', '-f', 's16le', '-ac', '1', '-'], { maxBuffer: 1 << 30 });
  return new Int16Array(b.buffer, b.byteOffset, b.byteLength >> 1);
}
function domFreq(x, sr) { // zero-crossing frequency of the middle half
  const a = Math.floor(x.length / 4), b = Math.floor(x.length * 3 / 4);
  let zc = 0;
  for (let i = a + 1; i < b; i++) if (x[i - 1] <= 0 && x[i] > 0) zc++;
  return zc / ((b - a) / sr);
}
function videoFrames(f) {
  const out = sh('ffmpeg', ['-v', 'error', '-i', f, '-map', '0:v:0', '-f', 'framemd5', '-']);
  return out.split('\n').filter((l) => l && !l.startsWith('#')).length;
}
// Y-plane PSNR between source frames [first, first+n) cropped by ffmpeg and the
// first n output frames. Raw extraction with passthrough timing (no frame
// duplication); ffmpeg applies display rotation to both sides.
function rawYuv(file, vf, n) {
  const args = ['-v', 'error', '-i', file];
  if (vf) args.push('-vf', vf);
  args.push('-fps_mode', 'passthrough', '-frames:v', String(n), '-f', 'rawvideo', '-pix_fmt', 'yuv420p', '-');
  return execFileSync('ffmpeg', args, { maxBuffer: 1 << 30 });
}
// Compares the Y planes only (no colour conversion is involved).
function psnrFrames(src, out, first, crop, n = 20) {
  const [w, h, x, y] = crop;
  const a = rawYuv(src, `select=gte(n\\,${first}),crop=${w}:${h}:${x}:${y}`, n);
  const b = rawYuv(out, null, n);
  const F = w * h * 3 / 2;
  if (a.length !== b.length || a.length % F) return NaN;
  let se = 0, cnt = 0;
  for (let f = 0; f < a.length / F; f++) for (let i = 0; i < w * h; i++) { const d = a[f * F + i] - b[f * F + i]; se += d * d; cnt++; }
  return se === 0 ? 99 : 10 * Math.log10((255 * 255) / (se / cnt));
}

async function load(file) {
  const input = await page.$('#fileInput');
  await page.evaluate(() => { window.__msnipTest.state.info = null; });
  await input.uploadFile(path.join(media, file));
  await page.waitForFunction(() => window.__msnipTest.state.info && document.getElementById('busy').hidden, { timeout: 30000 });
  await page.waitForFunction(() => window.__msnipTest.thumbsDrawn() > 0 || window.__msnipTest.state.vtrack == null, { timeout: 30000 }).catch(() => {});
}
async function exportCase(name, file, opts, viaHandle = false) {
  await load(file);
  const plan = await page.evaluate((o) => window.__msnipTest.set(o), opts);
  if (!plan.ok) throw new Error('plan failed: ' + plan.error);
  const r = await page.evaluate((h) => (h ? window.__msnipTest.exportHandle() : window.__msnipTest.export()), viaHandle);
  r.estimate = plan.estimate;
  if (viaHandle && (r.target !== 'handle' || r.fellBack)) throw new Error('handle writer was not used (fell back to ' + r.target + ')');
  const ext = r.summary.ext;
  const dest = path.join(outDir, `e2e_${name}.${ext}`);
  const fd = fs.openSync(dest, 'w');
  const CH = 8 << 20;
  for (let off = 0; off < r.size; off += CH) {
    const b64 = await page.evaluate((n, o, l) => window.__msnipTest.read(n, o, l), r.name, off, Math.min(CH, r.size - off));
    fs.writeSync(fd, Buffer.from(b64, 'base64'));
  }
  fs.closeSync(fd);
  await page.evaluate((n) => window.__msnipTest.remove(n), r.name);
  return { dest, summary: r.summary, seconds: r.seconds, plan: plan.summary, estimate: r.estimate, size: r.size };
}

const results = [];
const FILE_MODE = BASE.startsWith('file:');
async function test(name, fn) {
  if (only && !name.includes(only)) return;
  if (FILE_MODE && name.startsWith('save-as path')) { console.log(`skip  ${name} (needs OPFS, unavailable on file://)`); return; }
  const t0 = Date.now();
  try {
    const notes = await Promise.race([fn(), new Promise((_, rej) => setTimeout(() => rej(new Error('timed out after 90 s')), 90000))]);
    results.push([name, 'ok', notes || '']);
    console.log(`ok    ${name} (${((Date.now() - t0) / 1000).toFixed(1)} s) ${notes || ''}`);
  } catch (e) {
    results.push([name, 'FAIL', e.message]);
    console.log(`FAIL  ${name}: ${e.message}`);
  }
}
function expect(cond, msg) { if (!cond) throw new Error(msg); }
const near = (a, b, tol) => Math.abs(a - b) <= tol;

await test('copy trim is byte-identical to the native CLI', async () => {
  const r = await exportCase('copy', 'h264_aac_faststart.mp4', { start: 3.3, end: 7.9, speed: 1, audio: 'keep', crop: null });
  expect(r.summary.jobs.length === 0, 'should be a copy');
  const cli = path.join(outDir, 'cli_copy.mp4');
  sh(path.join(root, 'target/release/msnip-cli'), ['cut', path.join(media, 'h264_aac_faststart.mp4'), cli, '3.3', '7.9', '1', 'keep']);
  const a = fs.readFileSync(r.dest), b = fs.readFileSync(cli);
  expect(a.equals(b), `bytes differ (${a.length} vs ${b.length})`);
  return `${a.length} bytes`;
});

await test('speed 2x with audio (WSOLA + AAC re-encode)', async () => {
  const r = await exportCase('speed2', 'h264_aac_faststart.mp4', { start: 2, end: 12, speed: 2, audio: 'keep', crop: null });
  const p = probe(r.dest);
  const v = p.streams.find((s) => s.codec_type === 'video'), a = p.streams.find((s) => s.codec_type === 'audio');
  expect(v && a, 'missing streams');
  expect(near(Number(p.format.duration), 5, 0.06), `duration ${p.format.duration}`);
  const x = audioSamples(r.dest);
  const sr = Number(a.sample_rate);
  expect(near(x.length / sr, 5, 0.03), `audio length ${x.length / sr}`);
  const f = domFreq(x, sr);
  expect(near(f, 440, 6), `pitch not preserved: ${f.toFixed(1)} Hz`);
  expect(videoFrames(r.dest) === 300, `video frames ${videoFrames(r.dest)} (expected all 300 source frames)`);
  return `audio ${a.codec_name} ${sr} Hz, ${f.toFixed(1)} Hz tone, start ${a.start_time}`;
});

await test('crop re-encode (H.264)', async () => {
  const crop = { x: 320, y: 120, w: 640, h: 360 };
  const r = await exportCase('crop', 'h264_aac_faststart.mp4', { start: 5, end: 9, speed: 1, audio: 'keep', crop, quality: 'high' });
  const p = probe(r.dest);
  const v = p.streams.find((s) => s.codec_type === 'video');
  expect(v.width === 640 && v.height === 360, `dims ${v.width}x${v.height}`);
  expect(near(Number(p.format.duration), 4, 0.06), `duration ${p.format.duration}`);
  const n = videoFrames(r.dest);
  expect(n === 120, `frames ${n}`);
  const db = psnrFrames(path.join(media, 'h264_aac_faststart.mp4'), r.dest, 150, [640, 360, 320, 120]);
  expect(db > 40, `PSNR vs source crop ${db}`);
  const a = p.streams.find((s) => s.codec_type === 'audio');
  expect(a && a.codec_name === 'aac', 'audio should be copied');
  return `${v.codec_name}, PSNR ${db.toFixed(1)} dB, ${r.seconds.toFixed(2)} s`;
});

await test('crop + speed 1.5 + mute', async () => {
  const r = await exportCase('cropspeed', 'h264_aac_faststart.mp4', { start: 0, end: 6, speed: 1.5, audio: 'mute', crop: { x: 0, y: 0, w: 720, h: 720 } });
  const p = probe(r.dest);
  const v = p.streams.find((s) => s.codec_type === 'video');
  expect(!p.streams.some((s) => s.codec_type === 'audio'), 'audio should be muted');
  expect(v.width === 720 && v.height === 720, `dims ${v.width}x${v.height}`);
  expect(near(Number(p.format.duration), 4, 0.06), `duration ${p.format.duration}`);
  return '';
});

await test('crop on rotated video keeps display orientation', async () => {
  // Display is 720x1280 (rotated). Crop the top half in display coordinates.
  const r = await exportCase('croprot', 'rotated90.mp4', { start: 1, end: 3, speed: 1, audio: 'keep', crop: { x: 0, y: 0, w: 720, h: 640 } });
  const p = probe(r.dest);
  const v = p.streams.find((s) => s.codec_type === 'video');
  const rot = v.side_data_list?.find((d) => 'rotation' in d)?.rotation;
  // Coded is landscape; displayed size after rotation must be 720 x 640.
  const dw = Math.abs(rot) === 90 ? v.height : v.width, dh = Math.abs(rot) === 90 ? v.width : v.height;
  expect(dw === 720 && dh === 640, `display ${dw}x${dh} (coded ${v.width}x${v.height}, rotation ${rot})`);
  // Compare against the source rendered with rotation applied, then cropped.
  const db = psnrFrames(path.join(media, 'rotated90.mp4'), r.dest, 30, [720, 640, 0, 0]);
  expect(db > 35, `PSNR ${db}`); // misalignment would give ~22-26 dB
  return `coded ${v.width}x${v.height}, rotation ${rot}, PSNR ${db.toFixed(1)} dB`;
});

await test('detach audio only (m4a, lossless)', async () => {
  const r = await exportCase('audioonly', 'h264_aac_faststart.mp4', { start: 1.5, end: 11.5, speed: 1, audio: 'only', crop: null });
  expect(r.summary.ext === 'm4a', 'ext ' + r.summary.ext);
  const p = probe(r.dest);
  expect(p.streams.length === 1 && p.streams[0].codec_type === 'audio', 'streams');
  const x = audioSamples(r.dest);
  expect(near(x.length / 48000, 10, 0.005), `length ${x.length / 48000}`);
  return '';
});

await test('PCM audio at 1.5x (PCM decode path)', async () => {
  const r = await exportCase('pcm15', 'pcm.mov', { start: 0, end: 9, speed: 1.5, audio: 'keep', crop: null });
  const p = probe(r.dest);
  const a = p.streams.find((s) => s.codec_type === 'audio');
  const x = audioSamples(r.dest);
  const sr = Number(a.sample_rate);
  expect(near(x.length / sr, 6, 0.03), `audio length ${x.length / sr}`);
  expect(near(domFreq(x, sr), 440, 6), `pitch ${domFreq(x, sr)}`);
  return `${a.codec_name}`;
});

await test('Opus audio at 0.5x', async () => {
  const r = await exportCase('opus05', 'opus.mp4', { start: 4, end: 8, speed: 0.5, audio: 'keep', crop: null });
  const p = probe(r.dest);
  const a = p.streams.find((s) => s.codec_type === 'audio');
  const x = audioSamples(r.dest);
  const sr = Number(a.sample_rate);
  expect(near(x.length / sr, 8, 0.03), `audio length ${x.length / sr}`);
  expect(near(domFreq(x, sr), 440, 6), `pitch ${domFreq(x, sr)}`);
  expect(near(Number(p.format.duration), 8, 0.06), `duration ${p.format.duration}`);
  return `${a.codec_name} start ${a.start_time}`;
});

await test('NTSC 23.976 + 44.1 kHz at 2x', async () => {
  const r = await exportCase('ntsc2', 'ntsc_44k.mp4', { start: 1, end: 11, speed: 2, audio: 'keep', crop: null });
  const p = probe(r.dest);
  const a = p.streams.find((s) => s.codec_type === 'audio');
  const x = audioSamples(r.dest);
  const sr = Number(a.sample_rate);
  const want = (r.summary.end - r.summary.start) / 2;
  expect(near(x.length / sr, want, 0.03), `audio length ${x.length / sr} vs ${want}`);
  expect(near(domFreq(x, sr), 300, 6), `pitch ${domFreq(x, sr)}`);
  return `${sr} Hz`;
});

await test('HEVC crop', async () => {
  const r = await exportCase('hevccrop', 'hevc_aac.mov', { start: 2, end: 5, speed: 1, audio: 'keep', crop: { x: 100, y: 100, w: 800, h: 450 } });
  const p = probe(r.dest);
  const v = p.streams.find((s) => s.codec_type === 'video');
  expect(v.width === 800 && v.height === 450, `dims ${v.width}x${v.height}`);
  expect(r.summary.ext === 'mov', 'container should stay mov');
  const db = psnrFrames(path.join(media, 'hevc_aac.mov'), r.dest, 60, [800, 450, 100, 100]);
  expect(db > 40, `PSNR ${db}`);
  return `${v.codec_name}, PSNR ${db.toFixed(1)} dB`;
});

await test('fragmented input copy', async () => {
  const r = await exportCase('frag', 'fragmented.mp4', { start: 4, end: 10, speed: 1, audio: 'keep', crop: null });
  const p = probe(r.dest);
  expect(near(Number(p.format.duration), 6, 0.08), `duration ${p.format.duration}`);
  expect(videoFrames(r.dest) === 180, `frames ${videoFrames(r.dest)}`);
  return '';
});

await test('save-as path (FileSystemWritableFileStream): copy', async () => {
  const r = await exportCase('handle_copy', 'h264_aac_faststart.mp4', { start: 3.3, end: 7.9, speed: 1, audio: 'keep', crop: null }, true);
  const a = fs.readFileSync(r.dest), b = fs.readFileSync(path.join(outDir, 'e2e_copy.mp4'));
  expect(a.equals(b), 'differs from the OPFS-writer output');
  return `${a.length} bytes, identical`;
});
await test('save-as path (FileSystemWritableFileStream): crop with mdat patch', async () => {
  const r = await exportCase('handle_crop', 'h264_aac_faststart.mp4', { start: 5, end: 9, speed: 1, audio: 'keep', crop: { x: 320, y: 120, w: 640, h: 360 }, quality: 'high' }, true);
  const p = probe(r.dest);
  expect(near(Number(p.format.duration), 4, 0.06), `duration ${p.format.duration}`);
  expect(videoFrames(r.dest) === 120, 'frames');
  const db = psnrFrames(path.join(media, 'h264_aac_faststart.mp4'), r.dest, 150, [640, 360, 320, 120]);
  expect(db > 40, `PSNR ${db}`);
  sh('ffmpeg', ['-v', 'error', '-xerror', '-i', r.dest, '-f', 'null', '-']);
  return `PSNR ${db.toFixed(1)} dB, decodes without errors`;
});

function psnrScaled(src, out, first, vf, w, h, n = 20) {
  const a = rawYuv(src, `select=gte(n\\,${first}),${vf}`, n);
  const b = rawYuv(out, null, n);
  const F = w * h * 3 / 2;
  if (a.length !== b.length || a.length % F) return NaN;
  let se = 0, cnt = 0;
  for (let f = 0; f < a.length / F; f++) for (let i = 0; i < w * h; i++) { const d = a[f * F + i] - b[f * F + i]; se += d * d; cnt++; }
  return 10 * Math.log10((255 * 255) / (se / cnt));
}
const estErr = (r) => (r.estimate.bytes - r.size) / r.size;

await test('resize 720p -> 360p', async () => {
  const r = await exportCase('res360', 'h264_aac_faststart.mp4', { start: 5, end: 15, speed: 1, audio: 'keep', crop: null, resolution: 360, quality: 'balanced' });
  const v = probe(r.dest).streams.find((s) => s.codec_type === 'video');
  expect(v.width === 640 && v.height === 360, `dims ${v.width}x${v.height}`);
  expect(videoFrames(r.dest) === 300, 'frames');
  const db = psnrScaled(path.join(media, 'h264_aac_faststart.mp4'), r.dest, 150, 'scale=640:360:flags=bicubic', 640, 360);
  expect(db > 28, `PSNR vs ffmpeg-scaled source ${db}`);
  expect(Math.abs(estErr(r)) < 0.35, `estimate ${r.estimate.bytes} vs actual ${r.size}`);
  return `PSNR ${db.toFixed(1)} dB, size ${(r.size / 1e6).toFixed(2)} MB, estimate off by ${(estErr(r) * 100).toFixed(0)}%`;
});

await test('compress at original resolution (smaller file)', async () => {
  const r = await exportCase('compress', 'h264_aac_faststart.mp4', { start: 0, end: 20, speed: 1, audio: 'keep', crop: null, resolution: null, quality: 'small' });
  const v = probe(r.dest).streams.find((s) => s.codec_type === 'video');
  expect(v.width === 1280 && v.height === 720, `dims ${v.width}x${v.height}`);
  const src = fs.statSync(path.join(media, 'h264_aac_faststart.mp4')).size;
  expect(r.size < src * 0.8, `not smaller: ${r.size} vs source ${src}`);
  expect(Math.abs(estErr(r)) < 0.35, `estimate ${r.estimate.bytes} vs actual ${r.size}`);
  return `${(src / 1e6).toFixed(2)} MB -> ${(r.size / 1e6).toFixed(2)} MB, estimate off by ${(estErr(r) * 100).toFixed(0)}%`;
});

await test('crop + resize', async () => {
  const r = await exportCase('cropres', 'h264_aac_faststart.mp4', { start: 5, end: 9, speed: 1, audio: 'keep', crop: { x: 100, y: 100, w: 960, h: 540 }, resolution: 360, quality: 'high' });
  const v = probe(r.dest).streams.find((s) => s.codec_type === 'video');
  expect(v.width === 640 && v.height === 360, `dims ${v.width}x${v.height}`);
  const db = psnrScaled(path.join(media, 'h264_aac_faststart.mp4'), r.dest, 150, 'crop=960:540:100:100,scale=640:360:flags=bicubic', 640, 360);
  expect(db > 28, `PSNR ${db}`);
  return `PSNR ${db.toFixed(1)} dB`;
});

await test('resize rotated video keeps orientation', async () => {
  const r = await exportCase('rotres', 'rotated90.mp4', { start: 0, end: 4, speed: 1, audio: 'keep', crop: null, resolution: 360, quality: 'high' });
  const v = probe(r.dest).streams.find((s) => s.codec_type === 'video');
  const rot = v.side_data_list?.find((d) => 'rotation' in d)?.rotation;
  const dw = Math.abs(rot) === 90 ? v.height : v.width, dh = Math.abs(rot) === 90 ? v.width : v.height;
  expect(dw === 360 && dh === 640, `display ${dw}x${dh}`);
  const db = psnrScaled(path.join(media, 'rotated90.mp4'), r.dest, 0, 'scale=360:640:flags=bicubic', 360, 640);
  expect(db > 28, `PSNR ${db}`);
  return `display ${dw}x${dh}, PSNR ${db.toFixed(1)} dB`;
});

await test('estimate is exact for lossless copies', async () => {
  const r = await exportCase('estcopy', 'h264_aac_faststart.mp4', { start: 2, end: 17, speed: 1, audio: 'keep', crop: null, resolution: null, quality: 'original' });
  expect(r.estimate.exact, 'should be flagged exact');
  expect(Math.abs(estErr(r)) < 0.01, `estimate ${r.estimate.bytes} vs ${r.size}`);
  return `off by ${(estErr(r) * 100).toFixed(2)}%`;
});

await test('resolution menu offers only downscales', async () => {
  await load('h264_aac_faststart.mp4');
  const p = await page.evaluate(() => window.__msnipTest.set({ crop: null, resolution: null }));
  const want = ['', '540', '480', '360', '240'];
  expect(JSON.stringify(p.resolutionOptions) === JSON.stringify(want), JSON.stringify(p.resolutionOptions));
  return p.resolutionOptions.join(',');
});

await test('encoders that hold output until flush (Safari-like)', async () => {
  await page.evaluate(() => { window.__msnipTest.simulate = 'hold'; });
  try {
    const r = await exportCase('hold', 'h264_aac_faststart.mp4', { start: 2, end: 10, speed: 0.5, audio: 'keep', crop: { x: 100, y: 60, w: 960, h: 540 }, resolution: 360, quality: 'balanced' });
    const p = probe(r.dest);
    const v = p.streams.find((s) => s.codec_type === 'video'), a = p.streams.find((s) => s.codec_type === 'audio');
    expect(v.width === 640 && v.height === 360, `dims ${v.width}x${v.height}`);
    expect(a, 'audio missing');
    expect(near(Number(p.format.duration), 16, 0.08), `duration ${p.format.duration}`);
    const x = audioSamples(r.dest);
    expect(near(x.length / 48000, 16, 0.01), `audio ${x.length / 48000}`);
    return `${(r.seconds).toFixed(2)} s`;
  } finally {
    await page.evaluate(() => { window.__msnipTest.simulate = null; });
  }
});

await test('cancel works even when an encoder never answers', async () => {
  await load('h264_aac_faststart.mp4');
  await page.evaluate(() => window.__msnipTest.set({ start: 0, end: 20, speed: 2, audio: 'keep', crop: { x: 0, y: 0, w: 640, h: 360 }, resolution: null, quality: 'high' }));
  await page.evaluate(() => { window.__msnipTest.simulate = 'hang'; });
  const c = await page.evaluate(() => window.__msnipTest.exportAndCancel(1500));
  await page.evaluate(() => { window.__msnipTest.simulate = null; });
  expect(c.outcome === 'cancelled', 'outcome ' + c.outcome);
  expect(c.ms < 2500, `cancel took ${c.ms} ms`);
  // The app must still work afterwards.
  const r = await exportCase('aftercancel', 'h264_aac_faststart.mp4', { start: 3.3, end: 7.9, speed: 1, audio: 'keep', crop: null, resolution: null, quality: 'original' });
  expect(fs.readFileSync(r.dest).equals(fs.readFileSync(path.join(outDir, 'e2e_copy.mp4'))), 'export after cancel differs');
  return `cancelled in ${c.ms.toFixed(0)} ms; next export OK`;
});

await test('cancel during a normal re-encode stops promptly', async () => {
  await load('h264_aac_faststart.mp4');
  await page.evaluate(() => window.__msnipTest.set({ start: 0, end: 20, speed: 0.5, audio: 'keep', crop: null, resolution: 360, quality: 'high' }));
  const c = await page.evaluate(() => window.__msnipTest.exportAndCancel(300));
  expect(c.outcome === 'cancelled', 'outcome ' + c.outcome);
  expect(c.ms < 1600, `cancel took ${c.ms} ms`);
  return `cancelled in ${c.ms.toFixed(0)} ms`;
});

// Mean absolute Y difference per frame inside a rectangle [x0, y0, x1, y1]
// (display coordinates; ffmpeg applies the rotation to both files).
function regionDiff(a, b, w, h, [x0, y0, x1, y1], n) {
  const A = rawYuv(a, null, n), B = rawYuv(b, null, n);
  const F = w * h * 3 / 2;
  expect(A.length === B.length && A.length === F * n, `frame data ${A.length} vs ${B.length} (expected ${F * n})`);
  const out = [];
  for (let f = 0; f < n; f++) {
    let sum = 0, cnt = 0;
    for (let y = y0; y < y1; y++) for (let x = x0; x < x1; x++) { sum += Math.abs(A[f * F + y * w + x] - B[f * F + y * w + x]); cnt++; }
    out.push(sum / cnt);
  }
  return out;
}
const mean = (v) => v.reduce((a, b) => a + b, 0) / v.length;
const BOX = { text: 'MOVIE SNIPER', style: 'box', color: '#ffffff', start: 0, end: 999 };

await test('text overlay is burned in at the chosen spot', async () => {
  const base = { start: 5, end: 7, speed: 1, audio: 'keep', crop: null, resolution: null, quality: 'high' };
  const a = await exportCase('txt_on', 'h264_aac_faststart.mp4', { ...base, overlays: [{ ...BOX, x: 100, y: 100, size: 60 }, { ...BOX, text: 'second', x: 900, y: 550, size: 40 }] });
  const b = await exportCase('txt_off', 'h264_aac_faststart.mp4', { ...base, overlays: [] });
  expect(a.summary.jobs.some((j) => j.kind === 'video'), 'text must force a re-encode');
  const inside = mean(regionDiff(a.dest, b.dest, 1280, 720, [110, 110, 300, 160], 10));
  const inside2 = mean(regionDiff(a.dest, b.dest, 1280, 720, [905, 555, 1000, 590], 10));
  const outside = mean(regionDiff(a.dest, b.dest, 1280, 720, [400, 250, 850, 500], 10));
  expect(inside > 25 && inside2 > 25, `text not found: ${inside.toFixed(1)}, ${inside2.toFixed(1)}`);
  expect(outside < 3, `picture changed away from the text: ${outside.toFixed(2)}`);
  return `diff inside ${inside.toFixed(0)}/${inside2.toFixed(0)}, outside ${outside.toFixed(2)}`;
});

await test('text overlay respects its time range', async () => {
  const base = { start: 5, end: 8, speed: 1, audio: 'keep', crop: null, resolution: null, quality: 'high' };
  const a = await exportCase('txt_time', 'h264_aac_faststart.mp4', { ...base, overlays: [{ ...BOX, x: 100, y: 100, size: 60, start: 6, end: 6.5 }] });
  const b = await exportCase('txt_time_off', 'h264_aac_faststart.mp4', { ...base, overlays: [] });
  const d = regionDiff(a.dest, b.dest, 1280, 720, [110, 110, 300, 160], 90);
  const on = d.map((v, i) => (v > 20 ? i : -1)).filter((i) => i >= 0);
  // Source 6.0 s .. 6.5 s = output frames 30 .. 44 at 30 fps.
  expect(on.length === 15 && on[0] === 30 && on[14] === 44, `text on frames ${on.join(',')}`);
  return 'visible on output frames 30-44 only';
});

await test('text overlay on rotated video is placed and upright', async () => {
  const base = { start: 0, end: 1, speed: 1, audio: 'keep', crop: null, resolution: null, quality: 'high' };
  // Display is 720x1280 (portrait). Box at the top-left of the displayed picture.
  const a = await exportCase('txt_rot', 'rotated90.mp4', { ...base, overlays: [{ ...BOX, text: 'WIDE TEXT', x: 40, y: 60, size: 70 }] });
  const b = await exportCase('txt_rot_off', 'rotated90.mp4', { ...base, overlays: [] });
  const tl = mean(regionDiff(a.dest, b.dest, 720, 1280, [50, 70, 300, 130], 5));
  const br = mean(regionDiff(a.dest, b.dest, 720, 1280, [450, 1100, 700, 1250], 5));
  // Upright text is wider than tall: a tall strip below the box must be unchanged.
  const below = mean(regionDiff(a.dest, b.dest, 720, 1280, [50, 200, 110, 500], 5));
  expect(tl > 25, `text not at the top-left: ${tl.toFixed(1)}`);
  // Two separate re-encodes differ slightly (encoder noise ~1-4); text gives ~70.
  expect(br < 6 && below < 6, `text found elsewhere: ${br.toFixed(1)} / ${below.toFixed(1)}`);
  return `top-left ${tl.toFixed(0)}, elsewhere ${br.toFixed(2)}/${below.toFixed(2)}`;
});

await test('text overlay with crop and resize follows the transform', async () => {
  const base = { start: 5, end: 6, speed: 1, audio: 'keep', crop: { x: 200, y: 100, w: 800, h: 450 }, resolution: 360, quality: 'high' };
  const a = await exportCase('txt_cr', 'h264_aac_faststart.mp4', { ...base, overlays: [{ ...BOX, x: 250, y: 150, size: 50 }] });
  const b = await exportCase('txt_cr_off', 'h264_aac_faststart.mp4', { ...base, overlays: [] });
  // Display (250,150) -> output ((250-200)*0.8, (150-100)*0.8) = (40, 40).
  const at = mean(regionDiff(a.dest, b.dest, 640, 360, [46, 46, 200, 80], 5));
  const away = mean(regionDiff(a.dest, b.dest, 640, 360, [300, 200, 600, 340], 5));
  expect(at > 25 && away < 3, `at ${at.toFixed(1)}, away ${away.toFixed(1)}`);
  return `at ${at.toFixed(0)}, away ${away.toFixed(2)}`;
});

function onsets(x, sr) {
  const r = []; let last = -1e9;
  for (let i = 0; i < x.length; i++) if (Math.abs(x[i]) > 8000 && i - last > sr * 0.2) { r.push(i / sr); last = i; }
  return r;
}
for (const [spd, s, e] of [[2, 2, 12], [0.5, 3, 6], [1.25, 0.5, 10.5]]) {
  await test(`audio timing at ${spd}x (click track)`, async () => {
    const r = await exportCase('clicks' + spd, 'clicks.mp4', { start: s, end: e, speed: spd, audio: 'keep', crop: null });
    const x = audioSamples(r.dest);
    const got = onsets(x, 48000);
    const S0 = r.summary.start, E0 = r.summary.end;
    const want = [];
    for (let t = Math.ceil(S0); t < E0; t++) want.push((t - S0) / spd);
    expect(got.length === want.length, `clicks ${got.length} vs ${want.length}: ${got.map((v) => v.toFixed(3))}`);
    const err = Math.max(...got.map((g, i) => Math.abs(g - want[i])));
    expect(err < 0.015, `click timing error ${(err * 1000).toFixed(1)} ms: got ${got.map((v) => v.toFixed(3))}`);
    const len = x.length / 48000, wl = (E0 - S0) / spd;
    expect(near(len, wl, 0.0025), `audio length ${len} vs ${wl}`);
    return `max error ${(err * 1000).toFixed(1)} ms, length error ${((len - wl) * 1000).toFixed(1)} ms`;
  });
}
await test('audio copy timing (click track, lossless)', async () => {
  const r = await exportCase('clickscopy', 'clicks.mp4', { start: 2.5, end: 9.5, speed: 1, audio: 'keep', crop: null });
  const got = onsets(audioSamples(r.dest), 48000);
  const want = [0.5, 1.5, 2.5, 3.5, 4.5, 5.5, 6.5];
  const err = Math.max(...got.map((g, i) => Math.abs(g - want[i])));
  expect(got.length === want.length && err < 0.003, `got ${got.map((v) => v.toFixed(4))}`);
  return `max error ${(err * 1000).toFixed(2)} ms`;
});

console.log('\n' + results.filter((r) => r[1] !== 'ok').length + ' failures of ' + results.length);
const errs = logs.filter((l) => /error|pageerror/i.test(l));
if (errs.length) console.log('browser console errors:\n' + errs.slice(0, 20).join('\n'));
await browser.close();
server?.kill();
process.exit(results.some((r) => r[1] !== 'ok') ? 1 : 0);
