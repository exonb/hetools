//! GPU vs CPU: random exon-sized jobs (with related pairs), DNA and matrix scoring; every result must be identical.
use he_gpu::{sw_batch, Scoring};
use std::time::Instant;

fn rng(s: &mut u64) -> u64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}

fn main() {
    let n: usize = std::env::args().nth(1).and_then(|x| x.parse().ok()).unwrap_or(20000);
    let mut s = 0x9E3779B97F4A7C15u64;
    let mut seqs: Vec<Vec<u8>> = Vec::new();
    for _ in 0..n {
        let len = 30 + (rng(&mut s) % 400) as usize;
        let mut q: Vec<u8> = (0..len).map(|_| b"ACGTN"[(rng(&mut s) % 41 / 10) as usize]).collect();
        seqs.push(q.clone());
        for c in q.iter_mut() {
            if rng(&mut s) % 6 == 0 {
                *c = b"ACGT"[(rng(&mut s) % 4) as usize];
            }
        }
        if rng(&mut s) % 3 == 0 {
            q.drain(len / 3..len / 3 + (rng(&mut s) % 9) as usize);
        }
        seqs.push(q);
    }
    let jobs: Vec<(&[u8], &[u8])> = (0..n).map(|i| (&seqs[2 * i][..], &seqs[(2 * i + 1 + 2 * (i % 7 == 0) as usize) % (2 * n)][..])).collect();
    println!("device: {:?}", he_gpu::device());
    let sc = he_align::Sc::default();
    let _ = sw_batch(&jobs[..2000], &Scoring::Dna(sc), true);
    // the device alone (what it can take), then both targets together
    he_gpu::device_only(true);
    let t = Instant::now();
    let g = sw_batch(&jobs, &Scoring::Dna(sc), true);
    let tg = t.elapsed().as_secs_f64();
    he_gpu::device_only(false);
    let t = Instant::now();
    let both = sw_batch(&jobs, &Scoring::Dna(sc), true);
    let tb = t.elapsed().as_secs_f64();
    let t = Instant::now();
    let c: Vec<(i32, u32, u32)> = he_par::map(&jobs, |j| {
        let r = he_align::sw_end(j.0, j.1, &sc);
        (r.0, r.1 as u32, r.2 as u32)
    });
    let tc = t.elapsed().as_secs_f64();
    let cells: f64 = jobs.iter().map(|j| (j.0.len() * j.1.len()) as f64).sum();
    let bad = g.iter().zip(&c).filter(|(a, b)| a != b).count() + both.iter().zip(&c).filter(|(a, b)| a != b).count();
    println!("dna: {n} jobs {:.2e} cells; gpu {tg:.3}s both {tb:.3}s cpu(pool, sw_end) {tc:.3}s; differ {bad}", cells);
    if let Some(i) = g.iter().zip(&c).position(|(a, b)| a != b) {
        println!("  first: {i} gpu {:?} cpu {:?} lens {} {}", g[i], c[i], jobs[i].0.len(), jobs[i].1.len());
    }
    // matrix: codes 0..24, a random symmetric matrix
    let mut m = [[0i32; 32]; 32];
    for a in 0..32 {
        for b in a..32 {
            let v = if a == b { 4 + (rng(&mut s) % 7) as i32 } else { (rng(&mut s) % 7) as i32 - 4 };
            m[a][b] = v;
            m[b][a] = v;
        }
    }
    let prot: Vec<Vec<u8>> = seqs.iter().map(|x| x.iter().step_by(3).map(|&c| (c as u64 * 2654435761 % 24) as u8).collect()).collect();
    let pj: Vec<(&[u8], &[u8])> = (0..n).map(|i| (&prot[2 * i][..], &prot[2 * i + 1][..])).collect();
    let big: Vec<(&[u8], &[u8])> = pj.iter().cycle().take(n * 8).copied().collect();
    he_gpu::device_only(true);
    let t = Instant::now();
    let g = sw_batch(&big, &Scoring::Mat { m: &m, go: 11, ge: 1 }, true);
    let tg = t.elapsed().as_secs_f64();
    he_gpu::device_only(false);
    let t = Instant::now();
    let both = sw_batch(&big, &Scoring::Mat { m: &m, go: 11, ge: 1 }, true);
    let tb = t.elapsed().as_secs_f64();
    let t = Instant::now();
    let c: Vec<(i32, u32, u32)> = he_par::map(&big, |j| {
        let r = he_align::sw_end_mat(j.0, j.1, &m, 11, 1);
        (r.0, r.1 as u32, r.2 as u32)
    });
    let tc = t.elapsed().as_secs_f64();
    let bad = g.iter().zip(&c).filter(|(a, b)| a != b).count() + both.iter().zip(&c).filter(|(a, b)| a != b).count();
    println!("mat: {} jobs; gpu {tg:.3}s both {tb:.3}s cpu(pool, scalar) {tc:.3}s; differ {bad}", big.len());
}
