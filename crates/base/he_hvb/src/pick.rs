//! Column types chosen from the values, as the HVB1 text generators choose them: integers -> u8 / u16 / i32, numbers on a
//! decimal grid whose range fits -> q16 shown with those decimals, else f32 when exact (or 7 significant digits suffice),
//! else f64.
use crate::types::ColType;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pick {
    pub ty: ColType,
    pub dp: Option<u32>,
    /// q16 only
    pub scale: Option<f64>,
}

const MAX_DP: u32 = 6;

/// The narrowest integer type (u8, u16, i32, u32), or i64 beyond them; the type's missing sentinel (its max) stays free.
pub fn pick_int(v: &[i64]) -> ColType {
    let lo = v.iter().copied().min().unwrap_or(0);
    let hi = v.iter().copied().max().unwrap_or(0);
    if lo >= 0 && hi < u8::MAX as i64 {
        ColType::U8
    } else if lo >= 0 && hi < u16::MAX as i64 {
        ColType::U16
    } else if lo >= i32::MIN as i64 && hi < i32::MAX as i64 {
        ColType::I32
    } else if lo >= 0 && hi < u32::MAX as i64 {
        ColType::U32
    } else {
        ColType::I64
    }
}

fn range(v: &[f64]) -> (f64, f64) {
    v.iter().filter(|x| x.is_finite()).fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), &x| (a.min(x), b.max(x)))
}

/// Smallest number of decimals (at most 6) on whose grid every finite value lies.
pub fn grid_dp(v: &[f64]) -> Option<u32> {
    (0..=MAX_DP).find(|&d| {
        let m = 10f64.powi(d as i32);
        v.iter().filter(|x| x.is_finite()).all(|&x| {
            let y = x * m;
            (y - y.round()).abs() <= 1e-9 * y.abs().max(1.0)
        })
    })
}

fn q16_fits(lo: f64, hi: f64, dp: u32) -> bool {
    !(lo <= hi) || ((hi - lo) * 10f64.powi(dp as i32)).round() <= 65534.0
}

/// Type of numbers meant to be read with `dp` decimals.
pub fn pick_fixed(v: &[f64], dp: u32) -> Pick {
    let (lo, hi) = range(v);
    let inf = v.iter().any(|x| x.is_infinite());
    if !inf && q16_fits(lo, hi, dp) {
        return Pick { ty: ColType::Q16, dp: Some(dp), scale: Some(10f64.powi(-(dp as i32))) };
    }
    let big = lo.abs().max(hi.abs());
    let int_digits = if big >= 1.0 { big.log10().floor() as i64 + 1 } else { 1 };
    let ty = if int_digits + dp as i64 <= 7 { ColType::F32 } else { ColType::F64 };
    Pick { ty, dp: Some(dp), scale: None }
}

/// Type of numbers with no stated precision.
pub fn pick_num(v: &[f64]) -> Pick {
    let (lo, hi) = range(v);
    let inf = v.iter().any(|x| x.is_infinite());
    let nan = v.iter().any(|x| x.is_nan());
    if !inf {
        if let Some(d) = grid_dp(v) {
            if d == 0 && !nan && lo >= i32::MIN as f64 && hi <= u32::MAX as f64 {
                let ints: Vec<i64> = if lo <= hi { vec![lo as i64, hi as i64] } else { vec![] };
                return Pick { ty: pick_int(&ints), dp: None, scale: None };
            }
            if q16_fits(lo, hi, d) {
                return Pick { ty: ColType::Q16, dp: Some(d), scale: Some(10f64.powi(-(d as i32))) };
            }
        }
    }
    let exact = v.iter().all(|&x| x.is_nan() || (x as f32) as f64 == x);
    Pick { ty: if exact { ColType::F32 } else { ColType::F64 }, dp: None, scale: None }
}
