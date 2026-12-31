//! Many short parallel rounds, as an EM loop cuts its work (each round a fold over all rows, waited for by the caller): the cost of
//! a round beyond its work is the pool's (queueing the pieces, waking the threads, the end of the group). Also from inside a pool
//! task (a nested loop) and from several pool tasks at once (lanes of fits). Prints the time per round and checks the sums.
//!
//! `cargo run --profile quick --example rounds -p he_par [rows] [rounds] [threads]`
use std::time::Instant;

fn round(rows: &[&[f64]], k: usize, w: &[f64]) -> Vec<f64> {
    he_par::fold_items(
        rows,
        || vec![0.0; k],
        |mut a, l| {
            let t: f64 = l.iter().zip(w).map(|(l, w)| l * w).sum();
            for j in 0..k {
                a[j] += l[j] * w[j] / t;
            }
            a
        },
        |mut a, b| {
            a.iter_mut().zip(&b).for_each(|(x, y)| *x += y);
            a
        },
    )
}

fn serial(lik: &[f64], k: usize, w: &[f64]) -> Vec<f64> {
    let mut a = vec![0.0; k];
    for l in lik.chunks(k) {
        let t: f64 = l.iter().zip(w).map(|(l, w)| l * w).sum();
        for j in 0..k {
            a[j] += l[j] * w[j] / t;
        }
    }
    a
}

fn main() {
    let args: Vec<usize> = std::env::args().skip(1).filter_map(|a| a.parse().ok()).collect();
    let (n, rounds, k) = (args.first().copied().unwrap_or(21_000), args.get(1).copied().unwrap_or(2000), 40);
    he_par::init(args.get(2).copied(), None);
    let lik: Vec<f64> = (0..n * k).map(|i| 1.0 + ((i * 2_654_435_761) % 1000) as f64 / 1000.0).collect();
    let w = vec![1.0 / k as f64; k];
    let want = serial(&lik, k, &w);
    let rows: Vec<&[f64]> = lik.chunks(k).collect();
    let close = |a: &[f64]| a.iter().zip(&want).all(|(x, y)| (x - y).abs() <= 1e-9 * y.abs().max(1.0));
    println!("threads {}, rows {n} x {k}, rounds {rounds}", he_par::width());

    let t = Instant::now();
    for _ in 0..rounds {
        std::hint::black_box(serial(&lik, k, &w));
    }
    let base = t.elapsed().as_secs_f64();
    println!("serial              {:8.3} ms / round", base * 1e3 / rounds as f64);

    let t = Instant::now();
    let mut ok = true;
    for _ in 0..rounds {
        ok &= close(&round(&rows, k, &w));
    }
    println!("from the caller     {:8.3} ms / round  (sums {})", t.elapsed().as_secs_f64() * 1e3 / rounds as f64, if ok { "ok" } else { "WRONG" });

    // the same loop inside a pool task (a nested wait), and in 12 pool tasks side by side
    for lanes in [1usize, 12] {
        let t = Instant::now();
        let oks: Vec<bool> = he_par::map_range(lanes, |_| (0..rounds / lanes.max(1)).all(|_| close(&round(&rows, k, &w))));
        let per = t.elapsed().as_secs_f64() * 1e3 / (rounds / lanes.max(1)) as f64;
        println!("{lanes:2} pool task(s)    {per:8.3} ms / round of each  (sums {})", if oks.iter().all(|&x| x) { "ok" } else { "WRONG" });
    }
    if std::env::var_os("ROUNDS_REPORT").is_some() {
        println!("{}", he_par::global().report());
    }
}
