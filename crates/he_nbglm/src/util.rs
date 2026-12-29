//! Small numeric helpers: order statistics, multiple testing, special functions, dense p×p algebra, a seeded random generator and
//! the parallel map used by every per-gene stage.

pub fn median(v: &[f64]) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let k = s.len();
    if k % 2 == 1 {
        s[k / 2]
    } else {
        0.5 * (s[k / 2 - 1] + s[k / 2])
    }
}

/// Median absolute deviation scaled to the standard deviation of normal data.
pub fn mad(v: &[f64]) -> f64 {
    let c = median(v);
    let d: Vec<f64> = v.iter().map(|x| (x - c).abs()).collect();
    1.482_602_218_505_602 * median(&d)
}

/// Linear-interpolation quantile of the sorted values (the usual "type 7" definition).
pub fn quantile_sorted(s: &[f64], q: f64) -> f64 {
    if s.is_empty() {
        return f64::NAN;
    }
    let h = (s.len() - 1) as f64 * q.clamp(0.0, 1.0);
    let lo = h.floor() as usize;
    let hi = (lo + 1).min(s.len() - 1);
    s[lo] + (h - lo as f64) * (s[hi] - s[lo])
}

/// Benjamini–Hochberg adjusted p-values; NaN entries stay NaN and do not count.
pub fn bh(p: &[f64]) -> Vec<f64> {
    let mut idx: Vec<usize> = (0..p.len()).filter(|&i| p[i].is_finite()).collect();
    idx.sort_by(|&a, &b| p[b].total_cmp(&p[a]));
    let n = idx.len() as f64;
    let mut out = vec![f64::NAN; p.len()];
    let mut run = 1.0f64;
    for (k, &i) in idx.iter().enumerate() {
        let rank = n - k as f64;
        run = run.min(p[i] * n / rank);
        out[i] = run.min(1.0);
    }
    out
}

/// ψ'(x) for x > 0: shift up with ψ'(x) = ψ'(x+1) + 1/x², then the asymptotic series.
pub fn trigamma(x: f64) -> f64 {
    let mut x = x;
    let mut acc = 0.0;
    while x < 10.0 {
        acc += 1.0 / (x * x);
        x += 1.0;
    }
    let z = 1.0 / (x * x);
    acc + 1.0 / x + 0.5 * z + z / x * (1.0 / 6.0 - z * (1.0 / 30.0 - z * (1.0 / 42.0 - z / 30.0)))
}

/// Two-sided normal tail probability of a z statistic.
pub fn p_two_sided(z: f64) -> f64 {
    libm::erfc(z.abs() / std::f64::consts::SQRT_2)
}

pub fn lgamma(x: f64) -> f64 {
    libm::lgamma(x)
}

// ---- dense algebra on p×p row-major matrices (p is the number of coefficients: small) ----

/// Cholesky factor of a symmetric positive-definite matrix (lower triangle), None if not positive definite.
pub fn cholesky(a: &[f64], p: usize) -> Option<Vec<f64>> {
    let mut l = vec![0.0; p * p];
    for i in 0..p {
        for j in 0..=i {
            let mut s = a[i * p + j];
            for k in 0..j {
                s -= l[i * p + k] * l[j * p + k];
            }
            if i == j {
                if s <= 0.0 || !s.is_finite() {
                    return None;
                }
                l[i * p + i] = s.sqrt();
            } else {
                l[i * p + j] = s / l[j * p + j];
            }
        }
    }
    Some(l)
}

/// Cholesky factor in place of the lower triangle of a symmetric matrix; false if it is not positive definite.
pub fn cholesky_mut(a: &mut [f64], p: usize) -> bool {
    for i in 0..p {
        for j in 0..=i {
            let mut s = a[i * p + j];
            for k in 0..j {
                s -= a[i * p + k] * a[j * p + k];
            }
            if i == j {
                if s <= 0.0 || !s.is_finite() {
                    return false;
                }
                a[i * p + i] = s.sqrt();
            } else {
                a[i * p + j] = s / a[j * p + j];
            }
        }
    }
    true
}

/// Solve L Lᵀ b = r in place of r, for the factor `l` of `cholesky_mut`.
pub fn chol_solve_mut(l: &[f64], r: &mut [f64], p: usize) {
    for i in 0..p {
        let s: f64 = (0..i).map(|k| l[i * p + k] * r[k]).sum();
        r[i] = (r[i] - s) / l[i * p + i];
    }
    for i in (0..p).rev() {
        let s: f64 = (i + 1..p).map(|k| l[k * p + i] * r[k]).sum();
        r[i] = (r[i] - s) / l[i * p + i];
    }
}

/// ln det of a symmetric positive-definite matrix (its lower triangle, overwritten by the Cholesky factor), -inf if it is not.
pub fn logdet_mut(a: &mut [f64], p: usize) -> f64 {
    if !cholesky_mut(a, p) {
        return f64::NEG_INFINITY;
    }
    (0..p).map(|i| 2.0 * a[i * p + i].ln()).sum()
}

/// tr(A⁻¹ D), the derivative of ln det A along D, for symmetric A (positive definite) and D by elimination of their lower triangles
/// (both overwritten).
pub fn logdet_slope_mut(a: &mut [f64], d: &mut [f64], p: usize) -> f64 {
    let mut s = 0.0;
    for c in 0..p {
        let (piv, dp) = (a[c * p + c], d[c * p + c]);
        s += dp / piv;
        for e in c + 1..p {
            let f = a[e * p + c] / piv;
            let df = (d[e * p + c] - f * dp) / piv;
            for h in c + 1..=e {
                a[e * p + h] -= f * a[h * p + c];
                d[e * p + h] -= df * a[h * p + c] + f * d[h * p + c];
            }
        }
    }
    s
}

/// Xᵀ diag(w) X for X stored m×p column-major.
pub fn xtwx(x: &[f64], w: &[f64], m: usize, p: usize) -> Vec<f64> {
    let mut a = vec![0.0; p * p];
    xtwx_into(x, w, m, p, &mut a);
    a
}

pub fn xtwx_into(x: &[f64], w: &[f64], m: usize, p: usize, a: &mut [f64]) {
    for r in 0..p {
        for c in 0..=r {
            let s: f64 = x[m * r..m * (r + 1)].iter().zip(w).zip(&x[m * c..m * (c + 1)]).map(|((r, w), c)| r * w * c).sum();
            a[r * p + c] = s;
            a[c * p + r] = s;
        }
    }
}

// ---- seeded random numbers (used by the simulations; results must not depend on the thread count) ----

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed ^ 0x9E37_79B9_7F4A_7C15)
    }
    fn next(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    /// uniform on (0, 1)
    pub fn unif(&mut self) -> f64 {
        ((self.next() >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }
    pub fn normal(&mut self) -> f64 {
        let (u, v) = (self.unif(), self.unif());
        (-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos()
    }
    /// Gamma(shape, 1) by Marsaglia and Tsang's squeeze method (shape < 1 through the U^(1/shape) boost).
    pub fn gamma(&mut self, shape: f64) -> f64 {
        if shape < 1.0 {
            return self.gamma(shape + 1.0) * self.unif().powf(1.0 / shape);
        }
        let d = shape - 1.0 / 3.0;
        let c = 1.0 / (9.0 * d).sqrt();
        loop {
            let z = self.normal();
            let v = 1.0 + c * z;
            if v <= 0.0 {
                continue;
            }
            let v = v * v * v;
            let u = self.unif();
            if u < 1.0 - 0.0331 * z.powi(4) || u.ln() < 0.5 * z * z + d * (1.0 - v + v.ln()) {
                return d * v;
            }
        }
    }
    /// Poisson(lambda): product of uniforms for small means, Hörmann's transformed rejection (PTRS) otherwise.
    pub fn poisson(&mut self, lambda: f64) -> f64 {
        if !(lambda > 0.0) {
            return 0.0;
        }
        if lambda < 30.0 {
            let lim = (-lambda).exp();
            let mut k = 0.0;
            let mut prod = self.unif();
            while prod > lim {
                k += 1.0;
                prod *= self.unif();
            }
            return k;
        }
        let slam = lambda.sqrt();
        let loglam = lambda.ln();
        let b = 0.931 + 2.53 * slam;
        let a = -0.059 + 0.02483 * b;
        let inv_alpha = 1.1239 + 1.1328 / (b - 3.4);
        let vr = 0.9277 - 3.6224 / (b - 2.0);
        loop {
            let u = self.unif() - 0.5;
            let v = self.unif();
            let us = 0.5 - u.abs();
            let k = ((2.0 * a / us + b) * u + lambda + 0.43).floor();
            if us >= 0.07 && v <= vr {
                return k;
            }
            if k < 0.0 || (us < 0.013 && v > us) {
                continue;
            }
            if v.ln() + inv_alpha.ln() - (a / (us * us) + b).ln() <= -lambda + k * loglam - lgamma(k + 1.0) {
                return k;
            }
        }
    }
    /// Negative binomial with mean mu and dispersion alpha (variance mu + alpha mu²) as a gamma–Poisson mixture.
    pub fn nbinom(&mut self, mu: f64, alpha: f64) -> f64 {
        let shape = 1.0 / alpha;
        let lam = self.gamma(shape) * mu / shape;
        self.poisson(lam)
    }
}

/// Map over 0..n, on the process's pool unless `threads` <= 1; results come back in index order.
pub fn par_map<T: Send>(threads: usize, n: usize, f: impl Fn(usize) -> T + Sync + Send) -> Vec<T> {
    if threads <= 1 {
        return (0..n).map(f).collect();
    }
    he_par::map_range(n, f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_statistics() {
        assert_eq!(median(&[3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(&[4.0, 1.0, 2.0, 3.0]), 2.5);
        let s = [1.0, 2.0, 3.0, 4.0, 5.0];
        assert!((quantile_sorted(&s, 0.3) - 2.2).abs() < 1e-12);
        assert!((mad(&[1.0, 2.0, 3.0, 4.0, 100.0]) - 1.482_602_218_505_602).abs() < 1e-12);
    }

    #[test]
    fn bh_adjusts() {
        let q = bh(&[0.01, 0.04, f64::NAN, 0.03, 0.5]);
        // n = 4: 0.01*4/1, 0.03*4/2, 0.04*4/3, 0.5
        assert!((q[0] - 0.04).abs() < 1e-12);
        assert!((q[3] - 0.0533333333333).abs() < 1e-9);
        assert!((q[1] - 0.0533333333333).abs() < 1e-9);
        assert!(q[2].is_nan());
        assert!((q[4] - 0.5).abs() < 1e-12);
    }

    #[test]
    fn trigamma_values() {
        // ψ'(1) = π²/6, ψ'(1/2) = π²/2
        let pi2 = std::f64::consts::PI.powi(2);
        assert!((trigamma(1.0) - pi2 / 6.0).abs() < 1e-10);
        assert!((trigamma(0.5) - pi2 / 2.0).abs() < 1e-10);
    }

    #[test]
    fn spd_algebra() {
        let a = [4.0, 2.0, 2.0, 3.0];
        assert!((logdet_mut(&mut a.to_vec(), 2) - 8f64.ln()).abs() < 1e-12);
    }

    #[test]
    fn samplers_have_their_means() {
        let mut r = Rng::new(7);
        let k = 200_000;
        let m: f64 = (0..k).map(|_| r.poisson(4.0)).sum::<f64>() / k as f64;
        assert!((m - 4.0).abs() < 0.03, "{m}");
        let m: f64 = (0..k).map(|_| r.poisson(250.0)).sum::<f64>() / k as f64;
        assert!((m - 250.0).abs() < 0.2, "{m}");
        let v: Vec<f64> = (0..k).map(|_| r.nbinom(50.0, 0.2)).collect();
        let mean = v.iter().sum::<f64>() / k as f64;
        let var = v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (k - 1) as f64;
        assert!((mean - 50.0).abs() < 0.3, "{mean}");
        assert!((var / (50.0 + 0.2 * 2500.0) - 1.0).abs() < 0.03, "{var}");
    }
}
