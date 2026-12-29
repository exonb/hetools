//! Pairwise nucleotide alignment (Gotoh affine gaps), pure and allocation-bounded (no threads, no IO: wasm too).
//! Sequences are normalised bytes (A C G T N). Scoring: match +mat, mismatch mis,
//! gap of length L costs open + ext*L. Karlin-Altschul statistics use the
//! BLASTN values for 2/-3, gaps 5/2.

const NEG: i32 = i32::MIN / 4;
pub const LAMBDA: f64 = 0.625;
pub const KAPPA: f64 = 0.41;

#[derive(Clone, Copy, Debug)]
pub struct Sc {
    pub mat: i32,
    pub mis: i32,
    pub go: i32,
    pub ge: i32,
}

impl Default for Sc {
    fn default() -> Self {
        Sc { mat: 2, mis: -3, go: 5, ge: 2 }
    }
}

impl Sc {
    #[inline(always)]
    pub fn s(&self, a: u8, b: u8) -> i32 {
        if a == b && a != b'N' {
            self.mat
        } else {
            self.mis
        }
    }
}

pub fn evalue(score: i32, m: usize, n: usize) -> f64 {
    KAPPA * (m.max(1) as f64) * (n.max(1) as f64) * (-LAMBDA * score as f64).exp()
}

pub fn bits(score: i32) -> f64 {
    (LAMBDA * score as f64 - KAPPA.ln()) / std::f64::consts::LN_2
}

/// DUST-style low-complexity score: sum over triplets c(c-1)/2 / (n-1).
/// Random sequence ~0.4; (CA)n ~10. Values > 2 mean low complexity.
pub fn dust(s: &[u8]) -> f64 {
    if s.len() < 4 {
        return 0.0;
    }
    let mut c = [0u32; 64];
    let mut n = 0u32;
    for w in s.windows(3) {
        let mut k = 0usize;
        let mut ok = true;
        for &x in w {
            k = k * 4
                + match x {
                    b'A' => 0,
                    b'C' => 1,
                    b'G' => 2,
                    b'T' => 3,
                    _ => {
                        ok = false;
                        0
                    }
                };
        }
        if ok {
            c[k] += 1;
            n += 1;
        }
    }
    if n < 2 {
        return 0.0;
    }
    c.iter().map(|&x| (x * x.saturating_sub(1)) as f64 / 2.0).sum::<f64>() / (n - 1) as f64
}

pub const DUST_MAX: f64 = 2.0;

/// Normalise to upper-case ACGTN.
pub fn norm(s: &[u8]) -> Vec<u8> {
    s.iter()
        .map(|&c| match c {
            b'A' | b'a' => b'A',
            b'C' | b'c' => b'C',
            b'G' | b'g' => b'G',
            b'T' | b't' => b'T',
            _ => b'N',
        })
        .collect()
}

pub fn revcomp(s: &[u8]) -> Vec<u8> {
    s.iter()
        .rev()
        .map(|&c| match c {
            b'A' => b'T',
            b'C' => b'G',
            b'G' => b'C',
            b'T' => b'A',
            b'a' => b't',
            b'c' => b'g',
            b'g' => b'c',
            b't' => b'a',
            x => x,
        })
        .collect()
}

pub mod striped;

/// Smith-Waterman score only, linear memory. Returns (score, q_end, t_end),
/// ends exclusive. Ties keep the first cell in row-major order. Striped (SIMD) when the scores fit in i16.
pub fn sw_end(q: &[u8], t: &[u8], sc: &Sc) -> (i32, usize, usize) {
    if striped::fits(q, t, sc) {
        striped::sw_end(q, t, sc)
    } else {
        sw_end_scalar(q, t, sc)
    }
}

/// The best Smith-Waterman score (`sw_end(..).0`, without locating the cell: one striped pass).
pub fn sw_score(q: &[u8], t: &[u8], sc: &Sc) -> i32 {
    if striped::fits(q, t, sc) {
        striped::sw_score(q, t, sc)
    } else {
        sw_end_scalar(q, t, sc).0
    }
}

/// `sw_end` cell by cell (the reference of the striped kernel; long scores).
pub fn sw_end_scalar(q: &[u8], t: &[u8], sc: &Sc) -> (i32, usize, usize) {
    let n = t.len();
    let mut h = vec![0i32; n + 1];
    let mut f = vec![NEG; n + 1];
    let (go, ge) = (sc.go, sc.ge);
    let mut best = (0, 0, 0);
    for i in 1..=q.len() {
        let qi = q[i - 1];
        let mut diag = 0i32;
        let mut e = NEG;
        let mut hleft = 0i32;
        for j in 1..=n {
            e = (e - ge).max(hleft - go - ge);
            let hup = h[j];
            let fj = (f[j] - ge).max(hup - go - ge);
            f[j] = fj;
            let hv = (diag + sc.s(qi, t[j - 1])).max(e).max(fj).max(0);
            diag = hup;
            h[j] = hv;
            hleft = hv;
            if hv > best.0 {
                best = (hv, i, j);
            }
        }
    }
    best
}

/// `sw_end_scalar` with a substitution matrix: residues are codes < 32, `m[a][b]` the score of a against b (proteins).
pub fn sw_end_mat(q: &[u8], t: &[u8], m: &[[i32; 32]; 32], go: i32, ge: i32) -> (i32, usize, usize) {
    let n = t.len();
    let mut h = vec![0i32; n + 1];
    let mut f = vec![NEG; n + 1];
    let mut best = (0, 0, 0);
    for i in 1..=q.len() {
        let row = &m[q[i - 1] as usize & 31];
        let mut diag = 0i32;
        let mut e = NEG;
        let mut hleft = 0i32;
        for j in 1..=n {
            e = (e - ge).max(hleft - go - ge);
            let hup = h[j];
            let fj = (f[j] - ge).max(hup - go - ge);
            f[j] = fj;
            let hv = (diag + row[t[j - 1] as usize & 31]).max(e).max(fj).max(0);
            diag = hup;
            h[j] = hv;
            hleft = hv;
            if hv > best.0 {
                best = (hv, i, j);
            }
        }
    }
    best
}

/// Global alignment in a diagonal band (band covers |n-m| plus `w` each side).
/// Returns (score, run-length ops).
pub fn nw(q: &[u8], t: &[u8], sc: &Sc, w: usize) -> (i32, Vec<(u8, u32)>) {
    let m = q.len() as i64;
    let n = t.len() as i64;
    let w = w as i64;
    let dmin = 0.min(n - m) - w;
    let dmax = 0.max(n - m) + w;
    let width = (dmax - dmin + 1) as usize;
    let (go, ge) = (sc.go, sc.ge);
    let mut tb = vec![0u8; (m as usize + 1) * width];
    let idx = |i: i64, j: i64| -> usize { i as usize * width + (j - i - dmin) as usize };
    let mut h = vec![NEG; n as usize + 1];
    let mut f = vec![NEG; n as usize + 1];
    // row 0
    h[0] = 0;
    for j in 1..=n.min(dmax) {
        h[j as usize] = -(go + ge * j as i32);
        tb[idx(0, j)] = 1 | if j > 1 { 4 } else { 0 };
    }
    for i in 1..=m {
        let jlo = 0.max(i + dmin);
        let jhi = n.min(i + dmax);
        let qi = q[i as usize - 1];
        let mut diag = if jlo > 0 { h[jlo as usize - 1] } else { NEG };
        let mut e = NEG;
        let mut hleft = NEG;
        for j in jlo..=jhi {
            let ju = j as usize;
            let k = idx(i, j);
            if j == 0 {
                let v = -(go + ge * i as i32);
                diag = h[0];
                h[0] = v;
                f[0] = v;
                hleft = v;
                tb[k] = 2 | if i > 1 { 8 } else { 0 };
                continue;
            }
            let mut c = 0u8;
            let e_ext = e - ge;
            let e_open = hleft - go - ge;
            if e_ext >= e_open && e > NEG {
                e = e_ext;
                c |= 4;
            } else {
                e = e_open;
            }
            let hup = h[ju];
            let f_ext = f[ju] - ge;
            let f_open = hup - go - ge;
            let fj = if f_ext >= f_open && f[ju] > NEG {
                c |= 8;
                f_ext
            } else {
                f_open
            };
            f[ju] = fj;
            let d = if diag > NEG { diag + sc.s(qi, t[ju - 1]) } else { NEG };
            let mut hv = d;
            if e > hv {
                hv = e;
                c = (c & !3) | 1;
            }
            if fj > hv {
                hv = fj;
                c = (c & !3) | 2;
            }
            diag = hup;
            h[ju] = hv;
            hleft = hv;
            tb[k] = c;
        }
        // cells right of this row's band must read as NEG for the next row
        // (bands only move right, so they were never written: nothing to do)
    }
    let score = h[n as usize];
    // traceback
    let mut ops: Vec<u8> = Vec::with_capacity((m + n) as usize);
    let (mut i, mut j, mut st) = (m, n, 0u8);
    while i > 0 || j > 0 {
        let c = tb[idx(i, j)];
        match st {
            0 => match c & 3 {
                0 => {
                    let a = q[i as usize - 1];
                    let b = t[j as usize - 1];
                    ops.push(if a == b && a != b'N' { b'=' } else { b'X' });
                    i -= 1;
                    j -= 1;
                }
                1 => st = 1,
                _ => st = 2,
            },
            1 => {
                ops.push(b'D');
                st = if c & 4 != 0 { 1 } else { 0 };
                j -= 1;
            }
            _ => {
                ops.push(b'I');
                st = if c & 8 != 0 { 2 } else { 0 };
                i -= 1;
            }
        }
    }
    ops.reverse();
    (score, rle(&ops))
}

fn rle(ops: &[u8]) -> Vec<(u8, u32)> {
    let mut out: Vec<(u8, u32)> = Vec::new();
    for &o in ops {
        match out.last_mut() {
            Some((p, n)) if *p == o => *n += 1,
            _ => out.push((o, 1)),
        }
    }
    out
}

pub fn cigar_string(ops: &[(u8, u32)]) -> String {
    let mut s = String::new();
    for (o, n) in ops {
        s.push_str(&n.to_string());
        s.push(*o as char);
    }
    s
}

pub fn parse_cigar(c: &str) -> Vec<(u8, u32)> {
    let mut out = Vec::new();
    let mut n = 0u32;
    for b in c.bytes() {
        if b.is_ascii_digit() {
            n = n * 10 + (b - b'0') as u32;
        } else {
            out.push((b, n));
            n = 0;
        }
    }
    out
}

/// (matches, columns, score) of an op list.
pub fn ops_stats(ops: &[(u8, u32)], sc: &Sc) -> (u32, u32, i32) {
    let (mut mt, mut cols, mut s) = (0u32, 0u32, 0i32);
    for &(o, n) in ops {
        cols += n;
        match o {
            b'=' => {
                mt += n;
                s += sc.mat * n as i32
            }
            b'X' => s += sc.mis * n as i32,
            _ => s -= sc.go + sc.ge * n as i32,
        }
    }
    (mt, cols, s)
}

/// Best local alignment of q in t: the q span, the t span (half-open, relative to q and t), the score and the ops.
pub fn local(q: &[u8], t: &[u8], sc: &Sc) -> Option<((u32, u32), (u32, u32), i32, Vec<(u8, u32)>)> {
    let (s, qe, te) = sw_end(q, t, sc);
    if s <= 0 {
        return None;
    }
    // the alignment cannot span more t bases than this while staying positive
    let span = qe + (sc.mat as usize * qe) / sc.ge.max(1) as usize + 1;
    let tw0 = te.saturating_sub(span);
    let qr: Vec<u8> = q[..qe].iter().rev().copied().collect();
    let tr: Vec<u8> = t[tw0..te].iter().rev().copied().collect();
    let (_, ri, rj) = sw_end(&qr, &tr, sc);
    let qs = qe - ri;
    let ts = te - rj;
    let (_, ops) = nw(&q[qs..qe], &t[ts..te], sc, 32);
    let (_, _, s2) = ops_stats(&ops, sc);
    Some(((qs as u32, qe as u32), (ts as u32, te as u32), s2, ops))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nw_identity_and_indel() {
        let sc = Sc::default();
        let (s, ops) = nw(b"ACGTACGTAC", b"ACGTACGTAC", &sc, 4);
        assert_eq!(s, 20);
        assert_eq!(cigar_string(&ops), "10=");
        let (_, ops) = nw(b"ACGTTTTACGGA", b"ACGTACGGA", &sc, 4);
        let c = cigar_string(&ops);
        let (mt, _, _) = ops_stats(&ops, &sc);
        assert_eq!(mt, 9, "{c}");
        assert!(c.contains("3I"), "{c}");
        let (_, ops) = nw(b"", b"ACG", &sc, 2);
        assert_eq!(cigar_string(&ops), "3D");
        let (_, ops) = nw(b"ACG", b"", &sc, 2);
        assert_eq!(cigar_string(&ops), "3I");
    }

    #[test]
    fn striped_matches_scalar() {
        let mut x: u64 = 0x9E3779B97F4A7C15;
        let mut rnd = |n: usize| -> Vec<u8> {
            (0..n)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    b"ACGTN"[(x % 41 % 5) as usize]
                })
                .collect()
        };
        for sc in [Sc::default(), Sc { mat: 1, mis: -1, go: 2, ge: 1 }] {
            for (m, n) in [(1, 40), (7, 33), (50, 500), (120, 1000), (300, 3001), (64, 17)] {
                for rep in 0..6 {
                    let q = rnd(m);
                    let mut t = rnd(n);
                    if rep % 2 == 0 && n > m + 10 {
                        // a mutated copy of q inside t: real alignments with gaps
                        let at = n / 3;
                        for (i, &c) in q.iter().enumerate() {
                            if i % 11 != 5 {
                                t[at + i - i / 13] = c;
                            }
                        }
                    }
                    if striped::fits(&q, &t, &sc) {
                        assert_eq!(striped::sw_end(&q, &t, &sc), sw_end_scalar(&q, &t, &sc), "m {m} n {n} rep {rep}");
                        assert_eq!(striped::sw_score(&q, &t, &sc), sw_end_scalar(&q, &t, &sc).0);
                    }
                }
            }
        }
    }

    #[test]
    fn local_finds_embedded() {
        let sc = Sc::default();
        let q = b"GATTACAGATTACACCGGT";
        let mut t = b"TTTTTTTTTTTTTTTTTTTT".to_vec();
        t.extend_from_slice(q);
        t.extend_from_slice(b"AAAAAAAAAAAAAA");
        let (qi, ti, s, ops) = local(q, &t, &sc).unwrap();
        assert_eq!(qi, (0, q.len() as u32));
        assert_eq!(ti, (20, 20 + q.len() as u32));
        assert_eq!(s, 2 * q.len() as i32);
        assert_eq!(cigar_string(&ops), format!("{}=", q.len()));
    }
}
