//! Splicing from transcript quantifications (salmon `quant.sf`, long-read counts).
//! Inputs are (path, bytes), so the same code runs on the command line and in the browser (wasm).
//!
//! Pieces: per gene, the exons of all its transcripts cut at every exon boundary; a piece's inclusion in a sample = the reads of
//! the transcripts that hold it, its exclusion = the reads of the gene's other transcripts (piece usage, as DEXSeq's exon usage on
//! transcript counts). Pieces held by the same transcripts are one unit (their stretches together). Units held by every transcript
//! (constitutive) are not tested. Each contrast tests its units with the two-group bbql test (`he_stats::model::fit`,
//! the native test of the fusion), q = BH over the contrast's tested units ([`test_units`]); any group size gets the low-sample
//! reading ([`low`]). Gene counts (salmon quant.genes.sf, else the sum of the gene's transcripts) give the DEG of each contrast
//! ([`deg`], he_nbglm).
use anyhow::{bail, Context, Result};
use he_stats::model::fit::{self, BinUnit};
use std::collections::{BTreeMap, HashMap};
use std::io::Read;

pub mod low;
pub mod write;

/// one transcript model: exons 0-based half-open, sorted
#[derive(Clone, Debug)]
pub struct Tx {
    pub id: String,
    pub gene_id: String,
    pub gene: String,
    pub chrom: String,
    pub strand: u8,
    pub exons: Vec<(u32, u32)>,
}

/// the counts of one sample: (sample, transcript id -> reads, optional gene id -> reads)
pub type Quant = (String, HashMap<String, f64>, Option<HashMap<String, f64>>);

/// text of a file, gunzipped when it is gzip
pub fn text(path: &str, data: &[u8]) -> Result<String> {
    if path.ends_with(".gz") || data.starts_with(&[0x1f, 0x8b]) {
        let mut s = String::new();
        he_zip::reader(data).and_then(|mut r| r.read_to_string(&mut s)).with_context(|| format!("{path}: gzip"))?;
        Ok(s)
    } else {
        Ok(String::from_utf8_lossy(data).into_owned())
    }
}
/// Ensembl ids without the version (quantifiers and annotations differ in it)
pub fn base_id(s: &str) -> &str {
    match s.rsplit_once('.') {
        Some((a, b)) if a.starts_with("ENS") && b.chars().all(|c| c.is_ascii_digit()) => a,
        _ => s,
    }
}
/// chromosome names in the UCSC form (Ensembl 1 / X / MT -> chr1 / chrX / chrM)
pub fn chrom_name(c: &str) -> String {
    if c.starts_with("chr") {
        c.to_string()
    } else if c == "MT" {
        "chrM".into()
    } else if c.len() <= 2 && c.chars().all(|x| x.is_ascii_alphanumeric()) {
        format!("chr{c}")
    } else {
        c.to_string()
    }
}
fn attr<'a>(a: &'a str, k: &str) -> Option<&'a str> {
    a.split(';').map(str::trim).find_map(|x| x.strip_prefix(k)).map(|v| v.trim().trim_matches('"'))
}

/// transcript models of a GTF (exon lines)
pub fn read_gtf(path: &str, data: &[u8]) -> Result<Vec<Tx>> {
    // streamed: an IsoQuant GTF is several hundred MB of text (a browser runs this in wasm)
    let mut by: HashMap<String, Tx> = HashMap::new();
    // gene names from any line: IsoQuant writes gene_name on gene / transcript lines only, novel transcripts carry none
    let mut names: HashMap<String, String> = HashMap::new();
    let rd: Box<dyn std::io::BufRead + '_> = if path.ends_with(".gz") || data.starts_with(&[0x1f, 0x8b]) {
        Box::new(he_zip::reader(data).with_context(|| format!("{path}: gzip"))?)
    } else {
        Box::new(std::io::BufReader::new(data))
    };
    for l in std::io::BufRead::lines(rd) {
        let l = l.with_context(|| format!("{path}: read"))?;
        let l = l.as_str();
        if l.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = l.splitn(9, '\t').collect();
        if f.len() < 9 {
            continue;
        }
        if let (Some(g), Some(n)) = (attr(f[8], "gene_id "), attr(f[8], "gene_name ")) {
            if !n.is_empty() && !names.contains_key(base_id(g)) {
                names.insert(base_id(g).to_string(), n.to_string());
            }
        }
        if f[2] != "exon" {
            continue;
        }
        let (Some(t), Some(g)) = (attr(f[8], "transcript_id "), attr(f[8], "gene_id ")) else { continue };
        let (a, b) = (f[3].parse::<u32>().unwrap_or(1).saturating_sub(1), f[4].parse::<u32>().unwrap_or(0));
        let x = by.entry(base_id(t).to_string()).or_insert_with(|| Tx {
            id: base_id(t).to_string(), gene_id: base_id(g).to_string(), gene: attr(f[8], "gene_name ").unwrap_or("").to_string(),
            chrom: chrom_name(f[0]), strand: if f[6] == "-" { b'-' } else { b'+' }, exons: vec![],
        });
        x.exons.push((a, b));
    }
    let mut v: Vec<Tx> = by.into_values().collect();
    // transcripts without a gene_name on their exon lines: the gene's name from any line, else the gene id
    for t in &mut v {
        t.exons.sort_unstable();
        if t.gene.is_empty() {
            t.gene = names.get(&t.gene_id).cloned().unwrap_or_else(|| t.gene_id.clone());
        }
    }
    v.sort_by(|a, b| (&a.gene_id, &a.id).cmp(&(&b.gene_id, &b.id)));
    Ok(v)
}

/// counts of one sample: transcript (or gene) id -> estimated reads
pub fn read_quant(path: &str, data: &[u8]) -> Result<HashMap<String, f64>> {
    let s = text(path, data)?;
    let mut it = s.lines();
    let head: Vec<&str> = it.next().unwrap_or("").split('\t').collect();
    let col = |k: &str| head.iter().position(|x| *x == k);
    let (Some(ni), Some(ri)) = (col("Name"), col("NumReads")) else { bail!("{path}: not a salmon quant file (Name, NumReads)") };
    let mut m = HashMap::new();
    for l in it {
        let f: Vec<&str> = l.split('\t').collect();
        if let (Some(n), Some(r)) = (f.get(ni), f.get(ri)) {
            m.insert(base_id(n).to_string(), r.parse().unwrap_or(0.0));
        }
    }
    Ok(m)
}

/// one CSV line split on commas outside double quotes
fn csv_fields(l: &str) -> Vec<String> {
    let (mut out, mut cur, mut q) = (Vec::new(), String::new(), false);
    for c in l.chars() {
        match c {
            '"' => q = !q,
            ',' if !q => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// Long-read transcript counts (`count/tx_counts.csv`; per sample a column `<sample>` = reads placed on the unit,
/// with `<sample>_tx` / `<sample>_txj` next to it). Annotated units only (novel intron chains have no model in the GTF); returns the
/// samples with their counts and the reads of novel units left out.
pub fn read_lr_counts(path: &str, data: &[u8]) -> Result<(Vec<(String, HashMap<String, f64>)>, f64)> {
    let s = text(path, data)?;
    let mut it = s.lines();
    let head = csv_fields(it.next().unwrap_or(""));
    let col = |k: &str| head.iter().position(|x| x == k);
    let (Some(ui), Some(ni)) = (col("unit"), col("novel")) else { bail!("{path}: not a tx_counts table (unit, novel)") };
    let samples: Vec<(usize, String)> = head.iter().enumerate().filter(|(_, h)| col(&format!("{h}_tx")).is_some()).map(|(i, h)| (i, h.clone())).collect();
    if samples.is_empty() {
        bail!("{path}: no sample columns (<sample> with <sample>_tx)");
    }
    let mut m: Vec<HashMap<String, f64>> = vec![HashMap::new(); samples.len()];
    let mut novel = 0.0;
    for l in it {
        let f = csv_fields(l);
        let is_novel = f.get(ni).is_some_and(|x| x == "true");
        for (k, (i, _)) in samples.iter().enumerate() {
            let v: f64 = f.get(*i).and_then(|x| x.parse().ok()).unwrap_or(0.0);
            if is_novel {
                novel += v;
            } else if let Some(u) = f.get(ui) {
                *m[k].entry(base_id(u).to_string()).or_insert(0.0) += v;
            }
        }
    }
    Ok((samples.into_iter().map(|x| x.1).zip(m).collect(), novel))
}

/// The design: samples by group and the contrasts (case, control).
#[derive(Clone, Debug, Default)]
pub struct Design {
    pub study: String,
    pub species: String,
    pub groups: BTreeMap<String, Vec<String>>,
    /// (case group, control group)
    pub contrasts: Vec<(String, String)>,
    pub json: String,
    /// null pairs of samples (`null_pairs: [s1, s2]` or a list of such pairs): two samples of one condition, the noise of a 1 v 1 contrast
    pub null: Vec<(String, String)>,
}

/// The design of a project file (*.proj.yml, design.yml): `groups` [{name, samples}], `ctrl` [groups] (each other group v each
/// control) or `comparisons` [CASE_v_CTRL]; `study`, `species`, `null_pairs`.
pub fn read_design(data: &[u8]) -> Result<Design> {
    let v: he_yml::Value = he_yml::yml::from_slice(data).context("design yml")?;
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let mut d = Design { study: if s("study").is_empty() { s("name") } else { s("study") }, species: s("species"), ..Default::default() };
    for g in v.get("groups").and_then(|x| x.as_sequence()).into_iter().flatten() {
        let Some(n) = g.get("name").and_then(|x| x.as_str()) else { continue };
        let sm: Vec<String> = match g.get("samples") {
            Some(he_yml::Value::String(x)) => x.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect(),
            Some(he_yml::Value::Sequence(x)) => x.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
            _ => vec![],
        };
        d.groups.insert(n.to_string(), sm);
    }
    let list = |k: &str| -> Vec<String> { v.get(k).and_then(|x| x.as_sequence()).map(|x| x.iter().filter_map(|y| y.as_str().map(String::from)).collect()).unwrap_or_default() };
    match v.get("null_pairs").and_then(|x| x.as_sequence()) {
        Some(x) if x.iter().all(|y| y.is_string()) && x.len() == 2 => d.null.push((x[0].as_str().unwrap().into(), x[1].as_str().unwrap().into())),
        Some(x) => {
            for y in x.iter().filter_map(|y| y.as_sequence()).filter(|y| y.len() == 2) {
                if let (Some(a), Some(b)) = (y[0].as_str(), y[1].as_str()) {
                    d.null.push((a.into(), b.into()));
                }
            }
        }
        None => {}
    }
    for c in list("comparisons") {
        if let Some((a, b)) = c.split_once("_v_") {
            d.contrasts.push((a.into(), b.into()));
        }
    }
    if d.contrasts.is_empty() {
        let ctrl = list("ctrl");
        for c in &ctrl {
            for g in d.groups.keys().filter(|g| !ctrl.contains(g)) {
                d.contrasts.push((g.clone(), c.clone()));
            }
        }
    }
    if d.groups.is_empty() || d.contrasts.is_empty() {
        bail!("design: needs groups and ctrl (or comparisons)");
    }
    Ok(d)
}

#[derive(Clone, Debug)]
pub struct TxOpts {
    /// smallest sum of reads (inclusion + exclusion) of each group for a unit to be tested
    pub min_group_reads: f64,
    /// samples of a group with reads that a unit needs in both groups
    pub min_samples: usize,
    /// low-sample reading ([`low`]): every contrast, any group size, also next to the model test
    pub low: bool,
    /// label-mixed pseudo designs of the low-sample null (at most)
    pub max_null: usize,
}
impl Default for TxOpts {
    fn default() -> Self {
        TxOpts { min_group_reads: 20.0, min_samples: 2, low: true, max_null: 20 }
    }
}

/// one unit of a gene: the pieces held by the same transcripts
#[derive(Clone, Debug)]
pub struct Unit {
    /// index of the gene in the gene list ([`genes_of`])
    pub gene: usize,
    pub regs: Vec<(u32, u32)>,
    /// transcripts (indices into the gene's list) holding the pieces
    pub inc: Vec<usize>,
    pub label: &'static str,
}

/// event label of a unit from the transcripts: the stretch next to exons of the other transcripts (retained intron, alternative
/// 5' / 3' site), inside their introns (cassette), at the transcripts' ends (alternative first / last exon)
fn label(txs: &[&Tx], inc: &[usize], s: u32, e: u32, strand: u8) -> &'static str {
    let inc_set: Vec<bool> = (0..txs.len()).map(|i| inc.contains(&i)).collect();
    let first_last = |first: bool| {
        inc.iter().any(|&i| {
            let ex = &txs[i].exons;
            // 5' end: the first exon on + / the last on -
            let at = if (strand == b'+') == first { ex.first() } else { ex.last() };
            at.is_some_and(|x| x.0 <= s && e <= x.1)
        })
    };
    let (mut ri, mut a5, mut a3, mut se) = (0, 0, 0, 0);
    for (i, t) in txs.iter().enumerate() {
        if inc_set[i] || t.exons.first().map_or(true, |x| x.0 >= e) || t.exons.last().map_or(true, |x| x.1 <= s) {
            continue;
        }
        let left = t.exons.iter().any(|x| x.1 == s);
        let right = t.exons.iter().any(|x| x.0 == e);
        match (left, right) {
            (true, true) => ri += 1,
            (true, false) => if strand == b'+' { a5 += 1 } else { a3 += 1 },
            (false, true) => if strand == b'+' { a3 += 1 } else { a5 += 1 },
            _ => se += 1,
        }
    }
    let best = [(ri, "RI"), (a5, "A5SS"), (a3, "A3SS"), (se, "SE")].into_iter().max_by_key(|x| x.0).unwrap();
    if best.0 > 0 {
        best.1
    } else if first_last(true) {
        "AFE"
    } else if first_last(false) {
        "ALE"
    } else {
        "other"
    }
}

/// the units of a gene's transcripts
pub fn units_of(gi: usize, txs: &[&Tx], out: &mut Vec<Unit>) {
    if txs.len() < 2 {
        return;
    }
    let mut cuts: Vec<u32> = txs.iter().flat_map(|t| t.exons.iter().flat_map(|x| [x.0, x.1])).collect();
    cuts.sort_unstable();
    cuts.dedup();
    let mut by: BTreeMap<Vec<usize>, Vec<(u32, u32)>> = BTreeMap::new();
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let inc: Vec<usize> = (0..txs.len()).filter(|&i| txs[i].exons.iter().any(|x| x.0 <= a && b <= x.1)).collect();
        if inc.is_empty() || inc.len() == txs.len() {
            continue;
        }
        let r = by.entry(inc).or_default();
        match r.last_mut() {
            Some(l) if l.1 == a => l.1 = b,
            _ => r.push((a, b)),
        }
    }
    let strand = txs[0].strand;
    for (inc, regs) in by {
        let lb = label(txs, &inc, regs[0].0, regs[0].1, strand);
        out.push(Unit { gene: gi, regs, inc, label: lb });
    }
}

/// the genes with quantified transcripts, in GTF order: (gene id, its quantified transcripts)
pub fn genes_of<'a>(gtf: &'a [Tx], quant: &[Quant]) -> Vec<(String, Vec<&'a Tx>)> {
    let mut genes: Vec<(String, Vec<&Tx>)> = Vec::new();
    let mut at: HashMap<&str, usize> = HashMap::new();
    for t in gtf {
        if !quant.iter().any(|q| q.1.contains_key(&t.id)) {
            continue;
        }
        let i = *at.entry(&t.gene_id).or_insert_with(|| {
            genes.push((t.gene_id.clone(), vec![]));
            genes.len() - 1
        });
        genes[i].1.push(t);
    }
    genes
}

/// the units of every gene
pub fn all_units(genes: &[(String, Vec<&Tx>)]) -> Vec<Unit> {
    let mut units = Vec::new();
    for (gi, (_, txs)) in genes.iter().enumerate() {
        units_of(gi, txs, &mut units);
    }
    units
}

/// stable id of a unit: `<gene id>:<transcript>+<transcript>...` of the transcripts holding it
pub fn unit_id(txs: &[&Tx], u: &Unit) -> String {
    format!("{}:{}", txs[0].gene_id, u.inc.iter().map(|&i| txs[i].id.as_str()).collect::<Vec<_>>().join("+"))
}

/// reads of every transcript of every gene in every quantified sample: [gene][transcript][sample]
pub fn gene_reads_all(genes: &[(String, Vec<&Tx>)], quant: &[Quant]) -> Vec<Vec<Vec<f64>>> {
    genes.iter().map(|(_, txs)| txs.iter().map(|t| quant.iter().map(|q| q.1.get(&t.id).copied().unwrap_or(0.0)).collect()).collect()).collect()
}

/// one tested unit of a contrast (the model test)
#[derive(Clone, Debug)]
pub struct UnitTest {
    /// index into the units
    pub unit: usize,
    /// summed inclusion / exclusion reads of the case (a) and control (b) group
    pub inc_a: f64,
    pub exc_a: f64,
    pub inc_b: f64,
    pub exc_b: f64,
    pub psi_a: f64,
    pub psi_b: f64,
    /// effect of the test (case - control), else psi_a - psi_b
    pub dpsi: f64,
    pub p: f64,
    pub q: f64,
    /// smallest reads (inclusion + exclusion) of one sample
    pub min_reads: f64,
}
impl UnitTest {
    /// PSI of both groups together
    pub fn pooled(&self) -> f64 {
        (self.inc_a + self.inc_b) / (self.inc_a + self.exc_a + self.inc_b + self.exc_b).max(1e-9)
    }
}

/// The two-group bbql test of one contrast (`ia` cases, `ib` controls: indices into `quant`; both groups need 2 samples): units with
/// `min_group_reads` and `min_samples` in both groups, q = BH over them.
pub fn test_units(genes: &[(String, Vec<&Tx>)], units: &[Unit], quant: &[Quant], ia: &[usize], ib: &[usize], to: &TxOpts) -> Result<Vec<UnitTest>> {
    let samples: Vec<usize> = ia.iter().chain(ib).copied().collect();
    let reads = |t: &Tx| -> Vec<f64> { samples.iter().map(|&j| quant[j].1.get(&t.id).copied().unwrap_or(0.0)).collect() };
    let gene_reads: Vec<Vec<Vec<f64>>> = genes.iter().map(|(_, txs)| txs.iter().map(|t| reads(t)).collect()).collect();
    let na = ia.len();
    let mut bin: Vec<BinUnit> = Vec::new();
    let mut which: Vec<usize> = Vec::new();
    for (ui, u) in units.iter().enumerate() {
        let tr = &gene_reads[u.gene];
        let m = samples.len();
        let mut inc = vec![0.0; m];
        let mut tot = vec![0.0; m];
        for (ti, r) in tr.iter().enumerate() {
            let held = u.inc.contains(&ti);
            for j in 0..m {
                tot[j] += r[j];
                if held {
                    inc[j] += r[j];
                }
            }
        }
        let exc: Vec<f64> = tot.iter().zip(&inc).map(|(t, i)| (t - i).max(0.0)).collect();
        let (sa, sb) = (tot[..na].iter().sum::<f64>(), tot[na..].iter().sum::<f64>());
        let (ka, kb) = (tot[..na].iter().filter(|x| **x > 0.0).count(), tot[na..].iter().filter(|x| **x > 0.0).count());
        if sa < to.min_group_reads || sb < to.min_group_reads || ka < to.min_samples || kb < to.min_samples {
            continue;
        }
        bin.push(BinUnit { ijc: inc, sjc: exc, off: 0.0, lens: (1, 1) });
        which.push(ui);
    }
    let tp = fit::two_group_plan(na, ib.len())?;
    let res = fit::test_bin_ql(&bin, &tp, true, true, true, true);
    let mut out = Vec::with_capacity(res.out.len());
    for (k, r) in res.out.iter().enumerate() {
        let b = &bin[k];
        let (inc_a, exc_a) = (b.ijc[..na].iter().sum::<f64>(), b.sjc[..na].iter().sum::<f64>());
        let (inc_b, exc_b) = (b.ijc[na..].iter().sum::<f64>(), b.sjc[na..].iter().sum::<f64>());
        let (psi_a, psi_b) = (inc_a / (inc_a + exc_a).max(1e-9), inc_b / (inc_b + exc_b).max(1e-9));
        let min_reads = b.ijc.iter().zip(&b.sjc).map(|(x, y)| x + y).fold(f64::INFINITY, f64::min);
        let dpsi = if r.effect.is_finite() { r.effect } else { psi_a - psi_b };
        out.push(UnitTest { unit: which[k], inc_a, exc_a, inc_b, exc_b, psi_a, psi_b, dpsi, p: r.p, q: r.padj, min_reads });
    }
    Ok(out)
}

/// the DEG of one gene in a contrast
#[derive(Clone, Debug)]
pub struct GeneDeg {
    pub gene_id: String,
    pub gene: String,
    pub base_mean: f64,
    /// log2 fold change case / control
    pub lfc: f64,
    pub lfc_se: f64,
    pub p: f64,
    pub padj: f64,
}

/// Gene DEG of one contrast (he_nbglm case v control): gene counts from quant.genes.sf, else the sum of the gene's transcripts;
/// every gene of the GTF with reads.
pub fn deg(gtf: &[Tx], quant: &[Quant], ia: &[usize], ib: &[usize], case: &str, ctrl: &str) -> Result<Vec<GeneDeg>> {
    let samples: Vec<usize> = ia.iter().chain(ib).copied().collect();
    let na = ia.len();
    let gcount = |j: usize, gid: &str, txs: &[&Tx]| -> f64 {
        match &quant[j].2 {
            Some(g) => g.get(gid).copied().unwrap_or(0.0),
            None => txs.iter().map(|t| quant[j].1.get(&t.id).copied().unwrap_or(0.0)).sum(),
        }
    };
    let all_genes: Vec<(String, String, Vec<&Tx>)> = {
        let mut m: BTreeMap<&str, (String, Vec<&Tx>)> = BTreeMap::new();
        for t in gtf {
            let e = m.entry(&t.gene_id).or_insert_with(|| (t.gene.clone(), vec![]));
            e.1.push(t);
        }
        m.into_iter().map(|(k, (n, v))| (k.to_string(), n, v)).collect()
    };
    let (n, mm) = (all_genes.len(), samples.len());
    let mut counts = vec![0.0; n * mm];
    for (jj, &j) in samples.iter().enumerate() {
        for (i, g) in all_genes.iter().enumerate() {
            counts[i + n * jj] = gcount(j, &g.0, &g.2).round();
        }
    }
    let d = he_nbglm::Data { counts, n, m: mm, group: (0..mm).map(|j| usize::from(j < na)).collect(), levels: vec![ctrl.to_string(), case.to_string()], avg_len: None };
    let f = he_nbglm::fit(&d, 1)?;
    let r = he_nbglm::results(&d, &f, 1, 0);
    Ok(all_genes
        .iter()
        .enumerate()
        .filter(|(i, _)| f.nz[*i])
        .map(|(i, g)| GeneDeg { gene_id: g.0.clone(), gene: g.1.clone(), base_mean: f.base_mean[i], lfc: r.lfc[i], lfc_se: r.se[i], p: r.pvalue[i], padj: r.padj[i] })
        .collect())
}

/// The inputs of a run, read from files.
pub struct Inputs {
    pub models: Vec<Tx>,
    pub design: Design,
    pub quant: Vec<Quant>,
    /// a note on the long-read counts (reads of novel intron chains left out), when there were any
    pub note: Option<String>,
}

/// Inputs from files (path, bytes): the GTF (.gtf / .gtf.gz), per sample `<sample>/quant.sf` (+ `quant.genes.sf`) or long-read
/// the long-read `tx_counts.csv`, the design yml (*.proj.yml / design.yml, or a file `extra_design` names).
pub fn load(files: &[(&str, &[u8])], extra_design: Option<&str>) -> Result<Inputs> {
    let name = |p: &str| p.rsplit_once('/').map(|x| x.1).unwrap_or(p).to_string();
    let dir = |p: &str| p.rsplit_once('/').map(|x| x.0).unwrap_or("").to_string();
    let gtf = files.iter().find(|i| i.0.ends_with(".gtf") || i.0.ends_with(".gtf.gz")).context("no GTF (.gtf / .gtf.gz) among the inputs")?;
    let models = read_gtf(gtf.0, gtf.1)?;
    let mut design = None;
    for (p, d) in files {
        let n = name(p);
        if n.ends_with(".proj.yml") || n == "design.yml" || extra_design == Some(n.as_str()) {
            design = Some(read_design(d).with_context(|| p.to_string())?);
        }
    }
    let design = design.context("no design (*.proj.yml or design.yml with groups and ctrl)")?;
    let mut by: BTreeMap<String, (Option<HashMap<String, f64>>, Option<HashMap<String, f64>>)> = BTreeMap::new();
    for (p, d) in files {
        let n = name(p);
        if n == "quant.sf" || n == "quant.genes.sf" {
            let s = name(&dir(p));
            let q = read_quant(p, d)?;
            let e = by.entry(s).or_default();
            if n == "quant.sf" { e.0 = Some(q) } else { e.1 = Some(q) }
        }
    }
    let mut quant: Vec<Quant> = by.into_iter().filter_map(|(s, (t, g))| t.map(|t| (s, t, g))).collect();
    let mut note = None;
    for (p, d) in files.iter().filter(|i| name(i.0) == "tx_counts.csv") {
        let (v, novel) = read_lr_counts(p, d)?;
        note = Some(format!("long-read transcript counts {p}: {} samples; reads on novel intron chains left out (no model in the GTF): {novel:.0}", v.len()));
        for (s, m) in v {
            quant.push((s, m, None));
        }
    }
    if quant.is_empty() {
        bail!("no <sample>/quant.sf or long-read tx_counts.csv among the inputs");
    }
    Ok(Inputs { models, design, quant, note })
}

/// file names `load` reads (besides a named extra design file)
pub fn wanted(path: &str) -> bool {
    let n = path.rsplit(['/', '\\']).next().unwrap_or(path);
    n == "quant.sf" || n == "quant.genes.sf" || n == "tx_counts.csv" || n.ends_with(".gtf") || n.ends_with(".gtf.gz") || n.ends_with(".proj.yml") || n == "design.yml"
}

/// one contrast resolved on the quantified samples
pub struct ContrastSamples {
    pub name: String,
    pub case: String,
    pub ctrl: String,
    /// indices into `quant`
    pub ia: Vec<usize>,
    pub ib: Vec<usize>,
}
impl ContrastSamples {
    /// both groups have 2 samples or more: the model test runs
    pub fn model(&self) -> bool {
        self.ia.len() >= 2 && self.ib.len() >= 2
    }
}

/// the contrasts of the design on the quantified samples
pub fn contrasts(design: &Design, quant: &[Quant]) -> Vec<ContrastSamples> {
    let have: HashMap<&str, usize> = quant.iter().enumerate().map(|(i, q)| (q.0.as_str(), i)).collect();
    design
        .contrasts
        .iter()
        .map(|(case, ctrl)| {
            let idx = |g: &str| -> Vec<usize> { design.groups.get(g).into_iter().flatten().filter_map(|s| have.get(s.as_str()).copied()).collect() };
            ContrastSamples { name: format!("{case}_v_{ctrl}"), case: case.clone(), ctrl: ctrl.clone(), ia: idx(case), ib: idx(ctrl) }
        })
        .collect()
}

/// the design's null pairs on the quantified samples (indices into `quant`)
pub fn null_pairs(design: &Design, quant: &[Quant]) -> Vec<(usize, usize)> {
    let have: HashMap<&str, usize> = quant.iter().enumerate().map(|(i, q)| (q.0.as_str(), i)).collect();
    design.null.iter().filter_map(|(a, b)| Some((*have.get(a.as_str())?, *have.get(b.as_str())?))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tx(id: &str, ex: &[(u32, u32)]) -> Tx {
        Tx { id: id.into(), gene_id: "G".into(), gene: "g".into(), chrom: "chr1".into(), strand: b'+', exons: ex.to_vec() }
    }

    #[test]
    fn cassette_unit() {
        // t1 skips the middle exon of t2: one unit, the cassette, held by t2
        let (a, b) = (tx("t1", &[(0, 100), (300, 400)]), tx("t2", &[(0, 100), (180, 220), (300, 400)]));
        let mut u = Vec::new();
        units_of(0, &[&a, &b], &mut u);
        assert_eq!(u.len(), 1);
        assert_eq!(u[0].regs, vec![(180, 220)]);
        assert_eq!(u[0].inc, vec![1]);
        assert_eq!(u[0].label, "SE");
        assert_eq!(unit_id(&[&a, &b], &u[0]), "G:t2");
    }

    #[test]
    fn ids_and_chroms() {
        assert_eq!(base_id("ENST0001.4"), "ENST0001");
        assert_eq!(base_id("novel.4"), "novel.4");
        assert_eq!(chrom_name("MT"), "chrM");
        assert_eq!(chrom_name("7"), "chr7");
    }
}
