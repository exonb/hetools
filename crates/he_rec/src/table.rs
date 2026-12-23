//! Whole tables of records: a header of the record's column names (plus extra columns named at run time), one row per value.
//! Reading matches columns by header name in any order; unknown columns are ignored, missing ones keep the field's `Default`.
//!
//! The CSV field rule of a program (`semicolon_fields`): a comma inside a field (a list, a key of several stretches) is written as
//! `;` instead of quoting the field; hesjc sets it at its start, other programs keep RFC 4180 quotes.
use crate::{ColData, Cols, Column, Error, Fmt, FromRec, Rec, Result, Row};
use std::io::{Read, Write};
use std::marker::PhantomData;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Output format of a table file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Format {
    /// RFC 4180 CSV (`.csv` tables), with the program's field rule
    Csv,
    /// tab separated, never quoted (tool formats: rMATS, LeafCutter, MAJIQ, Shiba ...)
    Tsv,
    /// space separated, never quoted (LeafCutter count files)
    Space,
}

static CSV_SEMI: AtomicBool = AtomicBool::new(false);

/// Set the program's CSV field rule once at its start: on = a comma inside a field is written `;`.
pub fn semicolon_fields(on: bool) {
    CSV_SEMI.store(on, Ordering::Relaxed);
}

/// A CSV writer with the program's field rule
pub fn csv_writer() -> he_csv::WriterBuilder {
    let mut b = he_csv::WriterBuilder::new();
    if CSV_SEMI.load(Ordering::Relaxed) {
        b.quote_style(he_csv::QuoteStyle::Semicolon);
    }
    b
}

/// One CSV field written by hand (a line built with `join(",")`), with the program's field rule: `;` for its commas, or quotes
pub fn csv_field(field: &str) -> String {
    let semi = CSV_SEMI.load(Ordering::Relaxed);
    if field.contains('"') || field.contains('\n') || (!semi && field.contains(',')) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else if semi && field.contains(',') {
        field.replace(',', ";")
    } else {
        field.to_string()
    }
}

/// A key or list read back from a table of the program: its `;` are the commas of the key again
pub fn csv_key(field: &str) -> std::borrow::Cow<'_, str> {
    if field.contains(';') && CSV_SEMI.load(Ordering::Relaxed) {
        std::borrow::Cow::Owned(field.replace(';', ","))
    } else {
        std::borrow::Cow::Borrowed(field)
    }
}

impl Format {
    pub fn writer(self) -> he_csv::WriterBuilder {
        let mut b = match self {
            Format::Csv => csv_writer(),
            _ => he_csv::WriterBuilder::new(),
        };
        match self {
            Format::Csv => {}
            Format::Tsv => {
                b.delimiter(b'\t').quote_style(he_csv::QuoteStyle::Never);
            }
            Format::Space => {
                b.delimiter(b' ').quote_style(he_csv::QuoteStyle::Never);
            }
        }
        b
    }

    pub fn reader(self) -> he_csv::ReaderBuilder {
        let mut b = he_csv::ReaderBuilder::new();
        match self {
            Format::Csv => {}
            Format::Tsv => {
                b.delimiter(b'\t').quoting(false);
            }
            Format::Space => {
                b.delimiter(b' ').quoting(false);
            }
        }
        b
    }
}

// ------------------------------------------------------------------------------------------------ writing

/// The column names of row type `T`, nested records expanded.
pub fn header<T: Rec>() -> Vec<String> {
    T::header().into_iter().map(String::from).collect()
}

/// Where the rows of a table go: text lines ([`CsvSink`]) or columns ([`Columns`], or a program's own store of them).
pub trait Sink {
    /// what the finished table gives back
    type Out;
    /// the cells go into columns (else their text is written row by row)
    fn columns(&self) -> bool;
    /// the column names (a text sink writes its header line)
    fn header(&mut self, names: &[&str]) -> Result<()>;
    /// one row of text cells
    fn row(&mut self, row: &Row) -> Result<()>;
    /// the table is complete: its columns (empty for a text sink)
    fn finish(self, cols: Vec<Column>) -> Result<Self::Out>;
}

/// Text lines in a [`Format`]; gives the writer back.
pub struct CsvSink<W: Write> {
    w: he_csv::Writer<W>,
}

impl<W: Write> CsvSink<W> {
    pub fn new(w: W, fmt: Format) -> CsvSink<W> {
        CsvSink { w: fmt.writer().from_writer(w) }
    }
}

impl<W: Write> Sink for CsvSink<W> {
    type Out = W;
    fn columns(&self) -> bool {
        false
    }
    fn header(&mut self, names: &[&str]) -> Result<()> {
        Ok(self.w.write_record(names)?)
    }
    fn row(&mut self, row: &Row) -> Result<()> {
        Ok(self.w.write_record(row.fields())?)
    }
    fn finish(self, _: Vec<Column>) -> Result<W> {
        self.w.into_inner().map_err(|e| Error::msg(format!("table flush: {}", e.error())))
    }
}

/// The columns of the table, in memory.
pub struct Columns;

impl Sink for Columns {
    type Out = Vec<Column>;
    fn columns(&self) -> bool {
        true
    }
    fn header(&mut self, _: &[&str]) -> Result<()> {
        Ok(())
    }
    fn row(&mut self, _: &Row) -> Result<()> {
        Ok(())
    }
    fn finish(self, cols: Vec<Column>) -> Result<Vec<Column>> {
        Ok(cols)
    }
}

/// Rows of one table: every row must have the header's width.
pub struct Writer<S: Sink> {
    s: S,
    row: Row,
    names: Vec<String>,
    /// the formats known from the row type (a table of no rows keeps them)
    fmts: Vec<Fmt>,
}

impl<W: Write> Writer<CsvSink<W>> {
    /// A text table of `T` rows followed by the `extra` columns (e.g. one per sample); writes the header.
    pub fn new<T: Rec>(w: W, fmt: Format, extra: &[String]) -> Result<Self> {
        Writer::to::<T>(CsvSink::new(w, fmt), extra)
    }

    /// A text table whose columns are named at run time; writes the header.
    pub fn with_names(w: W, fmt: Format, names: &[impl AsRef<str>]) -> Result<Self> {
        Writer::to_names(CsvSink::new(w, fmt), names)
    }

    /// Text rows only (the header written elsewhere, or a headerless format such as GTF).
    pub fn rows(w: W, fmt: Format) -> Self {
        Writer { s: CsvSink::new(w, fmt), row: Row::new(), names: Vec::new(), fmts: Vec::new() }
    }
}

impl<S: Sink> Writer<S> {
    /// A table of `T` rows followed by the `extra` columns into `s`.
    pub fn to<T: Rec>(s: S, extra: &[String]) -> Result<Self> {
        let mut fmts = Vec::with_capacity(T::WIDTH);
        T::fmts(&mut fmts);
        let names: Vec<String> = T::header().into_iter().map(String::from).chain(extra.iter().cloned()).collect();
        Writer::start(s, names, fmts)
    }

    /// A table whose columns are named at run time (rows of any [`Cols`]: tuples, arrays, `Vec`s of cells and records) into `s`.
    pub fn to_names(s: S, names: &[impl AsRef<str>]) -> Result<Self> {
        Writer::start(s, names.iter().map(|n| n.as_ref().to_string()).collect(), Vec::new())
    }

    fn start(mut s: S, names: Vec<String>, fmts: Vec<Fmt>) -> Result<Self> {
        s.header(&names.iter().map(String::as_str).collect::<Vec<_>>())?;
        let row = if s.columns() { Row::columns() } else { Row::new() };
        Ok(Writer { s, row, names, fmts })
    }

    pub fn row<T: Cols + ?Sized>(&mut self, r: &T) -> Result<()> {
        self.row.clear();
        r.put_cols(&mut self.row);
        self.end_row()
    }

    /// a row followed by its extra columns
    pub fn row_with<T: Cols + ?Sized, X: Cols + ?Sized>(&mut self, r: &T, extra: &X) -> Result<()> {
        self.row.clear();
        r.put_cols(&mut self.row);
        extra.put_cols(&mut self.row);
        self.end_row()
    }

    /// a row built cell by cell
    pub fn row_by(&mut self, f: impl FnOnce(&mut Row)) -> Result<()> {
        self.row.clear();
        f(&mut self.row);
        self.end_row()
    }

    fn end_row(&mut self) -> Result<()> {
        if self.row.is_columns() {
            self.row.end()
        } else {
            self.s.row(&self.row)
        }
    }

    /// The table is complete: the sink's result (a text sink: its writer, flushed).
    pub fn into_inner(mut self) -> Result<S::Out> {
        if !self.row.is_columns() {
            return self.s.finish(Vec::new());
        }
        let data = self.row.take_columns();
        if !data.is_empty() && data.len() != self.names.len() {
            return Err(Error::msg(format!("rows of {} columns under a header of {}", data.len(), self.names.len())));
        }
        let mut data = data.into_iter();
        let fmts = self.fmts;
        // the format of the row type where known; a table of no rows: its columns typed by it (else text)
        let cols = (self.names.into_iter().enumerate())
            .map(|(k, name)| {
                let (f, data) = data.next().unwrap_or((Fmt::Str, ColData::Unset(0)));
                Column { name, fmt: fmts.get(k).cloned().unwrap_or(f), data }
            })
            .collect();
        self.s.finish(cols)
    }
}

/// The header line of `T` (+ extra columns) in `fmt`, for files whose rows are written elsewhere.
pub fn header_line<T: Rec>(fmt: Format, extra: &[String]) -> Result<Vec<u8>> {
    Writer::new::<T>(Vec::new(), fmt, extra)?.into_inner()
}

/// One row as a line with its newline.
pub fn to_line<T: Cols + ?Sized>(fmt: Format, r: &T) -> Result<Vec<u8>> {
    let mut w = Writer::rows(Vec::with_capacity(512), fmt);
    w.row(r)?;
    w.into_inner()
}

/// Write a whole table of `T` rows.
pub fn write_all<T: Rec, W: Write>(w: W, fmt: Format, rows: &[T]) -> Result<W> {
    let mut t = Writer::new::<T>(w, fmt, &[])?;
    for r in rows {
        t.row(r)?;
    }
    t.into_inner()
}

// ------------------------------------------------------------------------------------------------ reading

/// Where the columns of a table go in `T`: from its header (by name), or by position.
pub struct Layout<T> {
    /// column of the table -> column of `T`
    map: Vec<Option<usize>>,
    names: Vec<&'static str>,
    _t: PhantomData<fn() -> T>,
}

impl<T: FromRec> Layout<T> {
    /// columns matched by header name
    pub fn of<I: IntoIterator>(header: I) -> Layout<T>
    where
        I::Item: AsRef<[u8]>,
    {
        let names = T::header();
        let map = header.into_iter().map(|h| names.iter().position(|n| n.as_bytes() == h.as_ref())).collect();
        Layout { map, names, _t: PhantomData }
    }

    /// the first `T::WIDTH` columns are `T`'s in order (a headerless table)
    pub fn positional() -> Layout<T> {
        Layout { map: (0..T::WIDTH).map(Some).collect(), names: T::header(), _t: PhantomData }
    }

    /// the names of `T`'s columns the table does not have
    pub fn missing(&self) -> Vec<&'static str> {
        (0..self.names.len()).filter(|i| !self.map.contains(&Some(*i))).map(|i| self.names[i]).collect()
    }

    /// One row of the table as a `T`
    pub fn read<'a>(&self, fields: impl IntoIterator<Item = &'a [u8]>) -> Result<T> {
        let mut v = T::default();
        for (f, &to) in fields.into_iter().zip(&self.map) {
            if let Some(i) = to {
                v.set_col(i, f).map_err(|e| e.context(format_args!("column {}", self.names[i])))?;
            }
        }
        Ok(v)
    }
}

/// Each row of a table as a `T`, in order.
pub fn for_each<T: FromRec, R: Read>(r: R, fmt: Format, mut f: impl FnMut(T) -> Result<()>) -> Result<()> {
    let mut rd = fmt.reader().from_reader(r);
    let head: Vec<Vec<u8>> = rd.headers()?.iter().map(|s| s.as_bytes().to_vec()).collect();
    let lay = Layout::<T>::of(&head);
    let mut rec = he_csv::ByteRecord::new();
    while rd.read_byte_record(&mut rec)? {
        let v = lay.read(rec.iter()).map_err(|e| e.context(format_args!("table line {}", rec.line())))?;
        f(v)?;
    }
    Ok(())
}

/// Read a whole table into `T` rows.
pub fn read_all<T: FromRec, R: Read>(r: R, fmt: Format) -> Result<Vec<T>> {
    let mut out = Vec::new();
    for_each(r, fmt, |v| {
        out.push(v);
        Ok(())
    })?;
    Ok(out)
}

/// Read a table file (`.gz` transparently).
pub fn read_path<T: FromRec>(path: &Path, fmt: Format) -> Result<Vec<T>> {
    let rd = he_zip::open(path).map_err(|e| Error::msg(format!("open {}: {e}", path.display())))?;
    read_all(rd, fmt).map_err(|e| e.context(format_args!("read {}", path.display())))
}

/// The text of a table held as columns ([`crate::Columns`]): its header and rows in `fmt`, each cell in its column's format.
pub fn columns_text<W: Write>(w: W, fmt: Format, t: &impl crate::Columns) -> Result<W> {
    let cols = t.columns();
    let n = crate::soa::rows_of(&cols)?;
    let names: Vec<&str> = cols.iter().map(|c| c.0).collect();
    let mut tw = Writer::with_names(w, fmt, &names)?;
    let mut buf = Vec::new();
    for i in 0..n {
        tw.row_by(|row| {
            for (_, f, c) in &cols {
                buf.clear();
                crate::render(f, &c.val(i), &mut buf);
                row.cell(std::str::from_utf8(&buf).unwrap_or(""));
            }
        })?;
    }
    tw.into_inner()
}
