//! Dispersion estimation (Love et al. 2014, "Methods: dispersion"): gene-wise estimates, a mean–dispersion trend, the width of the
//! log-normal prior around the trend, and the shrunken (maximum a posteriori) estimates.

use crate::nb::{refine, Grid, Profile, GRID};
use crate::util::{par_map, trigamma, Rng};
use crate::{MIN_DISP, MIN_MU};

/// Group means of normalised counts times the normalisation factors (the fitted means of a one-factor design), floored at MIN_MU.
pub fn group_mu(y: &[f64], nf: &[f64], group: &[usize], levels: usize) -> Vec<f64> {
    let mut s = vec![0.0; levels];
    let mut k = vec![0.0; levels];
    for j in 0..y.len() {
        s[group[j]] += y[j] / nf[j];
        k[group[j]] += 1.0;
    }
    (0..y.len()).map(|j| (nf[j] * s[group[j]] / k[group[j]]).max(MIN_MU)).collect()
}

/// A row's log likelihood over the grid, less its maximum: all a second search on the same means (another prior) needs of the first.
pub type Shape = [f32; GRID];

/// Dispersion maximising the Cox–Reid adjusted likelihood within the grid's range, and the likelihood's shape over the grid. `cp`: the
/// counts' part of the row (`Grid::counts_part`).
pub fn estimate(g: &Grid, cp: &[f64; GRID], y: &[f64], mu: &[f64], x: &[f64], p: usize) -> (f64, Shape) {
    let mut l = Profile::new(y, mu, x, p);
    let v: [f64; GRID] = std::array::from_fn(|k| cp[k] + l.rest(&g.pts[k]));
    let best = g.best(v.iter().copied());
    let a = refine(|a| l.at(a), best, g.step, g.lo, g.hi);
    (a.clamp(g.lo, g.hi).exp(), v.map(|v| (v - best.1) as f32))
}

/// `estimate` under a normal prior (mean, variance) on the log dispersion, from the shape of the row's likelihood.
pub fn shrink(g: &Grid, shape: &Shape, y: &[f64], mu: &[f64], x: &[f64], p: usize, prior: (f64, f64)) -> f64 {
    let pr = |a: f64| -(a - prior.0).powi(2) / (2.0 * prior.1);
    let mut l = Profile::new(y, mu, x, p);
    let mut f = |a: f64| l.at(a) + pr(a);
    let x0 = g.best(g.pts.iter().zip(shape).map(|(t, &s)| s as f64 + pr(t.a))).0;
    let f0 = f(x0);
    refine(f, (x0, f0), g.step, g.lo, g.hi).clamp(g.lo, g.hi).exp()
}

#[derive(Clone, Copy, Debug)]
pub enum Trend {
    /// alpha(mean) = a0 + a1 / mean
    Parametric(f64, f64),
    /// one value for every gene
    Mean(f64),
}

impl Trend {
    pub fn at(&self, mean: f64) -> f64 {
        match *self {
            Trend::Parametric(a0, a1) => a0 + a1 / mean,
            Trend::Mean(v) => v,
        }
    }
    pub fn describe(&self) -> String {
        match *self {
            Trend::Parametric(a0, a1) => format!("parametric (asymptotic dispersion {:.4}, extra-Poisson {:.4})", a0, a1),
            Trend::Mean(v) => format!("mean ({:.4})", v),
        }
    }
}

/// Gamma-family GLM with identity link of y on (1, x): Fisher scoring = weighted least squares with weights 1 / fitted².
fn gamma_identity(x: &[f64], y: &[f64], start: (f64, f64)) -> Option<(f64, f64)> {
    let (mut a0, mut a1) = start;
    for _ in 0..100 {
        let (mut s, mut sx, mut sxx, mut sy, mut sxy) = (0.0, 0.0, 0.0, 0.0, 0.0);
        for (&xi, &yi) in x.iter().zip(y) {
            let f = a0 + a1 * xi;
            if !(f > 0.0) {
                return None;
            }
            let w = 1.0 / (f * f);
            s += w;
            sx += w * xi;
            sxx += w * xi * xi;
            sy += w * yi;
            sxy += w * xi * yi;
        }
        let det = s * sxx - sx * sx;
        if !(det.abs() > 0.0) {
            return None;
        }
        let n0 = (sxx * sy - sx * sxy) / det;
        let n1 = (s * sxy - sx * sy) / det;
        let done = (n0 - a0).abs() <= 1e-10 * a0.abs().max(1e-12) && (n1 - a1).abs() <= 1e-10 * a1.abs().max(1e-12);
        a0 = n0;
        a1 = n1;
        if done {
            break;
        }
    }
    (a0.is_finite() && a1.is_finite()).then_some((a0, a1))
}

/// Fit the trend on the genes with a usable estimate. The parametric curve is refitted after dropping genes far from it (ratio
/// outside [1e-4, 15]) until the coefficients settle; if that fails, a trimmed mean of the estimates is used.
pub fn fit_trend(mean: &[f64], est: &[f64], usable: &[bool]) -> (Trend, Option<String>) {
    let idx: Vec<usize> = (0..mean.len()).filter(|&i| usable[i] && mean[i] > 0.0).collect();
    let fallback = |why: &str| {
        let mut v: Vec<f64> = idx.iter().map(|&i| est[i]).collect();
        v.sort_by(|a, b| a.total_cmp(b));
        let cut = (v.len() as f64 * 0.001).floor() as usize;
        let kept = &v[cut..v.len() - cut];
        let mv = if kept.is_empty() { 0.1 } else { kept.iter().sum::<f64>() / kept.len() as f64 };
        (Trend::Mean(mv), Some(format!("dispersion trend: the parametric fit {why}; using the mean of the gene-wise estimates")))
    };
    if idx.len() < 10 {
        return fallback("has fewer than 10 genes");
    }
    let mut coef = (0.1, 1.0);
    for _ in 0..10 {
        let keep: Vec<usize> = idx
            .iter()
            .copied()
            .filter(|&i| {
                let r = est[i] / (coef.0 + coef.1 / mean[i]);
                (1e-4..=15.0).contains(&r)
            })
            .collect();
        let xs: Vec<f64> = keep.iter().map(|&i| 1.0 / mean[i]).collect();
        let ys: Vec<f64> = keep.iter().map(|&i| est[i]).collect();
        let Some(new) = gamma_identity(&xs, &ys, coef) else { return fallback("did not converge") };
        if new.0 <= 0.0 || new.1 <= 0.0 {
            return fallback("gave a non-positive coefficient");
        }
        let change = (new.0 / coef.0).ln().abs() + (new.1 / coef.1).ln().abs();
        coef = new;
        if change < 1e-6 {
            return (Trend::Parametric(coef.0, coef.1), None);
        }
    }
    fallback("did not settle in 10 rounds")
}

/// Expected sampling variance of log gene-wise estimates when the residual degrees of freedom are few (≤ 3), where the
/// trigamma approximation is poor: simulate counts from the fitted group means and the trend, re-estimate, and measure the
/// spread (squared MAD) of log(estimate / truth). `genes` = (normalised group means, true dispersion, normalisation factors). Seeded, so the result does not depend on threads.
pub fn simulated_log_var(
    genes: &[(Vec<f64>, f64, Vec<f64>)],
    group: &[usize],
    levels: usize,
    x: &[f64],
    p: usize,
    grid: &Grid,
    threads: usize,
) -> f64 {
    let res: Vec<f64> = par_map(threads, genes.len(), |k| {
        let (q, alpha, f) = (&genes[k].0, genes[k].1, &genes[k].2);
        let mut rng = Rng::new(0x6e62_676c_6d00 + k as u64);
        let y: Vec<f64> = (0..group.len()).map(|j| rng.nbinom(f[j] * q[group[j]], alpha)).collect();
        if y.iter().all(|&v| v == 0.0) {
            return f64::NAN;
        }
        let mu = group_mu(&y, f, group, levels);
        let e = estimate(grid, &grid.counts_part(&y), &y, &mu, x, p).0;
        if e < 100.0 * MIN_DISP {
            f64::NAN
        } else {
            (e / alpha).ln()
        }
    });
    let ok: Vec<f64> = res.into_iter().filter(|v| v.is_finite()).collect();
    crate::util::mad(&ok).powi(2)
}

/// Expected sampling variance of the log gene-wise estimate for `df` residual degrees of freedom (df > 3).
pub fn trigamma_log_var(df: usize) -> f64 {
    trigamma(df as f64 / 2.0)
}
