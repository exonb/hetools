//! The negative-binomial model of one gene: Cox–Reid adjusted profile likelihood of the dispersion, the search for the zero of its
//! slope, and the fit of the group means of a one-factor model.
//!
//! Notation: y = counts of the m samples, mu = their means, alpha = dispersion (variance mu + alpha mu²), X = m×p design matrix
//! (column-major), coefficients on the natural-log scale inside this module.

use he_gpu::Resident;

use crate::peak::saturated;
use crate::util::{lgamma, logdet_mut, logdet_slope_mut, par_map, xtwx_into};
use he_math::function::gamma::digamma;

/// Points of the dispersion grid.
pub const GRID: usize = 40;

/// One point of the grid: a = ln alpha, r = 1 / alpha.
#[derive(Clone, Copy)]
pub struct Point {
    pub a: f64,
    pub alpha: f64,
    pub r: f64,
    pub lg_r: f64,
}

impl Point {
    pub fn at(a: f64) -> Self {
        let alpha = a.exp();
        let r = 1.0 / alpha;
        Point { a, alpha, r, lg_r: lgamma(r) }
    }
    /// Σ lnΓ(y + r) - lnΓ(r) over the samples with reads: the part of the likelihood that depends on the counts only
    pub fn counts_part(&self, y: &[f64]) -> f64 {
        y.iter().filter(|&&v| v > 0.0).map(|v| lgamma(v + self.r) - self.lg_r).sum()
    }
}

/// The even grid of ln dispersions every search starts from: the same for all rows of a fit.
pub struct Grid {
    pub lo: f64,
    pub hi: f64,
    pub step: f64,
    pub pts: [Point; GRID],
}

impl Grid {
    pub fn new(lo: f64, hi: f64) -> Self {
        let step = (hi - lo) / (GRID - 1) as f64;
        Grid { lo, hi, step, pts: std::array::from_fn(|k| Point::at(lo + step * k as f64)) }
    }
    /// The grid of a fit of `m` samples.
    pub fn of(m: usize) -> Self {
        Grid::new(crate::MIN_DISP.ln(), (m as f64).max(10.0).ln())
    }
    pub fn counts_part(&self, y: &[f64]) -> [f64; GRID] {
        std::array::from_fn(|k| self.pts[k].counts_part(y))
    }
    /// The first best point of the values `v`.
    pub fn best(&self, v: impl Iterator<Item = f64>) -> (f64, f64) {
        self.pts.iter().zip(v).fold((self.lo, f64::NEG_INFINITY), |b, (t, v)| if v > b.1 { (t.a, v) } else { b })
    }
}

/// What every design fitted on the same counts shares (permuted labels): the counts' part of the likelihood of every row over the
/// grid, and on the GPU, when one may be used (`use_gpu`), the counts and their saturated likelihood (`peak::saturated`).
pub struct CountGrid {
    pub grid: Grid,
    pub n: usize,
    pub m: usize,
    pub rows: Vec<[f64; GRID]>,
    pub device: Option<(Resident<f64>, Resident<f32>)>,
}

impl CountGrid {
    /// `counts`: n rows x m samples, column-major.
    pub fn new(counts: &[f64], n: usize, m: usize, threads: usize) -> Self {
        let grid = Grid::of(m);
        let row = |i: usize| -> Vec<f64> { (0..m).map(|j| counts[i + n * j]).collect() };
        let rows = par_map(threads, n, |i| grid.counts_part(&row(i)));
        let device = (threads > 1 && crate::gpu_on()).then(|| {
            let sat = par_map(threads, n, |i| saturated(&grid, &rows[i], &row(i)));
            (Resident::new(counts.to_vec()), Resident::new(sat.into_flattened()))
        });
        CountGrid { grid, n, m, rows, device }
    }
}

/// Cox–Reid adjusted log likelihood of one row's dispersion with fixed means (constants left out). The terms free of the dispersion
/// are summed once, the scratch space is kept between evaluations.
pub struct Profile<'a> {
    y: &'a [f64],
    mu: &'a [f64],
    x: &'a [f64],
    p: usize,
    sum_y: f64,
    sum_y_ln_mu: f64,
    w: Vec<f64>,
    a: Vec<f64>,
    dw: Vec<f64>,
    d: Vec<f64>,
}

/// (e - ln(1 + e)) / e²
fn bend(e: f64) -> f64 {
    if e.abs() < 0.03 {
        0.5 - e * (1.0 / 3.0 - e * (0.25 - e * (0.2 - e * (1.0 / 6.0 - e * (1.0 / 7.0 - e * (0.125 - e / 9.0))))))
    } else {
        (e - e.ln_1p()) / (e * e)
    }
}

/// ln z - 1 / 2z - ψ(z) for z >= 12
fn tail(z: f64) -> f64 {
    let s = 1.0 / (z * z);
    s * (1.0 / 12.0 - s * (1.0 / 120.0 - s * (1.0 / 252.0 - s * (1.0 / 240.0 - s / 132.0))))
}

impl<'a> Profile<'a> {
    pub fn new(y: &'a [f64], mu: &'a [f64], x: &'a [f64], p: usize) -> Self {
        let sum_y_ln_mu = y.iter().zip(mu).filter(|(&y, _)| y > 0.0).map(|(y, u)| y * u.ln()).sum();
        Profile { y, mu, x, p, sum_y: y.iter().sum(), sum_y_ln_mu, w: vec![0.0; y.len()], a: vec![0.0; p * p], dw: vec![0.0; y.len()], d: vec![0.0; p * p] }
    }
    /// All but the counts' part (`Point::counts_part`).
    pub fn rest(&mut self, t: &Point) -> f64 {
        let mut s = 0.0;
        for ((w, &y), &u) in self.w.iter_mut().zip(self.y).zip(self.mu) {
            let am = t.alpha * u;
            s += (t.r + y) * am.ln_1p();
            *w = u / (1.0 + am);
        }
        xtwx_into(self.x, &self.w, self.w.len(), self.p, &mut self.a);
        t.a * self.sum_y + self.sum_y_ln_mu - s - 0.5 * logdet_mut(&mut self.a, self.p)
    }
    /// Slope of the likelihood in a = ln alpha, without a difference of large numbers. A sample's log likelihood is the saturated one
    /// (mean = count) less half its deviance; with h = 1 / (1 + alpha mu) and e = alpha (y - mu) h their slopes are
    ///     r (ln(1 + y / r) - ψ(r + y) + ψ(r))  and  alpha ((y - mu) h)² (e - ln(1 + e)) / e².
    pub fn slope(&mut self, a: f64) -> f64 {
        let alpha = a.exp();
        let r = 1.0 / alpha;
        let far = r >= 12.0;
        let base = if far { tail(r) } else { digamma(r) };
        let mut s = 0.0;
        for (j, (&y, &u)) in self.y.iter().zip(self.mu).enumerate() {
            let h = 1.0 / (1.0 + alpha * u);
            let dh = (y - u) * h;
            s += alpha * dh * dh * bend(alpha * dh);
            if y > 0.0 {
                let ay = alpha * y;
                s += if far { -(0.5 * ay / (1.0 + ay)) - r * (base - tail(r + y)) } else { r * (ay.ln_1p() - digamma(r + y) + base) };
            }
            self.w[j] = u * h;
            self.dw[j] = -(alpha * self.w[j] * self.w[j]);
        }
        xtwx_into(self.x, &self.w, self.w.len(), self.p, &mut self.a);
        xtwx_into(self.x, &self.dw, self.w.len(), self.p, &mut self.d);
        s - 0.5 * logdet_slope_mut(&mut self.a, &mut self.d, self.p)
    }
}

/// The peak next to the grid point `x0` from the slope `f` of the objective: uphill grid step by grid step to the first change of sign
/// (the end of the grid if there is none), then a bracketing secant (Anderson & Bjorck 1973). A zero of the slope is known to the
/// rounding of the slope over the curvature, where comparing values of the objective stops at the square root of its rounding.
pub fn climb(mut f: impl FnMut(f64) -> f64, x0: f64, g: &Grid) -> f64 {
    const TOL: f64 = 1e-11;
    let (mut x0, mut g0) = (x0, f(x0));
    let up = g0 > 0.0;
    let (mut x1, mut g1);
    loop {
        if g0 == 0.0 {
            return x0;
        }
        x1 = if up { x0 + g.step } else { x0 - g.step }.clamp(g.lo, g.hi);
        if x1 == x0 {
            return x0;
        }
        g1 = f(x1);
        if (g1 > 0.0) != up {
            break;
        }
        (x0, g0) = (x1, g1);
    }
    for _ in 0..100 {
        if g1 == 0.0 {
            break;
        }
        let next = x1 - g1 * (x1 - x0) / (g1 - g0);
        if (next - x1).abs() < TOL || !next.is_finite() {
            return if next.is_finite() { next } else { x1 };
        }
        let v = f(next);
        if (v > 0.0) == (g1 > 0.0) {
            let s = 1.0 - v / g1;
            g0 *= if s > 0.0 { s } else { 0.5 };
        } else {
            (x0, g0) = (x1, g1);
        }
        (x1, g1) = (next, v);
    }
    x1
}

pub struct Glm {
    /// coefficients (natural log): reference-level log mean, then each level's log fold change against it
    pub beta: Vec<f64>,
    /// p×p covariance of beta (row-major, natural log)
    pub cov: Vec<f64>,
    pub mu: Vec<f64>,
    /// diagonal of the weighted hat matrix
    pub hat: Vec<f64>,
    pub converged: bool,
}

/// Maximum-likelihood normalised mean q of one group: root of Σ (y − nf q) / (1 + α nf q) = 0 in t = ln q (monotone in t).
fn group_mean(y: &[f64], nf: &[f64], alpha: f64) -> (f64, bool) {
    let mean = y.iter().zip(nf).map(|(a, b)| a / b).sum::<f64>() / y.len() as f64;
    let score = |t: f64| -> (f64, f64) {
        let (mut s, mut d) = (0.0, 0.0);
        for (&yj, &f) in y.iter().zip(nf) {
            let mu = f * t.exp();
            s += (yj - mu) / (1.0 + alpha * mu);
            d -= mu * (1.0 + alpha * yj) / (1.0 + alpha * mu).powi(2);
        }
        (s, d)
    };
    let mut t = mean.ln();
    // bracket: the score is positive below the root and negative above it
    let (mut lo, mut hi) = (t - 30.0, t + 30.0);
    for _ in 0..200 {
        let (s, d) = score(t);
        if s.abs() < 1e-12 * (1.0 + y.iter().sum::<f64>()) {
            return (t.exp(), true);
        }
        if s > 0.0 {
            lo = t;
        } else {
            hi = t;
        }
        let nt = t - s / d;
        t = if nt > lo && nt < hi && nt.is_finite() { nt } else { 0.5 * (lo + hi) };
        if hi - lo < 1e-14 {
            return (t.exp(), true);
        }
    }
    (t.exp(), false)
}

/// Normalised mean given to a group without any count: the mean at which observing no count in all its samples is the median
/// outcome, Π_j P(Y_j = 0) = 1/2 with P(Y = 0) = (1 + α μ)^(−1/α).
fn zero_group_mean(nf: &[f64], alpha: f64) -> f64 {
    let log_p0 = |q: f64| -> f64 { nf.iter().map(|f| -(alpha * f * q).ln_1p() / alpha).sum() };
    let target = -std::f64::consts::LN_2;
    let (mut lo, mut hi) = (0.0, 1.0);
    while log_p0(hi) > target {
        hi *= 2.0;
    }
    for _ in 0..100 {
        let mid = 0.5 * (lo + hi);
        if log_p0(mid) > target {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    0.5 * (lo + hi)
}

/// Fit a one-factor model at a fixed dispersion. Each group's mean is its own maximum-likelihood estimate (a group without counts
/// gets `zero_group_mean`); the information of a sample uses its mean floored at `min_mu`, so a group near zero keeps a finite,
/// conservative standard error. Coefficients: intercept = reference-level log mean, coefficient k = level k minus reference.
pub fn fit_groups(y: &[f64], nf: &[f64], group: &[usize], levels: usize, alpha: f64, min_mu: f64) -> Glm {
    let m = y.len();
    let mut logq = vec![0.0; levels];
    let mut info = vec![0.0; levels];
    let mut converged = true;
    let mut mu = vec![0.0; m];
    let mut w = vec![0.0; m];
    for g in 0..levels {
        let js: Vec<usize> = (0..m).filter(|&j| group[j] == g).collect();
        let yg: Vec<f64> = js.iter().map(|&j| y[j]).collect();
        let fg: Vec<f64> = js.iter().map(|&j| nf[j]).collect();
        let q = if yg.iter().all(|&v| v == 0.0) {
            zero_group_mean(&fg, alpha)
        } else {
            let (q, ok) = group_mean(&yg, &fg, alpha);
            converged &= ok;
            q
        };
        logq[g] = q.ln();
        for &j in &js {
            mu[j] = nf[j] * q;
            let u = mu[j].max(min_mu);
            w[j] = u / (1.0 + alpha * u);
            info[g] += w[j];
        }
    }
    let p = levels;
    let mut beta = vec![0.0; p];
    beta[0] = logq[0];
    for k in 1..p {
        beta[k] = logq[k] - logq[0];
    }
    // group log means are independent with variance 1/info; beta = T logq
    let v: Vec<f64> = info.iter().map(|i| 1.0 / i).collect();
    let mut cov = vec![0.0; p * p];
    for r in 0..p {
        for c in 0..p {
            cov[r * p + c] = if r == 0 && c == 0 {
                v[0]
            } else if r == 0 || c == 0 {
                -v[0]
            } else if r == c {
                v[0] + v[r]
            } else {
                v[0]
            };
        }
    }
    let hat = (0..m).map(|j| w[j] / info[group[j]]).collect();
    Glm { beta, cov, mu, hat, converged }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_groups() -> (Vec<f64>, usize) {
        // m = 6, intercept + indicator of the second group
        let mut x = vec![1.0; 12];
        for j in 0..6 {
            x[6 + j] = if j >= 3 { 1.0 } else { 0.0 };
        }
        (x, 2)
    }
    const G: [usize; 6] = [0, 0, 0, 1, 1, 1];

    #[test]
    fn groups_recover_means() {
        let y = [10.0, 12.0, 14.0, 40.0, 44.0, 36.0];
        let g = fit_groups(&y, &[1.0; 6], &G, 2, 0.05, 0.5);
        assert!(g.converged);
        assert!((g.beta[0] - 12f64.ln()).abs() < 1e-9, "{:?}", g.beta);
        assert!((g.beta[1] - (40f64 / 12.0).ln()).abs() < 1e-9);
        let w0 = 3.0 * 12.0 / (1.0 + 0.05 * 12.0);
        assert!((g.cov[0] - 1.0 / w0).abs() < 1e-12);
        assert!((g.hat.iter().sum::<f64>() - 2.0).abs() < 1e-12);
        // unequal size factors: the score is zero at the estimate
        let nf = [0.5, 1.0, 2.0, 1.0, 1.0, 1.0];
        let g = fit_groups(&y, &nf, &G, 2, 0.3, 0.5);
        let s: f64 = (0..3).map(|j| (y[j] - g.mu[j]) / (1.0 + 0.3 * g.mu[j])).sum();
        assert!(s.abs() < 1e-9);
    }

    #[test]
    fn zero_group_gets_median_mean() {
        let y = [0.0, 0.0, 0.0, 20.0, 25.0, 30.0];
        let g = fit_groups(&y, &[1.0; 6], &G, 2, 0.1, 0.5);
        let q0 = g.beta[0].exp();
        // P(all three zero) = 1/2
        let p0 = (1.0 + 0.1 * q0).powf(-3.0 / 0.1);
        assert!((p0 - 0.5).abs() < 1e-9, "{q0}");
        assert!(g.beta[1].is_finite() && g.cov[3].is_finite());
    }

    #[test]
    fn dispersion_peak_is_found() {
        let (x, p) = two_groups();
        let y = [5.0, 30.0, 12.0, 60.0, 20.0, 45.0];
        let mu = [47.0 / 3.0, 47.0 / 3.0, 47.0 / 3.0, 125.0 / 3.0, 125.0 / 3.0, 125.0 / 3.0];
        let g = Grid::of(6);
        let f = |a: f64| {
            let t = Point::at(a);
            t.counts_part(&y) + Profile::new(&y, &mu, &x, p).rest(&t)
        };
        let slope = |a: f64| Profile::new(&y, &mu, &x, p).slope(a);
        // both forms of the slope (r above and below 12) against the likelihood
        for a in [-6.0, -3.0, -1.0, 0.5, 2.0] {
            let d = (f(a + 1e-4) - f(a - 1e-4)) / 2e-4;
            assert!((d - slope(a)).abs() < 1e-7 * (1.0 + d.abs()), "{a}: {d} {}", slope(a));
        }
        let a = climb(slope, g.best(g.pts.iter().map(|t| f(t.a))).0, &g);
        assert!(slope(a - 1e-9) > 0.0 && slope(a + 1e-9) < 0.0);
        // from any point of the grid of one peak
        assert!((climb(slope, g.lo, &g) - a).abs() < 1e-10 && (climb(slope, g.hi, &g) - a).abs() < 1e-10);
        assert!(a.exp() > 0.05 && a.exp() < 2.0, "{}", a.exp());
    }
}
