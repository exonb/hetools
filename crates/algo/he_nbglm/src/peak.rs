//! The dispersion searches of a block of rows on the GPU (`he_gpu`), beside the pool's `disp::estimate` / `disp::shrink`.
//!
//! The same search on the same slope (`nb::Profile::slope`): the best grid point, uphill to the first change of sign, a bracketing
//! secant. The likelihood over the grid is taken as the saturated one (one table per count matrix, `saturated`) less half the
//! deviance, whose terms do not cancel, so that the grid and the bracket run in the device's f32; f64 (pairs) slopes finish it.

use crate::nb::{Grid, GRID};

/// Largest number of coefficients the device takes.
pub const COEFS: usize = 6;

/// A row's saturated log likelihood over the grid less its maximum, from the counts' part `cp`.
pub fn saturated(g: &Grid, cp: &[f64; GRID], y: &[f64]) -> [f32; GRID] {
    let v: [f64; GRID] = std::array::from_fn(|k| {
        let t = &g.pts[k];
        cp[k] + y.iter().filter(|&&v| v > 0.0).map(|&v| v * (t.a + v.ln()) - (v + t.r) * (t.alpha * v).ln_1p()).sum::<f64>()
    });
    let top = v.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    v.map(|v| (v - top) as f32)
}

/// ln dispersion at the peak of rows `first ..`. `mu`: their means, row by row; `prior`: their normal priors on ln alpha (mean,
/// variance), empty for none; `x`: the design; `y`: counts (n x m, column-major); `sat`: `saturated` of every row. A row without
/// counts: 0.
#[he_gpu::kernel(cost = mu.len() as u64 * 1500, min = 1 << 25, math = fast, tol = 1e-7)]
pub fn peaks(first: Col<u32>, mu: Rag<f64>, prior: Rag<f64>, x: Rag<f64>, y: Tab<f64>, sat: Tab<f32>, n: u32, m: u32, p: u32, lo: f64, step: f64, z: Scr<[f32; 3], mu>, o: Out<[f64; 8]>) {
    fn bend(e: f32) -> f32 {
        if e.abs() < 0.2 {
            0.5 - e * (0.33333333 - e * (0.25 - e * (0.2 - e * (0.16666667 - e * (0.14285714 - e * (0.125 - e * (0.11111111 - e * 0.1)))))))
        } else {
            (e - (1.0 + e).fast_ln()) / (e * e)
        }
    }
    fn bend2(e: f64) -> f64 {
        if e.abs() < 0.03 {
            0.5 - e * (1.0 / 3.0 - e * (0.25 - e * (0.2 - e * (1.0 / 6.0 - e * (1.0 / 7.0 - e * (0.125 - e / 9.0))))))
        } else {
            (e - e.ln_1p()) / (e * e)
        }
    }
    // ln z - 1 / 2z - digamma(z), z >= 12
    fn tail(z: f32) -> f32 {
        let s = 1.0 / (z * z);
        s * (0.083333333 - s * (0.0083333333 - s * 0.003968254))
    }
    fn tail2(z: f64) -> f64 {
        let i = 1.0 / z;
        let s = i * i;
        s * (1.0 / 12.0 - s * (1.0 / 120.0 - s * (1.0 / 252.0 - s * (1.0 / 240.0 - s / 132.0))))
    }
    // slope of a sample's saturated likelihood; `base`: tail(r) if r >= 12, else digamma(r)
    fn rise(v: f32, alpha: f32, r: f32, base: f32) -> f32 {
        let s = v * alpha;
        if v == 0.0 {
            0.0
        } else if r >= 12.0 {
            -(0.5 * s / (1.0 + s)) - r * (base - tail(r + v))
        } else {
            r * ((1.0 + s).fast_ln() - (r + v).digamma() + base)
        }
    }
    fn rise2(v: f64, alpha: f64, r: f64, base: f64) -> f64 {
        let s = v * alpha;
        if v == 0.0 {
            0.0
        } else if r >= 12.0 {
            -(0.5 * s / (1.0 + s)) - r * (base - tail2(r + v))
        } else {
            r * (s.ln_1p() - (r + v).digamma() + base)
        }
    }
    let hi = lo + step * 39.0;
    let lo1 = lo as f32;
    let hi1 = hi as f32;
    let st1 = step as f32;
    let rows = mu.len() / m;
    for q in 0..rows {
        let i = first + q;
        // count, mean, count - mean
        let mut total = 0.0f32;
        for j in 0..m {
            let v = y[i + n * j];
            let u = mu[q * m + j];
            z[q * m + j] = [v as f32, u as f32, (v - u) as f32];
            total += v as f32;
        }
        if total == 0.0 {
            continue;
        }
        let mut pm = 0.0f64;
        let mut pw = 0.0f64;
        if prior.len() > 0 {
            pm = prior[2 * q];
            pw = 1.0 / prior[2 * q + 1];
        }
        let pm1 = pm as f32;
        let pw1 = pw as f32;
        // X'WX (lower triangle) and its derivative in ln alpha
        let mut a = [0.0f32; 36];
        let mut d = [0.0f32; 36];

        // the deviances' part free of alpha
        let mut rest = 0.0f32;
        for j in 0..m {
            let c = z[q * m + j];
            if c[0] > 0.0 {
                let e = c[2] / c[1];
                rest += c[0] * e * e * bend(e);
            }
        }
        // the best grid point
        let mut at = lo1;
        let mut top = -1e30f32;
        for k in 0..40u32 {
            let t = lo1 + st1 * (k as f32);
            let alpha = t.fast_exp();
            let r = 1.0 / alpha;
            for c in 0..p * 6 {
                a[c] = 0.0;
            }
            let mut half = -rest;
            for j in 0..m {
                let c = z[q * m + j];
                let am = alpha * c[1];
                let h = 1.0 / (1.0 + am);
                let e = alpha * c[2] * h;
                half += c[2] * c[2] * h / c[1] + (c[0] + r) * e * e * bend(e);
                let w = c[1] * h;
                for f in 0..p {
                    let wx = w * (x[j + m * f] as f32);
                    for g in 0..f + 1 {
                        a[f * 6 + g] += wx * (x[j + m * g] as f32);
                    }
                }
            }
            let mut v = sat[i * 40 + k] - half - 0.5 * pw1 * (t - pm1) * (t - pm1);
            for c in 0..p {
                let piv = a[c * 7];
                v -= 0.5 * piv.fast_ln();
                for e in c + 1..p {
                    let f = a[e * 6 + c] / piv;
                    for h in c + 1..e + 1 {
                        a[e * 6 + h] -= f * a[h * 6 + c];
                    }
                }
            }
            if v > top {
                top = v;
                at = t;
            }
        }

        // the zero of the slope: st 0 = first slope, 1 = walking uphill, 2 = bracketed by x0, x1
        let mut st = 0u32;
        let mut x0 = at;
        let mut g0 = 0.0f32;
        let mut x1 = at;
        let mut g1 = 0.0f32;
        // the slope's own slope, from the last two points apart enough
        let mut xp = at;
        let mut gp = 0.0f32;
        let mut curve = 0.0f32;
        let mut edge = false;
        for it in 0..40u32 {
            let alpha = at.fast_exp();
            let r = 1.0 / alpha;
            let base = if r >= 12.0 { tail(r) } else { r.digamma() };
            for c in 0..p * 6 {
                a[c] = 0.0;
                d[c] = 0.0;
            }
            let mut g = pw1 * (pm1 - at);
            for j in 0..m {
                let c = z[q * m + j];
                let h = 1.0 / (1.0 + alpha * c[1]);
                let dh = c[2] * h;
                g += rise(c[0], alpha, r, base) + alpha * dh * dh * bend(alpha * dh);
                let w = c[1] * h;
                let dw = -(alpha * w * w);
                for f in 0..p {
                    for e in 0..f + 1 {
                        let xx = (x[j + m * f] as f32) * (x[j + m * e] as f32);
                        a[f * 6 + e] += w * xx;
                        d[f * 6 + e] += dw * xx;
                    }
                }
            }
            for c in 0..p {
                let piv = a[c * 7];
                let dp = d[c * 7];
                g -= 0.5 * dp / piv;
                for e in c + 1..p {
                    let f = a[e * 6 + c] / piv;
                    let df = (d[e * 6 + c] - f * dp) / piv;
                    for h in c + 1..e + 1 {
                        a[e * 6 + h] -= f * a[h * 6 + c];
                        d[e * 6 + h] -= df * a[h * 6 + c] + f * d[h * 6 + c];
                    }
                }
            }
            if it > 0 && (at - xp).abs() > 1e-3 {
                curve = (g - gp) / (at - xp);
                xp = at;
                gp = g;
            }
            if it == 0 {
                gp = g;
            }
            if g == 0.0 {
                break;
            }
            if st < 2 {
                if st == 1 && (g > 0.0) != (g0 > 0.0) {
                    x1 = at;
                    g1 = g;
                    st = 2;
                } else {
                    x0 = at;
                    g0 = g;
                    st = 1;
                    at = (if g > 0.0 { at + st1 } else { at - st1 }).max(lo1).min(hi1);
                    if at == x0 {
                        edge = true;
                        break;
                    }
                    continue;
                }
            } else {
                if (g > 0.0) == (g1 > 0.0) {
                    let s = 1.0 - g / g1;
                    g0 *= if s > 0.0 { s } else { 0.5 };
                } else {
                    x0 = x1;
                    g0 = g1;
                }
                x1 = at;
                g1 = g;
            }
            let next = x1 - g1 * (x1 - x0) / (g1 - g0);
            let done = (next - at).abs() < 1e-4;
            at = next;
            if done {
                break;
            }
        }
        if edge {
            o[q] = if at > 0.0 { hi } else { lo };
            continue;
        }

        // the zero in f64: a step by the f32 curvature, then secants until one is short enough for its error to vanish
        let mut b = at as f64;
        let mut bp = b;
        let mut fp = 0.0f64;
        for it in 0..8u32 {
            let mut a2 = [0.0f64; 36];
            let mut d2 = [0.0f64; 36];
            let alpha = b.exp();
            let r = 1.0 / alpha;
            let base = if r >= 12.0 { tail2(r) } else { r.digamma() };
            let mut g = pw * (pm - b);
            for j in 0..m {
                let u = mu[q * m + j];
                let v = y[i + n * j];
                let h = 1.0 / (1.0 + alpha * u);
                let dh = (v - u) * h;
                g += rise2(v, alpha, r, base) + alpha * dh * dh * bend2(alpha * dh);
                let w = u * h;
                let dw = -(alpha * w * w);
                for f in 0..p {
                    for e in 0..f + 1 {
                        let xx = x[j + m * f] * x[j + m * e];
                        a2[f * 6 + e] += w * xx;
                        d2[f * 6 + e] += dw * xx;
                    }
                }
            }
            for c in 0..p {
                let piv = a2[c * 7];
                let dp = d2[c * 7];
                g -= 0.5 * dp / piv;
                for e in c + 1..p {
                    let f = a2[e * 6 + c] / piv;
                    let df = (d2[e * 6 + c] - f * dp) / piv;
                    for h in c + 1..e + 1 {
                        a2[e * 6 + h] -= f * a2[h * 6 + c];
                        d2[e * 6 + h] -= df * a2[h * 6 + c] + f * d2[h * 6 + c];
                    }
                }
            }
            if g == 0.0 {
                break;
            }
            let mut k = if it == 0 { curve as f64 } else { (g - fp) / (b - bp) };
            if !(k < 0.0) {
                if it > 0 {
                    break;
                }
                k = -(g.abs() * 1e3);
            }
            let s = g / k;
            if s.abs() > step {
                break;
            }
            bp = b;
            fp = g;
            b -= s;
            if s == 0.0 || (it > 0 && s.abs() < 1e-6) {
                break;
            }
        }
        o[q] = b;
    }
}
