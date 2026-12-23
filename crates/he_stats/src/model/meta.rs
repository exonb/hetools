//! Random-effects test of an effect over the levels of a grouping factor (`random:` of a two-level test): is the effect still there
//! when its differences between the levels (studies) count as noise?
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
