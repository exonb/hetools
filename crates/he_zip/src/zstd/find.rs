//! The search for matches of the fast levels; the strong one is `parse`.
use super::enc::{value_of, Block, Seq};
use super::parse::Parser;
use crate::copy::{common, u32_at, u64_at};
use crate::Level;

/// what a frame's search remembers of the content so far
pub(super) enum Finder {
    /// the last place of every 6 bytes; `skip`: how soon the steps grow when nothing is found
    One { last: Vec<u32>, skip: u32 },
    /// the last place of every 8 and of every 5 bytes
    Two { long: Vec<u32>, short: Vec<u32> },
    Best(Box<Parser>),
}

const LONG: u32 = 17;
const SHORT: u32 = 16;

/// hash to `bits` bits of the first `n` of the 8 bytes `w`
#[inline(always)]
fn hash(w: u64, n: u32, bits: u32) -> usize {
    ((w << (64 - 8 * n)).wrapping_mul(0x9E3779B185EBCA87) >> (64 - bits)) as usize
}

impl Finder {
    pub(super) fn new(n: usize, l: Level) -> Finder {
        // (tables no larger than the content asks for)
        let fit = |bits: u32| bits.min(n.max(256).ilog2() + 1);
        match l {
            Level::Fastest => Finder::One { last: vec![0; 1 << fit(14)], skip: 6 },
            Level::Fast => Finder::One { last: vec![0; 1 << fit(16)], skip: 8 },
            Level::Default => Finder::Two { long: vec![0; 1 << fit(LONG)], short: vec![0; 1 << fit(SHORT)] },
            Level::Best => Finder::Best(Box::new(Parser::new(n))),
        }
    }

    /// Append the sequences and literals of `raw[from..to]` to `b`; `rep` are the last three distances.
    pub(super) fn block(&mut self, raw: &[u8], from: usize, to: usize, rep: &mut [u32; 3], b: &mut Block) {
        match self {
            Finder::One { last, skip } => one(raw, from, to, last, *skip, rep, b),
            Finder::Two { long, short } => two(raw, from, to, long, short, rep, b),
            Finder::Best(p) => p.block(raw, from, to, rep, b),
        }
    }
    /// `raw[from..to]` is written without a search.
    pub(super) fn pass(&mut self, raw: &[u8], from: usize, to: usize) {
        if let Finder::Best(p) = self {
            p.pass(raw, from, to);
        }
    }
}

/// Take the match at `p`, `dist` back and `n` long; the literals before it start at `anchor`.
#[inline(always)]
pub(super) fn take(raw: &[u8], anchor: usize, p: usize, dist: usize, n: usize, rep: &mut [u32; 3], b: &mut Block) {
    let few = p - anchor;
    if few <= 16 && anchor + 16 <= raw.len() {
        let len = b.lits.len();
        b.lits.reserve(16);
        // SAFETY: 16 bytes of room, 16 bytes of input from `anchor` on; `few` of them count
        unsafe {
            std::ptr::copy_nonoverlapping(raw.as_ptr().add(anchor), b.lits.as_mut_ptr().add(len), 16);
            b.lits.set_len(len + few);
        }
    } else {
        b.lits.extend_from_slice(&raw[anchor..p]);
    }
    let lit = few as u32;
    b.seqs.push(Seq { lit, value: value_of(dist as u32, lit, rep), len: n as u32 });
}

/// the distance `d` reaches back inside the frame and repeats 4 bytes at `p`
#[inline(always)]
fn again(raw: &[u8], p: usize, d: u32) -> bool {
    d > 0 && d as usize <= p && u32_at(raw, p - d as usize) == u32_at(raw, p)
}

/// Matches that go on with the distance before the last, right behind a match.
#[inline(always)]
fn follow(raw: &[u8], mut p: usize, to: usize, rep: &mut [u32; 3], b: &mut Block) -> usize {
    while p + 8 <= to && again(raw, p, rep[1]) {
        let d = rep[1] as usize;
        let n = 4 + common(raw, p + 4 - d, p + 4, to);
        take(raw, p, p, d, n, rep, b);
        p += n;
    }
    p
}

/// `p` and `a` moved back over bytes that are the same too, down to `anchor`
#[inline(always)]
fn back(raw: &[u8], mut a: usize, mut p: usize, anchor: usize) -> (usize, usize) {
    while p > anchor && a > 0 && raw[a - 1] == raw[p - 1] {
        (a, p) = (a - 1, p - 1);
    }
    (a, p)
}

fn one(raw: &[u8], from: usize, to: usize, last: &mut [u32], skip: u32, rep: &mut [u32; 3], b: &mut Block) {
    let bits = last.len().trailing_zeros();
    let (mut p, mut anchor) = (from.max(1), from);
    while p + 9 <= to {
        let w = u64_at(raw, p);
        let h = hash(w, 6, bits);
        let a = last[h] as usize;
        last[h] = p as u32;
        let (at, d, n);
        if again(raw, p + 1, rep[0]) {
            (at, d) = (p + 1, rep[0] as usize);
            n = 4 + common(raw, at + 4 - d, at + 4, to);
        } else if a < p && u32_at(raw, a) == w as u32 {
            let end = p + 4 + common(raw, a + 4, p + 4, to);
            let (a, q) = back(raw, a, p, anchor);
            (at, d, n) = (q, q - a, end - q);
        } else {
            p += 1 + ((p - anchor) >> skip);
            continue;
        }
        take(raw, anchor, at, d, n, rep, b);
        let end = at + n;
        if end + 8 <= to {
            last[hash(u64_at(raw, p + 2), 6, bits)] = p as u32 + 2;
            last[hash(u64_at(raw, end - 2), 6, bits)] = end as u32 - 2;
        }
        p = follow(raw, end, to, rep, b);
        anchor = p;
    }
    b.lits.extend_from_slice(&raw[anchor..to]);
}

fn two(raw: &[u8], from: usize, to: usize, long: &mut [u32], short: &mut [u32], rep: &mut [u32; 3], b: &mut Block) {
    let (lb, sb) = (long.len().trailing_zeros(), short.len().trailing_zeros());
    let (mut p, mut anchor) = (from.max(1), from);
    while p + 9 <= to {
        let w = u64_at(raw, p);
        let (hl, hs) = (hash(w, 8, lb), hash(w, 5, sb));
        let (al, a) = (long[hl] as usize, short[hs] as usize);
        long[hl] = p as u32;
        short[hs] = p as u32;
        let (at, d, n);
        if again(raw, p + 1, rep[0]) {
            (at, d) = (p + 1, rep[0] as usize);
            n = 4 + common(raw, at + 4 - d, at + 4, to);
        } else {
            let (mut a, mut q) = if al < p && u64_at(raw, al) == w {
                (al, p)
            } else if a < p && u32_at(raw, a) == w as u32 {
                // a long match may start one byte later
                let w = u64_at(raw, p + 1);
                let h = hash(w, 8, lb);
                let next = long[h] as usize;
                long[h] = p as u32 + 1;
                if next <= p && u64_at(raw, next) == w { (next, p + 1) } else { (a, p) }
            } else {
                p += 1 + ((p - anchor) >> 8);
                continue;
            };
            let end = q + 4 + common(raw, a + 4, q + 4, to);
            (a, q) = back(raw, a, q, anchor);
            (at, d, n) = (q, q - a, end - q);
        }
        take(raw, anchor, at, d, n, rep, b);
        let end = at + n;
        if end + 8 <= to {
            for q in [p + 2, end - 2] {
                let w = u64_at(raw, q);
                long[hash(w, 8, lb)] = q as u32;
                short[hash(w, 5, sb)] = q as u32;
            }
        }
        p = follow(raw, end, to, rep, b);
        anchor = p;
    }
    b.lits.extend_from_slice(&raw[anchor..to]);
}
