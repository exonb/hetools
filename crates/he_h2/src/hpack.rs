//! HPACK, the compression of header fields (RFC 7541).
use crate::coding::{put_int, put_str, take_int, take_str};
use crate::types::Flaw;
use std::collections::VecDeque;

static STATIC: [(&str, &str); 61] = [
    (":authority", ""),
    (":method", "GET"),
    (":method", "POST"),
    (":path", "/"),
    (":path", "/index.html"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "200"),
    (":status", "204"),
    (":status", "206"),
    (":status", "304"),
    (":status", "400"),
    (":status", "404"),
    (":status", "500"),
    ("accept-charset", ""),
    ("accept-encoding", "gzip, deflate"),
    ("accept-language", ""),
    ("accept-ranges", ""),
    ("accept", ""),
    ("access-control-allow-origin", ""),
    ("age", ""),
    ("allow", ""),
    ("authorization", ""),
    ("cache-control", ""),
    ("content-disposition", ""),
    ("content-encoding", ""),
    ("content-language", ""),
    ("content-length", ""),
    ("content-location", ""),
    ("content-range", ""),
    ("content-type", ""),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("expect", ""),
    ("expires", ""),
    ("from", ""),
    ("host", ""),
    ("if-match", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("if-range", ""),
    ("if-unmodified-since", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("max-forwards", ""),
    ("proxy-authenticate", ""),
    ("proxy-authorization", ""),
    ("range", ""),
    ("referer", ""),
    ("refresh", ""),
    ("retry-after", ""),
    ("server", ""),
    ("set-cookie", ""),
    ("strict-transport-security", ""),
    ("transfer-encoding", ""),
    ("user-agent", ""),
    ("vary", ""),
    ("via", ""),
    ("www-authenticate", ""),
];

/// One allocation: the name, then the value.
struct Entry {
    name: usize,
    bytes: Box<[u8]>,
}

impl Entry {
    fn pair(&self) -> (&[u8], &[u8]) {
        self.bytes.split_at(self.name)
    }

    fn size(&self) -> usize {
        self.bytes.len() + 32
    }
}

/// The dynamic table, the newest entry first.
struct Table {
    entries: VecDeque<Entry>,
    size: usize,
    max: usize,
}

impl Table {
    fn new(max: usize) -> Table {
        Table { entries: VecDeque::new(), size: 0, max }
    }

    fn get(&self, i: u64) -> Result<(&[u8], &[u8]), Flaw> {
        let i = (i as usize).checked_sub(1).ok_or(Flaw::Bad)?;
        let fixed = STATIC.get(i).map(|(n, v)| (n.as_bytes(), v.as_bytes()));
        fixed.or_else(|| self.entries.get(i - STATIC.len()).map(Entry::pair)).ok_or(Flaw::Bad)
    }

    fn shrink(&mut self, to: usize) {
        while self.size > to {
            self.size -= self.entries.pop_back().map_or(self.size, |e| e.size());
        }
    }

    fn resize(&mut self, max: usize) {
        self.max = max;
        self.shrink(max);
    }

    /// One that is larger than the table only empties it.
    fn insert(&mut self, name: usize, bytes: &[u8]) {
        let size = bytes.len() + 32;
        self.shrink(self.max.saturating_sub(size));
        if size <= self.max {
            self.size += size;
            self.entries.push_front(Entry { name, bytes: bytes.into() });
        }
    }

    /// The place of the field and, else, of its name; 0: none.
    fn find(&self, name: &[u8], value: &[u8]) -> (usize, usize) {
        let all = STATIC.iter().map(|(n, v)| (n.as_bytes(), v.as_bytes())).chain(self.entries.iter().map(Entry::pair));
        let mut named = 0;
        for (i, (n, v)) in all.enumerate() {
            if n == name {
                if v == value {
                    return (i + 1, i + 1);
                }
                if named == 0 {
                    named = i + 1;
                }
            }
        }
        (0, named)
    }
}

pub struct Decoder {
    table: Table,
    limit: usize,
    field: Vec<u8>,
}

impl Decoder {
    /// `limit`: the size of the dynamic table that was announced.
    pub fn new(limit: usize) -> Decoder {
        Decoder { table: Table::new(limit), limit, field: Vec::new() }
    }

    /// `each` gets name and value of every field of the block. After an error the decoder is of no more use.
    pub fn decode(&mut self, mut b: &[u8], mut each: impl FnMut(&[u8], &[u8])) -> Result<(), Flaw> {
        let mut start = true;
        while let Some(&c) = b.first() {
            if c & 0x80 != 0 {
                let (n, v) = self.table.get(take_int(&mut b, 7)?)?;
                each(n, v);
            } else if c & 0xe0 == 0x20 {
                let max = take_int(&mut b, 5)?;
                if !start || max > self.limit as u64 {
                    return Err(Flaw::Bad);
                }
                self.table.resize(max as usize);
                continue;
            } else {
                let keep = c & 0x40 != 0;
                let i = take_int(&mut b, if keep { 6 } else { 4 })?;
                self.field.clear();
                if i == 0 {
                    take_str(&mut b, 7, &mut self.field)?;
                } else {
                    self.field.extend_from_slice(self.table.get(i)?.0);
                }
                let name = self.field.len();
                take_str(&mut b, 7, &mut self.field)?;
                each(&self.field[..name], &self.field[name..]);
                if keep {
                    self.table.insert(name, &self.field);
                }
            }
            start = false;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn entries(&self) -> (Vec<(Vec<u8>, Vec<u8>)>, usize) {
        (self.table.entries.iter().map(|e| (e.pair().0.to_vec(), e.pair().1.to_vec())).collect(), self.table.size)
    }
}

/// What becomes of a field in the table of the other side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    Yes,
    /// it will hardly come again
    No,
    /// a secret: nobody on the way may keep it either
    Never,
}

pub struct Encoder {
    table: Table,
    /// the smallest size since the last block, when the size has changed
    changed: Option<usize>,
    pub huffman: bool,
}

impl Encoder {
    pub fn new(max: usize) -> Encoder {
        Encoder { table: Table::new(max), changed: None, huffman: true }
    }

    pub fn resize(&mut self, max: usize) {
        if max != self.table.max {
            self.changed = Some(self.changed.unwrap_or(max).min(max));
            self.table.resize(max);
        }
    }

    /// Before the first field of every block.
    pub fn begin(&mut self, out: &mut Vec<u8>) {
        if let Some(least) = self.changed.take() {
            if least < self.table.max {
                put_int(out, 0x20, 5, least as u64);
            }
            put_int(out, 0x20, 5, self.table.max as u64);
        }
    }

    pub fn put(&mut self, out: &mut Vec<u8>, name: &[u8], value: &[u8], keep: Keep) {
        let (whole, named) = self.table.find(name, value);
        if whole > 0 && keep != Keep::Never {
            return put_int(out, 0x80, 7, whole as u64);
        }
        let (first, bits) = match keep {
            Keep::Yes => (0x40, 6),
            Keep::No => (0, 4),
            Keep::Never => (0x10, 4),
        };
        put_int(out, first, bits, named as u64);
        if named == 0 {
            put_str(out, 0, 7, name, self.huffman);
        }
        put_str(out, 0, 7, value, self.huffman);
        if keep == Keep::Yes {
            self.table.insert(name.len(), &[name, value].concat());
        }
    }
}

/// For a field of a request or an answer.
pub fn keep(name: &str) -> Keep {
    match name {
        "set-cookie" | "cookie" | "authorization" | "proxy-authorization" => Keep::Never,
        ":path" | "content-length" | "content-range" | "content-disposition" | "etag" | "last-modified" | "date" | "age" | "expires" | "location" => Keep::No,
        _ => Keep::Yes,
    }
}
