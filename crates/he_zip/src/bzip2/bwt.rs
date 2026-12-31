//! The Burrows-Wheeler transform: all rotations of a block sorted, their last bytes in that order.
//!
//! The suffixes are sorted in linear time by induced sorting (Nong, Zhang, Chan 2009). Suffixes stand for rotations when the block
//! starts with its smallest rotation, so it is turned there first.

/// The last bytes of the sorted rotations of `s`, and the place of `s` itself among them.
pub(super) fn transform(s: &[u8]) -> (Vec<u8>, usize) {
    let n = s.len();
    if n == 0 {
        return (Vec::new(), 0);
    }
    let turn = smallest(s);
    let t = [&s[turn..], &s[..turn]].concat();
    let mut sa = vec![0u32; n];
    sort(&t, &mut sa, 256);
    let own = (n - turn) % n;
    let mut first = 0;
    let last = sa
        .iter()
        .enumerate()
        .map(|(i, &p)| {
            let p = p as usize;
            if p == own {
                first = i;
            }
            if p == 0 { t[n - 1] } else { t[p - 1] }
        })
        .collect();
    (last, first)
}

/// Where the smallest rotation starts: two candidates, each beaten one steps behind the bytes compared.
fn smallest(s: &[u8]) -> usize {
    let n = s.len();
    let at = |i: usize| s[if i >= n { i - n } else { i }];
    let (mut i, mut j, mut k) = (0, 1, 0);
    while i < n && j < n && k < n {
        let (a, b) = (at(i + k), at(j + k));
        if a == b {
            k += 1;
            continue;
        }
        if a > b { i += k + 1 } else { j += k + 1 }
        if i == j {
            j += 1;
        }
        k = 0;
    }
    i.min(j)
}

trait Symbol: Copy + Ord {
    fn at(self) -> usize;
}
impl Symbol for u8 {
    #[inline(always)]
    fn at(self) -> usize {
        self as usize
    }
}
impl Symbol for u32 {
    #[inline(always)]
    fn at(self) -> usize {
        self as usize
    }
}

const NONE: u32 = u32::MAX;
const MARK: u32 = 1 << 31;

/// Sort the suffixes of `s` (symbols below `kinds`, the end of the text smaller than any) into `sa`.
fn sort<T: Symbol>(s: &[T], sa: &mut [u32], kinds: usize) {
    let n = s.len();
    if n < 2 {
        sa.fill(0);
        return;
    }
    let mut count = vec![0u32; kinds];
    s.iter().for_each(|x| count[x.at()] += 1);
    // "rising" suffixes are smaller than the one a symbol later, the others "falling"; the ones to know first (`tops`) are rising
    // with a falling one a symbol before them
    let mut tops: Vec<u32> = Vec::new();
    let mut rising = false;
    for i in (0..n - 1).rev() {
        let up = s[i] < s[i + 1] || (s[i] == s[i + 1] && rising);
        if rising && !up {
            tops.push(i as u32 + 1);
        }
        rising = up;
    }
    tops.reverse();
    induce(s, sa, &count, &tops);
    let m = tops.len();
    if m < 2 {
        return;
    }
    // their pieces (from one to the next) are sorted now: name them in that order, equal ones alike
    let mut name = vec![NONE; n / 2 + 1];
    let mut k = 0;
    let mut is_top = vec![0u64; n / 64 + 1];
    tops.iter().for_each(|&p| is_top[p as usize / 64] |= 1 << (p % 64));
    let top = |p: usize| is_top[p / 64] >> (p % 64) & 1 != 0;
    let mut before = usize::MAX;
    for &p in sa.iter() {
        let p = p as usize;
        if !top(p) {
            continue;
        }
        if before != usize::MAX && !same(s, before, p, &top) {
            k += 1;
        }
        name[p / 2] = k;
        before = p;
    }
    let kinds = k as usize + 1;
    let order: Vec<u32> = if kinds < m {
        // equal ones: their order is that of the text of names
        let names: Vec<u32> = tops.iter().map(|&p| name[p as usize / 2]).collect();
        drop(name);
        let mut order = vec![0u32; m];
        sort(&names, &mut order, kinds);
        order.into_iter().map(|x| tops[x as usize]).collect()
    } else {
        sa.iter().copied().filter(|&p| top(p as usize)).collect()
    };
    induce(s, sa, &count, &order);
}

/// Whether the pieces at `a` and `b` are equal, up to and with the next top.
fn same<T: Symbol>(s: &[T], a: usize, b: usize, top: &impl Fn(usize) -> bool) -> bool {
    let n = s.len();
    let mut k = 0;
    loop {
        if a + k >= n || b + k >= n || s[a + k] != s[b + k] {
            return false;
        }
        if k > 0 && (top(a + k) || top(b + k)) {
            return top(a + k) && top(b + k);
        }
        k += 1;
    }
}

/// From the order of `tops` that of all suffixes: the falling ones from left to right, each put by the suffix that starts behind
/// its first symbol, then the rising ones from right to left in the same way. A suffix is marked where it is put when the one
/// before it belongs to the second pass, so neither pass looks into the text for nothing.
fn induce<T: Symbol>(s: &[T], sa: &mut [u32], count: &[u32], tops: &[u32]) {
    let n = s.len();
    let mut starts = Vec::with_capacity(count.len());
    let mut sum = 0;
    for &c in count {
        starts.push(sum);
        sum += c;
    }
    let ends: Vec<u32> = starts.iter().zip(count).map(|(a, c)| a + c).collect();
    sa.fill(NONE);
    let mut to = ends.clone();
    for &p in tops.iter().rev() {
        let e = &mut to[s[p as usize].at()];
        *e -= 1;
        sa[*e as usize] = p;
    }
    let mut falling = |sa: &mut [u32], p: usize| {
        let x = s[p];
        let mark = if p > 0 && s[p - 1] < x { MARK } else { 0 };
        let e = &mut starts[x.at()];
        sa[*e as usize] = p as u32 | mark;
        *e += 1;
    };
    falling(sa, n - 1);
    for i in 0..n {
        let v = sa[i];
        if v > 0 && v < MARK {
            falling(sa, v as usize - 1);
        }
    }
    // (every rising suffix is put before its place is come to: the tops there are written over)
    let mut to = ends;
    for i in (0..n).rev() {
        let v = sa[i];
        if v >= MARK {
            let v = v ^ MARK;
            sa[i] = v;
            let p = v as usize - 1;
            let x = s[p];
            let e = &mut to[x.at()];
            *e -= 1;
            sa[*e as usize] = p as u32 | if p > 0 && s[p - 1] <= x { MARK } else { 0 };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples;

    #[test]
    fn sorted() {
        for s in samples::all().iter().filter(|s| s.len() < 3000) {
            let n = s.len();
            let mut order: Vec<usize> = (0..n).collect();
            let turn = |i: usize| s[i..].iter().chain(&s[..i]);
            order.sort_by(|&a, &b| turn(a).cmp(turn(b)));
            let last: Vec<u8> = order.iter().map(|&i| s[(i + n - 1) % n]).collect();
            let (l, first) = transform(s);
            assert!(l == last && (n == 0 || turn(order[first]).eq(s)));
        }
    }
}
