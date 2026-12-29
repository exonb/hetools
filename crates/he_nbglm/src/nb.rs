//! The negative-binomial model of one gene: Cox–Reid adjusted profile likelihood of the dispersion, a bounded 1-D maximiser, and the
//! fit of the group means of a one-factor model.
//!
//! Notation: y = counts of the m samples, mu = their means, alpha = dispersion (variance mu + alpha mu²), X = m×p design matrix
//! (column-major), coefficients on the natural-log scale inside this module.

use he_gpu::Resident;

use crate::util::{lgamma, logdet_mut, par_map, xtwx_into};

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

/// The counts' part of the likelihood of every row over the grid. It does not depend on the design, so one table serves every design
/// fitted on the same counts (permuted labels).
pub struct CountGrid {
    pub grid: Grid,
    pub n: usize,
    pub m: usize,
    /// both kept on the GPU as well, when there is one, for every design's searches
    pub rows: Resident<f64>,
    pub counts: Resident<f64>,
}

impl CountGrid {
    /// `counts`: n rows x m samples, column-major.
    pub fn new(counts: &[f64], n: usize, m: usize, threads: usize) -> Self {
        let grid = Grid::of(m);
        let rows = par_map(threads, n, |i| {
            let y: Vec<f64> = (0..m).map(|j| counts[i + n * j]).collect();
            grid.counts_part(&y)
        });
        CountGrid { grid, n, m, rows: Resident::new(rows.into_flattened()), counts: Resident::new(counts.to_vec()) }
    }
}

impl CountGrid {
    pub fn row(&self, i: usize) -> &[f64; GRID] {
        self.rows[i * GRID..].first_chunk().expect("a row of the table")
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
}

impl<'a> Profile<'a> {
    pub fn new(y: &'a [f64], mu: &'a [f64], x: &'a [f64], p: usize) -> Self {
        let sum_y_ln_mu = y.iter().zip(mu).filter(|(&y, _)| y > 0.0).map(|(y, u)| y * u.ln()).sum();
        Profile { y, mu, x, p, sum_y: y.iter().sum(), sum_y_ln_mu, w: vec![0.0; y.len()], a: vec![0.0; p * p] }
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
    pub fn at(&mut self, a: f64) -> f64 {
        let t = Point::at(a);
        t.counts_part(self.y) + self.rest(&t)
    }
}

/// Maximum of `f` from the best point (x, f(x)) of an even grid of width `step` on [lo, hi]: Brent's method (parabolic steps,
/// golden-section ones where a parabola does not fit) between the point's neighbours, to the same width as a golden-section search
/// (1e-7) in a fraction of the evaluations: the objectives are smooth near their optimum.
pub fn refine(mut f: impl FnMut(f64) -> f64, best: (f64, f64), step: f64, lo: f64, hi: f64) -> f64 {
    const CG: f64 = 0.381_966_011_250_105_1;
    const TOL: f64 = 2.5e-8;
    let (mut a, mut b) = ((best.0 - step).max(lo), (best.0 + step).min(hi));
    // minimise -f from the grid's best point
    let (mut x, mut w, mut v) = (best.0, best.0, best.0);
    let (mut fx, mut fw, mut fv) = (-best.1, -best.1, -best.1);
    let (mut d, mut e) = (0.0f64, 0.0f64);
    for _ in 0..200 {
        let xm = 0.5 * (a + b);
        let tol2 = 2.0 * TOL;
        if (x - xm).abs() <= tol2 - 0.5 * (b - a) {
            break;
        }
        let golden = |x: f64| if x >= xm { a - x } else { b - x };
        if e.abs() > TOL {
            let r = (x - w) * (fx - fv);
            let mut q = (x - v) * (fx - fw);
            let mut pp = (x - v) * q - (x - w) * r;
            q = 2.0 * (q - r);
            if q > 0.0 {
                pp = -pp;
            } else {
                q = -q;
            }
            let e_old = e;
            e = d;
            if pp.abs() >= (0.5 * q * e_old).abs() || pp <= q * (a - x) || pp >= q * (b - x) {
                e = golden(x);
                d = CG * e;
            } else {
                d = pp / q;
                let u = x + d;
                if u - a < tol2 || b - u < tol2 {
                    d = TOL.copysign(xm - x);
                }
            }
        } else {
            e = golden(x);
            d = CG * e;
        }
        let u = if d.abs() >= TOL { x + d } else { x + TOL.copysign(d) };
        let fu = -f(u);
        if fu <= fx {
            if u >= x {
                a = x;
            } else {
                b = x;
            }
            (v, fv, w, fw, x, fx) = (w, fw, x, fx, u, fu);
        } else {
            if u < x {
                a = u;
            } else {
                b = u;
            }
            if fu <= fw || w == x {
                (v, fv, w, fw) = (w, fw, u, fu);
            } else if fu <= fv || v == x || v == w {
                (v, fv) = (u, fu);
            }
        }
    }
    x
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
        let f = |a: f64| Profile::new(&y, &mu, &x, p).at(a);
        let g = Grid::of(6);
        let a = refine(f, g.best(g.pts.iter().map(|t| f(t.a))), g.step, g.lo, g.hi);
        let h = 1e-4;
        assert!(f(a) >= f(a + h) && f(a) >= f(a - h));
        assert!(a.exp() > 0.05 && a.exp() < 2.0, "{}", a.exp());
    }
}
