//! Device results against the CPU's: what an item gives on the CPU, as the words the device writes, and whether they agree.

use crate::lane::Got;
use crate::types::{KernelDef, Val, Word};
use std::sync::atomic::AtomicU32;

/// The kernel's own CPU translation of item `i` as device words: (item, accumulators, out words, put words back to back).
pub type Raw<'a> = &'a (dyn Fn(usize, &[Vec<AtomicU32>], &mut [u32], &mut Vec<u32>) + Sync);

/// One item's words as the CPU computes them.
pub struct Want {
    out: Vec<u32>,
    put: Vec<u32>,
}

/// Accumulators of the kernel's lengths, zero.
pub fn accs(lens: impl Iterator<Item = usize>) -> Vec<Vec<AtomicU32>> {
    lens.map(|n| (0..n).map(|_| AtomicU32::new(0)).collect()).collect()
}

pub fn want(k: &KernelDef, raw: Raw, i: usize, accs: &[Vec<AtomicU32>]) -> Want {
    let mut w = Want { out: vec![0; k.out_words as usize], put: Vec::new() };
    raw(i, accs, &mut w.out, &mut w.put);
    w
}

/// How the device's results of an item differ from the CPU's, None: they agree.
pub fn differ(k: &KernelDef, w: &Want, g: &Got) -> Option<String> {
    let short = || Some("results of another size".to_string());
    if g.out().len() != w.out.len() {
        return short();
    }
    if let (Some(&a), Some(&b)) = (g.out().get(k.back as usize), w.out.get(k.back as usize)) {
        if a != b {
            return Some("given back on one target only".into());
        }
        // given back: the CPU does the item, its other results are not used
        if a != 0 {
            return None;
        }
    }
    for &(slot, ref v) in k.outs {
        let r = slot as usize..(slot + v.words) as usize;
        let (Some(a), Some(b)) = (g.out().get(r.clone()), w.out.get(r)) else { return short() };
        if let Some(e) = words_differ(v, a, b) {
            return Some(e);
        }
    }
    let mut at = 0;
    for (p, v) in k.put_vals.iter().enumerate() {
        let a = g.put(p);
        let Some(b) = w.put.get(at..at + a.len()) else { return short() };
        at += a.len();
        if let Some(e) = words_differ(v, a, b) {
            return Some(e);
        }
    }
    (at != w.put.len()).then(short).flatten()
}

fn words_differ(v: &Val, dev: &[u32], cpu: &[u32]) -> Option<String> {
    if v.tol == f64::INFINITY || dev == cpu {
        return None;
    }
    let off = |a: f64, b: f64| !(a == b && v.tol > 0.0 || a.is_nan() && b.is_nan() || (a - b).abs() <= v.tol * b.abs().max(1.0) && v.tol > 0.0);
    let say = |a: String, b: String| Some(format!("{a} on the device, {b} on the CPU"));
    match v.word {
        Word::Bits => dev.iter().zip(cpu).find(|(a, b)| a != b).and_then(|(a, b)| say(format!("{a:#x}"), format!("{b:#x}"))),
        Word::F32 => {
            let f = |x: u32| f32::from_bits(x);
            dev.iter().zip(cpu).find(|(a, b)| a != b && off(f(**a) as f64, f(**b) as f64)).and_then(|(a, b)| say(format!("{:e}", f(*a)), format!("{:e}", f(*b))))
        }
        Word::F64 => {
            let f = |x: &[u32]| x.iter().rev().fold(0u64, |s, &w| s << 32 | w as u64);
            dev.chunks(2).zip(cpu.chunks(2)).map(|(a, b)| (f64::from_bits(f(a)), f64::from_bits(f(b)))).find(|&(a, b)| a.to_bits() != b.to_bits() && off(a, b)).and_then(|(a, b)| say(format!("{a:e}"), format!("{b:e}")))
        }
    }
}

/// `AUDIT` positions spread over 0..n: one in each of as many equal parts, moving with `seed`.
pub fn spread(n: usize, seed: u64) -> impl Iterator<Item = usize> {
    const AUDIT_ITEMS: usize = 8;
    let k = AUDIT_ITEMS.min(n);
    let mut s = seed | 1;
    (0..k).map(move |t| {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        let (lo, hi) = (t * n / k, (t + 1) * n / k);
        lo + (s >> 8) as usize % (hi - lo).max(1)
    })
}
