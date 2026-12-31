//! Column blocks: one memory region (heap, memory-mapped file or shared
//! memory) holding named, typed, 64-byte aligned columns behind a 16384-byte
//! header. No pointers inside, so a block can be shared between processes or
//! written to disk as it is. `cols` has views for text, lists and matrices;
//! `map` maps a whole file read-only (OS calls only, Unix and Windows);
//! [`schema`] generates typed views from schema text.
//!
//! Values are little-endian; big-endian targets are not supported.
//!
//! ```text
//!   0 magic "HBLK"   4 ver u32     8 fver u32   12 ncols u32
//!  16 rows u64      24 size u64   32 created_ms u64
//!  40 format [32]   72 ident [32]
//! 104 cols[ncols]: name [32] | ty u8 | pad 3 | elem u32 | off u64 | len u64   (56 bytes)
//! ```
//!
//! `size` is the logical block size (header included); `off` is from the block
//! start; `len` is in bytes. A variable-length column is two columns by
//! convention: `<name>.off` (u64, rows + 1) and `<name>` (bytes pool).

use std::fmt;

pub mod cols;
pub mod map;
pub mod schema;

#[cfg(target_endian = "big")]
compile_error!("he_block assumes a little-endian target");

pub const MAGIC: [u8; 4] = *b"HBLK";
pub const VER: u32 = 2;
pub const HEADER: usize = 16384;
pub const ALIGN: u64 = 64;
const NAME: usize = 32;
const COLS_AT: usize = 104;
const COL: usize = 56;
pub const MAX_COLS: usize = (HEADER - COLS_AT) / COL;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ColTy {
    U8 = 1,
    U32 = 2,
    U64 = 3,
    I32 = 4,
    I64 = 5,
    F32 = 6,
    F64 = 7,
    Bytes = 8,
    U16 = 9,
}

impl ColTy {
    fn of(b: u8) -> Option<ColTy> {
        Some(match b {
            1 => ColTy::U8,
            2 => ColTy::U32,
            3 => ColTy::U64,
            4 => ColTy::I32,
            5 => ColTy::I64,
            6 => ColTy::F32,
            7 => ColTy::F64,
            8 => ColTy::Bytes,
            9 => ColTy::U16,
            _ => return None,
        })
    }

    pub fn width(self) -> u64 {
        match self {
            ColTy::U8 | ColTy::Bytes => 1,
            ColTy::U16 => 2,
            ColTy::U32 | ColTy::I32 | ColTy::F32 => 4,
            ColTy::U64 | ColTy::I64 | ColTy::F64 => 8,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Col {
    pub name: String,
    pub ty: ColTy,
    pub off: u64,
    pub len: u64,
}

impl Col {
    pub fn count(&self) -> u64 {
        self.len / self.ty.width()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockHead {
    pub format: String,
    pub fver: u32,
    pub rows: u64,
    pub size: u64,
    pub created_ms: u64,
    pub ident: [u8; 32],
    pub cols: Vec<Col>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlockError {
    Small,
    Magic,
    Version(u32),
    TooManyCols(usize),
    Name(String),
    ColTy(u8),
    Col(String),
    Size,
    Type { col: String, ty: ColTy },
}

impl fmt::Display for BlockError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            BlockError::Small => write!(f, "region smaller than a block header"),
            BlockError::Magic => write!(f, "not a block"),
            BlockError::Version(v) => write!(f, "block version {v} not supported"),
            BlockError::TooManyCols(n) => write!(f, "{n} columns, at most {MAX_COLS}"),
            BlockError::Name(n) => write!(f, "bad name {n:?}"),
            BlockError::ColTy(t) => write!(f, "unknown column type {t}"),
            BlockError::Col(n) => write!(f, "column {n:?} out of place"),
            BlockError::Size => write!(f, "block size out of range"),
            BlockError::Type { col, ty } => write!(f, "column {col:?} is {ty:?}"),
        }
    }
}

impl std::error::Error for BlockError {}

type Result<T> = std::result::Result<T, BlockError>;

/// Names: 1..=32 bytes of `[A-Za-z0-9_.-]`.
fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= NAME
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

fn name_err(s: &str) -> Result<()> {
    if valid_name(s) { Ok(()) } else { Err(BlockError::Name(s.to_string())) }
}

fn align_up(x: u64) -> Option<u64> {
    x.checked_add(ALIGN - 1).map(|v| v / ALIGN * ALIGN)
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Lay out columns `(name, type, element count)` after the header.
pub fn plan(format: &str, fver: u32, rows: u64, ident: [u8; 32], cols: &[(&str, ColTy, u64)]) -> Result<BlockHead> {
    let mut off = HEADER as u64;
    let mut out = Vec::with_capacity(cols.len());
    for &(name, ty, n) in cols {
        off = align_up(off).ok_or(BlockError::Size)?;
        let len = n.checked_mul(ty.width()).ok_or(BlockError::Size)?;
        out.push(Col { name: name.to_string(), ty, off, len });
        off = off.checked_add(len).ok_or(BlockError::Size)?;
    }
    let head = BlockHead {
        format: format.to_string(),
        fver,
        rows,
        size: align_up(off).ok_or(BlockError::Size)?,
        created_ms: now_ms(),
        ident,
        cols: out,
    };
    head.check(usize::MAX)?;
    Ok(head)
}

fn put_name(buf: &mut [u8], at: usize, s: &str) {
    buf[at..at + NAME].fill(0);
    buf[at..at + s.len()].copy_from_slice(s.as_bytes());
}

fn get_name(buf: &[u8], at: usize) -> Result<String> {
    let raw = &buf[at..at + NAME];
    let end = raw.iter().position(|&b| b == 0).unwrap_or(NAME);
    let s = std::str::from_utf8(&raw[..end]).map_err(|_| BlockError::Name(String::from_utf8_lossy(raw).into()))?;
    name_err(s)?;
    Ok(s.to_string())
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    let mut x = [0u8; 8];
    x.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(x)
}

impl BlockHead {
    /// Names valid and unique, columns inside `size`, aligned, not overlapping,
    /// and `size` within the `avail` bytes of the region.
    fn check(&self, avail: usize) -> Result<()> {
        name_err(&self.format)?;
        if self.cols.len() > MAX_COLS {
            return Err(BlockError::TooManyCols(self.cols.len()));
        }
        if self.size < HEADER as u64 || self.size > avail as u64 {
            return Err(BlockError::Size);
        }
        let mut spans: Vec<(u64, u64, &str)> = Vec::with_capacity(self.cols.len());
        for c in &self.cols {
            name_err(&c.name)?;
            let bad = || BlockError::Col(c.name.clone());
            let end = c.off.checked_add(c.len).ok_or_else(bad)?;
            if c.off < HEADER as u64 || c.off % ALIGN != 0 || c.len % c.ty.width() != 0 || end > self.size {
                return Err(bad());
            }
            spans.push((c.off, end, &c.name));
        }
        spans.sort_unstable();
        for w in spans.windows(2) {
            if w[0].1 > w[1].0 {
                return Err(BlockError::Col(w[1].2.to_string()));
            }
        }
        let mut names: Vec<&str> = self.cols.iter().map(|c| c.name.as_str()).collect();
        names.sort_unstable();
        if let Some(w) = names.windows(2).find(|w| w[0] == w[1]) {
            return Err(BlockError::Name(w[0].to_string()));
        }
        Ok(())
    }

    /// Write the header into the start of a block region.
    pub fn write(&self, buf: &mut [u8]) -> Result<()> {
        if buf.len() < HEADER {
            return Err(BlockError::Small);
        }
        self.check(buf.len())?;
        let b = &mut buf[..HEADER];
        b.fill(0);
        b[0..4].copy_from_slice(&MAGIC);
        b[4..8].copy_from_slice(&VER.to_le_bytes());
        b[8..12].copy_from_slice(&self.fver.to_le_bytes());
        b[12..16].copy_from_slice(&(self.cols.len() as u32).to_le_bytes());
        b[16..24].copy_from_slice(&self.rows.to_le_bytes());
        b[24..32].copy_from_slice(&self.size.to_le_bytes());
        b[32..40].copy_from_slice(&self.created_ms.to_le_bytes());
        put_name(b, 40, &self.format);
        b[72..104].copy_from_slice(&self.ident);
        for (i, c) in self.cols.iter().enumerate() {
            let at = COLS_AT + i * COL;
            put_name(b, at, &c.name);
            b[at + 32] = c.ty as u8;
            b[at + 36..at + 40].copy_from_slice(&(c.ty.width() as u32).to_le_bytes());
            b[at + 40..at + 48].copy_from_slice(&c.off.to_le_bytes());
            b[at + 48..at + 56].copy_from_slice(&c.len.to_le_bytes());
        }
        Ok(())
    }

    /// Read and check the header of a mapped block region.
    pub fn read(buf: &[u8]) -> Result<BlockHead> {
        if buf.len() < HEADER {
            return Err(BlockError::Small);
        }
        if buf[..4] != MAGIC {
            return Err(BlockError::Magic);
        }
        let ver = u32_at(buf, 4);
        if ver != VER {
            return Err(BlockError::Version(ver));
        }
        let ncols = u32_at(buf, 12) as usize;
        if ncols > MAX_COLS {
            return Err(BlockError::TooManyCols(ncols));
        }
        let mut cols = Vec::with_capacity(ncols);
        for i in 0..ncols {
            let at = COLS_AT + i * COL;
            let ty = ColTy::of(buf[at + 32]).ok_or(BlockError::ColTy(buf[at + 32]))?;
            let name = get_name(buf, at)?;
            if u32_at(buf, at + 36) as u64 != ty.width() {
                return Err(BlockError::Col(name));
            }
            cols.push(Col { name, ty, off: u64_at(buf, at + 40), len: u64_at(buf, at + 48) });
        }
        let mut ident = [0u8; 32];
        ident.copy_from_slice(&buf[72..104]);
        let head = BlockHead {
            format: get_name(buf, 40)?,
            fver: u32_at(buf, 8),
            rows: u64_at(buf, 16),
            size: u64_at(buf, 24),
            created_ms: u64_at(buf, 32),
            ident,
            cols,
        };
        head.check(buf.len())?;
        Ok(head)
    }

    pub fn col(&self, name: &str) -> Option<&Col> {
        self.cols.iter().find(|c| c.name == name)
    }

    /// Every column's bytes, mutable at once, in `self.cols` order.
    pub fn cols_mut<'a>(&self, buf: &'a mut [u8]) -> Result<Vec<&'a mut [u8]>> {
        self.check(buf.len())?;
        let mut order: Vec<usize> = (0..self.cols.len()).collect();
        order.sort_unstable_by_key(|&i| self.cols[i].off);
        let mut parts: Vec<Option<&'a mut [u8]>> = (0..self.cols.len()).map(|_| None).collect();
        let mut rest = buf;
        let mut at = 0u64;
        for i in order {
            let c = &self.cols[i];
            let (_, tail) = rest.split_at_mut((c.off - at) as usize);
            let (mine, tail) = tail.split_at_mut(c.len as usize);
            parts[i] = Some(mine);
            rest = tail;
            at = c.off + c.len;
        }
        Ok(parts.into_iter().flatten().collect())
    }
}

#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct Line([u8; 64]);

/// A block region in ordinary process memory, zero-filled and 64-byte
/// aligned: the same layout as a shared or file-mapped block.
pub struct Region {
    lines: Vec<Line>,
    len: usize,
}

impl Region {
    pub fn new(len: usize) -> Region {
        Region { lines: vec![Line([0; 64]); len.div_ceil(64)], len }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn bytes(&self) -> &[u8] {
        // SAFETY: `lines` holds at least `len` initialised bytes.
        unsafe { std::slice::from_raw_parts(self.lines.as_ptr().cast(), self.len) }
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above, borrowed uniquely.
        unsafe { std::slice::from_raw_parts_mut(self.lines.as_mut_ptr().cast(), self.len) }
    }
}

mod sealed {
    pub trait Sealed {}
}

/// Column element types: plain numbers, valid for every bit pattern.
pub trait Elem: Copy + sealed::Sealed {
    fn fits(ty: ColTy) -> bool;
}

macro_rules! elems {
    ($($t:ty => $($c:ident)|+;)*) => {$(
        impl sealed::Sealed for $t {}
        impl Elem for $t {
            fn fits(ty: ColTy) -> bool {
                matches!(ty, $(ColTy::$c)|+)
            }
        }
    )*};
}

elems! {
    u8 => U8 | Bytes;
    u16 => U16;
    u32 => U32;
    u64 => U64;
    i32 => I32;
    i64 => I64;
    f32 => F32;
    f64 => F64;
}

fn typed<T: Elem>(c: &Col, b: &[u8]) -> Result<usize> {
    if !T::fits(c.ty) {
        return Err(BlockError::Type { col: c.name.clone(), ty: c.ty });
    }
    if b.len() as u64 != c.len || !(b.as_ptr() as usize).is_multiple_of(align_of::<T>()) {
        return Err(BlockError::Col(c.name.clone()));
    }
    Ok(b.len() / size_of::<T>())
}

/// A column of a block region as a typed slice.
pub fn view<'a, T: Elem>(buf: &'a [u8], c: &Col) -> Result<&'a [T]> {
    let end = c.off.checked_add(c.len).filter(|&e| e <= buf.len() as u64);
    let b = end.map(|e| &buf[c.off as usize..e as usize]).ok_or_else(|| BlockError::Col(c.name.clone()))?;
    cast(c, b)
}

/// Column bytes (e.g. from [`BlockHead::cols_mut`]) as a typed slice.
pub fn cast<'a, T: Elem>(c: &Col, b: &'a [u8]) -> Result<&'a [T]> {
    let n = typed::<T>(c, b)?;
    // SAFETY: length and alignment checked; every bit pattern is a valid `T`.
    Ok(unsafe { std::slice::from_raw_parts(b.as_ptr().cast(), n) })
}

pub fn cast_mut<'a, T: Elem>(c: &Col, b: &'a mut [u8]) -> Result<&'a mut [T]> {
    let n = typed::<T>(c, b)?;
    // SAFETY: as in `cast`, and `b` is borrowed uniquely.
    Ok(unsafe { std::slice::from_raw_parts_mut(b.as_mut_ptr().cast(), n) })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 64-byte aligned buffer, as a mapping would be.
    fn region(size: usize) -> Vec<u64> {
        vec![0u64; size.div_ceil(8)]
    }

    fn bytes(v: &mut [u64]) -> &mut [u8] {
        // SAFETY: test helper over a u64 vector.
        unsafe { std::slice::from_raw_parts_mut(v.as_mut_ptr().cast(), v.len() * 8) }
    }

    #[test]
    fn plan_write_read_view() {
        let h = plan("seg_rows", 2, 3, [7; 32], &[("id", ColTy::U32, 3), ("psi", ColTy::F64, 3), ("name", ColTy::Bytes, 5)])
            .unwrap();
        assert!(h.cols.iter().all(|c| c.off % ALIGN == 0));
        let mut mem = region(h.size as usize);
        let buf = bytes(&mut mem);
        h.write(buf).unwrap();
        {
            let mut parts = h.cols_mut(buf).unwrap();
            let [id, psi, name] = &mut parts[..] else { panic!() };
            cast_mut::<u32>(&h.cols[0], id).unwrap().copy_from_slice(&[1, 2, 3]);
            cast_mut::<f64>(&h.cols[1], psi).unwrap().copy_from_slice(&[0.1, 0.2, 0.3]);
            name.copy_from_slice(b"abcde");
        }
        let r = BlockHead::read(buf).unwrap();
        assert_eq!(r, h);
        assert_eq!(view::<u32>(buf, r.col("id").unwrap()).unwrap(), [1, 2, 3]);
        assert_eq!(view::<f64>(buf, r.col("psi").unwrap()).unwrap(), [0.1, 0.2, 0.3]);
        assert_eq!(view::<u8>(buf, r.col("name").unwrap()).unwrap(), b"abcde");
        assert!(matches!(view::<u64>(buf, r.col("id").unwrap()), Err(BlockError::Type { .. })));
    }

    #[test]
    fn rejects_bad_headers() {
        let h = plan("t", 1, 1, [0; 32], &[("a", ColTy::U64, 4), ("b", ColTy::U8, 1)]).unwrap();
        let mut mem = region(h.size as usize);
        let buf = bytes(&mut mem);
        h.write(buf).unwrap();
        let bad = |at: usize, v: &[u8]| {
            let mut b = buf.to_vec();
            b[at..at + v.len()].copy_from_slice(v);
            BlockHead::read(&b)
        };
        assert_eq!(bad(0, b"X").unwrap_err(), BlockError::Magic);
        assert_eq!(bad(4, &[9]).unwrap_err(), BlockError::Version(9));
        assert_eq!(bad(12, &[0xff, 0xff]).unwrap_err(), BlockError::TooManyCols(0xffff));
        assert_eq!(bad(24, &[0xff; 8]).unwrap_err(), BlockError::Size);
        assert_eq!(bad(COLS_AT + 32, &[42]).unwrap_err(), BlockError::ColTy(42));
        assert_eq!(bad(COLS_AT, b"a/").unwrap_err(), BlockError::Name("a/".into()));
        // second column moved onto the first
        assert!(matches!(bad(COLS_AT + COL + 40, &(HEADER as u64).to_le_bytes()), Err(BlockError::Col(_))));
        // column running past the end, length overflow
        assert!(matches!(bad(COLS_AT + 48, &[0xff; 8]), Err(BlockError::Col(_))));
        assert_eq!(BlockHead::read(&buf[..100]).unwrap_err(), BlockError::Small);
        assert!(BlockHead::read(&buf[..HEADER]).is_err());
        assert!(plan("t", 1, 1, [0; 32], &[("a", ColTy::U8, 1), ("a", ColTy::U8, 1)]).is_err());
        assert!(plan("t", 1, 1, [0; 32], &[("a", ColTy::U64, u64::MAX)]).is_err());
    }
}
