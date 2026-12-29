//! Binomial / beta-binomial GLMs of one event and the empirical-Bayes dispersion moderation
//! (devdoc/SPEC_MODEL.md §2–3).
use super::linalg::{chol_inv, chol_solve_into, cholesky, cholesky_into, weighted_normal, weighted_normal_into};
use super::spec::Dm;
use crate::opt::brent_min;
use crate::stats::chisq_sf;
use he_math::distribution::{ContinuousCDF, FisherSnedecor, Normal, StudentsT};
use he_math::function::gamma::{digamma, ln_gamma};

/// Weakly informative N(0, 2.5²) prior on the non-intercept coefficients (separation guard). [M-2c]
pub const RIDGE: f64 = 0.16;

#[derive(Clone, Debug)]
pub struct Fit {
    pub beta: Vec<f64>,
    /// (Xᵀ W X)⁻¹ (unscaled covariance)
    pub cov: Vec<f64>,
    pub dev: f64,
    pub pearson: f64,
    /// residual df = observations with reads − p
    pub df: f64,
    /// beta-binomial log likelihood at `rho` (NaN for the binomial)
    pub loglik: f64,
    /// moment estimate of the beta-binomial ρ from the Pearson residuals of this fit [M-3j]
    pub rho_mom: f64,
}

#[inline]
fn plogis(x: f64) -> f64 {
    1.0 / (1.0 + (-x).exp())
}

fn xb(d: &Dm, i: usize, b: &[f64]) -> f64 {
    d.row(i).iter().zip(b).map(|(a, c)| a * c).sum()
}

fn binom_dev(y: f64, m: f64, mu: f64) -> f64 {
    let a = if y > 0.0 { y * (y / (m * mu)).ln() } else { 0.0 };
    let b = if m - y > 0.0 { (m - y) * ((m - y) / (m * (1.0 - mu))).ln() } else { 0.0 };
    2.0 * (a + b)
}

/// IRLS of logit(q_i) = x_iᵀβ + off with variance m μ(1−μ)(1 + (m−1)ρ) (ρ = 0: binomial;
/// ρ > 0: Williams' quasi-likelihood for the beta-binomial). Rows with m = 0 carry no weight.
/// Pseudocount added to both counts of a sample with reads before the fit (satuRn does +1): stabilises low-count samples and near-separation. Default 0 (off); `model_pseudocount=1` matches satuRn. [M-3k]
static PSEUDO_BITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub fn set_pseudo(v: f64) {
    PSEUDO_BITS.store(v.to_bits(), std::sync::atomic::Ordering::Relaxed);
}
pub fn pseudo() -> f64 {
    f64::from_bits(PSEUDO_BITS.load(std::sync::atomic::Ordering::Relaxed))
}

pub fn irls(y: &[f64], m: &[f64], off: f64, d: &Dm, rho: f64) -> Option<Fit> {
    irls_w(y, m, off, d, rho, None)
}

/// `irls` with prior weights `pw` of the observations (robust weights in (0, 1]): they scale each observation's IRLS weight, its
/// deviance and Pearson terms, and the residual df becomes the sum of the weights of the observations with reads minus p.
pub fn irls_w(y: &[f64], m: &[f64], off: f64, d: &Dm, rho: f64, pw: Option<&[f64]>) -> Option<Fit> {
    let pwi = |i: usize| pw.map_or(1.0, |w| w[i]);
    let n = d.n;
    let p = d.p;
    let used = m.iter().filter(|&&v| v > 0.0).count();
    if used <= p {
        return None;
    }
    let mut eta: Vec<f64> = (0..n).map(|i| (((y[i] + 0.5) / (m[i] + 1.0)) / (1.0 - (y[i] + 0.5) / (m[i] + 1.0))).ln()).collect();
    let mut beta = vec![0.0; p];
    let mut dev_old = f64::INFINITY;
    // the buffers of the iterations, made once (a fit is a handful of rows and columns: the allocations cost as much as the steps)
    let (mut w, mut z) = (vec![0.0; n], vec![0.0; n]);
    let (mut a, mut b, mut l, mut ys) = (vec![0.0; p * p], vec![0.0; p], vec![0.0; p * p], vec![0.0; p]);
    for _ in 0..50 {
        w.fill(0.0);
        z.fill(0.0);
        for i in 0..n {
            if m[i] <= 0.0 {
                continue;
            }
            let mu = plogis(eta[i]).clamp(1e-10, 1.0 - 1e-10);
            let v = mu * (1.0 - mu);
            w[i] = m[i] * v / (1.0 + (m[i] - 1.0) * rho) * pwi(i);
            z[i] = eta[i] - off + (y[i] / m[i] - mu) / v;
        }
        weighted_normal_into(&d.x, n, p, &w, &z, RIDGE, &mut a, &mut b);
        if !cholesky_into(&a, p, &mut l) {
            return None;
        }
        chol_solve_into(&l, p, &b, &mut ys, &mut beta);
        let mut dev = 0.0;
        for i in 0..n {
            eta[i] = xb(d, i, &beta) + off;
            if m[i] > 0.0 {
                // quasi-deviance of the Williams variance: binomial deviance / c_i [M-3j]
                dev += binom_dev(y[i], m[i], plogis(eta[i]).clamp(1e-10, 1.0 - 1e-10)) / (1.0 + (m[i] - 1.0) * rho) * pwi(i);
            }
        }
        let conv = (dev - dev_old).abs() / (dev.abs() + 0.1) < 1e-10;
        dev_old = dev;
        if conv {
            break;
        }
    }
    // final weights for the covariance and the Pearson statistic
    w.fill(0.0);
    let (mut pearson, mut r2, mut mm) = (0.0, 0.0, 0.0);
    for i in 0..n {
        if m[i] <= 0.0 {
            continue;
        }
        let mu = plogis(eta[i]).clamp(1e-10, 1.0 - 1e-10);
        let c = 1.0 + (m[i] - 1.0) * rho;
        w[i] = m[i] * mu * (1.0 - mu) / c * pwi(i);
        let r = (y[i] - m[i] * mu).powi(2) / (m[i] * mu * (1.0 - mu));
        pearson += r / c * pwi(i);
        r2 += r;
        mm += m[i] - 1.0;
    }
    let df = match pw {
        None => (used - p) as f64,
        Some(_) => (0..n).filter(|&i| m[i] > 0.0).map(pwi).sum::<f64>() - p as f64,
    };
    // E[sum r] = df (1 + rho sum(m - 1) / used): the fitted parameters take their share of the spread too, so the denominator carries df / used
    // (without it rho is low by df / used: 2/3 for three samples and one mean) [M-3j]
    let rho_mom = if mm > 0.0 && df > 0.0 { ((r2 - df) / (mm * df / used as f64)).clamp(0.0, 0.99) } else { 0.0 };
    let (a, _) = weighted_normal(&d.x, n, p, &w, &vec![0.0; n], RIDGE);
    let cov = match cholesky(&a, p) {
        Some(lc) => chol_inv(&lc, p),
        None => chol_inv(&l, p),
    };
    let loglik = if rho > 0.0 { bb_loglik(y, m, &eta, rho) } else { f64::NAN };
    Some(Fit { beta, cov, dev: dev_old, pearson, df, loglik, rho_mom })
}

/// Pearson residuals of a fit under the Williams variance at `rho`: (y - m μ) / sqrt(m μ (1 - μ) (1 + (m - 1) ρ)); NaN where m = 0.
pub fn pearson_resid(y: &[f64], m: &[f64], off: f64, d: &Dm, rho: f64, beta: &[f64]) -> Vec<f64> {
    (0..d.n)
        .map(|i| {
            if m[i] <= 0.0 {
                return f64::NAN;
            }
            let mu = plogis(xb(d, i, beta) + off).clamp(1e-10, 1.0 - 1e-10);
            (y[i] - m[i] * mu) / (m[i] * mu * (1.0 - mu) * (1.0 + (m[i] - 1.0) * rho)).sqrt()
        })
        .collect()
}

/// Σ log BetaBin(y | m, μ, ρ) without the binomial coefficient.
pub fn bb_loglik(y: &[f64], m: &[f64], eta: &[f64], rho: f64) -> f64 {
    let s = (1.0 - rho) / rho;
    let mut ll = 0.0;
    for i in 0..y.len() {
        if m[i] <= 0.0 {
            continue;
        }
        let mu = plogis(eta[i]).clamp(1e-10, 1.0 - 1e-10);
        let (a, b) = (mu * s, (1.0 - mu) * s);
        if m[i] <= 300.0 {
            let (yi, ni) = (y[i] as i64, m[i] as i64);
            for k in 0..yi {
                ll += (a + k as f64).ln();
            }
            for k in 0..(ni - yi) {
                ll += (b + k as f64).ln();
            }
            for k in 0..ni {
                ll -= (s + k as f64).ln();
            }
        } else {
            ll += ln_gamma(y[i] + a) - ln_gamma(a) + ln_gamma(m[i] - y[i] + b) - ln_gamma(b) - ln_gamma(m[i] + s) + ln_gamma(s);
        }
    }
    ll
}

/// Beta-binomial fit at fixed ρ (β by IRLS, then the exact log likelihood).
pub fn bb_fit(y: &[f64], m: &[f64], off: f64, d: &Dm, rho: f64) -> Option<Fit> {
    let mut f = irls(y, m, off, d, rho)?;
    let eta: Vec<f64> = (0..d.n).map(|i| xb(d, i, &f.beta) + off).collect();
    f.loglik = bb_loglik(y, m, &eta, rho);
    Some(f)
}

pub const LRHO_MIN: f64 = -12.0;
pub const LRHO_MAX: f64 = 0.0;

/// Profile maximum of ρ on the logit scale, optionally with a normal prior (mean, var). [M-3i]
pub fn bb_rho(y: &[f64], m: &[f64], off: f64, d: &Dm, prior: Option<(f64, f64)>) -> f64 {
    let (lr, _) = brent_min(
        |t| {
            let rho = plogis(t);
            let ll = bb_fit(y, m, off, d, rho).map(|f| f.loglik).unwrap_or(f64::NEG_INFINITY);
            let lp = prior.map(|(mu, v)| -(t - mu).powi(2) / (2.0 * v)).unwrap_or(0.0);
            -(ll + lp)
        },
        LRHO_MIN,
        LRHO_MAX,
        1e-4,
    );
    lr
}

/// Fitted PSI (logit⁻¹ of the linear predictor without the length offset) of every row.
pub fn fitted_psi(d: &Dm, beta: &[f64]) -> Vec<f64> {
    (0..d.n).map(|i| plogis(xb(d, i, beta))).collect()
}

// ---------------------------------------------------------------------------------------------
// empirical Bayes moderation (limma `squeezeVar` / `fitFDist`) [M-3b]

pub fn trigamma(mut x: f64) -> f64 {
    let mut r = 0.0;
    while x < 6.0 {
        r += 1.0 / (x * x);
        x += 1.0;
    }
    let x2 = 1.0 / (x * x);
    r + 1.0 / x + x2 / 2.0 + (1.0 / 6.0 - x2 * (1.0 / 30.0 - x2 * (1.0 / 42.0 - x2 / 30.0))) * x2 / x
}

fn tetragamma(mut x: f64) -> f64 {
    let mut r = 0.0;
    while x < 6.0 {
        r -= 2.0 / (x * x * x);
        x += 1.0;
    }
    let x2 = 1.0 / (x * x);
    r - x2 - x2 / x - x2 * x2 / 2.0 + x2 * x2 * x2 * (1.0 / 6.0 - x2 / 6.0 + 0.3 * x2 * x2)
}

/// limma `trigammaInverse`.
pub fn trigamma_inv(x: f64) -> f64 {
    if x > 1e7 {
        return 1.0 / x.sqrt();
    }
    if x < 1e-6 {
        return 1.0 / x;
    }
    let mut y = 0.5 + 1.0 / x;
    for _ in 0..50 {
        let tri = trigamma(y);
        let dif = tri * (1.0 - tri / x) / tetragamma(y);
        y += dif;
        if -dif / y < 1e-8 {
            break;
        }
    }
    y
}

/// Prior (d0, s0²) of a scaled F distribution fitted to variances `x` with df `d` (limma
/// `fitFDist`, no covariate). d0 = ∞ when the variances are no more variable than chance.
pub fn fit_f_dist(x: &[f64], d: &[f64]) -> (f64, f64) {
    let ok: Vec<usize> = (0..x.len()).filter(|&i| x[i].is_finite() && d[i] > 0.0 && d[i].is_finite()).collect();
    if ok.len() < 2 {
        return (f64::INFINITY, ok.first().map(|&i| x[i]).unwrap_or(1.0));
    }
    let mut v: Vec<f64> = ok.iter().map(|&i| x[i].max(0.0)).collect();
    let mut sv = v.clone();
    sv.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mut med = sv[sv.len() / 2];
    if sv.len() % 2 == 0 {
        med = 0.5 * (sv[sv.len() / 2 - 1] + sv[sv.len() / 2]);
    }
    if med == 0.0 {
        med = 1.0;
    }
    for a in v.iter_mut() {
        *a = a.max(1e-5 * med);
    }
    let e: Vec<f64> = ok.iter().zip(&v).map(|(&i, &a)| a.ln() - digamma(d[i] / 2.0) + (d[i] / 2.0).ln()).collect();
    let n = e.len() as f64;
    let emean = e.iter().sum::<f64>() / n;
    let evar = e.iter().map(|a| (a - emean).powi(2)).sum::<f64>() / (n - 1.0) - ok.iter().map(|&i| trigamma(d[i] / 2.0)).sum::<f64>() / n;
    if evar > 0.0 {
        let d0 = 2.0 * trigamma_inv(evar);
        (d0, (emean + digamma(d0 / 2.0) - (d0 / 2.0).ln()).exp())
    } else {
        (f64::INFINITY, emean.exp())
    }
}

/// Posterior variances (limma `squeezeVar`), floored at `floor`.
pub fn squeeze(x: &[f64], d: &[f64], floor: f64) -> (Vec<f64>, f64, f64) {
    let (d0, s0) = fit_f_dist(x, d);
    let post = x
        .iter()
        .zip(d)
        .map(|(&v, &di)| {
            if !v.is_finite() {
                f64::NAN
            } else if d0.is_infinite() {
                s0.max(floor)
            } else {
                ((d0 * s0 + di * v) / (d0 + di)).max(floor)
            }
        })
        .collect();
    (post, d0, s0)
}

/// Binned-mean trend of `y` on `a` (≥ 200 points a bin, ≤ 20 bins), linear interpolation.
pub fn bin_trend(a: &[f64], y: &[f64]) -> Vec<(f64, f64)> {
    let mut idx: Vec<usize> = (0..a.len()).filter(|&i| a[i].is_finite() && y[i].is_finite()).collect();
    idx.sort_by(|&p, &q| a[p].partial_cmp(&a[q]).unwrap());
    let nb = (idx.len() / 200).clamp(1, 20);
    let mut k = Vec::new();
    for b in 0..nb {
        let s = &idx[b * idx.len() / nb..(b + 1) * idx.len() / nb];
        if !s.is_empty() {
            let n = s.len() as f64;
            k.push((s.iter().map(|&i| a[i]).sum::<f64>() / n, s.iter().map(|&i| y[i]).sum::<f64>() / n));
        }
    }
    k
}

/// Binned-median trend of `y` on `a` (same binning as `bin_trend`). [M-3j]
pub fn bin_median_trend(a: &[f64], y: &[f64]) -> Vec<(f64, f64)> {
    let mut idx: Vec<usize> = (0..a.len()).filter(|&i| a[i].is_finite() && y[i].is_finite()).collect();
    idx.sort_by(|&p, &q| a[p].partial_cmp(&a[q]).unwrap());
    let nb = (idx.len() / 200).clamp(1, 20);
    let mut k = Vec::new();
    for b in 0..nb {
        let s = &idx[b * idx.len() / nb..(b + 1) * idx.len() / nb];
        if s.is_empty() {
            continue;
        }
        let mut ys: Vec<f64> = s.iter().map(|&i| y[i]).collect();
        ys.sort_by(|p, q| p.partial_cmp(q).unwrap());
        k.push((s.iter().map(|&i| a[i]).sum::<f64>() / s.len() as f64, ys[ys.len() / 2]));
    }
    k
}

pub fn interp(k: &[(f64, f64)], v: f64) -> f64 {
    if k.is_empty() {
        return 0.0;
    }
    if v <= k[0].0 {
        return k[0].1;
    }
    for w in k.windows(2) {
        if v <= w[1].0 {
            let t = (v - w[0].0) / (w[1].0 - w[0].0).max(1e-12);
            return w[0].1 + t * (w[1].1 - w[0].1);
        }
    }
    k.last().unwrap().1
}

/// `squeeze` with a prior scale trended on the covariate `a` (log mean reads). [M-3b]
/// Returns (posterior, d0, median prior scale).
pub fn squeeze_trend(x: &[f64], d: &[f64], a: &[f64], floor: f64) -> (Vec<f64>, f64, f64) {
    let ok: Vec<usize> = (0..x.len()).filter(|&i| x[i].is_finite() && d[i] > 0.0 && d[i].is_finite()).collect();
    if ok.len() < 400 {
        return squeeze(x, d, floor);
    }
    let mut v: Vec<f64> = ok.iter().map(|&i| x[i].max(0.0)).collect();
    let mut sv = v.clone();
    sv.sort_by(|p, q| p.partial_cmp(q).unwrap());
    let med = sv[sv.len() / 2].max(1e-12);
    for t in v.iter_mut() {
        *t = t.max(1e-5 * med);
    }
    let e: Vec<f64> = ok.iter().zip(&v).map(|(&i, &t)| t.ln() - digamma(d[i] / 2.0) + (d[i] / 2.0).ln()).collect();
    let aa: Vec<f64> = ok.iter().map(|&i| a[i]).collect();
    let k = bin_trend(&aa, &e);
    let res: Vec<f64> = e.iter().zip(&aa).map(|(y, x)| y - interp(&k, *x)).collect();
    let n = res.len() as f64;
    let rm = res.iter().sum::<f64>() / n;
    let evar = res.iter().map(|r| (r - rm).powi(2)).sum::<f64>() / (n - 1.0) - ok.iter().map(|&i| trigamma(d[i] / 2.0)).sum::<f64>() / n;
    let d0 = if evar > 0.0 { 2.0 * trigamma_inv(evar) } else { f64::INFINITY };
    let corr = if d0.is_finite() { digamma(d0 / 2.0) - (d0 / 2.0).ln() } else { 0.0 };
    let s0 = |ai: f64| (interp(&k, ai) + rm + corr).exp();
    let post: Vec<f64> = (0..x.len())
        .map(|i| {
            if !x[i].is_finite() {
                return f64::NAN;
            }
            let s = s0(a[i]);
            if d0.is_infinite() { s.max(floor) } else { ((d0 * s + d[i] * x[i]) / (d0 + d[i])).max(floor) }
        })
        .collect();
    let mut ss: Vec<f64> = aa.iter().map(|&x| s0(x)).collect();
    ss.sort_by(|p, q| p.partial_cmp(q).unwrap());
    (post, d0, ss[ss.len() / 2])
}

/// `squeeze` whose prior (d0, s0²) is fitted on the units with `pool[i]` only; every unit gets its posterior from that
/// prior (PLAN_geneset GS-3).
pub fn squeeze_pool(x: &[f64], d: &[f64], floor: f64, pool: &[bool]) -> (Vec<f64>, f64, f64) {
    let ix: Vec<usize> = (0..x.len()).filter(|&i| pool[i]).collect();
    let (d0, s0) = fit_f_dist(&ix.iter().map(|&i| x[i]).collect::<Vec<_>>(), &ix.iter().map(|&i| d[i]).collect::<Vec<_>>());
    let post = x
        .iter()
        .zip(d)
        .map(|(&v, &di)| {
            if !v.is_finite() {
                f64::NAN
            } else if d0.is_infinite() {
                s0.max(floor)
            } else {
                ((d0 * s0 + di * v) / (d0 + di)).max(floor)
            }
        })
        .collect();
    (post, d0, s0)
}

/// `squeeze_trend` whose trended prior is fitted on the units with `pool[i]` only and applied to every unit (PLAN_geneset GS-3).
pub fn squeeze_trend_pool(x: &[f64], d: &[f64], a: &[f64], floor: f64, pool: &[bool]) -> (Vec<f64>, f64, f64) {
    let ok: Vec<usize> = (0..x.len()).filter(|&i| pool[i] && x[i].is_finite() && d[i] > 0.0 && d[i].is_finite()).collect();
    if ok.len() < 400 {
        return squeeze_pool(x, d, floor, pool);
    }
    let mut v: Vec<f64> = ok.iter().map(|&i| x[i].max(0.0)).collect();
    let mut sv = v.clone();
    sv.sort_by(|p, q| p.partial_cmp(q).unwrap());
    let med = sv[sv.len() / 2].max(1e-12);
    for t in v.iter_mut() {
        *t = t.max(1e-5 * med);
    }
    let e: Vec<f64> = ok.iter().zip(&v).map(|(&i, &t)| t.ln() - digamma(d[i] / 2.0) + (d[i] / 2.0).ln()).collect();
    let aa: Vec<f64> = ok.iter().map(|&i| a[i]).collect();
    let k = bin_trend(&aa, &e);
    let res: Vec<f64> = e.iter().zip(&aa).map(|(y, x)| y - interp(&k, *x)).collect();
    let n = res.len() as f64;
    let rm = res.iter().sum::<f64>() / n;
    let evar = res.iter().map(|r| (r - rm).powi(2)).sum::<f64>() / (n - 1.0) - ok.iter().map(|&i| trigamma(d[i] / 2.0)).sum::<f64>() / n;
    let d0 = if evar > 0.0 { 2.0 * trigamma_inv(evar) } else { f64::INFINITY };
    let corr = if d0.is_finite() { digamma(d0 / 2.0) - (d0 / 2.0).ln() } else { 0.0 };
    let s0 = |ai: f64| (interp(&k, ai) + rm + corr).exp();
    let post: Vec<f64> = (0..x.len())
        .map(|i| {
            if !x[i].is_finite() {
                return f64::NAN;
            }
            let s = s0(a[i]);
            if d0.is_infinite() { s.max(floor) } else { ((d0 * s + d[i] * x[i]) / (d0 + d[i])).max(floor) }
        })
        .collect();
    let mut ss: Vec<f64> = aa.iter().map(|&x| s0(x)).collect();
    ss.sort_by(|p, q| p.partial_cmp(q).unwrap());
    (post, d0, ss[ss.len() / 2])
}

/// Upper tail of F(d1, d2); d2 = ∞ gives χ²(d1)/d1.
pub fn f_sf(f: f64, d1: f64, d2: f64) -> f64 {
    if !f.is_finite() || f <= 0.0 {
        return if f > 0.0 { 0.0 } else { 1.0 };
    }
    if d2.is_infinite() || d2 > 1e6 {
        return chisq_sf(f * d1, d1);
    }
    FisherSnedecor::new(d1, d2).map(|x| x.sf(f)).unwrap_or(f64::NAN)
}

/// Two-sided p of a t statistic (df = ∞: normal).
pub fn t_p(t: f64, df: f64) -> f64 {
    if !t.is_finite() {
        return f64::NAN;
    }
    if df.is_infinite() || df > 1e6 {
        return 2.0 * Normal::new(0.0, 1.0).unwrap().sf(t.abs());
    }
    StudentsT::new(0.0, 1.0, df).map(|x| 2.0 * x.sf(t.abs())).unwrap_or(f64::NAN)
}
