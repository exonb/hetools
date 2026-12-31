//! The encoding of handshake messages: numbers with the highest byte first, lengths before contents.
use crate::types::Alert;

type Result<T> = std::result::Result<T, Alert>;

/// Reads what the other side sent; whatever is too short is a decode_error.
pub struct Wire<'a>(pub &'a [u8]);

impl<'a> Wire<'a> {
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n).ok_or(Alert::DECODE_ERROR)?;
        self.0 = b;
        Ok(a)
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.take(N)?.try_into().expect("N bytes"))
    }

    /// A number of N bytes.
    pub fn number<const N: usize>(&mut self) -> Result<usize> {
        Ok(self.take(N)?.iter().fold(0, |x, b| x << 8 | *b as usize))
    }

    pub fn u16(&mut self) -> Result<u16> {
        Ok(self.number::<2>()? as u16)
    }

    /// Contents with a length of N bytes before them.
    pub fn framed<const N: usize>(&mut self) -> Result<&'a [u8]> {
        let n = self.number::<N>()?;
        self.take(n)
    }

    pub fn end(&self) -> Result<()> {
        if self.0.is_empty() { Ok(()) } else { Err(Alert::DECODE_ERROR) }
    }
}

/// Items one after the other until the end.
pub fn all<'a, T>(data: &'a [u8], mut item: impl FnMut(&mut Wire<'a>) -> Result<T>) -> Result<Vec<T>> {
    let mut w = Wire(data);
    let mut o = Vec::new();
    while !w.0.is_empty() {
        o.push(item(&mut w)?);
    }
    Ok(o)
}

/// Numbers of 16 bits, at least one.
pub fn numbers(data: &[u8]) -> Result<Vec<u16>> {
    if data.is_empty() {
        return Err(Alert::DECODE_ERROR);
    }
    all(data, Wire::u16)
}

/// What `f` writes, with its length in N bytes before it.
pub fn frame<const N: usize>(o: &mut Vec<u8>, f: impl FnOnce(&mut Vec<u8>)) {
    let at = o.len();
    o.extend([0; N]);
    f(o);
    let n = o.len() - at - N;
    assert!(n >> (8 * N) == 0, "too long to be sent");
    o[at..at + N].copy_from_slice(&n.to_be_bytes()[size_of::<usize>() - N..]);
}

pub fn put(o: &mut Vec<u8>, x: u16) {
    o.extend(x.to_be_bytes());
}
