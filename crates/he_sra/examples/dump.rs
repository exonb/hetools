//! FASTQ of a run, as fasterq-dump --split-files: `dump RUN.sra OUT_PREFIX [MAX_SPOTS [FIRST_SPOT]]` writes OUT_PREFIX_1.fq
//! (and _2.fq for pairs), deflines `@ACC.SPOT SPOT length=L`.
use std::io::Write;

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let run = he_sra::Run::open(std::path::Path::new(&a[1]))?;
    let (first, end) = run.spots();
    let first = a.get(4).map_or(first, |x| x.parse::<i64>().unwrap().max(first));
    let last = a.get(3).map_or(end, |x| (first + x.parse::<i64>().unwrap()).min(end));
    let ranges: Vec<(i64, i64)> = run.ranges(100_000).into_iter().filter(|r| r.0 < last && r.1 > first).collect();
    let t = std::time::Instant::now();
    let mut w: Vec<_> = (0..if run.paired() { 2 } else { 1 })
        .map(|m| std::io::BufWriter::new(std::fs::File::create(format!("{}_{}.fq", a[2], m + 1)).unwrap()))
        .collect();
    let mut n = 0u64;
    for p in ranges.chunks(4 * he_par::width()).flat_map(|c| he_par::map(c, |&(f, e)| run.decode(f.max(first), e.min(last)))) {
        let p = p?;
        for (m, w) in w.iter_mut().enumerate() {
            for (name, s, q) in &p.mates[m] {
                let spot = name.rsplit('.').next().unwrap();
                writeln!(w, "@{name} {spot} length={}", s.len())?;
                w.write_all(s)?;
                w.write_all(b"\n+\n")?;
                w.write_all(q)?;
                w.write_all(b"\n")?;
            }
        }
        n += p.mates[0].len() as u64;
    }
    eprintln!("{n} spots of {} ({first}..{end}) in {:.1}s", run.accession(), t.elapsed().as_secs_f64());
    Ok(())
}
