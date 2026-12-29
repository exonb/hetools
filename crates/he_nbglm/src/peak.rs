//! The dispersion searches of a block of rows on the GPU (`he_gpu`), beside the pool's `disp::estimate` / `disp::shrink`.
//!
//! The same objective and the same grid of starting points, another refinement: the pool compares values of the likelihood
//! (Brent), whose terms grow with 1 / alpha and cancel; the device looks for the zero of its slope in ln alpha, written so that
//! nothing large cancels, from the best grid point uphill to the first change of sign and then by a bracketing secant
//! (Anderson & Björck 1973). Both end at the same peak, the device within about 1e-8 in ln alpha of the slope's zero.

/// Rows of one item: a row alone costs the lane more to pack than the device to search.
pub const ROWS: usize = 16;
/// Largest number of coefficients the device takes.
pub const COEFS: usize = 6;

/// ln dispersion at the peak of rows `first ..`. `mu`: their means, row by row; `prior`: their normal priors on ln alpha (mean,
/// variance), empty for none; `x`: the design; `y`: counts (n x m, column-major); `cp`: `CountGrid::rows` (n x 40). A row without counts: 0.
#[he_gpu::kernel(cost = mu.len() as u64 * 1500, min = 1 << 25, math = fast, tol = 1e-4)]
pub fn peaks(first: Col<u32>, mu: Rag<f64>, prior: Rag<f64>, x: Rag<f64>, y: Tab<f64>, cp: Tab<f64>, n: u32, m: u32, p: u32, lo: f64, step: f64, o: Out<[f64; 16]>) {
    // ln z - 1 / 2z - digamma(z), z >= 12
    fn tail(z: f64) -> f64 {
        let i = 1.0 / z;
        let s = i * i;
        s * (1.0 / 12.0 - s * (1.0 / 120.0 - s * (1.0 / 252.0 - s * (1.0 / 240.0 - s / 132.0))))
    }
    // (s - ln(1 + s)) / s^2: 1/2 at 0. With it no term of the slope is a difference of larger ones: at a small alpha all are
    // of the order alpha, as the slope is
    fn bend(s: f64) -> f64 {
        if s < 0.03 {
            0.5 - s * (1.0 / 3.0 - s * (0.25 - s * (0.2 - s * (1.0 / 6.0 - s * (1.0 / 7.0 - s * (0.125 - s / 9.0))))))
        } else {
            (s - s.ln_1p()) / (s * s)
        }
    }
    let hi = lo + step * 39.0;
    let rows = mu.len() / m;
    for q in 0..rows {
        let i = first + q;
        let mut total = 0.0f64;
        for j in 0..m {
            total += y[i + n * j];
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
        // X'WX (lower triangle) and its derivative in ln alpha
        let mut a = [0.0f64; 36];
        let mut d = [0.0f64; 36];

        // the best grid point
        let mut at = lo;
        let mut top = -1e30f64;
        for k in 0..40u32 {
            let t = lo + step * (k as f64);
            let alpha = t.exp();
            let r = 1.0 / alpha;
            for c in 0..p * 6 {
                a[c] = 0.0;
            }
            let mut v = cp[i * 40 + k] + t * total - 0.5 * pw * (t - pm) * (t - pm);
            for j in 0..m {
                let u = mu[q * m + j];
                let am = alpha * u;
                v -= (r + y[i + n * j]) * am.ln_1p();
                let w = u / (1.0 + am);
                for c in 0..p {
                    let wx = w * x[j + m * c];
                    for e in 0..c + 1 {
                        a[c * 6 + e] += wx * x[j + m * e];
                    }
                }
            }
            for c in 0..p {
                let piv = a[c * 7];
                v -= 0.5 * piv.ln();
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
        let mut g0 = 0.0f64;
        let mut x1 = at;
        let mut g1 = 0.0f64;
        for _it in 0..60u32 {
            let alpha = at.exp();
            let r = 1.0 / alpha;
            let far = r >= 12.0;
            let base = if far { tail(r) } else { r.digamma() };
            for c in 0..p * 6 {
                a[c] = 0.0;
                d[c] = 0.0;
            }
            let mut g = pw * (pm - at);
            for j in 0..m {
                let u = mu[q * m + j];
                let v = y[i + n * j];
                if v > 0.0 {
                    // v - r (digamma(r + v) - digamma(r))
                    if far {
                        let s = v * alpha;
                        g += v * s * bend(s) - 0.5 * s / (1.0 + s) - r * (base - tail(r + v));
                    } else {
                        g += v - r * ((r + v).digamma() - base);
                    }
                }
                let am = alpha * u;
                let h = 1.0 / (1.0 + am);
                // r ln(1 + am) - (r + v) am / (1 + am)
                g += am * (u * (h - bend(am)) - v * h);
                let w = u * h;
                let dw = -(alpha * w * w);
                for c in 0..p {
                    for e in 0..c + 1 {
                        let xx = x[j + m * c] * x[j + m * e];
                        a[c * 6 + e] += w * xx;
                        d[c * 6 + e] += dw * xx;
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
                    at = (if g > 0.0 { at + step } else { at - step }).max(lo).min(hi);
                    if at == x0 {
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
            if (next - at).abs() < 1e-8 {
                at = next;
                break;
            }
            at = next;
        }
        o[q] = at;
    }
}
