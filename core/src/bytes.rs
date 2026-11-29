//! Error type, big-endian byte reader and writer helpers.

use std::fmt;

#[derive(Debug, Clone)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

pub fn err<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error(msg.into()))
}

/// Bounds-checked big-endian reader over a byte slice.
pub struct Rd<'a> {
    pub b: &'a [u8],
    pub p: usize,
}

impl<'a> Rd<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Rd { b, p: 0 }
    }
    #[inline]
    pub fn remaining(&self) -> usize {
        self.b.len().saturating_sub(self.p)
    }
    #[inline]
    fn need(&self, n: usize) -> Result<()> {
        if self.remaining() < n {
            err(format!("truncated data (need {} bytes, have {})", n, self.remaining()))
        } else {
            Ok(())
        }
    }
    pub fn skip(&mut self, n: usize) -> Result<()> {
        self.need(n)?;
        self.p += n;
        Ok(())
    }
    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        self.need(n)?;
        let s = &self.b[self.p..self.p + n];
        self.p += n;
        Ok(s)
    }
    pub fn rest(&mut self) -> &'a [u8] {
        let s = &self.b[self.p.min(self.b.len())..];
        self.p = self.b.len();
        s
    }
    pub fn u8(&mut self) -> Result<u8> {
        self.need(1)?;
        let v = self.b[self.p];
        self.p += 1;
        Ok(v)
    }
    pub fn u16(&mut self) -> Result<u16> {
        let s = self.bytes(2)?;
        Ok(u16::from_be_bytes([s[0], s[1]]))
    }
    pub fn i16(&mut self) -> Result<i16> {
        Ok(self.u16()? as i16)
    }
    pub fn u24(&mut self) -> Result<u32> {
        let s = self.bytes(3)?;
        Ok(((s[0] as u32) << 16) | ((s[1] as u32) << 8) | s[2] as u32)
    }
    pub fn u32(&mut self) -> Result<u32> {
        let s = self.bytes(4)?;
        Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }
    pub fn i32(&mut self) -> Result<i32> {
        Ok(self.u32()? as i32)
    }
    pub fn u64(&mut self) -> Result<u64> {
        let s = self.bytes(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(s);
        Ok(u64::from_be_bytes(a))
    }
    pub fn i64(&mut self) -> Result<i64> {
        Ok(self.u64()? as i64)
    }
    pub fn fourcc(&mut self) -> Result<[u8; 4]> {
        let s = self.bytes(4)?;
        Ok([s[0], s[1], s[2], s[3]])
    }
    pub fn f64(&mut self) -> Result<f64> {
        Ok(f64::from_bits(self.u64()?))
    }
}

/// Big-endian writer with support for nested MP4 boxes.
#[derive(Default)]
pub struct Wr {
    pub b: Vec<u8>,
    stack: Vec<usize>,
}

impl Wr {
    pub fn new() -> Self {
        Wr { b: Vec::new(), stack: Vec::new() }
    }
    pub fn u8(&mut self, v: u8) {
        self.b.push(v);
    }
    pub fn u16(&mut self, v: u16) {
        self.b.extend_from_slice(&v.to_be_bytes());
    }
    pub fn i16(&mut self, v: i16) {
        self.b.extend_from_slice(&v.to_be_bytes());
    }
    pub fn u24(&mut self, v: u32) {
        self.b.extend_from_slice(&v.to_be_bytes()[1..]);
    }
    pub fn u32(&mut self, v: u32) {
        self.b.extend_from_slice(&v.to_be_bytes());
    }
    pub fn i32(&mut self, v: i32) {
        self.b.extend_from_slice(&v.to_be_bytes());
    }
    pub fn u64(&mut self, v: u64) {
        self.b.extend_from_slice(&v.to_be_bytes());
    }
    pub fn i64(&mut self, v: i64) {
        self.b.extend_from_slice(&v.to_be_bytes());
    }
    pub fn bytes(&mut self, v: &[u8]) {
        self.b.extend_from_slice(v);
    }
    pub fn zeros(&mut self, n: usize) {
        self.b.resize(self.b.len() + n, 0);
    }
    /// Opens a box; must be closed with `end`.
    pub fn begin(&mut self, typ: &[u8; 4]) {
        self.stack.push(self.b.len());
        self.u32(0);
        self.bytes(typ);
    }
    /// Opens a full box (version + flags).
    pub fn begin_full(&mut self, typ: &[u8; 4], version: u8, flags: u32) {
        self.begin(typ);
        self.u8(version);
        self.u24(flags);
    }
    pub fn end(&mut self) {
        let start = self.stack.pop().expect("unbalanced box");
        let size = (self.b.len() - start) as u64;
        assert!(size <= u32::MAX as u64, "box too large");
        self.b[start..start + 4].copy_from_slice(&(size as u32).to_be_bytes());
    }
}

pub fn fourcc_str(f: &[u8; 4]) -> String {
    f.iter()
        .map(|&c| if (0x20..0x7f).contains(&c) { c as char } else { '?' })
        .collect()
}
