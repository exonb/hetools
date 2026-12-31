//! Deflate (RFC 1951): the input is parsed into literals and matches in small pieces (`parse`), pieces with like statistics are put
//! together into blocks (`Press::part`), and a block is written with whatever is shortest: its own codes, the fixed ones, or stored
//! (`emit`). Integers only: the same bytes on every computer, with any number of threads.
use crate::huffman::{self, codes, lengths, Hist, DISTS, LENS};
use crate::inflate::{DISTANCES, LENGTHS, ORDER};
use crate::parse::{Parser, Seq};
use std::cell::RefCell;

thread_local! {
    static PRESS: RefCell<Press> = RefCell::new(Press::default());
}

/// `c` as raw deflate appended to `out`: ended by the final block when `last`, else by a sync flush (byte-aligned, so the parts of
/// one input compressed apart join into one stream).
pub(crate) fn deflate_part(c: &[u8], level: u32, last: bool, out: &mut Vec<u8>) {
    PRESS.with_borrow_mut(|p| p.part(c, level, last, out));
}

/// Memory kept from call to call.
#[derive(Default)]
struct Press {
    parser: Parser,
    seqs: Vec<Seq>,
}

impl Press {
    fn part(&mut self, c: &[u8], level: u32, last: bool, out: &mut Vec<u8>) {
        let mut w = Writer::new(out);
        self.parser.start(c, level);
        self.seqs.clear();
        // the open block: its first byte and its statistics; all in `seqs` but the newest piece is of it
        let (mut from, mut block) = (0, Hist::default());
        let mut p = 0;
        while p < c.len() {
            let (first, at) = (self.seqs.len(), p);
            p = self.parser.piece(c, p, &mut self.seqs);
            let piece = self.parser.hist;
            if at > from {
                let both = block.plus(&piece);
                if both.cost > block.cost + piece.cost {
                    emit(&mut w, &c[from..at], &self.seqs[..first], &block, false);
                    self.seqs.drain(..first);
                    (from, block) = (at, piece);
                } else {
                    block = both;
                }
            } else {
                block = piece;
            }
            self.parser.learn(&block);
        }
        if last {
            emit(&mut w, &c[from..], &self.seqs, &block, true);
        } else {
            if from < c.len() {
                emit(&mut w, &c[from..], &self.seqs, &block, false);
            }
            // an empty stored block ends at a whole byte
            stored(&mut w, &[], false);
        }
        w.end();
        // (a small input needs little: not more is kept for every thread)
        self.seqs.clear();
        self.seqs.shrink_to(1 << 16);
    }
}

/// Bits on their way into memory. (A small value of its own: in a loop it stays in registers.)
#[derive(Clone, Copy)]
struct Bits {
    to: *mut u8,
    /// `n` bits not written yet, fewer than 8 after a flush
    acc: u64,
    n: u32,
}

impl Bits {
    #[inline(always)]
    fn put(&mut self, x: u64, n: u32) {
        debug_assert!(self.n + n < 64 && x >> n == 0);
        self.acc |= x << self.n;
        self.n += n;
    }
    /// SAFETY: 8 bytes may be written at `to`.
    #[inline(always)]
    unsafe fn flush(&mut self) {
        // SAFETY: as the caller says; `to` moves by 7 at most
        unsafe {
            self.to.cast::<u64>().write_unaligned(self.acc.to_le());
            self.to = self.to.add(self.n as usize >> 3);
        }
        self.acc >>= self.n & 56;
        self.n &= 7;
    }
}

/// Bits into the end of `out`, whose length is set from time to time.
struct Writer<'a> {
    out: &'a mut Vec<u8>,
    b: Bits,
}

impl Writer<'_> {
    fn new(out: &mut Vec<u8>) -> Writer<'_> {
        let mut w = Writer { b: Bits { to: std::ptr::null_mut(), acc: 0, n: 0 }, out };
        w.point();
        w
    }
    /// `to` at the end of `out`
    fn point(&mut self) {
        self.b.to = self.out.as_mut_ptr_range().end;
    }
    /// All written is in `out`, which has room for `bytes` more, and for the word that a flush writes.
    fn room(&mut self, bytes: usize) {
        let len = self.b.to as usize - self.out.as_ptr() as usize;
        // SAFETY: `to` started at the end of what is written, and moved over what it wrote
        unsafe { self.out.set_len(len) };
        self.out.reserve(bytes + 16);
        self.point();
    }
    fn put(&mut self, x: u64, n: u32) {
        self.room(8);
        self.b.put(x, n);
        // SAFETY: room was made
        unsafe { self.b.flush() };
    }
    /// Up to a whole byte.
    fn align(&mut self) {
        self.put(0, (8 - self.b.n) & 7);
    }
    fn end(mut self) {
        self.align();
        self.room(0);
    }
}

/// The most bytes a stored block holds.
const STORED: usize = 0xffff;

fn stored(w: &mut Writer, src: &[u8], last: bool) {
    let n = src.len().div_ceil(STORED).max(1);
    for i in 0..n {
        let b = &src[i * STORED..((i + 1) * STORED).min(src.len())];
        w.put((last && i + 1 == n) as u64, 3);
        w.align();
        w.put(b.len() as u64 | (b.len() as u64 ^ 0xffff) << 16, 32);
        w.room(b.len());
        w.out.extend_from_slice(b);
        w.point();
    }
}

/// The header of a block with its own codes: the lengths of the codes as runs.
struct Header {
    /// symbols, each with the value of its extra bits
    runs: Vec<(u8, u8)>,
    lens: usize,
    dists: usize,
    codes: usize,
    code_lens: [u8; 19],
    bits: u64,
}

/// extra bits of the symbols of a header
const RUN_BITS: [u32; 19] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 3, 7];

fn header(lens: &[u8; LENS], dists: &[u8; DISTS]) -> Header {
    let used = |l: &[u8], least: usize| l.iter().rposition(|&x| x > 0).map_or(0, |i| i + 1).max(least);
    let (n, d) = (used(lens, 257), used(dists, 1));
    let mut all = [0u8; LENS + DISTS];
    all[..n].copy_from_slice(&lens[..n]);
    all[n..n + d].copy_from_slice(&dists[..d]);
    let mut runs = Vec::with_capacity(n + d);
    for run in all[..n + d].chunk_by(|a, b| a == b) {
        let (x, mut left) = (run[0], run.len());
        if x == 0 {
            while left >= 11 {
                let k = left.min(138);
                runs.push((18, (k - 11) as u8));
                left -= k;
            }
            if left >= 3 {
                runs.push((17, (left - 3) as u8));
                left = 0;
            }
        } else {
            runs.push((x, 0));
            left -= 1;
            while left >= 3 {
                // (not so many that one or two are left over)
                let k = if left == 7 || left == 8 { left - 3 } else { left.min(6) };
                runs.push((16, (k - 3) as u8));
                left -= k;
            }
        }
        runs.extend(std::iter::repeat_n((x, 0), left));
    }
    let mut freq = [0u32; 19];
    runs.iter().for_each(|r| freq[r.0 as usize] += 1);
    let mut code_lens = [0u8; 19];
    lengths(&freq, 7, &mut code_lens);
    let codes = ORDER.iter().rposition(|&i| code_lens[i as usize] > 0).map_or(4, |i| (i + 1).max(4));
    let bits = 14 + 3 * codes as u64 + (0..19).map(|i| freq[i] as u64 * (code_lens[i] as u32 + RUN_BITS[i]) as u64).sum::<u64>();
    Header { runs, lens: n, dists: d, codes, code_lens, bits }
}

/// The most bits of a code for literals and lengths (15 are allowed): four literals and what is at hand fit in a word.
const LONGEST: u32 = 14;

fn emit(w: &mut Writer, src: &[u8], seqs: &[Seq], h: &Hist, last: bool) {
    let (mut lens, mut dists) = ([0u8; LENS], [0u8; DISTS]);
    lengths(&h.lens, LONGEST, &mut lens);
    lengths(&h.dists, 15, &mut dists);
    let head = header(&lens, &dists);
    let extra = (0..29).map(|i| h.lens[257 + i] as u64 * LENGTHS[i].1 as u64).sum::<u64>() + (0..30).map(|i| h.dists[i] as u64 * DISTANCES[i].1 as u64).sum::<u64>();
    let bits = |l: &[u8], d: &[u8]| {
        let of = |f: &[u32], l: &[u8]| f.iter().zip(l).map(|(&f, &l)| f as u64 * l as u64).sum::<u64>();
        of(&h.lens, l) + of(&h.dists, d) + extra
    };
    let own = head.bits + bits(&lens, &dists);
    let fixed = bits(&huffman::FIXED_LENS, &huffman::FIXED_DISTS);
    let plain = src.len().div_ceil(STORED) as u64 * 40 + 8 * src.len() as u64;
    if plain < own.min(fixed) {
        return stored(w, src, last);
    }
    w.room((own.min(fixed) / 8) as usize + 16);
    let mut b = w.b;
    b.put(last as u64, 1);
    if fixed <= own {
        b.put(1, 2);
        (lens, dists) = (huffman::FIXED_LENS, huffman::FIXED_DISTS);
    } else {
        b.put(2, 2);
        b.put((head.lens - 257) as u64 | (head.dists as u64 - 1) << 5 | (head.codes as u64 - 4) << 10, 14);
        let mut code = [0u32; 19];
        codes(&head.code_lens, &mut code);
        // SAFETY: room for the whole block and 16 bytes more was made, here and below
        unsafe {
            b.flush();
            for &i in &ORDER[..head.codes] {
                b.put(head.code_lens[i as usize] as u64, 3);
                b.flush();
            }
            for &(s, x) in &head.runs {
                b.put(code[s as usize] as u64, head.code_lens[s as usize] as u32);
                b.put(x as u64, RUN_BITS[s as usize]);
                b.flush();
            }
        }
    }
    // SAFETY: as above
    w.b = unsafe { body(b, src, seqs, &lens, &dists) };
}

/// base and extra bits of a distance's symbol
static EXTRA: [(u16, u32); 32] = {
    let mut t = [(0, 0); 32];
    let mut i = 0;
    while i < DISTS {
        t[i] = (DISTANCES[i].0, DISTANCES[i].1 as u32);
        i += 1;
    }
    t
};

/// The symbols of a block. SAFETY: there is room for all of them and 8 bytes more.
#[inline(never)]
unsafe fn body(w: Bits, src: &[u8], seqs: &[Seq], lens: &[u8; LENS], dists: &[u8; DISTS]) -> Bits {
    #[cfg(target_arch = "x86_64")]
    if crate::backend::wide() {
        #[target_feature(enable = "avx2,bmi1,bmi2")]
        unsafe fn wide(w: Bits, src: &[u8], seqs: &[Seq], lens: &[u8; LENS], dists: &[u8; DISTS]) -> Bits {
            // SAFETY: as the caller of `body` says
            unsafe { symbols(w, src, seqs, lens, dists) }
        }
        // SAFETY: the features were just seen; the room as the caller says
        return unsafe { wide(w, src, seqs, lens, dists) };
    }
    // SAFETY: as the caller says
    unsafe { symbols(w, src, seqs, lens, dists) }
}

/// SAFETY: as `body`.
#[inline(always)]
unsafe fn symbols(mut w: Bits, src: &[u8], seqs: &[Seq], lens: &[u8; LENS], dists: &[u8; DISTS]) -> Bits {
    /// a code (with extra bits) and how many bits it has, in one word
    const BITS: u32 = 24;
    let pack = |code: u32, n: u32| code | n << BITS;
    let mut code = [0u32; LENS];
    codes(lens, &mut code);
    let mut lits = [0u32; 256];
    for i in 0..256 {
        lits[i] = pack(code[i], lens[i] as u32);
    }
    let mut lengths = [0u32; 256];
    for (i, &(base, extra)) in LENGTHS.iter().enumerate() {
        let l = lens[257 + i] as u32;
        // (length 258 has a symbol of its own, which comes after the one that could also say it)
        for x in 0..1usize << extra {
            if let Some(to) = lengths.get_mut(base as usize - 3 + x) {
                *to = pack(code[257 + i] | (x as u32) << l, l + extra as u32);
            }
        }
    }
    let mut code_d = [0u32; DISTS];
    codes(dists, &mut code_d);
    let mut slots = [0u32; 32];
    for i in 0..DISTS {
        slots[i] = pack(code_d[i], dists[i] as u32);
    }
    // both as one: `b` after `a`, each a word of bits and how many they are
    let join = |a: (u64, u32), b: (u64, u32)| (a.0 | b.0 << a.1, a.1 + b.1);
    let of = |x: u32| ((x & ((1 << BITS) - 1)) as u64, x >> BITS);
    let mut at = 0;
    // SAFETY: at most 7 + 4 * LONGEST or 7 + 20 + 28 bits are at hand before a flush, whose room the caller made
    unsafe {
        for s in seqs {
            let (fours, rest) = src[at..at + s.lit as usize].as_chunks::<4>();
            for t in fours {
                let [a, b, c, d] = t.map(|b| of(lits[b as usize]));
                let (x, n) = join(join(a, b), join(c, d));
                w.put(x, n);
                w.flush();
            }
            at += s.lit as usize;
            if !rest.is_empty() {
                // one to three, without a jump that depends on how many
                let b = match src.get(at - rest.len()..at - rest.len() + 4) {
                    Some(b) => [b[1], b[2]],
                    None => std::array::from_fn(|i| rest.get(i + 1).copied().unwrap_or(0)),
                };
                let second = if rest.len() > 1 { lits[b[0] as usize] } else { 0 };
                let third = if rest.len() > 2 { lits[b[1] as usize] } else { 0 };
                let (x, n) = join(join(of(lits[rest[0] as usize]), of(second)), of(third));
                w.put(x, n);
                w.flush();
            }
            if s.len > 0 {
                let slot = s.slot as usize & 31;
                let (x, n) = join(of(lengths[(s.len as usize - 3) & 255]), of(slots[slot]));
                let (base, extra) = EXTRA[slot];
                let (x, n) = join((x, n), ((s.dist - base) as u64, extra));
                w.put(x, n);
                w.flush();
                at += s.len as usize;
            }
        }
        debug_assert_eq!(at, src.len());
        w.put(code[256] as u64, lens[256] as u32);
        w.flush();
    }
    w
}
