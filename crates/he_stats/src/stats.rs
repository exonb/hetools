//! Statistics helpers shared by the views and the fusion.
use he_math::distribution::{ChiSquared, ContinuousCDF, StudentsT};

/// Benjamini-Hochberg adjusted p-values (input order kept). Non-finite inputs stay NaN and do
/// not count towards the number of tests.
pub fn bh(p: &[f64]) -> Vec<f64> {
    let idx: Vec<usize> = (0..p.len()).filter(|&i| p[i].is_finite()).collect();
    let n = idx.len();
    let mut out = vec![f64::NAN; p.len()];
    if n == 0 {
        return out;
    }
    let mut order = idx;
    order.sort_by(|&a, &b| p[b].partial_cmp(&p[a]).unwrap_or(std::cmp::Ordering::Equal));
    let mut cur = f64::INFINITY;
    for (rank, &i) in order.iter().enumerate() {
        let k = (n - rank) as f64;
        cur = cur.min(p[i] * n as f64 / k);
        out[i] = cur.min(1.0);
    }
    out
}

/// Upper tail of the chi-square distribution.
pub fn chisq_sf(x: f64, df: f64) -> f64 {
    if !(x > 0.0) {
        return 1.0;
    }
    ChiSquared::new(df).map(|d| d.sf(x)).unwrap_or(f64::NAN)
}

/// Cauchy combination (ACAT) of p-values with weights; non-finite p-values are skipped.
pub fn acat(p: &[f64], w: &[f64]) -> f64 {
    let pi = std::f64::consts::PI;
    let mut t = 0.0;
    let mut ws = 0.0;
    for (&p0, &wi) in p.iter().zip(w.iter()) {
        if !p0.is_finite() || wi <= 0.0 {
            continue;
        }
        let q = p0.clamp(1e-15, 0.99);
        // tan((0.5 - p) pi) ~ 1 / (p pi) for small p
        let v = if q < 1e-12 { 1.0 / (q * pi) } else { ((0.5 - q) * pi).tan() };
        t += wi * v;
        ws += wi;
    }
    if ws == 0.0 {
        return f64::NAN;
    }
    let t = t / ws;
    if t > 1e12 {
        return (1.0 / (t * pi)).clamp(0.0, 1.0);
    }
    (0.5 - t.atan() / pi).clamp(0.0, 1.0)
}

pub fn finite(v: &[f64]) -> Vec<f64> {
    v.iter().copied().filter(|x| x.is_finite()).collect()
}

pub fn mean(v: &[f64]) -> f64 {
    let f = finite(v);
    if f.is_empty() {
        f64::NAN
    } else {
        f.iter().sum::<f64>() / f.len() as f64
    }
}

/// Difference of the log-odds of two group PSI values, `logit(psi1) - logit(psi2)`: the log of the fold change of the
/// inclusion / exclusion ratio (what a two-isoform qPCR measures; ln 1.3 = 0.26 is a 30% change). `n1`, `n2` are the
/// group read totals: PSI is shrunk as (psi n + 0.5) / (n + 1) so that 0 and 1 stay finite; without read totals
/// (non-finite n) PSI is clipped to [0.005, 0.995].
pub fn dlogit(psi1: f64, n1: f64, psi2: f64, n2: f64) -> f64 {
    let lg = |p: f64, n: f64| {
        let q = if n.is_finite() && n > 0.0 { (p * n + 0.5) / (n + 1.0) } else { p.clamp(0.005, 0.995) };
        (q / (1.0 - q)).ln()
    };
    if psi1.is_finite() && psi2.is_finite() { lg(psi1, n1) - lg(psi2, n2) } else { f64::NAN }
}

/// Smallest |dPSI| that counting noise alone does not produce at two-sided level `z` (1.96 = 5%): the binomial standard
/// error of the difference of two group shares, `z sqrt(psi (1 - psi) (1/n1 + 1/n2))`, with `psi` the pooled share and
/// `n1`, `n2` the group read totals (inclusion + exclusion over the samples of the group). The inverse of the read floor
/// of the graph route [G-3d]; NaN without reads.
pub fn dpsi_resolvable(psi1: f64, n1: f64, psi2: f64, n2: f64, z: f64) -> f64 {
    if !(n1 > 0.0 && n2 > 0.0 && psi1.is_finite() && psi2.is_finite()) {
        return f64::NAN;
    }
    let p = (psi1 * n1 + psi2 * n2) / (n1 + n2);
    z * (p * (1.0 - p) * (1.0 / n1 + 1.0 / n2)).sqrt()
}

pub fn median(v: &[f64]) -> f64 {
    let mut f = finite(v);
    if f.is_empty() {
        return f64::NAN;
    }
    f.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = f.len();
    if n % 2 == 1 {
        f[n / 2]
    } else {
        0.5 * (f[n / 2 - 1] + f[n / 2])
    }
}

/// Welch two-sample t-test, two sided. NaN when a group has < 2 finite values.
pub fn welch_t(a: &[f64], b: &[f64]) -> f64 {
    let (a, b) = (finite(a), finite(b));
    if a.len() < 2 || b.len() < 2 {
        return f64::NAN;
    }
    let var = |v: &[f64], m: f64| v.iter().map(|x| (x - m) * (x - m)).sum::<f64>() / (v.len() - 1) as f64;
    let (ma, mb) = (mean(&a), mean(&b));
    let (va, vb) = (var(&a, ma) / a.len() as f64, var(&b, mb) / b.len() as f64);
    let se2 = va + vb;
    if se2 <= 1e-300 {
        return if (ma - mb).abs() > 1e-12 { 0.0 } else { 1.0 };
    }
    let t = (ma - mb) / se2.sqrt();
    let df = se2 * se2 / (va * va / (a.len() - 1) as f64 + vb * vb / (b.len() - 1) as f64);
    match StudentsT::new(0.0, 1.0, df.max(1.0)) {
        Ok(d) => (2.0 * d.sf(t.abs())).min(1.0),
        Err(_) => f64::NAN,
    }
}

/// Mann-Whitney U. Returns (AUC = P(a > b) + 0.5 P(a = b), two-sided p). The p-value is exact
/// (full enumeration of rank sums) for n1 * n2 <= 400 without ties, otherwise the normal
/// approximation with tie and continuity correction.
pub fn mann_whitney(a: &[f64], b: &[f64]) -> (f64, f64) {
    let (a, b) = (finite(a), finite(b));
    if a.is_empty() || b.is_empty() {
        return (f64::NAN, f64::NAN);
    }
    let (n1, n2) = (a.len(), b.len());
    let mut u = 0.0;
    let mut ties_ab = false;
    for &x in &a {
        for &y in &b {
            if x > y {
                u += 1.0;
            } else if x == y {
                u += 0.5;
                ties_ab = true;
            }
        }
    }
    let auc = u / (n1 * n2) as f64;
    let mut all: Vec<f64> = a.iter().chain(b.iter()).copied().collect();
    all.sort_by(|x, y| x.partial_cmp(y).unwrap());
    let mut tie = 0.0;
    let mut any_tie = ties_ab;
    let mut i = 0;
    while i < all.len() {
        let mut j = i;
        while j + 1 < all.len() && all[j + 1] == all[i] {
            j += 1;
        }
        let t = (j - i + 1) as f64;
        if t > 1.0 {
            any_tie = true;
        }
        tie += t * t * t - t;
        i = j + 1;
    }
    if !any_tie && n1 * n2 <= 400 {
        return (auc, exact_mw_p(n1, n2, u));
    }
    let (f1, f2) = (n1 as f64, n2 as f64);
    let n = f1 + f2;
    let sd = (f1 * f2 / 12.0 * ((n + 1.0) - tie / (n * (n - 1.0)))).sqrt();
    if !(sd > 0.0) {
        return (auc, 1.0);
    }
    let z = ((u - f1 * f2 / 2.0).abs() - 0.5).max(0.0) / sd;
    let p = he_math::function::erf::erfc(z / std::f64::consts::SQRT_2);
    (auc, p.min(1.0))
}

/// Exact two-sided p of the U statistic (no ties): distribution by dynamic programming.
fn exact_mw_p(n1: usize, n2: usize, u: f64) -> f64 {
    // f[i][j][k] = number of arrangements of i a's and j b's with U = k; computed with a rolling table.
    let max_u = n1 * n2;
    let mut tab: Vec<Vec<Vec<f64>>> = vec![vec![Vec::new(); n2 + 1]; n1 + 1];
    for i in 0..=n1 {
        for j in 0..=n2 {
            let mut v = vec![0.0; i * j + 1];
            if i == 0 || j == 0 {
                v[0] = 1.0;
            } else {
                // last element is an 'a' (it beats all j b's) or a 'b'
                for (k, x) in tab[i - 1][j].iter().enumerate() {
                    v[k + j] += x;
                }
                for (k, x) in tab[i][j - 1].iter().enumerate() {
                    v[k] += x;
                }
            }
            tab[i][j] = v;
        }
    }
    let dist = &tab[n1][n2];
    let total: f64 = dist.iter().sum();
    let mean = max_u as f64 / 2.0;
    let d = (u - mean).abs();
    let mut p = 0.0;
    for (k, x) in dist.iter().enumerate() {
        if (k as f64 - mean).abs() >= d - 1e-9 {
            p += x;
        }
    }
    (p / total).min(1.0)
}

/// Local false discovery rate of each p-value [SPEC_FUSION F-S8]: Storey π0 (λ = 0.5) over the
/// Grenander density estimate (slope of the least concave majorant of the empirical CDF).
/// Non-finite inputs give NaN; the result is non-decreasing in p.
pub fn lfdr(p: &[f64]) -> Vec<f64> {
    let mut idx: Vec<usize> = (0..p.len()).filter(|&i| p[i].is_finite()).collect();
    let mut out = vec![f64::NAN; p.len()];
    let m = idx.len();
    if m == 0 {
        return out;
    }
    let pi0 = (p.iter().filter(|x| x.is_finite() && **x > 0.5).count() as f64 / (0.5 * m as f64)).min(1.0).max(1.0 / m as f64);
    idx.sort_by(|&a, &b| p[a].partial_cmp(&p[b]).unwrap_or(std::cmp::Ordering::Equal));
    // ECDF points; equal p keep the highest rank
    let mut pts: Vec<(f64, f64)> = vec![(0.0, 0.0)];
    for (k, &i) in idx.iter().enumerate() {
        let x = p[i].clamp(1e-300, 1.0);
        let y = (k + 1) as f64 / m as f64;
        match pts.last_mut() {
            Some(l) if l.0 == x => l.1 = y,
            _ => pts.push((x, y)),
        }
    }
    if pts.last().map_or(true, |l| l.0 < 1.0) {
        pts.push((1.0, 1.0));
    }
    // upper hull
    let mut h: Vec<(f64, f64)> = Vec::with_capacity(pts.len());
    for &c in &pts {
        while h.len() >= 2 {
            let (o, a) = (h[h.len() - 2], h[h.len() - 1]);
            let cross = (a.0 - o.0) * (c.1 - o.1) - (a.1 - o.1) * (c.0 - o.0);
            if cross >= 0.0 {
                h.pop();
            } else {
                break;
            }
        }
        h.push(c);
    }
    for &i in &idx {
        let x = p[i].clamp(1e-300, 1.0);
        let k = h.partition_point(|v| v.0 < x).clamp(1, h.len() - 1);
        let slope = (h[k].1 - h[k - 1].1) / (h[k].0 - h[k - 1].0);
        out[i] = if slope > 0.0 { (pi0 / slope).min(1.0) } else { 1.0 };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dlogit_and_resolvable_dpsi() {
        // 30% change of the inclusion / exclusion ratio around psi = 0.5 is dPSI 0.065 and dlogit ln 1.3
        let (a, b) = (1.3f64.sqrt() / (1.0 + 1.3f64.sqrt()), 1.0 / (1.0 + 1.3f64.sqrt()));
        assert!((dlogit(a, f64::NAN, b, f64::NAN) - 1.3f64.ln()).abs() < 1e-9);
        assert!(dlogit(1.0, 100.0, 0.0, 100.0).is_finite());
        // 4 v 4 at 48 reads per sample, psi 0.5: the read floor of G-3d gives 0.1
        let r = dpsi_resolvable(0.5, 4.0 * 48.0, 0.5, 4.0 * 48.0, 1.96);
        assert!((r - 0.1).abs() < 1e-3, "{r}");
        assert!(dpsi_resolvable(0.5, 0.0, 0.5, 10.0, 1.96).is_nan());
    }
}
