//! Number formats of the cells.
use std::io::Write;

/// C printf `%.{prec}g`.
pub fn fmt_g(v: f64, prec: usize) -> String {
    if v.is_nan() {
        return "nan".to_string();
    }
    if v.is_infinite() {
        return if v > 0.0 { "inf".to_string() } else { "-inf".to_string() };
    }
    if v == 0.0 {
        return if v.is_sign_negative() { "-0".to_string() } else { "0".to_string() };
    }
    let p = prec.max(1);
    // exponent after rounding to p significant digits
    let e_str = format!("{:.*e}", p - 1, v);
    let (mant, exp) = split_exp(&e_str);
    if exp < -4 || exp >= p as i32 {
        let mant = trim_zeros(mant);
        let sign = if exp < 0 { '-' } else { '+' };
        format!("{}e{}{:02}", mant, sign, exp.abs())
    } else {
        let decimals = (p as i32 - 1 - exp).max(0) as usize;
        let s = format!("{:.*}", decimals, v);
        trim_zeros(&s).to_string()
    }
}

fn split_exp(s: &str) -> (&str, i32) {
    let mut it = s.split('e');
    let m = it.next().unwrap_or("0");
    let e = it.next().unwrap_or("0").parse::<i32>().unwrap_or(0);
    (m, e)
}

fn trim_zeros(s: &str) -> &str {
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.')
    } else {
        s
    }
}

/// The generic numeric cell: 6 significant digits, `NA` for non-finite values.
pub fn num(v: f64) -> String {
    if v.is_finite() {
        fmt_g(v, 6)
    } else {
        "NA".to_string()
    }
}

/// Numbers ([`num`]) joined with `,`.
pub fn nums(v: &[f64]) -> String {
    v.iter().map(|&x| num(x)).collect::<Vec<_>>().join(",")
}

/// f64 as its shortest text that reads back, an integral value without a point: `1`, `0.25`, `0` (also for -0), exponent form
/// outside 1e-5 .. 1e16 (`1e-7`, `2.5e20`), `NaN`, `inf`, `-inf`
pub fn put_f64(x: f64, out: &mut Vec<u8>) {
    if !x.is_finite() {
        return special(x.is_nan(), x > 0.0, out);
    }
    let a = x.abs();
    decimal(a == 0.0 || (1e-5..1e16).contains(&a), out, |o| write!(o, "{x:e}"), |o| write!(o, "{}", x + 0.0))
}

/// f32 likewise, decimal within 1e-6 .. 1e13 (compared as f32)
pub fn put_f32(x: f32, out: &mut Vec<u8>) {
    if !x.is_finite() {
        return special(x.is_nan(), x > 0.0, out);
    }
    let a = x.abs();
    decimal(a == 0.0 || (1e-6f32..1e13f32).contains(&a), out, |o| write!(o, "{x:e}"), |o| write!(o, "{}", x + 0.0))
}

fn special(nan: bool, positive: bool, out: &mut Vec<u8>) {
    out.extend_from_slice(if nan {
        b"NaN"
    } else if positive {
        b"inf"
    } else {
        b"-inf"
    });
}

type W = std::io::Result<()>;

fn decimal(yes: bool, out: &mut Vec<u8>, exp: impl Fn(&mut Vec<u8>) -> W, dec: impl Fn(&mut Vec<u8>) -> W) {
    if !yes {
        let _ = exp(out);
        return;
    }
    let _ = dec(out);
}
