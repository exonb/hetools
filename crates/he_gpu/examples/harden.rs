//! What must not take the program down or change its results (DESIGN.md, Failing safely):
//! `harden fuzz [n]`: kernel modules with random words changed, looking for ones that crash the driver; every call must still
//! return the CPU's results. `harden wrong`: valid modules that compute something else, at once and only after the trial.
//! `harden many MB [s]`: one of several processes on the card, each with a resident table of MB, for s seconds of calls.

use he_gpu::{Arg, KernelDef, Launch};
use std::time::Instant;

fn rng(s: &mut u64) -> u64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}

#[he_gpu::kernel(cost = 64, min = 0)]
fn right(x: Col<u32>, o: Out<u32>) {
    let mut h = x;
    for k in 0..64u32 {
        h = (h ^ (h >> 15)) * 2246822507u32 + k;
    }
    o = h;
}

/// as `right`, but for large x
#[he_gpu::kernel(cost = 64, min = 0)]
fn late(x: Col<u32>, o: Out<u32>) {
    let mut h = x;
    for k in 0..64u32 {
        h = (h ^ (h >> 15)) * 2246822507u32 + k;
    }
    o = if x >= 1000 { h + 1 } else { h };
}

#[he_gpu::kernel(cost = 256, min = 0, math = fast)]
fn many(x: Col<f64>, i: Col<u32>, t: Tab<u32>, o: Out<[f64; 2]>) {
    let mut s = 0.0f64;
    let mut u = 0u32;
    for k in 0..64u32 {
        s += (x + k as f64).ln_gamma() - (x + 0.5).ln();
        u += t[(i * 2654435761u32 + k * 40503) % t.len()] & 255;
    }
    o = [s / 64.0, u as f64];
}

/// `right` over x on both targets, the device's module replaced by `spirv`
fn call(k: &'static KernelDef, x: &[u32]) -> Vec<u32> {
    let one = |i: usize| {
        let mut h = x[i];
        for k in 0..64u32 {
            h = (h ^ (h >> 15)).wrapping_mul(2246822507).wrapping_add(k);
        }
        h
    };
    let l = Launch {
        kernel: k,
        n: x.len(),
        args: &[Arg::Col(&he_gpu::Cols(x))],
        cost: &|_| 64,
        order: None,
        max: u64::MAX,
        min: 0,
        raw: &|i, _, out, _| out[0] = one(i),
    };
    l.share(&one, &|_, g| g.out()[0])
}

fn def(name: String, spirv: Vec<u32>) -> &'static KernelDef {
    let r = &__HE_GPU_RIGHT;
    Box::leak(Box::new(KernelDef { name: name.leak(), spirv: spirv.leak(), rags: r.rags, cols: r.cols, scrs: r.scrs, puts: r.puts, outs: r.outs, put_vals: r.put_vals, ..*r }))
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let num = |i: usize, d: usize| a.get(i).and_then(|v| v.parse().ok()).unwrap_or(d);
    he_gpu::device_only(true);
    match a.get(1).map(|s| s.as_str()) {
        Some("fuzz") => {
            println!("device: {:?}", he_gpu::device());
            let x: Vec<u32> = (0..5000).collect();
            let good = call(&__HE_GPU_RIGHT, &x);
            let mut s = 77u64;
            let mut bad = 0;
            for t in 0..num(2, 40) {
                let mut m = __HE_GPU_RIGHT.spirv.to_vec();
                for _ in 0..1 + rng(&mut s) % 3 {
                    // another operand (an id of the module), past the header
                    let at = 5 + rng(&mut s) as usize % (m.len() - 5);
                    m[at] = if rng(&mut s) & 1 == 0 { rng(&mut s) as u32 % m[3] } else { m[at] ^ 1 << (rng(&mut s) % 32) };
                }
                bad += (call(def(format!("fuzz{t}"), m), &x) != good) as u32;
            }
            println!("fuzz: calls with other results than the CPU's: {bad}; items (device, pool) {:?}", he_gpu::tally());
        }
        Some("wrong") => {
            println!("device: {:?}", he_gpu::device());
            let small: Vec<u32> = (0..200_000).map(|i| i % 1000).collect();
            let large: Vec<u32> = (0..200_000).map(|i| i + 1000).collect();
            he_gpu::pool_only(true);
            let (cs, cl) = (right(&small), right(&large));
            he_gpu::pool_only(false);
            // wrong from its first item: the trial
            let k = def("wrong_at_once".into(), __HE_GPU_LATE.spirv.to_vec());
            println!("wrong at once: results right {}, items (device, pool) {:?}", call(k, &large) == cl, he_gpu::tally());
            // right in its trial, wrong later: the audit
            let k = def("wrong_later".into(), __HE_GPU_LATE.spirv.to_vec());
            println!("right at first: results right {}, items (device, pool) {:?}", call(k, &small) == cs, he_gpu::tally());
            println!("then wrong: results right {}, items (device, pool) {:?}", call(k, &large) == cl, he_gpu::tally());
            // other kernels go on
            println!("another kernel: results right {}, items (device, pool) {:?}", right(&large) == cl, he_gpu::tally());
        }
        Some("many") => {
            he_gpu::device_only(false);
            let t0 = Instant::now();
            let mut s = 3u64;
            let table = he_gpu::Resident::new((0..num(2, 64) << 18).map(|_| rng(&mut s) as u32).collect::<Vec<u32>>());
            let made = t0.elapsed().as_secs_f64();
            let n = 300_000;
            let x: Vec<f64> = (0..n).map(|_| 1.0 + (rng(&mut s) % 100_000) as f64 / 10.0).collect();
            let i: Vec<u32> = (0..n as u32).collect();
            he_gpu::pool_only(true);
            let c = many(&x, &i, &table);
            he_gpu::pool_only(false);
            let (_, p0) = he_gpu::tally();
            let (mut calls, mut bad) = (0, 0);
            let t = Instant::now();
            while t.elapsed().as_secs_f64() < num(3, 5) as f64 {
                let g = many(&x, &i, &table);
                bad += g.iter().zip(&c).filter(|(a, b)| (a[0] - b[0]).abs() > 1e-9 * b[0].abs().max(1.0) || a[1] != b[1]).count();
                calls += 1;
            }
            let (d, p) = he_gpu::tally();
            println!("table {made:.1} s, {calls} calls in {:.1} s, wrong items {bad}, on the device {:.0}%, at the end: {}", t.elapsed().as_secs_f64(), 100.0 * d as f64 / (d + p - p0) as f64, he_gpu::device().unwrap_or("CPU only".into()));
        }
        _ => println!("harden fuzz [n] | wrong | many MB [s]"),
    }
}
