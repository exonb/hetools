//! Writing records to a byte stream.

use std::fmt;
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;


use crate::{Error, ErrorKind, Result};

/// When a field is put in quotes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QuoteStyle {
    Always,
    /// only fields holding the delimiter, a quote, `\r` or `\n`
    #[default]
    Necessary,
    Never,
    /// the delimiter inside a field becomes `;` (a list or a key of several stretches stays one field without quotes, the table
    /// stays small); quotes only for a field holding a quote, `\r` or `\n`
    Semicolon,
}

#[derive(Clone, Debug)]
pub struct WriterBuilder {
    delimiter: u8,
    style: QuoteStyle,
    flexible: bool,
    capacity: usize,
}

impl Default for WriterBuilder {
    fn default() -> WriterBuilder {
        WriterBuilder { delimiter: b',', style: QuoteStyle::Necessary, flexible: false, capacity: 8 * 1024 }
    }
}

impl WriterBuilder {
    pub fn new() -> WriterBuilder {
        WriterBuilder::default()
    }
    pub fn delimiter(&mut self, d: u8) -> &mut WriterBuilder {
        self.delimiter = d;
        self
    }
    pub fn quote_style(&mut self, s: QuoteStyle) -> &mut WriterBuilder {
        self.style = s;
        self
    }
    /// true: records may differ in width
    pub fn flexible(&mut self, yes: bool) -> &mut WriterBuilder {
        self.flexible = yes;
        self
    }
    /// Kept for the `csv` interface: no header row is written for you (write it with `write_record`).
    pub fn has_headers(&mut self, _yes: bool) -> &mut WriterBuilder {
        self
    }
    pub fn buffer_capacity(&mut self, n: usize) -> &mut WriterBuilder {
        self.capacity = n.max(1);
        self
    }
    pub fn from_writer<W: Write>(&self, w: W) -> Writer<W> {
        let mut special = [false; 256];
        for b in [self.delimiter, b'"', b'\r', b'\n'] {
            special[b as usize] = true;
        }
        Writer {
            w: Some(w),
            buf: Vec::with_capacity(self.capacity),
            capacity: self.capacity,
            delimiter: self.delimiter,
            style: self.style,
            flexible: self.flexible,
            special,
            fields: 0,
            rec_bytes: 0,
            width: None,
            panicked: false,
        }
    }
    pub fn from_path<P: AsRef<Path>>(&self, path: P) -> Result<Writer<File>> {
        Ok(self.from_writer(File::create(path)?))
    }
}

pub struct Writer<W: Write> {
    w: Option<W>,
    buf: Vec<u8>,
    capacity: usize,
    delimiter: u8,
    style: QuoteStyle,
    flexible: bool,
    /// bytes that make a field need quotes
    special: [bool; 256],
    /// fields written in the current record
    fields: u64,
    /// bytes written for the current record (a record of none is written as `""`)
    rec_bytes: usize,
    /// width of the first record (unless flexible)
    width: Option<u64>,
    /// the inner writer failed during a flush: do not flush again on drop
    panicked: bool,
}

impl Writer<File> {
    pub fn from_path<P: AsRef<Path>>(path: P) -> Result<Writer<File>> {
        WriterBuilder::new().from_path(path)
    }
}

impl<W: Write> Writer<W> {
    pub fn from_writer(w: W) -> Writer<W> {
        WriterBuilder::new().from_writer(w)
    }

    /// One record of fields.
    pub fn write_record<I, T>(&mut self, record: I) -> Result<()>
    where
        I: IntoIterator<Item = T>,
        T: AsRef<[u8]>,
    {
        for f in record {
            self.write_field(f)?;
        }
        self.write_terminator()
    }

    pub fn write_byte_record(&mut self, record: &crate::ByteRecord) -> Result<()> {
        self.write_record(record.iter())
    }

    /// One field of the current record (end the record with `write_record(None::<&[u8]>)`).
    pub fn write_field<T: AsRef<[u8]>>(&mut self, field: T) -> Result<()> {
        let f = field.as_ref();
        if self.fields > 0 {
            self.buf.push(self.delimiter);
            self.rec_bytes += 1;
        }
        let quote = match self.style {
            QuoteStyle::Always => true,
            QuoteStyle::Never => false,
            QuoteStyle::Necessary => f.iter().any(|&b| self.special[b as usize]),
            QuoteStyle::Semicolon => f.iter().any(|&b| b != self.delimiter && self.special[b as usize]),
        };
        let semi = self.style == QuoteStyle::Semicolon && f.contains(&self.delimiter);
        let before = self.buf.len();
        if quote {
            self.buf.push(b'"');
            for part in f.split_inclusive(|&b| b == b'"') {
                self.buf.extend_from_slice(part);
                if part.last() == Some(&b'"') {
                    self.buf.push(b'"');
                }
            }
            self.buf.push(b'"');
        } else if semi {
            self.buf.extend(f.iter().map(|&b| if b == self.delimiter { b';' } else { b }));
        } else {
            self.buf.extend_from_slice(f);
        }
        self.rec_bytes += self.buf.len() - before;
        self.fields += 1;
        if self.buf.len() >= self.capacity {
            self.flush_buf()?;
        }
        Ok(())
    }

    fn write_terminator(&mut self) -> Result<()> {
        if !self.flexible {
            match self.width {
                None => self.width = Some(self.fields),
                Some(w) if w != self.fields => {
                    let len = self.fields;
                    self.fields = 0;
                    self.rec_bytes = 0;
                    return Err(Error::new(ErrorKind::UnequalLengths { line: None, expected: w, len }));
                }
                _ => {}
            }
        }
        if self.rec_bytes == 0 {
            self.buf.extend_from_slice(b"\"\"");
        }
        self.buf.push(b'\n');
        self.fields = 0;
        self.rec_bytes = 0;
        if self.buf.len() >= self.capacity {
            self.flush_buf()?;
        }
        Ok(())
    }

    fn flush_buf(&mut self) -> io::Result<()> {
        let w = self.w.as_mut().expect("writer present until into_inner");
        self.panicked = true;
        let r = w.write_all(&self.buf);
        self.panicked = false;
        self.buf.clear();
        r
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.flush_buf()?;
        self.w.as_mut().expect("writer present until into_inner").flush()
    }

    pub fn get_ref(&self) -> &W {
        self.w.as_ref().expect("writer present until into_inner")
    }

    /// The inner writer, after everything buffered is written to it and flushed.
    pub fn into_inner(mut self) -> std::result::Result<W, IntoInnerError> {
        match self.flush() {
            Ok(()) => Ok(self.w.take().expect("writer present until into_inner")),
            Err(err) => Err(IntoInnerError { err }),
        }
    }
}

impl<W: Write> Drop for Writer<W> {
    fn drop(&mut self) {
        if self.w.is_some() && !self.panicked {
            let _ = self.flush();
        }
    }
}

/// The flush in `into_inner` failed.
#[derive(Debug)]
pub struct IntoInnerError {
    err: io::Error,
}

impl IntoInnerError {
    pub fn error(&self) -> &io::Error {
        &self.err
    }
    pub fn into_error(self) -> io::Error {
        self.err
    }
}

impl fmt::Display for IntoInnerError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.err.fmt(f)
    }
}

impl std::error::Error for IntoInnerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.err)
    }
}
