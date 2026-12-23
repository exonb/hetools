//! CSV / TSV tables, the subset used here of the `csv` crate's interface.
//!
//! Reading: RFC 4180 fields (`"` quoting, `""` inside quotes), records ended by `\n`, `\r` or `\r\n`, blank lines
//! skipped, a UTF-8 BOM at the start dropped, the first record as header by default; `quoting(false)` reads quotes as
//! plain bytes (tool TSVs). Unless `flexible`, every record must have the width of the first one.
//!
//! Writing: fields quoted only when they hold the delimiter, a quote, `\r` or `\n` (`QuoteStyle::Necessary`), never
//! (`Never`) or always (`Always`); records end with `\n`; a record of no bytes is written as `""`. No serde: typed rows
//! go through `he_rec`.

mod read;
mod record;
mod write;

#[cfg(test)]
mod tests;

pub use read::{ByteRecordsIter, Position, Reader, ReaderBuilder, StringRecordsIter};
pub use record::{ByteRecord, ByteRecordIter, StringRecord, StringRecordIter};
pub use write::{IntoInnerError, QuoteStyle, Writer, WriterBuilder};

use std::fmt;
use std::io;

pub type Result<T> = std::result::Result<T, Error>;

/// Any failure of reading or writing a table.
#[derive(Debug)]
pub struct Error(Box<ErrorKind>);

#[derive(Debug)]
pub enum ErrorKind {
    Io(io::Error),
    /// a field that is not UTF-8 (record line, field index)
    Utf8 { line: u64, field: usize },
    /// a record of another width than the first one (line, or none when writing)
    UnequalLengths { line: Option<u64>, expected: u64, len: u64 },
}

impl Error {
    pub(crate) fn new(k: ErrorKind) -> Error {
        Error(Box::new(k))
    }
    pub fn kind(&self) -> &ErrorKind {
        &self.0
    }
    pub fn into_kind(self) -> ErrorKind {
        *self.0
    }
    pub fn is_io_error(&self) -> bool {
        matches!(*self.0, ErrorKind::Io(_))
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Error {
        Error::new(ErrorKind::Io(e))
    }
}

impl From<Error> for io::Error {
    fn from(e: Error) -> io::Error {
        match *e.0 {
            ErrorKind::Io(e) => e,
            k => io::Error::other(Error(Box::new(k))),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match &*self.0 {
            ErrorKind::Io(e) => e.fmt(f),
            ErrorKind::Utf8 { line, field } => write!(f, "CSV parse error: record (line {line}): field {field} is not valid UTF-8"),
            ErrorKind::UnequalLengths { line: Some(line), expected, len } => {
                write!(f, "CSV error: record (line {line}): found record with {len} fields, but the previous record has {expected} fields")
            }
            ErrorKind::UnequalLengths { line: None, expected, len } => {
                write!(f, "CSV error: found record with {len} fields, but the previous record has {expected} fields")
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &*self.0 {
            ErrorKind::Io(e) => Some(e),
            _ => None,
        }
    }
}
