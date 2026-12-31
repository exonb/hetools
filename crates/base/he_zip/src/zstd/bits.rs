//! The bit streams: written forwards, read backwards from their last bit.
use crate::copy::u64_at;

/// Reads a stream from its end. The 64 bits held are shifted up as they are used.
#[derive(Clone, Copy)]
pub(super) struct Back<'a> {
    z: &'a [u8],
    /// first byte of the stream; at least 8 bytes of the input lie before it
    start: usize,
    /// the 8 bytes held, and how many of their bits are used
    pub at: usize,
    bits: u64,
    used: u32,
}

impl<'a> Back<'a> {
    /// The stream `z[start..end]`; its last byte holds the bit that marks the end.
    #[inline]
    pub(super) fn new(z: &'a [u8], start: usize, end: usize) -> Option<Back<'a>> {
        if start < 8 || end <= start || end > z.len() || z[end - 1] == 0 {
            return None;
        }
        let used = z[end - 1].leading_zeros() + 1;
        Some(Back { z, start, at: end - 8, bits: u64_at(z, end - 8) << used, used })
    }

    /// The same stream from another place: the 8 bytes at `at`, `used` of their bits used.
    pub(super) fn resume(z: &'a [u8], start: usize, at: usize, used: u32) -> Back<'a> {
        Back { z, start, at, bits: u64_at(z, at) << used, used }
    }

    /// Make at least 57 bits ready. False when more was used than there is.
    #[inline(always)]
    pub(super) fn fill(&mut self) -> bool {
        let back = (self.used >> 3) as usize;
        if back > self.at + 8 - self.start {
            return false;
        }
        self.at -= back;
        self.used &= 7;
        // SAFETY: at + 8 >= start >= 8 held after the check, and `at` only goes down from end - 8
        let w = unsafe { self.z.as_ptr().add(self.at).cast::<u64>().read_unaligned() };
        self.bits = u64::from_le(w) << self.used;
        true
    }

    /// The next `n` bits (at most 56, and no more than are ready).
    #[inline(always)]
    pub(super) fn take(&mut self, n: u32) -> u64 {
        let v = (self.bits >> 1) >> (63 - n);
        self.skip(n);
        v
    }
    /// The next `n` bits, 1 to 56, not used up.
    #[inline(always)]
    pub(super) fn peek(&self, n: u32) -> u64 {
        self.bits >> (64 - n)
    }
    #[inline(always)]
    pub(super) fn skip(&mut self, n: u32) {
        self.bits <<= n;
        self.used += n;
    }

    /// bits not used yet (negative: used too many)
    pub(super) fn left(&self) -> isize {
        (self.at as isize + 8 - self.start as isize) * 8 - self.used as isize
    }
}

/// Writes bits forwards, behind what `out` holds; `finish` hands them over.
pub(super) struct Writer<'a> {
    out: &'a mut Vec<u8>,
    /// the bytes written, those of `out` included, and the room there is
    to: *mut u8,
    len: usize,
    cap: usize,
    acc: u64,
    n: u32,
}

impl<'a> Writer<'a> {
    pub(super) fn new(out: &'a mut Vec<u8>) -> Writer<'a> {
        Writer { to: out.as_mut_ptr(), len: out.len(), cap: out.capacity(), out, acc: 0, n: 0 }
    }

    /// `v < 2^bits`; at most 56 bits between two calls of `flush`.
    #[inline(always)]
    pub(super) fn put(&mut self, v: u64, bits: u32) {
        debug_assert!(v >> bits == 0 && self.n + bits <= 64);
        self.acc |= v << self.n;
        self.n += bits;
    }

    #[inline(always)]
    pub(super) fn flush(&mut self) {
        if self.cap - self.len < 8 {
            self.grow();
        }
        // SAFETY: 8 bytes of room; the whole bytes of them (at most 7: n < 64) are kept
        unsafe { self.to.add(self.len).cast::<u64>().write_unaligned(self.acc.to_le()) };
        self.len += (self.n >> 3) as usize;
        self.acc >>= self.n & 56;
        self.n &= 7;
    }

    #[cold]
    fn grow(&mut self) {
        // SAFETY: `len` bytes were written
        unsafe { self.out.set_len(self.len) };
        self.out.reserve(self.len / 4 + 64);
        (self.to, self.cap) = (self.out.as_mut_ptr(), self.out.capacity());
    }

    /// The bit that marks the end (`close`), or none, and zeros up to a whole byte.
    pub(super) fn finish(mut self, close: bool) {
        self.flush();
        self.put(close as u64, close as u32);
        self.n = (self.n + 7) & !7;
        self.flush();
        // SAFETY: `len` bytes were written
        unsafe { self.out.set_len(self.len) };
    }
}
