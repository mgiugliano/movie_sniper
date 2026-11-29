//! WebAssembly bindings. Runs inside a Web Worker; file bytes are fetched
//! synchronously through the global `msReadAt(offset, buffer)` function,
//! which the worker implements with `FileReaderSync` on `File.slice()`.

use crate::bytes::{Error, Result};
use crate::codec;
use crate::dsp::{Resampler, Wsola};
use crate::export::{Export, Op, Settings};
use crate::info::movie_info;
use crate::mp4::{self, Kind, Movie};
use crate::source::Source;
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(catch, js_name = msReadAt)]
    fn ms_read_at(offset: f64, buf: &mut [u8]) -> std::result::Result<(), JsValue>;
}

struct JsSource {
    len: u64,
}

impl Source for JsSource {
    fn len(&self) -> u64 {
        self.len
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        if buf.is_empty() {
            return Ok(());
        }
        ms_read_at(offset as f64, buf).map_err(|e| Error(format!("file read failed: {:?}", e)))
    }
}

fn jerr(e: Error) -> JsError {
    JsError::new(&e.0)
}

#[wasm_bindgen]
pub struct Session {
    mv: Movie,
    src: JsSource,
}

#[wasm_bindgen]
impl Session {
    /// Parses the file (of the given byte size) through `msReadAt`.
    #[wasm_bindgen(constructor)]
    pub fn new(size: f64) -> std::result::Result<Session, JsError> {
        let src = JsSource { len: size as u64 };
        let mv = mp4::parse(&src).map_err(jerr)?;
        Ok(Session { mv, src })
    }

    pub fn info_json(&self) -> String {
        serde_json::to_string(&movie_info(&self.mv)).unwrap_or_else(|_| "{}".into())
    }

    /// Presentation times (seconds) and sample indices of sync samples:
    /// [t0, i0, t1, i1, ...], sorted by time.
    pub fn keyframes(&self, track: usize) -> Vec<f64> {
        let Some(t) = self.mv.tracks.get(track) else { return vec![] };
        let mut v: Vec<(f64, usize)> = t.samples.iter().enumerate().filter(|(_, s)| s.sync).map(|(i, s)| (t.pt(s), i)).collect();
        v.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        v.into_iter().flat_map(|(t, i)| [t, i as f64]).collect()
    }

    /// Sorted presentation start times (seconds) of all video frames.
    pub fn frame_times(&self, track: usize) -> Vec<f64> {
        let Some(t) = self.mv.tracks.get(track) else { return vec![] };
        if t.kind != Kind::Video {
            return vec![];
        }
        let mut v: Vec<f64> = t.samples.iter().map(|s| t.pt(s)).collect();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        v
    }

    /// For samples [first, last]: [pt_us, dur_us, sync, size, count] per sample.
    pub fn sample_meta(&self, track: usize, first: usize, last: usize) -> Vec<f64> {
        let Some(t) = self.mv.tracks.get(track) else { return vec![] };
        let last = last.min(t.samples.len().saturating_sub(1));
        let mut v = Vec::with_capacity((last + 1).saturating_sub(first) * 5);
        for s in t.samples.get(first..=last).unwrap_or(&[]) {
            v.push(t.pt(s) * 1e6);
            v.push(s.dur as f64 / t.timescale as f64 * 1e6);
            v.push(if s.sync { 1.0 } else { 0.0 });
            v.push(s.size as f64);
            v.push(s.count as f64);
        }
        v
    }

    pub fn read_sample(&self, track: usize, idx: usize) -> std::result::Result<Vec<u8>, JsError> {
        let t = self.mv.tracks.get(track).ok_or_else(|| JsError::new("bad track"))?;
        let s = t.samples.get(idx).ok_or_else(|| JsError::new("bad sample"))?;
        self.src.read_vec(s.offset, s.size as usize).map_err(jerr)
    }

    /// WebCodecs decoder description (avcC, hvcC, AudioSpecificConfig, OpusHead...).
    pub fn description(&self, track: usize) -> Option<Vec<u8>> {
        self.mv.tracks.get(track).and_then(|t| t.codec.description.clone())
    }

    pub fn export(&self, settings_json: &str) -> std::result::Result<ExportJob, JsError> {
        let st: Settings = serde_json::from_str(settings_json).map_err(|e| JsError::new(&format!("bad settings: {}", e)))?;
        let ex = Export::new(&self.mv, &st).map_err(jerr)?;
        Ok(ExportJob { ex, cur: None })
    }
}

#[wasm_bindgen]
pub struct ExportJob {
    ex: Export,
    cur: Option<Op>,
}

#[wasm_bindgen]
impl ExportJob {
    pub fn summary_json(&self) -> String {
        serde_json::to_string(&self.ex.summary).unwrap_or_else(|_| "{}".into())
    }

    pub fn is_stream(&self) -> bool {
        self.ex.is_stream()
    }

    pub fn timescale(&self, out: usize) -> u32 {
        self.ex.encoded_timescale(out)
    }

    /// Configures an encoded video output track from the encoder's decoderConfig.
    pub fn set_video_config(&mut self, out: usize, codec: &str, desc: Option<Vec<u8>>, width: u32, height: u32, par_h: u32, par_v: u32, seg_seconds: f64) -> std::result::Result<(), JsError> {
        let pasp = if par_h > 0 && par_v > 0 { Some((par_h, par_v)) } else { None };
        let stsd = codec::build_video_stsd(codec, desc.as_deref(), width, height, pasp).map_err(jerr)?;
        self.ex.set_encoded_config(out, stsd, 0, 0, Some(seg_seconds)).map_err(jerr)
    }

    /// Configures an encoded audio output track. `media_time` is the number of
    /// leading samples to hide (encoder priming / Opus pre-skip);
    /// `seg_seconds` the exact presented duration (hides end padding).
    pub fn set_audio_config(&mut self, out: usize, codec: &str, desc: Option<Vec<u8>>, channels: u32, sample_rate: u32, bitrate: u32, media_time: f64, seg_seconds: f64) -> std::result::Result<(), JsError> {
        let stsd = codec::build_audio_stsd(codec, desc.as_deref(), channels, sample_rate, bitrate).map_err(jerr)?;
        self.ex.set_encoded_config(out, stsd, sample_rate, media_time as i64, Some(seg_seconds)).map_err(jerr)
    }

    /// Adds an encoded audio packet (timestamps in output microseconds).
    pub fn add_audio(&mut self, out: usize, data: Vec<u8>, pts_us: f64, dur_us: f64) -> std::result::Result<(), JsError> {
        let ts = self.ex.encoded_timescale(out) as f64;
        let pts = (pts_us * ts / 1e6).round() as i64;
        let dur = (dur_us * ts / 1e6).round().max(0.0) as u32;
        self.ex.add_encoded_mem(out, data, pts, dur, true).map_err(jerr)
    }

    pub fn plan(&mut self) -> std::result::Result<(), JsError> {
        self.ex.plan().map_err(jerr)
    }

    pub fn stream_begin(&mut self) -> std::result::Result<(), JsError> {
        self.ex.stream_begin().map_err(jerr)
    }

    /// Registers an encoded video chunk (timestamps in output microseconds).
    /// Afterwards drain ops; the `External` op is where the chunk bytes go.
    pub fn stream_video(&mut self, out: usize, len: u32, pts_us: f64, dur_us: f64, key: bool) -> std::result::Result<(), JsError> {
        let ts = self.ex.encoded_timescale(out) as f64;
        let pts = (pts_us * ts / 1e6).round() as i64;
        let dur = (dur_us * ts / 1e6).round().max(0.0) as u32;
        self.ex.stream_video(out, len, pts, dur, key).map_err(jerr)
    }

    pub fn stream_finish(&mut self) -> std::result::Result<(), JsError> {
        self.ex.stream_finish().map_err(jerr)
    }

    /// Advances to the next operation: 0 = none, 1 = append bytes,
    /// 2 = copy from input, 3 = patch at position, 4 = append external chunk.
    pub fn next_op(&mut self) -> u32 {
        self.cur = self.ex.next_op();
        match &self.cur {
            None => 0,
            Some(Op::Bytes(_)) => 1,
            Some(Op::Copy { .. }) => 2,
            Some(Op::Patch { .. }) => 3,
            Some(Op::External { .. }) => 4,
        }
    }

    pub fn op_bytes(&mut self) -> Vec<u8> {
        match self.cur.take() {
            Some(Op::Bytes(b)) => b,
            Some(Op::Patch { pos, bytes }) => {
                self.cur = Some(Op::Patch { pos, bytes: vec![] });
                bytes
            }
            other => {
                self.cur = other;
                vec![]
            }
        }
    }

    pub fn op_src(&self) -> f64 {
        match &self.cur {
            Some(Op::Copy { src, .. }) => *src as f64,
            _ => 0.0,
        }
    }

    pub fn op_len(&self) -> f64 {
        match &self.cur {
            Some(Op::Copy { len, .. }) => *len as f64,
            Some(Op::External { len }) => *len as f64,
            _ => 0.0,
        }
    }

    pub fn op_pos(&self) -> f64 {
        match &self.cur {
            Some(Op::Patch { pos, .. }) => *pos as f64,
            _ => 0.0,
        }
    }

    pub fn output_size(&self) -> f64 {
        self.ex.output_size() as f64
    }
}

/// Streaming WSOLA time-stretcher (tempo change, pitch preserved).
#[wasm_bindgen]
pub struct Stretch(Wsola);

#[wasm_bindgen]
impl Stretch {
    #[wasm_bindgen(constructor)]
    pub fn new(channels: usize, sample_rate: f64, speed: f64) -> Stretch {
        Stretch(Wsola::new(channels, sample_rate, speed))
    }
    /// Planar input: channel after channel, `frames` samples each.
    pub fn push(&mut self, data: &[f32], frames: usize) {
        self.0.push(data, frames)
    }
    pub fn finish(&mut self) {
        self.0.finish()
    }
    /// Planar output; frames = len / channels.
    pub fn take(&mut self) -> Vec<f32> {
        self.0.take()
    }
}

/// Streaming windowed-sinc resampler.
#[wasm_bindgen]
pub struct Resample(Resampler);

#[wasm_bindgen]
impl Resample {
    #[wasm_bindgen(constructor)]
    pub fn new(channels: usize, in_rate: f64, out_rate: f64) -> Resample {
        Resample(Resampler::new(channels, in_rate, out_rate))
    }
    pub fn push(&mut self, data: &[f32], frames: usize) {
        self.0.push(data, frames)
    }
    pub fn finish(&mut self) {
        self.0.finish()
    }
    pub fn take(&mut self) -> Vec<f32> {
        self.0.take()
    }
}

/// Decodes interleaved PCM bytes of an audio track into planar f32.
#[wasm_bindgen]
pub fn pcm_decode(data: &[u8], bits: u32, float: bool, big_endian: bool, signed: bool, channels: usize) -> Vec<f32> {
    let f = codec::PcmFormat { bits, float, big_endian, signed };
    crate::pcm::to_planar_f32(data, &f, channels).0
}

/// Opus pre-skip from an OpusHead description (0 if absent).
#[wasm_bindgen]
pub fn opus_preskip(desc: &[u8]) -> u32 {
    codec::opushead_preskip(desc).unwrap_or(0) as u32
}
