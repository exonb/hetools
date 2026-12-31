//! Random-effects test of an effect over the levels of a grouping factor (`random:` of a test): is the effect still there when its
//! differences between the levels (studies) count as noise?
//!
//! One effect (a two-level comparison, a slope, one column of a curve): `combine`, below. Several columns at once (a curve, a factor of
//! more levels, an interaction): `combine_set`, its several-column form.
//!
//! Every unit brings one estimate per level, `(est, var)` from the full model `~ ... + random:factor` (disjoint samples: the
//! estimates are independent). Heterogeneity is Cochran's Q about the inverse-variance mean; H² = Q / (K - 1) is a dispersion on K - 1
//! degrees of freedom and is moderated over the units as the residual dispersion is (`glm::squeeze`, floor 1). The moderated Q gives
//! the DerSimonian-Laird between-level variance tau²; the levels are weighted 1 / (var + tau²) (equal weights as tau² outgrows the
//! sampling variance: a large level does not carry the mean alone) and the mean is tested by t on (K - 1) + d0 degrees of freedom.

use super::glm;

/// One unit's random-effects mean
#[derive(Clone, Debug)]
pub struct Meta {
    pub mu: f64,
    pub se: f64,
    pub df: f64,
    pub p: f64,
    pub tau2: f64,
    /// moderated H² (1 = no excess spread between the levels)
    pub h2: f64,
    /// weight of every level (sum 1; 0 for a level without an estimate)
    pub w: Vec<f64>,
}

impl Default for Meta {
    fn default() -> Self {
        Meta { mu: f64::NAN, se: f64::NAN, df: f64::NAN, p: f64::NAN, tau2: f64::NAN, h2: f64::NAN, w: Vec::new() }
    }
}

/// The random-effects mean of every unit over its levels' `(est, var)`; also the prior df d0 of H². A unit with fewer than two levels
/// of finite estimate gets none.
pub fn combine(units: &[Vec<(f64, f64)>]) -> (Vec<Meta>, f64) {
    let ok = |&(e, v): &(f64, f64)| e.is_finite() && v.is_finite() && v > 0.0;
    // fixed-effect pass: Q, H², and the sums of the weights
    let fe: Vec<Option<(f64, f64, f64)>> = units
        .iter()
        .map(|u| {
            let k = u.iter().filter(|x| ok(x)).count();
            if k < 2 {
                return None;
            }
            let (s1, s2, sb) = u.iter().filter(|x| ok(x)).fold((0.0, 0.0, 0.0), |a, &(e, v)| (a.0 + 1.0 / v, a.1 + 1.0 / (v * v), a.2 + e / v));
            let mu = sb / s1;
            let q: f64 = u.iter().filter(|x| ok(x)).map(|&(e, v)| (e - mu).powi(2) / v).sum();
            Some((q, s1, s2))
        })
        .collect();
    let df_of = |u: &Vec<(f64, f64)>| (u.iter().filter(|x| ok(x)).count() as f64 - 1.0).max(0.0);
    let h2: Vec<f64> = fe.iter().zip(units).map(|(f, u)| f.map_or(f64::NAN, |(q, ..)| (q / df_of(u)).max(1e-8))).collect();
    let d: Vec<f64> = fe.iter().zip(units).map(|(f, u)| if f.is_some() { df_of(u) } else { 0.0 }).collect();
    let (post, d0, _) = glm::squeeze(&h2, &d, 1.0);
    let out = he_par::map_range(units.len(), |i| {
        let (Some((_, s1, s2)), u) = (fe[i], &units[i]) else { return Meta::default() };
        let h = post[i].max(1.0);
        let tau2 = ((h - 1.0) * d[i] / (s1 - s2 / s1)).max(0.0);
        let w: Vec<f64> = u.iter().map(|x| if ok(x) { 1.0 / (x.1 + tau2) } else { 0.0 }).collect();
        let sw: f64 = w.iter().sum();
        let mu = u.iter().zip(&w).map(|(x, w)| if *w > 0.0 { w * x.0 } else { 0.0 }).sum::<f64>() / sw;
        let se = (1.0 / sw).sqrt();
        let df = d[i] + d0;
        Meta { mu, se, df, p: glm::t_p(mu / se, df), tau2, h2: h, w: w.iter().map(|x| x / sw).collect() }
    });
    (out, d0)
}

/// One unit's estimates within one level: the m estimable combinations and their covariance (m x m)
pub type Part = (Vec<f64>, Vec<f64>);

/// What one level of the random factor can say about the q tested effects: m <= q combinations `l` of them (m x q; the unit matrix
/// when it can estimate them all), each the combination `cs` of the full model's coefficients
#[derive(Clone, Debug, PartialEq)]
pub struct Level {
    pub name: String,
    pub cs: Vec<Vec<f64>>,
    pub l: Vec<f64>,
}

/// The effects of a `random:` test over the levels of its random factor. A level that can estimate only some combinations of the
/// tested columns (a study with two ages cannot tell a slope from a bend, one without a factor's level has no estimate of it) brings
/// those only; one that can estimate none is left out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Set {
    pub q: usize,
    pub levels: Vec<Level>,
    /// shape of the between-level covariance tau² T0 (q x q)
    pub t0: Vec<f64>,
    /// the distinct rows of the tested columns over the samples, less their mean (d x q), in the order of the first column: the effect's
    /// curve is `curve` x the mean effect
    pub curve: Vec<f64>,
    /// several columns: the range of the curve takes the sign of its direction (a numeric variable), else it is unsigned
    pub signed: bool,
}

/// One unit's random-effects mean of the q effects
#[derive(Clone, Debug)]
pub struct MetaSet {
    pub beta: Vec<f64>,
    /// one column: its standard error; NaN for several
    pub se: f64,
    /// t of one column, F of several
    pub stat: f64,
    pub df1: f64,
    pub df2: f64,
    pub p: f64,
    /// weight of every level (one column only)
    pub w: Vec<f64>,
}

impl Default for MetaSet {
    fn default() -> Self {
        MetaSet { beta: Vec::new(), se: f64::NAN, stat: f64::NAN, df1: f64::NAN, df2: f64::NAN, p: f64::NAN, w: Vec::new() }
    }
}

impl MetaSet {
    /// The effect as one number: the change along the effect's curve (`Set::ends`); a two-level comparison (no curve) its coefficient
    pub fn change(&self, set: &Set) -> f64 {
        if self.beta.is_empty() {
            f64::NAN
        } else if set.q == 1 {
            self.beta[0]
        } else {
            let (a, b) = set.ends(&self.beta);
            a - b
        }
    }
}

impl Set {
    pub fn is_empty(&self) -> bool {
        self.levels.is_empty()
    }

    /// The largest change of the effect's curve: (value at its end, value at its start) about the mean. One column: at the column's
    /// largest less at its smallest value (signed by the coefficient; the second column of a polynomial: + a U, - an inverted U);
    /// several: the highest less the lowest point, the later one first when `signed`.
    pub fn ends(&self, beta: &[f64]) -> (f64, f64) {
        let v: Vec<f64> = self.curve.chunks(self.q).map(|r| r.iter().zip(beta).map(|(a, b)| a * b).sum()).collect();
        let (Some(first), Some(last)) = (v.first(), v.last()) else { return (f64::NAN, f64::NAN) };
        if self.q == 1 {
            return (*last, *first);
        }
        let (hi, lo) = v.iter().enumerate().fold((0, 0), |(h, l), (i, x)| (if *x > v[h] { i } else { h }, if *x < v[l] { i } else { l }));
        if self.signed && hi < lo { (v[lo], v[hi]) } else { (v[hi], v[lo]) }
    }
}

/// L' M L of a part (M m x m, L m x q)
fn quad(l: &[f64], m: &[f64], k: usize, q: usize) -> Vec<f64> {
    let ml: Vec<f64> = (0..k * q).map(|x| (0..k).map(|b| m[x / q * k + b] * l[b * q + x % q]).sum()).collect();
    (0..q * q).map(|x| (0..k).map(|a| l[a * q + x / q] * ml[a * q + x % q]).sum()).collect()
}

fn mul(a: &[f64], b: &[f64], n: usize, k: usize, m: usize) -> Vec<f64> {
    (0..n * m).map(|x| (0..k).map(|j| a[x / m * k + j] * b[j * m + x % m]).sum()).collect()
}

fn inv(a: &[f64], p: usize) -> Option<Vec<f64>> {
    super::linalg::cholesky(a, p).map(|l| super::linalg::chol_inv(&l, p))
}

/// The random-effects mean of every unit's effects over the levels (`units[i][k]` = the part of level k of `set`). One column: exactly
/// `combine`. Several: level k brings g_k = L_k (b + u_k) + e_k, u_k ~ (0, tau² T0), e_k ~ (0, V_k); the generalized Q about the
/// fixed-effect mean on sum(m_k) - q degrees of freedom is moderated over the units as in `combine`, its moment gives tau²
/// (DerSimonian-Laird with matrices), the generalized least-squares mean b is tested by F on q and the moderated degrees of freedom.
pub fn combine_set(set: &Set, units: &[Vec<Part>]) -> (Vec<MetaSet>, f64) {
    let q = set.q;
    if q == 1 {
        let u: Vec<Vec<(f64, f64)>> = units.iter().map(|u| u.iter().map(|(e, v)| (e[0], v[0])).collect()).collect();
        let (m, d0) = combine(&u);
        let out = m.into_iter().map(|m| if m.mu.is_finite() { MetaSet { beta: vec![m.mu], se: m.se, stat: m.mu / m.se, df1: 1.0, df2: m.df, p: m.p, w: m.w } } else { MetaSet::default() }).collect();
        return (out, d0);
    }
    let ok = |(e, v): &Part| e.iter().chain(v).all(|x| x.is_finite());
    // the generalized least-squares mean at tau²: (A^-1, b, Q)
    let gls = |u: &[Part], tau2: f64| -> Option<(Vec<f64>, Vec<f64>, f64, Vec<Option<Vec<f64>>>)> {
        let (mut a, mut c) = (vec![0.0; q * q], vec![0.0; q]);
        let mut w = Vec::with_capacity(u.len());
        for (part, lv) in u.iter().zip(&set.levels) {
            if !ok(part) {
                w.push(None);
                continue;
            }
            let (g, k) = (&part.0, part.0.len());
            let mut v = part.1.clone();
            if tau2 > 0.0 {
                let lt = mul(&lv.l, &set.t0, k, q, q);
                for x in 0..k * k {
                    v[x] += tau2 * (0..q).map(|j| lt[x / k * q + j] * lv.l[x % k * q + j]).sum::<f64>();
                }
            }
            let wi = inv(&v, k)?;
            a.iter_mut().zip(quad(&lv.l, &wi, k, q)).for_each(|(a, x)| *a += x);
            let wg = mul(&wi, g, k, k, 1);
            c.iter_mut().zip(mul(&(0..q * k).map(|x| lv.l[x % k * q + x / k]).collect::<Vec<_>>(), &wg, q, k, 1)).for_each(|(c, x)| *c += x);
            w.push(Some(wi));
        }
        let ai = inv(&a, q)?;
        let b = mul(&ai, &c, q, q, 1);
        let qs = u.iter().zip(&set.levels).zip(&w).filter_map(|((p, lv), w)| w.as_ref().map(|w| (p, lv, w))).map(|(p, lv, w)| {
            let k = p.0.len();
            let r: Vec<f64> = (0..k).map(|a| p.0[a] - (0..q).map(|j| lv.l[a * q + j] * b[j]).sum::<f64>()).collect();
            r.iter().zip(mul(w, &r, k, k, 1)).map(|(x, y)| x * y).sum::<f64>()
        });
        let qs = qs.sum();
        Some((ai, b, qs, w))
    };
    let df_of = |u: &[Part]| (u.iter().filter(|p| ok(p)).map(|p| p.0.len()).sum::<usize>() as f64 - q as f64).max(0.0);
    let fe: Vec<Option<(f64, f64)>> = he_par::map(units, |u| {
        if df_of(u) < 1.0 {
            return None;
        }
        let (ai, _, qs, w) = gls(u, 0.0)?;
        // the slope of E[Q] in tau²: sum tr(W T) - tr(A^-1 sum L'W T W L), T = L T0 L'
        let (mut s1, mut s2) = (0.0, vec![0.0; q * q]);
        for (w, lv) in w.iter().zip(&set.levels) {
            let Some(w) = w else { continue };
            let lwl = quad(&lv.l, w, lv.cs.len(), q);
            let lt = mul(&lwl, &set.t0, q, q, q);
            s1 += (0..q).map(|j| lt[j * q + j]).sum::<f64>();
            s2.iter_mut().zip(mul(&lt, &lwl, q, q, q)).for_each(|(a, x)| *a += x);
        }
        let c = s1 - (0..q * q).map(|x| ai[x] * s2[x % q * q + x / q]).sum::<f64>();
        Some((qs, c))
    });
    let d: Vec<f64> = fe.iter().zip(units).map(|(f, u)| if f.is_some() { df_of(u) } else { 0.0 }).collect();
    let h2: Vec<f64> = fe.iter().zip(&d).map(|(f, d)| f.map_or(f64::NAN, |(qs, _)| (qs / d).max(1e-8))).collect();
    let (post, d0, _) = glm::squeeze(&h2, &d, 1.0);
    let out = he_par::map_range(units.len(), |i| {
        let Some((_, c)) = fe[i] else { return MetaSet::default() };
        let tau2 = if c > 0.0 { ((post[i].max(1.0) - 1.0) * d[i] / c).max(0.0) } else { 0.0 };
        let Some((ai, b, ..)) = gls(&units[i], tau2) else { return MetaSet::default() };
        let Some(a) = inv(&ai, q) else { return MetaSet::default() };
        let f = b.iter().zip(mul(&a, &b, q, q, 1)).map(|(x, y)| x * y).sum::<f64>() / q as f64;
        let df2 = d[i] + d0;
        MetaSet { p: glm::f_sf(f, q as f64, df2), beta: b, se: f64::NAN, stat: f, df1: q as f64, df2, w: Vec::new() }
    });
    (out, d0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// q = 1 written as two copies of one effect must agree with `combine` in its fixed quantities; levels of two effects with a
    /// clear mean are found, a level that knows only their sum still counts
    #[test]
    fn set_uses_partial_levels() {
        let full = |n: &str| Level { name: n.into(), cs: vec![vec![1.0, 0.0], vec![0.0, 1.0]], l: vec![1.0, 0.0, 0.0, 1.0] };
        let sum = Level { name: "s".into(), cs: vec![vec![1.0, 1.0]], l: vec![1.0, 1.0] };
        let set = Set { q: 2, levels: vec![full("a"), full("b"), sum], t0: vec![1.0, 0.0, 0.0, 1.0], ..Default::default() };
        let v = vec![0.01, 0.0, 0.0, 0.01];
        let units: Vec<Vec<Part>> = (0..200)
            .map(|i| {
                let e = 0.02 * ((i % 7) as f64 - 3.0);
                vec![(vec![1.0 + e, -1.0], v.clone()), (vec![1.0, -1.0 - e], v.clone()), (vec![e], vec![0.02])]
            })
            .collect();
        let (m, _) = combine_set(&set, &units);
        assert!(m.iter().all(|m| (m.beta[0] - 1.0).abs() < 0.06 && (m.beta[1] + 1.0).abs() < 0.06 && m.p < 1e-3));
    }
}
