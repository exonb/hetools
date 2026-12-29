//! Interval lookup over rows sorted by start, with a running maximum of end (`running_max`): no tree, two columns and one
//! derived column, so it works on memory-mapped tables as they are. Intervals are half-open `[s, e)`; a row overlaps a query
//! when `start < e && end > s`. Rows are read through closures (columns, records, any layout); `T` is any ordered number.
//!
//! - one query: binary search for the last row starting before `e`, then walk back while the running maximum still reaches `s`;
//! - a batch sorted by start (`batch`): the search point only moves forward, so a sorted batch costs one pass over the rows
//!   plus the walk-backs.
//!
//! Closed intervals `[s, e]` are half-open `[s, e + 1)`: callers holding inclusive ends pass `end + 1` (and the maximum + 1).
use std::ops::Range;

/// `out[i]` = the largest `end` of rows `rows.start..=i` (one range, e.g. one chromosome); `out` covers the same rows.
pub fn running_max<T: Copy + Ord>(end: impl Fn(usize) -> T, rows: Range<usize>, out: &mut [T]) {
    let lo = rows.start;
    let mut m = None;
    for i in rows {
        let e = end(i);
        let v = m.map_or(e, |x: T| x.max(e));
        out[i - lo] = v;
        m = Some(v);
    }
}

/// The rows of `rows` overlapping `[s, e)`, ascending, appended to `out`. `maxend(i)` is the running maximum of row `i`.
pub fn overlapping<T: Copy + Ord>(start: impl Fn(usize) -> T, end: impl Fn(usize) -> T, maxend: impl Fn(usize) -> T, rows: Range<usize>, s: T, e: T, out: &mut Vec<usize>) {
    let hi = first_from(&start, rows.clone(), e);
    walk(&end, &maxend, rows.start, hi, s, out);
}

/// Queries sorted by start, each answered by `f(query index, overlapping rows ascending)`.
pub fn batch<T: Copy + Ord>(start: impl Fn(usize) -> T, end: impl Fn(usize) -> T, maxend: impl Fn(usize) -> T, rows: Range<usize>, queries: &[(T, T)], mut f: impl FnMut(usize, &[usize])) {
    let mut hi = rows.start;
    let mut buf = Vec::new();
    for (k, &(s, e)) in queries.iter().enumerate() {
        debug_assert!(k == 0 || queries[k - 1].0 <= s, "he_iv::batch: queries not sorted by start");
        // the last row starting before e moves forward with the queries' starts only when e grows; keep it monotone where it can
        if hi < rows.end && start(hi) < e {
            hi = first_from(&start, hi..rows.end, e);
        } else if hi > rows.start && start(hi - 1) >= e {
            hi = first_from(&start, rows.start..hi, e);
        }
        buf.clear();
        walk(&end, &maxend, rows.start, hi, s, &mut buf);
        f(k, &buf);
    }
}

/// The first row of `rows` whose start is >= `e`.
fn first_from<T: Copy + Ord>(start: &impl Fn(usize) -> T, rows: Range<usize>, e: T) -> usize {
    let (mut a, mut b) = (rows.start, rows.end);
    while a < b {
        let m = a + (b - a) / 2;
        if start(m) < e {
            a = m + 1;
        } else {
            b = m;
        }
    }
    a
}

fn walk<T: Copy + Ord>(end: &impl Fn(usize) -> T, maxend: &impl Fn(usize) -> T, lo: usize, hi: usize, s: T, out: &mut Vec<usize>) {
    let from = out.len();
    let mut i = hi;
    while i > lo {
        i -= 1;
        if maxend(i) <= s {
            break;
        }
        if end(i) > s {
            out.push(i);
        }
    }
    out[from..].reverse();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn long_feature_and_batch() {
        // rows [0,1000) [10,20) [30,40) [500,600)
        let st = [0u32, 10, 30, 500];
        let en = [1000u32, 20, 40, 600];
        let mut mx = [0u32; 4];
        running_max(|i| en[i], 0..4, &mut mx);
        let q = |s, e| {
            let mut o = vec![];
            overlapping(|i| st[i], |i| en[i], |i| mx[i], 0..4, s, e, &mut o);
            o
        };
        assert_eq!(q(35, 100), [0, 2]);
        assert_eq!(q(20, 30), [0]);
        assert!(q(2000, 3000).is_empty());
        let qs = [(0u32, 5u32), (15, 35), (35, 100), (550, 551), (2000, 3000)];
        let mut got = vec![];
        batch(|i| st[i], |i| en[i], |i| mx[i], 0..4, &qs, |k, r| got.push((k, r.to_vec())));
        let want: Vec<(usize, Vec<usize>)> = qs.iter().enumerate().map(|(k, &(s, e))| (k, q(s, e))).collect();
        assert_eq!(got, want);
    }
}
