//! MP4 / MOV muxer: builds ftyp, moov and sample tables for output tracks.

use super::Kind;
use crate::bytes::Wr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Container {
    Mp4,
    Mov,
    M4a,
}

impl Container {
    pub fn ext(&self) -> &'static str {
        match self {
            Container::Mp4 => "mp4",
            Container::Mov => "mov",
            Container::M4a => "m4a",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct OutSample {
    pub offset: u64,
    pub size: u32,
    pub count: u32,
    pub dts: i64,
    pub pts: i64,
    /// Total duration of the sample (all `count` units).
    pub dur: u32,
    pub sync: bool,
    pub sdi: u32,
}

#[derive(Debug, Clone)]
pub struct OutTrack {
    pub id: u32,
    pub kind: Kind,
    pub handler: [u8; 4],
    pub handler_name: String,
    pub timescale: u32,
    pub language: String,
    pub tkhd_flags: u32,
    pub layer: i16,
    pub alt_group: i16,
    pub volume: i16,
    pub matrix: [i32; 9],
    pub width: u32,
    pub height: u32,
    pub media_header: Vec<u8>,
    pub stsd: Vec<u8>,
    pub samples: Vec<OutSample>,
    /// When true, dts and durations are derived from pts at finalization
    /// (encoded tracks). Otherwise dts/dur are taken as given.
    pub derive_dts: bool,
    pub last_dur: u32,
    /// Leading empty edit (seconds of output time).
    pub edit_empty: f64,
    /// Media time where presentation starts (track ticks).
    pub edit_media_time: i64,
    /// Presented duration in seconds (None: until the end of the media).
    pub edit_seg: Option<f64>,
}

pub const IDENTITY: [i32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];

impl OutTrack {
    /// Fills dts/dur from pts for encoded tracks. Idempotent.
    pub fn finalize_timing(&mut self) {
        if !self.derive_dts || self.samples.is_empty() {
            return;
        }
        let mut sorted: Vec<i64> = self.samples.iter().map(|s| s.pts).collect();
        sorted.sort_unstable();
        let mut shift = 0i64;
        for (i, s) in self.samples.iter().enumerate() {
            shift = shift.max(sorted[i] - s.pts);
        }
        let n = self.samples.len();
        for i in 0..n {
            self.samples[i].dts = sorted[i] - shift;
        }
        for i in 0..n {
            let d = if i + 1 < n {
                (self.samples[i + 1].dts - self.samples[i].dts).max(0)
            } else {
                self.last_dur as i64
            };
            self.samples[i].dur = d.min(u32::MAX as i64) as u32;
        }
        self.edit_media_time += shift;
        self.derive_dts = false;
    }

    fn media_duration(&self) -> u64 {
        self.samples.iter().map(|s| s.dur as u64).sum()
    }

    /// Presented duration in seconds of the main edit.
    pub fn presented_seconds(&self) -> f64 {
        if let Some(s) = self.edit_seg {
            return s.max(0.0);
        }
        let mut end = i64::MIN;
        for s in &self.samples {
            end = end.max(s.pts + s.dur as i64);
        }
        if self.samples.is_empty() {
            return 0.0;
        }
        ((end - self.edit_media_time).max(0)) as f64 / self.timescale as f64
    }
}

pub fn ftyp(c: Container) -> Vec<u8> {
    let mut w = Wr::new();
    w.begin(b"ftyp");
    match c {
        Container::Mp4 => {
            w.bytes(b"isom");
            w.u32(0x200);
            for b in [b"isom", b"iso2", b"avc1", b"mp41"] {
                w.bytes(b);
            }
        }
        Container::Mov => {
            w.bytes(b"qt  ");
            w.u32(0x2005_0300);
            w.bytes(b"qt  ");
        }
        Container::M4a => {
            w.bytes(b"M4A ");
            w.u32(0x200);
            for b in [b"M4A ", b"isom", b"iso2", b"mp41"] {
                w.bytes(b);
            }
        }
    }
    w.end();
    w.b
}

fn lang_code(l: &str) -> u16 {
    let b = l.as_bytes();
    if b.len() == 3 && b.iter().all(|c| c.is_ascii_lowercase()) {
        (((b[0] - 0x60) as u16) << 10) | (((b[1] - 0x60) as u16) << 5) | ((b[2] - 0x60) as u16)
    } else {
        0x55c4 // "und"
    }
}

fn mac_epoch_now(creation: u64) -> u64 {
    creation
}

fn full_vt(w: &mut Wr, typ: &[u8; 4], big: bool) {
    w.begin_full(typ, if big { 1 } else { 0 }, 0);
}

pub struct MoovOpts {
    pub container: Container,
    pub movie_timescale: u32,
    pub creation_time: u64,
    /// Added to every sample offset.
    pub base: u64,
    pub force_co64: bool,
}

/// Builds the `moov` box. Tracks must have final timing (see `finalize_timing`).
pub fn build_moov(tracks: &[OutTrack], o: &MoovOpts) -> Vec<u8> {
    let qt = o.container == Container::Mov;
    let mts = o.movie_timescale as f64;
    let ct = mac_epoch_now(o.creation_time);
    let mut w = Wr::new();
    w.begin(b"moov");

    // Per-track edit durations (movie timescale).
    let mut tk_durs = vec![];
    for t in tracks {
        let empty = (t.edit_empty * mts).round().max(0.0) as u64;
        // Floor: rounding up could expose the first frame after the cut.
        let seg = (t.presented_seconds() * mts + 1e-6).floor().max(0.0) as u64;
        tk_durs.push((empty, seg));
    }
    let movie_dur = tk_durs.iter().map(|(e, s)| e + s).max().unwrap_or(0);
    let next_id = tracks.iter().map(|t| t.id).max().unwrap_or(0) + 1;

    let big = movie_dur > u32::MAX as u64 || ct > u32::MAX as u64;
    full_vt(&mut w, b"mvhd", big);
    if big {
        w.u64(ct);
        w.u64(ct);
        w.u32(o.movie_timescale);
        w.u64(movie_dur);
    } else {
        w.u32(ct as u32);
        w.u32(ct as u32);
        w.u32(o.movie_timescale);
        w.u32(movie_dur as u32);
    }
    w.u32(0x0001_0000);
    w.u16(0x0100);
    w.zeros(10);
    for m in IDENTITY {
        w.i32(m);
    }
    w.zeros(24);
    w.u32(next_id);
    w.end();

    for (ti, t) in tracks.iter().enumerate() {
        let (empty, seg) = tk_durs[ti];
        let tk_dur = empty + seg;
        w.begin(b"trak");
        let big = tk_dur > u32::MAX as u64 || ct > u32::MAX as u64;
        w.begin_full(b"tkhd", if big { 1 } else { 0 }, if t.tkhd_flags & 7 == 0 { 3 } else { t.tkhd_flags & 0xf });
        if big {
            w.u64(ct);
            w.u64(ct);
            w.u32(t.id);
            w.u32(0);
            w.u64(tk_dur);
        } else {
            w.u32(ct as u32);
            w.u32(ct as u32);
            w.u32(t.id);
            w.u32(0);
            w.u32(tk_dur as u32);
        }
        w.zeros(8);
        w.i16(t.layer);
        w.i16(t.alt_group);
        w.i16(if t.kind == Kind::Audio { if t.volume == 0 { 0x0100 } else { t.volume } } else { 0 });
        w.u16(0);
        for m in t.matrix {
            w.i32(m);
        }
        w.u32(if t.kind == Kind::Video { t.width } else { 0 });
        w.u32(if t.kind == Kind::Video { t.height } else { 0 });
        w.end();

        // Edit list.
        w.begin(b"edts");
        let entries = if empty > 0 { 2 } else { 1 };
        let big_e = seg > u32::MAX as u64 || empty > u32::MAX as u64 || t.edit_media_time > i32::MAX as i64;
        w.begin_full(b"elst", if big_e { 1 } else { 0 }, 0);
        w.u32(entries);
        let put = |w: &mut Wr, d: u64, mt: i64| {
            if big_e {
                w.u64(d);
                w.i64(mt);
            } else {
                w.u32(d as u32);
                w.i32(mt as i32);
            }
            w.u32(0x0001_0000);
        };
        if empty > 0 {
            put(&mut w, empty, -1);
        }
        put(&mut w, seg, t.edit_media_time.max(0));
        w.end();
        w.end();

        w.begin(b"mdia");
        let mdur = t.media_duration();
        let big = mdur > u32::MAX as u64 || ct > u32::MAX as u64;
        full_vt(&mut w, b"mdhd", big);
        if big {
            w.u64(ct);
            w.u64(ct);
            w.u32(t.timescale);
            w.u64(mdur);
        } else {
            w.u32(ct as u32);
            w.u32(ct as u32);
            w.u32(t.timescale);
            w.u32(mdur as u32);
        }
        w.u16(lang_code(&t.language));
        w.u16(0);
        w.end();

        w.begin_full(b"hdlr", 0, 0);
        if qt {
            w.bytes(b"mhlr");
        } else {
            w.u32(0);
        }
        w.bytes(&t.handler);
        w.zeros(12);
        let name = if t.handler_name.is_empty() {
            match t.kind {
                Kind::Video => "VideoHandler",
                Kind::Audio => "SoundHandler",
                Kind::Other => "Handler",
            }
            .to_string()
        } else {
            t.handler_name.clone()
        };
        let name: String = name.chars().take(200).collect();
        if qt {
            w.u8(name.len() as u8);
            w.bytes(name.as_bytes());
        } else {
            w.bytes(name.as_bytes());
            w.u8(0);
        }
        w.end();

        w.begin(b"minf");
        if !t.media_header.is_empty() {
            w.bytes(&t.media_header);
        } else if t.kind == Kind::Video {
            w.begin_full(b"vmhd", 0, 1);
            w.zeros(8);
            w.end();
        } else {
            w.begin_full(b"smhd", 0, 0);
            w.zeros(4);
            w.end();
        }
        if qt {
            w.begin_full(b"hdlr", 0, 0);
            w.bytes(b"dhlr");
            w.bytes(b"alis");
            w.zeros(12);
            let n = b"DataHandler";
            w.u8(n.len() as u8);
            w.bytes(n);
            w.end();
        }
        w.begin(b"dinf");
        w.begin_full(b"dref", 0, 0);
        w.u32(1);
        w.begin_full(if qt { b"alis" } else { b"url " }, 0, 1);
        w.end();
        w.end();
        w.end();
        write_stbl(&mut w, t, o);
        w.end(); // minf
        w.end(); // mdia
        w.end(); // trak
    }
    w.end(); // moov
    w.b
}

fn write_stbl(w: &mut Wr, t: &OutTrack, o: &MoovOpts) {
    w.begin(b"stbl");
    w.bytes(&t.stsd);

    // stts
    let mut stts: Vec<(u32, u32)> = vec![];
    let push_run = |v: &mut Vec<(u32, u32)>, c: u32, d: u32| {
        if c == 0 {
            return;
        }
        if let Some(l) = v.last_mut() {
            if l.1 == d {
                l.0 += c;
                return;
            }
        }
        v.push((c, d));
    };
    for s in &t.samples {
        if s.count > 1 {
            let unit = s.dur / s.count;
            let rem = s.dur - unit * (s.count - 1);
            push_run(&mut stts, s.count - 1, unit);
            push_run(&mut stts, 1, rem);
        } else {
            push_run(&mut stts, 1, s.dur);
        }
    }
    w.begin_full(b"stts", 0, 0);
    w.u32(stts.len() as u32);
    for (c, d) in &stts {
        w.u32(*c);
        w.u32(*d);
    }
    w.end();

    // ctts
    let any_cto = t.samples.iter().any(|s| s.pts != s.dts);
    if any_cto {
        let neg = t.samples.iter().any(|s| s.pts < s.dts);
        let mut runs: Vec<(u32, i32)> = vec![];
        for s in &t.samples {
            let c = (s.pts - s.dts).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
            match runs.last_mut() {
                Some(l) if l.1 == c => l.0 += s.count,
                _ => runs.push((s.count, c)),
            }
        }
        w.begin_full(b"ctts", if neg { 1 } else { 0 }, 0);
        w.u32(runs.len() as u32);
        for (c, o) in &runs {
            w.u32(*c);
            w.i32(*o);
        }
        w.end();
    }

    // stss
    if t.samples.iter().any(|s| !s.sync) {
        let mut idx: Vec<u32> = vec![];
        let mut n = 1u32;
        for s in &t.samples {
            if s.sync {
                for k in 0..s.count {
                    idx.push(n + k);
                }
            }
            n += s.count;
        }
        w.begin_full(b"stss", 0, 0);
        w.u32(idx.len() as u32);
        for i in idx {
            w.u32(i);
        }
        w.end();
    }

    // Chunks
    struct Chunk {
        off: u64,
        n: u32,
        sdi: u32,
    }
    let mut chunks: Vec<Chunk> = vec![];
    let mut prev_end = u64::MAX;
    let mut prev_sdi = u32::MAX;
    for s in &t.samples {
        let off = s.offset + o.base;
        if off == prev_end && s.sdi == prev_sdi && chunks.last().map_or(false, |c| c.n < 4096) {
            chunks.last_mut().unwrap().n += s.count;
        } else {
            chunks.push(Chunk { off, n: s.count, sdi: s.sdi });
        }
        prev_end = off + s.size as u64;
        prev_sdi = s.sdi;
    }
    // stsc
    let mut stsc: Vec<(u32, u32, u32)> = vec![];
    for (i, c) in chunks.iter().enumerate() {
        match stsc.last() {
            Some(l) if l.1 == c.n && l.2 == c.sdi => {}
            _ => stsc.push((i as u32 + 1, c.n, c.sdi)),
        }
    }
    w.begin_full(b"stsc", 0, 0);
    w.u32(stsc.len() as u32);
    for (a, b, c) in &stsc {
        w.u32(*a);
        w.u32(*b);
        w.u32(*c);
    }
    w.end();

    // stsz
    let total: u64 = t.samples.iter().map(|s| s.count as u64).sum();
    let first_unit = t.samples.first().map(|s| s.size / s.count.max(1)).unwrap_or(0);
    let uniform = t.samples.iter().all(|s| s.size == first_unit * s.count);
    w.begin_full(b"stsz", 0, 0);
    if uniform && !t.samples.is_empty() {
        w.u32(first_unit);
        w.u32(total as u32);
    } else {
        w.u32(0);
        w.u32(total as u32);
        for s in &t.samples {
            if s.count > 1 {
                let unit = s.size / s.count;
                let rem = s.size - unit * (s.count - 1);
                for _ in 0..s.count - 1 {
                    w.u32(unit);
                }
                w.u32(rem);
            } else {
                w.u32(s.size);
            }
        }
    }
    w.end();

    // stco / co64
    let max_off = chunks.iter().map(|c| c.off).max().unwrap_or(0);
    if o.force_co64 || max_off > u32::MAX as u64 {
        w.begin_full(b"co64", 0, 0);
        w.u32(chunks.len() as u32);
        for c in &chunks {
            w.u64(c.off);
        }
    } else {
        w.begin_full(b"stco", 0, 0);
        w.u32(chunks.len() as u32);
        for c in &chunks {
            w.u32(c.off as u32);
        }
    }
    w.end();
    w.end(); // stbl
}

/// mdat header with a 64-bit size field.
pub fn mdat_header(payload: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(16);
    v.extend_from_slice(&1u32.to_be_bytes());
    v.extend_from_slice(b"mdat");
    v.extend_from_slice(&(payload + 16).to_be_bytes());
    v
}
