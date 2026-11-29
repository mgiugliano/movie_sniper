//! Export planning: decides per-track actions (copy / re-encode / drop),
//! selects sample ranges for trims, rescales timing for speed changes and
//! produces an ordered list of write operations for the output file.

use crate::bytes::{err, Result};
use crate::mp4::mux::{build_moov, ftyp, mdat_header, Container, MoovOpts, OutSample, OutTrack};
use crate::mp4::{Kind, Movie, Track};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize)]
pub struct Crop {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Settings {
    pub start: f64,
    pub end: f64,
    #[serde(default = "one")]
    pub speed: f64,
    /// "keep" | "mute" | "only"
    #[serde(default = "keep")]
    pub audio: String,
    /// Crop rectangle in display coordinates (after rotation), or None.
    #[serde(default)]
    pub crop: Option<Crop>,
    /// Target length of the short side of the output picture (display pixels).
    /// Only ever scales down. None keeps the resolution.
    #[serde(default)]
    pub resolution: Option<u32>,
    /// Re-encode the video even without crop/scale (to compress it).
    #[serde(default)]
    pub reencode: bool,
}

fn one() -> f64 {
    1.0
}
fn keep() -> String {
    "keep".into()
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Copy,
    Encode,
}

/// Instructions for the JS side for a track that must be decoded/encoded.
#[derive(Debug, Clone, Serialize)]
pub struct EncodeJob {
    /// Index of the output track this job feeds.
    pub out: usize,
    /// Index of the source track in `Movie::tracks`.
    pub src: usize,
    pub kind: &'static str,
    pub codec: Option<String>,
    pub pcm: Option<crate::codec::PcmFormat>,
    /// First/last source sample index (decode order, inclusive) to feed the decoder.
    pub first: usize,
    pub last: usize,
    pub coded_width: u32,
    pub coded_height: u32,
    /// Crop in coded (pre-rotation) coordinates, even-aligned.
    pub crop_x: u32,
    pub crop_y: u32,
    pub crop_w: u32,
    pub crop_h: u32,
    pub channels: u32,
    pub sample_rate: f64,
    pub src_bitrate: f64,
    pub fps: f64,
    /// Encoded (coded, pre-rotation) output size after optional scaling.
    pub out_width: u32,
    pub out_height: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrackPlan {
    pub out: usize,
    pub src: usize,
    pub kind: &'static str,
    pub action: Action,
    pub codec: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    pub container: &'static str,
    pub ext: &'static str,
    pub tracks: Vec<TrackPlan>,
    pub jobs: Vec<EncodeJob>,
    /// Output duration in seconds.
    pub duration: f64,
    /// Bytes that will be copied without re-encoding.
    pub copy_bytes: u64,
    pub start: f64,
    pub end: f64,
    pub speed: f64,
    pub notes: Vec<String>,
    /// Output picture size as displayed (after rotation), if there is video.
    pub out_display: Option<(u32, u32)>,
    /// Approximate size of the file index (moov) and headers, in bytes.
    pub index_bytes: u64,
}

/// Where a sample's bytes come from.
#[derive(Debug, Clone, Copy)]
enum Src {
    File(u64),
    Mem(usize),
    /// Written by the caller right after the preceding operations (stream mode video).
    External,
}

#[derive(Debug, Clone)]
pub enum Op {
    /// Append bytes.
    Bytes(Vec<u8>),
    /// Append `len` bytes copied from the input file at `src`.
    Copy { src: u64, len: u64 },
    /// Write bytes at an absolute output position (patch).
    Patch { pos: u64, bytes: Vec<u8> },
    /// Append the bytes the caller holds for the current externally supplied sample.
    External { len: u64 },
}

struct OutState {
    track: OutTrack,
    src: usize,
    action: Action,
    /// Byte source per output sample (parallel to track.samples).
    srcs: Vec<Src>,
    /// For copy tracks: decode time in output seconds per sample, for interleaving.
    /// Next sample to emit (stream mode / planning).
    cursor: usize,
    sec_per_tick: f64,
}

pub struct Export {
    container: Container,
    states: Vec<OutState>,
    mem: Vec<Vec<u8>>,
    ops: Vec<Op>,
    op_read: usize,
    pos: u64,
    stream: bool,
    mdat_start: u64,
    creation_time: u64,
    pub summary: Summary,
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

/// Speed as a reduced fraction p/q (2 decimal places).
pub fn speed_fraction(speed: f64) -> (u64, u64) {
    let p = (speed * 100.0).round().max(1.0) as u64;
    let q = 100u64;
    let g = gcd(p, q);
    (p / g, q / g)
}

/// Selects the decode-order sample range [k, j] needed to present [s, e).
pub fn select_range(t: &Track, s: f64, e: f64, preroll: usize) -> Option<(usize, usize)> {
    let n = t.samples.len();
    if n == 0 {
        return None;
    }
    let eps = 1e-6;
    let mut k: Option<usize> = None;
    let mut first_sync: Option<usize> = None;
    for (i, smp) in t.samples.iter().enumerate() {
        if smp.sync {
            if first_sync.is_none() {
                first_sync = Some(i);
            }
            if t.pt(smp) <= s + eps {
                k = Some(i);
            }
        }
    }
    let mut k = k.or(first_sync).unwrap_or(0);
    let mut j: Option<usize> = None;
    for i in k..n {
        let smp = &t.samples[i];
        let p = t.pt(smp);
        if p < e - eps && p + smp.dur as f64 / t.timescale as f64 > s + eps {
            j = Some(i);
        }
    }
    let j = j?;
    k = k.saturating_sub(preroll);
    Some((k, j))
}

fn even_floor(v: f64) -> u32 {
    let x = v.max(0.0).floor() as u32;
    x & !1
}

impl Export {
    pub fn new(mv: &Movie, st: &Settings) -> Result<Export> {
        let dur = mv.duration_sec();
        let speed = st.speed;
        if !(0.1..=16.0).contains(&speed) {
            return err("speed must be between 0.1× and 16×");
        }
        let (p, q) = speed_fraction(speed);
        let speed = p as f64 / q as f64;
        let mut s = st.start.max(0.0);
        let mut e = if dur > 0.0 { st.end.min(dur) } else { st.end };
        if !(e > s) {
            return err("the selection is empty: the end must be after the start");
        }
        let audio_mode = st.audio.as_str();
        // Snap the cut points to video frame boundaries so that every track is
        // cut at the same instant and the frame showing at `start` is kept.
        if audio_mode != "only" {
            let vt = mv
                .tracks
                .iter()
                .find(|t| t.kind == Kind::Video && t.tkhd_flags & 1 != 0)
                .or_else(|| mv.tracks.iter().find(|t| t.kind == Kind::Video));
            if let Some(t) = vt {
                let eps = 1e-6;
                let mut s_snap: Option<f64> = None;
                let mut e_snap: Option<f64> = None;
                for smp in &t.samples {
                    let pt = t.pt(smp);
                    let pe = pt + smp.dur as f64 / t.timescale as f64;
                    if pt <= s + eps && pe > s + eps {
                        s_snap = Some(s_snap.map_or(pt, |v: f64| v.max(pt)));
                    }
                    if pt >= e - eps {
                        e_snap = Some(e_snap.map_or(pt, |v: f64| v.min(pt)));
                    }
                }
                if let Some(v) = s_snap {
                    s = v.max(0.0);
                }
                if let Some(v) = e_snap {
                    if v > s {
                        e = v;
                    }
                }
            }
        }
        if !matches!(audio_mode, "keep" | "mute" | "only") {
            return err("invalid audio mode");
        }
        let mut notes = vec![];
        let video_idx = mv
            .tracks
            .iter()
            .position(|t| t.kind == Kind::Video && t.tkhd_flags & 1 != 0)
            .or_else(|| mv.tracks.iter().position(|t| t.kind == Kind::Video));
        let audio_idx: Vec<usize> = mv.tracks.iter().enumerate().filter(|(_, t)| t.kind == Kind::Audio).map(|(i, _)| i).collect();

        let container = if audio_mode == "only" {
            Container::M4a
        } else if mv.is_qt {
            Container::Mov
        } else {
            Container::Mp4
        };
        let ext = container.ext();

        let mut states: Vec<OutState> = vec![];
        let mut jobs: Vec<EncodeJob> = vec![];
        let mut plans: Vec<TrackPlan> = vec![];
        let mut next_id = 1u32;
        let mut copy_bytes = 0u64;
        let mut out_display: Option<(u32, u32)> = None;
        let mut index_bytes: u64 = 4096;

        // ---------------------------------------------------------------- video
        if audio_mode != "only" {
            match video_idx {
                None => {
                    if audio_idx.is_empty() {
                        return err("the file contains no video or audio track");
                    }
                    notes.push("no video track".into());
                }
                Some(vi) => {
                    let t = &mv.tracks[vi];
                    let rot = t.rotation();
                    let par = t.codec.pasp.map(|(a, b)| a as f64 / b as f64).unwrap_or(1.0);
                    // Pre-rotation display size (tkhd), falling back to coded size * PAR.
                    let (mut pre_w, mut pre_h) = ((t.tkhd_width as f64) / 65536.0, (t.tkhd_height as f64) / 65536.0);
                    if pre_w <= 0.0 || pre_h <= 0.0 {
                        pre_w = t.codec.width as f64 * par;
                        pre_h = t.codec.height as f64;
                    }
                    // Display size as the UI sees it (after rotation).
                    let (dw, dh) = if rot == 90 || rot == 270 { (pre_h, pre_w) } else { (pre_w, pre_h) };
                    let crop = st.crop.as_ref().filter(|c| {
                        !(c.x <= 0.5 && c.y <= 0.5 && (c.w - dw).abs() < 1.0 && (c.h - dh).abs() < 1.0)
                    });
                    let (k, j) = select_range(t, s, e, 0).ok_or_else(|| crate::bytes::Error("no video frames in the selected range".into()))?;
                    // Downscaling: factor applied to the (cropped) picture.
                    let (vis_w, vis_h) = crop.map_or((dw, dh), |c| (c.w.min(dw), c.h.min(dh)));
                    let short = vis_w.min(vis_h);
                    let scale = match st.resolution {
                        Some(r) if r >= 2 && (r as f64) < short - 0.5 => r as f64 / short,
                        _ => 1.0,
                    };
                    let full = Crop { x: 0.0, y: 0.0, w: dw, h: dh };
                    let encode = crop.is_some() || scale < 1.0 || st.reencode;
                    index_bytes += (j - k + 1) as u64 * 12;
                    if encode {
                        let c = crop.unwrap_or(&full);
                        if t.codec.webcodecs.is_none() {
                            return err(format!(
                                "cropping, resizing or compressing needs re-encoding, but this browser cannot decode {}",
                                t.codec.name
                            ));
                        }
                        if t.codec.width == 0 || t.codec.height == 0 {
                            return err("unknown video dimensions");
                        }
                        let (cx, cy) = (c.x.max(0.0), c.y.max(0.0));
                        let (cw, chh) = (c.w.min(dw - cx).max(2.0), c.h.min(dh - cy).max(2.0));
                        // Display rect -> pre-rotation rect.
                        let (u, v, w, h) = match rot {
                            90 => (cy, pre_h - cx - cw, chh, cw),
                            180 => (pre_w - cx - cw, pre_h - cy - chh, cw, chh),
                            270 => (pre_w - cy - chh, cx, chh, cw),
                            _ => (cx, cy, cw, chh),
                        };
                        // Pre-rotation display -> coded pixels.
                        let sx = t.codec.width as f64 / pre_w;
                        let sy = t.codec.height as f64 / pre_h;
                        let (x, y, w, h) = (u * sx, v * sy, w * sx, h * sy);
                        let x0 = even_floor(x.round()).min(t.codec.width.saturating_sub(2));
                        let y0 = even_floor(y.round()).min(t.codec.height.saturating_sub(2));
                        let w0 = even_floor(w.round()).max(2).min((t.codec.width - x0) & !1);
                        let h0 = even_floor(h.round()).max(2).min((t.codec.height - y0) & !1);
                        let out_w = if scale < 1.0 { even_floor((w0 as f64 * scale).round()).max(2) } else { w0 };
                        let out_h = if scale < 1.0 { even_floor((h0 as f64 * scale).round()).max(2) } else { h0 };
                        let dur_src = t.media_duration_sec().max(1e-6);
                        let fps = t.sample_count as f64 / dur_src;
                        let out = states.len();
                        jobs.push(EncodeJob {
                            out,
                            src: vi,
                            kind: "video",
                            codec: t.codec.webcodecs.clone(),
                            pcm: None,
                            first: k,
                            last: j,
                            coded_width: t.codec.width,
                            coded_height: t.codec.height,
                            crop_x: x0,
                            crop_y: y0,
                            crop_w: w0,
                            crop_h: h0,
                            channels: 0,
                            sample_rate: 0.0,
                            src_bitrate: t.total_bytes as f64 * 8.0 / dur_src,
                            fps,
                            out_width: out_w,
                            out_height: out_h,
                        });
                        // Pre-rotation display size of the cropped output (keeps pixel aspect).
                        let ow = out_w as f64 * pre_w / t.codec.width as f64;
                        let oh = out_h as f64 * pre_h / t.codec.height as f64;
                        out_display = Some(if rot == 90 || rot == 270 { (oh.round() as u32, ow.round() as u32) } else { (ow.round() as u32, oh.round() as u32) });
                        let mut matrix = t.matrix;
                        let fx = |v: f64| (v * 65536.0).round() as i32;
                        match rot {
                            90 => { matrix[6] = fx(oh); matrix[7] = 0; }
                            180 => { matrix[6] = fx(ow); matrix[7] = fx(oh); }
                            270 => { matrix[6] = 0; matrix[7] = fx(ow); }
                            _ => { matrix[6] = 0; matrix[7] = 0; }
                        }
                        let mut ts = t.timescale as u64 * p;
                        if ts > 1_000_000 {
                            ts = 90000;
                        }
                        let tr = OutTrack {
                            id: next_id,
                            kind: Kind::Video,
                            handler: *b"vide",
                            handler_name: t.handler_name.clone(),
                            timescale: ts as u32,
                            language: t.language.clone(),
                            tkhd_flags: 3,
                            layer: 0,
                            alt_group: 0,
                            volume: 0,
                            matrix,
                            width: (ow * 65536.0).round() as u32,
                            height: (oh * 65536.0).round() as u32,
                            media_header: vec![],
                            stsd: vec![],
                            samples: vec![],
                            derive_dts: true,
                            last_dur: 0,
                            edit_empty: 0.0,
                            edit_media_time: 0,
                            edit_seg: None,
                        };
                        plans.push(TrackPlan { out, src: vi, kind: "video", action: Action::Encode, codec: t.codec.name.clone() });
                        states.push(OutState { sec_per_tick: 1.0 / tr.timescale as f64, track: tr, src: vi, action: Action::Encode, srcs: vec![], cursor: 0 });
                        next_id += 1;
                    } else {
                        let out = states.len();
                        let (tr, srcs, bytes) = copy_track(t, next_id, k, j, s, e, p, q);
                        copy_bytes += bytes;
                        out_display = Some((dw.round() as u32, dh.round() as u32));
                        plans.push(TrackPlan { out, src: vi, kind: "video", action: Action::Copy, codec: t.codec.name.clone() });
                        states.push(OutState { sec_per_tick: 1.0 / tr.timescale as f64, track: tr, src: vi, action: Action::Copy, srcs, cursor: 0 });
                        next_id += 1;
                    }
                }
            }
        }

        // ---------------------------------------------------------------- audio
        if audio_mode != "mute" {
            if audio_idx.is_empty() && audio_mode == "only" {
                return err("the file has no audio track to extract");
            }
            for &ai in &audio_idx {
                let t = &mv.tracks[ai];
                let frame_sec = t.samples.first().map(|x| x.dur as f64 / t.timescale as f64 / x.count as f64).unwrap_or(0.02);
                let is_grouped = t.samples.first().map_or(false, |x| x.count > 1);
                let preroll = if is_grouped || t.codec.pcm.is_some() { 0 } else { ((0.08 / frame_sec.max(1e-4)).ceil() as usize).clamp(1, 8) };
                let Some((k, j)) = select_range(t, s, e, preroll) else {
                    notes.push(format!("audio track {} has no samples in the selected range", t.id));
                    continue;
                };
                index_bytes += if p == q { (j - k + 1) as u64 * 12 } else { ((e - s) / speed * 48000.0 / 1024.0) as u64 * 12 };
                if p == q {
                    let out = states.len();
                    let (tr, srcs, bytes) = copy_track(t, next_id, k, j, s, e, p, q);
                    copy_bytes += bytes;
                    plans.push(TrackPlan { out, src: ai, kind: "audio", action: Action::Copy, codec: t.codec.name.clone() });
                    states.push(OutState { sec_per_tick: 1.0 / tr.timescale as f64, track: tr, src: ai, action: Action::Copy, srcs, cursor: 0 });
                    next_id += 1;
                } else {
                    if t.codec.webcodecs.is_none() && t.codec.pcm.is_none() {
                        return err(format!(
                            "changing the speed requires re-encoding the audio, but {} audio cannot be decoded in the browser. Mute the audio or keep 1× speed.",
                            t.codec.name
                        ));
                    }
                    let out = states.len();
                    jobs.push(EncodeJob {
                        out,
                        src: ai,
                        kind: "audio",
                        codec: t.codec.webcodecs.clone(),
                        pcm: t.codec.pcm,
                        first: k,
                        last: j,
                        coded_width: 0,
                        coded_height: 0,
                        crop_x: 0,
                        crop_y: 0,
                        crop_w: 0,
                        crop_h: 0,
                        channels: t.codec.channels,
                        sample_rate: t.codec.sample_rate,
                        src_bitrate: t.total_bytes as f64 * 8.0 / t.media_duration_sec().max(1e-6),
                        fps: 0.0,
                        out_width: 0,
                        out_height: 0,
                    });
                    let tr = OutTrack {
                        id: next_id,
                        kind: Kind::Audio,
                        handler: *b"soun",
                        handler_name: t.handler_name.clone(),
                        timescale: 48000,
                        language: t.language.clone(),
                        tkhd_flags: if t.tkhd_flags & 7 == 0 { 3 } else { t.tkhd_flags },
                        layer: 0,
                        alt_group: t.alt_group,
                        volume: 0x0100,
                        matrix: crate::mp4::mux::IDENTITY,
                        width: 0,
                        height: 0,
                        media_header: vec![],
                        stsd: vec![],
                        samples: vec![],
                        derive_dts: true,
                        last_dur: 0,
                        edit_empty: 0.0,
                        edit_media_time: 0,
                        edit_seg: None,
                    };
                    plans.push(TrackPlan { out, src: ai, kind: "audio", action: Action::Encode, codec: t.codec.name.clone() });
                    states.push(OutState { sec_per_tick: 1.0 / 48000.0, track: tr, src: ai, action: Action::Encode, srcs: vec![], cursor: 0 });
                    next_id += 1;
                }
            }
        }
        if states.is_empty() {
            return err("nothing to export: no tracks remain after applying the settings");
        }
        let stream = jobs.iter().any(|j| j.kind == "video");
        let summary = Summary {
            container: match container {
                Container::Mp4 => "mp4",
                Container::Mov => "mov",
                Container::M4a => "m4a",
            },
            ext,
            tracks: plans,
            jobs,
            duration: (e - s) / speed,
            copy_bytes,
            start: s,
            end: e,
            speed,
            notes,
            out_display,
            index_bytes,
        };
        Ok(Export {
            container,
            states,
            mem: vec![],
            ops: vec![],
            op_read: 0,
            pos: 0,
            stream,
            mdat_start: 0,
            creation_time: mv.creation_time,
            summary,
        })
    }

    pub fn is_stream(&self) -> bool {
        self.stream
    }

    /// Sets the sample description and timing for an encoded output track.
    pub fn set_encoded_config(&mut self, out: usize, stsd: Vec<u8>, timescale: u32, edit_media_time: i64, seg_seconds: Option<f64>) -> Result<()> {
        let st = self.states.get_mut(out).ok_or_else(|| crate::bytes::Error("bad track".into()))?;
        if st.action != Action::Encode {
            return err("track is not encoded");
        }
        st.track.stsd = stsd;
        if timescale > 0 {
            st.track.timescale = timescale;
            st.sec_per_tick = 1.0 / timescale as f64;
        }
        st.track.edit_media_time = edit_media_time;
        if let Some(sec) = seg_seconds.filter(|v| *v > 0.0) {
            st.track.edit_seg = Some(sec);
        }
        Ok(())
    }

    pub fn encoded_timescale(&self, out: usize) -> u32 {
        self.states.get(out).map(|s| s.track.timescale).unwrap_or(0)
    }

    /// Adds an encoded audio sample held in memory (plan mode and stream mode).
    pub fn add_encoded_mem(&mut self, out: usize, data: Vec<u8>, pts: i64, dur: u32, sync: bool) -> Result<()> {
        let idx = self.mem.len();
        let st = self.states.get_mut(out).ok_or_else(|| crate::bytes::Error("bad track".into()))?;
        let size = data.len() as u32;
        self.mem.push(data);
        st.track.samples.push(OutSample { offset: 0, size, count: 1, dts: pts, pts, dur, sync, sdi: 1 });
        st.track.last_dur = dur;
        st.srcs.push(Src::Mem(idx));
        Ok(())
    }

    fn header_len(&self) -> u64 {
        ftyp(self.container).len() as u64
    }

    // --------------------------------------------------------------- plan mode

    /// Plan mode (no video re-encode): lays out the file with moov first
    /// (fast start) and queues all operations.
    pub fn plan(&mut self) -> Result<()> {
        if self.stream {
            return err("plan() is not available when video is re-encoded");
        }
        for st in &mut self.states {
            st.track.finalize_timing();
        }
        // Drop tracks that ended up empty (e.g. audio that failed to produce samples).
        self.states.retain(|s| !s.track.samples.is_empty());
        if self.states.is_empty() {
            return err("nothing to write");
        }
        // Decide interleaving order.
        let order = self.interleave_order();
        // Assign relative offsets.
        let mut rel = 0u64;
        for &(ti, si) in &order {
            let s = &mut self.states[ti].track.samples[si];
            s.offset = rel;
            rel += s.size as u64;
        }
        let payload = rel;
        let ftyp_b = ftyp(self.container);
        let tracks: Vec<OutTrack> = self.states.iter().map(|s| s.track.clone()).collect();
        let mut opts = MoovOpts {
            container: self.container,
            movie_timescale: 90000,
            creation_time: self.creation_time,
            base: 0,
            force_co64: false,
        };
        let probe = build_moov(&tracks, &opts);
        let est_end = ftyp_b.len() as u64 + probe.len() as u64 + 16 + payload;
        opts.force_co64 = est_end > u32::MAX as u64 - 1024;
        let probe = build_moov(&tracks, &opts);
        opts.base = ftyp_b.len() as u64 + probe.len() as u64 + 16;
        let moov = build_moov(&tracks, &opts);
        if moov.len() != probe.len() {
            return err("internal error: moov size changed");
        }
        let mut header = ftyp_b;
        header.extend_from_slice(&moov);
        header.extend_from_slice(&mdat_header(payload));
        self.pos = header.len() as u64;
        self.ops.push(Op::Bytes(header));
        for &(ti, si) in &order {
            let size = self.states[ti].track.samples[si].size as u64;
            let src = self.states[ti].srcs[si];
            self.push_src(src, size);
        }
        Ok(())
    }

    fn push_src(&mut self, src: Src, size: u64) {
        match src {
            Src::File(off) => {
                if let Some(Op::Copy { src, len }) = self.ops.last_mut() {
                    if *src + *len == off && *len + size <= 64 << 20 {
                        *len += size;
                        self.pos += size;
                        return;
                    }
                }
                self.ops.push(Op::Copy { src: off, len: size });
            }
            Src::Mem(i) => {
                let data = std::mem::take(&mut self.mem[i]);
                if let Some(Op::Bytes(b)) = self.ops.last_mut() {
                    if b.len() < 1 << 20 {
                        b.extend_from_slice(&data);
                        self.pos += size;
                        return;
                    }
                }
                self.ops.push(Op::Bytes(data));
            }
            Src::External => self.ops.push(Op::External { len: size }),
        }
        self.pos += size;
    }

    /// Returns (state index, sample index) in write order.
    fn interleave_order(&self) -> Vec<(usize, usize)> {
        let all_copy = self.states.iter().all(|s| s.action == Action::Copy);
        let mut order: Vec<(usize, usize)> = Vec::with_capacity(self.states.iter().map(|s| s.track.samples.len()).sum());
        if all_copy {
            // Keep the source file's own interleaving: maximal contiguous copies.
            for (ti, st) in self.states.iter().enumerate() {
                for si in 0..st.track.samples.len() {
                    order.push((ti, si));
                }
            }
            let key = |&(ti, si): &(usize, usize)| match self.states[ti].srcs[si] {
                Src::File(o) => o,
                _ => u64::MAX,
            };
            order.sort_by_key(key);
            return order;
        }
        // Time-based interleaving in ~0.5 s runs.
        let mut cur = vec![0usize; self.states.len()];
        loop {
            let mut best: Option<(usize, f64)> = None;
            for (ti, st) in self.states.iter().enumerate() {
                if cur[ti] < st.track.samples.len() {
                    let t = st.track.samples[cur[ti]].dts as f64 * st.sec_per_tick;
                    if best.map_or(true, |b| t < b.1) {
                        best = Some((ti, t));
                    }
                }
            }
            let Some((ti, t0)) = best else { break };
            let st = &self.states[ti];
            while cur[ti] < st.track.samples.len() {
                let t = st.track.samples[cur[ti]].dts as f64 * st.sec_per_tick;
                if t > t0 + 0.5 {
                    break;
                }
                order.push((ti, cur[ti]));
                cur[ti] += 1;
            }
        }
        order
    }

    // ------------------------------------------------------------- stream mode

    /// Stream mode: queues ftyp + mdat header. Encoded audio (if any) must
    /// already have been added with `add_encoded_mem`.
    pub fn stream_begin(&mut self) -> Result<()> {
        if !self.stream {
            return err("stream mode not active");
        }
        for st in &mut self.states {
            if st.action == Action::Copy || st.track.kind == Kind::Audio {
                st.track.finalize_timing();
            }
        }
        let f = ftyp(self.container);
        self.mdat_start = f.len() as u64;
        let mut h = f;
        h.extend_from_slice(&mdat_header(0));
        self.pos = h.len() as u64;
        self.ops.push(Op::Bytes(h));
        Ok(())
    }

    fn flush_others_until(&mut self, video_out: usize, t_sec: f64) {
        loop {
            // Pick the non-video track with the earliest pending sample before t.
            let mut best: Option<(usize, f64)> = None;
            for (ti, st) in self.states.iter().enumerate() {
                if ti == video_out || st.cursor >= st.track.samples.len() {
                    continue;
                }
                let t = st.track.samples[st.cursor].dts as f64 * st.sec_per_tick;
                if t <= t_sec && best.map_or(true, |b| t < b.1) {
                    best = Some((ti, t));
                }
            }
            let Some((ti, _)) = best else { break };
            let si = self.states[ti].cursor;
            self.states[ti].cursor += 1;
            let pos = self.pos;
            let size = self.states[ti].track.samples[si].size as u64;
            self.states[ti].track.samples[si].offset = pos;
            let src = self.states[ti].srcs[si];
            self.push_src(src, size);
        }
    }

    /// Stream mode: registers an encoded video sample. Queues pending audio
    /// first, then an `External` op for the caller to write the chunk bytes.
    pub fn stream_video(&mut self, out: usize, len: u32, pts: i64, dur: u32, sync: bool) -> Result<()> {
        let tsec = pts as f64 * self.states.get(out).map(|s| s.sec_per_tick).unwrap_or(0.0);
        self.flush_others_until(out, tsec + 0.25);
        let pos = self.pos;
        let st = self.states.get_mut(out).ok_or_else(|| crate::bytes::Error("bad track".into()))?;
        st.track.samples.push(OutSample { offset: pos, size: len, count: 1, dts: pts, pts, dur, sync, sdi: 1 });
        st.track.last_dur = dur;
        st.srcs.push(Src::External);
        st.cursor = st.track.samples.len();
        self.push_src(Src::External, len as u64);
        Ok(())
    }

    /// Stream mode: flushes remaining samples, appends moov and patches the mdat size.
    pub fn stream_finish(&mut self) -> Result<()> {
        self.flush_others_until(usize::MAX, f64::INFINITY);
        for st in &mut self.states {
            st.track.finalize_timing();
        }
        self.states.retain(|s| !s.track.samples.is_empty());
        if self.states.is_empty() {
            return err("nothing was encoded");
        }
        let payload = self.pos - self.mdat_start - 16;
        let tracks: Vec<OutTrack> = self.states.iter().map(|s| s.track.clone()).collect();
        let opts = MoovOpts {
            container: self.container,
            movie_timescale: 90000,
            creation_time: self.creation_time,
            base: 0,
            force_co64: false,
        };
        let moov = build_moov(&tracks, &opts);
        self.pos += moov.len() as u64;
        self.ops.push(Op::Bytes(moov));
        self.ops.push(Op::Patch { pos: self.mdat_start + 8, bytes: (payload + 16).to_be_bytes().to_vec() });
        Ok(())
    }

    /// Pops the next queued operation.
    pub fn next_op(&mut self) -> Option<Op> {
        if self.op_read < self.ops.len() {
            let op = std::mem::replace(&mut self.ops[self.op_read], Op::Bytes(vec![]));
            self.op_read += 1;
            if self.op_read == self.ops.len() {
                self.ops.clear();
                self.op_read = 0;
            }
            Some(op)
        } else {
            None
        }
    }

    pub fn output_size(&self) -> u64 {
        self.pos
    }
}

/// Builds an output track that copies samples [k, j] of `t`, trimmed to
/// [s, e) via an edit list and retimed by speed p/q.
/// Returns (track, sources, bytes).
fn copy_track(t: &Track, id: u32, k: usize, j: usize, s: f64, e: f64, p: u64, q: u64) -> (OutTrack, Vec<Src>, u64) {
    let speed = p as f64 / q as f64;
    let mut m = p;
    if (t.timescale as u64) * m > 0x7fff_ffff {
        m = 1;
    }
    let ts_out = t.timescale as u64 * m;
    // out ticks = in ticks * m / speed = in ticks * m * q / p
    let scale = |x: i64| -> i64 {
        if m == p {
            x * q as i64
        } else {
            ((x as f64) * (m as f64) * (q as f64) / (p as f64)).round() as i64
        }
    };
    // Uniform PCM groups can be cut at exact sample boundaries.
    let mut src_samples: Vec<crate::mp4::Sample> = t.samples[k..=j].to_vec();
    let ts = t.timescale as f64;
    if let Some(first) = src_samples.first_mut() {
        if first.count > 1 && first.dur % first.count == 0 && first.size % first.count == 0 {
            let ud = (first.dur / first.count) as f64;
            let us = first.size / first.count;
            let skip = (((s - t.pt(first)) * ts / ud).floor().max(0.0) as u32).min(first.count - 1);
            first.offset += (skip * us) as u64;
            first.size -= skip * us;
            first.dts += (skip as f64 * ud) as i64;
            first.dur -= (skip as f64 * ud) as u32;
            first.count -= skip;
        }
    }
    if let Some(last) = src_samples.last_mut() {
        if last.count > 1 && last.dur % last.count == 0 && last.size % last.count == 0 {
            let ud = (last.dur / last.count) as f64;
            let us = last.size / last.count;
            let keep = (((e - t.pt(last)) * ts / ud).ceil().max(1.0) as u32).min(last.count);
            last.size = keep * us;
            last.dur = (keep as f64 * ud) as u32;
            last.count = keep;
        }
    }
    let base_dts = src_samples[0].dts;
    let mut samples = Vec::with_capacity(j - k + 1);
    let mut srcs = Vec::with_capacity(j - k + 1);
    let mut bytes = 0u64;
    let mut p0 = f64::MAX;
    let mut pend = f64::MIN;
    for smp in &src_samples {
        let dts = scale(smp.dts - base_dts);
        let next = scale(smp.dts + smp.dur as i64 - base_dts);
        let pts = dts + scale(smp.cto as i64);
        let pt = t.pt(smp);
        p0 = p0.min(pt);
        pend = pend.max(pt + smp.dur as f64 / t.timescale as f64);
        samples.push(OutSample {
            offset: 0,
            size: smp.size,
            count: smp.count,
            dts,
            pts,
            dur: (next - dts).max(0) as u32,
            sync: smp.sync,
            sdi: smp.sdi,
        });
        srcs.push(Src::File(smp.offset));
        bytes += smp.size as u64;
    }
    if let Some(seg) = t.edit.seg {
        if !t.edit.complex {
            pend = pend.min(t.edit.lead + seg);
        }
    }
    let media_start = s.max(p0);
    let empty = ((p0 - s).max(0.0)) / speed;
    let in_ticks = (media_start - t.edit.lead) * t.timescale as f64 + t.edit.media_time as f64 - base_dts as f64;
    let mt = (in_ticks * m as f64 * q as f64 / p as f64).round().max(0.0) as i64;
    let seg = ((e.min(pend) - media_start).max(0.0)) / speed;
    let tr = OutTrack {
        id,
        kind: t.kind,
        handler: t.handler,
        handler_name: t.handler_name.clone(),
        timescale: ts_out as u32,
        language: t.language.clone(),
        tkhd_flags: if t.tkhd_flags & 7 == 0 { 3 } else { t.tkhd_flags },
        layer: t.layer,
        alt_group: t.alt_group,
        volume: t.volume,
        matrix: t.matrix,
        width: t.tkhd_width,
        height: t.tkhd_height,
        media_header: t.media_header.clone(),
        stsd: t.stsd.clone(),
        samples,
        derive_dts: false,
        last_dur: 0,
        edit_empty: empty,
        edit_media_time: mt,
        edit_seg: Some(seg),
    };
    (tr, srcs, bytes)
}
