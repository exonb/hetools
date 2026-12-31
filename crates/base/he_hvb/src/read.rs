//! Reader: the file is mapped (or a buffer copied to 8-byte alignment), the manifest decoded at open; columns are viewed in
//! place as typed slices.
use crate::manifest::decode;
use he_block::map::Map;
use crate::pod::{cast, Pod};
use crate::types::*;
use crate::write::Section;
use crate::{nlog10p_value, Error, Result, MAGIC, VERSION};
use std::collections::HashMap;
use std::fs::File;
use std::path::Path;

enum Bytes {
    Map(Map),
    /// a copy aligned to 8 bytes, and its length
    Own(Vec<u64>, usize),
}

impl Bytes {
    fn get(&self) -> &[u8] {
        match self {
            Bytes::Map(m) => m.bytes(),
            // SAFETY: u64 storage viewed as its first n bytes
            Bytes::Own(v, n) => unsafe { std::slice::from_raw_parts(v.as_ptr().cast::<u8>(), *n) },
        }
    }
}

pub struct Reader {
    b: Bytes,
    m: Manifest,
    tables: HashMap<String, u32>,
    sections: HashMap<String, u32>,
    bins: HashMap<String, u32>,
    texts: HashMap<String, u32>,
}

impl Reader {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let f = File::open(path).map_err(|e| Error::new(format!("open {}: {e}", path.display())))?;
        let map = Map::new(&f).map_err(|e| Error::new(format!("map {}: {e}", path.display())))?;
        Reader::parse(Bytes::Map(map)).map_err(|e| Error::new(format!("{}: {e}", path.display())))
    }

    /// A bundle held in memory (copied once, to 8-byte alignment).
    pub fn from_bytes(b: &[u8]) -> Result<Self> {
        let mut v = vec![0u64; b.len().div_ceil(8)];
        // SAFETY: the u64 buffer holds at least b.len() bytes
        unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), v.as_mut_ptr().cast::<u8>(), b.len()) };
        Reader::parse(Bytes::Own(v, b.len()))
    }

    fn parse(b: Bytes) -> Result<Self> {
        let d = b.get();
        let len = d.len();
        if len < 24 || &d[..4] != MAGIC || &d[len - 4..] != MAGIC {
            return Err(Error::new("not an HVB3 file"));
        }
        let v = u32::from_le_bytes(d[4..8].try_into().unwrap());
        if v != VERSION {
            return Err(Error::new(format!("HVB3 version {v}, this reader knows {VERSION}")));
        }
        let at = u64::from_le_bytes(d[len - 16..len - 8].try_into().unwrap());
        let n = u32::from_le_bytes(d[len - 8..len - 4].try_into().unwrap()) as u64;
        if at % 8 != 0 || at < 8 || at + n > (len - 16) as u64 {
            return Err(Error::new(format!("bad manifest at {at}+{n}")));
        }
        let m = decode(&d[at as usize..(at + n) as usize])?;
        Reader::with(b, m, at)
    }

    /// A reader of a bundle being written (`Writer::reader`): the file mapped up to `end`, the writer's manifest of now.
    pub(crate) fn live(map: Map, m: Manifest, end: u64) -> Result<Self> {
        Reader::with(Bytes::Map(map), m, end)
    }

    fn with(b: Bytes, m: Manifest, end: u64) -> Result<Self> {
        let at = end;
        for (o, n) in m.columns.iter().map(|c| (c.offset, c.bytes)).chain(m.bins.iter().map(|x| (x.offset, x.bytes))).chain(m.texts.iter().map(|x| (x.offset, x.bytes))) {
            if o % 8 != 0 || o.checked_add(n).is_none_or(|e| e > at) {
                return Err(Error::new(format!("blob {o}+{n} misplaced")));
            }
        }
        let ix = |names: Vec<Str>| names.into_iter().enumerate().map(|(i, s)| (m.str(s).to_string(), i as u32)).collect();
        let tables = ix(m.tables.iter().map(|t| t.name).collect());
        let sections = ix(m.sections.iter().map(|t| t.name).collect());
        let bins = ix(m.bins.iter().map(|t| t.name).collect());
        let texts = ix(m.texts.iter().map(|t| t.name).collect());
        Ok(Reader { b, m, tables, sections, bins, texts })
    }

    pub fn manifest(&self) -> &Manifest {
        &self.m
    }
    pub fn bytes(&self) -> &[u8] {
        self.b.get()
    }

    pub fn kind(&self) -> Option<Kind> {
        match self.m.header.kind {
            0 => Some(Kind::Run),
            1 => Some(Kind::Report),
            2 => Some(Kind::Model),
            _ => None,
        }
    }
    pub fn program(&self) -> &str {
        self.m.str(self.m.header.program)
    }
    pub fn version(&self) -> &str {
        self.m.str(self.m.header.version)
    }
    /// unix seconds
    pub fn created(&self) -> u64 {
        self.m.header.created
    }
    /// key-values of the whole bundle
    pub fn meta(&self) -> Vec<(&str, Value)> {
        self.m.kv_range(self.m.header.kv_first, self.m.header.kv_count).collect()
    }
    pub fn meta_get(&self, key: &str) -> Option<Value> {
        self.m.kv_range(self.m.header.kv_first, self.m.header.kv_count).find(|(k, _)| *k == key).map(|(_, v)| v)
    }

    /// stored bytes
    pub fn raw(&self, offset: u64, bytes: u64) -> Result<&[u8]> {
        self.bytes().get(offset as usize..(offset + bytes) as usize).ok_or_else(|| Error::new(format!("blob {offset}+{bytes} outside the file")))
    }

    // -------------------------------------------------------------------------------------------- sections

    pub fn section_names(&self) -> impl Iterator<Item = &str> + '_ {
        self.m.sections.iter().map(|s| self.m.str(s.name))
    }
    pub fn section(&self, name: &str) -> Option<SectionView<'_>> {
        self.sections.get(name).map(|&i| SectionView { r: self, rec: &self.m.sections[i as usize] })
    }
    pub fn sections(&self) -> impl Iterator<Item = SectionView<'_>> + '_ {
        self.m.sections.iter().map(|rec| SectionView { r: self, rec })
    }
    fn sec_name(&self, i: u32) -> Option<&str> {
        (i != NONE).then(|| self.m.str(self.m.sections[i as usize].name))
    }
    fn of_section<'a>(&'a self, ids: impl Iterator<Item = (Str, u32)> + 'a, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        let s = self.sections.get(name).copied().unwrap_or(NONE - 1);
        ids.filter(move |&(_, sec)| sec == s).map(|(n, _)| self.m.str(n))
    }
    pub fn section_tables<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.of_section(self.m.tables.iter().map(|t| (t.name, t.section)), name)
    }
    pub fn section_bins<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.of_section(self.m.bins.iter().map(|t| (t.name, t.section)), name)
    }
    pub fn section_texts<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.of_section(self.m.texts.iter().map(|t| (t.name, t.section)), name)
    }

    // -------------------------------------------------------------------------------------------- tables

    /// All tables, dictionaries included, in order.
    pub fn table_names(&self) -> impl Iterator<Item = &str> + '_ {
        self.m.tables.iter().map(|t| self.m.str(t.name))
    }
    pub fn has_table(&self, name: &str) -> bool {
        self.tables.contains_key(name)
    }
    pub fn table(&self, name: &str) -> Result<TableView<'_>> {
        let i = *self.tables.get(name).ok_or_else(|| Error::new(format!("no table {name}")))?;
        Ok(TableView { r: self, rec: &self.m.tables[i as usize] })
    }
    pub fn column(&self, table: &str, name: &str) -> Result<Col<'_>> {
        self.table(table)?.col(name)
    }
    /// A plain column as `&[T]` (type, length and alignment checked).
    pub fn col<T: Pod>(&self, table: &str, name: &str) -> Result<&[T]> {
        self.column(table, name)?.values()
    }

    // -------------------------------------------------------------------------------------------- bins and texts

    pub fn bin_names(&self) -> impl Iterator<Item = &str> + '_ {
        self.m.bins.iter().map(|b| self.m.str(b.name))
    }
    pub fn has_bin(&self, name: &str) -> bool {
        self.bins.contains_key(name)
    }
    /// (codec, bytes)
    pub fn bin(&self, name: &str) -> Result<(u8, &[u8])> {
        let b = &self.m.bins[*self.bins.get(name).ok_or_else(|| Error::new(format!("no bin {name}")))? as usize];
        Ok((b.codec, self.raw(b.offset, b.bytes)?))
    }
    pub fn bin_section(&self, name: &str) -> Option<&str> {
        self.bins.get(name).and_then(|&i| self.sec_name(self.m.bins[i as usize].section))
    }
    pub fn text_names(&self) -> impl Iterator<Item = &str> + '_ {
        self.m.texts.iter().map(|b| self.m.str(b.name))
    }
    pub fn has_text(&self, name: &str) -> bool {
        self.texts.contains_key(name)
    }
    pub fn text(&self, name: &str) -> Result<&str> {
        let t = &self.m.texts[*self.texts.get(name).ok_or_else(|| Error::new(format!("no text {name}")))? as usize];
        std::str::from_utf8(self.raw(t.offset, t.bytes)?).map_err(|_| Error::new(format!("text {name}: not UTF-8")))
    }
    pub fn text_section(&self, name: &str) -> Option<&str> {
        self.texts.get(name).and_then(|&i| self.sec_name(self.m.texts[i as usize].section))
    }

    // -------------------------------------------------------------------------------------------- blocks

    pub fn blocks(&self) -> &[BlockRec] {
        &self.m.blocks
    }
    pub fn block_kvs(&self, i: usize) -> Vec<(&str, Value)> {
        let b = &self.m.blocks[i];
        self.m.kv_range(b.kv_first, b.kv_count).collect()
    }
}

#[derive(Clone, Copy)]
pub struct SectionView<'a> {
    r: &'a Reader,
    rec: &'a SectionRec,
}

impl<'a> SectionView<'a> {
    pub fn name(&self) -> &'a str {
        self.r.m.str(self.rec.name)
    }
    pub fn fingerprint(&self) -> u64 {
        self.rec.fingerprint
    }
    pub fn inputs(&self) -> &'a str {
        self.r.m.str(self.rec.inputs)
    }
    pub fn kvs(&self) -> Vec<(&'a str, Value)> {
        self.r.m.kv_range(self.rec.kv_first, self.rec.kv_count).collect()
    }
    pub fn get(&self, key: &str) -> Option<Value> {
        self.r.m.kv_range(self.rec.kv_first, self.rec.kv_count).find(|(k, _)| *k == key).map(|(_, v)| v)
    }
    pub fn to_owned(&self) -> Section {
        Section { fingerprint: self.fingerprint(), inputs: self.inputs().into(), kvs: self.kvs().into_iter().map(|(k, v)| (k.to_string(), v)).collect() }
    }
}

#[derive(Clone, Copy)]
pub struct TableView<'a> {
    r: &'a Reader,
    rec: &'a TableRec,
}

impl<'a> TableView<'a> {
    pub fn name(&self) -> &'a str {
        self.r.m.str(self.rec.name)
    }
    pub fn rows(&self) -> u64 {
        self.rec.rows
    }
    pub fn section(&self) -> Option<&'a str> {
        self.r.sec_name(self.rec.section)
    }
    pub fn flags(&self) -> u32 {
        self.rec.flags
    }
    pub fn is_dict(&self) -> bool {
        self.rec.flags & TABLE_DICT != 0
    }
    pub fn columns(&self) -> Vec<Col<'a>> {
        let f = self.rec.col_first;
        (f..f + self.rec.col_count).map(|i| Col::at(self.r, i)).collect()
    }
    pub fn col(&self, name: &str) -> Result<Col<'a>> {
        let f = self.rec.col_first;
        (f..f + self.rec.col_count)
            .map(|i| Col::at(self.r, i))
            .find(|c| c.name() == name)
            .ok_or_else(|| Error::new(format!("table {}: no column {name}", self.name())))
    }
    pub fn has(&self, name: &str) -> bool {
        self.col(name).is_ok()
    }
}

/// q16 codes: value = zero + code * scale; `missing` code
#[derive(Clone, Copy, Debug)]
pub struct Q16<'a> {
    pub codes: &'a [i16],
    pub scale: f64,
    pub zero: f64,
    pub missing: i16,
}

impl Q16<'_> {
    pub fn get(&self, i: usize) -> f64 {
        match self.codes[i] {
            c if c == self.missing => f64::NAN,
            c => self.zero + c as f64 * self.scale,
        }
    }
}

/// Strings as offsets (len + 1) into UTF-8 bytes.
#[derive(Clone, Copy, Debug)]
pub struct Utf8<'a> {
    pub offsets: &'a [u32],
    pub bytes: &'a [u8],
}

impl<'a> Utf8<'a> {
    pub fn len(&self) -> usize {
        self.offsets.len() - 1
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// string i; checks only its own two offsets (a view of one cell is not validated as a whole), "\u{fffd}" when they are bad
    pub fn get(&self, i: usize) -> &'a str {
        match (self.offsets.get(i), self.offsets.get(i + 1)) {
            (Some(&a), Some(&b)) => self.bytes.get(a as usize..b as usize).and_then(|s| std::str::from_utf8(s).ok()).unwrap_or("\u{fffd}"),
            _ => "\u{fffd}",
        }
    }
    pub fn to_strings(&self) -> Vec<String> {
        (0..self.len()).map(|i| self.get(i).to_string()).collect()
    }
}

/// Codes of a dict column, in their stored width.
#[derive(Clone, Copy, Debug)]
pub enum Codes<'a> {
    U8(&'a [u8]),
    U16(&'a [u16]),
    U32(&'a [u32]),
}

impl Codes<'_> {
    pub fn len(&self) -> usize {
        match self {
            Codes::U8(v) => v.len(),
            Codes::U16(v) => v.len(),
            Codes::U32(v) => v.len(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn get(&self, i: usize) -> u32 {
        match self {
            Codes::U8(v) => v[i] as u32,
            Codes::U16(v) => v[i] as u32,
            Codes::U32(v) => v[i],
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Dict<'a> {
    pub codes: Codes<'a>,
    pub dict: Utf8<'a>,
    pub missing: u32,
}

impl<'a> Dict<'a> {
    pub fn len(&self) -> usize {
        self.codes.len()
    }
    pub fn is_empty(&self) -> bool {
        self.codes.is_empty()
    }
    /// None when missing
    pub fn code(&self, i: usize) -> Option<u32> {
        let c = self.codes.get(i);
        (c != self.missing).then_some(c)
    }
    pub fn get(&self, i: usize) -> Option<&'a str> {
        self.code(i).map(|c| self.dict.get(c as usize))
    }
    /// missing -> ""
    pub fn to_strings(&self) -> Vec<String> {
        (0..self.len()).map(|i| self.get(i).unwrap_or("").to_string()).collect()
    }
}

/// A column in place.
#[derive(Clone, Copy)]
pub struct Col<'a> {
    r: &'a Reader,
    rec: &'a ColRec,
}

impl<'a> Col<'a> {
    fn at(r: &'a Reader, i: u32) -> Col<'a> {
        Col { r, rec: &r.m.columns[i as usize] }
    }
    pub fn rec(&self) -> &'a ColRec {
        self.rec
    }
    pub fn name(&self) -> &'a str {
        self.r.m.str(self.rec.name)
    }
    pub fn na(&self) -> &'a str {
        self.r.m.str(self.rec.na)
    }
    /// the cells' text format tag (empty: none)
    pub fn fmt_tag(&self) -> &'a str {
        self.r.m.str(self.rec.fmt)
    }

    pub fn ty(&self) -> ColType {
        // checked at decode
        ColType::from_u8(self.rec.ty).unwrap_or(ColType::U8)
    }
    pub fn len(&self) -> usize {
        self.rec.len as usize
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn width(&self) -> usize {
        self.rec.width as usize
    }
    pub fn dp(&self) -> Option<u32> {
        (self.rec.dp != NO_DP).then_some(self.rec.dp as u32)
    }
    pub fn scale(&self) -> f64 {
        self.rec.scale
    }
    pub fn zero(&self) -> f64 {
        self.rec.zero
    }
    pub fn missing(&self) -> u64 {
        self.rec.missing
    }
    pub fn blob(&self) -> Result<&'a [u8]> {
        self.r.raw(self.rec.offset, self.rec.bytes)
    }

    /// The stored element type.
    pub fn storage(&self) -> ColType {
        match self.ty() {
            ColType::Bool => ColType::U8,
            ColType::Q16 => ColType::I16,
            ColType::Nlog10p => ColType::U16,
            ColType::Csr | ColType::Utf8 => ColType::U32,
            ColType::Dict => ColType::from_u8(self.rec.code).unwrap_or(ColType::U32),
            t => t,
        }
    }

    fn count(&self) -> usize {
        match self.ty() {
            ColType::Csr | ColType::Utf8 => self.len() + 1,
            _ => self.len() * self.width(),
        }
    }

    /// The stored elements as `&[T]` (T must be the storage type): values (rows x width), codes, or offsets.
    pub fn values<T: Pod>(&self) -> Result<&'a [T]> {
        if T::TY != self.storage() {
            return Err(Error::new(format!("column {} stores {}, not {}", self.name(), self.storage().name(), T::TY.name())));
        }
        cast(self.blob()?, self.count()).ok_or_else(|| Error::new(format!("column {}: short or misaligned blob", self.name())))
    }

    fn want(&self, ty: ColType) -> Result<()> {
        if self.ty() == ty {
            Ok(())
        } else {
            Err(Error::new(format!("column {} is {}, not {}", self.name(), self.ty().name(), ty.name())))
        }
    }

    /// 0, 1, 255 missing
    pub fn bools(&self) -> Result<&'a [u8]> {
        self.want(ColType::Bool)?;
        self.values()
    }

    pub fn q16(&self) -> Result<Q16<'a>> {
        self.want(ColType::Q16)?;
        Ok(Q16 { codes: self.values()?, scale: self.rec.scale, zero: self.rec.zero, missing: self.rec.missing as u16 as i16 })
    }

    /// The whole column, its offsets validated (O(rows)); one cell: `str`.
    pub fn utf8(&self) -> Result<Utf8<'a>> {
        let u = self.utf8_view()?;
        if u.offsets.windows(2).any(|w| w[0] > w[1]) || *u.offsets.last().unwrap() as usize > u.bytes.len() {
            return Err(Error::new(format!("column {}: bad offsets", self.name())));
        }
        Ok(u)
    }

    /// The column's view without validating its offsets (O(1)): `Utf8::get` checks the two it reads.
    fn utf8_view(&self) -> Result<Utf8<'a>> {
        self.want(ColType::Utf8)?;
        let off: &[u32] = self.values()?;
        let b = self.blob()?;
        if off.is_empty() || off[0] != 0 || b.len() < off.len() * 4 {
            return Err(Error::new(format!("column {}: bad offsets", self.name())));
        }
        Ok(Utf8 { offsets: off, bytes: &b[off.len() * 4..] })
    }

    /// The whole dict column, its dictionary validated (O(dictionary)); one cell: `str`.
    pub fn dict(&self) -> Result<Dict<'a>> {
        let d = self.dict_view()?;
        self.dict_table()?.utf8()?;
        Ok(d)
    }

    fn dict_table(&self) -> Result<Col<'a>> {
        let t = TableView { r: self.r, rec: &self.r.m.tables[self.rec.link as usize] };
        t.columns().first().copied().ok_or_else(|| Error::new(format!("column {}: empty dictionary table", self.name())))
    }

    /// The dict column's view, its dictionary not validated (O(1)).
    fn dict_view(&self) -> Result<Dict<'a>> {
        self.want(ColType::Dict)?;
        let codes = match self.storage() {
            ColType::U8 => Codes::U8(self.values()?),
            ColType::U16 => Codes::U16(self.values()?),
            _ => Codes::U32(self.values()?),
        };
        Ok(Dict { codes, dict: self.dict_table()?.utf8_view()?, missing: self.rec.missing as u32 })
    }

    pub fn child(&self) -> Result<Col<'a>> {
        self.want(ColType::Csr)?;
        Ok(Col::at(self.r, self.rec.link))
    }

    /// (offsets, child column)
    pub fn csr(&self) -> Result<(&'a [u32], Col<'a>)> {
        let off: &[u32] = self.values()?;
        let ch = self.child()?;
        if off[0] != 0 || off.windows(2).any(|w| w[0] > w[1]) || *off.last().unwrap() as usize != ch.len() {
            return Err(Error::new(format!("column {}: offsets do not span the child", self.name())));
        }
        Ok((off, ch))
    }

    /// Row i of a csr column: the range of its values in the child column and the child; checks only its own two offsets (O(1)).
    pub fn csr_row(&self, i: usize) -> Option<(std::ops::Range<usize>, Col<'a>)> {
        let off: &[u32] = self.values().ok()?;
        let ch = self.child().ok()?;
        let (a, b) = (*off.get(i)? as usize, *off.get(i + 1)? as usize);
        (a <= b && b <= ch.len()).then_some((a..b, ch))
    }

    /// Element i of a numeric column (rows x width flattened) as f64: NaN when missing; nlog10p: the p value; others NaN.
    pub fn num(&self, i: usize) -> f64 {
        fn get<T: Pod>(c: &Col<'_>, i: usize) -> Option<T> {
            c.values::<T>().ok().and_then(|v| v.get(i).copied())
        }
        let miss = self.rec.missing;
        macro_rules! int {
            ($t:ty) => {
                get::<$t>(self, i).map_or(f64::NAN, |x| if x.to_u64() == miss { f64::NAN } else { x as f64 })
            };
        }
        match self.ty() {
            ColType::U8 => int!(u8),
            ColType::U16 => int!(u16),
            ColType::U32 => int!(u32),
            ColType::U64 => int!(u64),
            ColType::I8 => int!(i8),
            ColType::I16 => int!(i16),
            ColType::I32 => int!(i32),
            ColType::I64 => int!(i64),
            ColType::F32 => get::<f32>(self, i).map_or(f64::NAN, |x| x as f64),
            ColType::F64 => get::<f64>(self, i).unwrap_or(f64::NAN),
            ColType::Bool => get::<u8>(self, i).map_or(f64::NAN, |x| if x as u64 == miss { f64::NAN } else { x as f64 }),
            ColType::Q16 => self.q16().ok().filter(|q| i < q.codes.len()).map_or(f64::NAN, |q| q.get(i)),
            ColType::Nlog10p => get::<u16>(self, i).map_or(f64::NAN, |x| if x as u64 == miss { f64::NAN } else { nlog10p_value(x) }),
            ColType::Dict | ColType::Csr | ColType::Utf8 => f64::NAN,
        }
    }

    /// Every element as f64 ([`Col::num`]).
    pub fn nums(&self) -> Vec<f64> {
        match self.ty() {
            ColType::F64 => self.values::<f64>().map(|v| v.to_vec()).unwrap_or_default(),
            ColType::F32 => self.values::<f32>().map(|v| v.iter().map(|&x| x as f64).collect()).unwrap_or_default(),
            _ => (0..self.count()).map(|i| self.num(i)).collect(),
        }
    }

    /// Row i of a utf8 or dict column; None when missing or not a string column.
    pub fn str(&self, i: usize) -> Option<&'a str> {
        match self.ty() {
            ColType::Utf8 => self.utf8_view().ok().filter(|u| i < u.len()).map(|u| u.get(i)),
            ColType::Dict => self.dict_view().ok().and_then(|d| d.get(i)),
            _ => None,
        }
    }

    /// Every row of a utf8 or dict column (missing -> "").
    pub fn strings(&self) -> Result<Vec<String>> {
        match self.ty() {
            ColType::Utf8 => Ok(self.utf8()?.to_strings()),
            ColType::Dict => Ok(self.dict()?.to_strings()),
            t => Err(Error::new(format!("column {} is {}, not text", self.name(), t.name()))),
        }
    }
}
