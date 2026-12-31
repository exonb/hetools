//! Finite state entropy coding (section 4.1): a distribution, its description in the stream, and the tables made from it.
use super::bits::Writer;

/// largest accuracy of a table
pub(super) const MAX_LOG: u32 = 9;
/// symbols of the largest alphabet (match lengths)
pub(super) const SYMBOLS: usize = 53;

/// How the `1 << log` cells are shared by the symbols; -1: one cell at the end of the table.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Shares {
    pub of: [i16; SYMBOLS],
    pub n: usize,
    pub log: u32,
}

impl Shares {
    pub(super) const fn fixed(s: &[i16], log: u32) -> Shares {
        let mut of = [0; SYMBOLS];
        let mut i = 0;
        while i < s.len() {
            of[i] = s[i];
            i += 1;
        }
        Shares { of, n: s.len(), log }
    }

    /// Read a description; also the bytes it takes.
    pub(super) fn read(z: &[u8], symbols: usize, max_log: u32) -> Option<(Shares, usize)> {
        let mut at = 0usize;
        // (bits past the end are zeros here; the length is checked at the end)
        let peek = |at: usize, n: u32| {
            let mut w = [0u8; 4];
            for (i, b) in w.iter_mut().enumerate() {
                *b = z.get(at / 8 + i).copied().unwrap_or(0);
            }
            u32::from_le_bytes(w) >> (at % 8) & ((1 << n) - 1)
        };
        let log = peek(0, 4) + 5;
        at += 4;
        if log > max_log {
            return None;
        }
        let mut s = Shares { of: [0; SYMBOLS], n: 0, log };
        let mut left = 1i32 << log;
        while left > 0 {
            if s.n >= symbols {
                return None;
            }
            // a value of 0 to left + 1; the smallest ones take one bit less
            let top = left as u32 + 1;
            let bits = top.ilog2() + 1;
            let short = (1 << bits) - 1 - top;
            let v = peek(at, bits);
            let low = v & ((1 << (bits - 1)) - 1);
            let v = if low < short {
                at += bits as usize - 1;
                low
            } else {
                at += bits as usize;
                if v >> (bits - 1) != 0 { v - short } else { v }
            };
            let p = v as i32 - 1;
            s.of[s.n] = p as i16;
            s.n += 1;
            left -= p.abs();
            if p == 0 {
                loop {
                    let more = peek(at, 2);
                    at += 2;
                    s.n += more as usize;
                    if more < 3 {
                        break;
                    }
                    if s.n >= symbols {
                        return None;
                    }
                }
            }
        }
        let bytes = at.div_ceil(8);
        (left == 0 && bytes <= z.len()).then_some((s, bytes))
    }

    /// Write the description.
    pub(super) fn write(&self, out: &mut Vec<u8>) {
        let mut w = Writer::new(out);
        w.put(self.log as u64 - 5, 4);
        let mut left = 1i32 << self.log;
        let mut i = 0;
        while left > 0 {
            let top = left as u32 + 1;
            let bits = top.ilog2() + 1;
            let short = (1 << bits) - 1 - top;
            let v = (self.of[i] + 1) as u32;
            if v < short {
                w.put(v as u64, bits - 1);
            } else {
                w.put((if v >> (bits - 1) != 0 { v + short } else { v }) as u64, bits);
            }
            left -= self.of[i].abs() as i32;
            i += 1;
            if v == 1 {
                let mut zeros = self.of[i..].iter().take_while(|&&x| x == 0).count();
                i += zeros;
                loop {
                    w.put(zeros.min(3) as u64, 2);
                    w.flush();
                    if zeros < 3 {
                        break;
                    }
                    zeros -= 3;
                }
            }
            w.flush();
        }
        w.finish(false);
    }

    /// Shares close to the counts `c` (two symbols at least), in a table of `1 << log` cells: the shares rounded down, then what
    /// is left over or missing where it changes the size of the coded symbols for the better.
    pub(super) fn from_counts(c: &[u32], log: u32) -> Shares {
        let n = c.iter().rposition(|&x| x > 0).map_or(0, |i| i + 1);
        let total: u64 = c.iter().map(|&x| x as u64).sum();
        let mut s = Shares { of: [0; SYMBOLS], n, log };
        let mut left = 1i32 << log;
        for (of, &c) in s.of.iter_mut().zip(&c[..n]) {
            if c > 0 {
                let whole = ((c as u64) << log) / total;
                *of = if whole == 0 { -1 } else { whole as i16 };
                left -= of.abs() as i32;
            }
        }
        // bits gained by one more cell: c * log2((f + 1) / f)
        let gain = |c: u32, f: i16| c as f32 * (1.0 + 1.0 / f as f32).log2();
        while left != 0 {
            let up = left > 0;
            let mut best = (f32::MAX, 0);
            for (i, &c) in c[..n].iter().enumerate() {
                let f = s.of[i].abs();
                if c == 0 || (!up && f < 2) {
                    continue;
                }
                let g = if up { -gain(c, f) } else { gain(c, f - 1) };
                if g < best.0 {
                    best = (g, i);
                }
            }
            let f = &mut s.of[best.1];
            *f = f.abs() + if up { 1 } else { -1 };
            left += if up { -1 } else { 1 };
        }
        s
    }

    /// bits that the symbols counted in `c` take, None when one of them has no share
    pub(super) fn cost(&self, c: &[u32]) -> Option<f32> {
        let mut bits = 0.0;
        for (i, &c) in c.iter().enumerate().filter(|x| *x.1 > 0) {
            if i >= self.n || self.of[i] == 0 {
                return None;
            }
            bits += c as f32 * (self.log as f32 - (self.of[i].abs() as f32).log2());
        }
        Some(bits)
    }

    /// The symbol of every cell.
    fn spread(&self) -> [u8; 1 << MAX_LOG] {
        let size = 1usize << self.log;
        let mut t = [0u8; 1 << MAX_LOG];
        let mut top = size;
        for (s, &f) in self.of.iter().enumerate().take(self.n) {
            if f < 0 {
                top -= 1;
                t[top] = s as u8;
            }
        }
        let step = (size >> 1) + (size >> 3) + 3;
        let mut p = 0;
        for (s, &f) in self.of.iter().enumerate().take(self.n) {
            for _ in 0..f {
                t[p] = s as u8;
                loop {
                    p = (p + step) & (size - 1);
                    if p < top {
                        break;
                    }
                }
            }
        }
        t
    }
}

/// A cell of a decoding table: what its symbol stands for (a value and the bits to add to it) and the way to the next cell.
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub(super) struct Cell {
    pub base: u32,
    pub next: u16,
    pub extra: u8,
    pub bits: u8,
}

pub(super) struct Decoder {
    pub t: [Cell; 1 << MAX_LOG],
    pub log: u32,
}

impl Decoder {
    pub(super) fn new(s: &Shares, code: impl Fn(u8) -> (u32, u8)) -> Decoder {
        let of = s.spread();
        let mut next = s.of.map(|x| x.unsigned_abs() as u32);
        let mut t = [Cell::default(); 1 << MAX_LOG];
        for (c, &s_) in t.iter_mut().zip(&of).take(1 << s.log) {
            let x = &mut next[s_ as usize];
            let bits = s.log - x.ilog2();
            let (base, extra) = code(s_);
            *c = Cell { base, extra, bits: bits as u8, next: ((*x << bits) - (1 << s.log)) as u16 };
            *x += 1;
        }
        Decoder { t, log: s.log }
    }
    /// A table of one symbol, which takes no bits.
    pub(super) fn one((base, extra): (u32, u8)) -> Decoder {
        let mut t = [Cell::default(); 1 << MAX_LOG];
        t[0] = Cell { base, extra, bits: 0, next: 0 };
        Decoder { t, log: 0 }
    }
}

/// The encoder's side. A state is a number from `size` to `2 * size - 1`; a symbol with `f` cells brings it down to
/// `f..2 * f` by giving bits away, and the cell of that number (in the order of the table) is the next state.
#[derive(Clone)]
pub(super) struct Encoder {
    next: [u16; 1 << MAX_LOG],
    /// per symbol: `(state + bits) >> 16` is the number of bits to give, `(state >> that) + at` the place in `next`
    sym: [(u32, i32); SYMBOLS],
    first: [u16; SYMBOLS],
    log: u32,
}

impl Encoder {
    pub(super) fn new(s: &Shares) -> Encoder {
        let size = 1u32 << s.log;
        let mut e = Encoder { next: [0; 1 << MAX_LOG], sym: [(0, 0); SYMBOLS], first: [0; SYMBOLS], log: s.log };
        let mut from = [0usize; SYMBOLS];
        let mut sum = 0;
        for (i, at) in from.iter_mut().enumerate().take(s.n) {
            let f = s.of[i].unsigned_abs() as u32;
            *at = sum;
            if f > 0 {
                // k bits bring size..f << (k + 1) into f..2 * f, one bit less the states below f << k
                let k = s.log - f.ilog2();
                e.sym[i] = ((k << 16).wrapping_sub(f << k), sum as i32 - f as i32);
            }
            sum += f as usize;
        }
        let start = from;
        for (p, &x) in s.spread().iter().enumerate().take(size as usize) {
            e.next[from[x as usize]] = (size as usize + p) as u16;
            from[x as usize] += 1;
        }
        e.first = start.map(|at| e.next[at & ((1 << MAX_LOG) - 1)]);
        e
    }
    /// A table of one symbol: no bits at all.
    pub(super) fn one() -> Encoder {
        Encoder { next: [0; 1 << MAX_LOG], sym: [(0, 0); SYMBOLS], first: [0; SYMBOLS], log: 0 }
    }

    /// The state to begin with, which stands for `s`: its first cell, whose way on takes at least one bit.
    pub(super) fn first(&self, s: u8) -> u32 {
        self.first[s as usize] as u32
    }
    #[inline(always)]
    pub(super) fn put(&self, state: &mut u32, s: u8, w: &mut Writer) {
        let (bits, at) = self.sym[s as usize];
        let n = state.wrapping_add(bits) >> 16;
        w.put((*state & ((1 << n) - 1)) as u64, n);
        *state = self.next[((*state >> n) as i32 + at) as usize & ((1 << MAX_LOG) - 1)] as u32;
    }
    /// The last state, from which the decoder starts.
    pub(super) fn end(&self, state: u32, w: &mut Writer) {
        w.put(state as u64 & ((1 << self.log) - 1), self.log);
    }
}
