//! The input as literals and matches: with a few candidates per place (levels 1-4), or with chains of them (above).
//!
//! Matches are judged by the bits they save: what the literals they stand for would cost, less what they cost themselves, by the
//! statistics of the block so far. In data of few letters (bases, qualities) a short match far away costs more than its literals.
use crate::huffman::{log2, slot, Hist, LEN_SYMBOL};
use crate::inflate::{DISTANCES, LENGTHS, WINDOW};

/// `lit` literals, then a match (none: `len` 0) of `len` bytes from `dist` before
#[derive(Clone, Copy)]
pub(crate) struct Seq {
    pub(crate) lit: u16,
    pub(crate) len: u16,
    pub(crate) dist: u16,
    /// the symbol of the distance
    pub(crate) slot: u8,
}

/// The longest match.
const MOST: usize = 258;
/// A piece ends after about so many literals, or half as many matches.
const PIECE: usize = 4096;
const QUICK_PIECE: usize = 4 * PIECE;
/// No matches start in the last bytes: words of this size are read.
const TAIL: usize = 16;

/// costs in 1/16 bit
const BIT: u32 = 16;

#[derive(Clone, Copy)]
struct Way {
    /// candidates looked at, at most; half of them for the next place, a quarter after a match of `good` bytes
    depth: u32,
    good: usize,
    /// a match this long is taken as it is
    enough: usize,
}

pub(crate) struct Parser {
    level: u32,
    way: Way,
    /// Positions are kept with `base` added, which grows from input to input: what an earlier one left behind is too far away.
    base: u32,
    /// the last position with a hash of 3 or 4 bytes, and the last ones with a longer hash
    short: Box<[u32; 1 << SHORT_BITS]>,
    head: Box<[u32; 1 << HEAD_BITS]>,
    /// how far back the position before with the same hash is, by position (too far: `u16::MAX`)
    prev: Box<[u16; WINDOW]>,
    cost: Costs,
    /// what the literals before a place cost together, for the last places before `summed`
    sums: [u32; SUMS],
    summed: usize,
    /// the statistics of the piece
    pub(crate) hist: Hist,
}

struct Costs {
    lits: [u32; 256],
    /// a literal, on the average
    lit: u32,
    /// by length less 3, and by symbol of the distance, with the extra bits
    lens: [u32; 256],
    dists: [u32; 32],
}

const SHORT_BITS: u32 = 15;
const HEAD_BITS: u32 = 15;
const SUMS: usize = 256;
/// what a match has to save, in 1/16 bit: it is in the way of a better one that starts within it
const LEAST: i32 = 32;
/// Literals are counted one by one so far; beyond, on the average.
const EXACT: usize = 32;

impl Default for Parser {
    fn default() -> Parser {
        Parser {
            level: 0,
            way: Way { depth: 0, good: 0, enough: 0 },
            base: 1 << 16,
            short: Box::new([0; 1 << SHORT_BITS]),
            head: Box::new([0; 1 << HEAD_BITS]),
            prev: Box::new([0; WINDOW]),
            cost: Costs { lits: [0; 256], lit: 0, lens: [0; 256], dists: [0; 32] },
            sums: [0; SUMS],
            summed: 0,
            hist: Hist::default(),
        }
    }
}

#[inline(always)]
fn load8(c: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(*c[at..].first_chunk().expect("8 bytes"))
}
#[inline(always)]
fn load4(c: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(*c[at..].first_chunk().expect("4 bytes"))
}
#[inline(always)]
fn load16(c: &[u8], at: usize) -> u128 {
    u128::from_le_bytes(*c[at..].first_chunk().expect("16 bytes"))
}
/// A hash of the first `BYTES` of `x`.
#[inline(always)]
fn hash<const BYTES: u32>(x: u64, bits: u32) -> usize {
    ((x << (64 - 8 * BYTES)).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - bits)) as usize
}

/// How many bytes from `b` on are those from `a` on (`a < b`), `most` at most.
#[inline(always)]
fn same(c: &[u8], a: usize, b: usize, most: usize) -> usize {
    assert!(a < b && b + most <= c.len());
    let mut i = 0;
    #[cfg(target_arch = "x86_64")]
    while i + 16 <= most {
        use std::arch::x86_64::*;
        // SAFETY: every x86-64 has these instructions; both words end within the `most` bytes, which are in `c`
        let equal = unsafe {
            let word = |at: usize| _mm_loadu_si128(c.as_ptr().add(at).cast());
            _mm_movemask_epi8(_mm_cmpeq_epi8(word(a + i), word(b + i))) as u32
        };
        if equal != 0xffff {
            return i + (!equal).trailing_zeros() as usize;
        }
        i += 16;
    }
    while i + 8 <= most {
        // SAFETY: both words end within the `most` bytes, which are in `c`
        let word = |at: usize| u64::from_le(unsafe { c.as_ptr().add(at).cast::<u64>().read_unaligned() });
        let d = word(a + i) ^ word(b + i);
        if d != 0 {
            return i + (d.trailing_zeros() >> 3) as usize;
        }
        i += 8;
    }
    i + c[b + i..b + most].iter().zip(&c[a + i..]).take_while(|(x, y)| x == y).count()
}

#[derive(Clone, Copy, Default)]
struct Match {
    len: usize,
    dist: usize,
    /// bits saved, in 1/16
    gain: i32,
}

impl Parser {
    /// For a new input.
    pub(crate) fn start(&mut self, c: &[u8], level: u32) {
        if self.base > u32::MAX / 2 {
            *self = Parser::default();
        }
        self.level = level;
        self.way = match level {
            0..=6 => Way { depth: 16, good: 12, enough: 160 },
            _ => Way { depth: 96, good: 32, enough: MOST },
        };
        // before any statistics: literals as often as the first bytes have them, matches as usual
        let mut h = Hist::default();
        c.iter().take(1 << 14).for_each(|&b| h.lens[b as usize] += 1);
        let n = h.lens[..256].iter().sum::<u32>() / 2 + 1;
        h.lens[257..286].iter_mut().for_each(|x| *x = n / 24 + 1);
        h.dists.iter_mut().for_each(|x| *x = n / 24 + 1);
        self.cost.set(&h);
    }

    /// The block so far has these statistics.
    pub(crate) fn learn(&mut self, h: &Hist) {
        self.cost.set(h);
    }

    /// Parse from `p` on, a piece: appended to `seqs`, its statistics in `hist`; where it ends.
    pub(crate) fn piece(&mut self, c: &[u8], p: usize, seqs: &mut Vec<Seq>) -> usize {
        self.hist = Hist::default();
        let p = self.best(c, p, seqs);
        self.hist.count();
        if p == c.len() {
            // the positions of the next input follow
            self.base += c.len() as u32 + 1;
        }
        p
    }

    fn best(&mut self, c: &[u8], p: usize, seqs: &mut Vec<Seq>) -> usize {
        #[cfg(target_arch = "x86_64")]
        if crate::backend::wide() {
            #[target_feature(enable = "avx2,bmi1,bmi2")]
            fn wide(z: &mut Parser, c: &[u8], p: usize, seqs: &mut Vec<Seq>) -> usize {
                z.parse(c, p, seqs)
            }
            // SAFETY: the features were just seen
            return unsafe { wide(self, c, p, seqs) };
        }
        self.parse(c, p, seqs)
    }
    #[inline(always)]
    fn parse(&mut self, c: &[u8], p: usize, seqs: &mut Vec<Seq>) -> usize {
        match self.level {
            0..=1 => self.quick::<1, 6, false>(c, p, seqs),
            2..=4 => self.quick::<4, 5, true>(c, p, seqs),
            5..=6 => self.lazy::<6, 4>(c, p, seqs),
            _ => self.lazy::<5, 3>(c, p, seqs),
        }
    }

    /// The distance from `p` to the position kept as `v`; None when it is out of reach or of another input.
    #[inline(always)]
    fn dist(&self, p: usize, v: u32) -> Option<usize> {
        let d = (self.base + p as u32).wrapping_sub(v) as usize;
        (d.wrapping_sub(1) < p.min(WINDOW)).then_some(d)
    }

    #[inline(always)]
    fn push(&mut self, seqs: &mut Vec<Seq>, lit: usize, m: Match) {
        let len_symbol = LEN_SYMBOL[(m.len - 3) & 255];
        let slot = slot(m.dist as u32);
        self.hist.lens[257 + (len_symbol & 31) as usize] += 1;
        self.hist.dists[slot] += 1;
        seqs.push(Seq { lit: lit as u16, len: m.len as u16, dist: m.dist as u16, slot: slot as u8 });
    }
    /// The end of a piece at `p`, with literals from `lit` on.
    fn end(&mut self, seqs: &mut Vec<Seq>, lit: usize, p: usize) -> usize {
        if p > lit {
            seqs.push(Seq { lit: (p - lit) as u16, len: 0, dist: 0, slot: 0 });
        }
        p
    }

    /// The best of the last `WAYS` positions with the hash of the `BYTES` at `p`; `p` takes the place of the oldest.
    #[inline(always)]
    fn probe<const WAYS: usize, const BYTES: u32>(&mut self, c: &[u8], p: usize) -> Match {
        let x = load16(c, p);
        let h = hash::<BYTES>(x as u64, HEAD_BITS) & !(WAYS - 1);
        let mut v = self.base + p as u32;
        let mut best = Match::default();
        for i in 0..WAYS {
            v = std::mem::replace(&mut self.head[(h + i) & ((1 << HEAD_BITS) - 1)], v);
            let Some(dist) = self.dist(p, v) else { continue };
            // (16 bytes at once: most matches end within them)
            let mut len = ((x ^ load16(c, p - dist)).trailing_zeros() >> 3) as usize;
            if len < 4 {
                continue;
            }
            if len == 16 {
                len += same(c, p + 16 - dist, p + 16, (c.len() - p - 16).min(MOST - 16));
            }
            if len > best.len {
                let gain = (len as u32 * self.cost.lit) as i32 - self.price(len, dist);
                if gain > best.gain {
                    best = Match { len, dist, gain };
                }
            }
        }
        best
    }

    /// Levels 1 to 4.
    #[inline(always)]
    fn quick<const WAYS: usize, const BYTES: u32, const LAZY: bool>(&mut self, c: &[u8], mut p: usize, seqs: &mut Vec<Seq>) -> usize {
        let end = c.len().saturating_sub(TAIL);
        let mut lit = p;
        let (mut lits, full) = (0, seqs.len() + QUICK_PIECE / 2);
        while p < end {
            let mut m = self.probe::<WAYS, BYTES>(c, p);
            if m.dist == 0 {
                // the longer nothing is found, the fewer places are looked at
                let next = (p + 1 + ((p - lit) >> 6)).min(c.len());
                c[p..next].iter().for_each(|&b| self.hist.lens[b as usize] += 1);
                p = next;
                if p - lit >= QUICK_PIECE {
                    return self.end(seqs, lit, p);
                }
                continue;
            }
            if LAZY && m.len < 32 && p + 1 < end {
                let n = self.probe::<WAYS, BYTES>(c, p + 1);
                if n.gain > m.gain {
                    self.hist.lens[c[p] as usize] += 1;
                    p += 1;
                    m = n;
                }
            }
            self.push(seqs, p - lit, m);
            lits += p - lit;
            let next = p + m.len;
            if next < end {
                let mut keep = |q: usize| {
                    let h = hash::<BYTES>(load8(c, q), HEAD_BITS) & !(WAYS - 1);
                    let mut v = self.base + q as u32;
                    for i in 0..WAYS {
                        v = std::mem::replace(&mut self.head[(h + i) & ((1 << HEAD_BITS) - 1)], v);
                    }
                };
                if LAZY {
                    keep(p + 2);
                }
                keep(next - 2);
            }
            (p, lit) = (next, next);
            if seqs.len() >= full || lits >= QUICK_PIECE {
                return p;
            }
        }
        c[p.min(c.len())..].iter().for_each(|&b| self.hist.lens[b as usize] += 1);
        self.end(seqs, lit, c.len())
    }

    /// `p` into the chains: how far back the last position with its hash is.
    #[inline(always)]
    fn insert<const BYTES: u32>(&mut self, c: &[u8], p: usize) -> usize {
        let v = self.base + p as u32;
        let d = v - std::mem::replace(&mut self.head[hash::<BYTES>(load8(c, p), HEAD_BITS)], v);
        self.prev[v as usize & (WINDOW - 1)] = d.min(u16::MAX as u32) as u16;
        d as usize
    }

    /// The match at `p` that saves most, and more than `least`; `p` goes into the tables.
    #[inline(always)]
    fn search<const BYTES: u32, const FEW: u32>(&mut self, c: &[u8], p: usize, least: i32, depth: u32) -> Match {
        self.sum(c, p);
        let mut d = self.insert::<BYTES>(c, p);
        let most = (c.len() - p).min(MOST);
        let mut best = Match { len: 3, dist: 0, gain: least };
        // the last place with the same first `FEW` bytes: chains know only longer matches
        let x = load4(c, p);
        let v = std::mem::replace(&mut self.short[hash::<FEW>(x as u64, SHORT_BITS)], self.base + p as u32);
        if let Some(d) = self.dist(p, v).filter(|&d| (load4(c, p - d) ^ x) << (32 - 8 * FEW) == 0) {
            self.better(p, same(c, p - d, p, most), d, &mut best);
        }
        best.len = best.len.max(3);
        let reach = p.min(WINDOW);
        for _ in 0..depth {
            if d.wrapping_sub(1) >= reach || best.len >= most || best.len >= self.way.enough {
                break;
            }
            // (a longer match ends in the same four bytes)
            let q = p + best.len - 3;
            if load4(c, q - d) == load4(c, q) {
                let len = same(c, p - d, p, most);
                if len > best.len {
                    self.better(p, len, d, &mut best);
                }
            }
            d += self.prev[(self.base as usize + p - d) & (WINDOW - 1)] as usize;
        }
        best
    }
    /// The bits of a match, in 1/16.
    #[inline(always)]
    fn price(&self, len: usize, dist: usize) -> i32 {
        (self.cost.lens[len - 3] + self.cost.dists[slot(dist as u32) & 31]) as i32
    }
    #[inline(always)]
    fn better(&self, p: usize, len: usize, dist: usize, best: &mut Match) {
        let n = len.min(EXACT);
        let lits = self.sums[(p + n) % SUMS].wrapping_sub(self.sums[p % SUMS]) + (len - n) as u32 * self.cost.lit;
        let gain = lits as i32 - self.price(len, dist);
        if gain > best.gain {
            *best = Match { len, dist, gain };
        }
    }
    /// Sums for `better` at `p`.
    #[inline(always)]
    fn sum(&mut self, c: &[u8], p: usize) {
        if p + EXACT >= self.summed {
            let from = p.max(self.summed);
            let mut sum = self.sums[from % SUMS];
            for (i, &b) in c.get(from..).unwrap_or_default().iter().take(2 * EXACT).enumerate() {
                sum = sum.wrapping_add(self.cost.lits[b as usize]);
                self.sums[(from + i + 1) % SUMS] = sum;
            }
            self.summed = from + 2 * EXACT;
        }
    }

    /// Levels 5 to 9.
    #[inline(always)]
    fn lazy<const BYTES: u32, const FEW: u32>(&mut self, c: &[u8], mut p: usize, seqs: &mut Vec<Seq>) -> usize {
        let end = c.len().saturating_sub(TAIL);
        let Way { depth, good, enough } = self.way;
        let mut lit = p;
        let (mut lits, full) = (0, seqs.len() + PIECE / 2);
        self.summed = p;
        while p < end {
            let mut m = self.search::<BYTES, FEW>(c, p, LEAST, depth);
            if m.dist == 0 {
                self.hist.lens[c[p] as usize] += 1;
                p += 1;
                if p - lit >= PIECE {
                    return self.end(seqs, lit, p);
                }
                continue;
            }
            // a literal first, when the match after it saves more
            let mut next = p + 1;
            while next < end && m.len < enough {
                let n = self.search::<BYTES, FEW>(c, next, m.gain, if m.len < good { depth / 2 } else { depth / 4 });
                next += 1;
                if n.dist == 0 {
                    break;
                }
                self.hist.lens[c[p] as usize] += 1;
                p += 1;
                m = n;
            }
            let from = next;
            self.push(seqs, p - lit, m);
            lits += p - lit;
            let next = p + m.len;
            for q in from..next.min(end) {
                self.insert::<BYTES>(c, q);
                if q + 16 >= next {
                    self.short[hash::<FEW>(load4(c, q) as u64, SHORT_BITS)] = self.base + q as u32;
                }
            }
            (p, lit) = (next, next);
            if seqs.len() >= full || lits >= PIECE {
                return p;
            }
        }
        c[p.min(c.len())..].iter().for_each(|&b| self.hist.lens[b as usize] += 1);
        self.end(seqs, lit, c.len())
    }
}

impl Costs {
    /// By how often each symbol came: one not seen as if it had come half a time.
    fn set(&mut self, h: &Hist) {
        let of = |x: u32, all: u32| (all - log2(2 * x + 1)) / (4096 / BIT);
        let all = log2(2 * h.lens.iter().sum::<u32>() + 1);
        for (c, &x) in self.lits.iter_mut().zip(&h.lens) {
            *c = of(x, all);
        }
        let (n, sum) = self.lits.iter().zip(&h.lens).fold((1, 0), |(n, sum), (&c, &x)| (n + x as u64, sum + c as u64 * x as u64));
        self.lit = (sum / n) as u32;
        for (i, c) in self.lens.iter_mut().enumerate() {
            let s = LEN_SYMBOL[i] as usize;
            *c = of(h.lens[257 + s], all) + LENGTHS[s].1 as u32 * BIT;
        }
        let all = log2(2 * h.dists.iter().sum::<u32>() + 1);
        for (i, c) in self.dists.iter_mut().enumerate().take(30) {
            *c = of(h.dists[i], all) + DISTANCES[i].1 as u32 * BIT;
        }
    }
}
