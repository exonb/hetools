//! Adaptive shrinkage of effects (Stephens 2017, `ashr`): the effects of many units, each an estimate with its standard error,
//! share one prior estimated from all of them, a point mass at 0 plus a mixture of centred normals on a fixed grid of scales.
//! Every unit's posterior is then a normal mixture: its posterior mean and sd (the effect shrunk by its own precision and by
//! what the other units show), the local false discovery rate (the posterior weight of 0), the local false sign rate (the
//! posterior probability that the sign of the posterior mean is wrong, 0 counted as wrong) and P(|effect| > t). The s-value of
//! a unit is the mean lfsr of the units at least as sure: selecting the units with s-value <= a keeps the expected share of wrong
//! signs at or below a, as a q-value does for false discoveries.
//!
//! The estimates are taken as normal around the effect with the given standard error. For tests whose p values come from an
//! F or deviance statistic, `se_from_p` gives the standard error that reproduces the p value under that normal model, so the
//! posterior ranks the units as their p values do and carries the test's degrees of freedom.
use he_math::distribution::{ContinuousCDF, Normal};

/// Settings of the prior fit.
#[derive(Clone, Debug)]
pub struct AshOpts {
    /// grid step of the prior scales (multiplicative)
    pub mult: f64,
    /// penalty on the null weight (Dirichlet parameter of the point mass; 1 = none): > 1 makes the fit lean to 0, so the lfdr and
    /// the lfsr are not optimistic when the estimates cannot tell a small effect from none (`ashr` "nullbiased": 10)
    pub null_penalty: f64,
    /// stop when no prior weight moves more than this
    pub tol: f64,
    pub max_iter: usize,
}

impl Default for AshOpts {
    fn default() -> Self {
        AshOpts { mult: std::f64::consts::SQRT_2, null_penalty: 10.0, tol: 1e-8, max_iter: 2000 }
    }
}

/// The fitted prior: the scales (the first is 0, the point mass) and their weights.
#[derive(Clone, Debug, Default)]
pub struct AshPrior {
    pub sd: Vec<f64>,
    pub w: Vec<f64>,
    pub iter: usize,
    /// penalised log likelihood at the fit
    pub loglik: f64,
}

impl AshPrior {
    /// the null weight (share of the units without an effect)
    pub fn pi0(&self) -> f64 {
        self.w.first().copied().unwrap_or(f64::NAN)
    }
}

/// One unit's posterior.
#[derive(Clone, Copy, Debug, Default)]
pub struct AshPost {
    pub mean: f64,
    pub sd: f64,
    /// posterior weight of the point mass at 0
    pub lfdr: f64,
    /// min(P(effect >= 0), P(effect <= 0))
    pub lfsr: f64,
    /// P(effect > 0)
    pub p_pos: f64,
    /// P(|effect| > t) for the t given to `posterior`
    pub p_big: f64,
    /// mean lfsr of the units with an lfsr at most this unit's (set by `svalues`)
    pub svalue: f64,
}

/// The standard error that gives `est` the two-sided p value `p` under a normal model: |est| / z(p / 2). NaN when it is not
/// defined (p missing or not in (0, 1], est missing or 0); p = 1 gives an infinite standard error (no information).
pub fn se_from_p(est: f64, p: f64) -> f64 {
    if !est.is_finite() || est == 0.0 || !p.is_finite() || p <= 0.0 || p > 1.0 {
        return f64::NAN;
    }
    let z = -Normal::new(0.0, 1.0).unwrap().inverse_cdf((0.5 * p).max(1e-300));
    if z > 0.0 { est.abs() / z } else { f64::INFINITY }
}

fn ln_norm(x: f64, var: f64) -> f64 {
    -0.5 * (x * x / var + (2.0 * std::f64::consts::PI * var).ln())
}

/// The prior scales: 0 (the point mass), then from a tenth of the smallest standard error up to twice the largest effect the
/// estimates show beyond their noise, by `mult` (as `ashr` chooses them).
fn grid(est: &[f64], se: &[f64], mult: f64) -> Vec<f64> {
    let smin = se.iter().copied().filter(|s| s.is_finite() && *s > 0.0).fold(f64::INFINITY, f64::min);
    if !smin.is_finite() {
        return vec![0.0];
    }
    let lo = smin / 10.0;
    let big = est.iter().zip(se).filter(|(b, s)| b.is_finite() && s.is_finite()).map(|(b, s)| b * b - s * s).fold(0.0, f64::max);
    let hi = if big > 0.0 { 2.0 * big.sqrt() } else { 8.0 * lo };
    let hi = hi.max(8.0 * lo);
    let mut out = vec![0.0];
    let mut v = lo;
    while v < hi * mult {
        out.push(v);
        v *= mult;
    }
    out
}

/// Fits the prior to the units with a finite estimate and a finite positive standard error (EM on the mixture weights over a
/// fixed grid of scales).
pub fn fit_prior(est: &[f64], se: &[f64], o: &AshOpts) -> AshPrior {
    let ok: Vec<usize> = (0..est.len()).filter(|&i| est[i].is_finite() && se[i].is_finite() && se[i] > 0.0).collect();
    let (b, s): (Vec<f64>, Vec<f64>) = ok.iter().map(|&i| (est[i], se[i])).unzip();
    let sd = grid(&b, &s, o.mult);
    let k = sd.len();
    if b.is_empty() {
        return AshPrior { w: vec![1.0 / k as f64; k], sd, iter: 0, loglik: f64::NAN };
    }
    // log likelihood of every unit under every component, as a row-wise scaled likelihood (max of the row = 1): row i is
    // lik[i * k..(i + 1) * k], its log scale top[i]
    let nu = b.len();
    let rows: Vec<(f64, Vec<f64>)> = he_par::map_range(nu, |i| {
        let (x, se) = (b[i], s[i]);
        let l: Vec<f64> = sd.iter().map(|&g| ln_norm(x, g * g + se * se)).collect();
        let m = l.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        (m, l.iter().map(|v| (v - m).exp()).collect())
    });
    let top: Vec<f64> = rows.iter().map(|r| r.0).collect();
    let lik: Vec<f64> = rows.into_iter().flat_map(|r| r.1).collect();
    // an EM step is a few flops per cell: pieces of about 2^17 cells (one piece below that), so the step is not drowned in the
    // scheduling of tasks (thousands of steps)
    let pieces = (nu * k).div_ceil(1 << 17).max(1);
    let per = nu.div_ceil(pieces);
    let step = |w: &[f64], r: std::ops::Range<usize>| -> Vec<f64> {
        let mut a = vec![0.0; k];
        for i in r {
            let l = &lik[i * k..(i + 1) * k];
            let t: f64 = l.iter().zip(w).map(|(l, w)| l * w).sum();
            if t > 0.0 {
                for j in 0..k {
                    a[j] += l[j] * w[j] / t;
                }
            }
        }
        a
    };
    // start: most weight on the null, the rest even (as ashr)
    let mut w = vec![0.0; k];
    w[0] = if k > 1 { 0.5 } else { 1.0 };
    for v in w.iter_mut().skip(1) {
        *v = 0.5 / (k - 1) as f64;
    }
    let pen: Vec<f64> = (0..k).map(|j| if j == 0 { o.null_penalty - 1.0 } else { 0.0 }).collect();
    let mut iter = 0;
    loop {
        iter += 1;
        let acc: Vec<f64> = if pieces == 1 {
            step(&w, 0..nu)
        } else {
            he_par::map_range(pieces, |p| step(&w, p * per..((p + 1) * per).min(nu))).into_iter().fold(vec![0.0; k], |mut a, b| {
                a.iter_mut().zip(&b).for_each(|(x, y)| *x += y);
                a
            })
        };
        let tot: f64 = acc.iter().zip(&pen).map(|(a, p)| (a + p).max(0.0)).sum();
        let nw: Vec<f64> = acc.iter().zip(&pen).map(|(a, p)| (a + p).max(0.0) / tot).collect();
        let moved = nw.iter().zip(&w).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
        w = nw;
        if moved < o.tol || iter >= o.max_iter {
            break;
        }
    }
    let loglik = (0..nu).map(|i| top[i] + lik[i * k..(i + 1) * k].iter().zip(&w).map(|(l, w)| l * w).sum::<f64>().ln()).sum::<f64>()
        + if w[0] > 0.0 { pen[0] * w[0].ln() } else { 0.0 };
    AshPrior { sd, w, iter, loglik }
}

/// The posterior of one estimate under the prior; `t` = the effect size of `p_big`. A missing estimate or standard error
/// gives the prior itself (mean 0, lfdr = the null weight).
pub fn posterior(est: f64, se: f64, g: &AshPrior, t: f64) -> AshPost {
    let nrm = Normal::new(0.0, 1.0).unwrap();
    let k = g.sd.len();
    let info = est.is_finite() && se.is_finite() && se > 0.0;
    // component weights after the data, and each component's posterior mean and variance
    let mut lw = vec![f64::NEG_INFINITY; k];
    let mut mv = vec![(0.0, 0.0); k];
    for j in 0..k {
        if g.w[j] <= 0.0 {
            continue;
        }
        let v0 = g.sd[j] * g.sd[j];
        if info {
            lw[j] = g.w[j].ln() + ln_norm(est, v0 + se * se);
            mv[j] = if v0 > 0.0 { (est * v0 / (v0 + se * se), v0 * se * se / (v0 + se * se)) } else { (0.0, 0.0) };
        } else {
            lw[j] = g.w[j].ln();
            mv[j] = (0.0, v0);
        }
    }
    let m = lw.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let mut pw: Vec<f64> = lw.iter().map(|l| (l - m).exp()).collect();
    let z: f64 = pw.iter().sum();
    pw.iter_mut().for_each(|x| *x /= z);
    let mean: f64 = pw.iter().zip(&mv).map(|(w, (m, _))| w * m).sum();
    let m2: f64 = pw.iter().zip(&mv).map(|(w, (m, v))| w * (v + m * m)).sum();
    let (mut pos, mut neg, mut big) = (0.0, 0.0, 0.0);
    for j in 0..k {
        let (mj, vj) = mv[j];
        if vj <= 0.0 {
            continue; // the point mass: neither sign, never big
        }
        let s = vj.sqrt();
        let pn = nrm.cdf(-mj / s);
        neg += pw[j] * pn;
        pos += pw[j] * (1.0 - pn);
        if t.is_finite() {
            big += pw[j] * (nrm.cdf((-t - mj) / s) + nrm.sf((t - mj) / s));
        }
    }
    let lfdr = pw[0] * (g.sd[0] == 0.0) as u8 as f64;
    AshPost { mean, sd: (m2 - mean * mean).max(0.0).sqrt(), lfdr, lfsr: (pos + lfdr).min(neg + lfdr).min(1.0), p_pos: pos, p_big: if t.is_finite() { big } else { f64::NAN }, svalue: f64::NAN }
}

/// Fills `svalue` of every unit: sorted by lfsr, the running mean of the lfsr (units without an lfsr keep NaN).
pub fn svalues(post: &mut [AshPost]) {
    let mut ix: Vec<usize> = (0..post.len()).filter(|&i| post[i].lfsr.is_finite()).collect();
    ix.sort_by(|&a, &b| post[a].lfsr.total_cmp(&post[b].lfsr));
    let mut acc = 0.0;
    for (n, &i) in ix.iter().enumerate() {
        acc += post[i].lfsr;
        post[i].svalue = acc / (n + 1) as f64;
    }
}

/// Prior fit and the posterior of every unit, with the s-values.
pub fn ash(est: &[f64], se: &[f64], t: f64, o: &AshOpts) -> (AshPrior, Vec<AshPost>) {
    let g = fit_prior(est, se, o);
    let mut post: Vec<AshPost> = he_par::map_range(est.len(), |i| posterior(est[i], se[i], &g, t));
    svalues(&mut post);
    (g, post)
}

/// The scale of the null z statistics (Efron's empirical null, central part): est / se of the units, most of them without an
/// effect, should be N(0, 1); a test whose p values are conservative gives a narrower spread. median |z| / 0.6745 (the
/// normal's median absolute value). Multiplying the standard errors by it takes the test's conservativeness out of the posterior.
pub fn null_scale(est: &[f64], se: &[f64]) -> f64 {
    let mut z: Vec<f64> = est.iter().zip(se).filter(|(b, s)| b.is_finite() && s.is_finite() && **s > 0.0).map(|(b, s)| (b / s).abs()).collect();
    if z.len() < 100 {
        return 1.0;
    }
    z.sort_by(f64::total_cmp);
    let m = z.len() / 2;
    let med = if z.len() % 2 == 1 { z[m] } else { 0.5 * (z[m - 1] + z[m]) };
    if med > 0.0 { med / 0.674_489_750_196_081_7 } else { 1.0 }
}
