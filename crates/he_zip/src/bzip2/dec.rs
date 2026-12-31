//! Decoding of one block.
use super::{crc, BLOCK, GROUP, SYMBOLS};
use crate::backend::bad;
use std::io;

/// longest code
const MAX_BITS: usize = 20;
/// bits looked up at once
const LOOK: usize = 11;
/// tables in use, and groups that a block can have (a file may name more, which mean nothing)
const TABLES: usize = 6;
const GROUPS: usize = 18002;

/// Reads bits, the highest of a byte first; zeros behind the end.
pub(super) struct Bits<'a> {
    z: &'a [u8],
    /// the next byte to load
    next: usize,
    /// the bits held, from the top down, and their number
    bits: u64,
    n: u32,
}

impl<'a> Bits<'a> {
    pub(super) fn new(z: &'a [u8], at: usize) -> Bits<'a> {
        let mut b = Bits { z, next: at / 8, bits: 0, n: 0 };
        b.take((at % 8) as u32);
        b
    }
    /// At least 56 bits.
    #[inline(always)]
    fn fill(&mut self) {
        if let Some(w) = self.z.get(self.next..).and_then(|z| z.first_chunk::<8>()) {
            self.bits |= u64::from_be_bytes(*w) >> self.n;
            self.next += ((63 - self.n) >> 3) as usize;
            self.n |= 56;
        } else {
            while self.n <= 56 {
                self.bits |= (self.z.get(self.next).copied().unwrap_or(0) as u64) << (56 - self.n);
                self.next += 1;
                self.n += 8;
            }
        }
    }
    #[inline(always)]
    fn skip(&mut self, n: u32) {
        self.bits <<= n;
        self.n -= n;
    }
    /// `n` bits, 24 at most
    #[inline(always)]
    pub(super) fn take(&mut self, n: u32) -> u64 {
        if self.n < 24 {
            self.fill();
        }
        let v = self.bits >> 1 >> (63 - n);
        self.skip(n);
        v
    }
    /// place in the input, in bits
    pub(super) fn at(&self) -> usize {
        self.next * 8 - self.n as usize
    }
}

/// Every place (in bits) where the mark of a block is seen.
pub(super) fn starts(z: &[u8]) -> Vec<usize> {
    // the second byte of the 7 that hold the mark is one of 8 values, by the shift
    let mut may = [0u8; 256];
    for s in 0..8 {
        may[(BLOCK >> (40 - s)) as usize & 255] |= 1 << s;
    }
    let mut v = Vec::new();
    for i in 1..z.len() {
        let m = may[z[i] as usize];
        if m == 0 {
            continue;
        }
        let w = (0..8).fold(0u64, |w, k| w << 8 | z.get(i - 1 + k).copied().unwrap_or(0) as u64);
        for s in (0..8).filter(|s| m >> s & 1 != 0) {
            if w >> (8 + s) & ((1 << 48) - 1) == BLOCK {
                v.push((i - 1) * 8 + 8 - s);
            }
        }
    }
    v.sort_unstable();
    v
}

/// A decoding table: per `LOOK` bits the symbol and its length, longer codes by the largest code of each length.
struct Table {
    look: [u16; 1 << LOOK],
    /// per length the end of its codes, set to the top of 20 bits, and what brings a code to its place among the symbols
    end: [u32; MAX_BITS + 2],
    base: [i32; MAX_BITS + 2],
    order: [u16; SYMBOLS],
}

impl Table {
    fn new(len: &[u8]) -> Table {
        let mut t = Table { look: [0; 1 << LOOK], end: [0; MAX_BITS + 2], base: [0; MAX_BITS + 2], order: [0; SYMBOLS] };
        let (mut code, mut k) = (0u32, 0usize);
        for l in 1..=MAX_BITS {
            t.base[l] = k as i32 - code as i32;
            for (s, _) in len.iter().enumerate().filter(|x| *x.1 as usize == l) {
                t.order[k] = s as u16;
                k += 1;
                if l <= LOOK {
                    let from = (code as usize) << (LOOK - l);
                    // (codes of lengths that no tree has run over the end; they are not found, or found wrong as they were meant)
                    if let Some(c) = t.look.get_mut(from..from + (1 << (LOOK - l))) {
                        c.fill((s as u16) << 5 | l as u16);
                    }
                }
                code = code.saturating_add(1);
            }
            t.end[l] = code.saturating_mul(1 << (MAX_BITS - l));
            code = code.saturating_mul(2);
        }
        t.end[MAX_BITS + 1] = u32::MAX;
        t
    }

    /// The next symbol; at least 20 bits must be ready.
    #[inline(always)]
    fn next(&self, b: &mut Bits) -> Option<usize> {
        let x = self.look[(b.bits >> (64 - LOOK)) as usize];
        if x != 0 {
            b.skip(x as u32 & 31);
            return Some(x as usize >> 5);
        }
        self.long(b)
    }
    #[cold]
    fn long(&self, b: &mut Bits) -> Option<usize> {
        let v = (b.bits >> (64 - MAX_BITS)) as u32;
        let l = (1..=MAX_BITS).find(|&l| v < self.end[l])?;
        b.skip(l as u32);
        let k = (v >> (MAX_BITS - l)) as i32 + self.base[l];
        self.order.get(k as usize).map(|&s| s as usize)
    }
}

pub(super) struct Block {
    pub raw: Vec<u8>,
    pub sum: u32,
    /// where it ends, in bits
    pub end: usize,
    /// bytes of the block before its runs are written out
    pub size: usize,
}

/// Decode the block whose mark ends at bit `at`; a content beyond `max` bytes is cut (one byte behind it or more).
pub(super) fn block(z: &[u8], at: usize, max: usize) -> io::Result<Block> {
    let damaged = || bad("bzip2: damaged block, or its end is missing");
    let mut b = Bits::new(z, at);
    let sum = (b.take(16) << 16 | b.take(16)) as u32;
    if b.take(1) != 0 {
        return Err(bad("bzip2: randomised blocks (written before 1999) are not supported"));
    }
    let first = b.take(24) as usize;
    // the bytes in use: 16 bits for the ranges of 16, then 16 bits for each of them
    let ranges = b.take(16);
    let mut seen = [0u8; 256];
    let mut kinds = 0;
    for r in (0..16).filter(|r| ranges >> (15 - r) & 1 != 0) {
        let m = b.take(16);
        for x in (0..16).filter(|x| m >> (15 - x) & 1 != 0) {
            seen[kinds] = (r * 16 + x) as u8;
            kinds += 1;
        }
    }
    let tables = b.take(3) as usize;
    let groups = b.take(15) as usize;
    if kinds == 0 || !(2..=TABLES).contains(&tables) || groups == 0 {
        return Err(damaged());
    }
    let mut order = [0u8, 1, 2, 3, 4, 5];
    let mut choice = Vec::with_capacity(groups.min(GROUPS));
    for k in 0..groups {
        let mut j = 0;
        while b.take(1) != 0 {
            j += 1;
            if j >= tables {
                return Err(damaged());
            }
        }
        order[..=j].rotate_right(1);
        if k < GROUPS {
            choice.push(order[0]);
        }
    }
    let symbols = kinds + 2;
    let mut t = Vec::with_capacity(tables);
    for _ in 0..tables {
        let mut len = [0u8; SYMBOLS];
        let mut l = b.take(5) as i32;
        for x in &mut len[..symbols] {
            loop {
                if !(1..=MAX_BITS as i32).contains(&l) {
                    return Err(damaged());
                }
                if b.take(1) == 0 {
                    break;
                }
                l += 1 - 2 * b.take(1) as i32;
            }
            *x = l as u8;
        }
        t.push(Table::new(&len[..symbols]));
    }
    if b.at() > z.len() * 8 {
        return Err(damaged());
    }

    // symbols: runs of the byte in front (numbers in the digits 1 and 2), places in the list of bytes last seen, the end
    const SIZE: usize = 900_000;
    let mut tt: Vec<u32> = Vec::with_capacity(SIZE.min((z.len() * 8 - b.at()).saturating_mul(64)));
    let mut count = [0u32; 256];
    let (mut run, mut digit) = (0usize, 0u32);
    let end = kinds + 1;
    'all: {
        // (the choice runs out before the end comes: damaged)
        for &c in &choice {
            let t = &t[c as usize];
            for _ in 0..GROUP {
                if b.n < MAX_BITS as u32 {
                    b.fill();
                }
                let s = t.next(&mut b).ok_or_else(damaged)?;
                if s < 2 {
                    if digit > 20 {
                        return Err(damaged());
                    }
                    run += (s + 1) << digit;
                    digit += 1;
                    continue;
                }
                if run > 0 {
                    if run > SIZE - tt.len() {
                        return Err(damaged());
                    }
                    count[seen[0] as usize] += run as u32;
                    tt.resize(tt.len() + run, seen[0] as u32);
                    (run, digit) = (0, 0);
                }
                if s == end {
                    break 'all;
                }
                if tt.len() == SIZE {
                    return Err(damaged());
                }
                let x = to_front(&mut seen, s - 1);
                count[x as usize] += 1;
                tt.push(x as u32);
            }
        }
        return Err(damaged());
    }
    let n = tt.len();
    if b.at() > z.len() * 8 || first >= n.max(1) {
        return Err(damaged());
    }
    let mut out = Vec::new();
    if n > 0 {
        // the sorted order turned back: from every place to the one that follows it in the content
        let mut from = [0u32; 256];
        for i in 1..256 {
            from[i] = from[i - 1] + count[i - 1];
        }
        for i in 0..n {
            let at = &mut from[(tt[i] & 255) as usize];
            tt[*at as usize] |= (i as u32) << 8;
            *at += 1;
        }
        write(&tt, first, max, &mut out).ok_or_else(damaged)?;
    }
    if out.len() <= max && crc(&out) != sum {
        return Err(bad("bzip2: wrong checksum of a block"));
    }
    Ok(Block { raw: out, sum, end: b.at(), size: n })
}

/// Take byte `k` of the list to its front.
#[inline(always)]
fn to_front(seen: &mut [u8; 256], k: usize) -> u8 {
    let x = seen[k];
    if k < 16 {
        for i in (1..=k).rev() {
            seen[i] = seen[i - 1];
        }
    } else {
        seen.copy_within(0..k, 1);
    }
    seen[0] = x;
    x
}

/// Follow the places from `first` on, and write out the runs: 4 equal bytes are followed by the number of further ones.
fn write(tt: &[u32], first: usize, max: usize, out: &mut Vec<u8>) -> Option<()> {
    let n = tt.len();
    out.reserve(n.min(max) + 1);
    let mut p = *tt.get(first)? as usize >> 8;
    let (mut last, mut same) = (256usize, 0u32);
    for _ in 0..n {
        let x = tt[p] as usize;
        p = x >> 8;
        let x = x & 255;
        if same == 4 {
            out.resize(out.len() + x, last as u8);
            (last, same) = (256, 0);
            if out.len() > max {
                return Some(());
            }
            continue;
        }
        same = if x == last { same + 1 } else { 1 };
        last = x;
        out.push(x as u8);
    }
    // (a block that ends with 4 equal bytes has no number behind them: written so by no one, but it can be read)
    Some(())
}
