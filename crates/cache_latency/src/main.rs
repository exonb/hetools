//! Latency of the caches and the memory by the size of the data, and the effective clock of the processor. See README.md.
use std::{arch::asm, hint::black_box, time::Instant};

const SIZES_KB: [usize; 14] = [16, 32, 128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768, 65536, 131072, 262144];
const RUNS: usize = 7;
const LOADS: usize = 4_000_000;
const ADDS: u64 = 200_000_000;

/// one cache line; the first field is the index of the next line
#[repr(align(64))]
#[derive(Clone, Copy)]
struct Line(u32);

/// Nanoseconds of `f`, one value per run, in rising order.
fn times(mut f: impl FnMut()) -> Vec<f64> {
    let mut t: Vec<f64> = (0..RUNS)
        .map(|_| {
            let start = Instant::now();
            f();
            start.elapsed().as_nanos() as f64
        })
        .collect();
    t.sort_by(f64::total_cmp);
    t
}

/// GHz, from a chain of additions that each wait for the one before: one cycle per addition. The two constants alternate and the
/// register is opaque to the compiler, so that no addition is folded away.
fn clock_ghz() -> f64 {
    let t = times(|| {
        let mut x = 0u64;
        for _ in 0..ADDS / 10 {
            #[cfg(target_arch = "x86_64")]
            unsafe {
                asm!("add {0}, 1", "add {0}, 3", "add {0}, 1", "add {0}, 3", "add {0}, 1", "add {0}, 3", "add {0}, 1", "add {0}, 3", "add {0}, 1", "add {0}, 3", inout(reg) x, options(nomem, nostack))
            }
            #[cfg(target_arch = "aarch64")]
            unsafe {
                asm!("add {0}, {0}, #1", "add {0}, {0}, #3", "add {0}, {0}, #1", "add {0}, {0}, #3", "add {0}, {0}, #1", "add {0}, {0}, #3", "add {0}, {0}, #1", "add {0}, {0}, #3", "add {0}, {0}, #1", "add {0}, {0}, #3", inout(reg) x, options(nomem, nostack))
            }
        }
        black_box(x);
    });
    ADDS as f64 / t[0]
}

/// All lines of `kb` kilobytes joined into one cycle in random order, so that the prefetcher cannot guess the next one.
fn cycle(kb: usize, seed: &mut u64) -> Vec<Line> {
    let n = kb * 1024 / size_of::<Line>();
    let mut order: Vec<u32> = (0..n as u32).collect();
    for i in (1..n).rev() {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        order.swap(i, (*seed % (i as u64 + 1)) as usize);
    }
    let mut lines = vec![Line(0); n];
    for i in 0..n {
        lines[order[i] as usize].0 = order[(i + 1) % n];
    }
    lines
}

fn main() {
    let ghz = clock_ghz();
    eprintln!("effective clock: {ghz:.2} GHz");
    println!("kb,ns_min,ns_median,cycles");
    let mut seed = 0x9E37_79B9_7F4A_7C15;
    for kb in SIZES_KB {
        let lines = cycle(kb, &mut seed);
        let mut p = 0u32;
        let mut walk = |loads: usize| {
            for _ in 0..loads {
                p = lines[p as usize].0;
            }
            black_box(p);
        };
        walk(lines.len());
        let t = times(|| walk(LOADS));
        let (min, median) = (t[0] / LOADS as f64, t[RUNS / 2] / LOADS as f64);
        println!("{kb},{min:.2},{median:.2},{:.0}", min * ghz);
    }
}
