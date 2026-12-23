//! [empirical null] The local fdr of a test whose labels cannot be permuted. Under the null of an interaction the design's main effects
//! remain, so no relabelling of the samples draws from it (a balanced relabelling turns the main effects into the spread inside the
//! groups, and a test refitted on it is too quiet). Most units of such a test are null, so the null is read from the real p values
//! themselves (Efron 2004, central matching): every unit's two-sided p as |z|; over the bulk (p >= `BULK_P`) the histogram of |z| is fitted
//! by a Poisson regression ln f = a + b z^2, a half-normal of width sigma0 = (-1 / 2b)^1/2 holding the share pi0 (<= 1) of the units. Per
//! score bin (as the permutation posterior, `Lfdr`) the null count is N pi0 P0(bin); runs, pooling and the cap <= 1 as there.
//! The posterior is over every unit with a p, not over a |dPSI| rule's units: the rule keeps a unit by its effect over its error, so the
//! kept units hold no bulk. The call rule reads the effects apart, as it does with the permutation posterior.
//! `Err` (the caller falls back to its BH) when the bulk is too small or the fit is implausible.
use crate::{Lfdr, Unit, NLP_BIN, NLP_BINS};
use he_math::distribution::{ContinuousCDF, Normal};

/// p values at or above this are the bulk the null is fitted on (|z| <= 1.645)
pub const BULK_P: f64 = 0.1;
/// width of the |z| bins of the fit
const Z_BIN: f64 = 0.05;
/// least units in the bulk
pub const MIN_BULK: usize = 500;
/// plausible null widths; outside them the bulk is no null
pub const SIGMA0: (f64, f64) = (0.6, 1.6);
/// least share of null units: below it the bulk is not mostly null
pub const MIN_PI0: f64 = 0.8;

/// The fitted null of one family.
#[derive(Clone, Copy, Debug)]
pub struct Null {
    pub sigma0: f64,
    pub pi0: f64,
    /// units with a p, and of them in the bulk
    pub n: usize,
    pub bulk: usize,
}

fn z_of(p: f64) -> f64 {
    let s = Normal::new(0.0, 1.0).expect("the standard normal");
    if p >= 1.0 { 0.0 } else { -s.inverse_cdf(p / 2.0) }
}

/// P0(p <= t) under the null of width `sigma0`
fn p0_below(t: f64, sigma0: f64) -> f64 {
    if t >= 1.0 {
        return 1.0;
    }
    if t <= 0.0 {
        return 0.0;
    }
    2.0 * Normal::new(0.0, sigma0).expect("a positive width").sf(z_of(t))
}

/// The null of the units' p (`Unit::rank_value`): the Poisson fit of the bulk's |z| histogram
pub fn fit(real: &[Unit]) -> Result<Null, String> {
    let z: Vec<f64> = real.iter().map(|u| u.rank_value()).filter(|p| p.is_finite() && *p > 0.0).map(z_of).collect();
    let c = z_of(BULK_P);
    let k = (c / Z_BIN).ceil() as usize;
    let mut y = vec![0f64; k];
    for &v in z.iter().filter(|&&v| v < c) {
        y[((v / Z_BIN) as usize).min(k - 1)] += 1.0;
    }
    let bulk = y.iter().sum::<f64>() as usize;
    if bulk < MIN_BULK {
        return Err(format!("{bulk} units in the bulk (p >= {BULK_P}), fewer than {MIN_BULK}"));
    }
    // bins [j w, min((j + 1) w, c)): their widths and the z^2 of their middles
    let (w, x): (Vec<f64>, Vec<f64>) = (0..k)
        .map(|j| {
            let (lo, hi) = (j as f64 * Z_BIN, ((j + 1) as f64 * Z_BIN).min(c));
            (hi - lo, (0.5 * (lo + hi)).powi(2))
        })
        .unzip();
    // Poisson IRLS of y ~ w exp(a + b x)
    let (mut a, mut b) = ((bulk as f64 / c).ln(), -0.5);
    for _ in 0..100 {
        let mu: Vec<f64> = (0..k).map(|j| w[j] * (a + b * x[j]).exp()).collect();
        let (mut s00, mut s01, mut s11, mut g0, mut g1) = (0.0, 0.0, 0.0, 0.0, 0.0);
        for j in 0..k {
            let r = y[j] - mu[j];
            (s00, s01, s11) = (s00 + mu[j], s01 + mu[j] * x[j], s11 + mu[j] * x[j] * x[j]);
            (g0, g1) = (g0 + r, g1 + r * x[j]);
        }
        let det = s00 * s11 - s01 * s01;
        if !(det > 0.0) {
            return Err("the bulk fit is singular".into());
        }
        let (da, db) = ((s11 * g0 - s01 * g1) / det, (s00 * g1 - s01 * g0) / det);
        (a, b) = (a + da, b + db);
        if da.abs() < 1e-10 && db.abs() < 1e-10 {
            break;
        }
    }
    if !(b < 0.0) {
        return Err(format!("the bulk does not fall off (b = {b:.3})"));
    }
    let sigma0 = (-0.5 / b).sqrt();
    let pi0 = (a.exp() * sigma0 / (z.len() as f64 * (2.0 / std::f64::consts::PI).sqrt())).min(1.0);
    let null = Null { sigma0, pi0, n: z.len(), bulk };
    if sigma0 < SIGMA0.0 || sigma0 > SIGMA0.1 {
        return Err(format!("null width {sigma0:.3} outside {:?}", SIGMA0));
    }
    if pi0 < MIN_PI0 {
        return Err(format!("null share {pi0:.3} below {MIN_PI0}"));
    }
    Ok(null)
}

/// The posterior of the units under their fitted null (`fit`), bins as the permutation posterior's
pub fn lfdr(real: &[Unit]) -> Result<(Lfdr, Null), String> {
    let null = fit(real)?;
    let top = NLP_BINS;
    let nb = top as usize + 1;
    let mut r = vec![0u32; nb];
    for p in real.iter().map(|u| u.rank_value()).filter(|p| p.is_finite()) {
        r[crate::nlp_bin(p) as usize] += 1;
    }
    // bin b holds -log10 p in [b, b + 1) x NLP_BIN; the last one everything beyond
    let edge = |b: usize| 10f64.powf(-(b as f64) * NLP_BIN);
    let scale = null.n as f64 * null.pi0;
    let n: Vec<f64> = (0..nb)
        .map(|b| {
            let hi = edge(b);
            let lo = if b == nb - 1 { 0.0 } else { edge(b + 1) };
            scale * (p0_below(hi, null.sigma0) - p0_below(lo, null.sigma0))
        })
        .collect();
    let l = Lfdr::from_counts(r, n, top).ok_or("no unit with a p")?;
    Ok((l, null))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a uniform null (sigma0 1, pi0 1) is found from its own p values, and its lfdr is about 1 everywhere
    #[test]
    fn uniform_p_are_all_null() {
        let n = 20000;
        let real: Vec<Unit> = (0..n).map(|i| Unit::new((i as f64 + 0.5) / n as f64, f64::NAN, 0.0, 0.0, 0.0)).collect();
        let f = fit(&real).unwrap();
        assert!((f.sigma0 - 1.0).abs() < 0.02 && f.pi0 > 0.97, "{f:?}");
        let (l, _) = lfdr(&real).unwrap();
        assert!(l.at(0.001) > 0.9 && l.at(0.5) > 0.9);
    }
}
