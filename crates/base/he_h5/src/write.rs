//! A small HDF5 writer: the classic "earliest" format every HDF5 library opens (superblock 0, version-1 object headers,
//! groups as symbol tables). 1-D datasets, contiguous when small, else chunked with shuffle + gzip, the chunks compressed in
//! parallel. Datasets go to the file as they are put, the groups at [`H5Out::finish`]; until then the file has a temporary name.
use crate::{pad8, SIG, UNDEF};
use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

/// raw bytes up to which a dataset is contiguous
const SMALL: usize = 64 << 10;
/// raw bytes of a chunk
const CHUNK: usize = 256 << 10;
/// entries of a symbol table node, children of a group / chunk B-tree node (2K; the last is the library's fixed default)
const SNOD: usize = 8;
const GROUP_KIDS: usize = 32;
const CHUNK_KIDS: usize = 64;

/// The values of a 1-D dataset.
#[derive(Clone, Copy, Debug)]
pub enum Col<'a> {
    I32(&'a [i32]),
    I64(&'a [i64]),
    U32(&'a [u32]),
    U64(&'a [u64]),
    F32(&'a [f32]),
    F64(&'a [f64]),
    /// stored as fixed-length strings as wide as the longest, padded with zeros
    Str(&'a [String]),
}

/// An element type on disk (little-endian).
#[derive(Clone, Copy)]
pub(crate) enum Type {
    Int { size: usize, signed: bool },
    Float { size: usize },
    Str { size: usize, utf8: bool },
}

enum Node {
    Data(u64),
    Group(BTreeMap<String, Node>),
}

/// An HDF5 file being written. Dropped before `finish`, it leaves nothing behind.
pub struct H5Out {
    path: PathBuf,
    tmp: PathBuf,
    f: Option<BufWriter<File>>,
    at: u64,
    root: BTreeMap<String, Node>,
    attrs: Vec<(String, String)>,
}

impl H5Out {
    pub fn create(path: impl AsRef<Path>) -> Result<H5Out> {
        let path = path.as_ref().to_path_buf();
        let mut tmp = path.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let f = File::create(&tmp).with_context(|| format!("create {}", tmp.display()))?;
        let mut o = H5Out { path, tmp, f: Some(BufWriter::with_capacity(1 << 20, f)), at: 0, root: BTreeMap::new(), attrs: Vec::new() };
        o.append(&[0u8; 96])?; // the superblock, filled in by `finish`
        Ok(o)
    }

    /// Write a dataset; the groups of its path are made as needed.
    pub fn put(&mut self, path: &str, col: Col) -> Result<()> {
        macro_rules! num {
            ($v:expr, $t:expr) => {
                self.put_with(path, $t, $v.len(), |r, o| $v[r].iter().for_each(|x| o.extend_from_slice(&x.to_le_bytes())))
            };
        }
        match col {
            Col::I32(v) => num!(v, Type::Int { size: 4, signed: true }),
            Col::I64(v) => num!(v, Type::Int { size: 8, signed: true }),
            Col::U32(v) => num!(v, Type::Int { size: 4, signed: false }),
            Col::U64(v) => num!(v, Type::Int { size: 8, signed: false }),
            Col::F32(v) => num!(v, Type::Float { size: 4 }),
            Col::F64(v) => num!(v, Type::Float { size: 8 }),
            Col::Str(v) => {
                let size = v.iter().map(|s| s.len()).max().unwrap_or(0).max(1);
                let utf8 = !v.iter().all(|s| s.is_ascii());
                self.put_with(path, Type::Str { size, utf8 }, v.len(), |r, o| {
                    for s in &v[r] {
                        let end = o.len() + size;
                        o.extend_from_slice(s.as_bytes());
                        o.resize(end, 0);
                    }
                })
            }
        }
    }

    /// `put` without the whole column in memory: `fill` appends the little-endian bytes of a range of the `n` elements.
    pub(crate) fn put_with(&mut self, path: &str, t: Type, n: usize, fill: impl Fn(Range<usize>, &mut Vec<u8>) + Sync) -> Result<()> {
        let es = t.size();
        let mut msgs = Vec::new();
        msg(&mut msgs, 0x01, 0, &space(Some(n)));
        msg(&mut msgs, 0x03, 1, &t.message());
        // the default fill value; space allocated late (contiguous) or per chunk
        let chunked = n * es > SMALL;
        msg(&mut msgs, 0x05, 1, &[2, if chunked { 3 } else { 2 }, 2, 1, 0, 0, 0, 0]);
        if chunked {
            let cn = (CHUNK / es).clamp(1, n);
            let kids = self.chunks(n, cn, es, fill)?;
            let end = chunk_key(0, kids.len() * cn);
            let tree = self.btree(1, CHUNK_KIDS, kids, &end)?;
            // shuffle, then deflate, both optional filters without a name
            let (es4, cn4) = ((es as u32).to_le_bytes(), (cn as u32).to_le_bytes());
            let shuffle = [&[2, 0, 0, 0, 1, 0, 1, 0][..], &es4, &[0; 4]].concat();
            let deflate = [1, 0, 0, 0, 1, 0, 1, 0, 6, 0, 0, 0, 0, 0, 0, 0];
            msg(&mut msgs, 0x0B, 1, &[&[1, 2, 0, 0, 0, 0, 0, 0][..], &shuffle, &deflate].concat());
            msg(&mut msgs, 0x08, 0, &[&[3, 2, 2][..], &tree.to_le_bytes(), &cn4, &es4].concat());
        } else {
            let mut raw = Vec::with_capacity(n * es);
            fill(0..n, &mut raw);
            let addr = if n == 0 { UNDEF } else { self.append(&raw)? };
            msg(&mut msgs, 0x08, 0, &[&[3, 1][..], &addr.to_le_bytes(), &(raw.len() as u64).to_le_bytes()].concat());
        }
        let head = self.header(&msgs)?;
        self.link(path, head)
    }

    /// A string attribute of the root group.
    pub fn attr(&mut self, name: &str, value: &str) {
        self.attrs.push((name.into(), value.into()));
    }

    /// Write the groups and the superblock and give the file its name.
    pub fn finish(mut self) -> Result<()> {
        let root = std::mem::take(&mut self.root);
        let mut msgs = Vec::new();
        for (name, value) in std::mem::take(&mut self.attrs) {
            let t = Type::Str { size: value.len().max(1), utf8: !value.is_ascii() };
            let mut b = vec![1, 0];
            for n in [name.len() + 1, 8, 8] {
                b.extend_from_slice(&(n as u16).to_le_bytes());
            }
            b.extend_from_slice(name.as_bytes());
            b.resize(8 + pad8(name.len() + 1), 0);
            b.extend_from_slice(&t.message());
            b.extend_from_slice(&space(None));
            b.extend_from_slice(value.as_bytes());
            b.resize(b.len() + t.size() - value.len(), 0);
            if b.len() > 65_000 {
                bail!("{}: attribute {name} is too long", self.path.display());
            }
            msg(&mut msgs, 0x0C, 0, &b);
        }
        let (head, tree, heap) = self.group(&root, msgs)?;
        let mut sb = SIG.to_vec();
        sb.extend_from_slice(&[0, 0, 0, 0, 0, 8, 8, 0]);
        sb.extend_from_slice(&(SNOD as u16 / 2).to_le_bytes());
        sb.extend_from_slice(&(GROUP_KIDS as u16 / 2).to_le_bytes());
        sb.extend_from_slice(&[0; 4]);
        // base, free space, end of file, driver; the root's entry: name, header, cached symbol table (kind 1)
        for v in [0, UNDEF, self.at, UNDEF, 0, head, 1, tree, heap] {
            sb.extend_from_slice(&v.to_le_bytes());
        }
        let f = self.f.as_mut().expect("open until finish");
        f.seek(SeekFrom::Start(0))?;
        f.write_all(&sb)?;
        f.flush().with_context(|| format!("write {}", self.tmp.display()))?;
        self.f = None;
        std::fs::rename(&self.tmp, &self.path).with_context(|| format!("rename {} to {}", self.tmp.display(), self.path.display())).inspect_err(|_| {
            let _ = std::fs::remove_file(&self.tmp);
        })
    }

    /// Append at the next multiple of 8; the address.
    fn append(&mut self, b: &[u8]) -> Result<u64> {
        let f = self.f.as_mut().expect("open until finish");
        let at = self.at.next_multiple_of(8);
        f.write_all(&[0u8; 8][..(at - self.at) as usize]).and_then(|_| f.write_all(b)).with_context(|| format!("write {}", self.tmp.display()))?;
        self.at = at + b.len() as u64;
        Ok(at)
    }

    /// Compress and write the chunks of `cn` elements: (B-tree key, address) of each.
    fn chunks(&mut self, n: usize, cn: usize, es: usize, fill: impl Fn(Range<usize>, &mut Vec<u8>) + Sync) -> Result<Vec<(Vec<u8>, u64)>> {
        let (nc, batch) = (n.div_ceil(cn), 4 * he_par::width());
        let mut out = Vec::with_capacity(nc);
        for s in (0..nc).step_by(batch) {
            let packed = he_par::map_range(batch.min(nc - s), |i| {
                let from = (s + i) * cn;
                let mut raw = Vec::with_capacity(cn * es);
                fill(from..(from + cn).min(n), &mut raw);
                raw.resize(cn * es, 0);
                let mut sh = vec![0u8; raw.len()];
                for (b, plane) in sh.chunks_exact_mut(cn).enumerate() {
                    plane.iter_mut().zip(raw[b..].iter().step_by(es)).for_each(|(o, &x)| *o = x);
                }
                he_zip::zlib(&sh)
            });
            for (i, z) in packed.iter().enumerate() {
                out.push((chunk_key(z.len(), (s + i) * cn), self.append(z)?));
            }
        }
        Ok(out)
    }

    /// A version-1 B-tree over (left key, child address), `cap` children to a node; `end` is the last right key.
    fn btree(&mut self, kind: u8, cap: usize, mut kids: Vec<(Vec<u8>, u64)>, end: &[u8]) -> Result<u64> {
        let size = 24 + cap * (end.len() + 8) + end.len();
        for level in 0u8.. {
            // the nodes of a level lie next to each other
            let first = self.at.next_multiple_of(8);
            let addr = |i: usize| first + (i * size) as u64;
            let n = kids.len().div_ceil(cap).max(1);
            let mut b = Vec::with_capacity(n * size);
            let mut up = Vec::with_capacity(n);
            for i in 0..n {
                let part = &kids[i * cap..((i + 1) * cap).min(kids.len())];
                b.extend_from_slice(b"TREE");
                b.extend_from_slice(&[kind, level]);
                b.extend_from_slice(&(part.len() as u16).to_le_bytes());
                b.extend_from_slice(&if i > 0 { addr(i - 1) } else { UNDEF }.to_le_bytes());
                b.extend_from_slice(&if i + 1 < n { addr(i + 1) } else { UNDEF }.to_le_bytes());
                for (key, child) in part {
                    b.extend_from_slice(key);
                    b.extend_from_slice(&child.to_le_bytes());
                }
                b.extend_from_slice(kids.get((i + 1) * cap).map_or(end, |k| &k.0));
                b.resize((i + 1) * size, 0);
                up.push((part.first().map_or(end.to_vec(), |k| k.0.clone()), addr(i)));
            }
            self.append(&b)?;
            if n == 1 {
                return Ok(first);
            }
            kids = up;
        }
        unreachable!("a level has fewer nodes than the one below")
    }

    /// A version-1 object header.
    fn header(&mut self, msgs: &[(u16, Vec<u8>)]) -> Result<u64> {
        let body: usize = msgs.iter().map(|m| m.1.len()).sum();
        let mut b = vec![1, 0];
        b.extend_from_slice(&(msgs.len() as u16).to_le_bytes());
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&(body as u32).to_le_bytes());
        b.extend_from_slice(&[0; 4]);
        msgs.iter().for_each(|m| b.extend_from_slice(&m.1));
        self.append(&b)
    }

    /// Write a group after its children: the addresses of its header, B-tree and local heap.
    fn group(&mut self, kids: &BTreeMap<String, Node>, mut msgs: Vec<(u16, Vec<u8>)>) -> Result<(u64, u64, u64)> {
        // the names, in byte order as the format wants them; offset 0 is the empty name, the lower bound of the B-tree
        let mut names = vec![0u8; 8];
        let mut entries = Vec::with_capacity(kids.len());
        for (name, node) in kids {
            let head = match node {
                Node::Data(a) => *a,
                Node::Group(g) => self.group(g, Vec::new())?.0,
            };
            entries.push((names.len() as u64, head));
            names.extend_from_slice(name.as_bytes());
            names.resize(pad8(names.len() + 1), 0);
        }
        let mut heap = b"HEAP\0\0\0\0".to_vec();
        // no free block (1), the names right behind this header
        let at = self.at.next_multiple_of(8);
        for v in [names.len() as u64, 1, at + 32] {
            heap.extend_from_slice(&v.to_le_bytes());
        }
        heap.extend_from_slice(&names);
        self.append(&heap)?;
        let (mut nodes, mut bound) = (Vec::new(), 0u64);
        for part in entries.chunks(SNOD) {
            let mut b = b"SNOD\x01\0".to_vec();
            b.extend_from_slice(&(part.len() as u16).to_le_bytes());
            for (name, head) in part {
                b.extend_from_slice(&name.to_le_bytes());
                b.extend_from_slice(&head.to_le_bytes());
                b.extend_from_slice(&[0; 24]);
            }
            b.resize(8 + SNOD * 40, 0);
            nodes.push((bound.to_le_bytes().to_vec(), self.append(&b)?));
            bound = part[part.len() - 1].0;
        }
        let tree = self.btree(0, GROUP_KIDS, nodes, &bound.to_le_bytes())?;
        msg(&mut msgs, 0x11, 0, &[tree.to_le_bytes(), at.to_le_bytes()].concat());
        Ok((self.header(&msgs)?, tree, at))
    }

    fn link(&mut self, path: &str, head: u64) -> Result<()> {
        let (dir, name) = path.trim_start_matches('/').rsplit_once('/').unwrap_or(("", path.trim_start_matches('/')));
        let mut g = &mut self.root;
        for part in dir.split('/').filter(|p| !p.is_empty()) {
            match g.entry(part.into()).or_insert_with(|| Node::Group(BTreeMap::new())) {
                Node::Group(k) => g = k,
                Node::Data(_) => bail!("{}: {path}: {part} is a dataset", self.path.display()),
            }
        }
        if name.is_empty() || g.contains_key(name) {
            bail!("{}: {path:?} is empty or already there", self.path.display());
        }
        g.insert(name.into(), Node::Data(head));
        Ok(())
    }
}

impl Drop for H5Out {
    fn drop(&mut self) {
        if self.f.take().is_some() {
            let _ = std::fs::remove_file(&self.tmp);
        }
    }
}

/// Add an object header message (padded to a multiple of 8).
fn msg(out: &mut Vec<(u16, Vec<u8>)>, kind: u16, flags: u8, data: &[u8]) {
    let mut b = kind.to_le_bytes().to_vec();
    b.extend_from_slice(&(pad8(data.len()) as u16).to_le_bytes());
    b.extend_from_slice(&[flags, 0, 0, 0]);
    b.extend_from_slice(data);
    b.resize(pad8(b.len()), 0);
    out.push((kind, b));
}

/// A dataspace: `n` elements, or a scalar.
fn space(n: Option<usize>) -> Vec<u8> {
    let mut b = vec![1, n.is_some() as u8, 0, 0, 0, 0, 0, 0];
    n.iter().for_each(|&n| b.extend_from_slice(&(n as u64).to_le_bytes()));
    b
}

/// Key of a chunk: stored bytes, filters skipped (none), offset of the first element (and within it).
fn chunk_key(stored: usize, from: usize) -> Vec<u8> {
    [stored as u64, from as u64, 0].iter().flat_map(|v| v.to_le_bytes()).collect()
}

impl Type {
    fn size(self) -> usize {
        match self {
            Type::Int { size, .. } | Type::Float { size } | Type::Str { size, .. } => size,
        }
    }
    fn message(self) -> Vec<u8> {
        let bits = self.size() as u8 * 8;
        let (head, props) = match self {
            Type::Int { signed, .. } => ([0x10, (signed as u8) << 3, 0, 0], vec![0, 0, bits, 0]),
            // exponent at / bits, mantissa at / bits, exponent bias
            Type::Float { size: 4 } => ([0x11, 0x20, 31, 0], vec![0, 0, bits, 0, 23, 8, 0, 23, 127, 0, 0, 0]),
            Type::Float { .. } => ([0x11, 0x20, 63, 0], vec![0, 0, bits, 0, 52, 11, 0, 52, 0xff, 3, 0, 0]),
            Type::Str { utf8, .. } => ([0x13, 1 | (utf8 as u8) << 4, 0, 0], vec![]),
        };
        [&head[..], &(self.size() as u32).to_le_bytes(), &props].concat()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{tenx, H5};

    #[test]
    fn round_trips() {
        let p = std::env::temp_dir().join(format!("he_h5_{}.h5", std::process::id()));
        // 80 chunks (a two-level chunk B-tree) and 300 names in a group (a two-level group B-tree)
        let big: Vec<i32> = (0..80 * 65_536 - 5).map(|i| i % 1009 - 3).collect();
        let text: Vec<String> = (0..20_000).map(|i| format!("α{i}")).collect();
        let mut o = H5Out::create(&p).unwrap();
        o.put("big", Col::I32(&big)).unwrap();
        o.put("a/text", Col::Str(&text)).unwrap();
        o.put("a/none", Col::F32(&[])).unwrap();
        o.put("a/f", Col::F64(&[0.5, -2.0])).unwrap();
        for i in 0..300 {
            o.put(&format!("many/c{i}"), Col::U64(&[i])).unwrap();
        }
        assert!(o.put("big", Col::I32(&[1])).is_err() && o.put("big/x", Col::I32(&[1])).is_err());
        o.attr("filetype", "matrix");
        o.finish().unwrap();
        let h = H5::open(&p).unwrap();
        assert!(h.read("big").unwrap().ints().unwrap().iter().zip(&big).all(|(&a, &b)| a == b as i64));
        assert_eq!(h.read("a/text").unwrap().strs().unwrap(), text);
        assert!(h.read("a/none").unwrap().is_empty());
        assert_eq!(h.read("a/f").unwrap().floats().unwrap(), [0.5, -2.0]);
        assert_eq!((h.list("many").unwrap().len(), h.read("many/c299").unwrap().ints().unwrap()), (300, vec![299]));
        assert_eq!(h.attr("", "filetype").unwrap().unwrap().strs().unwrap(), ["matrix"]);
        drop(h);

        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let m = tenx::Matrix {
            barcodes: s(&["AA-1", "CC-1", "GG-1"]),
            feature_id: s(&["g1", "g2"]),
            feature_name: s(&["A", "B"]),
            feature_type: vec!["Gene Expression".into(); 2],
            indptr: vec![0, 2, 2, 3],
            indices: vec![0, 1, 1],
            data: vec![3.0, 1.0, 7.0],
        };
        tenx::write(&p, &m, "mm39").unwrap();
        let b = tenx::read(&p).unwrap();
        assert_eq!((b.barcodes, b.feature_id, b.feature_name, b.indptr, b.indices, b.data), (m.barcodes, m.feature_id, m.feature_name, m.indptr, m.indices, m.data));
        std::fs::remove_file(&p).unwrap();
    }
}
