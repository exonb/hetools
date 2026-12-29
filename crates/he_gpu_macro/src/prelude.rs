//! Math the kernels get as methods, written in the kernel subset so both targets run the same code: `exp ln powf ln_1p
//! ln_gamma digamma trigamma powi` on f32 and f64. Vulkan has no f64 exp / ln, and its f32 ones are loose (ln: 2^-21
//! absolute near 1, so ln_1p and likelihood terms would lose their digits); `fast_exp` / `fast_ln` are the GPU's own f32
//! instructions when speed matters more. Only the functions a kernel uses are generated.
//!
//! Float `/` and `sqrt` on the GPU are `__div_*` / `__sqrt_*` (integer long division and digit-by-digit root, correctly
//! rounded as IEEE 754 asks and the CPU does; Vulkan allows 2.5 ulp), so a float kernel gives the same bits on both targets.
//!
//! exp / ln: fdlibm's reductions and polynomials (e_exp.c, e_log.c). ln_gamma / digamma / trigamma (x > 0): the recurrence
//! up to z >= 15 / 14, then the asymptotic series (relative error ~1e-15 in f64). powf (x > 0): exp(y ln x).

/// method name and receiver type -> prelude function
pub fn name(m: &str, f64_: bool) -> Option<&'static str> {
    Some(match (m, f64_) {
        ("exp", true) => "__exp_f64",
        ("ln", true) => "__ln_f64",
        ("powf", true) => "__powf_f64",
        ("ln_1p", true) => "__ln_1p_f64",
        ("ln_gamma", true) => "__ln_gamma_f64",
        ("digamma", true) => "__digamma_f64",
        ("trigamma", true) => "__trigamma_f64",
        ("powi", true) => "__powi_f64",
        ("exp", false) => "__exp_f32",
        ("ln", false) => "__ln_f32",
        ("powf", false) => "__powf_f32",
        ("ln_1p", false) => "__ln_1p_f32",
        ("ln_gamma", false) => "__ln_gamma_f32",
        ("digamma", false) => "__digamma_f32",
        ("trigamma", false) => "__trigamma_f32",
        ("powi", false) => "__powi_f32",
        _ => return None,
    })
}

pub const SRC: &str = r#"
fn __div_f32(a: f32, b: f32) -> f32 {
    let ua = a.to_bits();
    let ub = b.to_bits();
    let s = (ua ^ ub) & 0x8000_0000u32;
    let ea = (ua >> 23) & 255u32;
    let eb = (ub >> 23) & 255u32;
    let mut na = ua & 0x7F_FFFFu32;
    let mut nb = ub & 0x7F_FFFFu32;
    if ea == 255 || eb == 255 || ea == 0 && na == 0 || eb == 0 && nb == 0 {
        let inf_a = ea == 255 && na == 0;
        let inf_b = eb == 255 && nb == 0;
        let zero_a = ea == 0 && na == 0;
        let zero_b = eb == 0 && nb == 0;
        if ea == 255 && na != 0 || eb == 255 && nb != 0 || inf_a && inf_b || zero_a && zero_b {
            return f32::from_bits(0x7FC0_0000u32);
        }
        if inf_a || zero_b {
            return f32::from_bits(s | 0x7F80_0000u32);
        }
        return f32::from_bits(s);
    }
    let mut xa = ea as i32;
    let mut xb = eb as i32;
    if ea == 0 {
        xa = 1;
        while na < 0x80_0000u32 {
            na = na << 1;
            xa -= 1;
        }
    } else {
        na = na | 0x80_0000u32;
    }
    if eb == 0 {
        xb = 1;
        while nb < 0x80_0000u32 {
            nb = nb << 1;
            xb -= 1;
        }
    } else {
        nb = nb | 0x80_0000u32;
    }
    if na < nb {
        na = na << 1;
        xa -= 1;
    }
    let mut q = 0u32;
    let mut r = na;
    for _i in 0..26 {
        q = q << 1;
        if r >= nb {
            r -= nb;
            q = q | 1u32;
        }
        r = r << 1;
    }
    let sticky = r != 0;
    let biased = xa - xb + 127;
    if biased >= 255 {
        return f32::from_bits(s | 0x7F80_0000u32);
    }
    if biased >= 1 {
        let rem = q & 3u32;
        let m = q >> 2;
        let up = rem > 2 || rem == 2 && (sticky || (m & 1u32) == 1);
        return f32::from_bits(s | ((biased as u32) << 23) + m - 0x80_0000u32 + (up as u32));
    }
    let sh = (3 - biased) as u32;
    if sh >= 27 {
        return f32::from_bits(s);
    }
    let m = q >> sh;
    let rem = q & ((1u32 << sh) - 1);
    let half = 1u32 << (sh - 1);
    let up = rem > half || rem == half && (sticky || (m & 1u32) == 1);
    f32::from_bits(s | m + (up as u32))
}

fn __div_f64(a: f64, b: f64) -> f64 {
    let ua = a.to_bits();
    let ub = b.to_bits();
    let s = (ua ^ ub) & 0x8000_0000_0000_0000u64;
    let ea = (ua >> 52) & 2047u64;
    let eb = (ub >> 52) & 2047u64;
    let mut na = ua & 0xF_FFFF_FFFF_FFFFu64;
    let mut nb = ub & 0xF_FFFF_FFFF_FFFFu64;
    if ea == 2047 || eb == 2047 || ea == 0 && na == 0 || eb == 0 && nb == 0 {
        let inf_a = ea == 2047 && na == 0;
        let inf_b = eb == 2047 && nb == 0;
        let zero_a = ea == 0 && na == 0;
        let zero_b = eb == 0 && nb == 0;
        if ea == 2047 && na != 0 || eb == 2047 && nb != 0 || inf_a && inf_b || zero_a && zero_b {
            return f64::from_bits(0x7FF8_0000_0000_0000u64);
        }
        if inf_a || zero_b {
            return f64::from_bits(s | 0x7FF0_0000_0000_0000u64);
        }
        return f64::from_bits(s);
    }
    let mut xa = ea as i32;
    let mut xb = eb as i32;
    if ea == 0 {
        xa = 1;
        while na < 0x10_0000_0000_0000u64 {
            na = na << 1;
            xa -= 1;
        }
    } else {
        na = na | 0x10_0000_0000_0000u64;
    }
    if eb == 0 {
        xb = 1;
        while nb < 0x10_0000_0000_0000u64 {
            nb = nb << 1;
            xb -= 1;
        }
    } else {
        nb = nb | 0x10_0000_0000_0000u64;
    }
    if na < nb {
        na = na << 1;
        xa -= 1;
    }
    let mut q = 0u64;
    let mut r = na;
    for _i in 0..55 {
        q = q << 1;
        if r >= nb {
            r -= nb;
            q = q | 1u64;
        }
        r = r << 1;
    }
    let sticky = r != 0;
    let biased = xa - xb + 1023;
    if biased >= 2047 {
        return f64::from_bits(s | 0x7FF0_0000_0000_0000u64);
    }
    if biased >= 1 {
        let rem = q & 3u64;
        let m = q >> 2;
        let up = rem > 2 || rem == 2 && (sticky || (m & 1u64) == 1);
        return f64::from_bits(s | ((biased as u64) << 52) + m - 0x10_0000_0000_0000u64 + (up as u64));
    }
    let sh = (3 - biased) as u64;
    if sh >= 56 {
        return f64::from_bits(s);
    }
    let m = q >> sh;
    let rem = q & ((1u64 << sh) - 1);
    let half = 1u64 << (sh - 1);
    let up = rem > half || rem == half && (sticky || (m & 1u64) == 1);
    f64::from_bits(s | m + (up as u64))
}

fn __sqrt_f32(a: f32) -> f32 {
    let u = a.to_bits();
    let ex = (u >> 23) & 255u32;
    let mut n = u & 0x7F_FFFFu32;
    if u == 0 || u == 0x8000_0000u32 || ex == 255 && (n != 0 || u < 0x8000_0000u32) {
        return a;
    }
    if u >= 0x8000_0000u32 {
        return f32::from_bits(0x7FC0_0000u32);
    }
    let mut x = ex as i32;
    if ex == 0 {
        x = 1;
        while n < 0x80_0000u32 {
            n = n << 1;
            x -= 1;
        }
    } else {
        n = n | 0x80_0000u32;
    }
    let mut e = x - 150;
    if (e & 1) != 0 {
        n = n << 1;
        e -= 1;
    } else {
        n = n << 2;
        e -= 2;
    }
    let mut q = 0u32;
    let mut r = 0u32;
    for i in 0..26 {
        let sh = 24i32 - 2 * (i as i32);
        let two = if sh >= 0 { (n >> (sh as u32)) & 3u32 } else { 0u32 };
        r = (r << 2) | two;
        let t = (q << 2) | 1u32;
        if r >= t {
            r -= t;
            q = (q << 1) | 1u32;
        } else {
            q = q << 1;
        }
    }
    let sticky = r != 0;
    let biased = (e - 26) / 2 + 25 + 127;
    let rem = q & 3u32;
    let m = q >> 2;
    let up = rem > 2 || rem == 2 && (sticky || (m & 1u32) == 1);
    f32::from_bits(((biased as u32) << 23) + m - 0x80_0000u32 + (up as u32))
}

fn __sqrt_f64(a: f64) -> f64 {
    let u = a.to_bits();
    let ex = (u >> 52) & 2047u64;
    let mut n = u & 0xF_FFFF_FFFF_FFFFu64;
    if u == 0 || u == 0x8000_0000_0000_0000u64 || ex == 2047 && (n != 0 || u < 0x8000_0000_0000_0000u64) {
        return a;
    }
    if u >= 0x8000_0000_0000_0000u64 {
        return f64::from_bits(0x7FF8_0000_0000_0000u64);
    }
    let mut x = ex as i32;
    if ex == 0 {
        x = 1;
        while n < 0x10_0000_0000_0000u64 {
            n = n << 1;
            x -= 1;
        }
    } else {
        n = n | 0x10_0000_0000_0000u64;
    }
    let mut e = x - 1075;
    if (e & 1) != 0 {
        n = n << 3;
        e -= 3;
    } else {
        n = n << 2;
        e -= 2;
    }
    let mut q = 0u64;
    let mut r = 0u64;
    for i in 0..55 {
        let sh = 54i32 - 2 * (i as i32);
        let two = if sh >= 0 { (n >> (sh as u64)) & 3u64 } else { 0u64 };
        r = (r << 2) | two;
        let t = (q << 2) | 1u64;
        if r >= t {
            r -= t;
            q = (q << 1) | 1u64;
        } else {
            q = q << 1;
        }
    }
    let sticky = r != 0;
    let biased = (e - 54) / 2 + 54 + 1023;
    let rem = q & 3u64;
    let m = q >> 2;
    let up = rem > 2 || rem == 2 && (sticky || (m & 1u64) == 1);
    f64::from_bits(((biased as u64) << 52) + m - 0x10_0000_0000_0000u64 + (up as u64))
}
fn __exp_f64(x: f64) -> f64 {
    if x != x {
        return x;
    }
    if x > 709.782712893383973096 {
        return f64::from_bits(0x7FF0000000000000u64);
    }
    if x < -745.13321910194110842 {
        return 0.0f64;
    }
    let kf = if x < 0.0f64 { x * 1.44269504088896338700 - 0.5 } else { x * 1.44269504088896338700 + 0.5 };
    let k = kf as i32;
    let hi = x - (k as f64) * 6.93147180369123816490e-01;
    let lo = (k as f64) * 1.90821492927058770002e-10;
    let r = hi - lo;
    let t = r * r;
    let c = r - t * (1.66666666666666019037e-01 + t * (-2.77777777770155933842e-03 + t * (6.61375632143793436117e-05 + t * (-1.65339022054652515390e-06 + t * 4.13813679705723846039e-08))));
    if k == 0 {
        return 1.0 - ((r * c) / (c - 2.0) - r);
    }
    let y = 1.0 - ((lo - (r * c) / (2.0 - c)) - hi);
    if k > 1023 {
        return f64::from_bits(y.to_bits() + (((k - 1) as i64 as u64) << 52)) * 2.0;
    }
    if k >= -1021 {
        return f64::from_bits(y.to_bits() + ((k as i64 as u64) << 52));
    }
    f64::from_bits(y.to_bits() + (((k + 1000) as i64 as u64) << 52)) * 9.33263618503218878990e-302
}

fn __ln_f64(x0: f64) -> f64 {
    let mut x = x0;
    let mut k: i32 = 0;
    if x != x || x < 0.0f64 {
        return f64::from_bits(0x7FF8000000000000u64);
    }
    if x == 0.0f64 {
        return f64::from_bits(0xFFF0000000000000u64);
    }
    if x == f64::from_bits(0x7FF0000000000000u64) {
        return x;
    }
    if x < 2.2250738585072014e-308 {
        k = -54;
        x = x * 18014398509481984.0;
    }
    let bits = x.to_bits();
    let mut hx = (bits >> 32) as u32;
    k += ((hx >> 20) as i32) - 1023;
    hx = hx & 0x000FFFFF;
    let i = (hx + 0x95F64) & 0x100000;
    x = f64::from_bits((bits & 0xFFFFFFFFu64) | (((hx | (i ^ 0x3FF00000)) as u64) << 32));
    k += (i >> 20) as i32;
    let f = x - 1.0;
    let s = f / (2.0 + f);
    let dk = k as f64;
    let z = s * s;
    let w = z * z;
    let t1 = w * (3.999999999940941908e-01 + w * (2.222219843214978396e-01 + w * 1.531383769920937332e-01));
    let t2 = z * (6.666666666666735130e-01 + w * (2.857142874366239149e-01 + w * (1.818357216161805012e-01 + w * 1.479819860511658591e-01)));
    let r = t2 + t1;
    let ii = (hx as i32 - 0x6147A) | (0x6B851 - hx as i32);
    if ii > 0 {
        let hfsq = 0.5 * f * f;
        return dk * 6.93147180369123816490e-01 - ((hfsq - (s * (hfsq + r) + dk * 1.90821492927058770002e-10)) - f);
    }
    dk * 6.93147180369123816490e-01 - ((s * (f - r) - dk * 1.90821492927058770002e-10) - f)
}

fn __powf_f64(x: f64, y: f64) -> f64 {
    if y == 0.0f64 {
        return 1.0f64;
    }
    if x == 0.0f64 {
        return if y > 0.0f64 { 0.0f64 } else { f64::from_bits(0x7FF0000000000000u64) };
    }
    __exp_f64(y * __ln_f64(x))
}

fn __ln_1p_f64(x: f64) -> f64 {
    let u = 1.0 + x;
    if u == 1.0f64 {
        return x;
    }
    __ln_f64(u) * x / (u - 1.0)
}

fn __ln_gamma_f64(x: f64) -> f64 {
    let mut z = x;
    let mut p = 1.0f64;
    while z < 15.0 {
        p = p * z;
        z = z + 1.0;
    }
    let zi = 1.0 / z;
    let z2 = zi * zi;
    let s = zi * (0.0833333333333333333 + z2 * (-0.00277777777777777778 + z2 * (0.000793650793650793651 + z2 * (-0.000595238095238095238 + z2 * (0.000841750841750841751 + z2 * -0.00191752691752691753)))));
    (z - 0.5) * __ln_f64(z) - z + 0.918938533204672742 + s - __ln_f64(p)
}

fn __digamma_f64(x: f64) -> f64 {
    let mut z = x;
    let mut acc = 0.0f64;
    while z < 14.0 {
        acc = acc - 1.0 / z;
        z = z + 1.0;
    }
    let zi = 1.0 / z;
    let z2 = zi * zi;
    acc + __ln_f64(z) - 0.5 * zi - z2 * (0.0833333333333333333 - z2 * (0.00833333333333333333 - z2 * (0.00396825396825396825 - z2 * (0.00416666666666666667 - z2 * 0.00757575757575757576))))
}

fn __trigamma_f64(x: f64) -> f64 {
    let mut z = x;
    let mut acc = 0.0f64;
    while z < 14.0 {
        acc = acc + 1.0 / (z * z);
        z = z + 1.0;
    }
    let zi = 1.0 / z;
    let z2 = zi * zi;
    acc + zi * (1.0 + zi * (0.5 + zi * (0.166666666666666667 - z2 * (0.0333333333333333333 - z2 * (0.0238095238095238095 - z2 * (0.0333333333333333333 - z2 * 0.0757575757575757576))))))
}

fn __powi_f64(x: f64, n: i32) -> f64 {
    let mut b = x;
    let mut e = n.abs() as u32;
    let mut r = 1.0f64;
    while e > 0 {
        if (e & 1) == 1 {
            r = r * b;
        }
        b = b * b;
        e = e >> 1;
    }
    if n < 0 { 1.0 / r } else { r }
}

fn __exp_f32(x: f32) -> f32 {
    if x != x {
        return x;
    }
    if x > 8.8721679688e+01 {
        return f32::from_bits(0x7F800000u32);
    }
    if x < -1.0397208405e+02 {
        return 0.0f32;
    }
    let kf = if x < 0.0f32 { x * 1.4426950216 - 0.5 } else { x * 1.4426950216 + 0.5 };
    let k = kf as i32;
    let hi = x - (k as f32) * 6.9314575195e-01;
    let lo = (k as f32) * 1.4286067653e-06;
    let r = hi - lo;
    let t = r * r;
    let c = r - t * (1.6666667163e-01 + t * (-2.7777778450e-03 + t * (6.6137559770e-05 + t * (-1.6533901999e-06 + t * 4.1381369442e-08))));
    if k == 0 {
        return 1.0 - ((r * c) / (c - 2.0) - r);
    }
    let y = 1.0 - ((lo - (r * c) / (2.0 - c)) - hi);
    if k > 127 {
        return f32::from_bits(y.to_bits() + (((k - 1) as u32) << 23)) * 2.0;
    }
    if k >= -125 {
        return f32::from_bits(y.to_bits() + ((k as u32) << 23));
    }
    f32::from_bits(y.to_bits() + (((k + 100) as u32) << 23)) * 7.8886090522e-31
}

fn __ln_f32(x0: f32) -> f32 {
    let mut x = x0;
    let mut k: i32 = 0;
    if x != x || x < 0.0f32 {
        return f32::from_bits(0x7FC00000u32);
    }
    if x == 0.0f32 {
        return f32::from_bits(0xFF800000u32);
    }
    if x == f32::from_bits(0x7F800000u32) {
        return x;
    }
    if x < 1.17549435e-38 {
        k = -25;
        x = x * 33554432.0;
    }
    let mut ix = x.to_bits();
    k += ((ix >> 23) as i32) - 127;
    ix = ix & 0x007FFFFF;
    let i = (ix + 0x4AFB20) & 0x800000;
    x = f32::from_bits(ix | (i ^ 0x3F800000));
    k += (i >> 23) as i32;
    let f = x - 1.0;
    let s = f / (2.0 + f);
    let dk = k as f32;
    let z = s * s;
    let w = z * z;
    let t1 = w * (4.0000000596e-01 + w * (2.2222198546e-01 + w * 1.5313838422e-01));
    let t2 = z * (6.6666668653e-01 + w * (2.8571429849e-01 + w * (1.8183572590e-01 + w * 1.4798198640e-01)));
    let r = t2 + t1;
    let ii = (ix as i32 - 0x30A3D0) | (0x35C288 - ix as i32);
    if ii > 0 {
        let hfsq = 0.5 * f * f;
        return dk * 6.9313812256e-01 - ((hfsq - (s * (hfsq + r) + dk * 9.0580006145e-06)) - f);
    }
    dk * 6.9313812256e-01 - ((s * (f - r) - dk * 9.0580006145e-06) - f)
}

fn __powf_f32(x: f32, y: f32) -> f32 {
    if y == 0.0f32 {
        return 1.0f32;
    }
    if x == 0.0f32 {
        return if y > 0.0f32 { 0.0f32 } else { f32::from_bits(0x7F800000u32) };
    }
    __exp_f32(y * __ln_f32(x))
}

fn __ln_1p_f32(x: f32) -> f32 {
    let u = 1.0 + x;
    if u == 1.0f32 {
        return x;
    }
    __ln_f32(u) * x / (u - 1.0)
}

fn __ln_gamma_f32(x: f32) -> f32 {
    let mut z = x;
    let mut p = 1.0f32;
    while z < 8.0 {
        p = p * z;
        z = z + 1.0;
    }
    let zi = 1.0 / z;
    let z2 = zi * zi;
    let s = zi * (0.0833333333 + z2 * (-0.00277777778 + z2 * (0.000793650794 + z2 * -0.000595238095)));
    (z - 0.5) * __ln_f32(z) - z + 0.918938533 + s - __ln_f32(p)
}

fn __digamma_f32(x: f32) -> f32 {
    let mut z = x;
    let mut acc = 0.0f32;
    while z < 6.0 {
        acc = acc - 1.0 / z;
        z = z + 1.0;
    }
    let zi = 1.0 / z;
    let z2 = zi * zi;
    acc + __ln_f32(z) - 0.5 * zi - z2 * (0.0833333333 - z2 * (0.00833333333 - z2 * 0.00396825397))
}

fn __trigamma_f32(x: f32) -> f32 {
    let mut z = x;
    let mut acc = 0.0f32;
    while z < 6.0 {
        acc = acc + 1.0 / (z * z);
        z = z + 1.0;
    }
    let zi = 1.0 / z;
    let z2 = zi * zi;
    acc + zi * (1.0 + zi * (0.5 + zi * (0.166666667 - z2 * (0.0333333333 - z2 * 0.0238095238))))
}

fn __powi_f32(x: f32, n: i32) -> f32 {
    let mut b = x;
    let mut e = n.abs() as u32;
    let mut r = 1.0f32;
    while e > 0 {
        if (e & 1) == 1 {
            r = r * b;
        }
        b = b * b;
        e = e >> 1;
    }
    if n < 0 { 1.0 / r } else { r }
}

fn __p_bad(x: f32) -> bool {
    (x.to_bits() & 0x7F80_0000u32) == 0x7F80_0000u32
}

fn __p_ts(a: f32, b: f32) -> [f32; 2] {
    let s = a + b;
    let v = s - a;
    [s, (a - (s - v)) + (b - v)]
}

fn __p_fs(a: f32, b: f32) -> [f32; 2] {
    let s = a + b;
    [s, b - (s - a)]
}

fn __p_tp(a: f32, b: f32) -> [f32; 2] {
    let p = a * b;
    let ca = a * 4097.0;
    let ah = ca - (ca - a);
    let al = a - ah;
    let cb = b * 4097.0;
    let bh = cb - (cb - b);
    let bl = b - bh;
    [p, ((ah * bh - p) + ah * bl + al * bh) + al * bl]
}

fn __p_neg(a: [f32; 2]) -> [f32; 2] {
    [-a[0], -a[1]]
}

fn __p_add(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    let s = __p_ts(a[0], b[0]);
    if __p_bad(s[0]) {
        return [s[0], 0.0];
    }
    let t = __p_ts(a[1], b[1]);
    let u = __p_fs(s[0], s[1] + t[0]);
    __p_fs(u[0], u[1] + t[1])
}

fn __p_sub(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    __p_add(a, [-b[0], -b[1]])
}

fn __p_addf(a: [f32; 2], b: f32) -> [f32; 2] {
    let s = __p_ts(a[0], b);
    if __p_bad(s[0]) {
        return [s[0], 0.0];
    }
    __p_fs(s[0], s[1] + a[1])
}

fn __p_mul(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    let p = __p_tp(a[0], b[0]);
    if __p_bad(p[0]) {
        return [p[0], 0.0];
    }
    __p_fs(p[0], p[1] + (a[0] * b[1] + a[1] * b[0]))
}

fn __p_mulf(a: [f32; 2], b: f32) -> [f32; 2] {
    let p = __p_tp(a[0], b);
    if __p_bad(p[0]) {
        return [p[0], 0.0];
    }
    __p_fs(p[0], p[1] + a[1] * b)
}

fn __p_div(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    let q1 = a[0] / b[0];
    if __p_bad(q1) || q1 == 0.0 {
        return [q1, 0.0];
    }
    let r = __p_sub(a, __p_mulf(b, q1));
    let q2 = r[0] / b[0];
    let r2 = __p_sub(r, __p_mulf(b, q2));
    __p_addf(__p_fs(q1, q2), r2[0] / b[0])
}

fn __p_sqrt(a: [f32; 2]) -> [f32; 2] {
    if a[0] < 0.0 {
        return [f32::from_bits(0x7FC0_0000u32), 0.0];
    }
    if __p_bad(a[0]) || a[0] == 0.0 {
        return [a[0], 0.0];
    }
    let x = a[0].sqrt();
    let r = __p_sub(a, __p_tp(x, x));
    __p_fs(x, r[0] / (x + x))
}

fn __p_lt(a: [f32; 2], b: [f32; 2]) -> bool {
    a[0] < b[0] || a[0] == b[0] && a[1] < b[1]
}

fn __p_le(a: [f32; 2], b: [f32; 2]) -> bool {
    a[0] < b[0] || a[0] == b[0] && a[1] <= b[1]
}

fn __p_eq(a: [f32; 2], b: [f32; 2]) -> bool {
    a[0] == b[0] && a[1] == b[1]
}

fn __p_abs(a: [f32; 2]) -> [f32; 2] {
    if a[0] < 0.0 || a[0] == 0.0 && a[1] < 0.0 { [-a[0], -a[1]] } else { a }
}

fn __p_min(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    if __p_lt(b, a) || a[0] != a[0] { b } else { a }
}

fn __p_max(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    if __p_lt(a, b) || a[0] != a[0] { b } else { a }
}

fn __p_floor(a: [f32; 2]) -> [f32; 2] {
    if __p_bad(a[0]) {
        return a;
    }
    let f = a[0].floor();
    __p_fs(f, ((a[0] - f) + a[1]).floor())
}

fn __p_ceil(a: [f32; 2]) -> [f32; 2] {
    let f = __p_floor([-a[0], -a[1]]);
    [-f[0], -f[1]]
}

fn __p_to_i32(a: [f32; 2]) -> i32 {
    let b = __p_abs(a);
    let f = b[0].floor();
    let v = (f as i32) + (((b[0] - f) + b[1]).floor() as i32);
    if a[0] < 0.0 { -v } else { v }
}

fn __p_to_u32(a: [f32; 2]) -> u32 {
    if a[0] < 0.0 {
        return 0u32;
    }
    let f = a[0].floor();
    (f as u32) + ((((a[0] - f) + a[1]).floor() as i32) as u32)
}

fn __p_to_i64(a: [f32; 2]) -> i64 {
    let b = __p_abs(a);
    let f = b[0].floor();
    let v = (f as i64) + (((b[0] - f) + b[1]).floor() as i64);
    if a[0] < 0.0 { -v } else { v }
}

fn __p_to_u64(a: [f32; 2]) -> u64 {
    if a[0] < 0.0 {
        return 0u64;
    }
    let f = a[0].floor();
    (f as u64) + ((((a[0] - f) + a[1]).floor() as i64) as u64)
}

fn __p_from_u32(v: u32) -> [f32; 2] {
    __p_fs(((v >> 16) as f32) * 65536.0, (v & 0xFFFFu32) as f32)
}

fn __p_from_i32(v: i32) -> [f32; 2] {
    __p_fs(((v >> 16) as f32) * 65536.0, (v & 0xFFFF) as f32)
}

fn __p_from_u64(v: u64) -> [f32; 2] {
    let h = __p_from_u32((v >> 32) as u32);
    __p_add([h[0] * 4294967296.0, h[1] * 4294967296.0], __p_from_u32(v as u32))
}

fn __p_from_i64(v: i64) -> [f32; 2] {
    let h = __p_from_i32((v >> 32) as i32);
    __p_add([h[0] * 4294967296.0, h[1] * 4294967296.0], __p_from_u32(v as u32))
}

fn __p_ldexp(a: [f32; 2], k: i32) -> [f32; 2] {
    let c = k.clamp(-250, 250);
    let h = c / 2;
    let p = f32::from_bits(((h + 127) as u32) << 23);
    let q = f32::from_bits(((c - h + 127) as u32) << 23);
    let x = a[0] * p * q;
    if __p_bad(x) {
        return [x, 0.0];
    }
    [x, a[1] * p * q]
}

fn __p_unpack(w: [u32; 2]) -> [f32; 2] {
    let hi = w[1];
    let e = ((hi >> 20) & 2047u32) as i32;
    let sg = hi & 0x8000_0000u32;
    let mh = hi & 0xF_FFFFu32;
    if e == 2047 {
        let nan = if (mh | w[0]) != 0 { 0x40_0000u32 } else { 0u32 };
        return [f32::from_bits(sg | 0x7F80_0000u32 | nan), 0.0];
    }
    if e == 0 {
        return [f32::from_bits(sg), 0.0];
    }
    let a = ((0x80_0000u32 | (mh << 3) | (w[0] >> 29)) as f32) * 1.1920928955078125e-7;
    let b = ((w[0] & 0x1FFF_FFFFu32) as f32) * 2.220446049250313e-16;
    let r = __p_ldexp(__p_fs(a, b), e - 1023);
    if sg != 0 { [-r[0], -r[1]] } else { r }
}

fn __p_pack(p: [f32; 2]) -> [u32; 2] {
    let u = p[0].to_bits();
    let sg = u & 0x8000_0000u32;
    let ex = (u >> 23) & 255u32;
    if ex == 255 {
        let nan = if (u & 0x7F_FFFFu32) != 0 { 0x8_0000u32 } else { 0u32 };
        return [0u32, sg | 0x7FF0_0000u32 | nan];
    }
    if (u & 0x7FFF_FFFFu32) == 0 {
        return [0u32, sg];
    }
    let mut h = p[0];
    let mut l = p[1];
    let mut adj = 0i32;
    if ex < 60 {
        h = h * 281474976710656.0;
        l = l * 281474976710656.0;
        adj = -48;
    }
    let uh = h.to_bits();
    let ul = l.to_bits();
    let mut e = ((uh >> 23) & 255u32) as i32;
    let mh = (uh & 0x7F_FFFFu32) | 0x80_0000u32;
    let el = ((ul >> 23) & 255u32) as i32;
    let ml = (ul & 0x7F_FFFFu32) | 0x80_0000u32;
    let d = e - el;
    let mut lw = 0u32;
    if el != 0 && d >= 21 && d < 61 {
        if d <= 29 {
            lw = ml << ((29 - d) as u32);
        } else {
            lw = ml >> ((d - 29) as u32);
        }
    }
    let mut m1 = mh >> 3;
    let mut m0 = mh << 29;
    if lw != 0 {
        if (ul ^ uh) >> 31 == 0 {
            let t = m0 + lw;
            if t < m0 {
                m1 += 1;
            }
            m0 = t;
            if m1 >= 0x20_0000u32 {
                m0 = (m0 >> 1) | (m1 << 31);
                m1 = m1 >> 1;
                e += 1;
            }
        } else {
            let t = m0 - lw;
            if t > m0 {
                m1 -= 1;
            }
            m0 = t;
            if m1 < 0x10_0000u32 {
                m1 = (m1 << 1) | (m0 >> 31);
                m0 = m0 << 1;
                e -= 1;
            }
        }
    }
    [m0, sg | (((e + 896 + adj) as u32) << 20) | (m1 & 0xF_FFFFu32)]
}

fn __p_of_bits64(v: u64) -> [f32; 2] {
    __p_unpack([v as u32, (v >> 32) as u32])
}

fn __p_bits64(a: [f32; 2]) -> u64 {
    let w = __p_pack(a);
    (w[0] as u64) | ((w[1] as u64) << 32)
}

fn __p_expm1r(r: [f32; 2]) -> [f32; 2] {
    let x = [r[0] * 0.0625, r[1] * 0.0625];
    let h = x[0];
    let h2 = h * h;
    let tail = h2 * h2 * (0.041666668 + h * (0.008333334 + h * (0.0013888889 + h * 0.0001984127)));
    let c = __p_addf(__p_mul(x, [0.16666667, -4.967054e-9]), 0.5);
    let mut e = __p_add(x, __p_addf(__p_mul(__p_mul(x, x), c), tail));
    for _i in 0..4 {
        e = __p_mul(e, __p_addf(e, 2.0));
    }
    e
}

fn __p_exp(x: [f32; 2]) -> [f32; 2] {
    let h = x[0];
    if h != h {
        return [h, 0.0];
    }
    if h > 89.0 {
        return [f32::from_bits(0x7F80_0000u32), 0.0];
    }
    if h < -104.0 {
        return [0.0, 0.0];
    }
    let kf = if h < 0.0 { h * 1.442695 - 0.5 } else { h * 1.442695 + 0.5 };
    let k = kf as i32;
    let r = __p_sub(x, __p_mulf([0.6931472, -1.9046542e-9], k as f32));
    __p_ldexp(__p_addf(__p_expm1r(r), 1.0), k)
}

fn __p_ln(x: [f32; 2]) -> [f32; 2] {
    let h = x[0];
    if h != h || h < 0.0 {
        return [f32::from_bits(0x7FC0_0000u32), 0.0];
    }
    if h == 0.0 {
        return [f32::from_bits(0xFF80_0000u32), 0.0];
    }
    if __p_bad(h) {
        return [h, 0.0];
    }
    let y0 = __ln_f32(h);
    let kf = if y0 < 0.0 { y0 * 1.442695 - 0.5 } else { y0 * 1.442695 + 0.5 };
    let k = kf as i32;
    let xs = __p_ldexp(x, -k);
    let em = __p_expm1r(__p_addf(__p_mulf([0.6931472, -1.9046542e-9], k as f32), -y0));
    __p_addf(__p_add(__p_addf(xs, -1.0), __p_mul(xs, em)), y0)
}

fn __p_ln_1p(x: [f32; 2]) -> [f32; 2] {
    let h = x[0];
    if h > -0.25 && h < 0.4 {
        let y0 = __ln_1p_f32(h);
        let em = __p_expm1r([-y0, 0.0]);
        return __p_addf(__p_add(__p_add(x, em), __p_mul(x, em)), y0);
    }
    __p_ln(__p_addf(x, 1.0))
}

fn __p_powf(x: [f32; 2], y: [f32; 2]) -> [f32; 2] {
    if y[0] == 0.0 {
        return [1.0, 0.0];
    }
    if x[0] == 0.0 {
        return [if y[0] > 0.0 { 0.0 } else { f32::from_bits(0x7F80_0000u32) }, 0.0];
    }
    __p_exp(__p_mul(y, __p_ln(x)))
}

fn __p_powi(x: [f32; 2], n: i32) -> [f32; 2] {
    let mut b = x;
    let mut e = n.abs() as u32;
    let mut r = [1.0f32, 0.0f32];
    while e > 0 {
        if (e & 1) == 1 {
            r = __p_mul(r, b);
        }
        b = __p_mul(b, b);
        e = e >> 1;
    }
    if n < 0 { __p_div([1.0, 0.0], r) } else { r }
}

fn __p_ln_gamma(x: [f32; 2]) -> [f32; 2] {
    let mut z = x;
    let mut p = [1.0f32, 0.0f32];
    while z[0] < 12.0 {
        p = __p_mul(p, z);
        z = __p_addf(z, 1.0);
    }
    let zi = __p_div([1.0, 0.0], z);
    let z2 = __p_mul(zi, zi);
    let w = z2[0];
    let t = w * w * (0.0007936508 + w * (-0.0005952381 + w * (0.0008417508 + w * -0.0019175269)));
    let s = __p_mul(zi, __p_addf(__p_add([0.083333336, -2.483527e-9], __p_mul(z2, [-0.0027777778, 6.726219e-11])), t));
    let a = __p_sub(__p_mul(__p_addf(z, -0.5), __p_ln(z)), z);
    __p_sub(__p_add(a, __p_add([0.9189385, 1.5634177e-8], s)), __p_ln(p))
}

fn __p_digamma(x: [f32; 2]) -> [f32; 2] {
    let mut z = x;
    let mut n = [0.0f32, 0.0f32];
    let mut d = [1.0f32, 0.0f32];
    while z[0] < 12.0 {
        n = __p_add(__p_mul(n, z), d);
        d = __p_mul(d, z);
        z = __p_addf(z, 1.0);
    }
    let zi = __p_div([1.0, 0.0], z);
    let z2 = __p_mul(zi, zi);
    let w = z2[0];
    let t = w * w * (0.003968254 + w * (-0.004166667 + w * (0.007575758 + w * -0.021092796)));
    let s = __p_mul(z2, __p_addf(__p_add([0.083333336, -2.483527e-9], __p_mul(z2, [-0.008333334, 4.346172e-10])), t));
    let a = __p_sub(__p_sub(__p_ln(z), [zi[0] * 0.5, zi[1] * 0.5]), s);
    __p_sub(a, __p_div(n, d))
}

fn __p_trigamma(x: [f32; 2]) -> [f32; 2] {
    let mut z = x;
    let mut n = [0.0f32, 0.0f32];
    let mut d = [1.0f32, 0.0f32];
    while z[0] < 12.0 {
        let q = __p_mul(z, z);
        n = __p_add(__p_mul(n, q), d);
        d = __p_mul(d, q);
        z = __p_addf(z, 1.0);
    }
    let zi = __p_div([1.0, 0.0], z);
    let z2 = __p_mul(zi, zi);
    let w = z2[0];
    let t = w * w * (0.023809524 + w * (-0.033333335 + w * (0.07575758 + w * -0.25311354)));
    let c = __p_addf(__p_add([0.16666667, -4.967054e-9], __p_mul(z2, [-0.033333335, 1.7384688e-9])), t);
    let s = __p_mul(zi, __p_add(__p_addf([zi[0] * 0.5, zi[1] * 0.5], 1.0), __p_mul(z2, c)));
    __p_add(s, __p_div(n, d))
}
"#;
