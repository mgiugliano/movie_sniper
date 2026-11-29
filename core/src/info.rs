//! Media information for the UI (serialized as JSON).

use crate::codec::CodecInfo;
use crate::mp4::{Kind, Movie, Track};
use serde::Serialize;

#[derive(Serialize)]
pub struct TrackInfo {
    pub index: usize,
    pub id: u32,
    pub kind: &'static str,
    pub enabled: bool,
    pub codec: CodecInfo,
    pub handler_name: String,
    pub language: String,
    pub timescale: u32,
    pub start: f64,
    pub duration: f64,
    pub samples: u64,
    pub sync_samples: u64,
    pub bytes: u64,
    pub bitrate: f64,
    pub fps: f64,
    pub vfr: bool,
    pub display_width: f64,
    pub display_height: f64,
    pub rotation: i32,
    pub edit_media_time: i64,
    pub edit_lead: f64,
}

#[derive(Serialize)]
pub struct Info {
    pub format: String,
    pub major_brand: String,
    pub compatible_brands: Vec<String>,
    pub file_size: u64,
    pub duration: f64,
    pub overall_bitrate: f64,
    pub movie_timescale: u32,
    pub creation_time_unix: Option<f64>,
    pub fragmented: bool,
    pub fast_start: bool,
    pub tags: Vec<(String, String)>,
    pub warnings: Vec<String>,
    pub tracks: Vec<TrackInfo>,
    pub video_track: Option<usize>,
}

fn track_info(i: usize, t: &Track) -> TrackInfo {
    let dur = t.media_duration_sec();
    let fps = if t.kind == Kind::Video && dur > 0.0 { t.sample_count as f64 / dur } else { 0.0 };
    // VFR check on the first few thousand samples.
    let mut vfr = false;
    if t.kind == Kind::Video && t.samples.len() > 2 {
        let n = t.samples.len().min(5000) - 1;
        let d0 = t.samples[0].dur;
        let mut diff = 0;
        for s in &t.samples[..n] {
            if (s.dur as i64 - d0 as i64).abs() > (d0 as i64 / 50).max(1) {
                diff += 1;
            }
        }
        vfr = diff > n / 20;
    }
    let rot = t.rotation();
    let (mut w, mut h) = ((t.tkhd_width as f64) / 65536.0, (t.tkhd_height as f64) / 65536.0);
    if w <= 0.0 || h <= 0.0 {
        let par = t.codec.pasp.map(|(a, b)| a as f64 / b as f64).unwrap_or(1.0);
        w = t.codec.width as f64 * par;
        h = t.codec.height as f64;
    }
    if rot == 90 || rot == 270 {
        std::mem::swap(&mut w, &mut h);
    }
    TrackInfo {
        index: i,
        id: t.id,
        kind: match t.kind {
            Kind::Video => "video",
            Kind::Audio => "audio",
            Kind::Other => "other",
        },
        enabled: t.tkhd_flags & 1 != 0,
        codec: t.codec.clone(),
        handler_name: t.handler_name.clone(),
        language: t.language.clone(),
        timescale: t.timescale,
        start: if t.samples.is_empty() { 0.0 } else { t.start_pt() },
        duration: if t.samples.is_empty() { 0.0 } else { t.end_pt() - t.start_pt() },
        samples: t.sample_count,
        sync_samples: t.sync_count,
        bytes: t.total_bytes,
        bitrate: if dur > 0.0 { t.total_bytes as f64 * 8.0 / dur } else { 0.0 },
        fps,
        vfr,
        display_width: w,
        display_height: h,
        rotation: rot,
        edit_media_time: t.edit.media_time,
        edit_lead: t.edit.lead,
    }
}

pub fn movie_info(mv: &Movie) -> Info {
    let dur = mv.duration_sec();
    let format = if mv.is_qt {
        "QuickTime (MOV)".to_string()
    } else {
        match mv.major_brand.trim() {
            "M4A" => "MPEG-4 audio (M4A)".into(),
            "M4V" => "MPEG-4 video (M4V)".into(),
            "3gp4" | "3gp5" | "3gp6" | "3g2a" => "3GPP".into(),
            _ => "MPEG-4 (MP4)".into(),
        }
    };
    let creation = if mv.creation_time > 2_082_844_800 {
        Some((mv.creation_time - 2_082_844_800) as f64)
    } else {
        None
    };
    let video_track = mv
        .tracks
        .iter()
        .position(|t| t.kind == Kind::Video && t.tkhd_flags & 1 != 0)
        .or_else(|| mv.tracks.iter().position(|t| t.kind == Kind::Video));
    Info {
        format,
        major_brand: mv.major_brand.clone(),
        compatible_brands: mv.compat.clone(),
        file_size: mv.file_size,
        duration: dur,
        overall_bitrate: if dur > 0.0 { mv.file_size as f64 * 8.0 / dur } else { 0.0 },
        movie_timescale: mv.timescale,
        creation_time_unix: creation,
        fragmented: mv.fragmented,
        fast_start: mv.moov_at_start,
        tags: mv.tags.clone(),
        warnings: mv.warnings.clone(),
        tracks: mv.tracks.iter().enumerate().map(|(i, t)| track_info(i, t)).collect(),
        video_track,
    }
}
