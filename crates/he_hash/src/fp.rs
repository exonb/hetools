//! Fingerprints of inputs and parameters: a stable 64-bit FNV-1a over tagged parts (the identity a cache file keeps).
use std::path::Path;

/// Stable 64-bit FNV-1a hash (independent of the Rust version, unlike `DefaultHasher`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fp(pub u64);

impl Default for Fp {
    fn default() -> Self {
        Fp(0xcbf29ce484222325)
    }
}

impl Fp {
    pub fn new(tag: &str) -> Fp {
        Fp::default().str(tag)
    }
    pub fn bytes(mut self, b: &[u8]) -> Fp {
        for &x in b {
            self.0 ^= x as u64;
            self.0 = self.0.wrapping_mul(0x100000001b3);
        }
        // separator so that ("ab","c") != ("a","bc")
        self.0 ^= 0xff;
        self.0 = self.0.wrapping_mul(0x100000001b3);
        self
    }
    pub fn str(self, s: &str) -> Fp {
        self.bytes(s.as_bytes())
    }
    pub fn u64(self, v: u64) -> Fp {
        self.bytes(&v.to_le_bytes())
    }
    pub fn fp(self, o: Fp) -> Fp {
        self.u64(o.0)
    }
    /// Parameters are hashed through their `Debug` text (all parameter structs derive it).
    pub fn dbg<T: std::fmt::Debug>(self, v: &T) -> Fp {
        self.str(&format!("{:?}", v))
    }
    /// Path + size + modification time of a file (cheap identity of big inputs).
    pub fn file(self, p: &Path) -> Fp {
        let (size, mt) = size_mtime(p);
        self.str(&p.to_string_lossy()).u64(size).u64(mt)
    }
    /// File name + size + modification time: the same file reached through different mount points (a share seen from two
    /// machines) has one identity.
    pub fn file_portable(self, p: &Path) -> Fp {
        let (size, mt) = size_mtime(p);
        self.str(&p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()).u64(size).u64(mt)
    }
    /// Size + the first and last megabyte of a file: the identity of its content, whatever its path or modification time
    /// (a BAM copied with `cp`, or seen from another machine, stays the same file).
    pub fn file_content(self, p: &Path) -> Fp {
        use std::io::{Read, Seek, SeekFrom};
        const PART: u64 = 1 << 20;
        let read = || -> std::io::Result<(u64, Vec<u8>, Vec<u8>)> {
            let mut f = std::fs::File::open(p)?;
            let size = f.metadata()?.len();
            let mut head = vec![0u8; PART.min(size) as usize];
            f.read_exact(&mut head)?;
            let n = PART.min(size);
            f.seek(SeekFrom::Start(size - n))?;
            let mut tail = vec![0u8; n as usize];
            f.read_exact(&mut tail)?;
            Ok((size, head, tail))
        };
        match read() {
            Ok((size, head, tail)) => self.str("content").u64(size).bytes(&head).bytes(&tail),
            Err(_) => self.file_portable(p),
        }
    }
    pub fn hex(&self) -> String {
        format!("{:016x}", self.0)
    }
}

fn size_mtime(p: &Path) -> (u64, u64) {
    let m = std::fs::metadata(p).ok();
    let size = m.as_ref().map(|m| m.len()).unwrap_or(0);
    let mt = m
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    (size, mt)
}
