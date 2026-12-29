//! heref: build and inspect reference files (he_ref). Files are also built on first use beside their sources; this
//! writes them to a chosen place (e.g. one folder per assembly for a server).
//!
//!   heref seq FA [-o OUT.hseq]
//!       the sequence file of a FASTA (plain or gzip); default beside it
//!   heref anno --gtf GTF [--add NCBI_GTF] [--report ASSEMBLY_REPORT] [--fa FA_OR_HSEQ] [-o OUT.hanno]
//!       the annotation file: the main GTF (Ensembl), optionally NCBI RefSeq merged in
//!   heref seed SEQ.hseq [-o OUT.hseed]
//!       the seed index of a sequence file (sequence search, read alignment); default beside it (seed.hseed in a genome
//!       folder)
//!   heref blast DIR (--seq ACGT... | --fa QUERY.fa) [--max N]
//!       a sequence (the first record of --fa) searched on the genome of a folder (seq.hseq, seed.hseed built when missing):
//!       one CSV row per hit
//!   heref pcr DIR --seq PRIMER [--seq2 PRIMER] [--mm N] [--size MIN-MAX]
//!       primer sites (<= N mismatches, default 2) on the genome of a folder and the products within the size range
//!       (default 50-800): one CSV row per product (HEREF_FULL_SCAN=1: without the seed filter, to check it)
//!   heref info FILE
//!       rows, sources and fingerprints of a .hseq / .hanno file
//!   heref fetch REFS.yml [--only spec,spec]
//!       download the Ensembl GTF + FASTA and the NCBI RefSeq twin of each genome of the list, and build <out>/<spec>/
//!       seq.hseq and anno.hanno (see fetch.rs)
mod fetch;

use he_ref::anno::{self, AnnoFile, Sources};
use he_ref::seq::{self, SeqFile};
use std::path::{Path, PathBuf};
use std::process::exit;
use std::time::Instant;

pub(crate) fn die(e: impl std::fmt::Display) -> ! {
    eprintln!("heref: {e}");
    exit(1)
}

fn main() {
    let mut it = std::env::args().skip(1);
    let cmd = it.next().unwrap_or_default();
    let a = he_cli::parse(it, &[], &["o", "gtf", "add", "report", "fa", "only", "seq", "seq2", "mm", "size", "max"]).unwrap_or_else(|e| die(format!("{e}\n\n{}", he_cli::help(include_str!("main.rs")))));
    let t = Instant::now();
    match cmd.as_str() {
        "seq" => {
            let fa = PathBuf::from(a.pos.first().unwrap_or_else(|| die("seq needs a FASTA")));
            let out = a.get("o").map_or_else(|| he_ref::seq::path_of(&fa), PathBuf::from);
            seq::build(&fa, &out).unwrap_or_else(|e| die(e));
            let f = SeqFile::open(&out).unwrap_or_else(|e| die(e));
            println!("{}: {} records, {:.1} s", out.display(), f.n_chrom(), t.elapsed().as_secs_f64());
        }
        "anno" => {
            let p = |k: &str| a.get(k).map(PathBuf::from);
            let src = Sources { gtf: p("gtf").unwrap_or_else(|| die("anno needs --gtf")), add: p("add"), report: p("report"), fa: p("fa") };
            let out = p("o").unwrap_or_else(|| src.default_path());
            let b = anno::build(&src, &out).unwrap_or_else(|e| die(e));
            println!("{}: {} genes, {} transcripts, {:.1} s", out.display(), b.genes, b.txs, t.elapsed().as_secs_f64());
            if let Some(m) = b.merge {
                println!(
                    "merge: same chain {}, joined tx {}, added tx {}, joined genes {}, NCBI genes kept as aliases {}, added genes {}",
                    m.same_chain, m.joined_tx, m.added_tx, m.joined_genes, m.alias_genes, m.added_genes
                );
                println!("NCBI genes without transcripts: {} joined, {} left out", m.bare_joined, m.bare_left);
                for c in m.chroms.iter().filter(|c| !c.used && c.introns > 0) {
                    println!("  left out {} ({})", c.added, c.why);
                }
            }
        }
        "seed" => {
            let p = PathBuf::from(a.pos.first().unwrap_or_else(|| die("seed needs a sequence file")));
            let s = SeqFile::open(&p).unwrap_or_else(|e| die(e));
            let out = a.get("o").map_or_else(|| he_ref::seed::path_of(&p), PathBuf::from);
            he_ref::seed::build(&s, &out).unwrap_or_else(|e| die(e));
        }
        "blast" => {
            let dir = PathBuf::from(a.pos.first().unwrap_or_else(|| die("blast needs a genome folder")));
            let q: Vec<u8> = match (a.get("seq"), a.get("fa")) {
                (Some(s), _) => s.as_bytes().to_vec(),
                (None, Some(f)) => {
                    let b = he_zip::whole(Path::new(f)).unwrap_or_else(|e| die(e));
                    let r = he_seq::fasta::records(&b);
                    r.first().unwrap_or_else(|| die("no record in --fa")).seq().to_vec()
                }
                _ => die("blast needs --seq or --fa"),
            };
            blast(&dir, &q, a.get("max").and_then(|x| x.parse().ok()).unwrap_or(20));
        }
        "pcr" => {
            let dir = PathBuf::from(a.pos.first().unwrap_or_else(|| die("pcr needs a genome folder")));
            let mut ps: Vec<&[u8]> = vec![a.get("seq").unwrap_or_else(|| die("pcr needs --seq")).as_bytes()];
            ps.extend(a.get("seq2").map(str::as_bytes));
            let mut o = he_ref::pcr::Opts::default();
            if let Some(m) = a.get("mm") {
                o.max_mm = m.parse().unwrap_or_else(|_| die("--mm N"));
            }
            if let Some((x, y)) = a.get("size").and_then(|s| s.split_once('-')) {
                (o.min_size, o.max_size) = (x.parse().unwrap_or_else(|_| die("--size MIN-MAX")), y.parse().unwrap_or_else(|_| die("--size MIN-MAX")));
            }
            o.full_scan = std::env::var_os("HEREF_FULL_SCAN").is_some();
            pcr(&dir, &ps, &o);
        }
        "fetch" => {
            let f = PathBuf::from(a.pos.first().unwrap_or_else(|| die("fetch needs a list (refs.yml)")));
            fetch::run(&f, a.list("only"));
        }
        "info" => {
            let f = PathBuf::from(a.pos.first().unwrap_or_else(|| die("info needs a file")));
            info(&f);
        }
        _ => die(format!("unknown command {cmd:?}\n\n{}", he_cli::help(include_str!("main.rs")))),
    }
}

fn blast(dir: &Path, q: &[u8], max: usize) {
    let seq = SeqFile::open(&dir.join(he_ref::SEQ)).unwrap_or_else(|e| die(e));
    let seed = he_ref::seed::SeedFile::of(&seq, None).unwrap_or_else(|e| die(e));
    let l = he_ref::seed::layout(&seq);
    let t = Instant::now();
    let o = he_ref::search::Opts { max_out: max, ..Default::default() };
    let hits = he_ref::search::search(&seq, &seed, &l, q, &o);
    eprintln!("{} bases, {} hits, {:.3} s", q.len(), hits.len(), t.elapsed().as_secs_f64());
    println!("chrom,strand,q_start,q_end,g_start,g_end,score,bits,evalue,len,ident,mismatch,gap_open,gaps");
    for h in &hits {
        println!(
            "{},{},{},{},{},{},{},{:.1},{:.2e},{},{},{},{},{}",
            seq.name(h.chrom),
            h.strand as char,
            h.q_start + 1,
            h.q_end,
            h.g_start + 1,
            h.g_end,
            h.score,
            h.bits,
            h.evalue,
            h.len,
            h.ident,
            h.mismatch,
            h.gap_open,
            h.gaps
        );
    }
}

fn pcr(dir: &Path, ps: &[&[u8]], o: &he_ref::pcr::Opts) {
    let seq = SeqFile::open(&dir.join(he_ref::SEQ)).unwrap_or_else(|e| die(e));
    let t = Instant::now();
    let f = he_ref::pcr::search(&seq, ps, o);
    // order-free fingerprint of the sites (filter vs full scan)
    let fp = f.sites.iter().fold(0u64, |a, x| {
        let h = (x.chrom as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ x.start.wrapping_mul(0xC2B2_AE3D_27D4_EB4F) ^ ((x.primer as u64) << 56 | (x.strand as u64) << 48 | (x.mm as u64) << 40 | (x.mm3 as u64) << 32);
        a.wrapping_add(h ^ (h >> 29))
    });
    eprintln!("{} sites (fp {fp:016x}), {} products{}, {:.3} s", f.sites.len(), f.products.len(), if f.truncated { " (truncated)" } else { "" }, t.elapsed().as_secs_f64());
    println!("chrom,start,end,size,fwd,fwd_mm,fwd_mm3,rev,rev_mm,rev_mm3");
    for p in &f.products {
        let (a, b) = (&f.sites[p.fwd], &f.sites[p.rev]);
        println!("{},{},{},{},{},{},{},{},{},{}", seq.name(p.chrom), p.start + 1, p.end, p.end - p.start, a.primer + 1, a.mm, a.mm3, b.primer + 1, b.mm, b.mm3);
    }
}

fn info(f: &Path) {
    if let Ok(s) = SeqFile::open(f) {
        let total: u64 = (0..s.n_chrom()).map(|c| s.len(c)).sum();
        println!("sequence file: {} records, {total} bases, content {:016x}", s.n_chrom(), s.content());
        return;
    }
    let a = AnnoFile::open(f).unwrap_or_else(|e| die(e));
    let b = a.block();
    println!("annotation file: {} chromosomes, {} genes, {} transcripts, {} exons, {} names, content {:016x}", b.chrom.rows, b.gene.rows, b.tx.rows, b.exon.rows, b.name.rows, a.content());
    for i in 0..b.source.rows {
        println!("  {} = {}", b.source.key.str(i), b.source.value.str(i));
    }
}
