//! The YAML of project files, with the names of serde_yaml (`from_str`, `from_slice`, `from_value`, `to_value`, `to_string`,
//! `Value`, `Mapping`, `Number`).
//!
//! Typed reading and writing go through [`FromYml`] / [`ToYml`] / [`YmlKeys`], written by `#[derive(Yml)]` for named-field
//! structs (a missing key takes the field of `Self::default()`; `#[rec("key")]`, `#[rec(skip)]`, `#[rec(required)]`, container
//! `#[rec(strict)]` for unknown keys as errors) and unit enums (by variant name). Errors name the key path (`deg.perm: expected
//! an integer, got 1.5`) and the line. The functions are [`yml`]`::{from_str, from_slice, from_value, to_value, to_string}`,
//! re-exported at the root. No serde.
//!
//! Read: block maps and lists (a list may sit at its key's indentation), inline `[..]` / `{..}` (over several lines too), `|` /
//! `|-` / `|+` text, plain / single- / double-quoted scalars, comments, one document (a leading `---` allowed). Not read (an error
//! naming the line): anchors and aliases, tags, folded text `>`, complex keys `?`, plain or quoted scalars over several lines, more
//! documents. Plain scalars resolve as YAML 1.2 (core schema). A string target takes a scalar's text as written.
mod emit;
mod parse;
mod value;
pub mod yml;

extern crate self as he_yml;

pub use he_rec_derive::Yml;
pub use value::{Index, Mapping, Number, Sequence, Value};
pub use yml::{FromYml, Path, ToYml, YmlKeys};

pub use yml::{from_slice, from_str, from_value, to_string, to_value};

use std::fmt;

/// an error, with the line of the document it refers to (when known)
#[derive(Clone, Debug)]
pub struct Error {
    msg: String,
    line: usize,
    /// the key path of a typed reading error, to find its line
    path: Vec<yml::Seg>,
}

impl Error {
    pub(crate) fn at(msg: String, line: usize) -> Error {
        Error { msg, line, path: Vec::new() }
    }
    /// an error at a key path: `deg.perm: <msg>` (the message alone at the root)
    pub fn new(at: &Path<'_>, msg: impl fmt::Display) -> Error {
        let path = at.segs();
        let msg = if path.is_empty() { msg.to_string() } else { format!("{at}: {msg}") };
        Error { msg, line: 0, path }
    }
    pub(crate) fn with_line(mut self, line: usize) -> Error {
        if self.line == 0 {
            self.line = line;
        }
        self
    }
    /// 1-based line of the document, when known
    pub fn line(&self) -> Option<usize> {
        (self.line > 0).then_some(self.line)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line > 0 {
            write!(f, "{} at line {}", self.msg, self.line)
        } else {
            f.write_str(&self.msg)
        }
    }
}
impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// read and decode a file (`decode`); the error names the file
pub fn read_text<P: AsRef<std::path::Path>>(path: P) -> std::result::Result<String, Error> {
    let path = path.as_ref();
    let b = std::fs::read(path).map_err(|e| Error::at(format!("{}: {e}", path.display()), 0))?;
    decode(&b).map_err(|e| Error { msg: format!("{}: {}", path.display(), e.msg), ..e })
}

/// the text of a file's bytes, whatever the platform wrote: UTF-8 with or without BOM, UTF-16 LE / BE (with BOM, or recognised
/// by the zero bytes of its first characters, as YAML specifies); line breaks `\r\n` and `\r` become `\n`. Other encodings (GBK,
/// Latin-1, ...) are refused with the line of the first byte that is not UTF-8.
pub fn decode(b: &[u8]) -> Result<String> {
    let utf16 = |b: &[u8], be: bool| -> Result<String> {
        if b.len() % 2 == 1 {
            return Err(Error::at("UTF-16 text of an odd number of bytes".into(), 0));
        }
        let u: Vec<u16> = b.chunks_exact(2).map(|c| if be { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) }).collect();
        String::from_utf16(&u).map_err(|_| Error::at("UTF-16 text with a broken surrogate pair".into(), 0))
    };
    let text = match b {
        [0xEF, 0xBB, 0xBF, rest @ ..] => utf8(rest)?,
        [0xFF, 0xFE, rest @ ..] => utf16(rest, false)?,
        [0xFE, 0xFF, rest @ ..] => utf16(rest, true)?,
        [0, x, ..] if *x != 0 => utf16(b, true)?,
        [x, 0, ..] if *x != 0 => utf16(b, false)?,
        _ => utf8(b)?,
    };
    let text = text.strip_prefix('\u{feff}').map(str::to_string).unwrap_or(text);
    Ok(if text.contains('\r') { text.replace("\r\n", "\n").replace('\r', "\n") } else { text })
}

fn utf8(b: &[u8]) -> Result<String> {
    match std::str::from_utf8(b) {
        Ok(s) => Ok(s.to_string()),
        Err(e) => {
            let at = e.valid_up_to();
            let line = b[..at].iter().filter(|&&c| c == b'\n').count() + 1;
            Err(Error::at(format!("not UTF-8 (byte 0x{:02X}; GBK, Latin-1 or another legacy encoding?): save the file as UTF-8", b[at]), line))
        }
    }
}

/// What the generated code uses.
#[doc(hidden)]
pub mod __private {
    pub use crate::yml::{map, missing, name, put, strict, variant};
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_yml;
