//! Huffman coding of the literals (section 4.2): code lengths as weights, their description, one or four streams.
use super::bits::{Back, Writer};
use super::fse::{Cell, Decoder, Encoder, Shares};
use crate::copy::u64_at;

/// longest code
const MAX_BITS: u32 = 11;
/// accuracy of the table for the weights, and its symbols (weights 0 to 11)
const WEIGHT_LOG: u32 = 6;
const WEIGHTS: usize = 12;

/// Per 11 bits of the stream the symbol (high byte) and the bits of its code (low byte).
pub(super) type Table = [u16; 1 << MAX_BITS];

/// Read the description of a code into its table; the bytes it takes.
pub(super) fn read(z: &[u8], t: &mut Table) -> Option<usize> {
    let head = *z.first()? as usize;
    let mut w = [0u8; 256];
    let (n, used) = if head >= 128 {
        let n = head - 127;
        let b = z.get(1..1 + n.div_ceil(2))?;
        for i in 0..n {
            w[i] = b[i / 2] >> (4 * (1 - i % 2)) & 15;
        }
        (n, 1 + b.len())
    } else {
        (read_weights(z.get(1..1 + head)?, &mut w)?, 1 + head)
    };
    // the weight of the last symbol completes the sum to a power of 2
    let mut count = [0usize; WEIGHTS + 1];
    for &x in &w[..n] {
        *count.get_mut(x as usize).filter(|_| x as u32 <= MAX_BITS)? += 1;
    }
    let sum: usize = (1..WEIGHTS).map(|x| count[x] << (x - 1)).sum();
    if sum == 0 {
        return None;
    }
    let bits = sum.ilog2() + 1;
    let rest = (1 << bits) - sum;
    if bits > MAX_BITS || !rest.is_power_of_two() {
        return None;
    }
    w[n] = rest.ilog2() as u8 + 1;
    count[w[n] as usize] += 1;
    if count[1] < 2 {
        return None;
    }
    // places in the table: the lowest weights first, symbols of one weight in their order
    let scale = MAX_BITS - bits;
    let mut at = [0usize; WEIGHTS + 1];
    for x in 1..WEIGHTS {
        at[x + 1] = at[x] + (count[x] << (x as u32 - 1 + scale));
    }
    for (s, &x) in w[..=n].iter().enumerate().filter(|x| *x.1 > 0) {
        let len = 1 << (x as u32 - 1 + scale);
        let from = at[x as usize];
        t[from..from + len].fill((s as u16) << 8 | (bits + 1 - x as u32) as u16);
        at[x as usize] += len;
    }
    Some(used)
}

/// Weights coded by two states in turn over one table, up to the end of the stream.
fn read_weights(z: &[u8], w: &mut [u8; 256]) -> Option<usize> {
    let (s, at) = Shares::read(z, WEIGHTS, WEIGHT_LOG)?;
    let d = Decoder::new(&s, |s| (s as u32, 0));
    // (the reader wants 8 bytes before the stream)
    let mut b = [0u8; 8 + 128];
    let body = &z[at..];
    b[8..8 + body.len()].copy_from_slice(body);
    let mut r = Back::new(&b, 8, 8 + body.len())?;
    let mut state = [r.take(d.log) as usize, r.take(d.log) as usize];
    if r.left() < 0 {
        return None;
    }
    let mut n = 0;
    loop {
        let Cell { base, next, bits, .. } = d.t[state[n % 2]];
        if n >= 254 {
            return None;
        }
        w[n] = base as u8;
        n += 1;
        if (bits as isize) > r.left() {
            w[n] = d.t[state[n % 2]].base as u8;
            return Some(n + 1);
        }
        r.fill();
        state[(n - 1) % 2] = next as usize + r.take(bits as u32) as usize;
    }
}

/// Decode the one stream `z[at..end]` to `out`.
pub(super) fn one(z: &[u8], at: usize, end: usize, t: &Table, out: &mut [u8]) -> Option<()> {
    rest(Back::new(z, at, end)?, t, out)
}

fn rest(mut r: Back, t: &Table, out: &mut [u8]) -> Option<()> {
    for c in out.chunks_mut(5) {
        if !r.fill() {
            return None;
        }
        for o in c {
            let x = t[r.peek(MAX_BITS) as usize];
            *o = (x >> 8) as u8;
            r.skip(x as u32 & 255);
        }
    }
    (r.left() == 0).then_some(())
}

/// Decode the four streams `z[at..end]` (behind their table of sizes) to `out`, side by side.
pub(super) fn four(z: &[u8], at: usize, end: usize, t: &Table, out: &mut [u8]) -> Option<()> {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("bmi1") && is_x86_feature_detected!("bmi2") {
        #[target_feature(enable = "bmi1,bmi2")]
        fn bmi(z: &[u8], at: usize, end: usize, t: &Table, out: &mut [u8]) -> Option<()> {
            four_any(z, at, end, t, out)
        }
        // SAFETY: the processor has these instructions
        return unsafe { bmi(z, at, end, t, out) };
    }
    four_any(z, at, end, t, out)
}

#[inline(always)]
fn four_any(z: &[u8], at: usize, end: usize, t: &Table, out: &mut [u8]) -> Option<()> {
    let sizes = z.get(at..at + 6).filter(|_| at + 6 <= end)?;
    let mut lims = [at + 6; 5];
    for i in 0..3 {
        lims[i + 1] = lims[i] + u16::from_le_bytes([sizes[2 * i], sizes[2 * i + 1]]) as usize;
    }
    lims[4] = end;
    let seg = out.len().div_ceil(4);
    if lims[3] >= end || 3 * seg > out.len() {
        return None;
    }
    let mut r = [None; 4];
    for i in 0..4 {
        r[i] = Some(Back::new(z, lims[i], lims[i + 1])?);
    }
    let r = r.map(|r| r.unwrap());
    // the 64 bits held by each stream carry a 1 below them, whose place tells the bits used
    let mut p = r.map(|r| r.at);
    let mut b = [0u64; 4];
    for i in 0..4 {
        b[i] = (u64_at(z, p[i]) | 1) << (z[lims[i + 1] - 1].leading_zeros() + 1);
    }
    let mut k = 0;
    loop {
        // a turn takes 5 symbols, 7 bytes at most, from each stream
        let mut turns = (out.len() - 3 * seg - k) / 5;
        for i in 0..4 {
            turns = turns.min(p[i].saturating_sub(lims[i]) / 7);
        }
        if turns == 0 {
            break;
        }
        let o = out.as_mut_ptr();
        for _ in 0..turns {
            // SAFETY: k + 5 <= the length of the shortest segment; every p stays at or above the start of its stream, 8 bytes at
            // least into the input, and below the end - 8 it began at; an index of 11 bits is inside the table
            unsafe {
                macro_rules! each {
                    ($($i:literal)*) => {$(
                        let used = b[$i].trailing_zeros();
                        p[$i] -= (used >> 3) as usize;
                        b[$i] = (u64::from_le(z.as_ptr().add(p[$i]).cast::<u64>().read_unaligned()) | 1) << (used & 7);
                    )*};
                }
                macro_rules! symbol {
                    ($($j:literal)*) => {$( symbol!(@ $j 0); symbol!(@ $j 1); symbol!(@ $j 2); symbol!(@ $j 3); )*};
                    (@ $j:literal $i:literal) => {
                        let x = *t.get_unchecked((b[$i] >> (64 - MAX_BITS)) as usize);
                        b[$i] <<= x & 63;
                        *o.add($i * seg + k + $j) = (x >> 8) as u8;
                    };
                }
                each!(0 1 2 3);
                symbol!(0 1 2 3 4);
            }
            k += 5;
        }
    }
    for (i, o) in out.chunks_mut(seg.max(1)).enumerate() {
        rest(Back::resume(z, lims[i], p[i], b[i].trailing_zeros()), t, &mut o[k..])?;
    }
    Some(())
}

/// A code to write with: per symbol its code and its bits (0: no code).
#[derive(Clone)]
pub(super) struct Code {
    code: [(u16, u8); 256],
    /// symbols, the last one included
    n: usize,
    max: u32,
}

impl Code {
    /// The best code for the counts `c` (two symbols at least) with at most 11 bits for a symbol.
    pub(super) fn new(c: &[u32; 256]) -> Code {
        let len = lengths(c, MAX_BITS);
        let max = *len.iter().max().unwrap() as u32;
        let n = len.iter().rposition(|&l| l > 0).unwrap() + 1;
        let mut code = [(0, 0); 256];
        // the longest codes first, from 0 on
        let mut next = 0u32;
        for l in (1..=max).rev() {
            for s in 0..n {
                if len[s] as u32 == l {
                    code[s] = ((next >> (max - l)) as u16, l as u8);
                    next += 1 << (max - l);
                }
            }
        }
        Code { code, n, max }
    }

    /// bits that the symbols counted in `c` take, None when one has no code
    pub(super) fn cost(&self, c: &[u32; 256]) -> Option<usize> {
        let mut bits = 0;
        for (c, l) in c.iter().zip(&self.code) {
            if *c > 0 && l.1 == 0 {
                return None;
            }
            bits += *c as usize * l.1 as usize;
        }
        Some(bits)
    }

    /// Write the description; None when the format has no way to.
    pub(super) fn describe(&self) -> Option<Vec<u8>> {
        let w: Vec<u8> = self.code[..self.n - 1].iter().map(|c| if c.1 == 0 { 0 } else { self.max as u8 + 1 - c.1 }).collect();
        let plain = (w.len() <= 128).then(|| {
            let mut o = vec![127 + w.len() as u8];
            o.extend(w.chunks(2).map(|p| p[0] << 4 | p.get(1).unwrap_or(&0)));
            o
        });
        let coded = code_weights(&w).filter(|z| z.len() < 128).map(|z| [&[z.len() as u8][..], &z].concat());
        match (plain, coded) {
            (Some(p), Some(c)) => Some(if c.len() < p.len() { c } else { p }),
            (p, c) => p.or(c),
        }
    }

    /// Append `b` as one stream.
    pub(super) fn write(&self, b: &[u8], out: &mut Vec<u8>) {
        let mut w = Writer::new(out);
        let mut it = b.rchunks_exact(4);
        for c in &mut it {
            for &x in c.iter().rev() {
                let (code, n) = self.code[x as usize];
                w.put(code as u64, n as u32);
            }
            w.flush();
        }
        for &x in it.remainder().iter().rev() {
            let (code, n) = self.code[x as usize];
            w.put(code as u64, n as u32);
        }
        w.finish(true);
    }
}

fn code_weights(w: &[u8]) -> Option<Vec<u8>> {
    let mut c = [0u32; WEIGHTS];
    w.iter().for_each(|&x| c[x as usize] += 1);
    let kinds = c.iter().filter(|&&x| x > 0).count();
    if w.len() < 2 || kinds < 2 {
        return None;
    }
    let log = (w.len().ilog2()).clamp(5, WEIGHT_LOG);
    let s = Shares::from_counts(&c, log);
    let e = Encoder::new(&s);
    let mut out = Vec::new();
    s.write(&mut out);
    let mut b = Writer::new(&mut out);
    // the last two weights are what the last two states stand for
    let n = w.len();
    let mut state = [0; 2];
    state[(n - 1) % 2] = e.first(w[n - 1]);
    state[n % 2] = e.first(w[n - 2]);
    for i in (0..n - 2).rev() {
        e.put(&mut state[i % 2], w[i], &mut b);
        b.flush();
    }
    e.end(state[1], &mut b);
    e.end(state[0], &mut b);
    b.finish(true);
    Some(out)
}

/// Lengths of a Huffman code of at most `max` bits for the counts `c` (two of them or more above 0).
pub(crate) fn lengths<const N: usize>(c: &[u32; N], max: u32) -> [u8; N] {
    let mut order: Vec<(u32, u32)> = c.iter().enumerate().filter(|x| *x.1 > 0).map(|(s, &c)| (c, s as u32)).collect();
    order.sort_unstable();
    let n = order.len();
    // two queues, the symbols and the pairs made of them, both in the order of their counts; `up` is the pair a node went into
    let mut sum: Vec<u64> = order.iter().map(|x| x.0 as u64).collect();
    let mut up = vec![0usize; 2 * n - 1];
    let (mut a, mut b) = (0, n);
    for k in n..2 * n - 1 {
        let mut s = 0;
        for _ in 0..2 {
            let i = if a < n && (b >= k || sum[a] <= sum[b]) { &mut a } else { &mut b };
            s += sum[*i];
            up[*i] = k;
            *i += 1;
        }
        sum.push(s);
    }
    let mut depth = vec![0u32; 2 * n - 1];
    for k in (0..2 * n - 2).rev() {
        depth[k] = depth[up[k]] + 1;
    }
    // too long codes are cut, which takes more than there is of the code space (in units of the longest code); it is given back by
    // making the rarest codes longer that still can be, then what is left over goes to the most frequent ones that fit
    let mut len: Vec<u32> = depth[..n].iter().map(|&d| d.min(max)).collect();
    let mut used: i64 = len.iter().map(|&l| 1i64 << (max - l)).sum();
    let full = 1i64 << max;
    while used > full {
        let i = len.iter().position(|&l| l < max).unwrap();
        len[i] += 1;
        used -= 1 << (max - len[i]);
    }
    for l in len.iter_mut().rev() {
        while used < full && *l > 1 && used + (1 << (max - *l)) <= full {
            used += 1 << (max - *l);
            *l -= 1;
        }
    }
    let mut out = [0; N];
    order.iter().zip(&len).for_each(|(x, &l)| out[x.1 as usize] = l as u8);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::Rng;

    /// Codes of random counts: the space is filled, no code too long, the description gives the same code back.
    #[test]
    fn codes() {
        let mut r = Rng(3);
        for _ in 0..3000 {
            let mut c = [0u32; 256];
            let (from, n) = (r.below(100), 2 + r.below(150));
            let steep = r.below(24);
            for x in &mut c[from..from + n] {
                *x = (r.next() >> (40 + r.below(steep + 1))) as u32;
            }
            (c[from], c[from + n - 1]) = (1, 5);
            let code = Code::new(&c);
            assert_eq!(code.code.iter().filter(|x| x.1 > 0).map(|x| 1u32 << (MAX_BITS - x.1 as u32)).sum::<u32>(), 1 << MAX_BITS);
            assert!((0..256).all(|s| (c[s] > 0) == (code.code[s].1 > 0)));
            let Some(d) = code.describe() else { continue };
            let mut t = [0; 1 << MAX_BITS];
            assert_eq!(read(&d, &mut t), Some(d.len()));
            for (s, &(x, l)) in code.code.iter().enumerate().filter(|x| x.1.1 > 0) {
                assert_eq!(t[(x as usize) << (MAX_BITS - l as u32)], (s as u16) << 8 | l as u16);
            }
        }
    }
}
