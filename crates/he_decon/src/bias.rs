//! Protocol bias between the reference and the bulk as a smooth function of the gene's intron length.
//!
//! Single-nucleus references count intron reads (nuclear pre-mRNA: STARsolo GeneFull), exonic bulk RNA-seq and probe-based
//! spatial data do not: the longer a gene's introns, the more the reference over-states it (measured on Visium v snRNA:
//! about 0 below 10 kb of introns, -1.6 log2 at 30–100 kb, -4 at > 300 kb). A type whose profile leans on long genes
//! (fibroblasts, cardiomyocytes) is then under-estimated, a small type down to zero.
//!
//! Model: φ̃_tg ∝ φ_tg · exp(s(x_g)), x_g = log10(intron length + 1 kb), s a piecewise-linear curve on knots 3.0 .. 6.5
//! (s = 0 at the first knot: a constant cancels in each type's normalisation), shared by every type. It is fitted jointly
//! with the fractions of all samples: EM for θ per sample on the corrected profile, then Newton steps on the curve for the
//! complete-data log-likelihood Σ_g A_g s_g − Σ_t T_t log N_t (A_g = reads of gene g, T_t = reads given to type t,
//! N_t = Σ_g φ_tg e^{s_g}; concave in the curve), with a small second-difference penalty; until the curve settles. Since
//! s depends on the gene only through its annotation, a handful of parameters is identified by thousands of genes in every
//! type, even with few samples. Genes without a length get no correction.
use crate::prism::{profile, theta, PrismOpts};
use crate::Prepared;
use he_stats::model::linalg::{chol_solve, cholesky};

pub const KNOTS: [f64; 8] = [3.0, 3.5, 4.0, 4.5, 5.0, 5.5, 6.0, 6.5];

/// The fitted curve: values at the knots (log scale, the first 0) and the multiplicative factor of every prepared gene.
#[derive(Clone, Debug)]
pub struct Bias {
    pub beta: Vec<f64>,
    pub factor: Vec<f64>,
    pub log: String,
}

/// The two knots around x and their weights (hat functions).
fn hat(x: f64) -> (usize, f64, usize, f64) {
    let k = KNOTS.len();
    let x = x.clamp(KNOTS[0], KNOTS[k - 1]);
    let mut i = 0;
    while i + 2 < k && x > KNOTS[i + 1] {
        i += 1;
    }
    let t = (x - KNOTS[i]) / (KNOTS[i + 1] - KNOTS[i]);
    (i, 1.0 - t, i + 1, t)
}

/// Fit the curve; None when fewer than half of the genes have an intron length.
pub fn fit(p: &Prepared) -> Option<Bias> {
    let ng = p.gene_id.len();
    let known = p.intron.iter().filter(|x| x.is_finite()).count();
    if known * 2 < ng {
        return None;
    }
    let kn = KNOTS.len();
    let basis: Vec<Option<(usize, f64, usize, f64)>> = p.intron.iter().map(|&l| l.is_finite().then(|| hat((l + 1000.0).log10()))).collect();
    let k = p.types.len();
    let phi0 = profile(p, 1e-8);
    let nzs: Vec<Vec<(usize, f64)>> = p.bulk_counts.iter().map(|c| c.iter().enumerate().filter(|(_, &x)| x > 0.0).map(|(g, &x)| (g, x)).collect()).collect();
    let n_i: Vec<f64> = nzs.iter().map(|nz| nz.iter().map(|x| x.1).sum()).collect();
    let a: Vec<f64> = (0..ng).map(|g| p.bulk_counts.iter().map(|c| c[g]).sum()).collect();
    let atot: f64 = a.iter().sum();
    let lambda = 1e-3 * atot;
    let po = PrismOpts::default();
    let mut beta = vec![0.0; kn];
    let mut th: Vec<Vec<f64>> = vec![vec![1.0 / k as f64; k]; nzs.len()];
    let s_of = |b: &[f64]| -> Vec<f64> { basis.iter().map(|x| x.map(|(i, wi, j, wj)| b[i] * wi + b[j] * wj).unwrap_or(0.0)).collect() };
    let corrected = |s: &[f64]| -> (Vec<f64>, Vec<f64>) {
        let norm: Vec<f64> = (0..k).map(|t| (0..ng).map(|g| phi0[g * k + t] * s[g].exp()).sum()).collect();
        let mut phi = vec![0.0; ng * k];
        for g in 0..ng {
            let e = s[g].exp();
            for t in 0..k {
                phi[g * k + t] = phi0[g * k + t] * e / norm[t];
            }
        }
        (phi, norm)
    };
    let pen = |b: &[f64]| -> f64 { (1..kn - 1).map(|i| (b[i + 1] - 2.0 * b[i] + b[i - 1]).powi(2)).sum::<f64>() * lambda };
    for _outer in 0..60 {
        let s = s_of(&beta);
        let (phi, _) = corrected(&s);
        th = he_par::map_range(nzs.len(), |i| theta(&nzs[i], &phi, k, &th[i], &po));
        let tt: Vec<f64> = (0..k).map(|t| th.iter().zip(&n_i).map(|(v, n)| v[t] * n).sum()).collect();
        let q = |b: &[f64]| -> f64 {
            let s = s_of(b);
            let lin: f64 = a.iter().zip(&s).map(|(x, y)| x * y).sum();
            let logn: f64 = (0..k).map(|t| tt[t] * (0..ng).map(|g| phi0[g * k + t] * s[g].exp()).sum::<f64>().ln()).sum();
            lin - logn - pen(b)
        };
        let before = beta.clone();
        for _newton in 0..20 {
            let s = s_of(&beta);
            let (_, norm) = corrected(&s);
            // gradient and Hessian over the free knots 1..kn
            let mut grad = vec![0.0; kn];
            let mut hess = vec![0.0; kn * kn];
            for g in 0..ng {
                if let Some((i, wi, j, wj)) = basis[g] {
                    grad[i] += a[g] * wi;
                    grad[j] += a[g] * wj;
                }
            }
            for t in 0..k {
                let mut m = vec![0.0; kn];
                let mut sq = vec![0.0; kn * kn];
                for g in 0..ng {
                    let Some((i, wi, j, wj)) = basis[g] else { continue };
                    let w = phi0[g * k + t] * s[g].exp() / norm[t];
                    m[i] += w * wi;
                    m[j] += w * wj;
                    sq[i * kn + i] += w * wi * wi;
                    sq[j * kn + j] += w * wj * wj;
                    sq[i * kn + j] += w * wi * wj;
                    sq[j * kn + i] += w * wi * wj;
                }
                for u in 0..kn {
                    grad[u] -= tt[t] * m[u];
                    for v in 0..kn {
                        hess[u * kn + v] -= tt[t] * (sq[u * kn + v] - m[u] * m[v]);
                    }
                }
            }
            // second-difference penalty
            for i in 1..kn - 1 {
                let d = beta[i + 1] - 2.0 * beta[i] + beta[i - 1];
                let c = [(i - 1, 1.0), (i, -2.0), (i + 1, 1.0)];
                for &(u, cu) in &c {
                    grad[u] -= 2.0 * lambda * d * cu;
                    for &(v, cv) in &c {
                        hess[u * kn + v] -= 2.0 * lambda * cu * cv;
                    }
                }
            }
            // Newton on the free knots (the first is fixed at 0): solve (-H) d = g
            let f = kn - 1;
            let mut neg: Vec<f64> = (0..f * f).map(|x| -hess[(x / f + 1) * kn + x % f + 1]).collect();
            for d in 0..f {
                neg[d * f + d] += 1e-9 * atot;
            }
            let Some(l) = cholesky(&neg, f) else { break };
            let step = chol_solve(&l, f, &grad[1..]);
            let q0 = q(&beta);
            let mut h = 1.0;
            let mut moved = false;
            for _ in 0..30 {
                let mut nb = beta.clone();
                for d in 0..f {
                    nb[d + 1] += h * step[d];
                }
                if q(&nb) >= q0 {
                    beta = nb;
                    moved = true;
                    break;
                }
                h *= 0.5;
            }
            if !moved || step.iter().map(|x| (h * x).abs()).fold(0.0, f64::max) < 1e-6 {
                break;
            }
        }
        let change = beta.iter().zip(&before).map(|(x, y)| (x - y).abs()).fold(0.0, f64::max);
        if change < 1e-4 {
            break;
        }
    }
    let s = s_of(&beta);
    let curve: Vec<String> = KNOTS.iter().zip(&beta).map(|(x, b)| format!("10^{x}: {:+.2}", b / std::f64::consts::LN_2)).collect();
    Some(Bias {
        log: format!("intron-length bias of the reference v the bulk (log2, per log10 bp of intron + 1 kb; {known} of {ng} genes with a length): {}", curve.join(", ")),
        beta,
        factor: s.iter().map(|x| x.exp()).collect(),
    })
}

/// Correct the reference of `p` by the gene factors (each type renormalised: its profile, donor profiles and variances).
pub fn apply(p: &mut Prepared, f: &[f64]) {
    let k = p.types.len();
    for t in 0..k {
        let tot: f64 = p.refp[t].iter().sum();
        let new: f64 = p.refp[t].iter().zip(f).map(|(x, y)| x * y).sum();
        let n = if new > 0.0 { new / tot } else { 1.0 };
        for (x, y) in p.refp[t].iter_mut().zip(f) {
            *x *= y / n;
        }
        for (x, y) in p.ref_counts[t].iter_mut().zip(f) {
            *x *= y / n;
        }
        for s in p.ref_samples[t].iter_mut() {
            for (x, y) in s.iter_mut().zip(f) {
                *x *= y / n;
            }
        }
        if let Some(sm) = p.ref_summary.as_mut() {
            for (x, y) in sm.var[t].iter_mut().zip(f) {
                *x *= (y / n) * (y / n);
            }
        }
    }
}
