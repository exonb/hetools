//! `seqcheck X.fa[.gz] [OUT.hseq]`: build the sequence file, then read every record back and compare it with the FASTA base by
//! base (anything but ACGT reads back as 'N', case kept). Prints sizes and timings.
use std::path::PathBuf;
use std::time::Instant;

fn main() -> std::io::Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let fa = PathBuf::from(a.first().expect("seqcheck X.fa [OUT.hseq]"));
    let out = a.get(1).map(PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join("seqcheck.hseq"));
    let t = Instant::now();
    he_ref::seq::build(&fa, &out)?;
    let built = t.elapsed().as_secs_f64();
    let t = Instant::now();
    let f = he_ref::seq::SeqFile::open(&out)?;
    let opened = t.elapsed().as_secs_f64() * 1e3;
    let src = he_zip::whole(&fa)?;
    let recs = he_seq::fasta::records(&src);
    assert_eq!(recs.len(), f.n_chrom(), "record count");
    let t = Instant::now();
    let bad: Vec<String> = he_par::map_range(recs.len(), |i| {
        let r = recs[i];
        let want: Vec<u8> = r.seq().iter().map(|&c| if b"ACGTacgt".contains(&c) { c } else { b'N' }).collect();
        let c = f.chrom(r.name()).expect("name");
        let got = f.fetch(c, 0, f.len(c));
        (got != want).then(|| format!("{} ({} vs {} bases)", r.name(), got.len(), want.len()))
    })
    .into_iter()
    .flatten()
    .collect();
    let checked = t.elapsed().as_secs_f64();
    let bases: u64 = (0..f.n_chrom()).map(|c| f.len(c)).sum();
    let size = std::fs::metadata(&out)?.len();
    println!(
        "{}: {} records, {} bases; file {:.1} MB ({:.3} bytes/base); build {built:.1} s, open {opened:.2} ms, full read-back {checked:.1} s; {}",
        fa.display(),
        f.n_chrom(),
        bases,
        size as f64 / 1e6,
        size as f64 / bases as f64,
        if bad.is_empty() { "all records identical".to_string() } else { format!("DIFFERENT: {}", bad.join(", ")) }
    );
    // a small random-access fetch
    let c = 0;
    let t = Instant::now();
    let s = f.fetch(c, 1_000_000, 1_000_100);
    println!("fetch {}:1000000-1000100 in {:.1} us: {}", f.name(c), t.elapsed().as_secs_f64() * 1e6, String::from_utf8_lossy(&s));
    Ok(())
}
