//! `he_rec` in and out of a bundle.
//!
//! - **Tables**: the columns of a `he_rec` table ([`he_rec::Column`]) become typed columns ([`put_table`]): integers in the
//!   narrowest type that holds them, strings coded against a dictionary when they repeat (or have missing values), lists as csr
//!   columns; each keeps the text format of its cells (`fmt`), so [`render`] makes the table's text, the same text the cells
//!   write, only when it is exported. [`val`] reads one cell back.
//! - **States**: a `he_rec` binary record is a bin ([`codec::REC`](crate::codec::REC), [`put_record`]); its arrays ([`Arr`]) are
//!   written 8-aligned, so [`record`] reads them back as views of the mapped file.
use crate::pod::{as_bytes, cast};
use crate::{codec, Arr, Col, ColSpec, ColType, Error, Pod, Reader, Result, TableWriter, Writer};
use he_rec::col::{ColData, Column, Fmt, Val, BOOL_NA, CODE_NA, F32_NA, F64_NA, I64_NA, U64_NA};
use he_rec::{Bin, BinIn, ColRef, Columns, FromBin};
use std::any::Any;
use std::sync::Arc;

fn rec_err(e: he_rec::Error) -> Error {
    Error::new(e.to_string())
}

// ------------------------------------------------------------------------------------------------ states

/// a length, then the values 8-aligned from the record's start
impl<T: Pod> Bin for Arr<T> {
    fn put_bin(&self, out: &mut Vec<u8>) {
        (self.len() as u64).put_bin(out);
        he_rec::pad(out, 8);
        out.extend_from_slice(as_bytes(&self[..]));
    }
}

/// a view of the mapped file when the record is read from one ([`record`]), else a copy
impl<T: Pod> FromBin for Arr<T> {
    fn get_bin(b: &mut BinIn<'_>) -> he_rec::Result<Self> {
        let n = usize::get_bin(b)?;
        b.align(8)?;
        let bytes = b.take(n.checked_mul(size_of::<T>()).ok_or_else(|| he_rec::Error::msg("array length overflow"))?)?;
        let owner = b.owner().and_then(|o| o.downcast_ref::<Arc<Reader>>());
        match (owner, cast::<T>(bytes, n)) {
            (Some(r), Some(s)) => Ok(Arr::mapped(r, s)),
            _ => Ok(Arr::from(bytes.chunks_exact(size_of::<T>()).map(|c| unsafe { c.as_ptr().cast::<T>().read_unaligned() }).collect::<Vec<T>>())),
        }
    }
}

/// A state: `v` as a record bin of the bundle.
pub fn put_record<T: Bin + ?Sized>(w: &mut Writer, name: &str, section: Option<&str>, v: &T) -> Result<()> {
    w.bin(name, section, codec::REC, &he_rec::to_bin(v))
}

/// A state written by [`put_record`], its arrays mapped.
pub fn record<T: FromBin>(r: &Arc<Reader>, name: &str) -> Result<T> {
    let (c, b) = r.bin(name)?;
    if c != codec::REC {
        return Err(Error::new(format!("bin {name}: codec {c}, not a record")));
    }
    let owner: &(dyn Any + Send + Sync) = r;
    he_rec::from_bin_in(BinIn::mapped(b, owner)).map_err(|e| Error::new(format!("bin {name}: {e}")))
}

// ------------------------------------------------------------------------------------------------ tables in

/// The integers in the narrowest type whose max (the missing sentinel) is above them all.
fn put_ints(t: &mut TableWriter<'_>, name: &str, v: &[i64]) -> Result<()> {
    let (lo, hi) = v.iter().filter(|&&x| x != I64_NA).fold((0i64, 0i64), |(a, b), &x| (a.min(x), b.max(x)));
    macro_rules! narrow {
        ($t:ty) => {{
            let w: Vec<$t> = v.iter().map(|&x| if x == I64_NA { <$t>::MAX } else { x as $t }).collect();
            t.col(name, &w)?;
        }};
    }
    if lo >= i8::MIN as i64 && hi < i8::MAX as i64 {
        narrow!(i8)
    } else if lo >= i16::MIN as i64 && hi < i16::MAX as i64 {
        narrow!(i16)
    } else if lo >= i32::MIN as i64 && hi < i32::MAX as i64 {
        narrow!(i32)
    } else {
        t.col(name, v)?;
    }
    Ok(())
}

fn put_uints(t: &mut TableWriter<'_>, name: &str, v: &[u64]) -> Result<()> {
    let hi = v.iter().filter(|&&x| x != U64_NA).max().copied().unwrap_or(0);
    macro_rules! narrow {
        ($t:ty) => {{
            let w: Vec<$t> = v.iter().map(|&x| if x == U64_NA { <$t>::MAX } else { x as $t }).collect();
            t.col(name, &w)?;
        }};
    }
    if hi < u8::MAX as u64 {
        narrow!(u8)
    } else if hi < u16::MAX as u64 {
        narrow!(u16)
    } else if hi < u32::MAX as u64 {
        narrow!(u32)
    } else {
        t.col(name, v)?;
    }
    Ok(())
}

/// Numbers in f32 when their text shows no more than f32 holds: format `num` (6 significant digits) or `fix:d` (d decimals), each
/// value rounded as its text is first; any other format (`sci`, the shortest text) keeps f64. `na`: the missing sentinel's bits.
fn put_floats(t: &mut TableWriter<'_>, name: &str, v: &[f64], fmt: &Fmt, na: Option<u64>) -> Result<()> {
    let round: Option<Box<dyn Fn(f64) -> f64>> = match *fmt {
        Fmt::Num => Some(Box::new(|x: f64| {
            if x == 0.0 || !x.is_finite() {
                return x;
            }
            let m = 10f64.powi(5 - x.abs().log10().floor() as i32);
            if m.is_finite() && m > 0.0 { (x * m).round() / m } else { x }
        })),
        Fmt::Fix(d) => Some(Box::new(move |x: f64| {
            let m = 10f64.powi(d as i32);
            if x.is_finite() { (x * m).round() / m } else { x }
        })),
        _ => None,
    };
    let fits = v.iter().all(|&x| !x.is_finite() || x == 0.0 || (1e-30..1e30).contains(&x.abs()));
    match round.filter(|_| fits) {
        Some(r) => {
            let w: Vec<f32> = v.iter().map(|&x| if na == Some(x.to_bits()) { f32::from_bits(F32_NA) } else { r(x) as f32 }).collect();
            let c = t.f32(name, &w)?;
            if na.is_some() {
                c.missing(F32_NA as u64);
            }
        }
        None => {
            let c = t.f64(name, v)?;
            if let Some(m) = na {
                c.missing(m);
            }
        }
    }
    Ok(())
}

fn put_data(t: &mut TableWriter<'_>, name: &str, d: &ColData, fmt: &Fmt) -> Result<()> {
    match d {
        ColData::Unset(n) => {
            t.bool_opt(name, &vec![None; *n])?;
        }
        ColData::Bool(v) => {
            t.bool_opt(name, &v.iter().map(|&x| (x != BOOL_NA).then_some(x == 1)).collect::<Vec<_>>())?;
        }
        ColData::I64(v) => put_ints(t, name, v)?,
        ColData::U64(v) => put_uints(t, name, v)?,
        ColData::F64(v) => put_floats(t, name, v, fmt, Some(F64_NA))?,
        ColData::F32(v) => {
            t.f32(name, v)?.missing(F32_NA as u64);
        }
        ColData::Str(codes, s) => {
            let dict: Vec<&str> = s.iter().collect();
            if codes.contains(&CODE_NA) || 2 * dict.len() <= codes.len() {
                t.str_codes(name, codes, &dict)?;
            } else {
                t.utf8(name, &codes.iter().map(|&c| dict[c as usize]).collect::<Vec<_>>())?;
            }
        }
        ColData::List(off, child) => {
            match &**child {
                ColData::Unset(_) => t.csr::<u8>(name, off, &[])?,
                ColData::F64(v) => t.csr(name, off, v)?,
                ColData::F32(v) => t.csr(name, off, v)?,
                ColData::I64(v) => t.csr(name, off, v)?,
                ColData::U64(v) => t.csr(name, off, v)?,
                ColData::Bool(v) => t.csr(name, off, v)?,
                ColData::Str(codes, s) => {
                    let dict: Vec<&str> = s.iter().collect();
                    t.csr_strs(name, off, &codes.iter().map(|&c| if c == CODE_NA { "" } else { dict[c as usize] }).collect::<Vec<_>>())?
                }
                ColData::List(..) => return Err(Error::new(format!("column {name}: a list of lists"))),
            };
        }
    }
    Ok(())
}

/// The columns of a `he_rec` table as the table `name`, each with its cells' format.
pub fn put_table(w: &mut Writer, name: &str, section: Option<&str>, cols: &[Column]) -> Result<()> {
    let mut t = w.table(name, section)?;
    for c in cols {
        put_data(&mut t, &c.name, &c.data, &c.fmt)?;
        let spec: &mut ColSpec = t.last_col().ok_or_else(|| Error::new(format!("{name}: column {} not written", c.name)))?;
        spec.fmt = c.fmt.to_string();
    }
    Ok(())
}

/// A table held as columns (`he_rec::Columns`) as the table `name`: each column written from its values as they are (numbers and
/// bools straight from their slices), with its cells' format.
pub fn put_columns(w: &mut Writer, name: &str, section: Option<&str>, t: &impl Columns) -> Result<()> {
    let cols = t.columns();
    he_rec::soa::rows_of(&cols).map_err(|e| Error::new(format!("{name}: {e}")))?;
    let mut tw = w.table(name, section)?;
    for (n, f, c) in &cols {
        match c {
            ColRef::U8(v) => drop(tw.col(n, v)?),
            ColRef::U16(v) => drop(tw.col(n, v)?),
            ColRef::U32(v) => drop(tw.col(n, v)?),
            ColRef::U64(v) => put_uints(&mut tw, n, v)?,
            ColRef::I8(v) => drop(tw.col(n, v)?),
            ColRef::I16(v) => drop(tw.col(n, v)?),
            ColRef::I32(v) => drop(tw.col(n, v)?),
            ColRef::I64(v) => put_ints(&mut tw, n, v)?,
            ColRef::F32(v) => drop(tw.col(n, v)?),
            ColRef::F64(v) => put_floats(&mut tw, n, v, f, None)?,
            ColRef::Bool(v) => drop(tw.bool_opt(n, &v.iter().map(|&b| Some(b)).collect::<Vec<_>>())?),
            ColRef::Str(v) => {
                let distinct = v.iter().collect::<std::collections::HashSet<_>>().len();
                if 2 * distinct <= v.len() {
                    tw.strs(n, v)?;
                } else {
                    tw.utf8(n, v)?;
                }
            }
            ColRef::Data(d) => put_data(&mut tw, n, d, f)?,
        }
        let spec = tw.last_col().ok_or_else(|| Error::new(format!("{name}: column {n} not written")))?;
        spec.fmt = f.to_string();
    }
    Ok(())
}

// ------------------------------------------------------------------------------------------------ tables out

/// The format of a column's cells: its own, else the plain text of its type.
pub fn fmt(c: &Col<'_>) -> Fmt {
    match c.fmt_tag() {
        "" => match c.ty() {
            ColType::F64 | ColType::Q16 | ColType::Nlog10p => Fmt::F64,
            ColType::F32 => Fmt::F32,
            ColType::Bool => Fmt::Bool,
            ColType::Dict | ColType::Utf8 => Fmt::Str,
            ColType::Csr => Fmt::List(Box::new(Fmt::Str)),
            _ => Fmt::Int,
        },
        tag => tag.parse().unwrap_or(Fmt::Str),
    }
}

/// Row `i` of a plain column (a matrix: element `i`).
pub fn val<'a>(c: &Col<'a>, i: usize) -> Val<'a> {
    fn get<T: Pod>(c: &Col<'_>, i: usize) -> Option<T> {
        c.values::<T>().ok().and_then(|v| v.get(i).copied())
    }
    let miss = c.missing();
    macro_rules! uint {
        ($t:ty) => {
            get::<$t>(c, i).map_or(Val::Na, |x| if x.to_u64() == miss { Val::Na } else { Val::U64(x as u64) })
        };
    }
    macro_rules! int {
        ($t:ty) => {
            get::<$t>(c, i).map_or(Val::Na, |x| if x.to_u64() == miss { Val::Na } else { Val::I64(x as i64) })
        };
    }
    match c.ty() {
        ColType::U8 => uint!(u8),
        ColType::U16 => uint!(u16),
        ColType::U32 => uint!(u32),
        ColType::U64 => uint!(u64),
        ColType::I8 => int!(i8),
        ColType::I16 => int!(i16),
        ColType::I32 => int!(i32),
        ColType::I64 => int!(i64),
        ColType::F64 => get::<f64>(c, i).map_or(Val::Na, |x| if miss != 0 && x.to_bits() == miss { Val::Na } else { Val::F64(x) }),
        ColType::F32 => get::<f32>(c, i).map_or(Val::Na, |x| if miss != 0 && x.to_bits() as u64 == miss { Val::Na } else { Val::F32(x) }),
        ColType::Bool => get::<u8>(c, i).map_or(Val::Na, |x| if x as u64 == miss { Val::Na } else { Val::Bool(x == 1) }),
        ColType::Q16 | ColType::Nlog10p => {
            let x = c.num(i);
            if x.is_nan() { Val::Na } else { Val::F64(x) }
        }
        ColType::Dict | ColType::Utf8 => c.str(i).map_or(Val::Na, Val::Str),
        ColType::Csr => match c.csr_row(i) {
            Some((r, ch)) => Val::List(r.map(|k| val(&ch, k)).collect()),
            None => Val::Na,
        },
    }
}

/// The text of a table (its header, then the rows `rows`, all in order when None) in `fmt`, each cell in its column's format.
pub fn render(r: &Reader, table: &str, form: he_rec::table::Format, rows: Option<&[usize]>) -> Result<Vec<u8>> {
    let t = r.table(table)?;
    let cols = t.columns();
    let fmts: Vec<Fmt> = cols.iter().map(fmt).collect();
    let names: Vec<&str> = cols.iter().map(|c| c.name()).collect();
    let mut w = he_rec::table::Writer::with_names(Vec::with_capacity(1 << 16), form, &names).map_err(rec_err)?;
    let n = t.rows() as usize;
    let all: Vec<usize>;
    let rows = match rows {
        Some(r) => r,
        None => {
            all = (0..n).collect();
            &all
        }
    };
    let mut buf = Vec::new();
    for &i in rows {
        w.row_by(|row| {
            for (c, f) in cols.iter().zip(&fmts) {
                buf.clear();
                he_rec::render(f, &val(c, i), &mut buf);
                row.cell(std::str::from_utf8(&buf).unwrap_or(""));
            }
        })
        .map_err(rec_err)?;
    }
    w.into_inner().map_err(rec_err)
}
