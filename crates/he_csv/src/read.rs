//! Reading records from a byte stream.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;


use crate::record::{check_utf8, ByteRecord, StringRecord};
use crate::{Error, ErrorKind, Result};

#[derive(Clone, Debug)]
pub struct ReaderBuilder {
    delimiter: u8,
    quoting: bool,
    flexible: bool,
    has_headers: bool,
    capacity: usize,
}

impl Default for ReaderBuilder {
    fn default() -> ReaderBuilder {
        ReaderBuilder { delimiter: b',', quoting: true, flexible: false, has_headers: true, capacity: 64 * 1024 }
    }
}

impl ReaderBuilder {
    pub fn new() -> ReaderBuilder {
        ReaderBuilder::default()
    }
    pub fn delimiter(&mut self, d: u8) -> &mut ReaderBuilder {
        self.delimiter = d;
        self
    }
    /// false: `"` is an ordinary byte
    pub fn quoting(&mut self, yes: bool) -> &mut ReaderBuilder {
        self.quoting = yes;
        self
    }
    /// true: records may differ in width
    pub fn flexible(&mut self, yes: bool) -> &mut ReaderBuilder {
        self.flexible = yes;
        self
    }
    /// true (default): the first record is the header, not a data record
    pub fn has_headers(&mut self, yes: bool) -> &mut ReaderBuilder {
        self.has_headers = yes;
        self
    }
    pub fn buffer_capacity(&mut self, n: usize) -> &mut ReaderBuilder {
        self.capacity = n.max(1);
        self
    }
    pub fn from_reader<R: Read>(&self, r: R) -> Reader<R> {
        Reader {
            rdr: BufReader::with_capacity(self.capacity, r),
            opts: self.clone(),
            line: 0,
            pos: Position::default(),
            started: false,
            width: None,
            byte_headers: None,
            headers: None,
            header_done: false,
            peeked: None,
        }
    }
    pub fn from_path<P: AsRef<Path>>(&self, path: P) -> Result<Reader<File>> {
        Ok(self.from_reader(File::open(path)?))
    }
}

/// A place in the input.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Position {
    byte: u64,
    line: u64,
}

impl Position {
    pub fn byte(&self) -> u64 {
        self.byte
    }
    pub fn line(&self) -> u64 {
        self.line
    }
}

pub struct Reader<R> {
    rdr: BufReader<R>,
    opts: ReaderBuilder,
    /// line breaks consumed so far
    line: u64,
    /// where the input stands: after the last record read
    pos: Position,
    /// the BOM check at the start is done
    started: bool,
    /// width of the first record (unless flexible)
    width: Option<usize>,
    /// the first record (header, or the first data record without headers)
    byte_headers: Option<ByteRecord>,
    headers: Option<StringRecord>,
    header_done: bool,
    /// without headers: the first record, read by `headers()`, still to be returned as data
    peeked: Option<ByteRecord>,
}

impl Reader<File> {
    pub fn from_path<P: AsRef<Path>>(path: P) -> Result<Reader<File>> {
        ReaderBuilder::new().from_path(path)
    }
}

impl<R: Read> Reader<R> {
    pub fn from_reader(r: R) -> Reader<R> {
        ReaderBuilder::new().from_reader(r)
    }

    pub fn has_headers(&self) -> bool {
        self.opts.has_headers
    }

    /// Where the input stands: the byte offset just after the last record read (its terminator included) and the
    /// line there (1-based).
    pub fn position(&self) -> &Position {
        &self.pos
    }

    /// The header record (with `has_headers(false)`: the first record, which is still read as data).
    /// Empty for an empty input.
    pub fn headers(&mut self) -> Result<&StringRecord> {
        self.read_header()?;
        if self.headers.is_none() {
            let h = StringRecord::from_byte_record(self.byte_headers.clone().unwrap_or_default())?;
            self.headers = Some(h);
        }
        Ok(self.headers.as_ref().expect("headers read"))
    }

    /// the first record, once
    fn read_header(&mut self) -> Result<()> {
        if !self.header_done {
            let mut r = ByteRecord::new();
            if self.next_raw(&mut r)? && !self.opts.has_headers {
                self.peeked = Some(r.clone());
            }
            self.byte_headers = Some(r);
            self.header_done = true;
        }
        Ok(())
    }

    /// The next data record into `rec`; false at the end.
    pub fn read_byte_record(&mut self, rec: &mut ByteRecord) -> Result<bool> {
        self.read_header()?;
        if let Some(p) = self.peeked.take() {
            *rec = p;
            return Ok(true);
        }
        self.next_raw(rec)
    }

    pub fn read_record(&mut self, rec: &mut StringRecord) -> Result<bool> {
        let got = self.read_byte_record(rec.byte_mut())?;
        if got {
            if let Err(e) = check_utf8(rec.as_byte_record()) {
                rec.clear();
                return Err(e);
            }
        }
        Ok(got)
    }

    pub fn records(&mut self) -> StringRecordsIter<'_, R> {
        StringRecordsIter { rdr: self, done: false }
    }

    pub fn byte_records(&mut self) -> ByteRecordsIter<'_, R> {
        ByteRecordsIter { rdr: self, done: false }
    }

    /// One raw record, width checked.
    fn next_raw(&mut self, rec: &mut ByteRecord) -> Result<bool> {
        if !self.parse(rec)? {
            return Ok(false);
        }
        if !self.opts.flexible {
            match self.width {
                None => self.width = Some(rec.len()),
                Some(w) if w != rec.len() => {
                    return Err(Error::new(ErrorKind::UnequalLengths { line: Some(rec.line()), expected: w as u64, len: rec.len() as u64 }))
                }
                _ => {}
            }
        }
        Ok(true)
    }

    /// The state machine of one record over the buffered input.
    fn parse(&mut self, rec: &mut ByteRecord) -> Result<bool> {
        #[derive(Clone, Copy, PartialEq)]
        enum S {
            /// before a record: line breaks are skipped (blank lines)
            Rec,
            /// at the start of a field
            Start,
            /// in an unquoted field
            Field,
            /// in a quoted field
            Quoted,
            /// just after a quote inside a quoted field: `""` or the end of the quotes
            QuoteEnd,
        }
        rec.clear();
        let d = self.opts.delimiter;
        let q = if self.opts.quoting { Some(b'"') } else { None };
        let is_term = |b: u8| b == b'\n' || b == b'\r';
        let mut s = S::Rec;
        let mut start_line = 0u64;
        loop {
            let buf = match self.rdr.fill_buf() {
                Ok(b) => b,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            let mut i = 0usize;
            if !self.started {
                self.started = true;
                if buf.starts_with(b"\xEF\xBB\xBF") {
                    self.rdr.consume(3);
                    self.pos.byte += 3;
                    continue;
                }
            }
            if buf.is_empty() {
                // end of input: a record in progress ends here (an open quote is closed)
                if s == S::Rec {
                    return Ok(false);
                }
                rec.end_field();
                rec.set_line(start_line);
                return Ok(true);
            }
            let n = buf.len();
            let mut done = false;
            let (data, ends) = rec.parts();
            while i < n {
                let b = buf[i];
                match s {
                    S::Rec => {
                        if is_term(b) {
                            if b == b'\n' {
                                self.line += 1;
                            }
                            i += 1;
                            continue;
                        }
                        s = S::Start;
                        start_line = self.line + 1;
                    }
                    S::Start => {
                        if Some(b) == q {
                            s = S::Quoted;
                            i += 1;
                        } else if b == d {
                            ends.push(data.len());
                            i += 1;
                        } else if is_term(b) {
                            ends.push(data.len());
                            done = true;
                            break;
                        } else {
                            s = S::Field;
                        }
                    }
                    S::Field => {
                        let j = buf[i..].iter().position(|&c| c == d || is_term(c)).map_or(n, |p| i + p);
                        data.extend_from_slice(&buf[i..j]);
                        i = j;
                        if j < n {
                            ends.push(data.len());
                            if buf[j] == d {
                                s = S::Start;
                                i += 1;
                            } else {
                                done = true;
                                break;
                            }
                        }
                    }
                    S::Quoted => {
                        let qb = b'"';
                        let j = buf[i..].iter().position(|&c| c == qb).map_or(n, |p| i + p);
                        self.line += buf[i..j].iter().filter(|&&c| c == b'\n').count() as u64;
                        data.extend_from_slice(&buf[i..j]);
                        i = j;
                        if j < n {
                            s = S::QuoteEnd;
                            i += 1;
                        }
                    }
                    S::QuoteEnd => {
                        if Some(b) == q {
                            data.push(b);
                            s = S::Quoted;
                            i += 1;
                        } else if b == d {
                            ends.push(data.len());
                            s = S::Start;
                            i += 1;
                        } else if is_term(b) {
                            ends.push(data.len());
                            done = true;
                            break;
                        } else {
                            // `"ab"c`: bytes after the closing quote join the field
                            s = S::Field;
                        }
                    }
                }
            }
            if done {
                // consume the terminator; the `\n` of a `\r\n` is skipped as a blank line before the next record
                if buf[i] == b'\n' {
                    self.line += 1;
                }
                i += 1;
            }
            self.rdr.consume(i);
            self.pos.byte += i as u64;
            self.pos.line = self.line + 1;
            if done {
                rec.set_line(start_line);
                return Ok(true);
            }
        }
    }
}

pub struct StringRecordsIter<'r, R> {
    rdr: &'r mut Reader<R>,
    done: bool,
}

impl<R: Read> Iterator for StringRecordsIter<'_, R> {
    type Item = Result<StringRecord>;
    fn next(&mut self) -> Option<Result<StringRecord>> {
        if self.done {
            return None;
        }
        let mut r = StringRecord::new();
        match self.rdr.read_record(&mut r) {
            Ok(true) => Some(Ok(r)),
            Ok(false) => {
                self.done = true;
                None
            }
            Err(e) => {
                self.done = true;
                Some(Err(e))
            }
        }
    }
}

pub struct ByteRecordsIter<'r, R> {
    rdr: &'r mut Reader<R>,
    done: bool,
}

impl<R: Read> Iterator for ByteRecordsIter<'_, R> {
    type Item = Result<ByteRecord>;
    fn next(&mut self) -> Option<Result<ByteRecord>> {
        if self.done {
            return None;
        }
        let mut r = ByteRecord::new();
        match self.rdr.read_byte_record(&mut r) {
            Ok(true) => Some(Ok(r)),
            Ok(false) => {
                self.done = true;
                None
            }
            Err(e) => {
                self.done = true;
                Some(Err(e))
            }
        }
    }
}
