//! Statistics of a block, and the lengths and codes that follow from them.
use crate::inflate::{DISTANCES, LENGTHS};

/// symbols of literals and lengths (the last two never come, but have fixed codes), and of distances
pub(crate) const LENS: usize = 288;
pub(crate) const DISTS: usize = 30;

pub(crate) const FIXED_LENS: [u8; LENS] = {
    let mut l = [8; LENS];
    let mut i = 144;
    while i < 280 {
        l[i] = if i < 256 { 9 } else { 7 };
        i += 1;
    }
    l
};
pub(crate) const FIXED_DISTS: [u8; DISTS] = [5; DISTS];

/// a length less 3 -> its symbol less 257
pub(crate) static LEN_SYMBOL: [u8; 256] = {
    let mut t = [0; 256];
    let mut i = 0;
    while i < 29 {
        let mut x = 0;
        while x < 1 << LENGTHS[i].1 {
            let at = LENGTHS[i].0 as usize - 3 + x;
            if at < 256 {
                t[at] = i as u8;
            }
            x += 1;
        }
        i += 1;
    }
    t
};
/// a distance less 1 -> its symbol: by itself below 256, by its bits from the 7th on above
static SLOT: [u8; 512] = {
    let mut t = [0; 512];
    let mut i = 0;
    while i < 30 {
        let (base, extra) = (DISTANCES[i].0 as usize - 1, DISTANCES[i].1);
        let mut x = 0;
        while x < 1 << extra {
            let d = base + x;
            if d < 256 {
                t[d] = i as u8;
                x += 1;
            } else {
                t[256 + (d >> 7)] = i as u8;
                x += 128;
            }
        }
        i += 1;
    }
    t
};
#[inline(always)]
pub(crate) fn slot(dist: u32) -> usize {
    let d = dist.wrapping_sub(1);
    SLOT[(if d < 256 { d } else { 256 + (d >> 7) }) as usize & 511] as usize
}

/// log2 of 1 + i / 4096, in 1/4096
static LOG: [u16; 4096] = {
    let mut t = [0; 4096];
    let mut i = 0;
    while i < 4096 {
        // one bit of the logarithm per squaring
        let mut x = (4096 + i as u64) << 19;
        let (mut l, mut k) = (0u32, 0);
        while k < 13 {
            x = (x * x) >> 31;
            l <<= 1;
            if x >> 32 != 0 {
                x >>= 1;
                l |= 1;
            }
            k += 1;
        }
        t[i] = ((l + 1) >> 1) as u16;
        i += 1;
    }
    t
};
/// log2(x) in 1/4096 (x > 0)
#[inline(always)]
pub(crate) fn log2(x: u32) -> u32 {
    let e = x.ilog2();
    let m = if e >= 12 { x >> (e - 12) } else { x << (12 - e) };
    (e << 12) + LOG[m as usize & 4095] as u32
}

/// How often a block has each symbol, and about how many bits (in 1/4096) they and the codes take, without extra bits.
#[derive(Clone, Copy)]
pub(crate) struct Hist {
    pub(crate) lens: [u32; LENS],
    pub(crate) dists: [u32; DISTS],
    pub(crate) cost: u64,
}

impl Default for Hist {
    fn default() -> Hist {
        let mut h = Hist { lens: [0; LENS], dists: [0; DISTS], cost: 0 };
        h.lens[256] = 1;
        h
    }
}

impl Hist {
    pub(crate) fn plus(&self, o: &Hist) -> Hist {
        let mut h = Hist { lens: std::array::from_fn(|i| self.lens[i] + o.lens[i]), dists: std::array::from_fn(|i| self.dists[i] + o.dists[i]), cost: 0 };
        h.lens[256] = 1;
        h.count();
        h
    }
    /// `cost` from the counts.
    pub(crate) fn count(&mut self) {
        // a symbol's code length takes about 4 bits of the header, which has 60 more
        let mut cost = 60 << 12;
        for f in [&self.lens[..], &self.dists[..]] {
            let (mut n, mut sum) = (0, 0);
            for &x in f.iter().filter(|&&x| x > 0) {
                n += x;
                sum += x as u64 * log2(x) as u64;
                cost += 4 << 12;
            }
            if n > 0 {
                cost += n as u64 * log2(n) as u64 - sum;
            }
        }
        self.cost = cost;
    }
}

/// The code lengths, `most` at most, that take the fewest bits (or nearly, when `most` cuts them). At least two symbols get a code,
/// used or not: some decoders take no fewer.
pub(crate) fn lengths(freq: &[u32], most: u32, lens: &mut [u8]) {
    lens.fill(0);
    // used symbols, rarest first
    let mut syms = [0u64; LENS];
    let mut n = 0;
    for (i, &f) in freq.iter().enumerate() {
        if f > 0 {
            syms[n] = (f as u64) << 16 | i as u64;
            n += 1;
        }
    }
    let mut i = 0;
    while n < 2 {
        if freq[i] == 0 {
            syms[n] = 1 << 16 | i as u64;
            n += 1;
        }
        i += 1;
    }
    let syms = &mut syms[..n];
    syms.sort_unstable();
    // the two lightest of leaves and nodes make a node; nodes are made in the order of their weight. `up`: the node above each
    let mut weight = [0u64; LENS];
    let (mut leaf_up, mut node_up) = ([0u16; LENS], [0u16; LENS]);
    let (mut leaf, mut node) = (0, 0);
    for made in 0..n - 1 {
        let mut w = 0;
        for _ in 0..2 {
            if leaf < n && (node == made || syms[leaf] >> 16 <= weight[node]) {
                w += syms[leaf] >> 16;
                leaf_up[leaf] = made as u16;
                leaf += 1;
            } else {
                w += weight[node];
                node_up[node] = made as u16;
                node += 1;
            }
        }
        weight[made] = w;
    }
    // depths, from the root (the last node) down
    let mut depth = [0u16; LENS];
    for i in (0..n - 2).rev() {
        depth[i] = depth[node_up[i] as usize] + 1;
    }
    let mut count = [0u32; 16];
    for &u in &leaf_up[..n] {
        count[(depth[u as usize] as u32 + 1).min(most) as usize] += 1;
    }
    // codes cut to `most` take too much room: each step splits a shorter one, whose second half takes one of the longest
    let mut room: i64 = (1..=most).map(|l| (count[l as usize] as i64) << (most - l)).sum::<i64>() - (1 << most);
    while room > 0 {
        let l = (1..most as usize).rev().find(|&l| count[l] > 0).expect("a code that can be split");
        count[l] -= 1;
        count[l + 1] += 2;
        count[most as usize] -= 1;
        room -= 1;
    }
    let mut i = 0;
    for l in (1..=most as usize).rev() {
        for s in &syms[i..i + count[l] as usize] {
            lens[*s as u16 as usize] = l as u8;
        }
        i += count[l] as usize;
    }
}

/// The codes of the lengths, their first bit lowest.
pub(crate) fn codes(lens: &[u8], codes: &mut [u32]) {
    let mut count = [0u32; 16];
    lens.iter().for_each(|&l| count[l as usize] += 1);
    count[0] = 0;
    let mut next = [0u32; 16];
    for l in 1..16 {
        next[l] = (next[l - 1] + count[l - 1]) << 1;
    }
    for (c, &l) in codes.iter_mut().zip(lens) {
        if l > 0 {
            *c = next[l as usize].reverse_bits() >> (32 - l as u32);
            next[l as usize] += 1;
        }
    }
}
