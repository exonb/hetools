//! A small HDF5 reader and writer, no C library: what the files of single-cell and spatial tools use (the 10x feature-barcode
//! matrix `.h5` of Cell Ranger / Space Ranger, AnnData's `.h5ad`, h5py's default formats).
//!
//! Read: superblock versions 0–3; object headers of version 1 and 2 with continuation blocks; groups as symbol tables (B-tree
//! v1 + local heap), as compact link messages or in dense storage; attributes; 1-D (and n-D, read flat) datasets, compact,
//! contiguous or chunked (B-tree v1 chunk index); filters deflate (gzip), shuffle and fletcher32; integers of 1–8 bytes (either
//! byte order, signed or not) and enumerations of them (booleans), IEEE floats of 4 / 8 bytes, strings of fixed and variable
//! length. Anything else (the chunk indexes of `libver="latest"`, compound types, other filters) is a clear error, not a wrong
//! value.
//!
//! - [`tenx`]: the 10x matrix (barcodes, features, sparse counts by barcode), read and write
//! - [`h5ad`]: the raw counts of an AnnData file
//! - [`write`]: 1-D datasets in groups
use anyhow::{anyhow, bail, Context, Result};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

mod dense;
pub mod h5ad;
pub mod tenx;
pub mod write;

pub use write::{Col, H5Out};

const SIG: &[u8; 8] = b"\x89HDF\r\n\x1a\n";
const UNDEF: u64 = u64::MAX;

/// An open HDF5 file.
pub struct H5 {
    path: PathBuf,
    f: Mutex<File>,
    so: usize,
    sl: usize,
    base: u64,
    root: u64,
}

/// The values of a dataset.
#[derive(Clone, Debug)]
pub enum Data {
    Int(Vec<i64>),
    Float(Vec<f64>),
    Str(Vec<String>),
}

impl Data {
    pub fn len(&self) -> usize {
        match self {
            Data::Int(v) => v.len(),
            Data::Float(v) => v.len(),
            Data::Str(v) => v.len(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// integers (floats with an integral value are accepted)
    pub fn ints(self) -> Result<Vec<i64>> {
        match self {
            Data::Int(v) => Ok(v),
            Data::Float(v) => v.into_iter().map(|x| if x.fract() == 0.0 { Ok(x as i64) } else { Err(anyhow!("he_h5: {x} is not an integer")) }).collect(),
            Data::Str(_) => bail!("he_h5: strings where numbers were expected"),
        }
    }
    pub fn floats(self) -> Result<Vec<f64>> {
        match self {
            Data::Int(v) => Ok(v.into_iter().map(|x| x as f64).collect()),
            Data::Float(v) => Ok(v),
            Data::Str(_) => bail!("he_h5: strings where numbers were expected"),
        }
    }
    pub fn strs(self) -> Result<Vec<String>> {
        match self {
            Data::Str(v) => Ok(v),
            _ => bail!("he_h5: numbers where strings were expected"),
        }
    }
}

#[derive(Clone, Debug)]
enum Dtype {
    Int { size: usize, signed: bool, big: bool },
    Float { size: usize, big: bool },
    Str { size: usize },
    /// variable-length string: length, global heap collection, index
    VarStr { size: usize },
}

impl Dtype {
    fn size(&self) -> usize {
        match *self {
            Dtype::Int { size, .. } | Dtype::Float { size, .. } | Dtype::Str { size } | Dtype::VarStr { size } => size,
        }
    }
}

#[derive(Clone, Debug)]
enum Layout {
    Compact(Vec<u8>),
    Contiguous { addr: u64, size: u64 },
    /// B-tree address, chunk dims (without the element-size dim)
    Chunked { btree: u64, dims: Vec<u64> },
}

#[derive(Clone, Debug)]
struct Filter {
    id: u16,
    vals: Vec<u32>,
}

/// A stored chunk.
struct Chunk {
    addr: u64,
    size: usize,
    /// filters skipped
    mask: u32,
    off: Vec<u64>,
}

/// One message of an object header.
struct Msg {
    kind: u16,
    data: Vec<u8>,
}

/// Little-endian reader over a byte slice.
struct Cur<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Cur<'a> {
    fn new(b: &'a [u8]) -> Self {
        Cur { b, at: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let e = self.at.checked_add(n).filter(|&e| e <= self.b.len()).ok_or_else(|| anyhow!("he_h5: structure ends early"))?;
        let s = &self.b[self.at..e];
        self.at = e;
        Ok(s)
    }
    fn skip(&mut self, n: usize) -> Result<()> {
        self.take(n).map(|_| ())
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn uint(&mut self, n: usize) -> Result<u64> {
        let s = self.take(n)?;
        let mut v = 0u64;
        for (i, &x) in s.iter().enumerate().take(8) {
            v |= (x as u64) << (8 * i);
        }
        if n == 8 && s.iter().all(|&x| x == 0xff) {
            return Ok(UNDEF);
        }
        Ok(v)
    }
}

fn pad8(n: usize) -> usize {
    (n + 7) & !7
}

impl H5 {
    pub fn open(path: &Path) -> Result<H5> {
        let mut f = File::open(path).with_context(|| format!("open {}", path.display()))?;
        let len = f.metadata()?.len();
        // the superblock is at 0, 512, 1024, 2048, ...
        let mut at = 0u64;
        let mut head = [0u8; 8];
        loop {
            if at + 8 > len {
                bail!("{}: not an HDF5 file", path.display());
            }
            f.seek(SeekFrom::Start(at))?;
            f.read_exact(&mut head)?;
            if &head == SIG {
                break;
            }
            at = if at == 0 { 512 } else { at * 2 };
        }
        let mut sb = vec![0u8; 256.min((len - at) as usize)];
        f.seek(SeekFrom::Start(at))?;
        f.read_exact(&mut sb)?;
        let ver = sb[8];
        if ver > 3 {
            bail!("{}: HDF5 superblock version {ver} is not supported (0–3 are)", path.display());
        }
        let (so, sl) = if ver > 1 { (sb[9] as usize, sb[10] as usize) } else { (sb[13] as usize, sb[14] as usize) };
        if !(so == 4 || so == 8) || !(sl == 4 || sl == 8) {
            bail!("{}: sizes of offsets {so} / lengths {sl} not supported", path.display());
        }
        let mut c = Cur::new(&sb);
        if ver > 1 {
            c.skip(12)?;
            let base = c.uint(so)?;
            c.skip(2 * so)?; // extension, end of file
            let root = c.uint(so)?;
            return Ok(H5 { path: path.to_path_buf(), f: Mutex::new(f), so, sl, base, root });
        }
        c.skip(24 + if ver == 1 { 4 } else { 0 })?;
        let base = c.uint(so)?;
        let _free = c.uint(so)?;
        let _eof = c.uint(so)?;
        let _driver = c.uint(so)?;
        // root group symbol table entry: link name offset, object header address, ...
        let _name = c.uint(so)?;
        let root = c.uint(so)?;
        Ok(H5 { path: path.to_path_buf(), f: Mutex::new(f), so, sl, base, root })
    }

    fn read_at(&self, addr: u64, n: usize) -> Result<Vec<u8>> {
        if addr == UNDEF {
            bail!("{}: undefined address", self.path.display());
        }
        let mut f = self.f.lock().unwrap();
        f.seek(SeekFrom::Start(self.base + addr))?;
        let mut b = vec![0u8; n];
        f.read_exact(&mut b).with_context(|| format!("{}: read {n} bytes at {addr}", self.path.display()))?;
        Ok(b)
    }

    /// The messages of the object header at `addr` (continuations followed).
    fn messages(&self, addr: u64) -> Result<Vec<Msg>> {
        let h = self.read_at(addr, 16)?;
        if &h[..4] == b"OHDR" {
            return self.messages2(addr);
        }
        if h[0] != 1 {
            bail!("{}: object header version {} at {addr}", self.path.display(), h[0]);
        }
        let n = u16::from_le_bytes([h[2], h[3]]) as usize;
        let size = u32::from_le_bytes([h[8], h[9], h[10], h[11]]) as usize;
        let mut blocks = vec![(addr + 16, size)];
        let mut out = Vec::new();
        while let Some((a, s)) = blocks.pop() {
            let b = self.read_at(a, s)?;
            let mut c = Cur::new(&b);
            while c.at + 8 <= b.len() && out.len() < n {
                let kind = c.uint(2)? as u16;
                let sz = c.uint(2)? as usize;
                let flags = c.u8()?;
                c.skip(3)?;
                let data = c.take(sz)?.to_vec();
                self.not_shared(kind, flags)?;
                if kind == 0x10 {
                    let mut d = Cur::new(&data);
                    let ca = d.uint(self.so)?;
                    let cl = d.uint(self.sl)? as usize;
                    blocks.push((ca, cl));
                }
                out.push(Msg { kind, data });
            }
        }
        Ok(out)
    }

    /// `messages` of a version-2 object header.
    fn messages2(&self, addr: u64) -> Result<Vec<Msg>> {
        let h = self.read_at(addr, 6)?;
        if h[4] != 2 {
            bail!("{}: object header version {} at {addr}", self.path.display(), h[4]);
        }
        let flags = h[5];
        // times, attribute storage limits, size of the first block
        let pre = 6 + if flags & 0x20 != 0 { 16 } else { 0 } + if flags & 0x10 != 0 { 4 } else { 0 };
        let width = 1usize << (flags & 3);
        let size = Cur::new(&self.read_at(addr + pre, width)?).uint(width)? as usize;
        let mut blocks = vec![(addr + pre + width as u64, size)];
        let order = if flags & 4 != 0 { 2 } else { 0 };
        let mut out = Vec::new();
        while let Some((a, s)) = blocks.pop() {
            let b = self.read_at(a, s)?;
            let mut c = Cur::new(&b);
            while c.at + 4 + order <= b.len() {
                let kind = c.u8()? as u16;
                let sz = c.uint(2)? as usize;
                let mflags = c.u8()?;
                c.skip(order)?;
                let data = c.take(sz)?.to_vec();
                self.not_shared(kind, mflags)?;
                if kind == 0x10 {
                    // a block between its signature and its checksum
                    let mut d = Cur::new(&data);
                    let ca = d.uint(self.so)?;
                    let cl = d.uint(self.sl)? as usize;
                    if self.read_at(ca, 4)? != b"OCHK" || cl < 8 {
                        bail!("{}: no object header block at {ca}", self.path.display());
                    }
                    blocks.push((ca + 4, cl - 8));
                }
                out.push(Msg { kind, data });
            }
        }
        Ok(out)
    }

    fn not_shared(&self, kind: u16, flags: u8) -> Result<()> {
        if flags & 2 != 0 && [0x01, 0x03, 0x08, 0x0B, 0x0C].contains(&kind) {
            bail!("{}: shared object header messages (committed datatypes) are not supported", self.path.display());
        }
        Ok(())
    }

    /// The children of a group: (name, object header address).
    fn group_entries(&self, addr: u64) -> Result<Vec<(String, u64)>> {
        let msgs = self.messages(addr)?;
        let mut out = Vec::new();
        for m in &msgs {
            match m.kind {
                0x11 => {
                    let mut c = Cur::new(&m.data);
                    let btree = c.uint(self.so)?;
                    let heap = c.uint(self.so)?;
                    let heap_data = self.local_heap(heap)?;
                    self.group_btree(btree, &heap_data, &mut out)?;
                }
                0x06 => out.push(self.link(&m.data)?),
                0x02 => {
                    // link info: dense storage when the fractal heap address is defined
                    let mut c = Cur::new(&m.data);
                    c.skip(1)?;
                    let flags = c.u8()?;
                    if flags & 1 != 0 {
                        c.skip(8)?;
                    }
                    let heap = c.uint(self.so)?;
                    if heap != UNDEF {
                        for l in self.dense(heap, c.uint(self.so)?, 4)? {
                            out.push(self.link(&l)?);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(out)
    }

    fn local_heap(&self, addr: u64) -> Result<Vec<u8>> {
        let h = self.read_at(addr, 8 + 2 * self.sl + self.so)?;
        if &h[..4] != b"HEAP" {
            bail!("{}: no local heap at {addr}", self.path.display());
        }
        let mut c = Cur::new(&h);
        c.skip(8)?;
        let size = c.uint(self.sl)? as usize;
        let _free = c.uint(self.sl)?;
        let data = c.uint(self.so)?;
        self.read_at(data, size)
    }

    fn group_btree(&self, addr: u64, heap: &[u8], out: &mut Vec<(String, u64)>) -> Result<()> {
        let head = 8 + 2 * self.so;
        let h = self.read_at(addr, head)?;
        if &h[..4] != b"TREE" || h[4] != 0 {
            bail!("{}: no group B-tree node at {addr}", self.path.display());
        }
        let level = h[5];
        let n = u16::from_le_bytes([h[6], h[7]]) as usize;
        let b = self.read_at(addr + head as u64, n * (self.sl + self.so) + self.sl)?;
        let mut c = Cur::new(&b);
        for _ in 0..n {
            c.skip(self.sl)?;
            let child = c.uint(self.so)?;
            if level > 0 {
                self.group_btree(child, heap, out)?;
            } else {
                self.symbol_node(child, heap, out)?;
            }
        }
        Ok(())
    }

    fn symbol_node(&self, addr: u64, heap: &[u8], out: &mut Vec<(String, u64)>) -> Result<()> {
        let h = self.read_at(addr, 8)?;
        if &h[..4] != b"SNOD" {
            bail!("{}: no symbol table node at {addr}", self.path.display());
        }
        let n = u16::from_le_bytes([h[6], h[7]]) as usize;
        let es = 2 * self.so + 24;
        let b = self.read_at(addr + 8, n * es)?;
        let mut c = Cur::new(&b);
        for _ in 0..n {
            let name_off = c.uint(self.so)? as usize;
            let obj = c.uint(self.so)?;
            c.skip(24)?;
            let end = heap[name_off..].iter().position(|&x| x == 0).map(|p| name_off + p).unwrap_or(heap.len());
            out.push((String::from_utf8_lossy(&heap[name_off..end]).into_owned(), obj));
        }
        Ok(())
    }

    /// A link message: (name, object address) of a hard link.
    fn link(&self, d: &[u8]) -> Result<(String, u64)> {
        let mut c = Cur::new(d);
        c.skip(1)?;
        let flags = c.u8()?;
        let kind = if flags & 0x8 != 0 { c.u8()? } else { 0 };
        if flags & 0x4 != 0 {
            c.skip(8)?;
        }
        if flags & 0x10 != 0 {
            c.skip(1)?;
        }
        let nl = c.uint(1 << (flags & 3))? as usize;
        let name = String::from_utf8_lossy(c.take(nl)?).into_owned();
        if kind != 0 {
            bail!("{}: link {name} is not a hard link", self.path.display());
        }
        Ok((name, c.uint(self.so)?))
    }

    /// The object header address of a path (`matrix/features/id`), if it is there; the root is "" or "/".
    fn find(&self, path: &str) -> Result<Option<u64>> {
        let mut addr = self.root;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            match self.group_entries(addr)?.into_iter().find(|(n, _)| n == part) {
                Some((_, a)) => addr = a,
                None => return Ok(None),
            }
        }
        Ok(Some(addr))
    }

    fn resolve(&self, path: &str) -> Result<u64> {
        self.find(path)?.ok_or_else(|| anyhow!("{}: no {path}", self.path.display()))
    }

    /// Whether a path exists (an error if the file cannot be read that far).
    pub fn has(&self, path: &str) -> Result<bool> {
        Ok(self.find(path)?.is_some())
    }

    /// Whether a path exists.
    pub fn exists(&self, path: &str) -> bool {
        self.has(path).unwrap_or(false)
    }

    /// An attribute of a group or dataset.
    pub fn attr(&self, path: &str, name: &str) -> Result<Option<Data>> {
        for m in self.messages(self.resolve(path)?)? {
            let found = match m.kind {
                0x0C => self.attribute(&m.data, name)?,
                0x15 => {
                    // attribute info: dense storage when the fractal heap address is defined
                    let mut c = Cur::new(&m.data);
                    c.skip(1)?;
                    if c.u8()? & 1 != 0 {
                        c.skip(2)?;
                    }
                    let heap = c.uint(self.so)?;
                    let all = if heap == UNDEF { vec![] } else { self.dense(heap, c.uint(self.so)?, 0)? };
                    all.iter().find_map(|a| self.attribute(a, name).transpose()).transpose()?
                }
                _ => None,
            };
            if found.is_some() {
                return Ok(found);
            }
        }
        Ok(None)
    }

    /// The value of an attribute message if it has this name.
    fn attribute(&self, d: &[u8], want: &str) -> Result<Option<Data>> {
        let mut c = Cur::new(d);
        let ver = c.u8()?;
        let shared = c.u8()? != 0 && ver > 1;
        let (nl, tl, sl) = (c.uint(2)? as usize, c.uint(2)? as usize, c.uint(2)? as usize);
        match ver {
            1 | 2 => {}
            3 => c.skip(1)?,
            v => bail!("{}: attribute version {v}", self.path.display()),
        }
        let pad = |n| if ver == 1 { pad8(n) } else { n };
        let name = c.take(pad(nl))?;
        if name.split(|&b| b == 0).next() != Some(want.as_bytes()) {
            return Ok(None);
        }
        if shared {
            bail!("{}: attribute {want}: committed datatypes are not supported", self.path.display());
        }
        let t = datatype(c.take(pad(tl))?).with_context(|| format!("{}: attribute {want}", self.path.display()))?;
        let n: u64 = self.dataspace(c.take(pad(sl))?)?.iter().product();
        self.values(c.take(n as usize * t.size())?, &t).map(Some)
    }

    /// The names under a group.
    pub fn list(&self, group: &str) -> Result<Vec<String>> {
        Ok(self.group_entries(self.resolve(group)?)?.into_iter().map(|(n, _)| n).collect())
    }

    /// Read a dataset (all elements, flat in row-major order).
    pub fn read(&self, path: &str) -> Result<Data> {
        let msgs = self.messages(self.resolve(path)?)?;
        let (mut dims, mut dtype, mut layout, mut filters) = (None, None, None, Vec::new());
        for m in &msgs {
            match m.kind {
                0x01 => dims = Some(self.dataspace(&m.data)?),
                0x03 => dtype = Some(datatype(&m.data).with_context(|| format!("{}: {path}", self.path.display()))?),
                0x08 => layout = Some(self.layout(&m.data)?),
                0x0B => filters = filter_pipeline(&m.data)?,
                _ => {}
            }
        }
        let dims = dims.ok_or_else(|| anyhow!("{}: {path} is not a dataset", self.path.display()))?;
        let dtype = dtype.ok_or_else(|| anyhow!("{}: {path}: no datatype", self.path.display()))?;
        let layout = layout.ok_or_else(|| anyhow!("{}: {path}: no layout", self.path.display()))?;
        let n: u64 = dims.iter().product();
        let es = dtype.size();
        let raw = match layout {
            Layout::Compact(b) => b,
            Layout::Contiguous { addr, size } => {
                if addr == UNDEF {
                    vec![0u8; n as usize * es]
                } else {
                    self.read_at(addr, size.min(n * es as u64) as usize)?
                }
            }
            Layout::Chunked { btree, dims: cd } => {
                let mut out = vec![0u8; n as usize * es];
                if btree != UNDEF {
                    self.read_chunks(btree, &dims, &cd, es, &filters, &mut out).with_context(|| format!("{}: {path}", self.path.display()))?;
                }
                out
            }
        };
        if raw.len() < n as usize * es {
            bail!("{}: {path}: {} bytes for {n} elements of {es}", self.path.display(), raw.len());
        }
        self.values(&raw[..n as usize * es], &dtype)
    }

    fn values(&self, raw: &[u8], t: &Dtype) -> Result<Data> {
        let Dtype::VarStr { size } = *t else { return Ok(decode(raw, t)) };
        // each collection of the global heap is read once
        let mut heaps: HashMap<u64, HashMap<u64, Vec<u8>>> = HashMap::new();
        let mut out = Vec::with_capacity(raw.len() / size);
        for e in raw.chunks_exact(size) {
            let mut c = Cur::new(e);
            let (len, addr, i) = (c.uint(4)? as usize, c.uint(self.so)?, c.uint(4)?);
            if len == 0 {
                out.push(String::new());
                continue;
            }
            if !heaps.contains_key(&addr) {
                heaps.insert(addr, self.global_heap(addr)?);
            }
            let s = heaps[&addr].get(&i).and_then(|s| s.get(..len)).ok_or_else(|| anyhow!("{}: no string {i} in the heap at {addr}", self.path.display()))?;
            out.push(String::from_utf8_lossy(s).trim_end_matches('\0').to_string());
        }
        Ok(Data::Str(out))
    }

    /// The objects of a global heap collection by index.
    fn global_heap(&self, addr: u64) -> Result<HashMap<u64, Vec<u8>>> {
        let h = self.read_at(addr, 8 + self.sl)?;
        if &h[..4] != b"GCOL" {
            bail!("{}: no global heap at {addr}", self.path.display());
        }
        let size = Cur::new(&h[8..]).uint(self.sl)? as usize;
        let b = self.read_at(addr, size)?;
        let mut c = Cur::new(&b);
        c.skip(8 + self.sl)?;
        let mut out = HashMap::new();
        while c.at + 8 + self.sl <= b.len() {
            let i = c.uint(2)?;
            c.skip(6)?;
            let n = c.uint(self.sl)? as usize;
            if i == 0 {
                break; // the free space
            }
            out.insert(i, c.take(n)?.to_vec());
            c.at = pad8(c.at).min(b.len());
        }
        Ok(out)
    }

    fn dataspace(&self, d: &[u8]) -> Result<Vec<u64>> {
        let mut c = Cur::new(d);
        let ver = c.u8()?;
        let rank = c.u8()? as usize;
        let _flags = c.u8()?;
        match ver {
            1 => c.skip(5)?,
            2 => {
                if c.u8()? == 2 {
                    return Ok(vec![0]); // a null dataspace
                }
            }
            v => bail!("he_h5: dataspace version {v}"),
        }
        (0..rank).map(|_| c.uint(self.sl)).collect()
    }

    fn layout(&self, d: &[u8]) -> Result<Layout> {
        let mut c = Cur::new(d);
        let ver = c.u8()?;
        if ver == 3 {
            match c.u8()? {
                0 => {
                    let n = c.uint(2)? as usize;
                    Ok(Layout::Compact(c.take(n)?.to_vec()))
                }
                1 => Ok(Layout::Contiguous { addr: c.uint(self.so)?, size: c.uint(self.sl)? }),
                2 => {
                    let r = c.u8()? as usize;
                    let btree = c.uint(self.so)?;
                    let mut dims: Vec<u64> = (0..r).map(|_| c.uint(4)).collect::<Result<_>>()?;
                    dims.pop(); // the element size
                    Ok(Layout::Chunked { btree, dims })
                }
                k => bail!("he_h5: layout class {k}"),
            }
        } else if ver == 1 || ver == 2 {
            let r = c.u8()? as usize;
            let class = c.u8()?;
            c.skip(5)?;
            let addr = if class != 0 { c.uint(self.so)? } else { UNDEF };
            let mut dims: Vec<u64> = (0..r).map(|_| c.uint(4)).collect::<Result<_>>()?;
            match class {
                0 => {
                    let n = c.uint(4)? as usize;
                    Ok(Layout::Compact(c.take(n)?.to_vec()))
                }
                1 => Ok(Layout::Contiguous { addr, size: u64::MAX }),
                2 => {
                    dims.pop();
                    Ok(Layout::Chunked { btree: addr, dims })
                }
                k => bail!("he_h5: layout class {k}"),
            }
        } else {
            bail!("he_h5: data layout version {ver} is not supported (1–3 are)")
        }
    }

    /// Read the chunks of a chunk B-tree, undo their filters in parallel and place them into `out` (row-major dataset of `dims`).
    fn read_chunks(&self, btree: u64, dims: &[u64], cd: &[u64], es: usize, filters: &[Filter], out: &mut [u8]) -> Result<()> {
        let mut all = Vec::new();
        self.chunk_list(btree, dims.len(), &mut all)?;
        for part in all.chunks(4 * he_par::width()) {
            let raw = part.iter().map(|c| Ok((c, self.read_at(c.addr, c.size)?))).collect::<Result<Vec<_>>>()?;
            let plain = he_par::map_owned(raw, |(c, raw)| {
                let used = filters.iter().enumerate().rev().filter(|(i, _)| c.mask & (1 << i) == 0);
                used.map(|(_, f)| f).try_fold(raw, |raw, f| unfilter(f, raw, es))
            });
            for (c, raw) in part.iter().zip(plain) {
                place(&raw?, &c.off, dims, cd, es, out);
            }
        }
        Ok(())
    }

    /// The chunks under a chunk B-tree node, of a dataset of rank `r`.
    fn chunk_list(&self, addr: u64, r: usize, out: &mut Vec<Chunk>) -> Result<()> {
        let head = 8 + 2 * self.so;
        let h = self.read_at(addr, head)?;
        if &h[..4] != b"TREE" || h[4] != 1 {
            bail!("no chunk B-tree node at {addr}");
        }
        let level = h[5];
        let n = u16::from_le_bytes([h[6], h[7]]) as usize;
        let ks = 8 + 8 * (r + 1);
        let b = self.read_at(addr + head as u64, n * (ks + self.so) + ks)?;
        let mut c = Cur::new(&b);
        for _ in 0..n {
            let size = c.uint(4)? as usize;
            let mask = c.uint(4)? as u32;
            let mut off: Vec<u64> = (0..r + 1).map(|_| c.uint(8)).collect::<Result<_>>()?;
            off.pop(); // within the element
            let child = c.uint(self.so)?;
            if level > 0 {
                self.chunk_list(child, r, out)?;
            } else {
                out.push(Chunk { addr: child, size, mask, off });
            }
        }
        Ok(())
    }
}

/// Copy one chunk (row-major, chunk dims `cd`, starting at `off`) into the dataset, clipped at its edges.
fn place(chunk: &[u8], off: &[u64], dims: &[u64], cd: &[u64], es: usize, out: &mut [u8]) {
    let r = dims.len();
    if r == 0 {
        let n = out.len().min(chunk.len());
        out[..n].copy_from_slice(&chunk[..n]);
        return;
    }
    // iterate over the chunk's rows along the last dimension
    let last = r - 1;
    let run = (cd[last].min(dims[last].saturating_sub(off[last]))) as usize;
    let mut idx = vec![0u64; r];
    loop {
        // position of this row in the chunk and in the dataset
        let inside = (0..last).all(|d| off[d] + idx[d] < dims[d]);
        if inside && run > 0 {
            let mut src = 0u64;
            let mut dst = 0u64;
            for d in 0..r {
                src = src * cd[d] + idx[d];
                dst = dst * dims[d] + off[d] + idx[d];
            }
            let (s, t) = (src as usize * es, dst as usize * es);
            if s + run * es <= chunk.len() && t + run * es <= out.len() {
                out[t..t + run * es].copy_from_slice(&chunk[s..s + run * es]);
            }
        }
        // next row index over the leading dimensions
        let mut d = last;
        loop {
            if d == 0 {
                return;
            }
            d -= 1;
            idx[d] += 1;
            if idx[d] < cd[d] {
                break;
            }
            idx[d] = 0;
        }
    }
}

fn unfilter(f: &Filter, raw: Vec<u8>, es: usize) -> Result<Vec<u8>> {
    match f.id {
        1 => {
            he_zip::unzlib(&raw).context("inflate a chunk")
        }
        2 => {
            let size = f.vals.first().map(|&v| v as usize).unwrap_or(es);
            if size <= 1 {
                return Ok(raw);
            }
            let n = raw.len() / size;
            let mut out = raw.clone();
            for b in 0..size {
                for i in 0..n {
                    out[i * size + b] = raw[b * n + i];
                }
            }
            Ok(out)
        }
        3 => Ok(raw[..raw.len().saturating_sub(4)].to_vec()),
        id => bail!("he_h5: filter {id} is not supported (deflate, shuffle, fletcher32 are)"),
    }
}

fn datatype(d: &[u8]) -> Result<Dtype> {
    let class = d[0] & 0x0f;
    let bits = d[1];
    let size = u32::from_le_bytes([d[4], d[5], d[6], d[7]]) as usize;
    match class {
        0 => {
            if ![1, 2, 4, 8].contains(&size) {
                bail!("integer of {size} bytes");
            }
            Ok(Dtype::Int { size, signed: bits & 0x08 != 0, big: bits & 0x01 != 0 })
        }
        1 => {
            if size != 4 && size != 8 {
                bail!("float of {size} bytes");
            }
            Ok(Dtype::Float { size, big: bits & 0x01 != 0 })
        }
        3 => Ok(Dtype::Str { size }),
        // an enumeration (h5py's booleans): its base type
        8 if d.len() >= 16 => datatype(&d[8..]),
        9 if bits & 0x0f == 1 => Ok(Dtype::VarStr { size }),
        9 => bail!("variable-length data other than strings is not supported"),
        c => bail!("datatype class {c} is not supported"),
    }
}

fn filter_pipeline(d: &[u8]) -> Result<Vec<Filter>> {
    let mut c = Cur::new(d);
    let ver = c.u8()?;
    let n = c.u8()? as usize;
    if ver == 1 {
        c.skip(6)?;
    }
    let mut out = Vec::new();
    for _ in 0..n {
        let id = c.uint(2)? as u16;
        let nl = if ver == 1 || id >= 256 { c.uint(2)? as usize } else { 0 };
        let _flags = c.uint(2)?;
        let nv = c.uint(2)? as usize;
        if ver == 1 {
            c.skip(pad8(nl))?;
        } else {
            c.skip(nl)?;
        }
        let vals: Vec<u32> = (0..nv).map(|_| c.uint(4).map(|v| v as u32)).collect::<Result<_>>()?;
        if ver == 1 && nv % 2 == 1 {
            c.skip(4)?;
        }
        out.push(Filter { id, vals });
    }
    Ok(out)
}

fn decode(raw: &[u8], t: &Dtype) -> Data {
    match *t {
        Dtype::Int { size, signed, big } => Data::Int(
            raw.chunks_exact(size)
                .map(|b| {
                    let mut v = 0u64;
                    for i in 0..size {
                        let byte = if big { b[size - 1 - i] } else { b[i] };
                        v |= (byte as u64) << (8 * i);
                    }
                    if signed && size < 8 && v >> (8 * size - 1) & 1 == 1 {
                        (v | !0u64 << (8 * size)) as i64
                    } else {
                        v as i64
                    }
                })
                .collect(),
        ),
        Dtype::Float { size, big } => Data::Float(
            raw.chunks_exact(size)
                .map(|b| {
                    let mut a = [0u8; 8];
                    a[..size].copy_from_slice(b);
                    if big {
                        a[..size].reverse();
                    }
                    if size == 4 {
                        f32::from_le_bytes(a[..4].try_into().unwrap()) as f64
                    } else {
                        f64::from_le_bytes(a)
                    }
                })
                .collect(),
        ),
        Dtype::Str { size } => Data::Str(
            raw.chunks_exact(size.max(1))
                .map(|b| {
                    let end = b.iter().position(|&x| x == 0).unwrap_or(b.len());
                    String::from_utf8_lossy(&b[..end]).trim_end().to_string()
                })
                .collect(),
        ),
        Dtype::VarStr { .. } => unreachable!("read from the global heap"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unshuffles_and_decodes_signed_ints() {
        // two int32: -2 and 7, shuffled by byte
        let v: Vec<u8> = [(-2i32).to_le_bytes(), 7i32.to_le_bytes()].concat();
        let mut sh = vec![0u8; 8];
        for b in 0..4 {
            for i in 0..2 {
                sh[b * 2 + i] = v[i * 4 + b];
            }
        }
        let back = unfilter(&Filter { id: 2, vals: vec![4] }, sh, 4).unwrap();
        let d = decode(&back, &Dtype::Int { size: 4, signed: true, big: false }).ints().unwrap();
        assert_eq!(d, vec![-2, 7]);
    }

    #[test]
    fn places_an_edge_chunk_clipped() {
        // dataset of 5, chunks of 4: the second chunk holds one element
        let mut out = vec![0u8; 5];
        place(&[1, 2, 3, 4], &[0], &[5], &[4], 1, &mut out);
        place(&[5, 9, 9, 9], &[4], &[5], &[4], 1, &mut out);
        assert_eq!(out, vec![1, 2, 3, 4, 5]);
    }
}
