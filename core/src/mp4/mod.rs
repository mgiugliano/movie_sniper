//! ISO-BMFF (MP4 / MOV / M4V / M4A) demuxer and muxer.

pub mod boxes;
pub mod mux;

use crate::bytes::{err, fourcc_str, Rd, Result};
use crate::codec::{parse_stsd, CodecInfo};
use crate::source::Source;
use boxes::{children, find, full_header, BoxRef};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Video,
    Audio,
    Other,
}

/// One sample, or (for uniform PCM audio) a run of `count` identical samples
/// stored contiguously in one chunk.
#[derive(Debug, Clone, Copy)]
pub struct Sample {
    pub offset: u64,
    /// Total bytes (all `count` samples).
    pub size: u32,
    pub count: u32,
    pub dts: i64,
    pub cto: i32,
    /// Total duration (all `count` samples), in media timescale.
    pub dur: u32,
    pub sync: bool,
    pub sdi: u32,
}

#[derive(Debug, Clone, Default)]
pub struct EditInfo {
    /// Leading empty edit, in seconds.
    pub lead: f64,
    /// Media time where presentation starts (media timescale).
    pub media_time: i64,
    /// Duration of the first media edit, in seconds (None = to the end).
    pub seg: Option<f64>,
    /// The edit list had more than one media segment or a non-1 rate.
    pub complex: bool,
}

#[derive(Debug, Clone)]
pub struct Track {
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
    pub tkhd_width: u32,
    pub tkhd_height: u32,
    pub edit: EditInfo,
    pub media_header: Vec<u8>,
    pub stsd: Vec<u8>,
    pub codec: CodecInfo,
    pub samples: Vec<Sample>,
    pub total_bytes: u64,
    pub sample_count: u64,
    pub sync_count: u64,
}

impl Track {
    /// Presentation time (seconds) of the sample with given dts/cto.
    #[inline]
    pub fn pt(&self, s: &Sample) -> f64 {
        self.edit.lead + (s.dts + s.cto as i64 - self.edit.media_time) as f64 / self.timescale as f64
    }
    /// Presentation time of the end of the track.
    pub fn end_pt(&self) -> f64 {
        let mut end = f64::MIN;
        let n = self.samples.len();
        // B-frames: the max end is among the last few samples in decode order.
        for s in &self.samples[n.saturating_sub(64)..] {
            let e = self.pt(s) + s.dur as f64 / self.timescale as f64;
            if e > end {
                end = e;
            }
        }
        if n == 0 {
            return self.edit.lead;
        }
        match self.edit.seg {
            Some(seg) if !self.edit.complex => end.min(self.edit.lead + seg),
            _ => end,
        }
    }
    pub fn start_pt(&self) -> f64 {
        let n = self.samples.len().min(64);
        let mut st = f64::MAX;
        for s in &self.samples[..n] {
            st = st.min(self.pt(s));
        }
        if n == 0 {
            0.0
        } else {
            st.max(self.edit.lead)
        }
    }
    /// Rotation in degrees (clockwise) from the tkhd matrix.
    pub fn rotation(&self) -> i32 {
        let a = self.matrix[0];
        let b = self.matrix[1];
        let c = self.matrix[3];
        let d = self.matrix[4];
        let one = 0x10000;
        if a == 0 && b == one && c == -one && d == 0 {
            90
        } else if a == -one && b == 0 && c == 0 && d == -one {
            180
        } else if a == 0 && b == -one && c == one && d == 0 {
            270
        } else {
            0
        }
    }
    pub fn media_duration_sec(&self) -> f64 {
        let mut total: u64 = 0;
        for s in &self.samples {
            total += s.dur as u64;
        }
        total as f64 / self.timescale as f64
    }
}

#[derive(Debug, Clone)]
pub struct Movie {
    pub major_brand: String,
    pub compat: Vec<String>,
    pub is_qt: bool,
    pub timescale: u32,
    pub duration: u64,
    pub creation_time: u64,
    pub tags: Vec<(String, String)>,
    pub tracks: Vec<Track>,
    pub fragmented: bool,
    pub moov_at_start: bool,
    pub warnings: Vec<String>,
    pub file_size: u64,
}

impl Movie {
    pub fn duration_sec(&self) -> f64 {
        let mut d: f64 = 0.0;
        for t in &self.tracks {
            if t.kind != Kind::Other && !t.samples.is_empty() {
                d = d.max(t.end_pt());
            }
        }
        if d <= 0.0 && self.timescale > 0 {
            d = self.duration as f64 / self.timescale as f64;
        }
        d
    }
}

struct TopBox {
    typ: [u8; 4],
    offset: u64,
    size: u64,
    hdr: u64,
}

fn scan_top_level(src: &dyn Source, warnings: &mut Vec<String>) -> Result<Vec<TopBox>> {
    let len = src.len();
    let mut out = Vec::new();
    let mut p = 0u64;
    while p + 8 <= len {
        let mut h = [0u8; 16];
        let hl = if p + 16 <= len { 16 } else { 8 };
        src.read_at(p, &mut h[..hl])?;
        let size32 = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
        let typ = [h[4], h[5], h[6], h[7]];
        if !typ.iter().all(|c| (0x20..0x7f).contains(c)) {
            if out.is_empty() {
                return err("not an MP4/MOV file");
            }
            warnings.push(format!("garbage after offset {} ignored", p));
            break;
        }
        let (hdr, mut size) = match size32 {
            1 => {
                if hl < 16 {
                    break;
                }
                let mut a = [0u8; 8];
                a.copy_from_slice(&h[8..16]);
                (16u64, u64::from_be_bytes(a))
            }
            0 => (8u64, len - p),
            s => (8u64, s),
        };
        if size < hdr {
            warnings.push(format!("invalid box size at offset {}", p));
            break;
        }
        if p + size > len {
            warnings.push(format!(
                "box '{}' at offset {} is truncated (file may be incomplete)",
                fourcc_str(&typ),
                p
            ));
            size = len - p;
        }
        out.push(TopBox { typ, offset: p, size, hdr });
        p += size;
    }
    Ok(out)
}

#[derive(Default, Clone, Copy)]
struct Trex {
    sdi: u32,
    dur: u32,
    size: u32,
    flags: u32,
}

pub fn parse(src: &dyn Source) -> Result<Movie> {
    let mut warnings = Vec::new();
    let top = scan_top_level(src, &mut warnings)?;
    let mut mv = Movie {
        major_brand: String::new(),
        compat: vec![],
        is_qt: false,
        timescale: 1000,
        duration: 0,
        creation_time: 0,
        tags: vec![],
        tracks: vec![],
        fragmented: false,
        moov_at_start: false,
        warnings: vec![],
        file_size: src.len(),
    };
    if let Some(f) = top.iter().find(|b| &b.typ == b"ftyp") {
        let buf = src.read_vec(f.offset + f.hdr, (f.size - f.hdr).min(4096) as usize)?;
        if buf.len() >= 8 {
            mv.major_brand = fourcc_str(&[buf[0], buf[1], buf[2], buf[3]]);
            for c in buf[8..].chunks_exact(4) {
                mv.compat.push(fourcc_str(&[c[0], c[1], c[2], c[3]]));
            }
            mv.is_qt = mv.major_brand == "qt  ";
        }
    }
    let moov_box = top
        .iter()
        .find(|b| &b.typ == b"moov")
        .ok_or_else(|| crate::bytes::Error("no 'moov' box found: the file is incomplete or not an MP4/MOV".into()))?;
    if &top[0].typ != b"ftyp" && &top[0].typ != b"moov" && &top[0].typ != b"wide" && &top[0].typ != b"free" && &top[0].typ != b"skip" && &top[0].typ != b"mdat" {
        warnings.push(format!("unusual first box '{}'", fourcc_str(&top[0].typ)));
    }
    if mv.major_brand.is_empty() {
        mv.is_qt = true; // old QuickTime files have no ftyp
        mv.major_brand = "qt  ".into();
    }
    let mdat_pos = top.iter().position(|b| &b.typ == b"mdat");
    let moov_pos = top.iter().position(|b| &b.typ == b"moov").unwrap();
    mv.moov_at_start = mdat_pos.map_or(true, |m| moov_pos < m);
    if moov_box.size > 1 << 30 {
        return err("moov box too large");
    }
    let moov = src.read_vec(moov_box.offset, moov_box.size as usize)?;
    let root = children(&moov, 0, moov.len());
    let mb = root.first().ok_or_else(|| crate::bytes::Error("bad moov".into()))?;
    let kids = children(&moov, mb.data, mb.end);
    let mut trex: Vec<(u32, Trex)> = vec![];
    for k in &kids {
        let p = k.payload(&moov);
        match &k.typ {
            b"mvhd" => {
                let (v, _, b) = full_header(p)?;
                let mut r = Rd::new(b);
                if v == 1 {
                    mv.creation_time = r.u64()?;
                    r.skip(8)?;
                    mv.timescale = r.u32()?;
                    mv.duration = r.u64()?;
                } else {
                    mv.creation_time = r.u32()? as u64;
                    r.skip(4)?;
                    mv.timescale = r.u32()?;
                    mv.duration = r.u32()? as u64;
                }
                if mv.timescale == 0 {
                    mv.timescale = 1000;
                }
            }
            b"mvex" => {
                for t in children(&moov, k.data, k.end) {
                    if &t.typ == b"trex" {
                        let (_, _, b) = full_header(t.payload(&moov))?;
                        let mut r = Rd::new(b);
                        let id = r.u32()?;
                        let x = Trex { sdi: r.u32()?, dur: r.u32()?, size: r.u32()?, flags: r.u32()? };
                        trex.push((id, x));
                    }
                }
            }
            b"udta" => parse_udta(&moov, k, &mut mv.tags),
            b"meta" => parse_meta(&moov, k, &mut mv.tags),
            _ => {}
        }
    }
    for k in &kids {
        if &k.typ == b"trak" {
            match parse_trak(&moov, k, mv.timescale, &mut warnings) {
                Ok(Some(t)) => mv.tracks.push(t),
                Ok(None) => {}
                Err(e) => warnings.push(format!("skipped a track: {}", e)),
            }
        }
    }
    // Fragmented MP4: walk moof boxes.
    let moofs: Vec<&TopBox> = top.iter().filter(|b| &b.typ == b"moof").collect();
    if !moofs.is_empty() {
        mv.fragmented = true;
        for mf in moofs {
            if mf.size > 64 << 20 {
                warnings.push("oversized moof skipped".into());
                continue;
            }
            let buf = src.read_vec(mf.offset, mf.size as usize)?;
            if let Err(e) = parse_moof(&buf, mf.offset, &mut mv.tracks, &trex) {
                warnings.push(format!("fragment at {} skipped: {}", mf.offset, e));
            }
        }
    }
    let file_len = src.len();
    for t in &mut mv.tracks {
        let before = t.samples.len();
        t.samples.retain(|s| s.offset + s.size as u64 <= file_len);
        if t.samples.len() != before {
            warnings.push(format!(
                "track {}: {} samples point beyond the end of the file and were ignored (truncated file?)",
                t.id,
                before - t.samples.len()
            ));
        }
        t.total_bytes = t.samples.iter().map(|s| s.size as u64).sum();
        t.sample_count = t.samples.iter().map(|s| s.count as u64).sum();
        t.sync_count = t.samples.iter().filter(|s| s.sync).count() as u64;
        if t.edit.complex {
            warnings.push(format!(
                "track {} has a multi-segment edit list; only its first segment is honored",
                t.id
            ));
        }
    }
    mv.tracks.retain(|t| !t.samples.is_empty() || t.kind == Kind::Other);
    mv.warnings = warnings;
    Ok(mv)
}

fn lang_from_mdhd(code: u16) -> String {
    if code < 0x400 {
        return match code {
            0 => "eng".into(),
            1 => "fra".into(),
            2 => "deu".into(),
            3 => "ita".into(),
            4 => "nld".into(),
            5 => "swe".into(),
            6 => "spa".into(),
            11 => "jpn".into(),
            _ => "und".into(),
        };
    }
    if code == 0x7fff {
        return "und".into();
    }
    let c = |s: u16| (((code >> s) & 0x1f) as u8 + 0x60) as char;
    let s: String = [c(10), c(5), c(0)].iter().collect();
    if s.chars().all(|ch| ch.is_ascii_lowercase()) {
        s
    } else {
        "und".into()
    }
}

#[derive(Default)]
struct Stbl {
    stsd: Vec<u8>,
    stts: Vec<(u32, u32)>,
    ctts: Vec<(u32, i32)>,
    stss: Option<Vec<u32>>,
    stsc: Vec<(u32, u32, u32)>,
    stsz_size: u32,
    stsz_count: u32,
    sizes: Vec<u32>,
    chunks: Vec<u64>,
}

fn parse_stbl(buf: &[u8], b: &BoxRef) -> Result<Stbl> {
    let mut st = Stbl::default();
    for k in children(buf, b.data, b.end) {
        let p = k.payload(buf);
        match &k.typ {
            b"stsd" => st.stsd = k.whole(buf).to_vec(),
            b"stts" => {
                let (_, _, d) = full_header(p)?;
                let mut r = Rd::new(d);
                let n = r.u32()? as usize;
                if n > r.remaining() / 8 {
                    return err("corrupt stts");
                }
                st.stts.reserve(n);
                for _ in 0..n {
                    st.stts.push((r.u32()?, r.u32()?));
                }
            }
            b"ctts" => {
                let (_, _, d) = full_header(p)?;
                let mut r = Rd::new(d);
                let n = r.u32()? as usize;
                if n > r.remaining() / 8 {
                    return err("corrupt ctts");
                }
                st.ctts.reserve(n);
                for _ in 0..n {
                    st.ctts.push((r.u32()?, r.i32()?));
                }
            }
            b"stss" => {
                let (_, _, d) = full_header(p)?;
                let mut r = Rd::new(d);
                let n = r.u32()? as usize;
                if n > r.remaining() / 4 {
                    return err("corrupt stss");
                }
                let mut v = Vec::with_capacity(n);
                for _ in 0..n {
                    v.push(r.u32()?);
                }
                st.stss = Some(v);
            }
            b"stsc" => {
                let (_, _, d) = full_header(p)?;
                let mut r = Rd::new(d);
                let n = r.u32()? as usize;
                if n > r.remaining() / 12 {
                    return err("corrupt stsc");
                }
                for _ in 0..n {
                    st.stsc.push((r.u32()?, r.u32()?, r.u32()?));
                }
            }
            b"stsz" => {
                let (_, _, d) = full_header(p)?;
                let mut r = Rd::new(d);
                st.stsz_size = r.u32()?;
                st.stsz_count = r.u32()?;
                if st.stsz_size == 0 {
                    let n = st.stsz_count as usize;
                    if n > r.remaining() / 4 {
                        return err("corrupt stsz");
                    }
                    st.sizes.reserve(n);
                    for _ in 0..n {
                        st.sizes.push(r.u32()?);
                    }
                }
            }
            b"stz2" => {
                let (_, _, d) = full_header(p)?;
                let mut r = Rd::new(d);
                r.skip(3)?;
                let fs = r.u8()?;
                let n = r.u32()?;
                st.stsz_count = n;
                for i in 0..n {
                    let v = match fs {
                        4 => {
                            let byte = r.b.get(r.p + (i / 2) as usize).copied().ok_or_else(|| crate::bytes::Error("corrupt stz2".into()))?;
                            if i % 2 == 0 {
                                (byte >> 4) as u32
                            } else {
                                (byte & 15) as u32
                            }
                        }
                        8 => r.u8()? as u32,
                        16 => r.u16()? as u32,
                        _ => return err("corrupt stz2"),
                    };
                    st.sizes.push(v);
                }
            }
            b"stco" => {
                let (_, _, d) = full_header(p)?;
                let mut r = Rd::new(d);
                let n = r.u32()? as usize;
                if n > r.remaining() / 4 {
                    return err("corrupt stco");
                }
                for _ in 0..n {
                    st.chunks.push(r.u32()? as u64);
                }
            }
            b"co64" => {
                let (_, _, d) = full_header(p)?;
                let mut r = Rd::new(d);
                let n = r.u32()? as usize;
                if n > r.remaining() / 8 {
                    return err("corrupt co64");
                }
                for _ in 0..n {
                    st.chunks.push(r.u64()?);
                }
            }
            _ => {}
        }
    }
    Ok(st)
}

fn build_samples(st: &Stbl, kind: Kind, codec: &CodecInfo, warnings: &mut Vec<String>, id: u32) -> Result<Vec<Sample>> {
    let n = st.stsz_count as usize;
    if n == 0 {
        return Ok(vec![]);
    }
    if st.chunks.is_empty() || st.stsc.is_empty() {
        return err("missing chunk tables");
    }
    let stts_total: u64 = st.stts.iter().map(|e| e.0 as u64).sum();
    if stts_total != n as u64 {
        warnings.push(format!("track {}: time table covers {} of {} samples", id, stts_total, n));
    }
    // Uniform PCM-like audio: group per chunk to keep memory bounded.
    let grouped = kind == Kind::Audio
        && st.stsz_size != 0
        && st.stts.len() == 1
        && st.ctts.is_empty()
        && st.stss.is_none()
        && (codec.pcm.is_some() || n > st.chunks.len() * 4);
    let delta_default = st.stts.last().map(|e| e.1).unwrap_or(1);
    let mut out: Vec<Sample> = Vec::with_capacity(if grouped { st.chunks.len() } else { n });

    // Iterators over run-length tables.
    let mut stts_i = 0usize;
    let mut stts_left = st.stts.first().map(|e| e.0).unwrap_or(0);
    let mut ctts_i = 0usize;
    let mut ctts_left = st.ctts.first().map(|e| e.0).unwrap_or(0);
    let mut next_delta = || -> u32 {
        while stts_left == 0 && stts_i + 1 < st.stts.len() {
            stts_i += 1;
            stts_left = st.stts[stts_i].0;
        }
        if stts_left > 0 {
            stts_left -= 1;
            st.stts[stts_i].1
        } else {
            delta_default
        }
    };
    let mut next_cto = || -> i32 {
        if st.ctts.is_empty() {
            return 0;
        }
        while ctts_left == 0 && ctts_i + 1 < st.ctts.len() {
            ctts_i += 1;
            ctts_left = st.ctts[ctts_i].0;
        }
        if ctts_left > 0 {
            ctts_left -= 1;
            st.ctts[ctts_i].1
        } else {
            0
        }
    };

    let mut si = 0usize; // sample index
    let mut dts: i64 = 0;
    let mut stsc_i = 0usize;
    for (ci, &chunk_off) in st.chunks.iter().enumerate() {
        if si >= n {
            break;
        }
        let cnum = ci as u32 + 1;
        while stsc_i + 1 < st.stsc.len() && st.stsc[stsc_i + 1].0 <= cnum {
            stsc_i += 1;
        }
        let (_, spc, sdi) = st.stsc[stsc_i];
        let spc = spc as usize;
        if grouped {
            let cnt = spc.min(n - si);
            if cnt == 0 {
                continue;
            }
            let d = st.stts[0].1;
            let size = (st.stsz_size as u64) * cnt as u64;
            if size > u32::MAX as u64 {
                return err("chunk too large");
            }
            out.push(Sample {
                offset: chunk_off,
                size: size as u32,
                count: cnt as u32,
                dts,
                cto: 0,
                dur: d.saturating_mul(cnt as u32),
                sync: true,
                sdi,
            });
            dts += d as i64 * cnt as i64;
            si += cnt;
        } else {
            let mut off = chunk_off;
            for _ in 0..spc {
                if si >= n {
                    break;
                }
                let size = if st.stsz_size != 0 { st.stsz_size } else { st.sizes[si] };
                let d = next_delta();
                out.push(Sample {
                    offset: off,
                    size,
                    count: 1,
                    dts,
                    cto: next_cto(),
                    dur: d,
                    sync: st.stss.is_none(),
                    sdi,
                });
                off += size as u64;
                dts += d as i64;
                si += 1;
            }
        }
    }
    if si < n {
        warnings.push(format!("track {}: chunk table covers {} of {} samples", id, si, n));
    }
    if !grouped {
        if let Some(ss) = &st.stss {
            for &k in ss {
                if k >= 1 && (k as usize) <= out.len() {
                    out[k as usize - 1].sync = true;
                }
            }
            if !out.iter().any(|s| s.sync) {
                out[0].sync = true;
            }
        }
    }
    Ok(out)
}

fn parse_trak(buf: &[u8], trak: &BoxRef, movie_ts: u32, warnings: &mut Vec<String>) -> Result<Option<Track>> {
    let kids = children(buf, trak.data, trak.end);
    let tkhd = find(&kids, b"tkhd").ok_or_else(|| crate::bytes::Error("no tkhd".into()))?;
    let (v, flags, b) = full_header(tkhd.payload(buf))?;
    let mut r = Rd::new(b);
    let id;
    if v == 1 {
        r.skip(16)?;
        id = r.u32()?;
        r.skip(4 + 8)?;
    } else {
        r.skip(8)?;
        id = r.u32()?;
        r.skip(4 + 4)?;
    }
    r.skip(8)?;
    let layer = r.i16()?;
    let alt_group = r.i16()?;
    let volume = r.i16()?;
    r.skip(2)?;
    let mut matrix = [0i32; 9];
    for m in matrix.iter_mut() {
        *m = r.i32()?;
    }
    let tkhd_width = r.u32()?;
    let tkhd_height = r.u32()?;

    let mut edit = EditInfo::default();
    if let Some(edts) = find(&kids, b"edts") {
        if let Some(elst) = boxes::child_payload(buf, edts, b"elst") {
            let (v, _, d) = full_header(elst)?;
            let mut r = Rd::new(d);
            let n = r.u32()?;
            let mut entries = vec![];
            for _ in 0..n.min(10000) {
                let (dur, mt) = if v == 1 { (r.u64()?, r.i64()?) } else { (r.u32()? as u64, r.i32()? as i64) };
                let rate = r.i32()?;
                entries.push((dur, mt, rate));
            }
            let mut i = 0;
            while i < entries.len() && entries[i].1 == -1 {
                edit.lead += entries[i].0 as f64 / movie_ts as f64;
                i += 1;
            }
            if i < entries.len() {
                edit.media_time = entries[i].1;
                edit.seg = if entries[i].0 > 0 { Some(entries[i].0 as f64 / movie_ts as f64) } else { None };
                if entries[i].2 != 0x10000 {
                    edit.complex = true;
                }
                if entries[i + 1..].iter().any(|e| e.1 != -1) {
                    edit.complex = true;
                }
            }
        }
    }

    let mdia = find(&kids, b"mdia").ok_or_else(|| crate::bytes::Error("no mdia".into()))?;
    let mk = children(buf, mdia.data, mdia.end);
    let mdhd = find(&mk, b"mdhd").ok_or_else(|| crate::bytes::Error("no mdhd".into()))?;
    let (v, _, b) = full_header(mdhd.payload(buf))?;
    let mut r = Rd::new(b);
    let timescale;
    if v == 1 {
        r.skip(16)?;
        timescale = r.u32()?;
        r.skip(8)?;
    } else {
        r.skip(8)?;
        timescale = r.u32()?;
        r.skip(4)?;
    }
    let language = lang_from_mdhd(r.u16()?);
    if timescale == 0 {
        return err("zero timescale");
    }
    let hdlr = find(&mk, b"hdlr").ok_or_else(|| crate::bytes::Error("no hdlr".into()))?;
    let hp = hdlr.payload(buf);
    if hp.len() < 12 {
        return err("bad hdlr");
    }
    let handler = [hp[8], hp[9], hp[10], hp[11]];
    let handler_name = if hp.len() > 24 {
        let n = &hp[24..];
        let s = if !n.is_empty() && n[0] as usize == n.len() - 1 && n[0] > 0 { &n[1..] } else { n };
        String::from_utf8_lossy(s).trim_matches(char::from(0)).trim().to_string()
    } else {
        String::new()
    };
    let kind = match &handler {
        b"vide" => Kind::Video,
        b"soun" => Kind::Audio,
        _ => Kind::Other,
    };
    let minf = find(&mk, b"minf").ok_or_else(|| crate::bytes::Error("no minf".into()))?;
    let fk = children(buf, minf.data, minf.end);
    let media_header = fk
        .iter()
        .find(|b| matches!(&b.typ, b"vmhd" | b"smhd" | b"nmhd" | b"sthd" | b"gmhd"))
        .map(|b| b.whole(buf).to_vec())
        .unwrap_or_default();
    let stbl = find(&fk, b"stbl").ok_or_else(|| crate::bytes::Error("no stbl".into()))?;
    let st = parse_stbl(buf, stbl)?;
    if st.stsd.is_empty() {
        return err("no stsd");
    }
    let codec = if kind == Kind::Other {
        CodecInfo { name: fourcc_str(&handler), ..Default::default() }
    } else {
        parse_stsd(&st.stsd, &handler)?
    };
    let samples = if kind == Kind::Other { vec![] } else { build_samples(&st, kind, &codec, warnings, id)? };
    Ok(Some(Track {
        id,
        kind,
        handler,
        handler_name,
        timescale,
        language,
        tkhd_flags: flags,
        layer,
        alt_group,
        volume,
        matrix,
        tkhd_width,
        tkhd_height,
        edit,
        media_header,
        stsd: st.stsd,
        codec,
        samples,
        total_bytes: 0,
        sample_count: 0,
        sync_count: 0,
    }))
}

fn parse_moof(buf: &[u8], moof_off: u64, tracks: &mut [Track], trex: &[(u32, Trex)]) -> Result<()> {
    let root = children(buf, 0, buf.len());
    let moof = root.first().ok_or_else(|| crate::bytes::Error("bad moof".into()))?;
    let mut implicit_base = moof_off;
    for traf in children(buf, moof.data, moof.end) {
        if &traf.typ != b"traf" {
            continue;
        }
        let tk = children(buf, traf.data, traf.end);
        let tfhd = find(&tk, b"tfhd").ok_or_else(|| crate::bytes::Error("no tfhd".into()))?;
        let (_, tf, d) = full_header(tfhd.payload(buf))?;
        let mut r = Rd::new(d);
        let tid = r.u32()?;
        let tx = trex.iter().find(|t| t.0 == tid).map(|t| t.1).unwrap_or_default();
        let base = if tf & 0x1 != 0 { Some(r.u64()?) } else { None };
        let sdi = if tf & 0x2 != 0 { r.u32()? } else { tx.sdi.max(1) };
        let def_dur = if tf & 0x8 != 0 { r.u32()? } else { tx.dur };
        let def_size = if tf & 0x10 != 0 { r.u32()? } else { tx.size };
        let def_flags = if tf & 0x20 != 0 { r.u32()? } else { tx.flags };
        let base = match base {
            Some(b) => b,
            None if tf & 0x20000 != 0 => moof_off,
            None => implicit_base,
        };
        let Some(track) = tracks.iter_mut().find(|t| t.id == tid) else { continue };
        let mut dts = if let Some(t) = find(&tk, b"tfdt") {
            let (v, _, d) = full_header(t.payload(buf))?;
            let mut r = Rd::new(d);
            if v == 1 { r.u64()? as i64 } else { r.u32()? as i64 }
        } else {
            track.samples.last().map(|s| s.dts + s.dur as i64).unwrap_or(0)
        };
        let mut cur = base;
        for trun in tk.iter().filter(|b| &b.typ == b"trun") {
            let (v, fl, d) = full_header(trun.payload(buf))?;
            let mut r = Rd::new(d);
            let count = r.u32()?;
            if fl & 0x1 != 0 {
                cur = (base as i64 + r.i32()? as i64) as u64;
            }
            let first_flags = if fl & 0x4 != 0 { Some(r.u32()?) } else { None };
            for i in 0..count {
                let dur = if fl & 0x100 != 0 { r.u32()? } else { def_dur };
                let size = if fl & 0x200 != 0 { r.u32()? } else { def_size };
                let mut flags = if fl & 0x400 != 0 { r.u32()? } else { def_flags };
                if i == 0 {
                    if let Some(f) = first_flags {
                        flags = f;
                    }
                }
                let cto = if fl & 0x800 != 0 {
                    let x = r.u32()?;
                    if v == 0 { x as i32 } else { x as i32 }
                } else {
                    0
                };
                track.samples.push(Sample {
                    offset: cur,
                    size,
                    count: 1,
                    dts,
                    cto,
                    dur,
                    sync: track.kind != Kind::Video || flags & 0x0001_0000 == 0,
                    sdi,
                });
                cur += size as u64;
                dts += dur as i64;
            }
        }
        implicit_base = cur;
    }
    Ok(())
}

fn ilst_items(buf: &[u8], ilst: &BoxRef, keys: &[String], tags: &mut Vec<(String, String)>) {
    for item in children(buf, ilst.data, ilst.end) {
        let name = if item.typ[0] == 0xa9 {
            match &item.typ[1..] {
                b"nam" => "Title".to_string(),
                b"ART" => "Artist".into(),
                b"alb" => "Album".into(),
                b"day" => "Date".into(),
                b"too" => "Encoder".into(),
                b"cmt" => "Comment".into(),
                b"des" => "Description".into(),
                b"gen" => "Genre".into(),
                b"xyz" => "Location".into(),
                b"mak" => "Make".into(),
                b"mod" => "Model".into(),
                b"swr" => "Software".into(),
                _ => format!("©{}", String::from_utf8_lossy(&item.typ[1..])),
            }
        } else {
            let idx = u32::from_be_bytes(item.typ) as usize;
            if idx >= 1 && idx <= keys.len() {
                keys[idx - 1].clone()
            } else {
                match &item.typ {
                    b"desc" => "Description".into(),
                    b"ldes" => "Long description".into(),
                    _ => fourcc_str(&item.typ),
                }
            }
        };
        for d in children(buf, item.data, item.end) {
            if &d.typ == b"data" {
                let p = d.payload(buf);
                if p.len() >= 8 {
                    let ty = u32::from_be_bytes([p[0], p[1], p[2], p[3]]) & 0xffffff;
                    if ty == 1 {
                        let s = String::from_utf8_lossy(&p[8..]).trim_matches(char::from(0)).to_string();
                        if !s.is_empty() && s.len() < 2048 {
                            tags.push((name.clone(), s));
                        }
                    }
                }
            }
        }
    }
}

fn parse_meta(buf: &[u8], meta: &BoxRef, tags: &mut Vec<(String, String)>) {
    // ISO meta is a full box; QuickTime meta is not. Detect by looking for hdlr.
    let mut start = meta.data;
    if meta.end >= start + 8 {
        let t = &buf[start + 4..start + 8];
        if t != b"hdlr" {
            start += 4;
        }
    }
    let kids = children(buf, start, meta.end);
    let mut keys = vec![];
    if let Some(k) = find(&kids, b"keys") {
        let p = k.payload(buf);
        if p.len() >= 8 {
            let mut q = 8;
            while q + 8 <= p.len() {
                let sz = u32::from_be_bytes([p[q], p[q + 1], p[q + 2], p[q + 3]]) as usize;
                if sz < 8 || q + sz > p.len() {
                    break;
                }
                let k = String::from_utf8_lossy(&p[q + 8..q + sz]).to_string();
                let k = k.rsplit('.').next().unwrap_or(&k).to_string();
                keys.push(k);
                q += sz;
            }
        }
    }
    if let Some(il) = find(&kids, b"ilst") {
        ilst_items(buf, il, &keys, tags);
    }
}

fn parse_udta(buf: &[u8], udta: &BoxRef, tags: &mut Vec<(String, String)>) {
    for k in children(buf, udta.data, udta.end) {
        if &k.typ == b"meta" {
            parse_meta(buf, &k, tags);
        } else if k.typ[0] == 0xa9 {
            // QuickTime international text: u16 size, u16 language, text.
            let p = k.payload(buf);
            if p.len() > 4 {
                let l = u16::from_be_bytes([p[0], p[1]]) as usize;
                if 4 + l <= p.len() {
                    let s = String::from_utf8_lossy(&p[4..4 + l]).to_string();
                    let name = match &k.typ[1..] {
                        b"nam" => "Title".to_string(),
                        b"day" => "Date".into(),
                        b"xyz" => "Location".into(),
                        b"mak" => "Make".into(),
                        b"mod" => "Model".into(),
                        b"swr" => "Software".into(),
                        b"too" => "Encoder".into(),
                        b"cmt" => "Comment".into(),
                        _ => format!("©{}", String::from_utf8_lossy(&k.typ[1..])),
                    };
                    if !s.is_empty() {
                        tags.push((name, s));
                    }
                }
            }
        }
    }
}
