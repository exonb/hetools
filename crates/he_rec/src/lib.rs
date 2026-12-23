//! One type, one row: a table row (CSV / TSV), a cell, a binary record, written and read by code that `#[derive(Rec)]` generates
//! from the type's declaration. No serde, no reflection at run time.
//!
//! - A **cell** is one value as text: [`Cell`] writes it, [`FromCell`] reads it. The format belongs to the type: plain numbers as
//!   their shortest round-trip text, [`Num`] with 6 significant digits, [`Fix`] / [`Sci`] with fixed decimals, [`Nums`] / [`Ints`]
//!   `,`-joined, [`List`] `;`-joined, [`Na`] an `Option` written `NA`, [`B01`] / [`PyBool`] the other spellings of a bool. `Option<T>`
//!   is an empty cell when `None`. A unit enum with `#[derive(Rec)]` is a cell (its variant name).
//! - A **record** is a struct of named fields with `#[derive(Rec)]`. Each field is a column (its name, or `#[rec("name")]`), or a
//!   nested record (a group of columns, expanded in place); `#[rec(skip)]` leaves a field out. [`Col`] knows the width and names of
//!   the columns, [`Cols`] writes them, [`ColIn`] sets one column read back. A column missing from a table takes the field's
//!   `Default`; columns the type does not know are ignored.
//! - Rows written by shape: tuples, arrays, slices and `Vec`s of anything [`Cols`] are flattened in order ([`Cols`] only: their width
//!   is known when written, their header is built by the program).
//! - **Binary**: [`Bin`] / [`FromBin`] (`#[derive(Rec)]` writes them too; `#[derive(Bin)]` alone for a cache record that is not a
//!   table row), little-endian fixed-width numbers, `u64` lengths, fields in order, enums as `u32` variant
//!   numbers. Not self-describing: the reader knows the type, the cache file knows its schema version.
//!
//! A `&'static str` (the name of a fixed set) is read back through [`intern`].
//!
//! - **Columns**: a table can be written as columns instead of text ([`table::Sink`]): each cell also stores its value in a typed
//!   column ([`ColData`]) and names its text format ([`Fmt`]); [`render`] makes the cell's text from the stored value, the same
//!   text the cell writes itself. A program keeps its tables as binary columns and writes text only when it exports them.
//!
//! [`table`] reads and writes whole tables; [`fmt`] holds the number formats.

pub mod col;
pub mod dest;
pub mod fmt;
pub mod soa;
pub mod table;

mod bin;
mod cell;

pub use bin::{from_bin, from_bin_in, pad, to_bin, Bin, BinIn, FromBin};
pub use cell::{Fix, Ints, List, Na, Num, Nums, PyBool, Sci, B01};
pub use col::{render, ColData, Column, Fmt, Val};
pub use soa::{elem_fmt, fmt_tag, ColRef, Columns, Elem};
pub use he_rec_derive::{Bin, Rec};

use std::fmt as sfmt;

// ------------------------------------------------------------------------------------------------ error

/// A value that does not read back, or an I/O failure of a table.
#[derive(Debug, Clone, PartialEq)]
pub struct Error(String);

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn msg(m: impl Into<String>) -> Error {
        Error(m.into())
    }
    /// `s` is not a `what`
    pub fn bad(what: &str, s: &[u8]) -> Error {
        Error(format!("not a {what}: {:?}", String::from_utf8_lossy(s)))
    }
    /// the same error with `ctx: ` before it
    pub fn context(self, ctx: impl sfmt::Display) -> Error {
        Error(format!("{ctx}: {}", self.0))
    }
}

impl sfmt::Display for Error {
    fn fmt(&self, f: &mut sfmt::Formatter) -> sfmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        Error(e.to_string())
    }
}

impl From<he_csv::Error> for Error {
    fn from(e: he_csv::Error) -> Error {
        Error(e.to_string())
    }
}

// ------------------------------------------------------------------------------------------------ traits

/// One value written as the text of a cell (appended to `out`), or stored in a column.
pub trait Cell {
    fn put(&self, out: &mut Vec<u8>);
    /// the value into its column (a missing value: [`ColData::missing`])
    fn put_col(&self, c: &mut ColData);
    /// the text format of the type ([`render`] of the stored value = [`Cell::put`])
    fn fmt() -> Fmt
    where
        Self: Sized;
    /// [`Cell::fmt`] of a value (also of an unsized cell: `str`)
    fn fmt_of(&self) -> Fmt;
}

/// One value read from the text of a cell.
pub trait FromCell: Sized {
    fn get(s: &[u8]) -> Result<Self>;
}

/// Something written as a run of cells of a row: a cell, a record, or a tuple / array / slice / `Vec` of them.
pub trait Cols {
    fn put_cols(&self, row: &mut Row);
}

/// A run of cells of fixed width and names: a cell (one column named by its field) or a record (its columns; the field name of a
/// nested record is not used).
pub trait Col: Cols {
    const WIDTH: usize;
    fn names(name: &'static str, out: &mut Vec<&'static str>);
    /// the text formats of the columns, in order
    fn fmts(out: &mut Vec<Fmt>);
}

/// One column of the run read back (`i` < `WIDTH`).
pub trait ColIn {
    fn set_col(&mut self, i: usize, s: &[u8]) -> Result<()>;
}

/// A table row type (`#[derive(Rec)]` on a struct).
pub trait Rec: Col {
    /// its column names in order
    fn header() -> Vec<&'static str>
    where
        Self: Sized,
    {
        let mut v = Vec::with_capacity(Self::WIDTH);
        Self::names("", &mut v);
        v
    }
}

/// A table row type that is read back.
pub trait FromRec: Rec + ColIn + Default {}

/// The column impls of a cell type: `cell_cols!(T)` for a type with `Cell` + `FromCell`, `cell_cols!(write T)` for one written only.
#[macro_export]
macro_rules! cell_cols {
    (write $t:ty) => {
        impl $crate::Cols for $t {
            #[inline]
            fn put_cols(&self, row: &mut $crate::Row) {
                row.cell(self);
            }
        }
        impl $crate::Col for $t {
            const WIDTH: usize = 1;
            fn names(name: &'static str, out: &mut ::std::vec::Vec<&'static str>) {
                out.push(name);
            }
            fn fmts(out: &mut ::std::vec::Vec<$crate::Fmt>) {
                out.push(<$t as $crate::Cell>::fmt());
            }
        }
    };
    ($t:ty) => {
        $crate::cell_cols!(write $t);
        impl $crate::ColIn for $t {
            #[inline]
            fn set_col(&mut self, _: usize, s: &[u8]) -> $crate::Result<()> {
                *self = <$t as $crate::FromCell>::get(s)?;
                Ok(())
            }
        }
    };
}

// ------------------------------------------------------------------------------------------------ names

/// `s` as a `&'static str`, each distinct text kept once. A `&'static str` field is read back through it (binary and cells): in a
/// record it is the name of a fixed set (rules, levels, families), so the kept texts stay few.
pub fn intern(s: &str) -> &'static str {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};
    static T: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
    let mut t = T.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if let Some(x) = t.get(s) {
        return x;
    }
    let x: &'static str = Box::leak(s.into());
    t.insert(x);
    x
}

// ------------------------------------------------------------------------------------------------ row

/// The cells of one row being written: as text (their bytes in one buffer and where each ends), or into the columns of the table
/// ([`Row::columns`]). Reused from row to row.
#[derive(Default, Debug, Clone)]
pub struct Row {
    buf: Vec<u8>,
    ends: Vec<usize>,
    cols: Option<ColRows>,
}

#[derive(Default, Debug, Clone)]
struct ColRows {
    cols: Vec<(Fmt, ColData)>,
    /// the next cell's column
    k: usize,
    rows: usize,
}

impl Row {
    pub fn new() -> Row {
        Row::default()
    }
    /// A row writing into columns: the cells of every row go to the columns in order (the first row makes them).
    pub fn columns() -> Row {
        Row { cols: Some(ColRows::default()), ..Row::default() }
    }
    pub fn is_columns(&self) -> bool {
        self.cols.is_some()
    }
    /// one cell
    #[inline]
    pub fn cell<C: Cell + ?Sized>(&mut self, c: &C) -> &mut Row {
        match &mut self.cols {
            None => {
                c.put(&mut self.buf);
                self.ends.push(self.buf.len());
            }
            Some(r) => {
                if r.k == r.cols.len() {
                    if r.rows > 0 {
                        // wider than the first row: counted, not stored ([`Row::end`] fails)
                        r.k += 1;
                        return self;
                    }
                    r.cols.push((c.fmt_of(), ColData::Unset(r.rows)));
                }
                if let Some(col) = r.cols.get_mut(r.k) {
                    c.put_col(&mut col.1);
                }
                r.k += 1;
            }
        }
        self
    }
    /// a run of cells
    #[inline]
    pub fn cols<C: Cols + ?Sized>(&mut self, c: &C) -> &mut Row {
        c.put_cols(self);
        self
    }
    /// Start a row (text: the cells of the last one dropped).
    pub fn clear(&mut self) {
        self.buf.clear();
        self.ends.clear();
        if let Some(r) = &mut self.cols {
            r.k = 0;
        }
    }
    /// End a row written into columns: it must have the width of the first one.
    pub fn end(&mut self) -> Result<()> {
        if let Some(r) = &mut self.cols {
            if r.k != r.cols.len() {
                return Err(Error::msg(format!("a row of {} cells in a table of {} columns", r.k, r.cols.len())));
            }
            r.rows += 1;
        }
        Ok(())
    }
    /// cells of the row (text)
    pub fn len(&self) -> usize {
        self.ends.len()
    }
    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }
    /// the text of the row's cells
    pub fn fields(&self) -> impl Iterator<Item = &[u8]> + '_ {
        let mut start = 0;
        self.ends.iter().map(move |&e| {
            let f = &self.buf[start..e];
            start = e;
            f
        })
    }
    /// The columns written (rows ended), with their formats.
    pub fn take_columns(&mut self) -> Vec<(Fmt, ColData)> {
        self.cols.as_mut().map(|r| std::mem::take(&mut r.cols)).unwrap_or_default()
    }
}

// ---------- rows by shape

impl<T: Cols + ?Sized> Cols for &T {
    #[inline]
    fn put_cols(&self, row: &mut Row) {
        (**self).put_cols(row)
    }
}

impl<T: Col + ?Sized> Col for &T {
    const WIDTH: usize = T::WIDTH;
    fn names(name: &'static str, out: &mut Vec<&'static str>) {
        T::names(name, out)
    }
    fn fmts(out: &mut Vec<Fmt>) {
        T::fmts(out)
    }
}

impl<T: Cols> Cols for [T] {
    fn put_cols(&self, row: &mut Row) {
        for x in self {
            x.put_cols(row);
        }
    }
}

impl<T: Cols, const N: usize> Cols for [T; N] {
    fn put_cols(&self, row: &mut Row) {
        self.as_slice().put_cols(row)
    }
}

impl<T: Cols> Cols for Vec<T> {
    fn put_cols(&self, row: &mut Row) {
        self.as_slice().put_cols(row)
    }
}

macro_rules! tuple_cols {
    ($($t:ident $i:tt),+) => {
        impl<$($t: Cols),+> Cols for ($($t,)+) {
            fn put_cols(&self, row: &mut Row) {
                $(self.$i.put_cols(row);)+
            }
        }
    };
}
tuple_cols!(A 0);
tuple_cols!(A 0, B 1);
tuple_cols!(A 0, B 1, C 2);
tuple_cols!(A 0, B 1, C 2, D 3);
tuple_cols!(A 0, B 1, C 2, D 3, E 4);
tuple_cols!(A 0, B 1, C 2, D 3, E 4, F 5);
tuple_cols!(A 0, B 1, C 2, D 3, E 4, F 5, G 6);
tuple_cols!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7);
