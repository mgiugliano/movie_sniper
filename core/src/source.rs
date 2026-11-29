//! Random-access byte source. In the browser it is backed by `FileReaderSync`
//! on `File.slice()` (inside a Worker), so files are never loaded whole.

use crate::bytes::{err, Result};

pub trait Source {
    fn len(&self) -> u64;
    /// Fills `buf` completely from `offset`, or errors.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()>;

    fn read_vec(&self, offset: u64, len: usize) -> Result<Vec<u8>> {
        if offset.checked_add(len as u64).map_or(true, |e| e > self.len()) {
            return err(format!(
                "read beyond end of file (offset {}, length {}, file size {})",
                offset,
                len,
                self.len()
            ));
        }
        let mut v = vec![0u8; len];
        self.read_at(offset, &mut v)?;
        Ok(v)
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub struct FileSource {
    f: std::fs::File,
    len: u64,
}

#[cfg(not(target_arch = "wasm32"))]
impl FileSource {
    pub fn open(path: &str) -> Result<Self> {
        let f = std::fs::File::open(path).map_err(|e| crate::bytes::Error(e.to_string()))?;
        let len = f.metadata().map_err(|e| crate::bytes::Error(e.to_string()))?.len();
        Ok(FileSource { f, len })
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Source for FileSource {
    fn len(&self) -> u64 {
        self.len
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        use std::os::unix::fs::FileExt;
        self.f
            .read_exact_at(buf, offset)
            .map_err(|e| crate::bytes::Error(e.to_string()))
    }
}
