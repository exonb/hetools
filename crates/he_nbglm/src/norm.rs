//! Sample normalisation: median-of-ratios size factors (Anders & Huber 2010) and, when average transcript lengths are given,
//! gene × sample normalisation factors (length offsets as in the tximport workflow).

use anyhow::{bail, Result};

use crate::util::median;

/// The log geometric mean of every gene of an n×m column-major matrix: NaN for a gene with a zero (or a non-finite count) in any
/// sample (it takes no part in the median of ratios).
pub fn log_geo_means(c: &[f64], n: usize, m: usize) -> Vec<f64> {
    (0..n)
        .map(|i| {
            let mut s = 0.0;
            for j in 0..m {
                let v = c[i + n * j];
                if !(v > 0.0 && v.is_finite()) {
                    return f64::NAN;
                }
                s += v.ln();
            }
            s / m as f64
        })
        .collect()
}

/// The median-of-ratios size factor of one sample's counts `y` against log geometric means (`log_geo_means` of a reference): the
/// genes with a geometric mean and a count above zero take part; NaN when none does.
pub fn size_factor_of(log_geo: &[f64], y: &[f64]) -> f64 {
    let r: Vec<f64> = log_geo.iter().zip(y).filter(|(g, v)| g.is_finite() && **v > 0.0 && v.is_finite()).map(|(g, v)| v.ln() - g).collect();
    if r.is_empty() {
        f64::NAN
    } else {
        median(&r).exp()
    }
}

/// Median-of-ratios size factors of an n×m column-major matrix (genes with a zero in any sample do not take part).
pub fn size_factors(c: &[f64], n: usize, m: usize) -> Result<Vec<f64>> {
    let geo = log_geo_means(c, n, m);
    if geo.iter().all(|g| !g.is_finite()) {
        bail!("size factors: every gene has a zero count in at least one sample");
    }
    Ok((0..m).map(|j| size_factor_of(&geo, &c[n * j..n * (j + 1)])).collect())
}

/// Size factors and the n×m normalisation factors (column-major). Without lengths every row equals the size factors. With
/// lengths, each gene's lengths are scaled to geometric mean 1, size factors are taken from the length-corrected counts, and the
/// product is scaled back to geometric mean 1 per gene, so normalised counts stay on the count scale.
pub fn factors(c: &[f64], len: Option<&[f64]>, n: usize, m: usize) -> Result<(Vec<f64>, Vec<f64>)> {
    let Some(len) = len else {
        let sf = size_factors(c, n, m)?;
        let mut nf = vec![0.0; n * m];
        for j in 0..m {
            nf[n * j..n * (j + 1)].fill(sf[j]);
        }
        return Ok((sf, nf));
    };
    if len.len() != n * m {
        bail!("transcript lengths: {} values for {} genes × {} samples", len.len(), n, m);
    }
    let mut rel = vec![1.0; n * m];
    for i in 0..n {
        let ok: Vec<f64> = (0..m).map(|j| len[i + n * j]).filter(|v| *v > 0.0 && v.is_finite()).collect();
        if ok.is_empty() {
            continue;
        }
        let g = (ok.iter().map(|v| v.ln()).sum::<f64>() / ok.len() as f64).exp();
        for j in 0..m {
            let v = len[i + n * j];
            rel[i + n * j] = if v > 0.0 && v.is_finite() { v / g } else { 1.0 };
        }
    }
    let corrected: Vec<f64> = c.iter().zip(&rel).map(|(a, b)| a / b).collect();
    let sf = size_factors(&corrected, n, m)?;
    let mut nf = vec![0.0; n * m];
    for i in 0..n {
        let lg = (0..m).map(|j| (rel[i + n * j] * sf[j]).ln()).sum::<f64>() / m as f64;
        for j in 0..m {
            nf[i + n * j] = rel[i + n * j] * sf[j] / lg.exp();
        }
    }
    Ok((sf, nf))
}

/// Normalisation factors given by the caller (n×m column-major, every value finite and above zero), used as they are; the size
/// factors returned are the per-sample geometric means of the factors over the genes.
pub fn given(nf: &[f64], n: usize, m: usize) -> Result<(Vec<f64>, Vec<f64>)> {
    if nf.len() != n * m {
        bail!("normalisation factors: {} values for {} genes × {} samples", nf.len(), n, m);
    }
    if nf.iter().any(|v| !(*v > 0.0 && v.is_finite())) {
        bail!("normalisation factors must be finite and above zero");
    }
    let sf = (0..m).map(|j| (nf[n * j..n * (j + 1)].iter().map(|v| v.ln()).sum::<f64>() / n.max(1) as f64).exp()).collect();
    Ok((sf, nf.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_factors_recover_depth() {
        // 3 samples at depth 1, 2, 4 of the same profile
        let base = [10.0, 50.0, 7.0, 300.0, 0.0];
        let n = base.len();
        let mut c = vec![0.0; n * 3];
        for (j, d) in [1.0, 2.0, 4.0].iter().enumerate() {
            for i in 0..n {
                c[i + n * j] = base[i] * d;
            }
        }
        let sf = size_factors(&c, n, 3).unwrap();
        let g = (sf.iter().map(|v| v.ln()).sum::<f64>() / 3.0).exp();
        assert!((sf[1] / sf[0] - 2.0).abs() < 1e-12 && (sf[2] / sf[0] - 4.0).abs() < 1e-12);
        assert!((g - 1.0).abs() < 1e-12);
    }
}
