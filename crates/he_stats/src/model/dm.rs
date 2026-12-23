//! Dirichlet-multinomial GLM with a design matrix (clusters, LSVs, complex units):
//! z_ic = x_iᵀ B_c (c ≥ 1, column 0 is the reference), α_ic = conc_c · softmax(z_i)_c, one
//! concentration per junction with leafcutter's Gamma prior; MAP by BFGS (SPEC_MODEL §2, M-3f).
use super::spec::Dm;
use crate::opt::bfgs_free;
use he_math::function::gamma::{digamma, ln_gamma};

/// bounds and prior of the concentration, shared with the LeafCutter-like test
pub const LCONC_MIN: f64 = -9.2; // 1e-4
pub const LCONC_MAX: f64 = 11.5; // 1e5
/// Gamma(shape, rate) prior on every concentration, as in leafcutter's model [R-LC-D4]
pub const CONC_SHAPE: f64 = 1.0001;
pub const CONC_RATE: f64 = 1e-4;

pub struct DmFit {
    /// objective at the MAP (log likelihood + log prior)
    pub obj: f64,
    /// p x (K−1), row-major
    pub b: Vec<f64>,
    pub conc: Vec<f64>,
    pub k: usize,
}

/// Expected junction shares E[y_ic / n_i] = conc_c p_ic / Σ_c conc_c p_ic of every row.
pub fn shares(d: &Dm, f: &DmFit) -> Vec<Vec<f64>> {
    probs(d, &f.b, f.k)
        .into_iter()
        .map(|p| {
            let a: Vec<f64> = p.iter().zip(&f.conc).map(|(x, c)| x * c).collect();
            let t: f64 = a.iter().sum();
            a.iter().map(|v| v / t).collect()
        })
        .collect()
}

/// Softmax proportions of every row under coefficients `b`.
pub fn probs(d: &Dm, b: &[f64], k: usize) -> Vec<Vec<f64>> {
    (0..d.n)
        .map(|i| {
            let r = d.row(i);
            let mut z = vec![0.0; k];
            for c in 1..k {
                let mut s = 0.0;
                for j in 0..d.p {
                    s += r[j] * b[j * (k - 1) + c - 1];
                }
                z[c] = s.clamp(-30.0, 30.0);
            }
            let m = z.iter().cloned().fold(f64::MIN, f64::max);
            let e: Vec<f64> = z.iter().map(|v| (v - m).exp()).collect();
            let t: f64 = e.iter().sum();
            e.iter().map(|v| v / t).collect()
        })
        .collect()
}

/// Fit; `y` = rows (samples) of K counts. Rows with no reads contribute nothing.
pub fn fit(y: &[Vec<f64>], d: &Dm) -> DmFit {
    fit_with(y, d, None)
}

/// ln of the total concentration (the precision: higher = less over-dispersed) of a fit
pub fn ln_precision(f: &DmFit) -> f64 {
    f.conc.iter().sum::<f64>().ln()
}

/// Fit with an empirical-Bayes prior on the precision: ln Σ_c conc_c ~ N(`mu`, `sd`²) (`prior` = (mu, sd), from the other units of the
/// same test space, `fit_eb`), on top of the concentration's Gamma prior. None: `fit`.
pub fn fit_with(y: &[Vec<f64>], d: &Dm, prior: Option<(f64, f64)>) -> DmFit {
    let k = y[0].len();
    let nz = k - 1;
    let nb = d.p * nz;
    let npar = nb + k;
    let tot: Vec<f64> = y.iter().map(|r| r.iter().sum()).collect();
    // init: intercept = pooled smoothed log ratios, other coefficients 0
    let mut pr = vec![0.0; k];
    let mut nn = 0.0;
    for r in y {
        let t: f64 = r.iter().sum::<f64>() + k as f64;
        for c in 0..k {
            pr[c] += (r[c] + 1.0) / t;
        }
        nn += 1.0;
    }
    let mut x0 = vec![0.0; npar];
    for c in 1..k {
        x0[c - 1] = ((pr[c] / nn) / (pr[0] / nn)).ln();
    }
    for c in 0..k {
        x0[nb + c] = 10f64.ln();
    }
    let objective = |x: &[f64], with_grad: bool| -> (f64, Vec<f64>) {
        let conc: Vec<f64> = (0..k).map(|c| x[nb + c].clamp(LCONC_MIN, LCONC_MAX).exp()).collect();
        let mut f = 0.0;
        let mut g = vec![0.0; npar];
        for c in 0..k {
            f += (CONC_SHAPE - 1.0) * conc[c].ln() - CONC_RATE * conc[c];
            if with_grad {
                g[nb + c] += (CONC_SHAPE - 1.0) - CONC_RATE * conc[c];
            }
        }
        if let Some((mu, sd)) = prior {
            let big: f64 = conc.iter().sum();
            let z = (big.ln() - mu) / sd;
            f -= 0.5 * z * z;
            if with_grad {
                // d ln A / d ln conc_c = conc_c / A
                for c in 0..k {
                    g[nb + c] -= z / sd * conc[c] / big;
                }
            }
        }
        let ps = probs(d, &x[..nb], k);
        for (i, r) in y.iter().enumerate() {
            if tot[i] <= 0.0 {
                continue;
            }
            let p = &ps[i];
            let a: Vec<f64> = (0..k).map(|c| (p[c] * conc[c]).max(1e-10)).collect();
            let big_a: f64 = a.iter().sum();
            f += ln_gamma(big_a) - ln_gamma(tot[i] + big_a);
            for c in 0..k {
                f += ln_gamma(r[c] + a[c]) - ln_gamma(a[c]);
            }
            if with_grad {
                let d_common = digamma(big_a) - digamma(tot[i] + big_a);
                let ga: Vec<f64> = (0..k).map(|c| d_common + digamma(r[c] + a[c]) - digamma(a[c])).collect();
                let sa: f64 = (0..k).map(|c| ga[c] * a[c]).sum();
                for c in 0..k {
                    g[nb + c] += ga[c] * a[c];
                }
                let row = d.row(i);
                for c in 1..k {
                    let dz = ga[c] * a[c] - p[c] * sa;
                    for j in 0..d.p {
                        g[j * nz + c - 1] += row[j] * dz;
                    }
                }
            }
        }
        (f, g)
    };
    let fg = |x: &[f64]| -> (f64, Vec<f64>) {
        let (f, g) = objective(x, true);
        (-f, g.into_iter().map(|v| -v).collect())
    };
    let (x, _) = bfgs_free(fg, &x0, 500);
    let (obj, _) = objective(&x, false);
    let conc = (0..k).map(|c| x[nb + c].clamp(LCONC_MIN, LCONC_MAX).exp()).collect();
    DmFit { obj, b: x[..nb].to_vec(), conc, k }
}
