//! Streaming writer: blobs go to `<path>.tmp` as they come, each at an offset that is a multiple of 8; `finish` writes the
//! manifest and the tail and renames the file into place. A writer dropped unfinished removes its temporary file.
use crate::manifest::{encode, Strings};
use crate::pod::{as_bytes, Pod};
use crate::read::{Col, Reader};
use crate::types::*;
use crate::{nlog10p_code, Error, Result, MAGIC, VERSION};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

/// values per chunk when values are converted before writing
const CHUNK: usize = 1 << 14;

/// A section: a computation unit a partial recompute replaces or copies as a whole.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Section {
    pub fingerprint: u64,
    /// `name=value` lines, for the log only
    pub inputs: String,
    pub kvs: Vec<(String, Value)>,
}

impl Section {
    /// Set (replace) a key-value.
    pub fn set(&mut self, key: &str, v: impl Into<Value>) {
        let v = v.into();
        match self.kvs.iter_mut().find(|(k, _)| k == key) {
            Some(x) => x.1 = v,
            None => self.kvs.push((key.into(), v)),
        }
    }
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.kvs.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Link {
    None,
    Dict(String),
    Child(Box<ColSpec>),
}

/// A written column's record; display settings may be changed until the writer finishes.
#[derive(Clone, Debug, PartialEq)]
pub struct ColSpec {
    pub name: String,
    pub ty: ColType,
    code: ColType,
    pub dp: Option<u8>,
    /// text of a missing value at export
    pub na: String,
    /// the cells' text format (a `he_rec::Fmt` tag), empty: none
    pub fmt: String,
    width: u32,
    len: u64,
    offset: u64,
    bytes: u64,
    pub scale: f64,
    pub zero: f64,
    pub missing: u64,
    link: Link,
}

impl ColSpec {
    fn new(name: &str, ty: ColType, len: usize) -> ColSpec {
        let code = if matches!(ty, ColType::Csr | ColType::Utf8) { ColType::U32 } else { ty };
        ColSpec {
            name: name.into(),
            ty,
            code,
            dp: None,
            na: String::new(),
            fmt: String::new(),
            width: 1,
            len: len as u64,
            offset: 0,
            bytes: 0,
            scale: 0.0,
            zero: 0.0,
            missing: ty.default_missing(),
            link: Link::None,
        }
    }
    pub fn dp(&mut self, dp: u32) -> &mut Self {
        self.dp = Some(dp.min(NO_DP as u32 - 1) as u8);
        self
    }
    pub fn na(&mut self, na: &str) -> &mut Self {
        self.na = na.to_string();
        self
    }
    /// The missing sentinel of an integer column (its bit pattern zero-extended).
    pub fn missing(&mut self, sentinel: u64) -> &mut Self {
        self.missing = sentinel;
        self
    }
    pub fn len(&self) -> u64 {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

#[derive(Debug)]
struct WTable {
    name: String,
    section: Option<String>,
    rows: u64,
    flags: u32,
    cols: Vec<ColSpec>,
}

#[derive(Debug)]
struct WBlob {
    name: String,
    section: Option<String>,
    codec: u8,
    offset: u64,
    bytes: u64,
}

#[derive(Debug)]
struct WBlock {
    ty: u16,
    parent: u32,
    kvs: Vec<(String, Value)>,
}

pub struct Writer {
    path: PathBuf,
    tmp: PathBuf,
    out: Option<BufWriter<File>>,
    pos: u64,
    kind: Kind,
    program: String,
    version: String,
    created: u64,
    meta: Vec<(String, Value)>,
    sections: Vec<(String, Section)>,
    sec_ix: HashMap<String, usize>,
    tables: Vec<WTable>,
    tab_ix: HashMap<String, usize>,
    bins: Vec<WBlob>,
    texts: Vec<WBlob>,
    blocks: Vec<WBlock>,
}

struct Count<'a, W: Write>(&'a mut W, u64);

impl<W: Write> Write for Count<'_, W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = self.0.write(b)?;
        self.1 += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// values converted chunk by chunk
fn conv<W: Write + ?Sized, T: Copy, U: Pod>(z: &mut W, v: &[T], f: impl Fn(T) -> U) -> io::Result<()> {
    let mut buf: Vec<U> = Vec::with_capacity(CHUNK.min(v.len()));
    for c in v.chunks(CHUNK) {
        buf.clear();
        buf.extend(c.iter().map(|&x| f(x)));
        z.write_all(as_bytes(&buf))?;
    }
    Ok(())
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn dict_code(k: usize) -> ColType {
    if k <= u8::MAX as usize {
        ColType::U8
    } else if k <= u16::MAX as usize {
        ColType::U16
    } else {
        ColType::U32
    }
}

impl Writer {
    /// Starts `<path>.tmp`.
    pub fn create(path: impl AsRef<Path>, kind: Kind, program: &str, version: &str) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let mut tmp = path.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        // readable too: the written part is mapped while the writer goes on (`reader`)
        let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&tmp).map_err(|e| Error::new(format!("create {}: {e}", tmp.display())))?;
        let mut out = BufWriter::with_capacity(1 << 20, f);
        out.write_all(MAGIC)?;
        out.write_all(&VERSION.to_le_bytes())?;
        Ok(Writer {
            path,
            tmp,
            out: Some(out),
            pos: 8,
            kind,
            program: program.into(),
            version: version.into(),
            created: unix_now(),
            meta: vec![],
            sections: vec![],
            sec_ix: HashMap::new(),
            tables: vec![],
            tab_ix: HashMap::new(),
            bins: vec![],
            texts: vec![],
            blocks: vec![],
        })
    }

    /// A key-value of the whole bundle (a report's title ...).
    pub fn meta(&mut self, key: &str, v: impl Into<Value>) {
        let v = v.into();
        match self.meta.iter_mut().find(|(k, _)| k == key) {
            Some(x) => x.1 = v,
            None => self.meta.push((key.into(), v)),
        }
    }

    /// The section `name`, created when new.
    pub fn section(&mut self, name: &str) -> &mut Section {
        let i = match self.sec_ix.get(name) {
            Some(&i) => i,
            None => {
                self.sections.push((name.into(), Section::default()));
                self.sec_ix.insert(name.into(), self.sections.len() - 1);
                self.sections.len() - 1
            }
        };
        &mut self.sections[i].1
    }

    pub fn has_section(&self, name: &str) -> bool {
        self.sec_ix.contains_key(name)
    }
    pub fn has_table(&self, name: &str) -> bool {
        self.tab_ix.contains_key(name)
    }
    pub fn has_bin(&self, name: &str) -> bool {
        self.bins.iter().any(|b| b.name == name)
    }
    pub fn has_text(&self, name: &str) -> bool {
        self.texts.iter().any(|b| b.name == name)
    }

    fn out(&mut self) -> Result<&mut BufWriter<File>> {
        self.out.as_mut().ok_or_else(|| Error::new("writer finished"))
    }

    /// One blob at the next multiple of 8 -> (offset, bytes).
    fn blob(&mut self, f: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> Result<(u64, u64)> {
        let pad = (8 - self.pos % 8) % 8;
        let out = self.out()?;
        out.write_all(&[0u8; 8][..pad as usize])?;
        let mut c = Count(out, 0);
        f(&mut c)?;
        let n = c.1;
        let at = self.pos + pad;
        self.pos = at + n;
        Ok((at, n))
    }

    fn add_table(&mut self, name: &str, section: Option<&str>, flags: u32) -> Result<usize> {
        if self.tab_ix.contains_key(name) {
            return Err(Error::new(format!("table {name} written twice")));
        }
        if let Some(s) = section {
            self.section(s);
        }
        self.tables.push(WTable { name: name.into(), section: section.map(Into::into), rows: 0, flags, cols: vec![] });
        self.tab_ix.insert(name.into(), self.tables.len() - 1);
        Ok(self.tables.len() - 1)
    }

    /// A new table; its columns are written one by one through the returned [`TableWriter`].
    pub fn table(&mut self, name: &str, section: Option<&str>) -> Result<TableWriter<'_>> {
        let t = self.add_table(name, section, 0)?;
        Ok(TableWriter { w: self, t })
    }

    /// A dictionary table: one utf8 column `value`, flagged [`TABLE_DICT`].
    pub fn dictionary<S: AsRef<str>>(&mut self, name: &str, section: Option<&str>, values: &[S]) -> Result<()> {
        let t = self.add_table(name, section, TABLE_DICT)?;
        TableWriter { w: self, t }.utf8("value", values)?;
        Ok(())
    }

    /// A reader of what is written so far: the file mapped up to here and the manifest of the tables, bins and texts finished (call it
    /// between tables). Its slices stay valid while the writer goes on and after it finishes: the OS holds one copy of the pages, so a
    /// value written here and read back through this view is no second copy of the data.
    pub fn reader(&mut self) -> Result<Reader> {
        self.out()?.flush()?;
        let m = self.manifest()?;
        let f = self.out.as_ref().ok_or_else(|| Error::new("writer finished"))?.get_ref();
        let map = he_block::map::Map::new(f).map_err(|e| Error::new(format!("map {}: {e}", self.tmp.display())))?;
        Reader::live(map, m, self.pos)
    }

    /// Rows of a table written so far.
    pub fn rows(&self, table: &str) -> Option<u64> {
        self.tab_ix.get(table).map(|&i| self.tables[i].rows)
    }

    pub fn bin(&mut self, name: &str, section: Option<&str>, codec: u8, b: &[u8]) -> Result<()> {
        if self.has_bin(name) {
            return Err(Error::new(format!("bin {name} written twice")));
        }
        if let Some(s) = section {
            self.section(s);
        }
        let (offset, bytes) = self.blob(|z| z.write_all(b))?;
        self.bins.push(WBlob { name: name.into(), section: section.map(Into::into), codec, offset, bytes });
        Ok(())
    }

    pub fn text(&mut self, name: &str, section: Option<&str>, s: &str) -> Result<()> {
        if self.has_text(name) {
            return Err(Error::new(format!("text {name} written twice")));
        }
        if let Some(sec) = section {
            self.section(sec);
        }
        let (offset, bytes) = self.blob(|z| z.write_all(s.as_bytes()))?;
        self.texts.push(WBlob { name: name.into(), section: section.map(Into::into), codec: 0, offset, bytes });
        Ok(())
    }

    /// A report block under `parent` (a handle this call returned); returns its handle. Indices are renumbered at finish so
    /// that the children of every block are contiguous.
    pub fn block(&mut self, ty: u16, parent: Option<u32>, kvs: Vec<(String, Value)>) -> Result<u32> {
        let parent = match parent {
            Some(p) if (p as usize) < self.blocks.len() => p,
            Some(p) => return Err(Error::new(format!("block parent {p} not written"))),
            None => NONE,
        };
        self.blocks.push(WBlock { ty, parent, kvs });
        Ok(self.blocks.len() as u32 - 1)
    }

    // -------------------------------------------------------------------------------------------- copies

    fn copy_col(&mut self, r: &Reader, c: Col<'_>) -> Result<ColSpec> {
        let rec = c.rec();
        let (offset, bytes) = {
            let b = r.raw(rec.offset, rec.bytes)?;
            self.blob(|z| z.write_all(b))?
        };
        let ty = c.ty();
        let link = match ty {
            ColType::Dict => {
                let d = r.manifest().str(r.manifest().tables[rec.link as usize].name).to_string();
                if !self.has_table(&d) {
                    self.copy_table(r, &d)?;
                }
                Link::Dict(d)
            }
            ColType::Csr => Link::Child(Box::new(self.copy_col(r, c.child()?)?)),
            _ => Link::None,
        };
        Ok(ColSpec {
            name: c.name().into(),
            ty,
            code: ColType::from_u8(rec.code).unwrap_or(ty),
            dp: (rec.dp != NO_DP).then_some(rec.dp),
            na: c.na().into(),
            fmt: c.fmt_tag().into(),
            width: rec.width,
            len: rec.len,
            offset,
            bytes,
            scale: rec.scale,
            zero: rec.zero,
            missing: rec.missing,
            link,
        })
    }

    /// A table of another bundle, its blobs copied without decoding (and a dictionary table it uses, when not here yet).
    pub fn copy_table(&mut self, r: &Reader, name: &str) -> Result<()> {
        let t = r.table(name)?;
        let ix = self.add_table(name, t.section(), t.flags())?;
        let mut cols = Vec::with_capacity(t.columns().len());
        for c in t.columns() {
            cols.push(self.copy_col(r, c)?);
        }
        let wt = &mut self.tables[ix];
        wt.rows = t.rows();
        wt.cols = cols;
        Ok(())
    }

    pub fn copy_bin(&mut self, r: &Reader, name: &str) -> Result<()> {
        let (codec, b) = r.bin(name)?;
        let sec = r.bin_section(name);
        self.bin(name, sec, codec, b)
    }

    pub fn copy_text(&mut self, r: &Reader, name: &str) -> Result<()> {
        let s = r.text(name)?;
        let sec = r.text_section(name);
        self.text(name, sec, s)
    }

    /// A section of another bundle: its record, and every table, bin and text that belongs to it (raw blob copy).
    pub fn copy_section(&mut self, r: &Reader, name: &str) -> Result<()> {
        let s = r.section(name).ok_or_else(|| Error::new(format!("no section {name}")))?;
        *self.section(name) = s.to_owned();
        for t in r.section_tables(name) {
            if self.has_table(t) && r.table(t)?.is_dict() {
                continue;
            }
            self.copy_table(r, t)?;
        }
        for b in r.section_bins(name) {
            self.copy_bin(r, b)?;
        }
        for t in r.section_texts(name) {
            self.copy_text(r, t)?;
        }
        Ok(())
    }

    // -------------------------------------------------------------------------------------------- finish

    fn emit(&self, cols: &mut Vec<ColRec>, specs: &[ColSpec], s: &mut Strings) -> Result<()> {
        let base = cols.len();
        for c in specs {
            cols.push(ColRec {
                name: s.add(&c.name),
                na: s.add(&c.na),
                ty: c.ty as u8,
                code: c.code as u8,
                dp: c.dp.unwrap_or(NO_DP),
                flags: 0,
                width: c.width,
                len: c.len,
                offset: c.offset,
                bytes: c.bytes,
                scale: c.scale,
                zero: c.zero,
                missing: c.missing,
                link: NONE,
                fmt: s.add(&c.fmt),
            });
        }
        for (i, c) in specs.iter().enumerate() {
            match &c.link {
                Link::None => {}
                Link::Dict(d) => {
                    let ix = *self.tab_ix.get(d).ok_or_else(|| Error::new(format!("column {}: no dictionary table {d}", c.name)))?;
                    cols[base + i].link = ix as u32;
                }
                Link::Child(ch) => {
                    cols[base + i].link = cols.len() as u32;
                    self.emit(cols, std::slice::from_ref(ch), s)?;
                }
            }
        }
        Ok(())
    }

    fn manifest(&self) -> Result<Manifest> {
        let mut s = Strings::default();
        let mut kvs = vec![];
        let mut kv = |s: &mut Strings, list: &[(String, Value)]| {
            let first = kvs.len() as u32;
            kvs.extend(list.iter().map(|(k, v)| s.kv(k, v)));
            (first, list.len() as u32)
        };
        let (hf, hc) = kv(&mut s, &self.meta);
        let header = Header { kind: self.kind as u8, program: s.add(&self.program), version: s.add(&self.version), created: self.created, kv_first: hf, kv_count: hc };
        let sections = self
            .sections
            .iter()
            .map(|(name, sec)| {
                let (kv_first, kv_count) = kv(&mut s, &sec.kvs);
                SectionRec { name: s.add(name), inputs: s.add(&sec.inputs), fingerprint: sec.fingerprint, kv_first, kv_count }
            })
            .collect();
        let sec = |x: &Option<String>| x.as_ref().map_or(NONE, |n| self.sec_ix[n] as u32);
        let mut columns = vec![];
        let mut tables = vec![];
        for t in &self.tables {
            let col_first = columns.len() as u32;
            self.emit(&mut columns, &t.cols, &mut s)?;
            tables.push(TableRec { name: s.add(&t.name), rows: t.rows, section: sec(&t.section), col_first, col_count: t.cols.len() as u32, flags: t.flags });
        }
        let blob = |s: &mut Strings, b: &WBlob| (s.add(&b.name), sec(&b.section), b.codec, b.offset, b.bytes);
        let bins = self
            .bins
            .iter()
            .map(|b| {
                let (name, section, codec, offset, bytes) = blob(&mut s, b);
                BinRec { name, section, codec, offset, bytes }
            })
            .collect();
        let texts = self
            .texts
            .iter()
            .map(|b| {
                let (name, section, _, offset, bytes) = blob(&mut s, b);
                TextRec { name, section, offset, bytes }
            })
            .collect();
        // blocks breadth first: the children of a block contiguous
        let n = self.blocks.len();
        let mut order: Vec<usize> = (0..n).filter(|&i| self.blocks[i].parent == NONE).collect();
        let mut i = 0;
        while i < order.len() {
            let p = order[i] as u32;
            order.extend((0..n).filter(|&j| self.blocks[j].parent == p));
            i += 1;
        }
        let mut new = vec![NONE; n];
        for (k, &o) in order.iter().enumerate() {
            new[o] = k as u32;
        }
        let blocks = order
            .iter()
            .map(|&o| {
                let b = &self.blocks[o];
                let kids: Vec<u32> = (0..n).filter(|&j| self.blocks[j].parent == o as u32).map(|j| new[j]).collect();
                let (kv_first, kv_count) = kv(&mut s, &b.kvs);
                BlockRec {
                    ty: b.ty,
                    parent: if b.parent == NONE { NONE } else { new[b.parent as usize] },
                    first_child: kids.first().copied().unwrap_or(0),
                    child_count: kids.len() as u32,
                    kv_first,
                    kv_count,
                }
            })
            .collect();
        Ok(Manifest { header, sections, tables, columns, bins, texts, blocks, kvs, strings: s.bytes })
    }

    /// Writes the manifest and the tail, then renames `<path>.tmp` to `path` (on Windows a mapped [`Reader`] of the old
    /// file must be dropped first).
    pub fn finish(mut self) -> Result<PathBuf> {
        let m = encode(&self.manifest()?);
        if m.len() > u32::MAX as usize {
            return Err(Error::new("manifest larger than 4 GB"));
        }
        let (at, len) = self.blob(|z| z.write_all(&m))?;
        let pad = (8 - self.pos % 8) % 8;
        let mut out = self.out.take().ok_or_else(|| Error::new("writer finished"))?;
        out.write_all(&[0u8; 8][..pad as usize])?;
        out.write_all(&at.to_le_bytes())?;
        out.write_all(&(len as u32).to_le_bytes())?;
        out.write_all(MAGIC)?;
        out.into_inner().map_err(|e| Error::from(e.into_error()))?.sync_data()?;
        std::fs::rename(&self.tmp, &self.path).map_err(|e| Error::new(format!("rename to {}: {e}", self.path.display())))?;
        Ok(std::mem::take(&mut self.path))
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // not finished: leave no half file behind
        if self.out.take().is_some() {
            let _ = std::fs::remove_file(&self.tmp);
        }
    }
}

// ------------------------------------------------------------------------------------------------ tables

/// Writes the columns of one table; each slice goes straight to the file.
pub struct TableWriter<'a> {
    w: &'a mut Writer,
    t: usize,
}

impl TableWriter<'_> {
    pub fn name(&self) -> &str {
        &self.w.tables[self.t].name
    }

    fn check(&self, name: &str, rows: u64) -> Result<()> {
        let t = &self.w.tables[self.t];
        if !t.cols.is_empty() && t.rows != rows {
            return Err(Error::new(format!("table {}: column {name} has {rows} rows, not {}", t.name, t.rows)));
        }
        if t.cols.iter().any(|c| c.name == name) {
            return Err(Error::new(format!("table {}: column {name} written twice", t.name)));
        }
        Ok(())
    }

    /// the column written last (its display settings may still change)
    pub fn last_col(&mut self) -> Option<&mut ColSpec> {
        self.w.tables[self.t].cols.last_mut()
    }

    fn push(&mut self, c: ColSpec) -> &mut ColSpec {
        let t = &mut self.w.tables[self.t];
        t.rows = c.len;
        t.cols.push(c);
        t.cols.last_mut().unwrap()
    }

    /// a column of `len` rows whose blob `f` writes
    fn put(&mut self, mut c: ColSpec, f: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> Result<&mut ColSpec> {
        self.check(&c.name, c.len)?;
        (c.offset, c.bytes) = self.w.blob(f)?;
        Ok(self.push(c))
    }

    /// child column (no table checks)
    fn child(&mut self, mut c: ColSpec, f: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> Result<ColSpec> {
        (c.offset, c.bytes) = self.w.blob(f)?;
        Ok(c)
    }

    pub fn col<T: Pod>(&mut self, name: &str, v: &[T]) -> Result<&mut ColSpec> {
        self.put(ColSpec::new(name, T::TY, v.len()), |z| z.write_all(as_bytes(v)))
    }

    /// A matrix of `width` values per row, row-major (per-sample values).
    pub fn matrix<T: Pod>(&mut self, name: &str, v: &[T], width: usize) -> Result<&mut ColSpec> {
        if width == 0 || !v.len().is_multiple_of(width) {
            return Err(Error::new(format!("column {name}: {} values are not rows of {width}", v.len())));
        }
        let mut c = ColSpec::new(name, T::TY, v.len() / width);
        c.width = width as u32;
        self.put(c, |z| z.write_all(as_bytes(v)))
    }

    pub fn f32(&mut self, name: &str, v: &[f32]) -> Result<&mut ColSpec> {
        self.col(name, v)
    }
    pub fn f64(&mut self, name: &str, v: &[f64]) -> Result<&mut ColSpec> {
        self.col(name, v)
    }
    pub fn i32(&mut self, name: &str, v: &[i32]) -> Result<&mut ColSpec> {
        self.col(name, v)
    }
    pub fn u32(&mut self, name: &str, v: &[u32]) -> Result<&mut ColSpec> {
        self.col(name, v)
    }
    pub fn u16(&mut self, name: &str, v: &[u16]) -> Result<&mut ColSpec> {
        self.col(name, v)
    }
    pub fn u8(&mut self, name: &str, v: &[u8]) -> Result<&mut ColSpec> {
        self.col(name, v)
    }

    pub fn bool(&mut self, name: &str, v: &[bool]) -> Result<&mut ColSpec> {
        self.put(ColSpec::new(name, ColType::Bool, v.len()), |z| conv(z, v, u8::from))
    }
    /// None -> missing (255)
    pub fn bool_opt(&mut self, name: &str, v: &[Option<bool>]) -> Result<&mut ColSpec> {
        self.put(ColSpec::new(name, ColType::Bool, v.len()), |z| conv(z, v, |b| b.map_or(u8::MAX, u8::from)))
    }

    /// Values on a grid of `scale` (NaN missing); `zero` centres the range in i16. Shown with the decimals of `scale` unless
    /// `dp` is set.
    pub fn q16(&mut self, name: &str, v: &[f64], scale: f64) -> Result<&mut ColSpec> {
        if scale.is_nan() || scale <= 0.0 {
            return Err(Error::new(format!("column {name}: q16 scale {scale}")));
        }
        let k = |x: f64| (x / scale).round() as i64;
        let (mut lo, mut hi) = (i64::MAX, i64::MIN);
        for &x in v {
            if x.is_infinite() {
                return Err(Error::new(format!("column {name}: q16 cannot hold {x}")));
            }
            if !x.is_nan() {
                lo = lo.min(k(x));
                hi = hi.max(k(x));
            }
        }
        if lo > hi {
            (lo, hi) = (0, 0);
        }
        if hi - lo > 65534 {
            return Err(Error::new(format!("column {name} spans {} steps of {scale}, more than q16 holds", hi - lo)));
        }
        let mid = (lo + hi).div_euclid(2);
        let mut c = ColSpec::new(name, ColType::Q16, v.len());
        c.scale = scale;
        c.zero = mid as f64 * scale;
        self.put(c, |z| conv(z, v, |x| if x.is_nan() { i16::MIN } else { (k(x) - mid) as i16 }))
    }

    /// p values (NaN missing)
    pub fn nlog10p(&mut self, name: &str, v: &[f64]) -> Result<&mut ColSpec> {
        self.put(ColSpec::new(name, ColType::Nlog10p, v.len()), |z| conv(z, v, nlog10p_code))
    }

    fn utf8_spec<S: AsRef<str>>(&mut self, name: &str, v: &[S]) -> Result<(ColSpec, Vec<u32>)> {
        let mut off = Vec::with_capacity(v.len() + 1);
        off.push(0u32);
        let mut n = 0u64;
        for s in v {
            n += s.as_ref().len() as u64;
            if n > u32::MAX as u64 {
                return Err(Error::new(format!("column {name}: more than 4 GB of text")));
            }
            off.push(n as u32);
        }
        Ok((ColSpec::new(name, ColType::Utf8, v.len()), off))
    }

    /// Strings stored as they are (offsets then bytes); for dictionaries and the few unique texts.
    pub fn utf8<S: AsRef<str>>(&mut self, name: &str, v: &[S]) -> Result<&mut ColSpec> {
        let (c, off) = self.utf8_spec(name, v)?;
        self.put(c, |z| {
            z.write_all(as_bytes(&off))?;
            v.iter().try_for_each(|s| z.write_all(s.as_ref().as_bytes()))
        })
    }

    fn dict_spec(&self, name: &str, codes: &[u32], dict: &str) -> Result<ColSpec> {
        let k = self.w.rows(dict).ok_or_else(|| Error::new(format!("column {name}: no dictionary table {dict} yet")))? as usize;
        if let Some(c) = codes.iter().find(|&&c| c != u32::MAX && c as usize >= k) {
            return Err(Error::new(format!("column {name}: code {c} outside a dictionary of {k}")));
        }
        let mut c = ColSpec::new(name, ColType::Dict, codes.len());
        c.code = dict_code(k);
        c.missing = c.code.default_missing();
        c.link = Link::Dict(dict.into());
        Ok(c)
    }

    fn dict_bytes(z: &mut dyn Write, codes: &[u32], code: ColType) -> io::Result<()> {
        match code {
            ColType::U8 => conv(z, codes, |c| if c == u32::MAX { u8::MAX } else { c as u8 }),
            ColType::U16 => conv(z, codes, |c| if c == u32::MAX { u16::MAX } else { c as u16 }),
            _ => z.write_all(as_bytes(codes)),
        }
    }

    /// Codes into the dictionary table `dict` (written before); `u32::MAX` missing.
    pub fn dict(&mut self, name: &str, codes: &[u32], dict: &str) -> Result<&mut ColSpec> {
        let c = self.dict_spec(name, codes, dict)?;
        let code = c.code;
        self.put(c, |z| Self::dict_bytes(z, codes, code))
    }

    /// distinct strings in first-seen order and the codes of `v`
    fn coded<S: AsRef<str>>(v: &[S]) -> (Vec<&str>, Vec<u32>) {
        let mut ix: HashMap<&str, u32> = HashMap::new();
        let mut dict: Vec<&str> = vec![];
        let codes = v
            .iter()
            .map(|s| {
                *ix.entry(s.as_ref()).or_insert_with(|| {
                    dict.push(s.as_ref());
                    dict.len() as u32 - 1
                })
            })
            .collect();
        (dict, codes)
    }

    fn own_dict(&mut self, name: &str, values: &[&str]) -> Result<String> {
        let t = &self.w.tables[self.t];
        let d = format!("{}#{name}", t.name);
        let sec = t.section.clone();
        self.w.dictionary(&d, sec.as_deref(), values)?;
        Ok(d)
    }

    /// Strings coded against a dictionary table of their own (`<table>#<column>`).
    pub fn strs<S: AsRef<str>>(&mut self, name: &str, v: &[S]) -> Result<&mut ColSpec> {
        self.check(name, v.len() as u64)?;
        let (dict, codes) = Self::coded(v);
        let d = self.own_dict(name, &dict)?;
        self.dict(name, &codes, &d)
    }

    /// Strings already coded: row i is `dict[codes[i]]` (`u32::MAX` missing); the dictionary goes to `<table>#<column>`.
    pub fn str_codes<S: AsRef<str>>(&mut self, name: &str, codes: &[u32], dict: &[S]) -> Result<&mut ColSpec> {
        self.check(name, codes.len() as u64)?;
        let d: Vec<&str> = dict.iter().map(|s| s.as_ref()).collect();
        let d = self.own_dict(name, &d)?;
        self.dict(name, codes, &d)
    }

    fn csr_spec(&self, name: &str, offsets: &[u32], children: usize) -> Result<ColSpec> {
        if offsets.is_empty() || offsets[0] != 0 || offsets.windows(2).any(|w| w[0] > w[1]) || *offsets.last().unwrap() as usize != children {
            return Err(Error::new(format!("column {name}: offsets do not span {children} values")));
        }
        Ok(ColSpec::new(name, ColType::Csr, offsets.len() - 1))
    }

    fn csr_put(&mut self, mut c: ColSpec, offsets: &[u32], child: ColSpec) -> Result<&mut ColSpec> {
        self.check(&c.name, c.len)?;
        c.link = Link::Child(Box::new(child));
        (c.offset, c.bytes) = self.w.blob(|z| z.write_all(as_bytes(offsets)))?;
        Ok(self.push(c))
    }

    /// Row i holds `values[offsets[i]..offsets[i + 1]]`.
    pub fn csr<T: Pod>(&mut self, name: &str, offsets: &[u32], values: &[T]) -> Result<&mut ColSpec> {
        let c = self.csr_spec(name, offsets, values.len())?;
        self.check(name, c.len)?;
        let child = self.child(ColSpec::new(&format!("{name}.values"), T::TY, values.len()), |z| z.write_all(as_bytes(values)))?;
        self.csr_put(c, offsets, child)
    }

    /// Row i holds `parts[i]`: raw little-endian values of type `ty`, streamed to the file as they are (no copy of the values).
    pub fn csr_parts(&mut self, name: &str, ty: ColType, parts: &[&[u8]]) -> Result<&mut ColSpec> {
        let w = ty.width();
        if w == 0 || matches!(ty, ColType::Csr | ColType::Utf8) {
            return Err(Error::new(format!("column {name}: {} is no plain value type", ty.name())));
        }
        let mut off = Vec::with_capacity(parts.len() + 1);
        off.push(0u32);
        let mut n = 0u64;
        for p in parts {
            if p.len() % w != 0 {
                return Err(Error::new(format!("column {name}: a part of {} bytes is no whole number of {}", p.len(), ty.name())));
            }
            n += (p.len() / w) as u64;
            off.push(u32::try_from(n).map_err(|_| Error::new(format!("column {name}: more than 4G values")))?);
        }
        let c = self.csr_spec(name, &off, n as usize)?;
        self.check(name, c.len)?;
        let child = self.child(ColSpec::new(&format!("{name}.values"), ty, n as usize), |z| parts.iter().try_for_each(|p| z.write_all(p)))?;
        self.csr_put(c, &off, child)
    }

    /// Lists of codes into the dictionary table `dict`.
    pub fn csr_dict(&mut self, name: &str, offsets: &[u32], codes: &[u32], dict: &str) -> Result<&mut ColSpec> {
        let c = self.csr_spec(name, offsets, codes.len())?;
        self.check(name, c.len)?;
        let ch = self.dict_spec(&format!("{name}.values"), codes, dict)?;
        let code = ch.code;
        let child = self.child(ch, |z| Self::dict_bytes(z, codes, code))?;
        self.csr_put(c, offsets, child)
    }

    /// Lists of strings, coded against a dictionary table of their own.
    pub fn csr_strs<S: AsRef<str>>(&mut self, name: &str, offsets: &[u32], values: &[S]) -> Result<&mut ColSpec> {
        let c = self.csr_spec(name, offsets, values.len())?;
        self.check(name, c.len)?;
        let (dict, codes) = Self::coded(values);
        let d = self.own_dict(name, &dict)?;
        self.csr_dict(name, offsets, &codes, &d)
    }

    /// Integers in the narrowest type ([`crate::pick_int`]).
    pub fn int(&mut self, name: &str, v: &[i64]) -> Result<&mut ColSpec> {
        let c = |ty| ColSpec::new(name, ty, v.len());
        match crate::pick_int(v) {
            ColType::U8 => self.put(c(ColType::U8), |z| conv(z, v, |x| x as u8)),
            ColType::U16 => self.put(c(ColType::U16), |z| conv(z, v, |x| x as u16)),
            ColType::I32 => self.put(c(ColType::I32), |z| conv(z, v, |x| x as i32)),
            ColType::U32 => self.put(c(ColType::U32), |z| conv(z, v, |x| x as u32)),
            _ => self.col(name, v),
        }
    }

    /// Numbers in the type [`crate::pick_num`] chooses (integers, a decimal grid -> q16, f32 when exact, else f64).
    pub fn num(&mut self, name: &str, v: &[f64]) -> Result<&mut ColSpec> {
        let p = crate::pick_num(v);
        self.picked(name, v, p)
    }

    /// Numbers meant to be read with `dp` decimals ([`crate::pick_fixed`]).
    pub fn fixed(&mut self, name: &str, v: &[f64], dp: u32) -> Result<&mut ColSpec> {
        let p = crate::pick_fixed(v, dp);
        self.picked(name, v, p)
    }

    fn picked(&mut self, name: &str, v: &[f64], p: crate::Pick) -> Result<&mut ColSpec> {
        let c = |ty| ColSpec::new(name, ty, v.len());
        let col = match p.ty {
            ColType::Q16 => self.q16(name, v, p.scale.unwrap_or(1.0))?,
            ColType::F32 => self.put(c(ColType::F32), |z| conv(z, v, |x| x as f32))?,
            ColType::F64 => self.col(name, v)?,
            ColType::U8 => self.put(c(ColType::U8), |z| conv(z, v, |x| x as u8))?,
            ColType::U16 => self.put(c(ColType::U16), |z| conv(z, v, |x| x as u16))?,
            ColType::U32 => self.put(c(ColType::U32), |z| conv(z, v, |x| x as u32))?,
            ColType::I32 => self.put(c(ColType::I32), |z| conv(z, v, |x| x as i32))?,
            t => return Err(Error::new(format!("column {name}: no automatic {}", t.name()))),
        };
        col.dp = p.dp.map(|d| d as u8);
        Ok(col)
    }
}
