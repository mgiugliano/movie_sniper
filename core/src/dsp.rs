//! Audio DSP: WSOLA time-stretching (tempo change without pitch change) and a
//! windowed-sinc sample-rate converter. Both are streaming and planar.

use std::f64::consts::PI;

/// Waveform-similarity overlap-add time stretcher.
///
/// `speed` > 1 makes audio shorter (faster), < 1 longer. The output length
/// is exactly `round(total_input / speed)` samples after `finish()`.
pub struct Wsola {
    ch: usize,
    speed: f64,
    n: usize,
    hs: usize,
    delta: usize,
    win: Vec<f32>,
    /// Per-channel input, padded with `hs` leading zeros. Index 0 is absolute `base`.
    input: Vec<Vec<f32>>,
    /// Mono mix of the input (same indexing).
    mono: Vec<f32>,
    base: usize,
    /// Absolute padded length received so far.
    in_len: usize,
    real_in: u64,
    k: u64,
    prev: usize,
    acc: Vec<Vec<f32>>,
    out: Vec<Vec<f32>>,
    emitted_padded: u64,
    emitted_real: u64,
    finished: bool,
}

impl Wsola {
    pub fn new(channels: usize, sample_rate: f64, speed: f64) -> Wsola {
        let ch = channels.max(1);
        let mut n = (sample_rate * 0.040).round() as usize;
        n = n.max(64) & !1;
        let hs = n / 2;
        let delta = ((sample_rate * 0.012).round() as usize).max(8);
        let win: Vec<f32> = (0..n).map(|i| (0.5 - 0.5 * (2.0 * PI * i as f64 / n as f64).cos()) as f32).collect();
        let mut input = vec![Vec::new(); ch];
        for c in input.iter_mut() {
            c.resize(hs, 0.0);
        }
        Wsola {
            ch,
            speed,
            n,
            hs,
            delta,
            win,
            input,
            mono: vec![0.0; hs],
            base: 0,
            in_len: hs,
            real_in: 0,
            k: 0,
            prev: 0,
            acc: vec![vec![0.0; n]; ch],
            out: vec![Vec::new(); ch],
            emitted_padded: 0,
            emitted_real: 0,
            finished: false,
        }
    }

    /// Appends planar input: `data` holds `frames` samples per channel, channel after channel.
    pub fn push(&mut self, data: &[f32], frames: usize) {
        assert!(data.len() >= frames * self.ch);
        for c in 0..self.ch {
            self.input[c].extend_from_slice(&data[c * frames..(c + 1) * frames]);
        }
        let inv = 1.0 / self.ch as f32;
        for i in 0..frames {
            let mut s = 0.0;
            for c in 0..self.ch {
                s += data[c * frames + i];
            }
            self.mono.push(s * inv);
        }
        self.in_len += frames;
        self.real_in += frames as u64;
        self.process();
    }

    fn target_total(&self) -> u64 {
        (self.real_in as f64 / self.speed).round() as u64
    }

    #[inline]
    fn nominal(&self, k: u64) -> usize {
        (k as f64 * self.hs as f64 * self.speed).round() as usize
    }

    fn can_process(&self) -> bool {
        let a = self.nominal(self.k);
        let need_a = a + self.delta + self.n;
        let need_nat = self.prev + self.hs + self.n;
        need_a.max(need_nat) <= self.in_len
    }

    fn process(&mut self) {
        while self.can_process() {
            if self.finished && self.emitted_real >= self.target_total() {
                break;
            }
            self.frame();
        }
        self.compact();
    }

    fn mono_at(&self, abs: usize) -> f32 {
        self.mono[abs - self.base]
    }

    fn best_offset(&self, a: usize) -> usize {
        if self.k == 0 {
            return 0;
        }
        let nat = self.prev + self.hs;
        let lo = a.saturating_sub(self.delta).max(self.base);
        let hi = a + self.delta;
        let l = self.hs;
        // Coarse search on 4x-decimated signals.
        let step = 4usize;
        let pts = l / step;
        let mut best = a.max(lo);
        let mut best_score = f64::MIN;
        let score = |c: usize, stride: usize, s: &Self| -> f64 {
            let mut xy = 0.0f64;
            let mut xx = 1e-9f64;
            let mut i = 0;
            while i < l {
                let x = s.mono_at(c + i) as f64;
                let y = s.mono_at(nat + i) as f64;
                xy += x * y;
                xx += x * x;
                i += stride;
            }
            xy / xx.sqrt()
        };
        let _ = pts;
        let mut c = lo;
        while c <= hi {
            let sc = score(c, step, self);
            if sc > best_score {
                best_score = sc;
                best = c;
            }
            c += step;
        }
        // Refine around the coarse optimum.
        let rlo = best.saturating_sub(step).max(lo);
        let rhi = (best + step).min(hi);
        let mut best2 = best;
        let mut best2_score = f64::MIN;
        for c in rlo..=rhi {
            let sc = score(c, 2, self);
            if sc > best2_score {
                best2_score = sc;
                best2 = c;
            }
        }
        best2
    }

    fn frame(&mut self) {
        let a = self.nominal(self.k);
        let c = self.best_offset(a);
        let off = c - self.base;
        for ch in 0..self.ch {
            let inp = &self.input[ch][off..off + self.n];
            let acc = &mut self.acc[ch];
            for i in 0..self.n {
                acc[i] += inp[i] * self.win[i];
            }
        }
        // Emit the first hs samples (complete now).
        for ch in 0..self.ch {
            let acc = &mut self.acc[ch];
            let start = if self.emitted_padded < self.hs as u64 { (self.hs as u64 - self.emitted_padded) as usize } else { 0 };
            self.out[ch].extend_from_slice(&acc[start.min(self.hs)..self.hs]);
            acc.copy_within(self.hs.., 0);
            for v in &mut acc[self.n - self.hs..] {
                *v = 0.0;
            }
        }
        let skipped = if self.emitted_padded < self.hs as u64 { (self.hs as u64 - self.emitted_padded).min(self.hs as u64) } else { 0 };
        self.emitted_padded += self.hs as u64;
        self.emitted_real += self.hs as u64 - skipped;
        self.prev = c;
        self.k += 1;
    }

    fn compact(&mut self) {
        let next_a = self.nominal(self.k).saturating_sub(self.delta);
        let keep_from = next_a.min(self.prev + self.hs);
        if keep_from > self.base + (1 << 16) {
            let drop = keep_from - self.base;
            for c in 0..self.ch {
                self.input[c].drain(..drop);
            }
            self.mono.drain(..drop);
            self.base = keep_from;
        }
    }

    /// Signals the end of input; remaining output becomes available.
    pub fn finish(&mut self) {
        self.finished = true;
        let target = self.target_total();
        let mut guard = 0;
        while self.emitted_real < target && guard < 1_000_000 {
            while !self.can_process() {
                let z = self.n + self.delta;
                for c in 0..self.ch {
                    let l = self.input[c].len(); self.input[c].resize(l + z, 0.0);
                }
                self.mono.resize(self.mono.len() + z, 0.0);
                self.in_len += z;
            }
            self.frame();
            guard += 1;
        }
        // Trim to the exact target length.
        let produced_total = self.emitted_real;
        if produced_total > target {
            let extra = (produced_total - target) as usize;
            for c in 0..self.ch {
                let l = self.out[c].len();
                self.out[c].truncate(l.saturating_sub(extra));
            }
            self.emitted_real = target;
        }
    }

    pub fn available(&self) -> usize {
        self.out[0].len()
    }

    /// Takes all available output as planar data.
    pub fn take(&mut self) -> Vec<f32> {
        let frames = self.available();
        let mut v = Vec::with_capacity(frames * self.ch);
        for c in 0..self.ch {
            v.extend_from_slice(&self.out[c][..frames]);
            self.out[c].clear();
        }
        v
    }
}

/// Streaming windowed-sinc resampler (planar).
pub struct Resampler {
    ch: usize,
    ratio: f64, // out / in
    taps: usize,
    phases: usize,
    table: Vec<f32>,
    hist: Vec<Vec<f32>>,
    /// Absolute index of hist[0].
    base: u64,
    total_in: u64,
    produced: u64,
    finished: bool,
}

impl Resampler {
    pub fn new(channels: usize, in_rate: f64, out_rate: f64) -> Resampler {
        let ch = channels.max(1);
        let ratio = out_rate / in_rate;
        let half = 16usize;
        let taps = half * 2;
        let phases = 512usize;
        let cutoff = ratio.min(1.0) * 0.94;
        let mut table = vec![0f32; (phases + 1) * taps];
        for p in 0..=phases {
            let frac = p as f64 / phases as f64;
            for t in 0..taps {
                // distance from the output position to input tap
                let x = t as f64 - (half as f64 - 1.0) - frac;
                let sinc = if x.abs() < 1e-9 { 1.0 } else { (PI * x * cutoff).sin() / (PI * x * cutoff) };
                let wpos = (x / half as f64).clamp(-1.0, 1.0);
                // Blackman window
                let w = 0.42 + 0.5 * (PI * wpos).cos() + 0.08 * (2.0 * PI * wpos).cos();
                table[p * taps + t] = (sinc * w * cutoff) as f32;
            }
        }
        // Prime history with half zeros so output index 0 aligns with input index 0.
        let mut hist = vec![Vec::new(); ch];
        for h in hist.iter_mut() {
            h.resize(half - 1, 0.0);
        }
        Resampler { ch, ratio, taps, phases, table, hist, base: 0, total_in: 0, produced: 0, finished: false }
    }

    pub fn push(&mut self, data: &[f32], frames: usize) {
        for c in 0..self.ch {
            self.hist[c].extend_from_slice(&data[c * frames..(c + 1) * frames]);
        }
        self.total_in += frames as u64;
    }

    pub fn finish(&mut self) {
        self.finished = true;
        for c in 0..self.ch {
            let l = self.hist[c].len();
            self.hist[c].resize(l + self.taps, 0.0);
        }
    }

    /// Produces as much output as possible (planar).
    pub fn take(&mut self) -> Vec<f32> {
        let target = if self.finished { (self.total_in as f64 * self.ratio).round() as u64 } else { u64::MAX };
        let half = self.taps / 2;
        let avail = self.hist[0].len() as u64; // padded indices
        let mut outs: Vec<Vec<f32>> = vec![Vec::new(); self.ch];
        while self.produced < target {
            let pos = self.produced as f64 / self.ratio; // input index (unpadded)
            let ip = pos.floor();
            let frac = pos - ip;
            let ip = ip as u64;
            // padded index of first tap = ip + (half-1) - (half-1) = ip
            let first = ip; // padded
            if first + self.taps as u64 > self.base + avail {
                break;
            }
            let ph = frac * self.phases as f64;
            let p0 = ph.floor() as usize;
            let pf = (ph - p0 as f64) as f32;
            let k0 = &self.table[p0 * self.taps..(p0 + 1) * self.taps];
            let k1 = &self.table[(p0 + 1) * self.taps..(p0 + 2) * self.taps];
            let off = (first - self.base) as usize;
            for c in 0..self.ch {
                let h = &self.hist[c][off..off + self.taps];
                let mut s = 0f32;
                for t in 0..self.taps {
                    let k = k0[t] + (k1[t] - k0[t]) * pf;
                    s += h[t] * k;
                }
                outs[c].push(s);
            }
            self.produced += 1;
        }
        let _ = half;
        // Drop consumed history.
        let next_first = ((self.produced as f64) / self.ratio).floor() as u64;
        if next_first > self.base + 4096 {
            let drop = (next_first - self.base) as usize;
            for c in 0..self.ch {
                self.hist[c].drain(..drop);
            }
            self.base = next_first;
        }
        let frames = outs[0].len();
        let mut v = Vec::with_capacity(frames * self.ch);
        for c in 0..self.ch {
            v.extend_from_slice(&outs[c]);
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(n: usize, f: f64, sr: f64) -> Vec<f32> {
        (0..n).map(|i| (2.0 * PI * f * i as f64 / sr).sin() as f32).collect()
    }

    #[test]
    fn wsola_exact_length_and_pitch() {
        for &speed in &[0.5, 0.75, 1.5, 2.0, 3.3] {
            let sr = 48000.0;
            let x = sine(48000 * 3 + 123, 440.0, sr);
            let mut w = Wsola::new(1, sr, speed);
            let mut out = vec![];
            for chunk in x.chunks(1024) {
                w.push(chunk, chunk.len());
                out.extend(w.take());
            }
            w.finish();
            out.extend(w.take());
            let expect = (x.len() as f64 / speed).round() as usize;
            assert_eq!(out.len(), expect, "speed {}", speed);
            // Zero-crossing frequency estimate in the middle should stay ~440 Hz.
            let mid = &out[out.len() / 4..out.len() * 3 / 4];
            let zc = mid.windows(2).filter(|p| p[0] <= 0.0 && p[1] > 0.0).count();
            let f = zc as f64 / (mid.len() as f64 / sr);
            assert!((f - 440.0).abs() < 8.0, "speed {} freq {}", speed, f);
            // Amplitude stays near 1 (no big dropouts).
            let rms = (mid.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / mid.len() as f64).sqrt();
            assert!((rms - 0.7071).abs() < 0.08, "speed {} rms {}", speed, rms);
        }
    }

    #[test]
    fn wsola_start_alignment() {
        // An impulse at t=0.5s should appear at 0.5/speed seconds.
        let sr = 48000.0;
        let speed = 2.0;
        let mut x = vec![0f32; 48000 * 2];
        for i in 24000..24000 + 200 {
            x[i] = 1.0;
        }
        let mut w = Wsola::new(1, sr, speed);
        w.push(&x, x.len());
        w.finish();
        let out = w.take();
        let first = out.iter().position(|v| v.abs() > 0.3).unwrap();
        let t = first as f64 / sr;
        assert!((t - 0.25).abs() < 0.03, "impulse at {}", t);
    }

    #[test]
    fn resampler_length_and_freq() {
        let x = sine(44100 * 2, 1000.0, 44100.0);
        let mut r = Resampler::new(1, 44100.0, 48000.0);
        let mut out = vec![];
        for c in x.chunks(777) {
            r.push(c, c.len());
            out.extend(r.take());
        }
        r.finish();
        out.extend(r.take());
        assert_eq!(out.len(), 96000);
        let mid = &out[10000..86000];
        let zc = mid.windows(2).filter(|p| p[0] <= 0.0 && p[1] > 0.0).count();
        let f = zc as f64 / (mid.len() as f64 / 48000.0);
        assert!((f - 1000.0).abs() < 3.0, "freq {}", f);
        let rms = (mid.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / mid.len() as f64).sqrt();
        assert!((rms - 0.7071).abs() < 0.02, "rms {}", rms);
        // Alignment: compare with ideal resampled sine.
        let ideal: Vec<f32> = (0..96000).map(|i| (2.0 * PI * 1000.0 * i as f64 / 48000.0).sin() as f32).collect();
        let err: f64 = mid.iter().zip(&ideal[10000..86000]).map(|(a, b)| ((a - b) as f64).abs()).fold(0.0, f64::max);
        assert!(err < 0.02, "max err {}", err);
    }
}
