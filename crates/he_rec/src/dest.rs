//! Where the tables of a program go: a folder of text files ([`Files`]) or a store of its own (a type that implements [`Dest`]). A
//! writer of tables takes `&impl Dest` and a path, and knows neither.
use crate::table::{CsvSink, Format, Sink, Writer};
use crate::{Bin, Column, Error, FromBin, FromCell, Rec, Result, Row};
use std::io::Write;
use std::path::{Path, PathBuf};

/// How the exported text of a table starts : a store of columns keeps the head beside them.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Head {
    /// the column names (code: empty)
    #[default]
    Names,
    /// no header line (GTF ...; `-`)
    None,
    /// this line in place of the column names (`line:<text>`)
    Line(String),
    /// these lines before the column names (comments; `before:<text>`)
    Before(String),
    /// these lines after the last row (`after:<text>`; `model/design.csv`'s formula and tests)
    After(String),
}

impl Head {
    pub fn code(&self) -> String {
        match self {
            Head::Names => String::new(),
            Head::None => "-".into(),
            Head::Line(t) => format!("line:{t}"),
            Head::Before(t) => format!("before:{t}"),
            Head::After(t) => format!("after:{t}"),
        }
    }
    pub fn of(code: &str) -> Head {
        match code {
            "" => Head::Names,
            "-" => Head::None,
            c => match (c.strip_prefix("line:"), c.strip_prefix("before:"), c.strip_prefix("after:")) {
                (Some(t), _, _) => Head::Line(t.into()),
                (_, Some(t), _) => Head::Before(t.into()),
                (_, _, Some(t)) => Head::After(t.into()),
                _ => Head::Names,
            },
        }
    }
    /// `text`, a table's text whose first line is its column names, started as this head says
    pub fn apply(&self, mut text: Vec<u8>) -> Vec<u8> {
        let rest = |t: &[u8]| t.iter().position(|&b| b == b'\n').map_or(t.len(), |i| i + 1);
        match self {
            Head::Names => text,
            Head::None => text.split_off(rest(&text)),
            Head::Line(l) => {
                let mut out = l.trim_end_matches('\n').as_bytes().to_vec();
                out.push(b'\n');
                out.extend_from_slice(&text[rest(&text)..]);
                out
            }
            Head::Before(b) => {
                let mut out = b.trim_end_matches('\n').as_bytes().to_vec();
                out.push(b'\n');
                out.append(&mut text);
                out
            }
            Head::After(b) => {
                text.extend_from_slice(b.trim_end_matches('\n').as_bytes());
                text.push(b'\n');
                text
            }
        }
    }
}

impl crate::Cell for Head {
    fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(self.code().as_bytes())
    }
    fn put_col(&self, c: &mut crate::ColData) {
        c.str(&self.code())
    }
    fn fmt() -> crate::Fmt {
        crate::Fmt::Str
    }
    fn fmt_of(&self) -> crate::Fmt {
        crate::Fmt::Str
    }
}
impl FromCell for Head {
    fn get(s: &[u8]) -> crate::Result<Head> {
        std::str::from_utf8(s).map(Head::of).map_err(|_| crate::Error::bad("Head", s))
    }
}
crate::cell_cols!(Head);
crate::elem_cells!(Head);
impl Bin for Head {
    fn put_bin(&self, out: &mut Vec<u8>) {
        self.code().put_bin(out)
    }
}
impl FromBin for Head {
    fn get_bin(b: &mut crate::BinIn<'_>) -> crate::Result<Head> {
        String::get_bin(b).map(|s| Head::of(&s))
    }
}

/// The text form of a table: its format and how it starts (`Format::Csv` converts to the plain one).
#[derive(Clone, Debug)]
pub struct Text {
    pub fmt: Format,
    pub head: Head,
}

impl From<Format> for Text {
    fn from(fmt: Format) -> Text {
        Text { fmt, head: Head::Names }
    }
}

/// `fmt` started by `head`
pub fn text(fmt: Format, head: Head) -> Text {
    Text { fmt, head }
}

/// Where tables go.
pub trait Dest {
    type Sink: Sink<Out = ()>;
    /// The table `path`: give it to [`Writer::to_names`] or [`Writer::to`] and finish with `into_inner`.
    fn table(&self, path: &Path, out: impl Into<Text>) -> Result<Self::Sink>;
    /// The rows `rows` as the table `path`, in one call.
    fn rows<T: Rec>(&self, path: &Path, out: impl Into<Text>, rows: &[T]) -> Result<()> {
        let mut w = Writer::to::<T>(self.table(path, out)?, &[])?;
        for r in rows {
            w.row(r)?;
        }
        w.into_inner()
    }
}

/// Text files at the paths the writers give (gzip for a `.gz` name; missing folders are made).
#[derive(Clone, Copy, Debug, Default)]
pub struct Files;

/// One text file of [`Files`].
pub struct FileSink {
    path: PathBuf,
    head: Head,
    text: CsvSink<Vec<u8>>,
}

impl Dest for Files {
    type Sink = FileSink;
    fn table(&self, path: &Path, out: impl Into<Text>) -> Result<FileSink> {
        let Text { fmt, head } = out.into();
        Ok(FileSink { path: path.to_path_buf(), head, text: CsvSink::new(Vec::with_capacity(1 << 16), fmt) })
    }
}

impl Sink for FileSink {
    type Out = ();
    fn columns(&self) -> bool {
        false
    }
    fn header(&mut self, names: &[&str]) -> Result<()> {
        self.text.header(names)
    }
    fn row(&mut self, row: &Row) -> Result<()> {
        self.text.row(row)
    }
    fn finish(self, _: Vec<Column>) -> Result<()> {
        write_file(&self.path, &self.head.apply(self.text.finish(Vec::new())?))
    }
}

/// `b` as the file `path`: gzip for a `.gz` name (unless `b` is gzip already), its folder made when missing.
pub fn write_file(path: &Path, b: &[u8]) -> Result<()> {
    let put = || -> std::io::Result<()> {
        if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(d)?;
        }
        let mut f = std::fs::File::create(path)?;
        if path.extension().is_some_and(|e| e == "gz") && !b.starts_with(&[0x1f, 0x8b]) {
            let mut z = he_zip::writer_with(f, he_zip::Level::Fast);
            z.write_all(b)?;
            z.finish()?;
            Ok(())
        } else {
            f.write_all(b)
        }
    };
    put().map_err(|e| Error::msg(format!("{}: {e}", path.display())))
}
