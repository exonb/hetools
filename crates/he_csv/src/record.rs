//! One record: its fields stored back to back with their end offsets.

use std::fmt;
use std::ops::{Index, Range};


use crate::{Error, ErrorKind, Result};

/// A record of byte fields.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ByteRecord {
    data: Vec<u8>,
    ends: Vec<usize>,
    /// line of the input where the record starts (1-based, 0 = not read from a file)
    line: u64,
}

impl ByteRecord {
    pub fn new() -> ByteRecord {
        ByteRecord::default()
    }
    pub fn with_capacity(bytes: usize, fields: usize) -> ByteRecord {
        ByteRecord { data: Vec::with_capacity(bytes), ends: Vec::with_capacity(fields), line: 0 }
    }
    pub fn len(&self) -> usize {
        self.ends.len()
    }
    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }
    fn range(&self, i: usize) -> Option<Range<usize>> {
        let end = *self.ends.get(i)?;
        let start = if i == 0 { 0 } else { self.ends[i - 1] };
        Some(start..end)
    }
    pub fn get(&self, i: usize) -> Option<&[u8]> {
        self.range(i).map(|r| &self.data[r])
    }
    pub fn iter(&self) -> ByteRecordIter<'_> {
        ByteRecordIter { r: self, i: 0, j: self.len() }
    }
    pub fn push_field(&mut self, f: &[u8]) {
        self.data.extend_from_slice(f);
        self.ends.push(self.data.len());
    }
    pub fn clear(&mut self) {
        self.data.clear();
        self.ends.clear();
    }
    pub fn truncate(&mut self, n: usize) {
        if n < self.ends.len() {
            self.ends.truncate(n);
            self.data.truncate(self.ends.last().copied().unwrap_or(0));
        }
    }
    /// all fields' bytes back to back
    pub fn as_slice(&self) -> &[u8] {
        &self.data
    }
    /// line of the input where the record starts (1-based; 0 when not read)
    pub fn line(&self) -> u64 {
        self.line
    }
    pub(crate) fn set_line(&mut self, line: u64) {
        self.line = line;
    }
    /// raw parts for the reader: the bytes of all fields and the end offset of each
    pub(crate) fn parts(&mut self) -> (&mut Vec<u8>, &mut Vec<usize>) {
        (&mut self.data, &mut self.ends)
    }
    pub(crate) fn end_field(&mut self) {
        self.ends.push(self.data.len());
    }
    /// trim ASCII whitespace around every field
    pub fn trim(&mut self) {
        let old = std::mem::take(self);
        self.line = old.line;
        for f in old.iter() {
            self.push_field(f.trim_ascii());
        }
    }
}

impl fmt::Debug for ByteRecord {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "ByteRecord(")?;
        f.debug_list().entries(self.iter().map(|x| String::from_utf8_lossy(x))).finish()?;
        write!(f, ")")
    }
}

impl Index<usize> for ByteRecord {
    type Output = [u8];
    fn index(&self, i: usize) -> &[u8] {
        self.get(i).unwrap_or_else(|| panic!("field {i} out of a record of {} fields", self.len()))
    }
}

impl<T: AsRef<[u8]>> FromIterator<T> for ByteRecord {
    fn from_iter<I: IntoIterator<Item = T>>(it: I) -> ByteRecord {
        let mut r = ByteRecord::new();
        r.extend(it);
        r
    }
}

impl<T: AsRef<[u8]>> Extend<T> for ByteRecord {
    fn extend<I: IntoIterator<Item = T>>(&mut self, it: I) {
        for f in it {
            self.push_field(f.as_ref());
        }
    }
}

impl<T: AsRef<[u8]>> From<Vec<T>> for ByteRecord {
    fn from(v: Vec<T>) -> ByteRecord {
        v.into_iter().collect()
    }
}

impl<'a> IntoIterator for &'a ByteRecord {
    type Item = &'a [u8];
    type IntoIter = ByteRecordIter<'a>;
    fn into_iter(self) -> ByteRecordIter<'a> {
        self.iter()
    }
}

pub struct ByteRecordIter<'a> {
    r: &'a ByteRecord,
    i: usize,
    j: usize,
}

impl<'a> Iterator for ByteRecordIter<'a> {
    type Item = &'a [u8];
    fn next(&mut self) -> Option<&'a [u8]> {
        if self.i >= self.j {
            return None;
        }
        self.i += 1;
        self.r.get(self.i - 1)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.j - self.i, Some(self.j - self.i))
    }
}

impl DoubleEndedIterator for ByteRecordIter<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.i >= self.j {
            return None;
        }
        self.j -= 1;
        self.r.get(self.j)
    }
}

impl ExactSizeIterator for ByteRecordIter<'_> {}


/// every field of `r` is UTF-8 on its own
pub(crate) fn check_utf8(r: &ByteRecord) -> Result<()> {
    let at = match std::str::from_utf8(r.as_slice()) {
        // each field on its own must be UTF-8 too: invalid bytes either side of a delimiter can join into a char
        Ok(s) => match r.ends.iter().position(|&end| !s.is_char_boundary(end)) {
            None => return Ok(()),
            Some(i) => r.ends[i],
        },
        Err(e) => e.valid_up_to(),
    };
    let field = r.ends.iter().position(|&end| end > at).unwrap_or(0);
    Err(Error::new(ErrorKind::Utf8 { line: r.line, field }))
}

/// A record whose fields are all UTF-8.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct StringRecord(ByteRecord);

impl StringRecord {
    pub fn new() -> StringRecord {
        StringRecord::default()
    }
    pub fn with_capacity(bytes: usize, fields: usize) -> StringRecord {
        StringRecord(ByteRecord::with_capacity(bytes, fields))
    }
    /// checks every field is UTF-8
    pub fn from_byte_record(r: ByteRecord) -> std::result::Result<StringRecord, Error> {
        check_utf8(&r)?;
        Ok(StringRecord(r))
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn get(&self, i: usize) -> Option<&str> {
        // SAFETY: fields are pushed as &str or the record passed `from_byte_record` (UTF-8, every field end on a char
        // boundary)
        self.0.get(i).map(|b| unsafe { std::str::from_utf8_unchecked(b) })
    }
    pub fn iter(&self) -> StringRecordIter<'_> {
        StringRecordIter(self.0.iter())
    }
    pub fn push_field(&mut self, f: &str) {
        self.0.push_field(f.as_bytes());
    }
    pub fn clear(&mut self) {
        self.0.clear();
    }
    pub fn truncate(&mut self, n: usize) {
        self.0.truncate(n);
    }
    pub fn trim(&mut self) {
        let old = std::mem::take(self);
        self.0.line = old.0.line;
        for f in old.iter() {
            self.push_field(f.trim());
        }
    }
    pub fn as_slice(&self) -> &str {
        // SAFETY: see `get`
        unsafe { std::str::from_utf8_unchecked(self.0.as_slice()) }
    }
    pub fn as_byte_record(&self) -> &ByteRecord {
        &self.0
    }
    pub fn into_byte_record(self) -> ByteRecord {
        self.0
    }
    pub fn line(&self) -> u64 {
        self.0.line
    }
    pub(crate) fn byte_mut(&mut self) -> &mut ByteRecord {
        &mut self.0
    }
}

impl fmt::Debug for StringRecord {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "StringRecord(")?;
        f.debug_list().entries(self.iter()).finish()?;
        write!(f, ")")
    }
}

impl Index<usize> for StringRecord {
    type Output = str;
    fn index(&self, i: usize) -> &str {
        self.get(i).unwrap_or_else(|| panic!("field {i} out of a record of {} fields", self.len()))
    }
}

impl<T: AsRef<str>> FromIterator<T> for StringRecord {
    fn from_iter<I: IntoIterator<Item = T>>(it: I) -> StringRecord {
        let mut r = StringRecord::new();
        r.extend(it);
        r
    }
}

impl<T: AsRef<str>> Extend<T> for StringRecord {
    fn extend<I: IntoIterator<Item = T>>(&mut self, it: I) {
        for f in it {
            self.push_field(f.as_ref());
        }
    }
}

impl<T: AsRef<str>> From<Vec<T>> for StringRecord {
    fn from(v: Vec<T>) -> StringRecord {
        v.into_iter().collect()
    }
}

impl<'a, T: AsRef<str>> From<&'a [T]> for StringRecord {
    fn from(v: &'a [T]) -> StringRecord {
        v.iter().collect()
    }
}

impl<'a> IntoIterator for &'a StringRecord {
    type Item = &'a str;
    type IntoIter = StringRecordIter<'a>;
    fn into_iter(self) -> StringRecordIter<'a> {
        self.iter()
    }
}

pub struct StringRecordIter<'a>(ByteRecordIter<'a>);

impl<'a> Iterator for StringRecordIter<'a> {
    type Item = &'a str;
    fn next(&mut self) -> Option<&'a str> {
        // SAFETY: see `StringRecord::get`
        self.0.next().map(|b| unsafe { std::str::from_utf8_unchecked(b) })
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl DoubleEndedIterator for StringRecordIter<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        // SAFETY: see `StringRecord::get`
        self.0.next_back().map(|b| unsafe { std::str::from_utf8_unchecked(b) })
    }
}

impl ExactSizeIterator for StringRecordIter<'_> {}
