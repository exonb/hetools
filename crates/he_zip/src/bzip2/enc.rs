//! Encoding: runs, the sorted block, places in the list of bytes last seen, and up to 6 codes for them.
use super::{bwt, crc, BLOCK, END, GROUP, SYMBOLS};
use crate::huffman::lengths;

/// longest code written (20 may be read)
const MAX_BITS: u32 = 17;
const TABLES: usize = 6;
/// times the codes are fitted to the groups that chose them
const TURNS: usize = 4;

/// Writes bits, the highest of a byte first.
#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    /// `n` bits, 32 at most
    #[inline(always)]
    fn put(&mut self, v: u64, n: u32) {
        self.acc = self.acc << n | v;
        self.n += n;
        if self.n >= 32 {
            self.n -= 32;
            self.out.extend_from_slice(&((self.acc >> self.n) as u32).to_be_bytes());
        }
    }
    fn put_mark(&mut self, v: u64) {
        self.put(v >> 24, 24);
        self.put(v & 0xff_ffff, 24);
    }
    /// the whole bytes, and the bits of the last one that count (1 to 8)
    fn end(mut self) -> (Vec<u8>, u32) {
        let used = (self.n + 7) % 8 + 1;
        let pad = self.n.next_multiple_of(8) - self.n;
        self.acc <<= pad;
        self.n += pad;
        while self.n > 0 {
            self.n -= 8;
            self.out.push((self.acc >> self.n) as u8);
        }
        (self.out, used)
    }
}

/// A stream with blocks of `size` * 100 kB.
pub(super) fn stream(raw: &[u8], size: usize) -> Vec<u8> {
    let mut w = Bits::default();
    b"BZh".iter().for_each(|&x| w.put(x as u64, 8));
    w.put(b'0' as u64 + size as u64, 8);
    let blocks = split(raw, size * 100_000 - 20);
    let mut sum = 0u32;
    for turn in blocks.chunks(2 * he_par::width()) {
        for (z, used, crc) in he_par::map(turn, |b| block(&raw[b.clone()])) {
            sum = sum.rotate_left(1) ^ crc;
            let (last, whole) = z.split_last().unwrap();
            let (words, rest) = whole.as_chunks::<4>();
            words.iter().for_each(|b| w.put(u32::from_be_bytes(*b) as u64, 32));
            rest.iter().for_each(|&b| w.put(b as u64, 8));
            w.put((last >> (8 - used)) as u64, used);
        }
    }
    w.put_mark(END);
    w.put(sum as u64, 32);
    w.end().0
}

/// The parts of `raw` that fill blocks of `size` bytes with their runs written as 4 bytes and a number.
fn split(raw: &[u8], size: usize) -> Vec<std::ops::Range<usize>> {
    let mut v = Vec::new();
    let (mut from, mut i, mut n) = (0, 0, 0);
    while i < raw.len() {
        let k = run(raw, i);
        let cost = if k < 4 { k } else { 5 };
        if n + cost > size {
            v.push(from..i);
            (from, n) = (i, 0);
        }
        i += k;
        n += cost;
    }
    if from < raw.len() {
        v.push(from..raw.len());
    }
    v
}

/// equal bytes from `i` on, 255 at most
#[inline(always)]
fn run(raw: &[u8], i: usize) -> usize {
    let x = raw[i];
    if raw.get(i + 1) != Some(&x) {
        return 1;
    }
    raw[i..raw.len().min(i + 255)].iter().take_while(|&&y| y == x).count()
}

/// The bits of a block, how many of the last byte count, and the block's checksum.
fn block(raw: &[u8]) -> (Vec<u8>, u32, u32) {
    let mut s = Vec::with_capacity(raw.len() + 8);
    let mut i = 0;
    while i < raw.len() {
        let k = run(raw, i);
        s.extend_from_slice(&raw[i..i + k.min(4)]);
        if k >= 4 {
            s.push(k as u8 - 4);
        }
        i += k;
    }
    let (last, first) = bwt::transform(&s);
    let sum = crc(raw);

    let mut used = [false; 256];
    last.iter().for_each(|&x| used[x as usize] = true);
    let mut seen = [0u8; 256];
    let mut kinds = 0;
    for x in (0..256).filter(|&x| used[x]) {
        seen[kinds] = x as u8;
        kinds += 1;
    }
    let symbols = kinds + 2;
    let mut codes = places(&last, &mut seen);
    codes.push(kinds as u16 + 1);

    let mut w = Bits { out: Vec::with_capacity(s.len() / 3), ..Bits::default() };
    w.put_mark(BLOCK);
    w.put(sum as u64, 32);
    w.put(0, 1);
    w.put(first as u64, 24);
    let bit = |on: bool, k: usize| (on as u64) << (15 - k);
    let ranges = (0..16).fold(0, |m, r| m | bit(used[16 * r..16 * r + 16].contains(&true), r));
    w.put(ranges, 16);
    for r in used.chunks(16).filter(|r| r.contains(&true)) {
        w.put(r.iter().enumerate().fold(0, |m, (k, &on)| m | bit(on, k)), 16);
    }

    let (tables, choice) = tables(&codes, symbols);
    w.put(tables.len() as u64, 3);
    w.put(choice.len() as u64, 15);
    let mut order = [0u8, 1, 2, 3, 4, 5];
    for &c in &choice {
        let k = order.iter().position(|&x| x == c).unwrap();
        order[..=k].rotate_right(1);
        w.put((2 << k) - 2, k as u32 + 1);
    }
    for len in &tables {
        let mut l = len[0];
        w.put(l as u64, 5);
        for &x in &len[..symbols] {
            while l != x {
                w.put(if l < x { 2 } else { 3 }, 2);
                if l < x { l += 1 } else { l -= 1 }
            }
            w.put(0, 1);
        }
    }
    let tables: Vec<[(u32, u32); SYMBOLS]> = tables.iter().map(|len| {
        let mut t = [(0, 0); SYMBOLS];
        let mut code = 0;
        for l in 1..=MAX_BITS {
            for s in (0..symbols).filter(|&s| len[s] as u32 == l) {
                t[s] = (code, l);
                code += 1;
            }
            code <<= 1;
        }
        t
    }).collect();
    for (g, &c) in codes.chunks(GROUP).zip(&choice) {
        let t = &tables[c as usize];
        for &s in g {
            let (code, l) = t[s as usize];
            w.put(code as u64, l);
        }
    }
    let (out, used) = w.end();
    (out, used, sum)
}

/// The bytes as places in the list of bytes last seen; runs of the first place as numbers in the digits 1 and 2 (symbols 0 and
/// 1), the lowest first.
fn places(b: &[u8], seen: &mut [u8; 256]) -> Vec<u16> {
    let mut v = Vec::with_capacity(b.len() + 1);
    let mut run = 0usize;
    let flush = |run: &mut usize, v: &mut Vec<u16>| {
        while *run > 0 {
            v.push(((*run + 1) & 1) as u16);
            *run = (*run - 1) / 2;
        }
    };
    for &x in b {
        if x == seen[0] {
            run += 1;
            continue;
        }
        flush(&mut run, &mut v);
        // everything in front of x moves back by one
        let mut hold = seen[0];
        let mut k = 0;
        while hold != x {
            k += 1;
            std::mem::swap(&mut hold, &mut seen[k]);
        }
        seen[0] = x;
        v.push(k as u16 + 1);
    }
    flush(&mut run, &mut v);
    v
}

/// Code lengths of up to 6 tables, and which of them each group of 50 symbols takes: a start by the size of the symbols, then in
/// turns every group takes its cheapest table and every table is made for its groups.
fn tables(codes: &[u16], symbols: usize) -> (Vec<[u8; SYMBOLS]>, Vec<u8>) {
    // (the tables themselves weigh on small blocks: there every number of them is tried)
    let from = if codes.len() < 200 * GROUP { 2 } else { TABLES };
    (from..=TABLES).map(|n| fitted(codes, symbols, n)).min_by_key(|t| t.2).map(|t| (t.0, t.1)).unwrap()
}

/// `n` tables, the choices, and the bits of tables, choices and symbols together (about).
fn fitted(codes: &[u16], symbols: usize, n: usize) -> (Vec<[u8; SYMBOLS]>, Vec<u8>, usize) {
    let groups = codes.len().div_ceil(GROUP);
    let fit = |c: &[u32; SYMBOLS]| {
        // (every symbol needs a code)
        let mut c = *c;
        c[..symbols].iter_mut().for_each(|c| *c = (*c).max(1));
        lengths(&c, MAX_BITS)
    };
    let mut all = [0u32; SYMBOLS];
    codes.iter().for_each(|&s| all[s as usize] += 1);
    // at first a table for each of n ranges of symbols of about equal weight
    let mut len = [[15u8; SYMBOLS]; TABLES];
    let (mut s, mut left) = (0, codes.len() as u32);
    for (t, len) in len.iter_mut().enumerate().take(n) {
        let want = left / (n - t) as u32;
        let mut got = 0;
        while s < symbols && (got == 0 || got + all[s] / 2 <= want) {
            got += all[s];
            len[s] = 1;
            s += 1;
        }
        left -= got;
    }
    let mut choice = vec![0u8; groups];
    let mut bits = 0;
    for _ in 0..TURNS {
        // the lengths of a symbol in all tables side by side
        let mut cost = [[0u16; 8]; SYMBOLS];
        for (t, len) in len.iter().enumerate().take(n) {
            cost.iter_mut().zip(len).for_each(|(c, &l)| c[t] = l as u16);
        }
        let mut count = [[0u32; SYMBOLS]; TABLES];
        for (g, choice) in codes.chunks(GROUP).zip(&mut choice) {
            let mut sum = [0u16; 8];
            for &s in g {
                sum.iter_mut().zip(&cost[s as usize]).for_each(|(a, b)| *a += b);
            }
            let best = (0..n).min_by_key(|&t| sum[t]).unwrap();
            *choice = best as u8;
            g.iter().for_each(|&s| count[best][s as usize] += 1);
        }
        bits = 0;
        for (len, count) in len.iter_mut().zip(&count).take(n) {
            *len = fit(count);
            bits += count.iter().zip(&*len).map(|(&c, &l)| c as usize * l as usize).sum::<usize>();
            bits += symbols + 2 * len[..symbols].windows(2).map(|w| w[0].abs_diff(w[1]) as usize).sum::<usize>();
        }
    }
    bits += choice.windows(2).map(|w| if w[0] == w[1] { 1 } else { 2 + n / 2 }).sum::<usize>();
    (len[..n].to_vec(), choice, bits)
}
