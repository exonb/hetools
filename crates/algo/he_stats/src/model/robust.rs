//! Robust weights of observations from a t distribution fitted to all of them (adaptive degrees of freedom).
//!
//! Standardised residuals z of many units (each scaled by its own moderated dispersion) are taken as draws of one scaled t
//! distribution, t(ν, s). ν and s are fitted by maximum likelihood over a grid of ν (the scale by the EM fixed point at each ν), with
//! the normal (ν = ∞) as one of the candidates: residuals without heavy tails give ν = ∞ and every weight 1. An observation's weight
//! is the t weight (ν + 1) / (ν + (z / s)²), capped at 1, so only observations beyond the scale lose weight; its expectation under
//! the fitted t is 1, and an observation at 3 scales gets (ν + 1) / (ν + 9): 0.38 at ν = 4.
use he_math::function::gamma::ln_gamma;

/// The fitted t distribution of the residuals.
#[derive(Clone, Copy, Debug)]
pub struct TFit {
    /// degrees of freedom (infinite: normal, no weights)
    pub nu: f64,
    pub scale: f64,
    pub loglik: f64,
}

impl TFit {
    /// the weight of a standardised residual z (1 when ν is infinite or z is within the scale)
    pub fn weight(&self, z: f64) -> f64 {
        if !self.nu.is_finite() || !z.is_finite() {
            return 1.0;
        }
        let u = z / self.scale;
        ((self.nu + 1.0) / (self.nu + u * u)).min(1.0)
    }
}

const GRID: [f64; 14] = [1.5, 2.0, 2.5, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0, 15.0, 20.0, 30.0, 50.0, 100.0];
/// residuals used for the fit at most (an even subsample of more)
const MAX_N: usize = 2_000_000;

fn t_loglik(z: &[f64], nu: f64, s: f64) -> f64 {
    let c = ln_gamma((nu + 1.0) / 2.0) - ln_gamma(nu / 2.0) - 0.5 * (nu * std::f64::consts::PI).ln() - s.ln();
    z.iter().map(|x| c - (nu + 1.0) / 2.0 * (1.0 + x * x / (nu * s * s)).ln()).sum()
}

/// Fits t(ν, s) to the residuals `z` (non-finite values ignored). Fewer than 100 residuals: the normal with the sample scale.
pub fn t_fit(z: &[f64]) -> TFit {
    let all: Vec<f64> = z.iter().copied().filter(|v| v.is_finite()).collect();
    let step = all.len().div_ceil(MAX_N).max(1);
    let z: Vec<f64> = all.iter().step_by(step).copied().collect();
    let n = z.len() as f64;
    let var = if z.is_empty() { 1.0 } else { z.iter().map(|x| x * x).sum::<f64>() / n };
    let sd = var.sqrt().max(1e-12);
    let normal = TFit { nu: f64::INFINITY, scale: sd, loglik: z.iter().map(|x| -0.5 * (x * x / var + (2.0 * std::f64::consts::PI * var).ln())).sum() };
    if z.len() < 100 {
        return normal;
    }
    let mut best = normal;
    for &nu in &GRID {
        // EM fixed point of the scale at this ν
        let mut s2 = var;
        for _ in 0..200 {
            let next = z.iter().map(|x| x * x * (nu + 1.0) / (nu + x * x / s2)).sum::<f64>() / n;
            let done = (next - s2).abs() <= 1e-10 * s2;
            s2 = next.max(1e-24);
            if done {
                break;
            }
        }
        let s = s2.sqrt();
        let ll = t_loglik(&z, nu, s);
        if ll > best.loglik {
            best = TFit { nu, scale: s, loglik: ll };
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_gives_no_weights_and_heavy_tails_a_small_nu() {
        // a deterministic normal sample (inverse cdf of a grid) and the same with 5% values at 8 scales
        let nrm = he_math::distribution::Normal::new(0.0, 1.0).unwrap();
        use he_math::distribution::ContinuousCDF;
        let n = 20000;
        let z: Vec<f64> = (0..n).map(|i| nrm.inverse_cdf((i as f64 + 0.5) / n as f64)).collect();
        assert!(t_fit(&z).nu >= 50.0);
        let mut h = z.clone();
        for v in h.iter_mut().step_by(20) {
            *v = 8.0 * v.signum();
        }
        let f = t_fit(&h);
        assert!(f.nu <= 10.0, "{f:?}");
        assert!(f.weight(8.0) < 0.3 && f.weight(0.5) == 1.0);
    }
}
