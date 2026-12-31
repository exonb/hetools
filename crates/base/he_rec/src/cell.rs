//! The cells: plain Rust values and their formats. Each writes its text ([`Cell::put`]) and stores its value in a
//! column ([`Cell::put_col`]) under a format ([`Cell::fmt`]) whose [`crate::render`] is that same text.
use crate::{cell_cols, fmt as nf, Cell, ColData, Col, ColIn, Cols, Error, Fmt, FromCell, Result, Row};
use std::fmt;
use std::io::Write;
use std::rc::Rc;
use std::str::FromStr;
use std::sync::Arc;

fn utf8<'a>(s: &'a [u8], what: &str) -> Result<&'a str> {
    std::str::from_utf8(s).map_err(|_| Error::bad(what, s))
}

fn is_na(s: &[u8]) -> bool {
    s.is_empty() || s == b"NA"
}

fn parse_f64(s: &str) -> std::result::Result<f64, String> {
    if s.is_empty() || s == "NA" {
        Ok(f64::NAN)
    } else {
        s.parse::<f64>().map_err(|e| format!("{s:?}: {e}"))
    }
}

/// the format methods of a sized cell
macro_rules! fmt_is {
    ($f:expr) => {
        fn fmt() -> Fmt {
            $f
        }
        fn fmt_of(&self) -> Fmt {
            $f
        }
    };
}

// ------------------------------------------------------------------------------------------------ plain values

macro_rules! int_cell {
    ($as:ident; $($t:ty),*) => {$(
        impl Cell for $t {
            #[inline]
            fn put(&self, out: &mut Vec<u8>) {
                let _ = write!(out, "{self}");
            }
            #[inline]
            fn put_col(&self, c: &mut ColData) {
                c.$as(*self as _);
            }
            fmt_is!(Fmt::Int);
        }
        impl FromCell for $t {
            fn get(s: &[u8]) -> Result<Self> {
                let t = utf8(s, stringify!($t))?;
                match t.strip_prefix("0x") {
                    Some(h) => <$t>::from_str_radix(h, 16),
                    None => t.parse::<$t>(),
                }
                .map_err(|_| Error::bad(stringify!($t), s))
            }
        }
        cell_cols!($t);
    )*};
}
int_cell!(i64; i8, i16, i32, i64, i128, isize);
int_cell!(u64; u8, u16, u32, u64, u128, usize);

impl Cell for f64 {
    #[inline]
    fn put(&self, out: &mut Vec<u8>) {
        nf::put_f64(*self, out)
    }
    #[inline]
    fn put_col(&self, c: &mut ColData) {
        c.f64(*self)
    }
    fmt_is!(Fmt::F64);
}
impl FromCell for f64 {
    fn get(s: &[u8]) -> Result<Self> {
        utf8(s, "f64")?.parse().map_err(|_| Error::bad("f64", s))
    }
}
cell_cols!(f64);

impl Cell for f32 {
    #[inline]
    fn put(&self, out: &mut Vec<u8>) {
        nf::put_f32(*self, out)
    }
    #[inline]
    fn put_col(&self, c: &mut ColData) {
        c.f32(*self)
    }
    fmt_is!(Fmt::F32);
}
impl FromCell for f32 {
    fn get(s: &[u8]) -> Result<Self> {
        utf8(s, "f32")?.parse().map_err(|_| Error::bad("f32", s))
    }
}
cell_cols!(f32);

/// `true` / `false` (see [`B01`], [`PyBool`] for the other spellings)
impl Cell for bool {
    fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(if *self { b"true" } else { b"false" })
    }
    fn put_col(&self, c: &mut ColData) {
        c.bool(*self)
    }
    fmt_is!(Fmt::Bool);
}
impl FromCell for bool {
    fn get(s: &[u8]) -> Result<Self> {
        match s {
            b"true" => Ok(true),
            b"false" => Ok(false),
            _ => Err(Error::bad("bool", s)),
        }
    }
}
cell_cols!(bool);

impl Cell for char {
    fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(self.encode_utf8(&mut [0; 4]).as_bytes())
    }
    fn put_col(&self, c: &mut ColData) {
        c.str(self.encode_utf8(&mut [0; 4]))
    }
    fmt_is!(Fmt::Str);
}
impl FromCell for char {
    fn get(s: &[u8]) -> Result<Self> {
        let mut c = utf8(s, "char")?.chars();
        match (c.next(), c.next()) {
            (Some(ch), None) => Ok(ch),
            _ => Err(Error::bad("single character", s)),
        }
    }
}
cell_cols!(char);

impl Cell for str {
    #[inline]
    fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(self.as_bytes())
    }
    #[inline]
    fn put_col(&self, c: &mut ColData) {
        c.str(self)
    }
    fn fmt_of(&self) -> Fmt {
        Fmt::Str
    }
}
impl Cols for str {
    #[inline]
    fn put_cols(&self, row: &mut Row) {
        row.cell(self);
    }
}

/// a name of a fixed set, kept once ([`crate::intern`])
impl FromCell for &'static str {
    fn get(s: &[u8]) -> Result<Self> {
        Ok(crate::intern(utf8(s, "UTF-8 text")?))
    }
}
impl ColIn for &'static str {
    fn set_col(&mut self, _: usize, s: &[u8]) -> Result<()> {
        *self = <&'static str as FromCell>::get(s)?;
        Ok(())
    }
}

macro_rules! text_cell {
    ($($t:ty),*) => {$(
        impl Cell for $t {
            #[inline]
            fn put(&self, out: &mut Vec<u8>) {
                out.extend_from_slice(self.as_bytes())
            }
            #[inline]
            fn put_col(&self, c: &mut ColData) {
                c.str(self)
            }
            fmt_is!(Fmt::Str);
        }
        impl FromCell for $t {
            fn get(s: &[u8]) -> Result<Self> {
                Ok(utf8(s, "UTF-8 text")?.into())
            }
        }
        cell_cols!($t);
    )*};
}
text_cell!(String, Box<str>, Arc<str>, Rc<str>);

/// `None` is an empty cell
impl<T: Cell> Cell for Option<T> {
    fn put(&self, out: &mut Vec<u8>) {
        if let Some(x) = self {
            x.put(out)
        }
    }
    fn put_col(&self, c: &mut ColData) {
        match self {
            Some(x) => x.put_col(c),
            None => c.missing(),
        }
    }
    fmt_is!(Fmt::Opt(Box::new(T::fmt())));
}
impl<T: FromCell> FromCell for Option<T> {
    fn get(s: &[u8]) -> Result<Self> {
        if s.is_empty() {
            Ok(None)
        } else {
            T::get(s).map(Some)
        }
    }
}

// ------------------------------------------------------------------------------------------------ the family's formats

/// A number with 6 significant digits; non-finite is `NA`. Default: NaN (`NA`).
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct Num(pub f64);

/// A number with `D` decimals; non-finite is `NA`. Default: NaN (`NA`).
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct Fix<const D: usize>(pub f64);

/// A number in scientific notation with `D` decimals (`1.2345e-6`); non-finite is `NA`. Default: NaN (`NA`).
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct Sci<const D: usize>(pub f64);

impl Default for Num {
    fn default() -> Self {
        Num(f64::NAN)
    }
}
impl<const D: usize> Default for Fix<D> {
    fn default() -> Self {
        Fix(f64::NAN)
    }
}
impl<const D: usize> Default for Sci<D> {
    fn default() -> Self {
        Sci(f64::NAN)
    }
}

impl fmt::Display for Num {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&nf::num(self.0))
    }
}
impl<const D: usize> fmt::Display for Fix<D> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if self.0.is_finite() {
            write!(f, "{:.*}", D, self.0)
        } else {
            f.write_str("NA")
        }
    }
}
impl<const D: usize> fmt::Display for Sci<D> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if self.0.is_finite() {
            write!(f, "{:.*e}", D, self.0)
        } else {
            f.write_str("NA")
        }
    }
}

impl FromStr for Num {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, String> {
        parse_f64(s).map(Num)
    }
}
impl<const D: usize> FromStr for Fix<D> {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, String> {
        parse_f64(s).map(Fix)
    }
}
impl<const D: usize> FromStr for Sci<D> {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, String> {
        parse_f64(s).map(Sci)
    }
}

/// the column impls of a cell of the family (generic ones included)
macro_rules! family_cols {
    ([$($g:tt)*] $t:ty) => {
        impl<$($g)*> Cols for $t {
            #[inline]
            fn put_cols(&self, row: &mut Row) {
                row.cell(self);
            }
        }
        impl<$($g)*> Col for $t {
            const WIDTH: usize = 1;
            fn names(name: &'static str, out: &mut Vec<&'static str>) {
                out.push(name);
            }
            fn fmts(out: &mut Vec<Fmt>) {
                out.push(<$t as Cell>::fmt());
            }
        }
        impl<$($g)*> ColIn for $t {
            fn set_col(&mut self, _: usize, s: &[u8]) -> Result<()> {
                *self = <$t as FromCell>::get(s)?;
                Ok(())
            }
        }
    };
}

/// a number cell: written by its `Display`, read by its `FromStr`, stored as f64
macro_rules! number_cell {
    ([$($g:tt)*] $t:ty, $f:expr) => {
        impl<$($g)*> Cell for $t {
            fn put(&self, out: &mut Vec<u8>) {
                let _ = write!(out, "{self}");
            }
            #[inline]
            fn put_col(&self, c: &mut ColData) {
                c.f64(self.0)
            }
            fmt_is!($f);
        }
        impl<$($g)*> FromCell for $t {
            fn get(s: &[u8]) -> Result<Self> {
                utf8(s, stringify!($t))?.parse().map_err(|e: String| Error::msg(e))
            }
        }
        family_cols!([$($g)*] $t);
    };
}
number_cell!([] Num, Fmt::Num);
number_cell!([const D: usize] Fix<D>, Fmt::Fix(D as u8));
number_cell!([const D: usize] Sci<D>, Fmt::Sci(D as u8));

/// Numbers ([`Num`] format) joined with `,` (per-sample values in one cell); empty is an empty cell.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Nums(pub Vec<f64>);

impl Cell for Nums {
    fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(nf::nums(&self.0).as_bytes())
    }
    fn put_col(&self, c: &mut ColData) {
        c.list(|k| self.0.iter().for_each(|&x| k.f64(x)))
    }
    fmt_is!(Fmt::Nums);
}
impl FromCell for Nums {
    fn get(s: &[u8]) -> Result<Self> {
        if s.is_empty() {
            return Ok(Nums(Vec::new()));
        }
        utf8(s, "numbers")?.split(',').map(parse_f64).collect::<std::result::Result<_, _>>().map(Nums).map_err(Error::msg)
    }
}
family_cols!([] Nums);

/// Integers joined with `,` (rMATS count lists); reads `1.0` as 1 and skips empty items.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ints(pub Vec<i64>);

impl Cell for Ints {
    fn put(&self, out: &mut Vec<u8>) {
        for (i, x) in self.0.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            let _ = write!(out, "{x}");
        }
    }
    fn put_col(&self, c: &mut ColData) {
        c.list(|k| self.0.iter().for_each(|&x| k.i64(x)))
    }
    fmt_is!(Fmt::Ints);
}
impl FromCell for Ints {
    fn get(s: &[u8]) -> Result<Self> {
        utf8(s, "integers")?
            .split(',')
            .filter(|x| !x.is_empty())
            .map(|x| x.trim().parse::<i64>().or_else(|_| x.trim().parse::<f64>().map(|v| v as i64)).map_err(|_| Error::msg(format!("bad count value {x:?}"))))
            .collect::<Result<_>>()
            .map(Ints)
    }
}
family_cols!([] Ints);

/// Items (cells) joined with `;`; an empty list is `NA`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct List<T>(pub Vec<T>);

impl<T: Cell> Cell for List<T> {
    fn put(&self, out: &mut Vec<u8>) {
        if self.0.is_empty() {
            return out.extend_from_slice(b"NA");
        }
        for (i, x) in self.0.iter().enumerate() {
            if i > 0 {
                out.push(b';');
            }
            x.put(out);
        }
    }
    fn put_col(&self, c: &mut ColData) {
        c.list(|k| self.0.iter().for_each(|x| x.put_col(k)))
    }
    fmt_is!(Fmt::List(Box::new(T::fmt())));
}
impl<T: FromCell> FromCell for List<T> {
    fn get(s: &[u8]) -> Result<Self> {
        if is_na(s) {
            return Ok(List(Vec::new()));
        }
        s.split(|&b| b == b';').map(T::get).collect::<Result<_>>().map(List)
    }
}
impl<T> FromIterator<T> for List<T> {
    fn from_iter<I: IntoIterator<Item = T>>(it: I) -> Self {
        List(it.into_iter().collect())
    }
}
family_cols!([T: Cell + FromCell] List<T>);

/// An `Option` written `NA` when `None`; reads an empty cell as `None` too.
#[derive(Clone, Copy, Debug, Default, PartialEq, PartialOrd, Eq, Ord, Hash)]
pub struct Na<T>(pub Option<T>);

impl<T> From<Option<T>> for Na<T> {
    fn from(v: Option<T>) -> Self {
        Na(v)
    }
}
impl<T> std::ops::Deref for Na<T> {
    type Target = Option<T>;
    fn deref(&self) -> &Option<T> {
        &self.0
    }
}
impl<T> std::ops::DerefMut for Na<T> {
    fn deref_mut(&mut self) -> &mut Option<T> {
        &mut self.0
    }
}
impl<T: Cell> Cell for Na<T> {
    fn put(&self, out: &mut Vec<u8>) {
        match &self.0 {
            Some(x) => x.put(out),
            None => out.extend_from_slice(b"NA"),
        }
    }
    fn put_col(&self, c: &mut ColData) {
        match &self.0 {
            Some(x) => x.put_col(c),
            None => c.missing(),
        }
    }
    fmt_is!(Fmt::Na(Box::new(T::fmt())));
}
impl<T: FromCell> FromCell for Na<T> {
    fn get(s: &[u8]) -> Result<Self> {
        if is_na(s) {
            Ok(Na(None))
        } else {
            T::get(s).map(|x| Na(Some(x)))
        }
    }
}
family_cols!([T: Cell + FromCell] Na<T>);

/// A bool written `0` / `1`; reads `1 true TRUE` / `0 false FALSE`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct B01(pub bool);

/// A bool written `True` / `False` (Python tool formats); reads `True true 1` / `False false 0`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PyBool(pub bool);

impl Cell for B01 {
    fn put(&self, out: &mut Vec<u8>) {
        out.push(if self.0 { b'1' } else { b'0' })
    }
    fn put_col(&self, c: &mut ColData) {
        c.bool(self.0)
    }
    fmt_is!(Fmt::B01);
}
impl FromCell for B01 {
    fn get(s: &[u8]) -> Result<Self> {
        match s {
            b"1" | b"true" | b"TRUE" => Ok(B01(true)),
            b"0" | b"false" | b"FALSE" => Ok(B01(false)),
            x => Err(Error::bad("0/1 flag", x)),
        }
    }
}
family_cols!([] B01);

impl Cell for PyBool {
    fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(if self.0 { b"True" } else { b"False" })
    }
    fn put_col(&self, c: &mut ColData) {
        c.bool(self.0)
    }
    fmt_is!(Fmt::PyBool);
}
impl FromCell for PyBool {
    fn get(s: &[u8]) -> Result<Self> {
        match s {
            b"True" | b"true" | b"1" => Ok(PyBool(true)),
            b"False" | b"false" | b"0" => Ok(PyBool(false)),
            x => Err(Error::bad("bool", x)),
        }
    }
}
family_cols!([] PyBool);

family_cols!([T: Cell + FromCell] Option<T>);
