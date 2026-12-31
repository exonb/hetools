//! Batched Smith-Waterman: the score and end cell of every (query, target) pair, as he_align::sw_end / sw_end_mat (same
//! integers, same tie rule: the first cell in row-major order among the best).

use he_align::Sc;

#[derive(Clone, Copy)]
pub enum Scoring<'a> {
    /// match / mismatch on bytes, N never matches (he_align::Sc)
    Dna(Sc),
    /// residue codes < 32, `m[a][b]`; gap open `go`, extend `ge` as in Sc
    Mat { m: &'a [[i32; 32]; 32], go: i32, ge: i32 },
}

/// One pair. Query rows four at a time: the column state (H, F) of the row above passes through registers, scratch is read
/// and written once per four rows. p: match, mismatch, gap open, gap extend, mode (0 bytes, 1 matrix), ends wanted.
#[he_gpu::kernel(
    cost = q.len() * t.len(),
    order = ((t.len() as u64 >> 5) << 24) | q.len() as u64,
    max = 1u64 << 23,
    min = 1u64 << 20,
    cpu = sw_cpu
)]
fn sw(q: Rag<u8>, t: Rag<u8>, p: [i32; 8], mat: Tab<i32>, h: Scr<[i32; 2], t>, out: Out<[i32; 4]>) {
    let neg: i32 = -536870912;
    let sm = p[0];
    let sx = p[1];
    let ge = p[3];
    let goe = p[2] + p[3];
    let mode = p[4];
    let ql = q.len();
    let tl = t.len();
    for j in 0..tl {
        h[j] = [0, neg];
    }
    let mut best: i32 = 0;
    let mut bi: u32 = 0;
    let mut bj: u32 = 0;
    let mut i0: u32 = 0;
    while i0 < ql {
        let qw = q.word(i0 >> 2);
        let rr = (ql - i0).min(4);
        let mut e = [neg; 4];
        let mut hl = [0; 4];
        let mut dg = [0; 4];
        let mut qb = [0u32; 4];
        for r in 0..4u32 {
            qb[r] = (qw >> (r * 8)) & 255;
        }
        let mut tw: u32 = 0;
        for j in 0..tl {
            if (j & 3) == 0 {
                tw = t.word(j >> 2);
            }
            let tb = (tw >> ((j & 3) * 8)) & 255;
            let c = h[j];
            let mut hup = c[0];
            let mut fup = c[1];
            for r in 0..4u32 {
                if r < rr {
                    let s = if mode == 0 {
                        if qb[r] == tb && tb != 78 { sm } else { sx }
                    } else {
                        mat[(qb[r] & 31) * 32 + (tb & 31)]
                    };
                    e[r] = (e[r] - ge).max(hl[r] - goe);
                    let f = (fup - ge).max(hup - goe);
                    let v = (dg[r] + s).max(e[r]).max(f.max(0));
                    dg[r] = hup;
                    hl[r] = v;
                    hup = v;
                    fup = f;
                    let ci = i0 + r + 1;
                    if v > best || (v == best && v > 0 && (ci < bi || (ci == bi && j + 1 < bj))) {
                        best = v;
                        bi = ci;
                        bj = j + 1;
                    }
                }
            }
            h[j] = [hup, fup];
        }
        i0 += 4;
    }
    out = [best, bi as i32, bj as i32, 0];
}

/// the pool's version: he_align's striped kernel for bytes (score only when no ends are wanted), the scalar one for matrices
fn sw_cpu(q: &[u8], t: &[u8], p: [i32; 8], mat: &[i32]) -> ([i32; 4],) {
    let (v, i, j) = if p[4] == 0 {
        let sc = Sc { mat: p[0], mis: p[1], go: p[2], ge: p[3] };
        if p[5] != 0 {
            he_align::sw_end(q, t, &sc)
        } else {
            (he_align::sw_score(q, t, &sc), 0, 0)
        }
    } else {
        let m: &[[i32; 32]; 32] = mat.as_chunks::<32>().0.try_into().unwrap();
        he_align::sw_end_mat(q, t, m, p[2], p[3])
    };
    ([v, i as i32, j as i32, 0],)
}

/// (score, query end, target end) of each job, ends exclusive (0 when the score is 0). `ends` = false: the caller needs the
/// scores only (the pool may then leave the ends 0).
pub fn sw_batch(jobs: &[(&[u8], &[u8])], s: &Scoring, ends: bool) -> Vec<(i32, u32, u32)> {
    let q: Vec<&[u8]> = jobs.iter().map(|j| j.0).collect();
    let t: Vec<&[u8]> = jobs.iter().map(|j| j.1).collect();
    let (p, mat): ([i32; 8], &[i32]) = match s {
        Scoring::Dna(sc) => ([sc.mat, sc.mis, sc.go, sc.ge, 0, ends as i32, 0, 0], &[0]),
        Scoring::Mat { m, go, ge } => ([0, 0, *go, *ge, 1, 1, 0, 0], m.as_flattened()),
    };
    sw(&q, &t, p, mat).into_iter().map(|r| (r[0], r[1] as u32, r[2] as u32)).collect()
}
