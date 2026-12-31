//! The match finder of the strongest levels: every place of the input so far, in binary trees ordered by the bytes that follow,
//! one tree for each hash of 4 bytes. A new place becomes the root of its tree; the way down splits the old tree around it and
//! passes the places with the longest common bytes, the nearest first.
use crate::copy::{common, u32_at};

/// a match: its length and its distance
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(crate) struct Match {
    pub len: u32,
    pub dist: u32,
}

pub(crate) struct Tree {
    /// per hash the root, per place (modulo the window) the roots below it: smaller, larger; places are counted from 1, 0 is none
    head: Vec<u32>,
    below: Vec<[u32; 2]>,
    /// the last place of every 3 and of every 2 bytes (empty when such matches are not wanted)
    head3: Vec<u32>,
    head2: Vec<u32>,
    bits: u32,
    mask: usize,
    window: usize,
    /// steps down a tree; matches of `nice` bytes end a search
    depth: usize,
    nice: usize,
}

const BITS3: u32 = 16;
const MUL: u32 = 0x9E3779B1;

impl Tree {
    /// For matches of at least `min` (2, 3 or 4) bytes, at most `window` bytes back, in an input of `n` bytes.
    pub(crate) fn new(n: usize, window: usize, min: usize, depth: usize, nice: usize) -> Tree {
        let slots = window.min(n).max(16).next_power_of_two();
        let bits = slots.trailing_zeros().clamp(10, 20);
        let small = |on: bool, bits: u32| vec![0u32; if on { 1 << bits } else { 0 }];
        Tree { head: small(true, bits), below: vec![[0; 2]; slots], head3: small(min <= 3, BITS3), head2: small(min <= 2, 16), bits, mask: slots - 1, window: window.min(slots), depth, nice }
    }

    /// Add place `p`, its bytes compared up to `end` (the same one at every place: the order in the trees depends on it), and append
    /// its matches up to `to` to `found`: longer and longer, each at the smallest distance seen for its length. `end - p` must be
    /// 4 at least.
    pub(crate) fn find(&mut self, raw: &[u8], p: usize, end: usize, to: usize, found: &mut Vec<Match>) {
        let first = found.len();
        let mut best = 1;
        let here = u32_at(raw, p);
        let stop = end.min(p + self.nice);
        for (head, bits, min) in [(&mut self.head2, 16, 2), (&mut self.head3, BITS3, 3)] {
            if head.is_empty() {
                continue;
            }
            let h = ((here << (32 - 8 * min as u32)).wrapping_mul(MUL) >> (32 - bits)) as usize;
            let a = std::mem::replace(&mut head[h], p as u32 + 1) as usize;
            if a > 0 && p + 1 - a <= self.window && p + best < stop && (best < min || raw[a - 1 + best] == raw[p + best]) {
                let n = common(raw, a - 1, p, stop);
                if n >= min && n > best {
                    best = n;
                    found.push(Match { len: n as u32, dist: (p + 1 - a) as u32 });
                }
            }
        }
        self.walk::<true>(raw, p, end, best.max(3), found);
        if let [.., m] = &mut found[first..] {
            // (the bytes compared end at `nice`)
            let n = m.len as usize;
            if n >= self.nice {
                m.len += common(raw, p + n - m.dist as usize, p + n, to.max(p + n)) as u32;
            }
        }
        if p + self.nice > to {
            let room = to.saturating_sub(p) as u32;
            found[first..].iter_mut().for_each(|m| m.len = m.len.min(room));
        }
    }

    /// Add place `p` without a search.
    pub(crate) fn skip(&mut self, raw: &[u8], p: usize, end: usize) {
        let here = u32_at(raw, p);
        if !self.head2.is_empty() {
            self.head2[((here << 16).wrapping_mul(MUL) >> 16) as usize] = p as u32 + 1;
        }
        if !self.head3.is_empty() {
            self.head3[((here << 8).wrapping_mul(MUL) >> (32 - BITS3)) as usize] = p as u32 + 1;
        }
        self.walk::<false>(raw, p, end, 0, &mut Vec::new());
    }

    #[inline(always)]
    fn walk<const FIND: bool>(&mut self, raw: &[u8], p: usize, end: usize, mut best: usize, found: &mut Vec<Match>) {
        let h = (u32_at(raw, p).wrapping_mul(MUL) >> (32 - self.bits)) as usize;
        let mut at = std::mem::replace(&mut self.head[h], p as u32 + 1) as usize;
        let stop = end.min(p + self.nice);
        // the open ends of the two halves: (slot, side)
        let (mut lo, mut hi) = ((p & self.mask, 0), (p & self.mask, 1));
        let (mut nlo, mut nhi) = (0usize, 0usize);
        for _ in 0..self.depth {
            if at == 0 || p + 1 - at >= self.window {
                break;
            }
            let a = at - 1;
            let n = nlo.min(nhi);
            let n = n + common(raw, a + n, p + n, stop);
            let slot = a & self.mask;
            if n > best && FIND {
                best = n;
                found.push(Match { len: n as u32, dist: (p - a) as u32 });
            }
            if p + n == stop {
                // as good as equal: the new place takes the old one's
                self.below[lo.0][lo.1] = self.below[slot][0];
                self.below[hi.0][hi.1] = self.below[slot][1];
                return;
            }
            if raw[a + n] < raw[p + n] {
                self.below[lo.0][lo.1] = at as u32;
                lo = (slot, 1);
                at = self.below[slot][1] as usize;
                nlo = n;
            } else {
                self.below[hi.0][hi.1] = at as u32;
                hi = (slot, 0);
                at = self.below[slot][0] as usize;
                nhi = n;
            }
        }
        self.below[lo.0][lo.1] = 0;
        self.below[hi.0][hi.1] = 0;
    }
}
