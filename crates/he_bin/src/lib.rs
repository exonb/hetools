//! A binary cache file of named sections (`.hbc`), for results that cost time to compute and are read back many times (the label-free
//! counts of an algorithm, its tested units per contrast, the tests of every FDR permutation).
//!
//! File: a 16-byte header, the data of the sections, a table of contents (TOC) and a 24-byte footer pointing to it. A section has a
//! name, a fingerprint (of its inputs and parameters), a schema version (of its codec) and one or more parts. New sections are
//! appended after the data and a new TOC and footer are written; nothing written is moved, so a reader of the old TOC still reads valid
//! bytes. A section put again under the same name replaces the old one in the TOC; the space it held is reclaimed by `compact` (done
//! by `put` when more than half of the file is dead). A file whose footer is not valid (a crash while appending) is started anew: it
//! is a cache.
//!
//! The same file serves as a store of data that cannot be recomputed cheaply ([`Store::open_store`]): there a section is appended
//! after the last TOC and footer instead of over them, so the file always ends in, or holds before its torn end, a valid footer; a
//! file opened with a bad end is cut back to the last valid footer, and one without any is an error, never started anew. Readers
//! of a store ([`Store::open_read`]) take no lock, so any number of processes read it while none writes; [`Store::read_parts`]
//! reads chosen parts of a section (some samples of a large table).
//!
//! The bytes of a part are written and read by explicit codecs ([`Enc`] / [`Dec`]): little-endian fixed-width columns (`u8`, `u32`,
//! `u64`, `i64`, `f32`, `f64`) each 8-byte aligned, and packed string columns (`he_hash::StrCol`: one buffer plus offsets). An
//! algorithm writes its structure as a few such columns (`x__bin` / `bin__x`), so loading is a few memory copies, and the parts of a
//! section (e.g. one per chromosome) are decoded in parallel.
use anyhow::{anyhow, bail, Context, Result};
use he_hash::StrCol;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const HEAD: &[u8; 8] = b"HEBIN\0\0\x01";
const FOOT: &[u8; 8] = b"HEBINTOC";
const HEAD_LEN: u64 = 16;
const FOOT_LEN: u64 = 24;

// ------------------------------------------------------------------------------------------------
// codecs

/// Writes the columns of one part.
#[derive(Default)]
pub struct Enc {
    b: Vec<u8>,
}

macro_rules! put_col {
    ($name:ident, $t:ty) => {
        /// a column (length, then the values little-endian, 8-byte aligned)
        pub fn $name(&mut self, v: &[$t]) -> &mut Self {
            self.u64(v.len() as u64);
            self.b.reserve(v.len() * std::mem::size_of::<$t>());
            for x in v {
                self.b.extend_from_slice(&x.to_le_bytes());
            }
            self.pad();
            self
        }
    };
}

impl Enc {
    pub fn new() -> Enc {
        Enc::default()
    }
    pub fn with_capacity(n: usize) -> Enc {
        Enc { b: Vec::with_capacity(n) }
    }
    fn pad(&mut self) {
        while self.b.len() % 8 != 0 {
            self.b.push(0);
        }
    }
    /// one value
    pub fn u64(&mut self, v: u64) -> &mut Self {
        self.b.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn f64(&mut self, v: f64) -> &mut Self {
        self.u64(v.to_bits())
    }
    put_col!(u8s, u8);
    put_col!(i16s, i16);
    put_col!(u32s, u32);
    put_col!(u64s, u64);
    put_col!(i64s, i64);
    put_col!(f32s, f32);
    put_col!(f64s, f64);
    /// a string
    pub fn str(&mut self, s: &str) -> &mut Self {
        self.u8s(s.as_bytes())
    }
    /// a packed string column
    pub fn strs(&mut self, c: &StrCol) -> &mut Self {
        let (buf, off) = c.parts();
        self.u8s(buf.as_bytes());
        self.u32s(off)
    }
    pub fn len(&self) -> usize {
        self.b.len()
    }
    pub fn is_empty(&self) -> bool {
        self.b.is_empty()
    }
    pub fn into_bytes(self) -> Vec<u8> {
        self.b
    }
}

/// Reads the columns of one part, in the order they were written.
pub struct Dec<'a> {
    b: &'a [u8],
    at: usize,
}

macro_rules! get_col {
    ($name:ident, $t:ty) => {
        /// a column written by the `Enc` method of the same name
        pub fn $name(&mut self) -> Result<Vec<$t>> {
            const W: usize = std::mem::size_of::<$t>();
            let n = self.u64()? as usize;
            let bytes = self.take(n.checked_mul(W).ok_or_else(|| anyhow!("he_bin: column too long"))?)?;
            let v = bytes.chunks_exact(W).map(|c| <$t>::from_le_bytes(c.try_into().unwrap())).collect();
            self.align();
            Ok(v)
        }
    };
}

impl<'a> Dec<'a> {
    pub fn new(b: &'a [u8]) -> Dec<'a> {
        Dec { b, at: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let e = self.at.checked_add(n).filter(|&e| e <= self.b.len()).ok_or_else(|| anyhow!("he_bin: part ends early"))?;
        let s = &self.b[self.at..e];
        self.at = e;
        Ok(s)
    }
    fn align(&mut self) {
        self.at = (self.at + 7) & !7;
    }
    pub fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    pub fn f64(&mut self) -> Result<f64> {
        Ok(f64::from_bits(self.u64()?))
    }
    get_col!(u8s, u8);
    get_col!(i16s, i16);
    get_col!(u32s, u32);
    get_col!(u64s, u64);
    get_col!(i64s, i64);
    get_col!(f32s, f32);
    get_col!(f64s, f64);
    pub fn str(&mut self) -> Result<String> {
        String::from_utf8(self.u8s()?).map_err(|_| anyhow!("he_bin: string is not UTF-8"))
    }
    pub fn strs(&mut self) -> Result<StrCol> {
        let buf = String::from_utf8(self.u8s()?).map_err(|_| anyhow!("he_bin: string column is not UTF-8"))?;
        let off = self.u32s()?;
        StrCol::from_parts(buf, off).ok_or_else(|| anyhow!("he_bin: bad string column"))
    }
    /// everything read
    pub fn done(&self) -> bool {
        self.at >= self.b.len()
    }
}

// ------------------------------------------------------------------------------------------------
// the file

#[derive(Clone, Debug)]
struct Entry {
    name: String,
    fp: u64,
    schema: u32,
    /// (offset, length) of every part
    parts: Vec<(u64, u64)>,
}

#[derive(Clone, Default)]
struct Toc {
    entries: Vec<Entry>,
    /// end of the data (where the next section goes)
    end: u64,
    /// bytes of the data held by live sections
    live: u64,
}

impl Toc {
    fn encode(&self) -> Vec<u8> {
        let mut e = Enc::new();
        e.u64(self.entries.len() as u64);
        for x in &self.entries {
            e.str(&x.name).u64(x.fp).u64(x.schema as u64);
            let (o, l): (Vec<u64>, Vec<u64>) = x.parts.iter().copied().unzip();
            e.u64s(&o).u64s(&l);
        }
        e.into_bytes()
    }
    fn decode(b: &[u8], end: u64) -> Result<Toc> {
        let mut d = Dec::new(b);
        let n = d.u64()? as usize;
        let mut entries = Vec::with_capacity(n);
        let mut live = 0;
        for _ in 0..n {
            let name = d.str()?;
            let fp = d.u64()?;
            let schema = d.u64()? as u32;
            let (o, l) = (d.u64s()?, d.u64s()?);
            if o.len() != l.len() || o.iter().zip(&l).any(|(&a, &b)| a < HEAD_LEN || a + b > end) {
                bail!("he_bin: TOC entry {name} out of the data");
            }
            live += l.iter().sum::<u64>();
            entries.push(Entry { name, fp, schema, parts: o.into_iter().zip(l).collect() });
        }
        Ok(Toc { entries, end, live })
    }
}

/// How a file is used: a cache (a bad file is started anew), a store (appends keep the last footer, a bad end is cut back to it), or
/// a store read by many processes (no lock, no writes).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Cache,
    Store,
    Read,
}

/// An open cache file. Reads run in parallel (each part through its own file handle); writes are serialised. One process at a time:
/// the store holds `.<file name>.lock` beside the file (`he_out::lock`); file operations are retried while another program (a virus
/// scanner, an indexer) holds the file for a moment.
pub struct Store {
    path: PathBuf,
    toc: Mutex<Toc>,
    mode: Mode,
    _guard: Option<he_out::lock::FileLock>,
}

fn io_ctx<T>(r: std::io::Result<T>, what: &str, path: &Path) -> Result<T> {
    r.map_err(|e| anyhow!("{what} {}: {e}{}", path.display(), he_out::lock::hint(&e)))
}

fn read_footer(f: &mut File) -> Result<Toc> {
    let len = f.metadata()?.len();
    if len < HEAD_LEN + FOOT_LEN {
        bail!("he_bin: too short");
    }
    let mut h = [0u8; 16];
    f.seek(SeekFrom::Start(0))?;
    f.read_exact(&mut h)?;
    if &h[..8] != HEAD {
        bail!("he_bin: not a cache file (or another version)");
    }
    let mut ft = [0u8; 24];
    f.seek(SeekFrom::Start(len - FOOT_LEN))?;
    f.read_exact(&mut ft)?;
    if &ft[16..] != FOOT {
        bail!("he_bin: no footer");
    }
    toc_at(f, &ft, len)
}

/// The TOC of the footer `ft` that ends the first `len` bytes
fn toc_at(f: &mut File, ft: &[u8], len: u64) -> Result<Toc> {
    let off = u64::from_le_bytes(ft[..8].try_into().unwrap());
    let n = u64::from_le_bytes(ft[8..16].try_into().unwrap());
    if off < HEAD_LEN || off.checked_add(n).and_then(|x| x.checked_add(FOOT_LEN)) != Some(len) {
        bail!("he_bin: bad footer");
    }
    let mut b = vec![0u8; n as usize];
    f.seek(SeekFrom::Start(off))?;
    f.read_exact(&mut b)?;
    Toc::decode(&b, off)
}

/// The last valid footer of a file whose end is torn (a crash while a store appended): its TOC and where it ends
fn recover(f: &mut File) -> Result<(Toc, u64)> {
    const CHUNK: u64 = 1 << 20;
    let len = f.metadata()?.len();
    let mut h = [0u8; 16];
    f.seek(SeekFrom::Start(0))?;
    f.read_exact(&mut h)?;
    if &h[..8] != HEAD {
        bail!("he_bin: not a store file (or another version)");
    }
    // chunks from the end, each overlapping the next by a footer so that none is cut in two
    let mut hi = len;
    while hi > HEAD_LEN + FOOT_LEN {
        let lo = hi.saturating_sub(CHUNK).max(HEAD_LEN);
        let mut b = vec![0u8; (hi - lo) as usize];
        f.seek(SeekFrom::Start(lo))?;
        f.read_exact(&mut b)?;
        for i in (0..b.len().saturating_sub(FOOT_LEN as usize - 1)).rev() {
            let ft = &b[i..i + FOOT_LEN as usize];
            if &ft[16..] == FOOT {
                let end = lo + i as u64 + FOOT_LEN;
                if let Ok(t) = toc_at(f, ft, end) {
                    return Ok((t, end));
                }
            }
        }
        if lo == HEAD_LEN {
            break;
        }
        hi = lo + FOOT_LEN - 1;
    }
    bail!("he_bin: no valid footer in the file")
}

impl Store {
    /// Open (or create) a cache file. A file that cannot be read as one is started anew. Err while another process uses the cache (the
    /// caller goes on without it) or the file stays locked.
    pub fn open(path: &Path) -> Result<Store> {
        use he_out::lock::{retry, FileLock, Got};
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).with_context(|| format!("create {}", d.display()))?;
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let guard = match FileLock::try_new(&path.with_file_name(format!(".{name}.lock")))? {
            Got::Locked(g) => Some(g),
            Got::Busy => bail!("in use by another run"),
            Got::Unsupported => None,
        };
        let toc = match retry(|| File::open(path)) {
            Ok(mut f) => match read_footer(&mut f) {
                Ok(t) => Some(t),
                Err(e) => {
                    eprintln!("  [cache] {}: {e:#}; started anew", path.display());
                    None
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            // anything else (still locked, no access): not started anew, that would lose the cache
            Err(e) => return io_ctx(Err(e), "open", path),
        };
        let toc = match toc {
            Some(t) => t,
            None => {
                let t = Toc { entries: Vec::new(), end: HEAD_LEN, live: 0 };
                let mut f = io_ctx(retry(|| File::create(path)), "create", path)?;
                let mut h = [0u8; 16];
                h[..8].copy_from_slice(HEAD);
                f.write_all(&h)?;
                write_toc(&mut f, &t)?;
                t
            }
        };
        Ok(Store { path: path.to_path_buf(), toc: Mutex::new(toc), mode: Mode::Cache, _guard: guard })
    }

    /// Open (or create) a store: data that is not a cache. Its lock as `open`; a file with a torn end is cut back to its last valid
    /// footer (the sections of the interrupted write are lost, the others kept), one without any valid footer is an error.
    pub fn open_store(path: &Path) -> Result<Store> {
        use he_out::lock::{retry, FileLock, Got};
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).with_context(|| format!("create {}", d.display()))?;
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let guard = match FileLock::try_new(&path.with_file_name(format!(".{name}.lock")))? {
            Got::Locked(g) => Some(g),
            Got::Busy => bail!("{}: in use by another run", path.display()),
            Got::Unsupported => None,
        };
        let toc = match retry(|| OpenOptions::new().read(true).write(true).open(path)) {
            Ok(mut f) => match read_footer(&mut f) {
                Ok(t) => t,
                Err(e) => {
                    let (t, end) = recover(&mut f).with_context(|| format!("{}: {e:#}", path.display()))?;
                    eprintln!("  [store] {}: {e:#}; cut back to the last valid footer ({end} bytes)", path.display());
                    f.set_len(end)?;
                    t
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let t = Toc { entries: Vec::new(), end: HEAD_LEN, live: 0 };
                let mut f = io_ctx(retry(|| File::create(path)), "create", path)?;
                let mut h = [0u8; 16];
                h[..8].copy_from_slice(HEAD);
                f.write_all(&h)?;
                write_toc(&mut f, &t)?;
                t
            }
            Err(e) => return io_ctx(Err(e), "open", path),
        };
        Ok(Store { path: path.to_path_buf(), toc: Mutex::new(toc), mode: Mode::Store, _guard: guard })
    }

    /// Open a store to read it: no lock (any number of readers while no one writes), never created or changed; a torn end is read
    /// up to its last valid footer.
    pub fn open_read(path: &Path) -> Result<Store> {
        let mut f = io_ctx(he_out::lock::retry(|| File::open(path)), "open", path)?;
        let toc = match read_footer(&mut f) {
            Ok(t) => t,
            Err(e) => recover(&mut f).with_context(|| format!("{}: {e:#}", path.display()))?.0,
        };
        Ok(Store { path: path.to_path_buf(), toc: Mutex::new(toc), mode: Mode::Read, _guard: None })
    }

    /// Fingerprint, schema and number of parts of section `name`
    pub fn info(&self, name: &str) -> Option<(u64, u32, usize)> {
        self.lock().entries.iter().find(|e| e.name == name).map(|e| (e.fp, e.schema, e.parts.len()))
    }

    /// Parts `idx` of section `name` (in that order, decoded in parallel): an error when the section is missing, has another schema or
    /// a part does not decode (a store's data is not recomputed)
    pub fn read_parts<T: Send>(&self, name: &str, schema: u32, idx: &[usize], dec: &(dyn Fn(usize, &mut Dec) -> Result<T> + Sync)) -> Result<Vec<T>> {
        let parts = {
            let t = self.lock();
            let e = t.entries.iter().find(|e| e.name == name).ok_or_else(|| anyhow!("{}: no section {name}", self.path.display()))?;
            if e.schema != schema {
                bail!("{}: section {name} has schema {}, this program reads {schema}", self.path.display(), e.schema);
            }
            idx.iter().map(|&i| e.parts.get(i).copied().map(|p| (i, p)).ok_or_else(|| anyhow!("{}: section {name} has {} parts, not {}", self.path.display(), e.parts.len(), i + 1))).collect::<Result<Vec<_>>>()?
        };
        he_par::map(&parts, |&(i, (o, l))| {
            let mut f = he_out::lock::retry(|| File::open(&self.path))?;
            f.seek(SeekFrom::Start(o))?;
            let mut b = vec![0u8; l as usize];
            f.read_exact(&mut b)?;
            dec(i, &mut Dec::new(&b)).with_context(|| format!("{}: section {name} part {i}", self.path.display()))
        })
        .into_iter()
        .collect()
    }

    fn writable(&self) -> Result<()> {
        if self.mode == Mode::Read {
            bail!("{}: opened to read", self.path.display());
        }
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Toc> {
        self.toc.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// names of the sections, in the order they were written
    pub fn names(&self) -> Vec<String> {
        self.lock().entries.iter().map(|e| e.name.clone()).collect()
    }

    /// The fingerprint of section `name`, if there is one.
    pub fn fp(&self, name: &str) -> Option<u64> {
        self.lock().entries.iter().find(|e| e.name == name).map(|e| e.fp)
    }

    /// Is there a section `name` with this fingerprint and schema?
    pub fn has(&self, name: &str, fp: u64, schema: u32) -> bool {
        self.lock().entries.iter().any(|e| e.name == name && e.fp == fp && e.schema == schema)
    }

    /// The parts of section `name` decoded by `dec` (in parallel, in part order), when it exists with this fingerprint and schema.
    /// A part that fails to decode makes the section unusable (None; it is recomputed and put again).
    pub fn get<T: Send>(&self, name: &str, fp: u64, schema: u32, dec: &(dyn Fn(&mut Dec) -> Result<T> + Sync)) -> Option<Vec<T>> {
        let parts = self.lock().entries.iter().find(|e| e.name == name && e.fp == fp && e.schema == schema)?.parts.clone();
        let r: Result<Vec<T>> = he_par::map(&parts, |&(o, l)| {
                let mut f = he_out::lock::retry(|| File::open(&self.path))?;
                f.seek(SeekFrom::Start(o))?;
                let mut b = vec![0u8; l as usize];
                f.read_exact(&mut b)?;
                dec(&mut Dec::new(&b))
            })
            .into_iter()
            .collect();
        match r {
            Ok(v) => Some(v),
            Err(e) => {
                eprintln!("  [cache] {} {}: {e:#}; recomputed", self.path.display(), name);
                None
            }
        }
    }

    /// One-part section: `get` and its only part.
    pub fn get1<T: Send>(&self, name: &str, fp: u64, schema: u32, dec: &(dyn Fn(&mut Dec) -> Result<T> + Sync)) -> Option<T> {
        self.get(name, fp, schema, dec).and_then(|v| v.into_iter().next())
    }

    /// Append section `name` (replacing a section of that name); `parts` = the encoded parts.
    pub fn put(&self, name: &str, fp: u64, schema: u32, parts: Vec<Enc>) -> Result<()> {
        self.writable()?;
        let mut t = self.lock();
        let mut f = io_ctx(he_out::lock::retry(|| OpenOptions::new().read(true).write(true).open(&self.path)), "open", &self.path)?;
        // a store keeps its last TOC and footer behind the new data (they stay valid until the new ones are written)
        let start = if self.mode == Mode::Store { f.metadata()?.len() } else { t.end };
        f.seek(SeekFrom::Start(start))?;
        let mut at = start;
        let mut spans = Vec::with_capacity(parts.len());
        let mut w = std::io::BufWriter::with_capacity(1 << 20, &mut f);
        for p in parts {
            let b = p.into_bytes();
            w.write_all(&b)?;
            spans.push((at, b.len() as u64));
            at += b.len() as u64;
        }
        w.flush()?;
        drop(w);
        if let Some(k) = t.entries.iter().position(|e| e.name == name) {
            let old = t.entries.remove(k);
            t.live -= old.parts.iter().map(|p| p.1).sum::<u64>();
        }
        t.live += spans.iter().map(|p| p.1).sum::<u64>();
        t.entries.push(Entry { name: name.to_string(), fp, schema, parts: spans });
        t.end = at;
        write_toc(&mut f, &t)?;
        let dead = t.end - HEAD_LEN - t.live;
        if dead > (1 << 20) && dead > t.live {
            drop(f);
            // the section is stored; a compaction that cannot replace the file (locked) is tried again at a later put
            if let Err(e) = compact_locked(&self.path, &mut t) {
                eprintln!("  [cache] {}: not compacted: {e:#}", self.path.display());
            }
        }
        Ok(())
    }

    /// One-part section.
    pub fn put1(&self, name: &str, fp: u64, schema: u32, part: Enc) -> Result<()> {
        self.put(name, fp, schema, vec![part])
    }

    /// Drop the sections whose name starts with `prefix` (their space is reclaimed by the next compaction).
    pub fn remove_prefix(&self, prefix: &str) -> Result<usize> {
        self.writable()?;
        let mut t = self.lock();
        let before = t.entries.len();
        let mut freed = 0;
        t.entries.retain(|e| {
            let keep = !e.name.starts_with(prefix);
            if !keep {
                freed += e.parts.iter().map(|p| p.1).sum::<u64>();
            }
            keep
        });
        t.live -= freed;
        let n = before - t.entries.len();
        if n > 0 {
            let mut f = OpenOptions::new().read(true).write(true).open(&self.path)?;
            if self.mode == Mode::Store {
                // the new TOC behind the old one, which stays valid until it is written
                t.end = f.metadata()?.len();
            }
            write_toc(&mut f, &t)?;
        }
        Ok(n)
    }

    /// Rewrite the file with the live sections only.
    pub fn compact(&self) -> Result<()> {
        self.writable()?;
        let mut t = self.lock();
        compact_locked(&self.path, &mut t)
    }
}

/// TOC + footer at `t.end`; the file is cut after them.
fn write_toc(f: &mut File, t: &Toc) -> Result<()> {
    let b = t.encode();
    f.seek(SeekFrom::Start(t.end))?;
    f.write_all(&b)?;
    f.write_all(&t.end.to_le_bytes())?;
    f.write_all(&(b.len() as u64).to_le_bytes())?;
    f.write_all(FOOT)?;
    f.set_len(t.end + b.len() as u64 + FOOT_LEN)?;
    f.flush()?;
    Ok(())
}

/// Copy the live sections into a new file and put it in place; `t` changes only when the new file is in place.
fn compact_locked(path: &Path, cur: &mut Toc) -> Result<()> {
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let mut next = cur.clone();
    let t = &mut next;
    let copied = (|| -> Result<()> {
        let mut src = io_ctx(he_out::lock::retry(|| File::open(path)), "open", path)?;
        let mut dst = io_ctx(he_out::lock::retry(|| File::create(&tmp)), "create", &tmp)?;
        let mut h = [0u8; 16];
        h[..8].copy_from_slice(HEAD);
        dst.write_all(&h)?;
        let mut at = HEAD_LEN;
        let mut buf = Vec::new();
        for e in &mut t.entries {
            for p in &mut e.parts {
                buf.resize(p.1 as usize, 0);
                src.seek(SeekFrom::Start(p.0))?;
                src.read_exact(&mut buf)?;
                dst.write_all(&buf)?;
                *p = (at, p.1);
                at += p.1;
            }
        }
        t.end = at;
        t.live = at - HEAD_LEN;
        write_toc(&mut dst, t)?;
        Ok(())
    })();
    // a file that stays locked keeps its old contents (still valid) and `cur` its TOC; the copy is dropped
    if let Err(e) = copied {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = he_out::lock::retry(|| std::fs::rename(&tmp, path)) {
        let _ = std::fs::remove_file(&tmp);
        return io_ctx(Err(e), "replace", path);
    }
    *cur = next;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sections_append_replace_and_survive_reopen() {
        let dir = std::env::temp_dir().join(format!("he_bin_test_{}", std::process::id()));
        let path = dir.join("x.hbc");
        let _ = std::fs::remove_file(&path);
        let s = Store::open(&path).unwrap();
        assert!(Store::open(&path).is_err(), "one process (store) at a time");
        let enc = |k: u32| {
            let mut e = Enc::new();
            e.u32s(&[k, k + 1]).f64s(&[0.5]).strs(&["a", "bc"].into_iter().collect());
            e
        };
        let dec = |d: &mut Dec| -> Result<(Vec<u32>, Vec<f64>, StrCol)> { Ok((d.u32s()?, d.f64s()?, d.strs()?)) };
        s.put("a", 1, 1, vec![enc(1), enc(5)]).unwrap();
        s.put1("b", 2, 1, enc(9)).unwrap();
        assert_eq!(s.get("a", 1, 1, &dec).unwrap().iter().map(|x| x.0[0]).collect::<Vec<_>>(), vec![1, 5]);
        assert!(s.get("a", 2, 1, &dec).is_none() && s.get("a", 1, 2, &dec).is_none());
        s.put1("a", 3, 1, enc(7)).unwrap();
        drop(s);
        let s = Store::open(&path).unwrap();
        assert_eq!(s.names(), vec!["b".to_string(), "a".to_string()]);
        assert_eq!(s.get1("a", 3, 1, &dec).unwrap().0, vec![7, 8]);
        s.compact().unwrap();
        let x = s.get1("b", 2, 1, &dec).unwrap();
        assert_eq!((x.0, x.1, x.2.get(1).to_string()), (vec![9, 10], vec![0.5], "bc".to_string()));
        assert_eq!(s.remove_prefix("a").unwrap(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn store_survives_a_torn_append_and_reads_chosen_parts() {
        let dir = std::env::temp_dir().join(format!("he_bin_store_{}", std::process::id()));
        let path = dir.join("s.hbc");
        let _ = std::fs::remove_file(&path);
        let enc = |k: u32| {
            let mut e = Enc::new();
            e.u32s(&[k; 3]);
            e
        };
        {
            let s = Store::open_store(&path).unwrap();
            s.put("a", 0, 1, (0..4).map(enc).collect()).unwrap();
            s.put1("b", 0, 1, enc(9)).unwrap();
            let r = Store::open_read(&path).unwrap();
            assert_eq!(r.read_parts("a", 1, &[3, 1], &|i, d| Ok((i, d.u32s()?[0]))).unwrap(), vec![(3, 3), (1, 1)]);
            assert!(r.read_parts("a", 2, &[0], &|_, d| d.u32s()).is_err() && r.put1("c", 0, 1, enc(1)).is_err());
        }
        // a write cut off after part of its data (and a torn footer-like tail)
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(&[7u8; 5000]).unwrap();
        f.write_all(FOOT).unwrap();
        drop(f);
        assert_eq!(Store::open_read(&path).unwrap().names(), vec!["a".to_string(), "b".to_string()]);
        let s = Store::open_store(&path).unwrap();
        assert_eq!(s.info("a"), Some((0, 1, 4)));
        s.put1("c", 0, 1, enc(5)).unwrap();
        drop(s);
        let r = Store::open_read(&path).unwrap();
        assert_eq!(r.read_parts("c", 1, &[0], &|_, d| d.u32s()).unwrap(), vec![vec![5; 3]]);
        assert_eq!(r.read_parts("b", 1, &[0], &|_, d| d.u32s()).unwrap(), vec![vec![9; 3]]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
