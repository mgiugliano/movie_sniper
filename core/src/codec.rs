//! Sample-entry (stsd) parsing: codec identification, WebCodecs codec strings
//! and decoder descriptions, plus builders for re-encoded sample entries.

use crate::bytes::{err, fourcc_str, Rd, Result, Wr};
use crate::mp4::boxes::{children, find, full_header, BoxRef};
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct PcmFormat {
    pub bits: u32,
    pub float: bool,
    pub big_endian: bool,
    pub signed: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CodecInfo {
    pub fourcc: String,
    /// Human readable codec name.
    pub name: String,
    /// WebCodecs codec string, if the codec can be decoded by WebCodecs.
    pub webcodecs: Option<String>,
    #[serde(skip)]
    pub description: Option<Vec<u8>>,
    pub encrypted: bool,
    // video
    pub width: u32,
    pub height: u32,
    pub pasp: Option<(u32, u32)>,
    pub bit_depth: Option<u32>,
    pub chroma: Option<String>,
    pub color: Option<String>,
    pub full_range: Option<bool>,
    pub hdr: Option<String>,
    // audio
    pub channels: u32,
    pub sample_rate: f64,
    pub sample_bits: u32,
    pub pcm: Option<PcmFormat>,
    /// Extra key/value details for the info panel.
    pub details: Vec<(String, String)>,
}

fn sample_entry_children<'a>(entry: &'a [u8], skip: usize) -> Vec<(BoxRef, &'a [u8])> {
    if entry.len() < skip {
        return vec![];
    }
    children(entry, skip, entry.len())
        .into_iter()
        .map(|b| (b, b.payload(entry)))
        .collect()
}

/// Parses the first entry of a raw `stsd` box (header included).
pub fn parse_stsd(stsd_box: &[u8], handler: &[u8; 4]) -> Result<CodecInfo> {
    let mut r = Rd::new(stsd_box);
    r.skip(8)?; // box header (stsd is never large)
    r.skip(4)?; // version + flags
    let count = r.u32()?;
    if count == 0 {
        return err("empty sample description");
    }
    let rest = r.rest();
    let entries = children(rest, 0, rest.len());
    let e = entries.first().ok_or_else(|| crate::bytes::Error("bad sample description".into()))?;
    let entry = e.whole(rest);
    let fourcc = e.typ;
    match handler {
        b"vide" => parse_visual(entry, fourcc),
        b"soun" => parse_audio(entry, fourcc),
        _ => Ok(CodecInfo { fourcc: fourcc_str(&fourcc), name: fourcc_str(&fourcc), ..Default::default() }),
    }
}

fn header_len(entry: &[u8]) -> usize {
    // Entry size is never "large" in practice; handle it anyway.
    if entry.len() >= 4 && u32::from_be_bytes([entry[0], entry[1], entry[2], entry[3]]) == 1 {
        16
    } else {
        8
    }
}

fn parse_visual(entry: &[u8], fourcc: [u8; 4]) -> Result<CodecInfo> {
    let h = header_len(entry);
    let mut r = Rd::new(entry);
    r.skip(h)?;
    r.skip(6 + 2)?; // reserved, data_reference_index
    r.skip(16)?; // pre_defined/reserved
    let width = r.u16()? as u32;
    let height = r.u16()? as u32;
    let mut ci = CodecInfo {
        fourcc: fourcc_str(&fourcc),
        width,
        height,
        ..Default::default()
    };
    let kids = sample_entry_children(entry, h + 78);
    let mut real = fourcc;
    if &fourcc == b"encv" {
        ci.encrypted = true;
        if let Some((_, sinf)) = kids.iter().find(|(b, _)| &b.typ == b"sinf") {
            let sk = children(sinf, 0, sinf.len());
            if let Some(f) = find(&sk, b"frma") {
                let p = f.payload(sinf);
                if p.len() >= 4 {
                    real = [p[0], p[1], p[2], p[3]];
                }
            }
        }
    }
    for (b, p) in &kids {
        match &b.typ {
            b"pasp" if p.len() >= 8 => {
                let hs = u32::from_be_bytes([p[0], p[1], p[2], p[3]]);
                let vs = u32::from_be_bytes([p[4], p[5], p[6], p[7]]);
                if hs > 0 && vs > 0 {
                    ci.pasp = Some((hs, vs));
                }
            }
            b"colr" if p.len() >= 10 => {
                let t = &p[0..4];
                if t == b"nclx" || t == b"nclc" {
                    let prim = u16::from_be_bytes([p[4], p[5]]);
                    let tr = u16::from_be_bytes([p[6], p[7]]);
                    let mx = u16::from_be_bytes([p[8], p[9]]);
                    ci.color = Some(format!(
                        "primaries {} ({}), transfer {} ({}), matrix {} ({})",
                        prim,
                        primaries_name(prim),
                        tr,
                        transfer_name(tr),
                        mx,
                        matrix_name(mx)
                    ));
                    if t == b"nclx" && p.len() >= 11 {
                        ci.full_range = Some(p[10] & 0x80 != 0);
                    }
                    if tr == 16 {
                        ci.hdr = Some("HDR10 (PQ)".into());
                    } else if tr == 18 {
                        ci.hdr = Some("HLG".into());
                    }
                } else if t == b"prof" || t == b"rICC" {
                    ci.color = Some("ICC profile".into());
                }
            }
            b"btrt" if p.len() >= 12 => {
                let avg = u32::from_be_bytes([p[8], p[9], p[10], p[11]]);
                if avg > 0 {
                    ci.details.push(("Declared bitrate".into(), format!("{:.0} kb/s", avg as f64 / 1000.0)));
                }
            }
            _ => {}
        }
    }
    let kid = |t: &[u8; 4]| kids.iter().find(|(b, _)| &b.typ == t).map(|(_, p)| *p);
    match &real {
        b"avc1" | b"avc3" => {
            if let Some(c) = kid(b"avcC") {
                if c.len() >= 7 {
                    let (p, k, l) = (c[1], c[2], c[3]);
                    ci.webcodecs = Some(format!("{}.{:02x}{:02x}{:02x}", fourcc_str(&real), p, k, l));
                    ci.description = Some(c.to_vec());
                    ci.name = format!("H.264 / AVC {} @ L{}", avc_profile(p), level_str(l as u32, 10));
                    ci.bit_depth = Some(8);
                    if matches!(p, 100 | 110 | 122 | 244) && c.len() >= 7 {
                        // Extended avcC fields after the parameter sets.
                        if let Some((chroma, bd)) = avcc_ext(c) {
                            ci.chroma = Some(chroma_name(chroma).into());
                            ci.bit_depth = Some(bd);
                        }
                    }
                    if ci.chroma.is_none() {
                        ci.chroma = Some("4:2:0".into());
                    }
                }
            } else {
                ci.name = "H.264 / AVC".into();
            }
        }
        b"hvc1" | b"hev1" => {
            ci.name = "H.265 / HEVC".into();
            if let Some(c) = kid(b"hvcC") {
                if c.len() >= 23 {
                    ci.webcodecs = Some(hevc_codec_string(&real, c));
                    ci.description = Some(c.to_vec());
                    let profile = c[1] & 0x1f;
                    let level = c[12];
                    ci.name = format!("H.265 / HEVC {} @ L{}", hevc_profile(profile), level_str(level as u32, 30));
                    ci.chroma = Some(chroma_name((c[16] & 3) as u32).into());
                    ci.bit_depth = Some(((c[17] & 7) + 8) as u32);
                }
            }
        }
        b"dvh1" | b"dvhe" => {
            ci.name = "Dolby Vision (HEVC)".into();
            if let Some(c) = kid(b"hvcC") {
                if c.len() >= 23 {
                    ci.webcodecs = Some(hevc_codec_string(b"hvc1", c));
                    ci.description = Some(c.to_vec());
                    ci.bit_depth = Some(((c[17] & 7) + 8) as u32);
                }
            }
        }
        b"av01" => {
            ci.name = "AV1".into();
            if let Some(c) = kid(b"av1C") {
                if c.len() >= 4 {
                    let profile = c[1] >> 5;
                    let level = c[1] & 0x1f;
                    let tier = if c[2] & 0x80 != 0 { 'H' } else { 'M' };
                    let high = c[2] & 0x40 != 0;
                    let twelve = c[2] & 0x20 != 0;
                    let bd = if high { if twelve && profile == 2 { 12 } else { 10 } } else { 8 };
                    ci.webcodecs = Some(format!("av01.{}.{:02}{}.{:02}", profile, level, tier, bd));
                    ci.bit_depth = Some(bd);
                    ci.name = format!("AV1 profile {} level {}", profile, level);
                    let mono = c[2] & 0x10 != 0;
                    let (sx, sy) = ((c[2] >> 3) & 1, (c[2] >> 2) & 1);
                    ci.chroma = Some(if mono { "4:0:0" } else if sx == 1 && sy == 1 { "4:2:0" } else if sx == 1 { "4:2:2" } else { "4:4:4" }.into());
                }
            }
        }
        b"vp09" => {
            ci.name = "VP9".into();
            if let Some(c) = kid(b"vpcC") {
                if let Ok((_, _, q)) = full_header(c) {
                    if q.len() >= 3 {
                        let bd = (q[2] >> 4) as u32;
                        ci.webcodecs = Some(format!("vp09.{:02}.{:02}.{:02}", q[0], q[1], bd));
                        ci.bit_depth = Some(bd);
                        ci.name = format!("VP9 profile {}", q[0]);
                    }
                }
            }
        }
        b"vp08" => {
            ci.name = "VP8".into();
            ci.webcodecs = Some("vp8".into());
        }
        b"mp4v" => ci.name = "MPEG-4 Part 2".into(),
        b"apch" => ci.name = "Apple ProRes 422 HQ".into(),
        b"apcn" => ci.name = "Apple ProRes 422".into(),
        b"apcs" => ci.name = "Apple ProRes 422 LT".into(),
        b"apco" => ci.name = "Apple ProRes 422 Proxy".into(),
        b"ap4h" => ci.name = "Apple ProRes 4444".into(),
        b"ap4x" => ci.name = "Apple ProRes 4444 XQ".into(),
        b"jpeg" | b"mjpa" | b"mjpb" => ci.name = "Motion JPEG".into(),
        _ => ci.name = fourcc_str(&real),
    }
    if ci.encrypted {
        ci.webcodecs = None;
        ci.name = format!("{} (encrypted)", ci.name);
    }
    Ok(ci)
}

fn avcc_ext(c: &[u8]) -> Option<(u32, u32)> {
    let mut r = Rd::new(c);
    r.skip(5).ok()?;
    let nsps = (r.u8().ok()? & 0x1f) as usize;
    for _ in 0..nsps {
        let l = r.u16().ok()? as usize;
        r.skip(l).ok()?;
    }
    let npps = r.u8().ok()? as usize;
    for _ in 0..npps {
        let l = r.u16().ok()? as usize;
        r.skip(l).ok()?;
    }
    if r.remaining() < 4 {
        return None;
    }
    let chroma = (r.u8().ok()? & 3) as u32;
    let bd = (r.u8().ok()? & 7) as u32 + 8;
    Some((chroma, bd))
}

fn chroma_name(c: u32) -> &'static str {
    match c {
        0 => "4:0:0",
        1 => "4:2:0",
        2 => "4:2:2",
        _ => "4:4:4",
    }
}

fn level_str(l: u32, div: u32) -> String {
    if l % div == 0 {
        format!("{}", l / div)
    } else {
        format!("{:.1}", l as f64 / div as f64)
    }
}

fn avc_profile(p: u8) -> &'static str {
    match p {
        66 => "Baseline",
        77 => "Main",
        88 => "Extended",
        100 => "High",
        110 => "High 10",
        122 => "High 4:2:2",
        244 => "High 4:4:4",
        _ => "profile ?",
    }
}

fn hevc_profile(p: u8) -> &'static str {
    match p {
        1 => "Main",
        2 => "Main 10",
        3 => "Main Still Picture",
        4 => "Range Extensions",
        _ => "profile ?",
    }
}

fn primaries_name(v: u16) -> &'static str {
    match v {
        1 => "BT.709",
        5 => "BT.470BG",
        6 => "SMPTE 170M",
        9 => "BT.2020",
        12 => "Display P3",
        _ => "other",
    }
}
fn transfer_name(v: u16) -> &'static str {
    match v {
        1 => "BT.709",
        6 => "SMPTE 170M",
        13 => "sRGB",
        16 => "PQ",
        18 => "HLG",
        _ => "other",
    }
}
fn matrix_name(v: u16) -> &'static str {
    match v {
        0 => "RGB",
        1 => "BT.709",
        5 | 6 => "BT.601",
        9 => "BT.2020 NCL",
        _ => "other",
    }
}

/// RFC 6381 codec string for HEVC from an hvcC payload.
pub fn hevc_codec_string(fourcc: &[u8; 4], c: &[u8]) -> String {
    let space = (c[1] >> 6) & 3;
    let tier = (c[1] >> 5) & 1;
    let profile = c[1] & 0x1f;
    let compat = u32::from_be_bytes([c[2], c[3], c[4], c[5]]);
    let rev = compat.reverse_bits();
    let cons = &c[6..12];
    let level = c[12];
    let mut s = format!(
        "{}.{}{}.{:x}.{}{}",
        fourcc_str(fourcc),
        ["", "A", "B", "C"][space as usize],
        profile,
        rev,
        if tier == 1 { 'H' } else { 'L' },
        level
    );
    let last = cons.iter().rposition(|&b| b != 0);
    if let Some(last) = last {
        for b in &cons[..=last] {
            s.push_str(&format!(".{:x}", b));
        }
    }
    s
}

/// Recursively finds a box by type inside a byte range of nested boxes.
fn find_nested<'a>(buf: &'a [u8], typ: &[u8; 4], depth: u32) -> Option<&'a [u8]> {
    if depth > 4 {
        return None;
    }
    for b in children(buf, 0, buf.len()) {
        if &b.typ == typ {
            return Some(b.payload(buf));
        }
        if &b.typ == b"wave" {
            if let Some(p) = find_nested(b.payload(buf), typ, depth + 1) {
                return Some(p);
            }
        }
    }
    None
}

fn parse_audio(entry: &[u8], fourcc: [u8; 4]) -> Result<CodecInfo> {
    let h = header_len(entry);
    let mut r = Rd::new(entry);
    r.skip(h)?;
    r.skip(8)?; // reserved + data_reference_index
    let version = r.u16()?;
    r.skip(2 + 4)?; // revision, vendor
    let mut channels = r.u16()? as u32;
    let mut sample_bits = r.u16()? as u32;
    r.skip(4)?; // compression id, packet size
    let mut sample_rate = (r.u32()? >> 16) as f64;
    let mut lpcm_flags = 0u32;
    match version {
        1 => r.skip(16)?,
        2 => {
            r.skip(4)?; // sizeOfStructOnly
            sample_rate = r.f64()?;
            channels = r.u32()?;
            r.skip(4)?; // always 0x7F000000
            sample_bits = r.u32()?;
            lpcm_flags = r.u32()?;
            r.skip(8)?; // bytes per packet, frames per packet
        }
        _ => {}
    }
    let kids_off = r.p;
    let kids_buf = &entry[kids_off.min(entry.len())..];
    let mut ci = CodecInfo {
        fourcc: fourcc_str(&fourcc),
        channels,
        sample_rate,
        sample_bits,
        ..Default::default()
    };
    let mut real = fourcc;
    if &fourcc == b"enca" {
        ci.encrypted = true;
        if let Some(sinf) = find_nested(kids_buf, b"sinf", 0) {
            if let Some(f) = find(&children(sinf, 0, sinf.len()), b"frma") {
                let p = f.payload(sinf);
                if p.len() >= 4 {
                    real = [p[0], p[1], p[2], p[3]];
                }
            }
        }
    }
    let pcm = |bits: u32, float: bool, be: bool, signed: bool| Some(PcmFormat { bits, float, big_endian: be, signed });
    match &real {
        b"mp4a" => {
            ci.name = "MPEG-4 audio".into();
            if let Some(esds) = find_nested(kids_buf, b"esds", 0) {
                if let Some((oti, dsi)) = parse_esds(esds) {
                    match oti {
                        0x40 | 0x66 | 0x67 | 0x68 => {
                            if let Some(asc) = dsi {
                                let (aot, sr, ch) = parse_asc(&asc);
                                ci.webcodecs = Some(format!("mp4a.40.{}", aot));
                                ci.name = format!("AAC {}", aac_name(aot));
                                if sr > 0 && ci.sample_rate == 0.0 {
                                    ci.sample_rate = sr as f64;
                                }
                                if ch > 0 && ci.channels == 0 {
                                    ci.channels = ch;
                                }
                                ci.description = Some(asc);
                            } else {
                                ci.webcodecs = Some("mp4a.40.2".into());
                                ci.name = "AAC".into();
                            }
                        }
                        0x69 | 0x6b => {
                            ci.webcodecs = Some("mp3".into());
                            ci.name = "MP3".into();
                        }
                        0xa5 => ci.name = "AC-3".into(),
                        0xa6 => ci.name = "E-AC-3".into(),
                        _ => ci.name = format!("MPEG-4 audio (object type 0x{:02x})", oti),
                    }
                }
            }
        }
        b".mp3" => {
            ci.webcodecs = Some("mp3".into());
            ci.name = "MP3".into();
        }
        b"Opus" => {
            ci.name = "Opus".into();
            ci.webcodecs = Some("opus".into());
            if let Some(d) = find_nested(kids_buf, b"dOps", 0) {
                if let Some(head) = dops_to_opushead(d) {
                    ci.description = Some(head);
                }
                ci.sample_rate = 48000.0;
            }
        }
        b"fLaC" => {
            ci.name = "FLAC".into();
            ci.webcodecs = Some("flac".into());
            if let Some(d) = find_nested(kids_buf, b"dfLa", 0) {
                if d.len() > 4 {
                    let mut v = b"fLaC".to_vec();
                    v.extend_from_slice(&d[4..]);
                    ci.description = Some(v);
                }
            }
        }
        b"ac-3" => ci.name = "Dolby Digital (AC-3)".into(),
        b"ec-3" => ci.name = "Dolby Digital Plus (E-AC-3)".into(),
        b"alac" => ci.name = "Apple Lossless (ALAC)".into(),
        b"samr" => ci.name = "AMR-NB".into(),
        b"sawb" => ci.name = "AMR-WB".into(),
        b"ulaw" => {
            ci.name = "G.711 µ-law".into();
            ci.webcodecs = Some("ulaw".into());
        }
        b"alaw" => {
            ci.name = "G.711 A-law".into();
            ci.webcodecs = Some("alaw".into());
        }
        b"sowt" => {
            ci.name = "PCM signed little-endian".into();
            ci.pcm = pcm(if sample_bits == 0 { 16 } else { sample_bits }, false, false, true);
        }
        b"twos" => {
            ci.name = "PCM signed big-endian".into();
            ci.pcm = pcm(if sample_bits == 0 { 16 } else { sample_bits }, false, sample_bits != 8, true);
        }
        b"raw " => {
            ci.name = "PCM unsigned 8-bit".into();
            ci.pcm = pcm(8, false, false, false);
        }
        b"in24" | b"in32" | b"fl32" | b"fl64" => {
            let bits = match &real {
                b"in24" => 24,
                b"in32" | b"fl32" => 32,
                _ => 64,
            };
            let float = real[0] == b'f';
            // QuickTime: big-endian unless an 'enda' atom says little-endian.
            let mut be = true;
            if let Some(e) = find_nested(kids_buf, b"enda", 0) {
                if e.len() >= 2 && u16::from_be_bytes([e[0], e[1]]) != 0 {
                    be = false;
                }
            }
            ci.name = format!("PCM {}-bit {}", bits, if float { "float" } else { "integer" });
            ci.pcm = pcm(bits, float, be, true);
        }
        b"lpcm" => {
            let float = lpcm_flags & 1 != 0;
            let be = lpcm_flags & 2 != 0;
            let signed = lpcm_flags & 4 != 0 || float;
            ci.name = format!("PCM {}-bit {}", sample_bits, if float { "float" } else { "integer" });
            ci.pcm = pcm(sample_bits, float, be, signed);
        }
        b"ipcm" | b"fpcm" => {
            // ISO/IEC 23003-5: pcmC child gives endianness and sample size.
            let mut be = true;
            let mut bits = sample_bits;
            if let Some(p) = find_nested(kids_buf, b"pcmC", 0) {
                if p.len() >= 6 {
                    be = p[4] & 1 == 0;
                    bits = p[5] as u32;
                }
            }
            let float = &real == b"fpcm";
            ci.name = format!("PCM {}-bit {}", bits, if float { "float" } else { "integer" });
            ci.pcm = pcm(bits, float, be, true);
        }
        _ => ci.name = fourcc_str(&real),
    }
    if let Some(p) = &ci.pcm {
        if !matches!(p.bits, 8 | 16 | 24 | 32 | 64) || (p.float && !matches!(p.bits, 32 | 64)) {
            ci.pcm = None;
        }
    }
    if ci.encrypted {
        ci.webcodecs = None;
        ci.pcm = None;
        ci.name = format!("{} (encrypted)", ci.name);
    }
    Ok(ci)
}

fn aac_name(aot: u32) -> &'static str {
    match aot {
        1 => "Main",
        2 => "LC",
        3 => "SSR",
        4 => "LTP",
        5 => "HE (SBR)",
        29 => "HE v2 (PS)",
        23 => "LD",
        39 => "ELD",
        _ => "",
    }
}

fn desc_len(r: &mut Rd) -> Option<usize> {
    let mut len = 0usize;
    for _ in 0..4 {
        let b = r.u8().ok()?;
        len = (len << 7) | (b & 0x7f) as usize;
        if b & 0x80 == 0 {
            break;
        }
    }
    Some(len)
}

/// Returns (objectTypeIndication, DecoderSpecificInfo).
pub fn parse_esds(esds: &[u8]) -> Option<(u8, Option<Vec<u8>>)> {
    let mut r = Rd::new(esds);
    r.skip(4).ok()?;
    if r.u8().ok()? != 0x03 {
        return None;
    }
    let _ = desc_len(&mut r)?;
    r.skip(2).ok()?;
    let flags = r.u8().ok()?;
    if flags & 0x80 != 0 {
        r.skip(2).ok()?;
    }
    if flags & 0x40 != 0 {
        let l = r.u8().ok()? as usize;
        r.skip(l).ok()?;
    }
    if flags & 0x20 != 0 {
        r.skip(2).ok()?;
    }
    if r.u8().ok()? != 0x04 {
        return None;
    }
    let _ = desc_len(&mut r)?;
    let oti = r.u8().ok()?;
    r.skip(1 + 3 + 4 + 4).ok()?;
    let mut dsi = None;
    if r.remaining() > 1 && r.u8().ok()? == 0x05 {
        let l = desc_len(&mut r)?;
        if let Ok(b) = r.bytes(l) {
            dsi = Some(b.to_vec());
        }
    }
    Some((oti, dsi))
}

struct Bits<'a> {
    b: &'a [u8],
    p: usize,
}
impl<'a> Bits<'a> {
    fn get(&mut self, n: u32) -> u32 {
        let mut v = 0;
        for _ in 0..n {
            let byte = self.b.get(self.p / 8).copied().unwrap_or(0);
            v = (v << 1) | ((byte >> (7 - (self.p % 8))) & 1) as u32;
            self.p += 1;
        }
        v
    }
}

const AAC_RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];

/// Returns (audioObjectType, sampleRate, channelConfiguration) from an AudioSpecificConfig.
pub fn parse_asc(asc: &[u8]) -> (u32, u32, u32) {
    let mut b = Bits { b: asc, p: 0 };
    let mut aot = b.get(5);
    if aot == 31 {
        aot = 32 + b.get(6);
    }
    let fi = b.get(4);
    let sr = if fi == 15 { b.get(24) } else { AAC_RATES.get(fi as usize).copied().unwrap_or(0) };
    let ch = b.get(4);
    (aot, sr, ch)
}

/// Converts an MP4 `dOps` payload into an Ogg-style `OpusHead` (WebCodecs description).
pub fn dops_to_opushead(d: &[u8]) -> Option<Vec<u8>> {
    if d.len() < 11 {
        return None;
    }
    let ch = d[1];
    let preskip = u16::from_be_bytes([d[2], d[3]]);
    let rate = u32::from_be_bytes([d[4], d[5], d[6], d[7]]);
    let gain = i16::from_be_bytes([d[8], d[9]]);
    let family = d[10];
    let mut v = b"OpusHead".to_vec();
    v.push(1);
    v.push(ch);
    v.extend_from_slice(&preskip.to_le_bytes());
    v.extend_from_slice(&rate.to_le_bytes());
    v.extend_from_slice(&gain.to_le_bytes());
    v.push(family);
    if family != 0 {
        if d.len() < 13 + ch as usize {
            return None;
        }
        v.extend_from_slice(&d[11..13 + ch as usize]);
    }
    Some(v)
}

/// Returns the pre-skip from an OpusHead.
pub fn opushead_preskip(h: &[u8]) -> Option<u16> {
    if h.len() >= 19 && &h[0..8] == b"OpusHead" {
        Some(u16::from_le_bytes([h[10], h[11]]))
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Builders for sample entries of re-encoded tracks.
// ---------------------------------------------------------------------------

fn wrap_stsd(entry: &[u8]) -> Vec<u8> {
    let mut w = Wr::new();
    w.begin_full(b"stsd", 0, 0);
    w.u32(1);
    w.bytes(entry);
    w.end();
    w.b
}

/// Builds an `stsd` for an encoded video track. `codec` is the WebCodecs codec
/// string, `desc` the decoder description returned by the encoder.
pub fn build_video_stsd(codec: &str, desc: Option<&[u8]>, width: u32, height: u32, pasp: Option<(u32, u32)>) -> Result<Vec<u8>> {
    let (fourcc, cfg_box): (&[u8; 4], Option<([u8; 4], Vec<u8>)>) = if codec.starts_with("avc1") || codec.starts_with("avc3") {
        let d = desc.ok_or_else(|| crate::bytes::Error("H.264 encoder returned no avcC".into()))?;
        (b"avc1", Some((*b"avcC", d.to_vec())))
    } else if codec.starts_with("hvc1") || codec.starts_with("hev1") {
        let d = desc.ok_or_else(|| crate::bytes::Error("HEVC encoder returned no hvcC".into()))?;
        (b"hvc1", Some((*b"hvcC", d.to_vec())))
    } else if codec.starts_with("vp09") {
        // vp09.PP.LL.DD
        let parts: Vec<&str> = codec.split('.').collect();
        let num = |i: usize, d: u8| parts.get(i).and_then(|s| s.parse::<u8>().ok()).unwrap_or(d);
        let mut v = Wr::new();
        v.u8(1); // version
        v.u24(0);
        v.u8(num(1, 0));
        v.u8(num(2, 10));
        v.u8((num(3, 8) << 4) | (1 << 1)); // bitdepth, chroma 4:2:0 colocated(1), limited range
        v.u8(1);
        v.u8(1);
        v.u8(1);
        v.u16(0);
        (b"vp09", Some((*b"vpcC", v.b)))
    } else if codec.starts_with("av01") {
        let d = desc.ok_or_else(|| crate::bytes::Error("AV1 encoder returned no av1C".into()))?;
        (b"av01", Some((*b"av1C", d.to_vec())))
    } else {
        return err(format!("unsupported output video codec {}", codec));
    };
    let mut w = Wr::new();
    w.begin(fourcc);
    w.zeros(6);
    w.u16(1);
    w.zeros(16);
    w.u16(width as u16);
    w.u16(height as u16);
    w.u32(0x0048_0000);
    w.u32(0x0048_0000);
    w.u32(0);
    w.u16(1);
    let mut name = [0u8; 32];
    let label = b"Movie Sniper";
    name[0] = label.len() as u8;
    name[1..1 + label.len()].copy_from_slice(label);
    w.bytes(&name);
    w.u16(0x0018);
    w.i16(-1);
    if let Some((t, b)) = cfg_box {
        w.begin(&t);
        w.bytes(&b);
        w.end();
    }
    if let Some((h, v)) = pasp {
        if h != v {
            w.begin(b"pasp");
            w.u32(h);
            w.u32(v);
            w.end();
        }
    }
    w.end();
    Ok(wrap_stsd(&w.b))
}

fn write_desc(w: &mut Wr, tag: u8, body: &[u8]) {
    w.u8(tag);
    // 4-byte length form, like most muxers.
    let l = body.len() as u32;
    w.u8(0x80 | ((l >> 21) & 0x7f) as u8);
    w.u8(0x80 | ((l >> 14) & 0x7f) as u8);
    w.u8(0x80 | ((l >> 7) & 0x7f) as u8);
    w.u8((l & 0x7f) as u8);
    w.bytes(body);
}

/// Builds an `stsd` for an encoded audio track (AAC or Opus).
pub fn build_audio_stsd(codec: &str, desc: Option<&[u8]>, channels: u32, sample_rate: u32, bitrate: u32) -> Result<Vec<u8>> {
    let mut w = Wr::new();
    let is_opus = codec == "opus";
    w.begin(if is_opus { b"Opus" } else { b"mp4a" });
    w.zeros(6);
    w.u16(1);
    w.zeros(8);
    w.u16(channels as u16);
    w.u16(16);
    w.u16(0);
    w.u16(0);
    let sr_field = if sample_rate > 65535 { 0 } else { sample_rate << 16 };
    w.u32(sr_field);
    if is_opus {
        let head = desc.map(|d| d.to_vec());
        let (preskip, rate, gain, family, table) = match &head {
            Some(h) if h.len() >= 19 && &h[0..8] == b"OpusHead" => (
                u16::from_le_bytes([h[10], h[11]]),
                u32::from_le_bytes([h[12], h[13], h[14], h[15]]),
                i16::from_le_bytes([h[16], h[17]]),
                h[18],
                h[19..].to_vec(),
            ),
            _ => (312, sample_rate, 0, 0, vec![]),
        };
        w.begin(b"dOps");
        w.u8(0);
        w.u8(channels as u8);
        w.u16(preskip);
        w.u32(rate);
        w.i16(gain);
        w.u8(family);
        if family != 0 {
            w.bytes(&table);
        }
        w.end();
    } else {
        let asc = desc.ok_or_else(|| crate::bytes::Error("AAC encoder returned no AudioSpecificConfig".into()))?;
        let mut dcd = Wr::new();
        dcd.u8(0x40);
        dcd.u8(0x15); // audio stream
        dcd.u24(0);
        dcd.u32(bitrate);
        dcd.u32(bitrate);
        write_desc(&mut dcd, 0x05, asc);
        let mut es = Wr::new();
        es.u16(1);
        es.u8(0);
        write_desc(&mut es, 0x04, &dcd.b);
        write_desc(&mut es, 0x06, &[0x02]);
        w.begin_full(b"esds", 0, 0);
        write_desc(&mut w, 0x03, &es.b);
        w.end();
    }
    w.end();
    Ok(wrap_stsd(&w.b))
}
