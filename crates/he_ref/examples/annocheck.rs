//! `annocheck --gtf G [--add A] [--report R] [--fa F.hseq|F.fa] -o OUT.hanno [--q NAME,..]`: build an annotation file, print what
//! the merge did per chromosome, the table sizes and a few query timings.
use he_ref::anno::{build, AnnoFile, Sources};
use std::path::PathBuf;
use std::time::Instant;

fn main() -> std::io::Result<()> {
    let mut a = std::env::args().skip(1);
    let (mut src, mut out, mut qs) = (Sources::default(), PathBuf::new(), vec!["Nexn".to_string(), "Ttn".into(), "Actb".into()]);
    while let Some(k) = a.next() {
        let mut v = || a.next().map(PathBuf::from).expect("value");
        match k.as_str() {
            "--gtf" => src.gtf = v(),
            "--add" => src.add = Some(v()),
            "--report" => src.report = Some(v()),
            "--fa" => src.fa = Some(v()),
            "-o" => out = v(),
            "--q" => qs = v().to_string_lossy().split(',').map(String::from).collect(),
            x => panic!("unknown {x}"),
        }
    }
    let t = Instant::now();
    let b = build(&src, &out)?;
    println!("built {} genes, {} transcripts in {:.1} s", b.genes, b.txs, t.elapsed().as_secs_f64());
    if let Some(m) = &b.merge {
        println!(
            "merge: same chain {}, joined tx {}, added tx {}, joined genes {}, NCBI genes kept as aliases {}, added genes {}",
            m.same_chain, m.joined_tx, m.added_tx, m.joined_genes, m.alias_genes, m.added_genes
        );
        let (used, out_c): (Vec<_>, Vec<_>) = m.chroms.iter().partition(|c| c.used);
        let sum = |v: &[&he_ref::anno::merge::ChromCheck]| v.iter().fold((0, 0, 0, 0), |a, c| (a.0 + c.introns, a.1 + c.same, a.2 + c.canonical.map_or(0, |x| x.0), a.3 + c.canonical.map_or(0, |x| x.1)));
        let (i, s, k, n) = sum(&used);
        println!("  used {} chromosomes: {s} of {i} added introns are main introns ({:.1}%), {k} of {n} canonical ({:.2}%)", used.len(), 100.0 * s as f64 / i.max(1) as f64, 100.0 * k as f64 / n.max(1) as f64);
        for c in used.iter().filter(|c| c.introns > 0 && (c.same * 2 < c.introns || c.canonical.is_some_and(|(k, n)| k * 100 < n * 97))) {
            println!("  low: {} -> {:?}: {} of {} shared, canonical {:?}", c.added, c.main, c.same, c.introns, c.canonical);
        }
        let (i, _, _, _) = sum(&out_c);
        println!("  left out {} chromosomes ({i} introns):", out_c.len());
        for c in out_c.iter().take(12) {
            println!("    {} ({})", c.added, c.why);
        }
    }
    let t = Instant::now();
    let f = AnnoFile::open(&out)?;
    println!("file {:.1} MB, open {:.2} ms", std::fs::metadata(&out)?.len() as f64 / 1e6, t.elapsed().as_secs_f64() * 1e3);
    let bl = f.block();
    println!(
        "rows: chrom {} gene {} tx {} exon {} cds {} intron {} junction {} site {} name {}",
        bl.chrom.rows, bl.gene.rows, bl.tx.rows, bl.exon.rows, bl.cds.rows, bl.intron.rows, bl.junction.rows, bl.site.rows, bl.name.rows
    );
    for q in &qs {
        let t = Instant::now();
        let hits = f.find(q);
        let us = t.elapsed().as_secs_f64() * 1e6;
        for (kind, row) in hits.iter().filter(|h| h.0 <= 2).map(|&(k, r)| (k, if k == 2 { bl.tx.gene[r] as usize } else { r })).take(2) {
            let g = &bl.gene;
            let (lo, hi) = (g.tx_lo[row] as usize, g.tx_hi[row] as usize);
            let n_ncbi = (lo..hi).filter(|&t| bl.tx.tags[t] & 64 != 0).count();
            let n_added = (lo..hi).filter(|&t| bl.tx.tags[t] & 32 == 0).count();
            println!(
                "{q} ({us:.1} us): kind {kind} gene {} {} {}:{}-{} {} | {} tx ({} with NCBI, {} added), {} exons, main {} | ncbi {} {} | {}",
                g.id.str(row),
                g.symbol.str(row),
                f.chrom_name(g.chrom[row] as usize),
                g.start[row],
                g.end[row],
                ["+", "-", "."][g.strand[row] as usize],
                hi - lo,
                n_ncbi,
                n_added,
                g.exon_hi[row] - g.exon_lo[row],
                if g.main_tx[row] == u32::MAX { "-".into() } else { bl.tx.id.str(g.main_tx[row] as usize).to_string() },
                g.ncbi_id.str(row),
                g.ncbi_symbol.str(row),
                g.desc.str(row)
            );
        }
    }
    // region batch: 100k random 1-kb windows on the first chromosome
    let c = 0;
    let len = bl.chrom.len[c] as u32;
    let mut s: u64 = 1;
    let mut q: Vec<(u32, u32)> = (0..100_000)
        .map(|_| {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let a = ((s >> 33) % len as u64) as u32;
            (a, a + 1000)
        })
        .collect();
    q.sort_unstable();
    let t = Instant::now();
    let mut n = 0usize;
    f.genes_overlapping_batch(c, &q, |_, r| n += r.len());
    let batch = t.elapsed().as_secs_f64() * 1e3;
    let t = Instant::now();
    let mut m = 0usize;
    let mut buf = vec![];
    for &(a, b) in &q {
        buf.clear();
        f.genes_overlapping(c, a, b, &mut buf);
        m += buf.len();
    }
    println!("100k windows on {}: batch {batch:.1} ms, one by one {:.1} ms, {n} = {m} hits", f.chrom_name(c), t.elapsed().as_secs_f64() * 1e3);
    Ok(())
}
