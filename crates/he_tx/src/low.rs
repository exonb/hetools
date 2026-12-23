//! Low-sample reading of transcript-read piece usage: no model, no p value.
//!
//! For every contrast, whatever its group sizes (1 v 1 up), each unit gets
//!   dpsi  pooled PSI of the case group minus the control group;
//!   cons  share of the case x control sample pairs whose per-sample PSI difference has the sign of dpsi (ties count against);
//!   lfdr  empirical local FDR: the share of null units falling in the row's cell (|dpsi| bin x agreement class) over the share of
//!         real units in it (pi0 = 1, conservative), made non-increasing along |dpsi| within an agreement class.
//! The null is the same computation on label-mixed pseudo designs of the contrast's own samples (each pseudo group as close to half
//! cases as the sizes allow; at most `max_null` of them, chosen deterministically), or, when a group has one sample, on the null
//! pairs of the design (two samples of one condition). With neither, lfdr is unknown and the rows are direction-only.
//! Odd group sizes cannot be mixed evenly: each pseudo group keeps a third (3 v 3) of the real difference, so the null |dpsi| is
//! inflated and lfdr is conservative there (never optimistic; the direction is not used by the null).
//! Cost: one pass of sums per pseudo design (no fitting), negligible next to the model test.
use crate::{TxOpts, Unit};

/// |dpsi| bin edges of the lfdr cells
const EDGES: [f64; 17] = [0.0, 0.02, 0.04, 0.06, 0.08, 0.1, 0.125, 0.15, 0.175, 0.2, 0.25, 0.3, 0.35, 0.4, 0.5, 0.7, 1.01];

/// one unit read in one split: pooled PSI of both sides, dpsi, agreement, reads of both sides, smallest per-sample reads
struct Read {
    psi_a: f64,
    psi_b: f64,
    dpsi: f64,
    cons: f64,
    ra: f64,
    rb: f64,
    min: f64,
}

/// one unit of the low-sample reading of a contrast
#[derive(Clone, Debug)]
pub struct LowUnit {
    /// index into the units
    pub unit: usize,
    pub psi_a: f64,
    pub psi_b: f64,
    pub dpsi: f64,
    /// sample-pair agreement (0 when there is no pair with reads on both sides)
    pub cons: f64,
    /// empirical local FDR; None without a null (direction only)
    pub lfdr: Option<f64>,
    /// inclusion reads of both groups
    pub inc: f64,
    /// reads (inclusion + exclusion) of the case and the control group
    pub reads_a: f64,
    pub reads_b: f64,
    /// smallest reads of one sample
    pub min_reads: f64,
}
impl LowUnit {
    /// PSI of both groups together
    pub fn pooled(&self) -> f64 {
        self.inc / (self.reads_a + self.reads_b).max(1e-9)
    }
}

/// the low-sample reading of one contrast
pub struct LowRun {
    pub units: Vec<LowUnit>,
    /// how the null was made
    pub how: String,
}

/// inclusion / total reads of a unit in every sample
fn unit_reads(u: &Unit, tr: &[Vec<f64>]) -> (Vec<f64>, Vec<f64>) {
    let m = tr.first().map_or(0, |r| r.len());
    let (mut inc, mut tot) = (vec![0.0; m], vec![0.0; m]);
    for (ti, r) in tr.iter().enumerate() {
        let held = u.inc.contains(&ti);
        for j in 0..m {
            tot[j] += r[j];
            if held {
                inc[j] += r[j];
            }
        }
    }
    (inc, tot)
}

fn read(inc: &[f64], tot: &[f64], a: &[usize], b: &[usize], min_group_reads: f64) -> Option<Read> {
    let s = |g: &[usize], v: &[f64]| g.iter().map(|&j| v[j]).sum::<f64>();
    let (ra, rb) = (s(a, tot), s(b, tot));
    if ra < min_group_reads || rb < min_group_reads {
        return None;
    }
    let (psi_a, psi_b) = (s(a, inc) / ra, s(b, inc) / rb);
    let dpsi = psi_a - psi_b;
    let (mut agree, mut pairs) = (0u32, 0u32);
    for &i in a {
        for &j in b {
            if tot[i] <= 0.0 || tot[j] <= 0.0 {
                continue;
            }
            pairs += 1;
            let d = inc[i] / tot[i] - inc[j] / tot[j];
            if d != 0.0 && (d > 0.0) == (dpsi > 0.0) && dpsi != 0.0 {
                agree += 1;
            }
        }
    }
    let min = a.iter().chain(b).map(|&j| tot[j]).fold(f64::INFINITY, f64::min);
    Some(Read { psi_a, psi_b, dpsi, cons: if pairs > 0 { agree as f64 / pairs as f64 } else { f64::NAN }, ra, rb, min })
}

/// agreement class of a cell: one class when the design has fewer than 4 sample pairs
fn class(cons: f64, npairs: usize) -> usize {
    if npairs < 4 || !cons.is_finite() {
        0
    } else if cons >= 1.0 {
        2
    } else if cons >= 0.75 {
        1
    } else {
        0
    }
}

fn bin(d: f64) -> usize {
    let x = d.abs();
    EDGES.windows(2).position(|w| x >= w[0] && x < w[1]).unwrap_or(EDGES.len() - 2)
}

/// label-mixed pseudo designs of a (case, control) split: pseudo groups of the same sizes, each holding as close to half of the
/// cases as possible; deterministic, at most `max`
fn pseudo(a: &[usize], b: &[usize], max: usize) -> Vec<(Vec<usize>, Vec<usize>)> {
    let all: Vec<usize> = a.iter().chain(b).copied().collect();
    let (n, na) = (all.len(), a.len());
    if a.len() < 2 || b.len() < 2 || n > 24 {
        return vec![];
    }
    let target = na as f64 / 2.0;
    let mut cands: Vec<(f64, Vec<usize>, Vec<usize>)> = Vec::new();
    // every subset of size na as pseudo group A (n <= 24); keep the most balanced, drop mirror duplicates
    let mut idx: Vec<usize> = (0..na).collect();
    loop {
        let pa: Vec<usize> = idx.iter().map(|&k| all[k]).collect();
        let cases = pa.iter().filter(|x| a.contains(x)).count() as f64;
        let pb: Vec<usize> = all.iter().copied().filter(|x| !pa.contains(x)).collect();
        cands.push(((cases - target).abs(), pa, pb));
        // next combination
        let mut i = na;
        while i > 0 && idx[i - 1] == n - na + i - 1 {
            i -= 1;
        }
        if i == 0 {
            break;
        }
        idx[i - 1] += 1;
        for j in i..na {
            idx[j] = idx[j - 1] + 1;
        }
        if cands.len() > 200_000 {
            break;
        }
    }
    let best = cands.iter().map(|c| c.0).fold(f64::INFINITY, f64::min);
    let mut keep: Vec<(Vec<usize>, Vec<usize>)> = Vec::new();
    for (d, pa, pb) in cands {
        if d > best + 1e-9 {
            continue;
        }
        // the mirror of a split (A <-> B) gives the same |dpsi|
        if na == b.len() && keep.iter().any(|(x, _)| {
            let mut y = x.clone();
            y.sort_unstable();
            let mut z = pb.clone();
            z.sort_unstable();
            y == z
        }) {
            continue;
        }
        keep.push((pa, pb));
    }
    // deterministic thinning to at most `max`: evenly spaced
    if keep.len() > max && max > 0 {
        let step = keep.len() as f64 / max as f64;
        keep = (0..max).map(|i| keep[(i as f64 * step) as usize].clone()).collect();
    }
    keep
}

/// The low-sample reading of one contrast: `reads` = [gene][transcript][sample] of every quantified sample (`crate::gene_reads_all`),
/// `ia` / `ib` the case / control samples, `null_pairs` the design's null pairs (sample indices).
pub fn read_contrast(units: &[Unit], reads: &[Vec<Vec<f64>>], ia: &[usize], ib: &[usize], null_pairs: &[(usize, usize)], to: &TxOpts) -> LowRun {
    let npairs = ia.len() * ib.len();
    let ur: Vec<(Vec<f64>, Vec<f64>)> = units.iter().map(|u| unit_reads(u, &reads[u.gene])).collect();
    let real: Vec<Option<Read>> = ur.iter().map(|(i, t)| read(i, t, ia, ib, to.min_group_reads)).collect();
    let mut nulls: Vec<(Vec<usize>, Vec<usize>)> = pseudo(ia, ib, to.max_null);
    let how = if !nulls.is_empty() {
        format!("{} label-mixed pseudo designs", nulls.len())
    } else if ia.len() == 1 || ib.len() == 1 {
        nulls = null_pairs.iter().map(|&(x, y)| (vec![x], vec![y])).collect();
        if nulls.is_empty() { "no null: direction only".into() } else { format!("{} null pair(s)", nulls.len()) }
    } else {
        "no null: direction only".into()
    };
    // cells: [class][bin] counts of real and null units
    let nb = EDGES.len() - 1;
    let mut cr = vec![vec![0f64; nb]; 3];
    let mut cn = vec![vec![0f64; nb]; 3];
    let (mut tr, mut tn) = (0f64, 0f64);
    for r in real.iter().flatten() {
        cr[class(r.cons, npairs)][bin(r.dpsi)] += 1.0;
        tr += 1.0;
    }
    for (a, b) in &nulls {
        let np = a.len() * b.len();
        for (i, t) in &ur {
            if let Some(r) = read(i, t, a, b, to.min_group_reads) {
                // a null pair design has 1 sample pair: its class is that of a 1 v 1 contrast
                cn[class(r.cons, np.max(if npairs >= 4 { 4 } else { 1 }))][bin(r.dpsi)] += 1.0;
                tn += 1.0;
            }
        }
    }
    let lfdr: Option<Vec<Vec<f64>>> = if nulls.is_empty() || tn == 0.0 || tr == 0.0 {
        None
    } else {
        let mut l = vec![vec![1.0; nb]; 3];
        for c in 0..3 {
            let mut run = 1.0f64;
            for k in 0..nb {
                let f1 = cr[c][k] / tr;
                let f0 = cn[c][k] / tn;
                let v = if f1 > 0.0 { (f0 / f1).min(1.0) } else { 1.0 };
                run = run.min(v);
                l[c][k] = run;
            }
        }
        Some(l)
    };
    let mut out = Vec::new();
    for (k, r) in real.iter().enumerate() {
        let Some(r) = r else { continue };
        let inc = &ur[k].0;
        let s = |grp: &[usize]| grp.iter().map(|&j| inc[j]).sum::<f64>();
        out.push(LowUnit {
            unit: k, psi_a: r.psi_a, psi_b: r.psi_b, dpsi: r.dpsi, cons: if r.cons.is_finite() { r.cons } else { 0.0 },
            lfdr: lfdr.as_ref().map(|l| l[class(r.cons, npairs)][bin(r.dpsi)]), inc: s(ia) + s(ib), reads_a: r.ra, reads_b: r.rb, min_reads: r.min,
        });
    }
    LowRun { units: out, how }
}
