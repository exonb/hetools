//! KAR archive: 24-byte header, a table of contents (a PBSTree of entries, directories nesting their own trees),
//! then the files' bytes. Files are read by position, so one open archive serves every thread.
use anyhow::{bail, ensure, Context, Result};
use std::collections::HashMap;
use std::fs::File;
use std::path::Path;

pub(crate) const NATIVE: u32 = 0x0503_1988;

pub(crate) struct Kar {
    f: File,
    /// path -> (absolute offset, size); empty files have size 0
    files: HashMap<String, (u64, u64)>,
}

/// Nodes of a persisted binary search tree, and the tree's size in bytes.
pub(crate) fn pbst(b: &[u8]) -> Result<(Vec<&[u8]>, usize)> {
    ensure!(b.len() >= 4, "PBSTree truncated");
    let n = u32::from_le_bytes(b[..4].try_into().unwrap()) as usize;
    if n == 0 {
        return Ok((vec![], 4));
    }
    ensure!(b.len() >= 8, "PBSTree truncated");
    let dsz = u32::from_le_bytes(b[4..8].try_into().unwrap()) as usize;
    let w = if dsz <= 256 { 1 } else if dsz <= 65536 { 2 } else { 4 };
    let ds = 8 + n * w;
    ensure!(b.len() >= ds + dsz, "PBSTree truncated");
    let at = |i: usize| -> usize {
        let p = 8 + i * w;
        match w {
            1 => b[p] as usize,
            2 => u16::from_le_bytes([b[p], b[p + 1]]) as usize,
            _ => u32::from_le_bytes(b[p..p + 4].try_into().unwrap()) as usize,
        }
    };
    let nodes = (0..n).map(|i| &b[ds + at(i)..ds + if i + 1 < n { at(i + 1) } else { dsz }]).collect();
    Ok((nodes, ds + dsz))
}

fn toc(b: &[u8], dir: &str, base: u64, out: &mut HashMap<String, (u64, u64)>) -> Result<()> {
    for node in pbst(b)?.0 {
        ensure!(node.len() >= 2, "TOC entry truncated");
        let nl = u16::from_le_bytes([node[0], node[1]]) as usize;
        ensure!(node.len() >= 2 + nl + 13, "TOC entry truncated");
        let name = std::str::from_utf8(&node[2..2 + nl])?;
        let path = if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") };
        let (typ, tail) = (node[2 + nl + 12], &node[2 + nl + 13..]);
        match typ {
            1 => toc(tail, &path, base, out)?,
            2 => {
                ensure!(tail.len() >= 16, "TOC file entry truncated");
                let off = u64::from_le_bytes(tail[..8].try_into().unwrap());
                let size = u64::from_le_bytes(tail[8..16].try_into().unwrap());
                out.insert(path, (base + off, size));
            }
            6 => {
                out.insert(path, (0, 0));
            }
            // chunked (sparse) files and links: not used by the columns read here
            _ => {}
        }
    }
    Ok(())
}

impl Kar {
    pub(crate) fn open(p: &Path) -> Result<Kar> {
        let f = File::open(p).with_context(|| format!("opening {}", p.display()))?;
        let len = f.metadata()?.len();
        let mut h = [0u8; 24];
        read_at(&f, &mut h, 0)?;
        ensure!(&h[..8] == b"NCBI.sra", "{}: not an SRA archive", p.display());
        let bo = u32::from_le_bytes(h[8..12].try_into().unwrap());
        if bo != NATIVE {
            bail!("{}: byte-swapped archive (not supported)", p.display());
        }
        ensure!(u32::from_le_bytes(h[12..16].try_into().unwrap()) == 1, "{}: archive version", p.display());
        let foff = u64::from_le_bytes(h[16..24].try_into().unwrap());
        ensure!(foff >= 28 && foff <= len, "{}: bad header", p.display());
        let mut t = vec![0u8; (foff - 24) as usize];
        read_at(&f, &mut t, 24)?;
        let mut files = HashMap::new();
        toc(&t, "", foff, &mut files)?;
        if let Some((k, _)) = files.iter().find(|(_, &(o, s))| o + s > len) {
            bail!("{}: truncated ({k} lies past the end of the file)", p.display());
        }
        Ok(Kar { f, files })
    }
    pub(crate) fn file(&self, path: &str) -> Option<(u64, u64)> {
        self.files.get(path).copied()
    }
    /// directories that hold a file of this name, sorted
    pub(crate) fn dirs_with(&self, name: &str) -> Vec<String> {
        let mut v: Vec<String> = self.files.keys().filter_map(|k| k.strip_suffix(name)?.strip_suffix('/').map(String::from)).collect();
        v.sort();
        v
    }
    pub(crate) fn has_prefix(&self, pre: &str) -> bool {
        self.files.keys().any(|k| k.starts_with(pre))
    }
    /// `n` bytes from `off` of an archive file
    pub(crate) fn read(&self, path: &str, off: u64, n: usize) -> Result<Vec<u8>> {
        let (o, s) = self.file(path).with_context(|| format!("{path}: not in the archive"))?;
        ensure!(off + n as u64 <= s, "{path}: read past its end");
        self.read_abs(o + off, n)
    }
    pub(crate) fn read_all(&self, path: &str) -> Result<Vec<u8>> {
        let (_, s) = self.file(path).with_context(|| format!("{path}: not in the archive"))?;
        self.read(path, 0, s as usize)
    }
    pub(crate) fn read_abs(&self, off: u64, n: usize) -> Result<Vec<u8>> {
        let mut b = vec![0u8; n];
        read_at(&self.f, &mut b, off)?;
        Ok(b)
    }
}

#[cfg(unix)]
fn read_at(f: &File, b: &mut [u8], off: u64) -> Result<()> {
    use std::os::unix::fs::FileExt;
    Ok(f.read_exact_at(b, off)?)
}

#[cfg(windows)]
fn read_at(f: &File, mut b: &mut [u8], mut off: u64) -> Result<()> {
    use std::os::windows::fs::FileExt;
    while !b.is_empty() {
        let n = f.seek_read(b, off)?;
        ensure!(n > 0, "unexpected end of file");
        b = &mut b[n..];
        off += n as u64;
    }
    Ok(())
}
