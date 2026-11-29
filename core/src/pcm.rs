//! Interleaved PCM bytes to planar f32.

use crate::codec::PcmFormat;

/// Converts interleaved PCM to planar f32. Returns (planar data, frames).
pub fn to_planar_f32(data: &[u8], f: &PcmFormat, channels: usize) -> (Vec<f32>, usize) {
    let ch = channels.max(1);
    let bps = (f.bits / 8) as usize;
    let frames = data.len() / (bps * ch);
    let mut out = vec![0f32; frames * ch];
    for i in 0..frames {
        for c in 0..ch {
            let o = (i * ch + c) * bps;
            let b = &data[o..o + bps];
            let v: f32 = match (f.bits, f.float) {
                (8, false) => {
                    if f.signed {
                        (b[0] as i8) as f32 / 128.0
                    } else {
                        (b[0] as f32 - 128.0) / 128.0
                    }
                }
                (16, false) => {
                    let x = if f.big_endian { i16::from_be_bytes([b[0], b[1]]) } else { i16::from_le_bytes([b[0], b[1]]) };
                    x as f32 / 32768.0
                }
                (24, false) => {
                    let (hi, mid, lo) = if f.big_endian { (b[0], b[1], b[2]) } else { (b[2], b[1], b[0]) };
                    let x = (((hi as u32) << 24) | ((mid as u32) << 16) | ((lo as u32) << 8)) as i32 >> 8;
                    x as f32 / 8_388_608.0
                }
                (32, false) => {
                    let a = [b[0], b[1], b[2], b[3]];
                    let x = if f.big_endian { i32::from_be_bytes(a) } else { i32::from_le_bytes(a) };
                    x as f32 / 2_147_483_648.0
                }
                (32, true) => {
                    let a = [b[0], b[1], b[2], b[3]];
                    if f.big_endian { f32::from_be_bytes(a) } else { f32::from_le_bytes(a) }
                }
                (64, true) => {
                    let mut a = [0u8; 8];
                    a.copy_from_slice(b);
                    (if f.big_endian { f64::from_be_bytes(a) } else { f64::from_le_bytes(a) }) as f32
                }
                _ => 0.0,
            };
            out[c * frames + i] = v;
        }
    }
    (out, frames)
}
