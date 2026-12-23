//! Small box-constrained minimisers that replace the L-BFGS-B Fortran routine used by rMATS.
//! All problems of the statistical model have one or two variables.

/// Brent's method on [a, b]; the end points are also evaluated so that a minimum on the
/// bound is found. Returns (x, f(x)).
pub fn brent_min<F: FnMut(f64) -> f64>(mut f: F, a: f64, b: f64, tol: f64) -> (f64, f64) {
    const CGOLD: f64 = 0.381_966_011_250_105_1;
    let (mut lo, mut hi) = (a, b);
    if lo > hi {
        std::mem::swap(&mut lo, &mut hi);
    }
    if hi - lo < 1e-15 {
        let fx = f(lo);
        return (lo, fx);
    }
    let mut x = lo + CGOLD * (hi - lo);
    let mut w = x;
    let mut v = x;
    let mut fx = f(x);
    let mut fw = fx;
    let mut fv = fx;
    let mut d: f64 = 0.0;
    let mut e: f64 = 0.0;
    for _ in 0..200 {
        let xm = 0.5 * (lo + hi);
        let tol1 = tol * x.abs() + 1e-12;
        let tol2 = 2.0 * tol1;
        if (x - xm).abs() <= tol2 - 0.5 * (hi - lo) {
            break;
        }
        let mut golden = true;
        if e.abs() > tol1 {
            let r = (x - w) * (fx - fv);
            let mut q = (x - v) * (fx - fw);
            let mut p = (x - v) * q - (x - w) * r;
            q = 2.0 * (q - r);
            if q > 0.0 {
                p = -p;
            }
            q = q.abs();
            let etemp = e;
            e = d;
            if !(p.abs() >= (0.5 * q * etemp).abs() || p <= q * (lo - x) || p >= q * (hi - x)) {
                d = p / q;
                let u = x + d;
                if u - lo < tol2 || hi - u < tol2 {
                    d = if xm >= x { tol1 } else { -tol1 };
                }
                golden = false;
            }
        }
        if golden {
            e = if x >= xm { lo - x } else { hi - x };
            d = CGOLD * e;
        }
        let u = if d.abs() >= tol1 { x + d } else { x + if d >= 0.0 { tol1 } else { -tol1 } };
        let fu = f(u);
        if fu <= fx {
            if u >= x {
                lo = x;
            } else {
                hi = x;
            }
            v = w;
            fv = fw;
            w = x;
            fw = fx;
            x = u;
            fx = fu;
        } else {
            if u < x {
                lo = u;
            } else {
                hi = u;
            }
            if fu <= fw || w == x {
                v = w;
                fv = fw;
                w = u;
                fw = fu;
            } else if fu <= fv || v == x || v == w {
                v = u;
                fv = fu;
            }
        }
    }
    // end points
    let (a0, b0) = (a.min(b), a.max(b));
    let fa = f(a0);
    if fa < fx {
        x = a0;
        fx = fa;
    }
    let fb = f(b0);
    if fb < fx {
        x = b0;
        fx = fb;
    }
    (x, fx)
}

/// Projected BFGS for two variables with box constraints. `fg` returns (f, gradient).
/// Returns (x, f(x)).
pub fn bfgs_box2<F: FnMut(&[f64; 2]) -> (f64, [f64; 2])>(
    mut fg: F,
    x0: [f64; 2],
    lo: [f64; 2],
    hi: [f64; 2],
) -> ([f64; 2], f64) {
    let clamp = |x: [f64; 2]| -> [f64; 2] { [x[0].max(lo[0]).min(hi[0]), x[1].max(lo[1]).min(hi[1])] };
    let mut x = clamp(x0);
    let (mut fx, mut g) = fg(&x);
    let mut h = [[1.0, 0.0], [0.0, 1.0]];
    let mut stall = 0;
    for _ in 0..300 {
        let eps = 1e-12;
        let mut active = [false; 2];
        for i in 0..2 {
            if (x[i] <= lo[i] + eps && g[i] > 0.0) || (x[i] >= hi[i] - eps && g[i] < 0.0) {
                active[i] = true;
            }
        }
        let pg = (0..2).filter(|&i| !active[i]).map(|i| g[i].abs()).fold(0.0, f64::max);
        if pg < 1e-9 {
            break;
        }
        let mut d = [
            -(h[0][0] * g[0] + h[0][1] * g[1]),
            -(h[1][0] * g[0] + h[1][1] * g[1]),
        ];
        for i in 0..2 {
            if active[i] {
                d[i] = 0.0;
            }
        }
        let mut dg = d[0] * g[0] + d[1] * g[1];
        if !(dg < 0.0) {
            h = [[1.0, 0.0], [0.0, 1.0]];
            d = [-g[0], -g[1]];
            for i in 0..2 {
                if active[i] {
                    d[i] = 0.0;
                }
            }
            dg = d[0] * g[0] + d[1] * g[1];
            if !(dg < 0.0) {
                break;
            }
        }
        let mut t = 1.0;
        let mut accepted = None;
        for _ in 0..50 {
            let xn = clamp([x[0] + t * d[0], x[1] + t * d[1]]);
            let (fnw, gn) = fg(&xn);
            let step_dot_g = (xn[0] - x[0]) * g[0] + (xn[1] - x[1]) * g[1];
            if fnw.is_finite() && fnw <= fx + 1e-4 * step_dot_g {
                accepted = Some((xn, fnw, gn));
                break;
            }
            t *= 0.5;
        }
        let (xn, fnw, gn) = match accepted {
            Some(v) => v,
            None => break,
        };
        let s = [xn[0] - x[0], xn[1] - x[1]];
        let y = [gn[0] - g[0], gn[1] - g[1]];
        let sy = s[0] * y[0] + s[1] * y[1];
        if sy > 1e-14 {
            let rho = 1.0 / sy;
            // H = (I - rho s y^T) H (I - rho y s^T) + rho s s^T
            let a = [[1.0 - rho * s[0] * y[0], -rho * s[0] * y[1]], [-rho * s[1] * y[0], 1.0 - rho * s[1] * y[1]]];
            let mut ah = [[0.0; 2]; 2];
            for i in 0..2 {
                for j in 0..2 {
                    ah[i][j] = a[i][0] * h[0][j] + a[i][1] * h[1][j];
                }
            }
            let mut nh = [[0.0; 2]; 2];
            for i in 0..2 {
                for j in 0..2 {
                    // (ah) * a^T
                    nh[i][j] = ah[i][0] * a[j][0] + ah[i][1] * a[j][1] + rho * s[i] * s[j];
                }
            }
            h = nh;
        }
        let df = (fx - fnw).abs();
        x = xn;
        g = gn;
        let prev = fx;
        fx = fnw;
        if df <= 1e-14 * prev.abs().max(1.0) {
            stall += 1;
            if stall >= 2 {
                break;
            }
        } else {
            stall = 0;
        }
    }
    (x, fx)
}

/// Unconstrained BFGS (dense inverse Hessian) with Armijo backtracking, for small dimensions.
/// `fg` returns (f, gradient). Returns (x, f(x)).
pub fn bfgs_free<F: FnMut(&[f64]) -> (f64, Vec<f64>)>(mut fg: F, x0: &[f64], max_iter: usize) -> (Vec<f64>, f64) {
    let n = x0.len();
    let mut x = x0.to_vec();
    let (mut fx, mut g) = fg(&x);
    let mut h = vec![0.0; n * n];
    let reset = |h: &mut Vec<f64>| {
        for v in h.iter_mut() {
            *v = 0.0;
        }
        for i in 0..n {
            h[i * n + i] = 1.0;
        }
    };
    reset(&mut h);
    for _ in 0..max_iter {
        let gn = g.iter().map(|v| v.abs()).fold(0.0, f64::max);
        if gn < 1e-7 {
            break;
        }
        let mut d = vec![0.0; n];
        for i in 0..n {
            let mut s = 0.0;
            for j in 0..n {
                s -= h[i * n + j] * g[j];
            }
            d[i] = s;
        }
        let mut dg: f64 = d.iter().zip(g.iter()).map(|(a, b)| a * b).sum();
        if !(dg < 0.0) {
            reset(&mut h);
            d = g.iter().map(|v| -v).collect();
            dg = d.iter().zip(g.iter()).map(|(a, b)| a * b).sum();
        }
        // cap the step length
        let dn = d.iter().map(|v| v * v).sum::<f64>().sqrt();
        let mut t = if dn > 5.0 { 5.0 / dn } else { 1.0 };
        let mut acc = None;
        for _ in 0..40 {
            let xn: Vec<f64> = x.iter().zip(d.iter()).map(|(a, b)| a + t * b).collect();
            let (fnw, gnw) = fg(&xn);
            if fnw.is_finite() && fnw <= fx + 1e-4 * t * dg {
                acc = Some((xn, fnw, gnw));
                break;
            }
            t *= 0.5;
        }
        let (xn, fnw, gnw) = match acc {
            Some(v) => v,
            None => break,
        };
        let s: Vec<f64> = xn.iter().zip(x.iter()).map(|(a, b)| a - b).collect();
        let y: Vec<f64> = gnw.iter().zip(g.iter()).map(|(a, b)| a - b).collect();
        let sy: f64 = s.iter().zip(y.iter()).map(|(a, b)| a * b).sum();
        if sy > 1e-12 {
            let rho = 1.0 / sy;
            // H' = (I - rho s y^T) H (I - rho y s^T) + rho s s^T
            let mut hy = vec![0.0; n];
            for i in 0..n {
                for j in 0..n {
                    hy[i] += h[i * n + j] * y[j];
                }
            }
            let yhy: f64 = y.iter().zip(hy.iter()).map(|(a, b)| a * b).sum();
            for i in 0..n {
                for j in 0..n {
                    h[i * n + j] += (1.0 + rho * yhy) * rho * s[i] * s[j] - rho * (hy[i] * s[j] + s[i] * hy[j]);
                }
            }
        }
        let df = (fx - fnw).abs();
        let prev = fx;
        x = xn;
        g = gnw;
        fx = fnw;
        if df <= 1e-12 * prev.abs().max(1.0) {
            break;
        }
    }
    (x, fx)
}
