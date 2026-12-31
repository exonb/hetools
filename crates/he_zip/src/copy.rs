//! The copies of the decoders: whole words, which may run past the end of what was asked for.
use std::ptr::copy_nonoverlapping;

/// `n` bytes from `s` to `d`, 16 at a time (at least 16).
///
/// # Safety
/// `n + 16` bytes may be read at `s` and written at `d`; the two do not overlap within 16 bytes.
#[inline(always)]
pub(crate) unsafe fn copy_over(mut s: *const u8, mut d: *mut u8, n: usize) {
    unsafe {
        let end = d.add(n);
        loop {
            copy_nonoverlapping(s, d, 16);
            s = s.add(16);
            d = d.add(16);
            if d >= end {
                return;
            }
        }
    }
}

/// The match copy of every LZ format: `n` bytes to `d` from `dist` bytes back, bytes written by the copy itself included.
///
/// # Safety
/// `dist > 0`, `dist` bytes lie before `d`, and `n + 16` bytes may be written at `d`.
#[inline(always)]
pub(crate) unsafe fn copy_back(d: *mut u8, dist: usize, n: usize) {
    unsafe {
        if dist >= 16 {
            copy_over(d.sub(dist), d, n)
        } else {
            repeat(d, dist, n)
        }
    }
}

/// `copy_back` of a short distance: once some of it is written, the pattern also repeats at multiples of the distance, of which
/// one is as large as the words copied.
unsafe fn repeat(d: *mut u8, dist: usize, n: usize) {
    const STEP: [u8; 16] = [0, 8, 8, 9, 8, 10, 12, 14, 8, 9, 10, 11, 12, 13, 14, 15];
    unsafe {
        let mut i = 0;
        if dist < 8 {
            for k in 0..8 {
                *d.add(k) = *d.add(k).sub(dist);
            }
            i = 8;
        }
        let step = STEP[dist] as usize;
        while i < n.min(32) {
            copy_nonoverlapping(d.add(i).sub(step), d.add(i), 8);
            i += 8;
        }
        if n > 32 {
            copy_over(d.add(i).sub(2 * step), d.add(i), n - i);
        }
    }
}

/// `copy_back` that writes `n` bytes and no more.
///
/// # Safety
/// `dist > 0`, `dist` bytes lie before `d`, and `n` bytes may be written at `d`.
pub(crate) unsafe fn copy_back_exact(d: *mut u8, dist: usize, n: usize) {
    unsafe {
        if dist >= n {
            return copy_nonoverlapping(d.sub(dist), d, n);
        }
        let most = n.saturating_sub(16);
        if most > 0 {
            copy_back(d, dist, most);
        }
        for i in most..n {
            *d.add(i) = *d.add(i).sub(dist);
        }
    }
}

/// A place in a buffer that several threads fill, each its own part of it.
#[derive(Clone, Copy)]
pub(crate) struct Part(*mut u8);
// SAFETY: a plain address; every use of it is unsafe and answers for the part it writes
unsafe impl Send for Part {}
unsafe impl Sync for Part {}
impl Part {
    pub(crate) fn new(p: *mut u8) -> Part {
        Part(p)
    }
    pub(crate) fn get(self) -> *mut u8 {
        self.0
    }
}

#[inline(always)]
pub(crate) fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}
#[inline(always)]
pub(crate) fn u64_at(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}

/// Length of the common run of `b[a..]` and `b[p..]` (`a < p`), `p` running to `end` at most.
#[inline(always)]
pub(crate) fn common(b: &[u8], a: usize, p: usize, end: usize) -> usize {
    assert!(a < p && end <= b.len());
    let mut n = 0;
    while p + n + 8 <= end {
        // SAFETY: a < p and p + n + 8 <= end, which is inside
        let at = |i: usize| unsafe { b.as_ptr().add(i + n).cast::<u64>().read_unaligned() };
        let x = u64::from_le(at(a) ^ at(p));
        if x != 0 {
            return n + (x.trailing_zeros() / 8) as usize;
        }
        n += 8;
    }
    while p + n < end && b[a + n] == b[p + n] {
        n += 1;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeats() {
        for dist in 1..40 {
            for n in 1..70 {
                let mut a: Vec<u8> = (0..dist as u8).collect();
                a.resize(dist + n + 16, 0xff);
                let mut b = a.clone();
                // SAFETY: room for n + 16 bytes after dist bytes
                unsafe {
                    copy_back(a.as_mut_ptr().add(dist), dist, n);
                    copy_back_exact(b.as_mut_ptr().add(dist), dist, n);
                }
                assert!((0..dist + n).all(|i| a[i] == (i % dist) as u8 && b[i] == a[i]));
                assert!(b[dist + n..].iter().all(|&x| x == 0xff));
            }
        }
    }
}
