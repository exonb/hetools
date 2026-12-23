//! Cook's distances for single-sample outliers (Love et al. 2014, "Methods: Cook's distance"). The variance in the Pearson
//! residual uses a dispersion that one outlying sample cannot inflate: per group (≥ MIN_REPS samples) the sample farthest from
//! the group median is set aside, the variance of the rest is corrected to be unbiased for normal data, the pooled variance gives
//! a moment dispersion, and that is never taken below the trend.

use std::collections::HashMap;

use crate::util::{median, Rng};

/// Groups smaller than this are not checked.
pub const MIN_REPS: usize = 3;

/// Variance of the group after removing the value farthest from the median (unscaled).
fn trimmed_var(v: &[f64]) -> f64 {
    let c = median(v);
    let drop = (0..v.len()).max_by(|&a, &b| (v[a] - c).abs().total_cmp(&(v[b] - c).abs())).unwrap_or(0);
    let rest: Vec<f64> = v.iter().enumerate().filter(|(k, _)| *k != drop).map(|(_, x)| *x).collect();
    let mean = rest.iter().sum::<f64>() / rest.len() as f64;
    rest.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (rest.len() - 1) as f64
}

/// Factors c_k with E[c_k · trimmed_var] = σ² for k normal values (seeded simulation, once per group size).
pub fn consistency(sizes: &[usize]) -> HashMap<usize, f64> {
    let mut out = HashMap::new();
    for &k in sizes {
        if k < MIN_REPS || out.contains_key(&k) {
            continue;
        }
        let mut rng = Rng::new(0xc00c_0000 + k as u64);
        let reps = 40_000;
        let mut s = 0.0;
        let mut v = vec![0.0; k];
        for _ in 0..reps {
            for x in v.iter_mut() {
                *x = rng.normal();
            }
            s += trimmed_var(&v);
        }
        out.insert(k, reps as f64 / s);
    }
    out
}

/// Outlier-resistant dispersion of one gene; NaN when no group has MIN_REPS samples.
pub fn robust_disp(y: &[f64], nf: &[f64], group: &[usize], levels: usize, c: &HashMap<usize, f64>, floor: f64) -> f64 {
    let norm: Vec<f64> = (0..y.len()).map(|j| y[j] / nf[j]).collect();
    let (mut ss, mut df, mut tot, mut cnt, mut inv_nf) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for g in 0..levels {
        let members: Vec<usize> = (0..y.len()).filter(|&j| group[j] == g).collect();
        if members.len() < MIN_REPS {
            continue;
        }
        let v: Vec<f64> = members.iter().map(|&j| norm[j]).collect();
        let d = (members.len() - 2) as f64;
        ss += c[&members.len()] * trimmed_var(&v) * d;
        df += d;
        for &j in &members {
            tot += norm[j];
            inv_nf += 1.0 / nf[j];
            cnt += 1.0;
        }
    }
    if df == 0.0 {
        return f64::NAN;
    }
    let mean = tot / cnt;
    if mean <= 0.0 {
        return floor;
    }
    let var = ss / df;
    let moment = (var - mean * inv_nf / cnt) / (mean * mean);
    moment.max(floor)
}

/// Cook's distance of every sample: squared Pearson residual / p × h / (1 − h)².
pub fn distances(y: &[f64], mu: &[f64], hat: &[f64], alpha: f64, p: usize) -> Vec<f64> {
    (0..y.len())
        .map(|j| {
            let r2 = (y[j] - mu[j]).powi(2) / (mu[j] + alpha * mu[j] * mu[j]);
            let h = hat[j];
            r2 / p as f64 * h / (1.0 - h).powi(2)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consistency_is_reasonable() {
        let c = consistency(&[3, 4, 10]);
        // dropping the extreme value shrinks the variance, more so for small groups
        assert!(c[&3] > c[&4] && c[&4] > c[&10] && c[&10] > 1.0, "{c:?}");
    }

    #[test]
    fn one_outlier_does_not_inflate() {
        let c = consistency(&[4]);
        let nf = [1.0; 8];
        let group = [0, 0, 0, 0, 1, 1, 1, 1];
        let clean = [100.0, 110.0, 95.0, 105.0, 98.0, 102.0, 107.0, 93.0];
        let mut dirty = clean;
        dirty[2] = 900.0;
        let a = robust_disp(&clean, &nf, &group, 2, &c, 1e-8);
        let b = robust_disp(&dirty, &nf, &group, 2, &c, 1e-8);
        assert!(b < a * 3.0 + 0.01, "{a} {b}");
    }
}
