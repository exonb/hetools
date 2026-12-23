//! Tables held as columns: a struct whose fields are columns (`#[derive(Rec)] #[rec(columns)]`, [`Columns`]) is written column by
//! column, each borrowed as it is ([`ColRef`]) — no rows are made. The same struct is a binary record (`Bin`), so a program keeps
//! one type for its state and its table.
use crate::col::{ColData, Fmt, Val};
use crate::{Cell, Error, Result};

/// One column's values, borrowed where the element type is stored as it is (numbers, bools), else gathered once.
pub enum ColRef<'a> {
    U8(&'a [u8]),
    U16(&'a [u16]),
    U32(&'a [u32]),
    U64(&'a [u64]),
    I8(&'a [i8]),
    I16(&'a [i16]),
    I32(&'a [i32]),
    I64(&'a [i64]),
    F32(&'a [f32]),
    F64(&'a [f64]),
    Bool(&'a [bool]),
    Str(Vec<&'a str>),
    /// any other cell, through its column form
    Data(ColData),
}

impl ColRef<'_> {
    pub fn len(&self) -> usize {
        match self {
            ColRef::U8(v) => v.len(),
            ColRef::U16(v) => v.len(),
            ColRef::U32(v) => v.len(),
            ColRef::U64(v) => v.len(),
            ColRef::I8(v) => v.len(),
            ColRef::I16(v) => v.len(),
            ColRef::I32(v) => v.len(),
            ColRef::I64(v) => v.len(),
            ColRef::F32(v) => v.len(),
            ColRef::F64(v) => v.len(),
            ColRef::Bool(v) => v.len(),
            ColRef::Str(v) => v.len(),
            ColRef::Data(d) => d.rows(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// row `i`
    pub fn val(&self, i: usize) -> Val<'_> {
        match self {
            ColRef::U8(v) => Val::U64(v[i] as u64),
            ColRef::U16(v) => Val::U64(v[i] as u64),
            ColRef::U32(v) => Val::U64(v[i] as u64),
            ColRef::U64(v) => Val::U64(v[i]),
            ColRef::I8(v) => Val::I64(v[i] as i64),
            ColRef::I16(v) => Val::I64(v[i] as i64),
            ColRef::I32(v) => Val::I64(v[i] as i64),
            ColRef::I64(v) => Val::I64(v[i]),
            ColRef::F32(v) => Val::F32(v[i]),
            ColRef::F64(v) => Val::F64(v[i]),
            ColRef::Bool(v) => Val::Bool(v[i]),
            ColRef::Str(v) => Val::Str(v[i]),
            ColRef::Data(d) => d.val(i),
        }
    }
}

/// An element type of a column.
pub trait Elem: Sized {
    /// the format of its cells
    fn fmt() -> Fmt;
    fn col_ref(v: &[Self]) -> ColRef<'_>;
}

macro_rules! elem_slice {
    ($($t:ty => $c:ident, $f:expr;)*) => {$(
        impl Elem for $t {
            fn fmt() -> Fmt {
                $f
            }
            fn col_ref(v: &[Self]) -> ColRef<'_> {
                ColRef::$c(v)
            }
        }
    )*};
}
elem_slice! {
    u8 => U8, Fmt::Int; u16 => U16, Fmt::Int; u32 => U32, Fmt::Int; u64 => U64, Fmt::Int;
    i8 => I8, Fmt::Int; i16 => I16, Fmt::Int; i32 => I32, Fmt::Int; i64 => I64, Fmt::Int;
    f32 => F32, Fmt::F32; f64 => F64, Fmt::F64; bool => Bool, Fmt::Bool;
}

macro_rules! elem_str {
    ($($t:ty),*) => {$(
        impl Elem for $t {
            fn fmt() -> Fmt {
                Fmt::Str
            }
            fn col_ref(v: &[Self]) -> ColRef<'_> {
                ColRef::Str(v.iter().map(|s| &**s).collect())
            }
        }
    )*};
}
elem_str!(String, &'static str, Box<str>, std::sync::Arc<str>);

/// `Elem` for cell types through their column form (`Cell::put_col`): `elem_cells!(MyEnum)`, `elem_cells!(for [const D: usize] Fix<D>)`
#[macro_export]
macro_rules! elem_cells {
    (for [$($g:tt)*] $t:ty) => {
        impl<$($g)*> $crate::Elem for $t {
            fn fmt() -> $crate::Fmt {
                <$t as $crate::Cell>::fmt()
            }
            fn col_ref(v: &[Self]) -> $crate::ColRef<'_> {
                $crate::soa::gather(v)
            }
        }
    };
    ($t:ty) => {
        impl $crate::Elem for $t {
            fn fmt() -> $crate::Fmt {
                <$t as $crate::Cell>::fmt()
            }
            fn col_ref(v: &[Self]) -> $crate::ColRef<'_> {
                $crate::soa::gather(v)
            }
        }
    };
}

/// the column form of cells, gathered
pub fn gather<T: Cell>(v: &[T]) -> ColRef<'_> {
    let mut d = ColData::Unset(0);
    for x in v {
        x.put_col(&mut d);
    }
    if let ColData::Unset(n) = &mut d {
        *n = v.len();
    }
    ColRef::Data(d)
}

elem_cells!(usize);
elem_cells!(isize);
elem_cells!(char);
elem_cells!(crate::Num);
elem_cells!(for [const D: usize] crate::Fix<D>);
elem_cells!(for [const D: usize] crate::Sci<D>);
elem_cells!(crate::Nums);
elem_cells!(crate::Ints);
elem_cells!(crate::B01);
elem_cells!(crate::PyBool);
elem_cells!(for [T: Cell + crate::FromCell] crate::List<T>);
elem_cells!(for [T: Cell + crate::FromCell] crate::Na<T>);
elem_cells!(for [T: Cell + crate::FromCell] Option<T>);

/// A table held as columns.
pub trait Columns {
    /// every column: its name, its cells' format, its values (all of one length)
    fn columns(&self) -> Vec<(&'static str, Fmt, ColRef<'_>)>;
}

/// the format of a column of `T` (derive helper)
pub fn elem_fmt<T: Elem>(_: &[T]) -> Fmt {
    T::fmt()
}

/// a format written as a tag in `#[rec(fmt = "..")]` (derive helper; a wrong tag is a bug of the declaration)
pub fn fmt_tag(tag: &str) -> Fmt {
    tag.parse().unwrap_or_else(|e| panic!("he_rec: #[rec(fmt = {tag:?})]: {e}"))
}

/// The rows of `cols` (the length of every column, checked).
pub fn rows_of(cols: &[(&'static str, Fmt, ColRef<'_>)]) -> Result<usize> {
    let n = cols.first().map_or(0, |c| c.2.len());
    match cols.iter().find(|c| c.2.len() != n) {
        Some(c) => Err(Error::msg(format!("column {} has {} rows, the first {n}", c.0, c.2.len()))),
        None => Ok(n),
    }
}
