//! Striped Smith-Waterman (Farrar 2007) over the target, the query row by row: the score and end cell of `sw_end`, the
//! same cell (first in row-major order among the best) and the same affine recurrences, in 16 lanes of i16.
//!
//! Layout: target position j sits in stripe k = j % seg, lane j / seg. Per query base, one pass over the stripes with
//! the horizontal gap carried along each lane, then the lazy-F loop for gaps that cross from one lane into the next.
//! The end cell: the first row reaching the best score is remembered; the rows up to it are run again and that row is
//! scanned for the first column holding the score (at most twice the work of the first pass).

use crate::Sc;

const L: usize = 16;
type V = [i16; L];
const LOW: i16 = i16::MIN / 2;

#[inline(always)]
fn splat(x: i16) -> V {
    [x; L]
}
#[inline(always)]
fn adds(a: V, b: V) -> V {
    std::array::from_fn(|l| a[l].saturating_add(b[l]))
}
#[inline(always)]
fn subs(a: V, b: V) -> V {
    std::array::from_fn(|l| a[l].saturating_sub(b[l]))
}
#[inline(always)]
fn max(a: V, b: V) -> V {
    std::array::from_fn(|l| a[l].max(b[l]))
}
/// lanes moved up by one, `fill` into lane 0
#[inline(always)]
fn shift(a: V, fill: i16) -> V {
    std::array::from_fn(|l| if l == 0 { fill } else { a[l - 1] })
}
#[inline(always)]
fn any_gt(a: V, b: V) -> bool {
    (0..L).fold(false, |acc, l| acc | (a[l] > b[l]))
}
#[inline(always)]
fn hmax(a: V) -> i16 {
    a.iter().copied().fold(i16::MIN, i16::max)
}

#[inline(always)]
fn code(c: u8) -> usize {
    match c {
        b'A' => 0,
        b'C' => 1,
        b'G' => 2,
        b'T' => 3,
        _ => 4,
    }
}

/// whether the striped kernel can hold the scores of q against t (i16, no overflow)
pub fn fits(q: &[u8], t: &[u8], sc: &Sc) -> bool {
    let top = sc.mat as i64 * q.len().min(t.len()) as i64;
    t.len() >= 2 * L && top < (i16::MAX as i64 - 64) && sc.mat > 0 && sc.go + sc.ge > 0 && sc.ge >= 0 && (sc.mis as i64) > LOW as i64 && sc.go + sc.ge < 10_000
}

struct Run {
    /// per code, striped scores of the target
    prof: Vec<V>,
    h: Vec<V>,
    h2: Vec<V>,
    e: Vec<V>,
}

#[inline(always)]
fn kernel(q: &[u8], t: &[u8], sc: &Sc, upto: Option<usize>) -> (i32, usize, Vec<V>, usize) {
    let n = t.len();
    let seg = n.div_ceil(L);
    let mut r = Run { prof: vec![splat(LOW); 5 * seg], h: vec![splat(0); seg], h2: vec![splat(0); seg], e: vec![splat(LOW); seg] };
    for c in 0..4u8 {
        let base = [b'A', b'C', b'G', b'T'][c as usize];
        for k in 0..seg {
            let v = &mut r.prof[c as usize * seg + k];
            for l in 0..L {
                let j = l * seg + k;
                if j < n {
                    v[l] = if t[j] == base { sc.mat as i16 } else { sc.mis as i16 };
                }
            }
        }
    }
    for k in 0..seg {
        let v = &mut r.prof[4 * seg + k];
        for l in 0..L {
            if l * seg + k < n {
                v[l] = sc.mis as i16;
            }
        }
    }
    let (go, ge) = (splat((sc.go + sc.ge) as i16), splat(sc.ge as i16));
    let zero = splat(0);
    let (mut best, mut ibest) = (0i16, usize::MAX);
    let rows = upto.map_or(q.len(), |u| u + 1);
    for (i, &qc) in q.iter().enumerate().take(rows) {
        let p = &r.prof[code(qc) * seg..(code(qc) + 1) * seg];
        let mut vf = splat(LOW);
        let mut vmax = zero;
        // diagonal of stripe 0: the previous row's last stripe, moved one lane up
        let mut vh = shift(r.h[seg - 1], 0);
        for k in 0..seg {
            vh = adds(vh, p[k]);
            vh = max(vh, r.e[k]);
            vh = max(vh, vf);
            vh = max(vh, zero);
            vmax = max(vmax, vh);
            let prev = r.h[k];
            r.h2[k] = vh;
            let g = subs(vh, go);
            r.e[k] = max(subs(r.e[k], ge), g);
            vf = max(subs(vf, ge), g);
            vh = prev;
        }
        // lazy F: horizontal gaps that run on into the next lane
        let mut k = 0usize;
        vf = shift(vf, LOW);
        while any_gt(vf, subs(r.h2[k], go)) {
            let vh = max(r.h2[k], vf);
            r.h2[k] = vh;
            vmax = max(vmax, vh);
            r.e[k] = max(r.e[k], subs(vh, go));
            vf = subs(vf, ge);
            k += 1;
            if k == seg {
                k = 0;
                vf = shift(vf, LOW);
            }
        }
        std::mem::swap(&mut r.h, &mut r.h2);
        let m = hmax(vmax);
        if m > best {
            best = m;
            ibest = i;
        }
    }
    (best as i32, ibest, r.h, seg)
}

#[inline(always)]
fn sw_end_body(q: &[u8], t: &[u8], sc: &Sc) -> (i32, usize, usize) {
    let (best, ibest, _, _) = kernel(q, t, sc, None);
    if best <= 0 {
        return (0, 0, 0);
    }
    // the row of the first best cell again; its first column with the score
    let (_, _, h, seg) = kernel(q, t, sc, Some(ibest));
    let j = (0..t.len()).find(|&j| h[j % seg][j / seg] as i32 == best).unwrap_or(0);
    (best, ibest + 1, j + 1)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn sw_score_avx2(q: &[u8], t: &[u8], sc: &Sc) -> i32 {
    kernel(q, t, sc, None).0
}

/// The best local score only (one pass; callers check `fits`).
pub fn sw_score(q: &[u8], t: &[u8], sc: &Sc) -> i32 {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: the CPU has AVX2 (checked just above)
            return unsafe { sw_score_avx2(q, t, sc) };
        }
    }
    kernel(q, t, sc, None).0
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn sw_end_avx2(q: &[u8], t: &[u8], sc: &Sc) -> (i32, usize, usize) {
    sw_end_body(q, t, sc)
}

/// `sw_end` through the striped kernel (callers check `fits`).
pub fn sw_end(q: &[u8], t: &[u8], sc: &Sc) -> (i32, usize, usize) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: the CPU has AVX2 (checked just above)
            return unsafe { sw_end_avx2(q, t, sc) };
        }
    }
    sw_end_body(q, t, sc)
}
