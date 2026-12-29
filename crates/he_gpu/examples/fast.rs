//! `math = fast` against the exact kernels: the same f64 code on the device as native f64, as pairs of f32, and written in
//! f32, each compared with the CPU's f64 (error, and what it does to a test's z and p), with the device time of each.

use std::time::Instant;

fn rng(s: &mut u64) -> u64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}

// (tolerances: `x - y` of nearly equal numbers and the difference of two sums of 1e6 lose digits to cancellation)
macro_rules! kernels {
    ($arith:ident, $math:ident, $nb:ident, $t:ident, $m:ident, $tol:expr) => {
        #[he_gpu::kernel(min = 0, math = $m, tol = $tol)]
        fn $arith(a: Col<f64>, b: Col<f64>, k: Col<i32>, o: Out<[f64; 8]>) {
            let x = a as $t;
            let y = b as $t;
            o = [(x + y) as f64, (x - y) as f64, (x * y) as f64, (x / y) as f64, x.abs().sqrt() as f64, (x * (k as $t)).floor() as f64, ((x * 1000.0) as i32) as f64, 0.0];
        }

        #[he_gpu::kernel(min = 0, math = $m, tol = $tol)]
        fn $math(a: Col<f64>, o: Out<[f64; 8]>) {
            let x = a as $t;
            o = [(x * 0.08).exp() as f64, x.ln() as f64, x.powf(0.37) as f64, (x - 0.999).ln_1p() as f64, x.ln_gamma() as f64, x.digamma() as f64, x.trigamma() as f64, x.powi(-7) as f64];
        }

        /// negative binomial likelihood ratio of two groups (the halves of `y`), the log likelihoods summed as written
        #[he_gpu::kernel(cost = y.len() + 1, min = 0, math = $m, tol = $tol)]
        fn $nb(y: Rag<u32>, alpha: Col<f64>, d: Out<f64>) {
            fn ll(y: $t, mu: $t, r: $t) -> $t {
                (y + r).ln_gamma() - r.ln_gamma() - (y + 1.0).ln_gamma() + r * (r / (r + mu)).ln() + y * (mu / (r + mu)).ln()
            }
            let n = y.len();
            let h = n / 2;
            let mut s0 = 0.0 as $t;
            let mut s1 = 0.0 as $t;
            for k in 0..n {
                if k < h {
                    s0 += y[k] as $t;
                } else {
                    s1 += y[k] as $t;
                }
            }
            let m0 = (s0 + 0.125) / (h as $t);
            let m1 = (s1 + 0.125) / ((n - h) as $t);
            let m = (s0 + s1 + 0.25) / (n as $t);
            let r = 1.0 / (alpha as $t);
            let mut l0 = 0.0 as $t;
            let mut l1 = 0.0 as $t;
            for k in 0..n {
                let v = y[k] as $t;
                l0 += ll(v, m, r);
                l1 += ll(v, if k < h { m0 } else { m1 }, r);
            }
            d = (2.0 * (l1 - l0)) as f64;
        }
    };
}

kernels!(arith_x, math_x, nb_x, f64, exact, 0.0);
kernels!(arith_p, math_p, nb_p, f64, fast, 1e-6);
kernels!(arith_s, math_s, nb_s, f32, fast, f64::INFINITY);

fn on_device<T>(f: impl Fn() -> T) -> (T, f64) {
    he_gpu::pool_only(false);
    he_gpu::device_only(true);
    f();
    let t = Instant::now();
    let r = f();
    (r, t.elapsed().as_secs_f64())
}

fn on_pool<T>(f: impl Fn() -> T) -> (T, f64) {
    he_gpu::device_only(false);
    he_gpu::pool_only(true);
    let t = Instant::now();
    let r = f();
    (r, t.elapsed().as_secs_f64())
}

fn rel(a: f64, b: f64) -> f64 {
    if a == b || a.is_nan() && b.is_nan() { 0.0 } else { (a - b).abs() / b.abs().max(1e-300) }
}

fn main() {
    println!("device: {:?}", he_gpu::device());
    let mut s = 5u64;
    let n = 200_000;
    let u = |s: &mut u64| (rng(s) >> 11) as f64 / (1u64 << 53) as f64;
    let a: Vec<f64> = (0..n).map(|_| 10f64.powf(u(&mut s) * 12.0 - 6.0) * if rng(&mut s) & 1 == 0 { 1.0 } else { -1.0 }).collect();
    let b: Vec<f64> = (0..n).map(|i| if i % 4 == 0 { a[i] * (1.0 + (u(&mut s) - 0.5) * 1e-5) } else { 10f64.powf(u(&mut s) * 12.0 - 6.0) }).collect();
    let k: Vec<i32> = (0..n).map(|_| (rng(&mut s) % 2001) as i32 - 1000).collect();
    let (c, _) = on_pool(|| arith_x(&a, &b, &k));
    let names = ["+", "-", "*", "/", "sqrt", "floor", "as i32"];
    // + and - against |x| + |y| (a quarter of the pairs nearly cancel), the others relative
    for (tag, g) in [("native f64", on_device(|| arith_x(&a, &b, &k))), ("f32 pairs ", on_device(|| arith_p(&a, &b, &k))), ("f32       ", on_device(|| arith_s(&a, &b, &k)))] {
        let e = |i: usize, j: usize| if j < 2 { (g.0[i][j] - c[i][j]).abs() / (a[i].abs() + b[i].abs()) } else { rel(g.0[i][j], c[i][j]) };
        let w: Vec<String> = (0..7).map(|j| format!("{} {:.1e}", names[j], (0..n).map(|i| e(i, j)).fold(0.0, f64::max))).collect();
        println!("arith {tag} {:.3} s, max error: {}", g.1, w.join(", "));
    }

    let x: Vec<f64> = (0..n).map(|_| 10f64.powf(u(&mut s) * 6.0 - 3.0)).collect();
    let (c, tc) = on_pool(|| math_x(&x));
    let names = ["exp", "ln", "powf", "ln_1p", "ln_gamma", "digamma", "trigamma", "powi"];
    println!("math  cpu f64    {tc:.3} s");
    for (tag, g) in [("native f64", on_device(|| math_x(&x))), ("f32 pairs ", on_device(|| math_p(&x))), ("f32       ", on_device(|| math_s(&x)))] {
        // relative to max(1, |value|): ln, ln_gamma and digamma cross zero
        let w: Vec<String> = (0..8).map(|j| format!("{} {:.1e}", names[j], (0..n).map(|i| (g.0[i][j] - c[i][j]).abs() / c[i][j].abs().max(1.0)).fold(0.0, f64::max))).collect();
        println!("math  {tag} {:.3} s, max error / max(1, |v|): {}", g.1, w.join(", "));
    }

    // genes x 40 samples: means 1 .. 1e4, dispersion 0.01 .. 1, a quarter of the genes with a shift between the halves
    let genes = 1_000_000;
    let y: Vec<Vec<u32>> = (0..genes)
        .map(|g| {
            let mu = 10f64.powf(u(&mut s) * 4.0);
            let fc = if g % 4 == 0 { 2f64.powf(u(&mut s) * 2.0 - 1.0) } else { 1.0 };
            (0..40).map(|j| (mu * if j < 20 { 1.0 } else { fc } * (0.4 + 1.2 * u(&mut s))).round() as u32).collect()
        })
        .collect();
    let alpha: Vec<f64> = (0..genes).map(|_| 10f64.powf(-2.0 * u(&mut s))).collect();
    let (c, tc) = on_pool(|| nb_x(&y, &alpha));
    println!("nb    cpu f64    {tc:.3} s ({genes} genes x 40 samples)");
    let z = |d: f64| d.max(0.0).sqrt();
    let p = |d: f64| he_math::function::erf::erfc(z(d) / std::f64::consts::SQRT_2);
    for (tag, g) in [("native f64", on_device(|| nb_x(&y, &alpha))), ("f32 pairs ", on_device(|| nb_p(&y, &alpha))), ("f32       ", on_device(|| nb_s(&y, &alpha)))] {
        let dd = (0..genes).map(|i| (g.0[i] - c[i]).abs()).fold(0.0, f64::max);
        let dz = (0..genes).map(|i| (z(g.0[i]) - z(c[i])).abs()).fold(0.0, f64::max);
        let dp = (0..genes).filter(|&i| p(c[i]) > 1e-12).map(|i| rel(p(g.0[i]), p(c[i]))).fold(0.0, f64::max);
        println!("nb    {tag} {:.3} s, max |dD| {dd:.1e}, max |dz| {dz:.1e}, max relative dp (p > 1e-12) {dp:.1e}", g.1);
    }
}
