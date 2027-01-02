//! Texts by lines. [`lines`]: what changed between two, for people to read (long runs without a change left out). [`merge`]: two texts
//! that were both made of a third put together again, unless both changed the same place.
//!
//! ```
//! let base = "a\nb\nc\nd\n";
//! assert_eq!(he_diff::merge(base, "a\nB\nc\nd\n", "a\nb\nc\nd\ne\n").as_deref(), Some("a\nB\nc\nd\ne\n"));
//! assert_eq!(he_diff::merge(base, "a\nB\nc\nd\n", "a\nx\nc\nd\n"), None);
//! ```

/// (' ' same, '-' only in a, '+' only in b, '…' lines left out), line
pub fn lines<'a>(a: &'a str, b: &'a str) -> Vec<(char, &'a str)> {
    let (x, y): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    fold(whole(&x, &y))
}

/// The same without leaving anything out.
fn whole<'a>(x: &[&'a str], y: &[&'a str]) -> Vec<(char, &'a str)> {
    let head = x.iter().zip(y).take_while(|(p, q)| p == q).count();
    let tail = x[head..].iter().rev().zip(y[head..].iter().rev()).take_while(|(p, q)| p == q).count();
    let mut v: Vec<(char, &str)> = x[..head].iter().map(|l| (' ', *l)).collect();
    v.extend(middle(&x[head..x.len() - tail], &y[head..y.len() - tail]));
    v.extend(x[x.len() - tail..].iter().map(|l| (' ', *l)));
    v
}

fn middle<'a>(x: &[&'a str], y: &[&'a str]) -> Vec<(char, &'a str)> {
    // texts this different are shown as one replaced by the other; also bounds the memory (LIMIT² numbers)
    const LIMIT: usize = 2000;
    let whole = || x.iter().map(|l| ('-', *l)).chain(y.iter().map(|l| ('+', *l))).collect();
    if x.is_empty() || y.is_empty() {
        return whole();
    }
    let max = (x.len() + y.len()).min(LIMIT);
    let at = |k: isize| (k + max as isize + 1) as usize;
    // furthest x on each diagonal, one row kept per number of changes
    let mut far = vec![0usize; 2 * max + 3];
    let mut trace: Vec<Vec<usize>> = Vec::new();
    let mut done = false;
    'search: for d in 0..=max as isize {
        // the row before: diagonals -d..=d
        trace.push(far[at(-d)..=at(d)].to_vec());
        for k in (-d..=d).step_by(2) {
            let mut i = if k == -d || k != d && far[at(k - 1)] < far[at(k + 1)] { far[at(k + 1)] } else { far[at(k - 1)] + 1 };
            while i < x.len() && ((i as isize - k) as usize) < y.len() && x[i] == y[(i as isize - k) as usize] {
                i += 1;
            }
            far[at(k)] = i;
            if i >= x.len() && i as isize - k >= y.len() as isize {
                done = true;
                break 'search;
            }
        }
    }
    if !done {
        return whole();
    }
    let mut v = Vec::new();
    let (mut i, mut j) = (x.len() as isize, y.len() as isize);
    for d in (0..trace.len() as isize).rev() {
        let row = |k: isize| trace[d as usize][(k + d) as usize];
        let k = i - j;
        let down = d > 0 && (k == -d || k != d && row(k - 1) < row(k + 1));
        let pk = if down { k + 1 } else { k - 1 };
        let (pi, pj) = if d == 0 { (0, 0) } else { (row(pk) as isize, row(pk) as isize - pk) };
        while i > pi && j > pj {
            i -= 1;
            j -= 1;
            v.push((' ', x[i as usize]));
        }
        if d > 0 {
            if down {
                j -= 1;
                v.push(('+', y[j as usize]));
            } else {
                i -= 1;
                v.push(('-', x[i as usize]));
            }
        }
    }
    v.reverse();
    v
}

/// Long runs without a change are left out.
fn fold(v: Vec<(char, &str)>) -> Vec<(char, &str)> {
    const NEAR: usize = 3;
    let changed: Vec<usize> = v.iter().enumerate().filter(|(_, l)| l.0 != ' ').map(|(i, _)| i).collect();
    let mut out = Vec::new();
    let mut c = 0;
    let mut gap = false;
    for (i, l) in v.iter().enumerate() {
        while c < changed.len() && changed[c] + NEAR < i {
            c += 1;
        }
        if changed.get(c).is_some_and(|&p| p <= i + NEAR) {
            out.push(*l);
            gap = false;
        } else if !gap {
            out.push(('…', ""));
            gap = true;
        }
    }
    out
}

/// Lines `from..to` of the base became `lines`.
#[derive(PartialEq)]
struct Hunk<'a> {
    from: usize,
    to: usize,
    lines: Vec<&'a str>,
}

fn hunks<'a>(x: &[&'a str], y: &[&'a str]) -> Vec<Hunk<'a>> {
    let (mut out, mut at, mut open) = (Vec::<Hunk>::new(), 0, false);
    for (c, l) in whole(x, y) {
        if c == ' ' {
            (at, open) = (at + 1, false);
            continue;
        }
        if !open {
            out.push(Hunk { from: at, to: at, lines: Vec::new() });
            open = true;
        }
        let h = out.last_mut().expect("just pushed");
        if c == '-' {
            at += 1;
            h.to = at;
        } else {
            h.lines.push(l);
        }
    }
    out
}

/// `a` and `b` were both made of `base`: one text with the changes of both. None where they meet: changes of the same lines or of lines
/// side by side, unless they are the same change. Line ends are kept as they are.
pub fn merge(base: &str, a: &str, b: &str) -> Option<String> {
    if a == b || b == base {
        return Some(a.into());
    }
    if a == base {
        return Some(b.into());
    }
    let split = |s| str::split(s, '\n').collect::<Vec<_>>();
    let (l, x, y) = (split(base), split(a), split(b));
    let (x, y) = (hunks(&l, &x), hunks(&l, &y));
    let (mut i, mut j, mut at, mut out) = (0, 0, 0, Vec::<&str>::with_capacity(l.len()));
    while i < x.len() || j < y.len() {
        let h = match (x.get(i), y.get(j)) {
            (Some(p), Some(q)) if p.from <= q.to && q.from <= p.to => {
                // (the same change may touch nothing else)
                if p != q || x.get(i + 1).is_some_and(|n| n.from <= q.to) || y.get(j + 1).is_some_and(|n| n.from <= p.to) {
                    return None;
                }
                j += 1;
                i += 1;
                p
            }
            (Some(p), q) if q.is_none_or(|q| p.from < q.from) => {
                i += 1;
                p
            }
            (_, Some(q)) => {
                j += 1;
                q
            }
            _ => break,
        };
        out.extend(&l[at..h.from]);
        out.extend(&h.lines);
        at = h.to;
    }
    out.extend(&l[at..]);
    Some(out.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small() {
        assert_eq!(lines("a\nb\nc\nd", "a\nx\nc\nd\ne"), [(' ', "a"), ('-', "b"), ('+', "x"), (' ', "c"), (' ', "d"), ('+', "e")]);
        assert_eq!(lines("a", "a"), [('…', "")]);
    }

    fn texts(seed: u64) -> impl FnMut(usize) -> Vec<&'static str> {
        let mut x = seed;
        move |n| {
            (0..n)
                .map(|_| {
                    x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                    ["a", "b", "c"][(x >> 40) as usize % 3]
                })
                .collect()
        }
    }

    /// Both texts can be put together again from the difference.
    #[test]
    fn both_are_in_it() {
        let mut text = texts(7);
        for _ in 0..3000 {
            let (a, b) = (text(12), text(12));
            let d = whole(&a, &b);
            assert_eq!(d.iter().filter(|l| l.0 != '+').map(|l| l.1).collect::<Vec<_>>(), a);
            assert_eq!(d.iter().filter(|l| l.0 != '-').map(|l| l.1).collect::<Vec<_>>(), b);
        }
    }

    /// Either way round it is the same, and changes far apart always come together.
    #[test]
    fn merges() {
        let mut text = texts(11);
        for _ in 0..3000 {
            let [base, a, b] = [text(8), text(8), text(8)].map(|t| t.join("\n"));
            assert_eq!(merge(&base, &a, &b), merge(&base, &b, &a));
            let on = |x: &str, y: &str| format!("{x}\n--1\n--2\n--3\n{y}");
            assert_eq!(merge(&on(&base, &base), &on(&a, &base), &on(&base, &b)), Some(on(&a, &b)));
        }
        assert_eq!(merge("", "x", "y"), None);
        assert_eq!(merge("a\n", "a\nb\n", "a\nb\n").as_deref(), Some("a\nb\n"));
        assert_eq!(merge("a\r\nb\r\nc\r\nd", "A\r\nb\r\nc\r\nd", "a\r\nb\r\nc\r\nD").as_deref(), Some("A\r\nb\r\nc\r\nD"));
    }
}
