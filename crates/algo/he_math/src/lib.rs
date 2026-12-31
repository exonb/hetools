//! Special functions and continuous distributions, with the module paths statrs used (`function::gamma::ln_gamma`,
//! `distribution::{Normal, StudentsT, ChiSquared, FisherSnedecor, ContinuousCDF}`, ...).
//!
//! - log gamma and erfc: libm (musl);
//! - digamma: recurrence up to x >= 10, then the asymptotic series to the x^-14 term;
//! - regularized incomplete beta: continued fraction (modified Lentz), the symmetric form above (a+1)/(a+b+2);
//! - regularized incomplete gamma: series below a+1, continued fraction above (each tail computed directly);
//! - normal quantile: Wichura's AS 241 (PPND16, relative accuracy about 1e-16);
//! - t and F quantiles: bisection on the beta argument in log space (they are rarely called).
#![allow(clippy::excessive_precision)]

pub mod function {
    pub mod gamma {
        /// ln Γ(x)
        pub fn ln_gamma(x: f64) -> f64 {
            libm::lgamma(x)
        }

        /// ψ(x), the derivative of ln Γ
        pub fn digamma(x: f64) -> f64 {
            if x.is_nan() || x == f64::NEG_INFINITY {
                return f64::NAN;
            }
            if x <= 0.0 && x == x.floor() {
                return f64::NAN;
            }
            if x < 0.0 {
                // reflection: ψ(1 - x) - ψ(x) = π cot(πx)
                let pi = std::f64::consts::PI;
                return digamma(1.0 - x) - pi / (pi * x).tan();
            }
            let (mut x, mut r) = (x, 0.0);
            while x < 10.0 {
                r -= 1.0 / x;
                x += 1.0;
            }
            let f = 1.0 / (x * x);
            // Bernoulli terms B_2n / (2n x^2n), n = 1..7
            let s = f * (1.0 / 12.0 - f * (1.0 / 120.0 - f * (1.0 / 252.0 - f * (1.0 / 240.0 - f * (1.0 / 132.0 - f * (691.0 / 32760.0 - f * (1.0 / 12.0)))))));
            r + x.ln() - 0.5 / x - s
        }

        const EPS: f64 = f64::EPSILON;
        const TINY: f64 = 1e-300;
        const MAXIT: usize = 100_000;

        /// e^-x x^a / Γ(a), the factor both tails share
        fn front(a: f64, x: f64) -> f64 {
            (a * x.ln() - x - ln_gamma(a)).exp()
        }

        /// P(a, x) by its series (x < a + 1)
        fn p_series(a: f64, x: f64) -> f64 {
            let (mut ap, mut del) = (a, 1.0 / a);
            let mut sum = del;
            for _ in 0..MAXIT {
                ap += 1.0;
                del *= x / ap;
                sum += del;
                if del.abs() < sum.abs() * EPS {
                    break;
                }
            }
            sum * front(a, x)
        }

        /// Q(a, x) by its continued fraction (x >= a + 1)
        fn q_cf(a: f64, x: f64) -> f64 {
            let mut b = x + 1.0 - a;
            let mut c = 1.0 / TINY;
            let mut d = 1.0 / b;
            let mut h = d;
            for i in 1..MAXIT {
                let an = -(i as f64) * (i as f64 - a);
                b += 2.0;
                d = an * d + b;
                if d.abs() < TINY {
                    d = TINY;
                }
                c = b + an / c;
                if c.abs() < TINY {
                    c = TINY;
                }
                d = 1.0 / d;
                let del = d * c;
                h *= del;
                if (del - 1.0).abs() < EPS {
                    break;
                }
            }
            front(a, x) * h
        }

        /// the lower regularized incomplete gamma P(a, x)
        pub fn gamma_lr(a: f64, x: f64) -> f64 {
            if x.is_nan() || a.is_nan() || a <= 0.0 {
                return f64::NAN;
            }
            if x <= 0.0 {
                return 0.0;
            }
            if x == f64::INFINITY {
                return 1.0;
            }
            if x < a + 1.0 { p_series(a, x) } else { 1.0 - q_cf(a, x) }
        }

        /// the upper regularized incomplete gamma Q(a, x) = 1 - P(a, x)
        pub fn gamma_ur(a: f64, x: f64) -> f64 {
            if x.is_nan() || a.is_nan() || a <= 0.0 {
                return f64::NAN;
            }
            if x <= 0.0 {
                return 1.0;
            }
            if x == f64::INFINITY {
                return 0.0;
            }
            if x < a + 1.0 { 1.0 - p_series(a, x) } else { q_cf(a, x) }
        }
    }

    pub mod beta {
        use super::gamma::ln_gamma;

        const HALF_LN_2PI: f64 = 0.918_938_533_204_672_741_78;

        /// the Stirling remainder ln Γ(x) - [(x - 1/2) ln x - x + ln √(2π)]
        fn stirerr(x: f64) -> f64 {
            if x < 10.0 {
                return ln_gamma(x) - ((x - 0.5) * x.ln() - x + HALF_LN_2PI);
            }
            let f = 1.0 / (x * x);
            (1.0 / 12.0 - f * (1.0 / 360.0 - f * (1.0 / 1260.0 - f * (1.0 / 1680.0 - f * (1.0 / 1188.0 - f * (691.0 / 360360.0)))))) / x
        }

        /// ln(1 + t) - t without cancellation
        fn log1pmx(t: f64) -> f64 {
            if t.abs() > 0.25 {
                return t.ln_1p() - t;
            }
            // -t^2/2 + t^3/3 - ...
            let (mut term, mut sum) = (t * t, 0.0);
            for k in 2..200 {
                let add = term / k as f64;
                sum += if k % 2 == 0 { -add } else { add };
                if add.abs() < 1e-17 * sum.abs() {
                    break;
                }
                term *= t;
            }
            sum
        }

        /// ln(u / s) for u = s - v, kept precise when v is the small part
        fn ln_share(u: f64, v: f64, s: f64) -> f64 {
            if v < u { (-v / s).ln_1p() } else { (u / s).ln() }
        }

        /// ln B(a, b); for large a + b by the Stirling form (no difference of large log gammas)
        pub fn ln_beta(a: f64, b: f64) -> f64 {
            let s = a + b;
            if s < 20.0 {
                return ln_gamma(a) + ln_gamma(b) - ln_gamma(s);
            }
            HALF_LN_2PI - 0.5 * s.ln() + (a - 0.5) * ln_share(a, b, s) + (b - 0.5) * ln_share(b, a, s) + stirerr(a) + stirerr(b) - stirerr(s)
        }

        /// x^a (1 - x)^b / B(a, b); for large a + b around x = a / (a + b) without the cancellation of large terms (Temme's form)
        fn front(a: f64, b: f64, x: f64) -> f64 {
            let s = a + b;
            if s < 20.0 {
                return (a * x.ln() + b * (-x).ln_1p() - ln_beta(a, b)).exp();
            }
            let (p, q) = (a / s, b / s);
            let d = x - p;
            let e = a * log1pmx(d / p) + b * log1pmx(-d / q) + 0.5 * (a * q).ln() - HALF_LN_2PI - (stirerr(a) + stirerr(b) - stirerr(s));
            e.exp()
        }

        /// the continued fraction of I_x(a, b) (modified Lentz)
        fn cf(a: f64, b: f64, x: f64) -> f64 {
            const EPS: f64 = f64::EPSILON;
            const TINY: f64 = 1e-300;
            let (qab, qap, qam) = (a + b, a + 1.0, a - 1.0);
            let mut c = 1.0;
            let mut d = 1.0 - qab * x / qap;
            if d.abs() < TINY {
                d = TINY;
            }
            d = 1.0 / d;
            let mut h = d;
            for m in 1..100_000 {
                let m = m as f64;
                let m2 = 2.0 * m;
                let aa = m * (b - m) * x / ((qam + m2) * (a + m2));
                d = 1.0 + aa * d;
                if d.abs() < TINY {
                    d = TINY;
                }
                c = 1.0 + aa / c;
                if c.abs() < TINY {
                    c = TINY;
                }
                d = 1.0 / d;
                h *= d * c;
                let aa = -(a + m) * (qab + m) * x / ((a + m2) * (qap + m2));
                d = 1.0 + aa * d;
                if d.abs() < TINY {
                    d = TINY;
                }
                c = 1.0 + aa / c;
                if c.abs() < TINY {
                    c = TINY;
                }
                d = 1.0 / d;
                let del = d * c;
                h *= del;
                if (del - 1.0).abs() < EPS {
                    break;
                }
            }
            h
        }

        /// The masses of Beta(a, b) on `n` equal bins of [0, 1]: from the bin of the mean outwards, each side stopped at the first
        /// bin edge whose tail (I_x(a, b) to the left, 1 - I_x(a, b) to the right, both taken without cancellation) is below `tail`;
        /// that tail goes to the bin next to the edge, the bins beyond get 0. A concentrated Beta (many reads) takes a few
        /// evaluations instead of `n`.
        pub fn beta_bin_masses(a: f64, b: f64, n: usize, tail: f64) -> Vec<f64> {
            let mut m = vec![0.0; n];
            if n == 0 || !(a > 0.0 && b > 0.0) {
                return m;
            }
            let nf = n as f64;
            // the CDF at the bin edges lo..=hi; outside them only the tails
            let mut c = vec![0.0; n + 1];
            c[n] = 1.0;
            let k0 = ((a / (a + b) * nf).floor() as usize).min(n - 1);
            let mut lo = k0;
            while lo > 0 {
                c[lo] = beta_reg(a, b, lo as f64 / nf);
                if c[lo] < tail {
                    break;
                }
                lo -= 1;
            }
            let mut hi = k0 + 1;
            while hi < n {
                let u = beta_reg(b, a, 1.0 - hi as f64 / nf);
                c[hi] = 1.0 - u;
                if u < tail {
                    break;
                }
                hi += 1;
            }
            for i in lo..hi {
                m[i] = (c[i + 1] - c[i]).max(0.0);
            }
            if lo > 0 {
                m[lo - 1] = c[lo];
            }
            if hi < n {
                m[hi] = 1.0 - c[hi];
            }
            m
        }

        /// the regularized incomplete beta I_x(a, b)
        pub fn beta_reg(a: f64, b: f64, x: f64) -> f64 {
            if a.is_nan() || b.is_nan() || x.is_nan() || a <= 0.0 || b <= 0.0 {
                return f64::NAN;
            }
            if x <= 0.0 {
                return 0.0;
            }
            if x >= 1.0 {
                return 1.0;
            }
            let front = front(a, b, x);
            if x < (a + 1.0) / (a + b + 2.0) {
                front * cf(a, b, x) / a
            } else {
                1.0 - front * cf(b, a, 1.0 - x) / b
            }
        }
    }

    pub mod erf {
        /// the complementary error function
        pub fn erfc(x: f64) -> f64 {
            libm::erfc(x)
        }
        pub fn erf(x: f64) -> f64 {
            libm::erf(x)
        }
    }
}

pub mod distribution {
    use crate::function::beta::{beta_reg, ln_beta};
    use crate::function::erf::erfc;
    use crate::function::gamma::{gamma_lr, gamma_ur};
    use std::f64::consts::SQRT_2;

    /// a parameter out of its range
    #[derive(Clone, Debug, PartialEq)]
    pub struct StatsError(pub String);
    impl std::fmt::Display for StatsError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(&self.0)
        }
    }
    impl std::error::Error for StatsError {}

    pub trait ContinuousCDF {
        fn cdf(&self, x: f64) -> f64;
        /// 1 - cdf, computed without the cancellation
        fn sf(&self, x: f64) -> f64;
        fn inverse_cdf(&self, p: f64) -> f64;
    }

    /// Wichura AS 241 (PPND16): the standard normal quantile
    fn ndtri(p: f64) -> f64 {
        if p.is_nan() || !(0.0..=1.0).contains(&p) {
            return f64::NAN;
        }
        if p == 0.0 {
            return f64::NEG_INFINITY;
        }
        if p == 1.0 {
            return f64::INFINITY;
        }
        let q = p - 0.5;
        if q.abs() <= 0.425 {
            let r = 0.180625 - q * q;
            let num = ((((((2.509_080_928_730_122_672_7e3 * r + 3.343_057_558_358_812_810_5e4) * r + 6.726_577_092_700_870_085_3e4) * r + 4.592_195_393_154_987_145_7e4) * r
                + 1.373_169_376_550_946_112_5e4)
                * r
                + 1.971_590_950_306_551_442_7e3)
                * r
                + 1.331_416_678_917_843_774_5e2)
                * r
                + 3.387_132_872_796_366_608_0;
            let den = ((((((5.226_495_278_852_854_561_0e3 * r + 2.872_908_573_572_194_267_4e4) * r + 3.930_789_580_009_271_061_0e4) * r + 2.121_379_430_158_659_586_7e4) * r
                + 5.394_196_021_424_751_107_7e3)
                * r
                + 6.871_870_074_920_579_083_0e2)
                * r
                + 4.231_333_070_160_091_125_2e1)
                * r
                + 1.0;
            return q * num / den;
        }
        let mut r = if q < 0.0 { p } else { 1.0 - p };
        r = (-r.ln()).sqrt();
        let v = if r <= 5.0 {
            let r = r - 1.6;
            let num = ((((((7.745_450_142_783_414_076_4e-4 * r + 2.272_384_498_926_918_458_33e-2) * r + 2.417_807_251_774_506_117_7e-1) * r + 1.270_458_252_452_368_382_58) * r
                + 3.647_848_324_763_204_605_04)
                * r
                + 5.769_497_221_460_691_405_5)
                * r
                + 4.630_337_846_156_545_295_9)
                * r
                + 1.423_437_110_749_683_577_34;
            let den = ((((((1.050_750_071_644_416_843_24e-9 * r + 5.475_938_084_995_344_946e-4) * r + 1.519_866_656_361_645_719_66e-2) * r + 1.481_039_764_274_800_745_9e-1) * r
                + 6.897_673_349_851_000_045_5e-1)
                * r
                + 1.676_384_830_183_803_849_4)
                * r
                + 2.053_191_626_637_758_821_87)
                * r
                + 1.0;
            num / den
        } else {
            let r = r - 5.0;
            let num = ((((((2.010_334_399_292_288_132_65e-7 * r + 2.711_555_568_743_487_578_15e-5) * r + 1.242_660_947_388_078_438_6e-3) * r + 2.653_218_952_657_612_309_3e-2) * r
                + 2.965_605_718_285_048_912_3e-1)
                * r
                + 1.784_826_539_917_291_335_8)
                * r
                + 5.463_784_911_164_114_369_9)
                * r
                + 6.657_904_643_501_103_777_2;
            let den = ((((((2.044_263_103_389_939_785_64e-15 * r + 1.421_511_758_316_445_888_7e-7) * r + 1.846_318_317_510_054_681_8e-5) * r + 7.868_691_311_456_132_591e-4) * r
                + 1.487_536_129_085_061_485_25e-2)
                * r
                + 1.369_298_809_227_358_053_1e-1)
                * r
                + 5.998_322_065_558_879_376_9e-1)
                * r
                + 1.0;
            num / den
        };
        if q < 0.0 { -v } else { v }
    }

    /// the root of a function increasing over [lo, hi] (bisection to the last bit)
    fn bisect(mut lo: f64, mut hi: f64, f: impl Fn(f64) -> f64) -> f64 {
        for _ in 0..2000 {
            let mid = 0.5 * (lo + hi);
            if mid <= lo || mid >= hi {
                break;
            }
            if f(mid) < 0.0 {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        0.5 * (lo + hi)
    }

    /// the y in (0, 1) with I_y(a, b) = p, searched over ln y (small y keep their precision)
    fn inv_beta_reg_log(a: f64, b: f64, p: f64) -> f64 {
        bisect(-745.0, 0.0, |u| beta_reg(a, b, u.exp()) - p).exp()
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Normal {
        mean: f64,
        sd: f64,
    }
    impl Normal {
        pub fn new(mean: f64, sd: f64) -> Result<Normal, StatsError> {
            if mean.is_nan() || sd.is_nan() || sd <= 0.0 {
                return Err(StatsError(format!("normal: mean {mean}, sd {sd}")));
            }
            Ok(Normal { mean, sd })
        }
    }
    impl ContinuousCDF for Normal {
        fn cdf(&self, x: f64) -> f64 {
            0.5 * erfc(-(x - self.mean) / (self.sd * SQRT_2))
        }
        fn sf(&self, x: f64) -> f64 {
            0.5 * erfc((x - self.mean) / (self.sd * SQRT_2))
        }
        fn inverse_cdf(&self, p: f64) -> f64 {
            self.mean + self.sd * ndtri(p)
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct StudentsT {
        loc: f64,
        scale: f64,
        df: f64,
    }
    impl StudentsT {
        pub fn new(loc: f64, scale: f64, df: f64) -> Result<StudentsT, StatsError> {
            if loc.is_nan() || scale.is_nan() || df.is_nan() || scale <= 0.0 || df <= 0.0 {
                return Err(StatsError(format!("Student t: location {loc}, scale {scale}, df {df}")));
            }
            Ok(StudentsT { loc, scale, df })
        }
        /// P(T > t) for t >= 0 of the standard t (the beta form, no cancellation)
        fn upper(&self, t: f64) -> f64 {
            if self.df.is_infinite() {
                return 0.5 * erfc(t / SQRT_2);
            }
            let x = self.df / (self.df + t * t);
            0.5 * beta_reg(0.5 * self.df, 0.5, x)
        }
    }
    impl ContinuousCDF for StudentsT {
        fn cdf(&self, x: f64) -> f64 {
            let t = (x - self.loc) / self.scale;
            if t.is_nan() {
                return f64::NAN;
            }
            if t <= 0.0 { self.upper(-t) } else { 1.0 - self.upper(t) }
        }
        fn sf(&self, x: f64) -> f64 {
            let t = (x - self.loc) / self.scale;
            if t.is_nan() {
                return f64::NAN;
            }
            if t >= 0.0 { self.upper(t) } else { 1.0 - self.upper(-t) }
        }
        fn inverse_cdf(&self, p: f64) -> f64 {
            if p.is_nan() || !(0.0..=1.0).contains(&p) {
                return f64::NAN;
            }
            if p == 0.0 {
                return f64::NEG_INFINITY;
            }
            if p == 1.0 {
                return f64::INFINITY;
            }
            if p == 0.5 {
                return self.loc;
            }
            if self.df.is_infinite() {
                return self.loc + self.scale * ndtri(p);
            }
            let tail = p.min(1.0 - p);
            let nu = self.df;
            // far tails: y = nu / (nu + t^2) from 0.5 I_y(nu/2, 1/2) = tail; near the centre: w = 1 - y from I_w(1/2, nu/2) = 1 - 2 tail
            let t = if tail < 0.25 {
                let y = inv_beta_reg_log(0.5 * nu, 0.5, 2.0 * tail);
                (nu * (1.0 - y) / y).sqrt()
            } else {
                let w = inv_beta_reg_log(0.5, 0.5 * nu, 1.0 - 2.0 * tail);
                (nu * w / (1.0 - w)).sqrt()
            };
            self.loc + self.scale * if p < 0.5 { -t } else { t }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct ChiSquared {
        k: f64,
    }
    impl ChiSquared {
        pub fn new(k: f64) -> Result<ChiSquared, StatsError> {
            if k.is_nan() || k <= 0.0 {
                return Err(StatsError(format!("chi-squared: df {k}")));
            }
            Ok(ChiSquared { k })
        }
    }
    impl ContinuousCDF for ChiSquared {
        fn cdf(&self, x: f64) -> f64 {
            if x.is_nan() {
                return f64::NAN;
            }
            gamma_lr(0.5 * self.k, 0.5 * x.max(0.0))
        }
        fn sf(&self, x: f64) -> f64 {
            if x.is_nan() {
                return f64::NAN;
            }
            gamma_ur(0.5 * self.k, 0.5 * x.max(0.0))
        }
        fn inverse_cdf(&self, p: f64) -> f64 {
            if p.is_nan() || !(0.0..=1.0).contains(&p) {
                return f64::NAN;
            }
            if p == 0.0 {
                return 0.0;
            }
            if p == 1.0 {
                return f64::INFINITY;
            }
            let a = 0.5 * self.k;
            2.0 * bisect(-745.0, 709.0, |u| if p < 0.5 { gamma_lr(a, u.exp()) - p } else { (1.0 - p) - gamma_ur(a, u.exp()) }).exp()
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct FisherSnedecor {
        d1: f64,
        d2: f64,
    }
    impl FisherSnedecor {
        pub fn new(d1: f64, d2: f64) -> Result<FisherSnedecor, StatsError> {
            if d1.is_nan() || d2.is_nan() || d1 <= 0.0 || d2 <= 0.0 {
                return Err(StatsError(format!("F: df {d1}, {d2}")));
            }
            Ok(FisherSnedecor { d1, d2 })
        }
    }
    impl ContinuousCDF for FisherSnedecor {
        fn cdf(&self, x: f64) -> f64 {
            if x.is_nan() {
                return f64::NAN;
            }
            if x <= 0.0 {
                return 0.0;
            }
            let (d1, d2) = (self.d1, self.d2);
            beta_reg(0.5 * d1, 0.5 * d2, d1 * x / (d1 * x + d2))
        }
        fn sf(&self, x: f64) -> f64 {
            if x.is_nan() {
                return f64::NAN;
            }
            if x <= 0.0 {
                return 1.0;
            }
            let (d1, d2) = (self.d1, self.d2);
            beta_reg(0.5 * d2, 0.5 * d1, d2 / (d2 + d1 * x))
        }
        fn inverse_cdf(&self, p: f64) -> f64 {
            if p.is_nan() || !(0.0..=1.0).contains(&p) {
                return f64::NAN;
            }
            if p == 0.0 {
                return 0.0;
            }
            if p == 1.0 {
                return f64::INFINITY;
            }
            let (d1, d2) = (self.d1, self.d2);
            if p <= 0.5 {
                // y = d1 x / (d1 x + d2): I_y(d1/2, d2/2) = p
                let y = inv_beta_reg_log(0.5 * d1, 0.5 * d2, p);
                d2 * y / (d1 * (1.0 - y))
            } else {
                // z = d2 / (d2 + d1 x): I_z(d2/2, d1/2) = 1 - p
                let z = inv_beta_reg_log(0.5 * d2, 0.5 * d1, 1.0 - p);
                d2 * (1.0 - z) / (d1 * z)
            }
        }
    }

    /// the t density (kept for callers that need it with the cdf)
    pub fn t_pdf(t: f64, df: f64) -> f64 {
        (-(0.5 * (df + 1.0)) * (t * t / df).ln_1p() - 0.5 * df.ln() - ln_beta(0.5 * df, 0.5)).exp()
    }
}

#[cfg(test)]
mod tests {
    use super::distribution::*;
    use super::function::*;
    use statrs::distribution::ContinuousCDF as _;

    thread_local!(static BAD: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) });
    fn close(a: f64, b: f64, rel: f64, what: &str) {
        let ok = (a.is_nan() && b.is_nan()) || a == b || (a - b).abs() <= rel * a.abs().max(b.abs()) + 1e-14;
        if !ok {
            BAD.with(|v| v.borrow_mut().push(format!("{what}: ours {a:e}, statrs {b:e} (relative {:.1e})", (a - b).abs() / a.abs().max(b.abs()))));
        }
    }
    fn report() {
        let bad = BAD.with(|v| v.take());
        assert!(bad.is_empty(), "{} differ:
{}", bad.len(), bad.join("
"));
    }

    #[test]
    fn functions_match_statrs() {
        for &x in &[1e-8, 0.001, 0.1, 0.5, 1.0, 1.5, 2.0, 3.7, 9.99, 10.0, 25.0, 100.0, 1e4, 1e7] {
            close(gamma::ln_gamma(x), statrs::function::gamma::ln_gamma(x), 1e-8, &format!("ln_gamma {x}"));
            close(gamma::digamma(x), statrs::function::gamma::digamma(x), 1e-8, &format!("digamma {x}"));
        }
        for &x in &[-6.0, -1.0, -0.1, 0.0, 0.3, 1.0, 2.5, 6.0, 26.0] {
            close(erf::erfc(x), statrs::function::erf::erfc(x), 1e-8, &format!("erfc {x}"));
        }
        for &a in &[0.5, 1.0, 2.5, 30.0, 500.0, 5e4] {
            for &b in &[0.5, 1.0, 7.0, 400.0] {
                close(beta::ln_beta(a, b), statrs::function::beta::ln_beta(a, b), 1e-8, &format!("ln_beta {a} {b}"));
                for &x in &[1e-9, 0.01, 0.3, 0.5, 0.9, 0.999999] {
                    close(beta::beta_reg(a, b, x), statrs::function::beta::beta_reg(a, b, x), 1e-8, &format!("beta_reg {a} {b} {x}"));
                }
            }
            for &x in &[1e-6, 0.1, 1.0, a, 3.0 * a, a + 10.0 * a.sqrt()] {
                close(gamma::gamma_lr(a, x), statrs::function::gamma::gamma_lr(a, x), 1e-8, &format!("gamma_lr {a} {x}"));
                close(gamma::gamma_ur(a, x), statrs::function::gamma::gamma_ur(a, x), 1e-8, &format!("gamma_ur {a} {x}"));
            }
        }
        report();
    }

    #[test]
    fn distributions_match_statrs() {
        let n = Normal::new(0.0, 1.0).unwrap();
        let sn = statrs::distribution::Normal::new(0.0, 1.0).unwrap();
        for &x in &[-38.0, -8.0, -2.0, -0.3, 0.0, 1.0, 5.0, 9.0] {
            close(n.cdf(x), sn.cdf(x), 1e-8, &format!("normal cdf {x}"));
            close(n.sf(x), sn.sf(x), 1e-8, &format!("normal sf {x}"));
        }
        for &p in &[1e-300, 1e-20, 1e-5, 0.01, 0.025, 0.3, 0.5, 0.7, 0.975, 0.999999] {
            close(n.inverse_cdf(p), sn.inverse_cdf(p), 1e-8, &format!("normal quantile {p}"));
        }
        for &df in &[1.0, 2.5, 4.0, 30.0, 1000.0, 1e6] {
            let t = StudentsT::new(0.0, 1.0, df).unwrap();
            let st = statrs::distribution::StudentsT::new(0.0, 1.0, df).unwrap();
            for &x in &[-50.0, -3.0, -0.5, 0.0, 0.7, 2.0, 12.0] {
                close(t.cdf(x), st.cdf(x), 1e-8, &format!("t({df}) cdf {x}"));
                close(t.sf(x), st.sf(x), 1e-8, &format!("t({df}) sf {x}"));
            }
            for &p in &[1e-10, 0.01, 0.2, 0.5, 0.8, 0.975] {
                let q = t.inverse_cdf(p);
                // statrs' own quantile is poor for large df or far tails: there the round trip is the check
                if df <= 30.0 && p >= 0.01 {
                    close(q, st.inverse_cdf(p), 1e-8, &format!("t({df}) quantile {p}"));
                }
                if p > 0.5 { close(t.sf(q), 1.0 - p, 1e-10, &format!("t({df}) sf(quantile {p})")) } else { close(t.cdf(q), p, 1e-10, &format!("t({df}) cdf(quantile {p})")) }
            }
            let c = ChiSquared::new(df).unwrap();
            let sc = statrs::distribution::ChiSquared::new(df).unwrap();
            for &x in &[1e-4, 0.5, df, 3.0 * df + 10.0] {
                close(c.cdf(x), sc.cdf(x), 1e-8, &format!("chisq({df}) cdf {x}"));
                close(c.sf(x), sc.sf(x), 1e-8, &format!("chisq({df}) sf {x}"));
            }
            for &d2 in &[1.0, 5.0, 60.0, 5000.0] {
                let f = FisherSnedecor::new(df, d2).unwrap();
                let sf = statrs::distribution::FisherSnedecor::new(df, d2).unwrap();
                for &x in &[1e-3, 0.5, 1.0, 3.0, 40.0] {
                    close(f.cdf(x), sf.cdf(x), 1e-8, &format!("F({df},{d2}) cdf {x}"));
                    close(f.sf(x), sf.sf(x), 1e-8, &format!("F({df},{d2}) sf {x}"));
                }
                for &p in &[0.05, 0.5, 0.99] {
                    let q = f.inverse_cdf(p);
                    if df <= 30.0 && d2 <= 60.0 {
                        close(q, sf.inverse_cdf(p), 1e-8, &format!("F({df},{d2}) quantile {p}"));
                    }
                    if p > 0.5 { close(f.sf(q), 1.0 - p, 1e-10, &format!("F({df},{d2}) sf(quantile {p})")) } else { close(f.cdf(q), p, 1e-10, &format!("F({df},{d2}) cdf(quantile {p})")) }
                }
            }
        }
        // exact: the t with 1 df is the Cauchy distribution
        let c = StudentsT::new(0.0, 1.0, 1.0).unwrap();
        for &p in &[1e-10, 0.01, 0.3] {
            close(c.inverse_cdf(p), -1.0 / (std::f64::consts::PI * p).tan(), 1e-12, &format!("Cauchy quantile {p}"));
        }
        report();
        assert!(Normal::new(0.0, 0.0).is_err() && StudentsT::new(0.0, 1.0, 0.0).is_err() && ChiSquared::new(-1.0).is_err() && FisherSnedecor::new(1.0, 0.0).is_err());
    }
}
