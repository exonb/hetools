//! The kernel subset on both targets: each kernel runs on the GPU and on the pool, the results compared (integers exactly,
//! floats to a few ulp where Vulkan allows them to differ: `/ sqrt exp ln powf`).

fn rng(s: &mut u64) -> u64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}

/// floats, helpers, loops with break / continue, if-expressions, short-circuit logic, several outputs
#[he_gpu::kernel(cost = v.len() + 1, min = 0)]
fn mix(v: Rag<f32>, x: Col<f32>, w: Col<[i32; 2]>, a: f32, sum: Out<f32>, cnt: Out<[u32; 2]>, flag: Out<bool>, d: Out<f32>) {
    fn sq(z: f32) -> f32 {
        z * z
    }
    fn tri(n: u32) -> u32 {
        let mut s = 0u32;
        let mut i = 0u32;
        loop {
            if i > n {
                break;
            }
            s += i;
            i += 1;
        }
        s
    }
    let mut s = 0.0f32;
    let mut c = [0u32; 2];
    for k in 0..v.len() {
        let y = v[k];
        if y < 0.0 && k % 2 == 0 {
            continue;
        }
        s += if y > a { sq(y - a) } else { y * a - 1.5 };
        c[k & 1] += 1;
        if s > 1000000.0 || (y == 3.25 && x > 0.0) {
            break;
        }
    }
    sum = s * x + (w[0] - w[1]) as f32;
    cnt = [c[0] + tri(w[0] as u32 & 15), c[1]];
    flag = (s > 0.0 && x < 0.5) || w[1] > 100;
    d = (s.abs() + 1.0).sqrt() / (x.abs() + 0.5);
}

/// 64-bit integers and floats, shifts, wrapping, bit casts, early return, while, u16 rags, scratch, tables
#[he_gpu::kernel(cost = h.len() + 1, min = 0)]
fn wide(h: Rag<u16>, z: Col<i64>, t: Tab<u64>, sc: Scr<f64, h, 1>, o: Out<u64>, f: Out<f64>, i: Out<i32>) {
    let n = h.len();
    sc[0] = 1.0f64;
    let mut k = 0u32;
    while k < n {
        sc[k + 1] = sc[k] * 0.5f64 + h[k] as f64;
        k += 1;
    }
    let mut acc: u64 = z as u64;
    for j in 0..n {
        acc = acc * 6364136223846793005u64 + (h[j] as u64) + t[j % t.len()];
        acc = acc ^ (acc >> 33) ^ (acc << (j & 63));
    }
    o = acc;
    f = sc[n] + f64::from_bits(acc & 0x3FFFFFFFFFFFFu64 | 0x3FF0000000000000u64) - (z as f64) / 3.0f64;
    if n == 0 {
        i = -7;
        return;
    }
    let w = h.word(0);
    i = ((w as i32) >> 3) - (z >> 40) as i32 + (n as i32) * -3;
}

/// the prelude: f64 exp / ln / powf in software; f32 / f64 ln_1p, ln_gamma, digamma, trigamma, powi
#[he_gpu::kernel(min = 0)]
fn math(x: Col<f64>, d: Out<[f64; 8]>, s: Out<[f32; 8]>) {
    d = [x.exp(), x.ln(), x.powf(0.37), (x - 0.999).ln_1p(), x.ln_gamma(), x.digamma(), x.trigamma(), x.powi(-7)];
    let y = x as f32;
    s = [(y * 0.1).exp(), y.ln(), y.powf(0.37), (y - 0.999).ln_1p(), y.ln_gamma(), y.digamma(), y.trigamma(), y.powi(-7)];
}

/// tables (resident or per call) and atomic accumulators
#[he_gpu::kernel(cost = v.len() + 1, min = 0)]
fn hist(v: Rag<u32>, t: Tab<u32>, h: Acc<u32>, s: Acc<i32>, o: Out<u32>) {
    let mut m = 0u32;
    for k in 0..v.len() {
        let b = t[v[k] % t.len()] % h.len();
        h.add(b, 1);
        s.add(b % s.len(), (v[k] & 7) as i32 - 3);
        m = m.max(b);
    }
    o = m;
}

/// float division and square root on random bit patterns (normal, subnormal, zero, inf, NaN)
#[he_gpu::kernel(min = 0)]
fn ieee(a: Col<f32>, b: Col<f32>, c: Col<f64>, e: Col<f64>, q: Out<f32>, r: Out<f32>, q2: Out<f64>, r2: Out<f64>) {
    q = a / b;
    r = a.sqrt();
    q2 = c / e;
    r2 = c.sqrt();
}

fn main() {
    println!("device: {:?}", he_gpu::device());
    // the "gpu" side of each comparison: every item the device may take, on the device
    he_gpu::device_only(true);
    {
        let mut s = 11u64;
        let n = 1 << 20;
        let a: Vec<f32> = (0..n).map(|_| f32::from_bits(rng(&mut s) as u32)).collect();
        let b: Vec<f32> = (0..n).map(|_| f32::from_bits(rng(&mut s) as u32)).collect();
        let c: Vec<f64> = (0..n).map(|_| f64::from_bits(rng(&mut s))).collect();
        let e: Vec<f64> = (0..n).map(|_| f64::from_bits(rng(&mut s))).collect();
        let g = ieee(&a, &b, &c, &e);
        he_gpu::pool_only(true);
        let p = ieee(&a, &b, &c, &e);
        he_gpu::pool_only(false);
        // NaN payloads aside
        let d32 = |x: &[f32], y: &[f32]| x.iter().zip(y).filter(|(u, v)| u.to_bits() != v.to_bits() && !(u.is_nan() && v.is_nan())).count();
        let d64 = |x: &[f64], y: &[f64]| x.iter().zip(y).filter(|(u, v)| u.to_bits() != v.to_bits() && !(u.is_nan() && v.is_nan())).count();
        println!("ieee {n} random bit patterns: f32 / differ {}, sqrt differ {}; f64 / differ {}, sqrt differ {}", d32(&g.0, &p.0), d32(&g.1, &p.1), d64(&g.2, &p.2), d64(&g.3, &p.3));
    }
    let mut s = 7u64;
    let n = 20000;
    let v: Vec<Vec<f32>> = (0..n).map(|_| (0..rng(&mut s) % 40).map(|_| ((rng(&mut s) % 2000) as f32 - 900.0) / 64.0).collect()).collect();
    let x: Vec<f32> = (0..n).map(|_| ((rng(&mut s) % 100) as f32 - 30.0) / 37.0).collect();
    let w: Vec<[i32; 2]> = (0..n).map(|_| [(rng(&mut s) % 300) as i32 - 50, (rng(&mut s) % 300) as i32]).collect();
    let run = |pool: bool| {
        he_gpu::pool_only(pool);
        he_gpu::device_only(!pool);
        mix(&v, &x, &w, 1.25)
    };
    let (g, c) = (run(false), run(true));
    let ulp = |a: f32, b: f32| (a.to_bits() as i64 - b.to_bits() as i64).unsigned_abs();
    let sum_bad = g.0.iter().zip(&c.0).filter(|(a, b)| a.to_bits() != b.to_bits()).count();
    let cnt_bad = g.1.iter().zip(&c.1).filter(|(a, b)| a != b).count();
    let flag_bad = g.2.iter().zip(&c.2).filter(|(a, b)| a != b).count();
    let d_ulp = g.3.iter().zip(&c.3).map(|(a, b)| ulp(*a, *b)).max().unwrap_or(0);
    println!("mix: sum differ {sum_bad}, cnt differ {cnt_bad}, flag differ {flag_bad}, d max ulp {d_ulp}");

    let h: Vec<Vec<u16>> = (0..n).map(|_| (0..rng(&mut s) % 30).map(|_| rng(&mut s) as u16).collect()).collect();
    let z: Vec<i64> = (0..n).map(|_| rng(&mut s) as i64).collect();
    let t: Vec<u64> = (0..97).map(|_| rng(&mut s)).collect();
    let run = |pool: bool| {
        he_gpu::pool_only(pool);
        he_gpu::device_only(!pool);
        wide(&h, &z, &t)
    };
    let (g, c) = (run(false), run(true));
    let o_bad = g.0.iter().zip(&c.0).filter(|(a, b)| a != b).count();
    let f_ulp = g.1.iter().zip(&c.1).map(|(a, b)| (a.to_bits() as i128 - b.to_bits() as i128).unsigned_abs()).max().unwrap_or(0);
    let i_bad = g.2.iter().zip(&c.2).filter(|(a, b)| a != b).count();
    println!("wide: o differ {o_bad}, f max ulp {f_ulp}, i differ {i_bad}");

    // math: x over (1e-3, 1e3) log-uniform, plus a few in (-700, 700) for exp
    let x: Vec<f64> = (0..n).map(|i| if i % 10 == 0 { (rng(&mut s) % 1_400_000) as f64 / 1000.0 - 700.0 } else { 10f64.powf((rng(&mut s) % 6_000_000) as f64 / 1e6 - 3.0) }).collect();
    let run = |pool: bool| {
        he_gpu::pool_only(pool);
        he_gpu::device_only(!pool);
        math(&x)
    };
    let (g, c) = (run(false), run(true));
    let names = ["exp", "ln", "powf", "ln_1p", "ln_gamma", "digamma", "trigamma", "powi"];
    let ulp64 = |a: f64, b: f64| if a == b || a.is_nan() && b.is_nan() { 0 } else { (a.to_bits() as i128 - b.to_bits() as i128).unsigned_abs() };
    for (j, nm) in names.iter().enumerate() {
        let gc = (0..n).map(|i| ulp64(g.0[i][j], c.0[i][j])).max().unwrap();
        // against std / libm where x is in the function's domain
        let refv = |v: f64| -> Option<f64> {
            match j {
                0 => Some(v.exp()),
                1 if v > 0.0 => Some(v.ln()),
                2 if v > 0.0 => Some(v.powf(0.37)),
                3 if v - 0.999 > -1.0 => Some((v - 0.999).ln_1p()),
                4 if v > 0.0 => Some(he_math::function::gamma::ln_gamma(v)),
                5 if v > 0.0 => Some(he_math::function::gamma::digamma(v)),
                7 => Some(v.powi(-7)),
                _ => None,
            }
        };
        // error relative to max(1, |reference|): relative away from zero, absolute near the zeros of ln_gamma / digamma
        let worst = (0..n).filter_map(|i| refv(x[i]).filter(|r| r.is_finite()).map(|r| (c.0[i][j] - r).abs() / r.abs().max(1.0))).fold(0.0f64, f64::max);
        println!("f64 {nm:9}: gpu vs cpu max ulp {gc:3}, cpu vs std/libm {worst:.1e}");
    }
    for (j, nm) in names.iter().enumerate() {
        let ok = |i: usize| x[i] > 0.0 && j != 0 && (j != 3 || x[i] - 0.999 > -1.0) && (j != 7 || x[i] > 0.01);
        let gc = (0..n).filter(|&i| ok(i)).map(|i| (g.1[i][j].to_bits() as i64 - c.1[i][j].to_bits() as i64).unsigned_abs()).max().unwrap_or(0);
        let worst = (0..n).filter(|&i| ok(i)).map(|i| (c.1[i][j] as f64 - c.0[i][j].max(-1e300)).abs() / c.0[i][j].abs().max(1.0)).fold(0.0f64, f64::max);
        println!("f32 {nm:9}: gpu vs cpu max ulp {gc:3}, cpu f32 vs f64 {worst:.1e}");
    }

    // accumulators and tables
    let v: Vec<Vec<u32>> = (0..n).map(|_| (0..rng(&mut s) % 50).map(|_| rng(&mut s) as u32).collect()).collect();
    let tv: Vec<u32> = (0..1000).map(|_| rng(&mut s) as u32).collect();
    let res = he_gpu::Resident::new(tv.clone());
    let go = |pool: bool, resident: bool| {
        he_gpu::pool_only(pool);
        he_gpu::device_only(!pool);
        let mut h = vec![0u32; 257];
        let mut sm = vec![0i32; 31];
        let o = if resident { hist(&v, &res, &mut h, &mut sm) } else { hist(&v, &tv, &mut h, &mut sm) };
        (o, h, sm)
    };
    let c = go(true, false);
    for (name, pool, resident) in [("gpu slice", false, false), ("gpu resident", false, true), ("gpu resident again", false, true)] {
        let g = go(pool, resident);
        println!("hist {name}: out differ {}, acc u32 same {}, acc i32 same {}, total {}", g.0.iter().zip(&c.0).filter(|(a, b)| a != b).count(), g.1 == c.1, g.2 == c.2, g.1.iter().sum::<u32>());
    }
    drop(res);
    he_gpu::pool_only(false);
    let (mut h, mut sm) = (vec![0u32; 257], vec![0i32; 31]);
    hist(&v, &tv, &mut h, &mut sm);
    println!("hist after drop: same {}", h == c.1 && sm == c.2);
}
