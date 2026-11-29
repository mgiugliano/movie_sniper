//! In-memory ISO-BMFF box iteration.

use crate::bytes::{err, Result};

#[derive(Debug, Clone, Copy)]
pub struct BoxRef {
    pub typ: [u8; 4],
    /// Absolute start of the box (header included).
    pub start: usize,
    /// Start of the payload.
    pub data: usize,
    /// End of the box (exclusive).
    pub end: usize,
}

impl BoxRef {
    pub fn payload<'a>(&self, buf: &'a [u8]) -> &'a [u8] {
        &buf[self.data..self.end]
    }
    pub fn whole<'a>(&self, buf: &'a [u8]) -> &'a [u8] {
        &buf[self.start..self.end]
    }
}

/// Lists the boxes contained in `buf[from..to]`. Lenient: stops at the first
/// malformed header (QuickTime files often end containers with 4 zero bytes).
pub fn children(buf: &[u8], from: usize, to: usize) -> Vec<BoxRef> {
    let mut out = Vec::new();
    let to = to.min(buf.len());
    let mut p = from;
    while p + 8 <= to {
        let size32 = u32::from_be_bytes([buf[p], buf[p + 1], buf[p + 2], buf[p + 3]]) as u64;
        let typ = [buf[p + 4], buf[p + 5], buf[p + 6], buf[p + 7]];
        let (mut hdr, size) = match size32 {
            1 => {
                if p + 16 > to {
                    break;
                }
                let mut a = [0u8; 8];
                a.copy_from_slice(&buf[p + 8..p + 16]);
                (16usize, u64::from_be_bytes(a))
            }
            0 => (8usize, (to - p) as u64),
            s => (8usize, s),
        };
        if &typ == b"uuid" {
            hdr += 16;
        }
        if size < hdr as u64 || (p as u64 + size) > to as u64 {
            break;
        }
        let end = p + size as usize;
        out.push(BoxRef { typ, start: p, data: p + hdr, end });
        p = end;
    }
    out
}

pub fn find<'a>(boxes: &'a [BoxRef], typ: &[u8; 4]) -> Option<&'a BoxRef> {
    boxes.iter().find(|b| &b.typ == typ)
}

/// Payload of a direct child box.
pub fn child_payload<'a>(buf: &'a [u8], parent: &BoxRef, typ: &[u8; 4]) -> Option<&'a [u8]> {
    let c = children(buf, parent.data, parent.end);
    find(&c, typ).map(|b| b.payload(buf))
}

/// Reads a full-box header (version, flags).
pub fn full_header(p: &[u8]) -> Result<(u8, u32, &[u8])> {
    if p.len() < 4 {
        return err("truncated full box");
    }
    Ok((p[0], ((p[1] as u32) << 16) | ((p[2] as u32) << 8) | p[3] as u32, &p[4..]))
}
