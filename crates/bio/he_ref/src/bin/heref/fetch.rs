//! `heref fetch REFS.yml`: the reference genomes of a list, downloaded and built.
//!
//! Per genome: the Ensembl GTF and genome FASTA (primary assembly, else top level) of a release; the GenBank assembly the GTF
//! names (`#!genome-build-accession`) asks NCBI for its RefSeq twin (`paired_accession`), and when that has a RefSeq
//! annotation its GTF and assembly report come too. Then `<out>/<spec>/seq.hseq` and `<out>/<spec>/anno.hanno` (Ensembl with
//! RefSeq merged in) are built, each only when its sources changed. Files already downloaded are kept; every download is
//! appended to `<src>/<spec>/fetched.csv` (the record of where each file came from).
use he_ref::anno::{AnnoFile, Sources};
use he_ref::seq::SeqFile;
use he_yml::Yml;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

const ENSEMBL: &str = "https://ftp.ensembl.org/pub";
const NCBI_FTP: &str = "https://ftp.ncbi.nlm.nih.gov/genomes/all";
const NCBI_API: &str = "https://api.ncbi.nlm.nih.gov/datasets/v2/genome/accession";

/// The list (`refs.yml`). Relative paths are taken from the file's folder.
#[derive(Yml, Clone, Debug)]
#[rec(strict)]
pub struct Refs {
    /// downloads: `<src>/<spec>/`
    pub src: PathBuf,
    /// built files: `<out>/<spec>/seq.hseq`, `anno.hanno`
    pub out: PathBuf,
    /// Ensembl release of the genomes that name none
    pub ensembl: u32,
    pub genomes: Vec<Genome>,
}

impl Default for Refs {
    fn default() -> Refs {
        Refs { src: "refsrc".into(), out: "genome".into(), ensembl: 116, genomes: vec![] }
    }
}

#[derive(Yml, Clone, Debug, Default)]
#[rec(strict)]
pub struct Genome {
    /// the folder name (the server's spec)
    #[rec(required)]
    pub spec: String,
    /// Ensembl species folder (`mus_musculus`)
    #[rec(required)]
    pub species: String,
    /// Ensembl release (0: the list's)
    pub release: u32,
    /// `auto` (the RefSeq twin of the Ensembl assembly; default), `none`, or a GCF accession
    pub ncbi: String,
    pub note: String,
}

type R<T> = Result<T, String>;

fn curl_text(url: &str) -> R<String> {
    let o = Command::new("curl").args(["-fsSL", "--retry", "4", "--retry-delay", "5", "-m", "120", url]).output().map_err(|e| format!("curl: {e}"))?;
    if !o.status.success() {
        return Err(format!("{url}: {}", String::from_utf8_lossy(&o.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// The links of a folder listing (names only, folders end with '/').
fn list(url: &str) -> R<Vec<String>> {
    let t = curl_text(url)?;
    Ok(t.split("href=\"").skip(1).filter_map(|x| x.split('"').next()).filter(|x| !x.starts_with('?') && !x.starts_with('/') && !x.contains("://")).map(String::from).collect())
}

/// The size of `url` (Content-Length of the last response of a HEAD request).
fn size_of(url: &str) -> Option<u64> {
    let o = Command::new("curl").args(["-sIL", "--connect-timeout", "30", "-m", "60", url]).output().ok()?;
    String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse().ok())).next_back()
}

fn len(p: &Path) -> u64 {
    p.metadata().map_or(0, |m| m.len())
}

/// Bytes `a..b` of `url` appended to `seg` (which already holds `a..a + len(seg)`): each attempt continues where the last
/// stopped; a connection slower than 200 kB/s for 20 s is dropped.
fn get_range(url: &str, seg: &Path, a: u64, b: u64) -> R<()> {
    for _ in 0..60 {
        let have = len(seg);
        if a + have == b {
            return Ok(());
        }
        if a + have > b {
            // the server sent more than the range (ranges not served): start this part again
            return Err(format!("{url}: the server does not serve byte ranges"));
        }
        let out = std::fs::OpenOptions::new().create(true).append(true).open(seg).map_err(|e| e.to_string())?;
        let _ = Command::new("curl")
            .args(["-fsSL", "--speed-limit", "200000", "--speed-time", "20", "--connect-timeout", "30", "-r", &format!("{}-{}", a + have, b - 1), url])
            .stdout(out)
            .status();
        if a + len(seg) < b {
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    }
    Err(format!("{url}: bytes {a}..{b} not got"))
}

/// Download `url` to `dst` unless it is there; records it in `fetched.csv`. Big files come in 8 ranges at once (single
/// connections to the mirrors are slow and differ tenfold), continuing a `.part` a former run left.
fn get(url: &str, dst: &Path, what: &str) -> R<()> {
    if dst.metadata().is_ok_and(|m| m.len() > 0) {
        return Ok(());
    }
    let part = dst.with_extension(format!("{}.part", dst.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default()));
    eprintln!("  get {url}");
    let size = size_of(url).ok_or_else(|| format!("{url}: no size"))?;
    let p0 = len(&part).min(size);
    const N: u64 = 8;
    let n = if size - p0 < 16 << 20 { 1 } else { N };
    let step = (size - p0).div_ceil(n);
    let segs: Vec<(PathBuf, u64, u64)> =
        (0..n).map(|k| (part.with_extension(format!("part{k}")), p0 + k * step, (p0 + (k + 1) * step).min(size))).filter(|x| x.1 < x.2).collect();
    let errs: Vec<String> = std::thread::scope(|sc| {
        let hs: Vec<_> = segs.iter().map(|(seg, a, b)| sc.spawn(move || get_range(url, seg, *a, *b))).collect();
        hs.into_iter().filter_map(|h| h.join().unwrap().err()).collect()
    });
    if !errs.is_empty() {
        return Err(errs.join("; "));
    }
    {
        // write mode (an append handle cannot be truncated on Windows), then on from the kept prefix
        let mut out = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(&part).map_err(|e| e.to_string())?;
        out.set_len(p0).map_err(|e| e.to_string())?;
        std::io::Seek::seek(&mut out, std::io::SeekFrom::Start(p0)).map_err(|e| e.to_string())?;
        for (seg, a, b) in &segs {
            let mut f = std::fs::File::open(seg).map_err(|e| e.to_string())?;
            let copied = std::io::copy(&mut std::io::Read::take(&mut f, b - a), &mut out).map_err(|e| e.to_string())?;
            if copied != b - a {
                return Err(format!("{}: {copied} of {} bytes", seg.display(), b - a));
            }
        }
    }
    if len(&part) != size {
        return Err(format!("{url}: {} of {size} bytes", len(&part)));
    }
    for (seg, _, _) in &segs {
        let _ = std::fs::remove_file(seg);
    }
    std::fs::rename(&part, dst).map_err(|e| format!("{}: {e}", dst.display()))?;
    let bytes = dst.metadata().map(|m| m.len()).unwrap_or(0);
    let log = dst.parent().unwrap().join("fetched.csv");
    let new = !log.exists();
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&log).map_err(|e| e.to_string())?;
    if new {
        let _ = writeln!(f, "what,file,bytes,url,unix_time");
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let _ = writeln!(f, "{what},{},{bytes},{url},{now}", dst.file_name().unwrap().to_string_lossy());
    Ok(())
}

/// The GenBank assembly a GTF header names.
fn gca_of(gtf: &Path) -> Option<String> {
    let r = he_zip::open(gtf).ok()?;
    for l in r.lines().take(20) {
        let l = l.ok()?;
        if !l.starts_with('#') {
            break;
        }
        if let Some(v) = l.strip_prefix("#!genome-build-accession") {
            return v.split(':').next_back().map(|x| x.trim().to_string()).filter(|x| x.starts_with("GC"));
        }
    }
    None
}

/// The RefSeq twin of a GenBank assembly, when it has a RefSeq annotation. All versions are asked for: a superseded
/// assembly (Sscrofa11.1, GRCm38) is not reported otherwise, yet its RefSeq annotation is still on the FTP site.
fn paired(gca: &str) -> R<Option<String>> {
    let t = curl_text(&format!("{NCBI_API}/{gca}/dataset_report?filters.assembly_version=all_assemblies"))?;
    let Some(i) = t.find("\"paired_assembly\":{") else { return Ok(None) };
    let p = &t[i..t[i..].find('}').map_or(t.len(), |j| i + j)];
    let acc = p.split("\"accession\":\"").nth(1).and_then(|x| x.split('"').next()).filter(|x| x.starts_with("GCF_"));
    Ok(acc.filter(|_| p.contains("\"annotation_name\"")).map(String::from))
}

/// The NCBI folder of an assembly (`GCF_000001635.27_GRCm39`) and its URL.
fn ncbi_dir(acc: &str) -> R<(String, String)> {
    let digits: String = acc[4..].chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.len() != 9 {
        return Err(format!("bad accession {acc}"));
    }
    let base = format!("{NCBI_FTP}/{}/{}/{}/{}/", &acc[..3], &digits[..3], &digits[3..6], &digits[6..9]);
    let d = list(&base)?.into_iter().find(|x| x.starts_with(&format!("{acc}_"))).ok_or_else(|| format!("{acc}: no folder under {base}"))?;
    let d = d.trim_end_matches('/').to_string();
    Ok((d.clone(), format!("{base}{d}/")))
}

/// What one genome needs: (Ensembl GTF, FASTA, Option<(NCBI GTF, report)>), downloaded.
fn sources(g: &Genome, rel: u32, dir: &Path) -> R<(PathBuf, PathBuf, Option<(PathBuf, PathBuf)>)> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let gtf_url = format!("{ENSEMBL}/release-{rel}/gtf/{}/", g.species);
    let gtf = list(&gtf_url)?
        .into_iter()
        .find(|x| x.ends_with(&format!(".{rel}.gtf.gz")) && !x.contains(".chr.") && !x.contains(".abinitio.") && !x.contains(".chr_patch"))
        .ok_or_else(|| format!("{}: no GTF of release {rel} in {gtf_url}", g.spec))?;
    let gtf_p = dir.join(&gtf);
    get(&format!("{gtf_url}{gtf}"), &gtf_p, "ensembl_gtf")?;
    let fa_url = format!("{ENSEMBL}/release-{rel}/fasta/{}/dna/", g.species);
    let names = list(&fa_url)?;
    let fa = ["primary_assembly", "toplevel"]
        .iter()
        .find_map(|k| names.iter().find(|x| x.ends_with(&format!(".dna.{k}.fa.gz"))))
        .ok_or_else(|| format!("{}: no genome FASTA in {fa_url}", g.spec))?;
    let fa_p = dir.join(fa);
    get(&format!("{fa_url}{fa}"), &fa_p, "ensembl_fa")?;
    let acc = match g.ncbi.as_str() {
        "none" => None,
        "" | "auto" => {
            let gca = gca_of(&gtf_p).ok_or_else(|| format!("{}: the GTF names no assembly accession", g.spec))?;
            let p = paired(&gca)?;
            eprintln!("  {}: {gca} -> {}", g.spec, p.as_deref().unwrap_or("no annotated RefSeq twin"));
            p
        }
        x => Some(x.to_string()),
    };
    let ncbi = match acc {
        None => None,
        Some(a) => {
            let (d, url) = ncbi_dir(&a)?;
            let (ng, nr) = (dir.join(format!("{d}_genomic.gtf.gz")), dir.join(format!("{d}_assembly_report.txt")));
            get(&format!("{url}{d}_genomic.gtf.gz"), &ng, "ncbi_gtf")?;
            get(&format!("{url}{d}_assembly_report.txt"), &nr, "ncbi_report")?;
            Some((ng, nr))
        }
    };
    Ok((gtf_p, fa_p, ncbi))
}

pub fn run(list_path: &Path, only: Option<Vec<String>>) {
    let text = he_yml::read_text(list_path).unwrap_or_else(|e| crate::die(e));
    let refs: Refs = he_yml::from_str(&text).unwrap_or_else(|e| crate::die(format!("{}: {e}", list_path.display())));
    let root = list_path.parent().unwrap_or(Path::new("."));
    let (src, out) = (root.join(&refs.src), root.join(&refs.out));
    let genomes: Vec<&Genome> = refs.genomes.iter().filter(|g| only.as_ref().is_none_or(|o| o.contains(&g.spec))).collect();
    // downloads: 4 genomes at a time (one connection each); then the builds, one after another (memory)
    type Got = R<(PathBuf, PathBuf, Option<(PathBuf, PathBuf)>)>;
    let next = std::sync::atomic::AtomicUsize::new(0);
    let slots: Vec<std::sync::Mutex<Option<Got>>> = genomes.iter().map(|_| std::sync::Mutex::new(None)).collect();
    std::thread::scope(|sc| {
        for _ in 0..4 {
            sc.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(g) = genomes.get(i) else { break };
                let rel = if g.release == 0 { refs.ensembl } else { g.release };
                *slots[i].lock().unwrap() = Some(sources(g, rel, &src.join(&g.spec)));
            });
        }
    });
    let got: Vec<Got> = slots
        .into_iter()
    .map(|m| m.into_inner().unwrap().unwrap())
    .collect();
    let mut failed = vec![];
    for (g, got) in genomes.iter().zip(got) {
        let t = std::time::Instant::now();
        eprintln!("{}:", g.spec);
        let r = got.and_then(|(gtf, fa, ncbi)| {
            let od = out.join(&g.spec);
            std::fs::create_dir_all(&od).map_err(|e| e.to_string())?;
            let seq = od.join(he_ref::SEQ);
            SeqFile::of(&fa, Some(&seq)).map_err(|e| format!("sequence: {e}"))?;
            let s = Sources { gtf, add: ncbi.as_ref().map(|x| x.0.clone()), report: ncbi.as_ref().map(|x| x.1.clone()), fa: Some(seq) };
            let a = AnnoFile::of(&s, Some(&od.join(he_ref::ANNO))).map_err(|e| format!("annotation: {e}"))?;
            let b = a.block();
            eprintln!("  {}: {} genes ({} joined by NCBI, {} NCBI only), {} transcripts, {:.0} s", g.spec, b.gene.rows, (0..b.gene.rows).filter(|&i| b.gene.flags[i] & 2 != 0).count(), (0..b.gene.rows).filter(|&i| b.gene.flags[i] & 4 != 0).count(), b.tx.rows, t.elapsed().as_secs_f64());
            Ok(())
        });
        if let Err(e) = r {
            eprintln!("  {}: {e}", g.spec);
            failed.push(g.spec.clone());
        }
    }
    if !failed.is_empty() {
        crate::die(format!("failed: {}", failed.join(", ")));
    }
}
