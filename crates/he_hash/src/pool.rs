//! Strings without one heap allocation each: [`StrCol`] keeps a column of strings in one byte buffer with an offset per entry
//! (names of genes, samples, transcripts); [`Interner`] gives every distinct string one `u32` id over a `StrCol` (event and gene
//! keys stored as ids, written out as text only when a table is written).
use crate::AHashMap;

/// A column of strings: one buffer, `n + 1` offsets. Entry `i` is `buf[off[i]..off[i + 1]]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StrCol {
    buf: String,
    off: Vec<u32>,
}

impl Default for StrCol {
    fn default() -> Self {
        StrCol { buf: String::new(), off: vec![0] }
    }
}

impl StrCol {
    pub fn new() -> StrCol {
        StrCol::default()
    }
    /// room for `n` entries of `bytes` bytes together
    pub fn with_capacity(n: usize, bytes: usize) -> StrCol {
        let mut off = Vec::with_capacity(n + 1);
        off.push(0);
        StrCol { buf: String::with_capacity(bytes), off }
    }
    /// appends `s`; returns its index
    pub fn push(&mut self, s: &str) -> u32 {
        self.buf.push_str(s);
        assert!(self.buf.len() <= u32::MAX as usize, "StrCol over 4 GB");
        self.off.push(self.buf.len() as u32);
        (self.off.len() - 2) as u32
    }
    pub fn len(&self) -> usize {
        self.off.len() - 1
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    #[inline]
    pub fn get(&self, i: usize) -> &str {
        &self.buf[self.off[i] as usize..self.off[i + 1] as usize]
    }
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &str> + '_ {
        (0..self.len()).map(move |i| self.get(i))
    }
    /// the raw parts (binary caches write them as they are)
    pub fn parts(&self) -> (&str, &[u32]) {
        (&self.buf, &self.off)
    }
    /// a column from its raw parts; None when the offsets do not fit the buffer
    pub fn from_parts(buf: String, off: Vec<u32>) -> Option<StrCol> {
        let ok = off.first() == Some(&0)
            && off.windows(2).all(|w| w[0] <= w[1])
            && off.last().is_some_and(|&e| e as usize == buf.len())
            && off.iter().all(|&o| buf.is_char_boundary(o as usize));
        ok.then_some(StrCol { buf, off })
    }
    /// bytes held
    pub fn heap_bytes(&self) -> usize {
        self.buf.capacity() + 4 * self.off.capacity()
    }
}

impl<'a> FromIterator<&'a str> for StrCol {
    fn from_iter<I: IntoIterator<Item = &'a str>>(it: I) -> StrCol {
        let mut c = StrCol::new();
        for s in it {
            c.push(s);
        }
        c
    }
}

impl std::ops::Index<usize> for StrCol {
    type Output = str;
    fn index(&self, i: usize) -> &str {
        self.get(i)
    }
}

/// Distinct strings with a `u32` id each (ids in order of first appearance).
#[derive(Clone, Debug, Default)]
pub struct Interner {
    col: StrCol,
    ids: AHashMap<u64, Vec<u32>>,
}

fn h(s: &str) -> u64 {
    use std::hash::{BuildHasher, BuildHasherDefault};
    BuildHasherDefault::<crate::AHasher>::default().hash_one(s)
}

impl Interner {
    pub fn new() -> Interner {
        Interner::default()
    }
    /// the id of `s`, added when new
    pub fn intern(&mut self, s: &str) -> u32 {
        let k = h(s);
        if let Some(v) = self.ids.get(&k) {
            if let Some(&i) = v.iter().find(|&&i| self.col.get(i as usize) == s) {
                return i;
            }
        }
        let i = self.col.push(s);
        self.ids.entry(k).or_default().push(i);
        i
    }
    /// the id of `s`, if known
    pub fn id(&self, s: &str) -> Option<u32> {
        self.ids.get(&h(s))?.iter().copied().find(|&i| self.col.get(i as usize) == s)
    }
    pub fn get(&self, i: u32) -> &str {
        self.col.get(i as usize)
    }
    pub fn len(&self) -> usize {
        self.col.len()
    }
    pub fn is_empty(&self) -> bool {
        self.col.is_empty()
    }
    /// the strings by id
    pub fn col(&self) -> &StrCol {
        &self.col
    }
    pub fn into_col(self) -> StrCol {
        self.col
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_and_interner() {
        let c: StrCol = ["a", "", "bcd"].into_iter().collect();
        assert_eq!((c.len(), &c[0], &c[1], &c[2]), (3, "a", "", "bcd"));
        let (b, o) = c.parts();
        assert_eq!(StrCol::from_parts(b.to_string(), o.to_vec()), Some(c.clone()));
        assert!(StrCol::from_parts("ab".into(), vec![0, 3]).is_none());
        let mut i = Interner::new();
        assert_eq!((i.intern("x"), i.intern("y"), i.intern("x")), (0, 1, 0));
        assert_eq!((i.id("y"), i.id("z"), i.get(1)), (Some(1), None, "y"));
    }
}
