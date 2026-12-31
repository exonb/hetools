//! Run he_nbglm on a tab-separated count table: `nbglm_tsv <dir> <a:b>...`.
//! `<dir>/counts.tsv` = gene_id + one column per sample; `<dir>/coldata.tsv` = sample, group (first group listed = reference).
//! Optional `<dir>/len.tsv` = average transcript lengths (same layout). Writes `<dir>/nbglm_fit.csv` and `<dir>/nbglm_<a>_v_<b>.csv`.
use std::io::Write;
use std::path::Path;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = Path::new(&args[0]);
    let coldata = std::fs::read_to_string(dir.join("coldata.tsv"))?;
    let mut levels: Vec<String> = Vec::new();
    let mut by_sample = std::collections::HashMap::new();
    for line in coldata.lines().skip(1) {
        let f: Vec<&str> = line.split('\t').collect();
        if !levels.iter().any(|l| l == f[1]) {
            levels.push(f[1].to_string());
        }
        by_sample.insert(f[0].to_string(), f[1].to_string());
    }
    let text = std::fs::read_to_string(dir.join("counts.tsv"))?;
    let mut lines = text.lines();
    let header: Vec<&str> = lines.next().unwrap().split('\t').skip(1).collect();
    let m = header.len();
    let group: Vec<usize> = header.iter().map(|s| levels.iter().position(|l| *l == by_sample[*s]).unwrap()).collect();
    let mut ids = Vec::new();
    let mut rows: Vec<Vec<f64>> = Vec::new();
    for line in lines {
        let mut f = line.split('\t');
        ids.push(f.next().unwrap().to_string());
        rows.push(f.map(|v| v.parse().unwrap()).collect());
    }
    let n = ids.len();
    let mut counts = vec![0.0; n * m];
    for (i, r) in rows.iter().enumerate() {
        for j in 0..m {
            counts[i + n * j] = r[j];
        }
    }
    // optional <dir>/len.tsv: average transcript length per gene and sample, same layout as counts.tsv
    let avg_len = std::fs::read_to_string(dir.join("len.tsv")).ok().map(|t| {
        let mut l = vec![0.0; n * m];
        for (i, line) in t.lines().skip(1).enumerate() {
            for (j, v) in line.split('\t').skip(1).enumerate() {
                l[i + n * j] = v.parse().unwrap();
            }
        }
        l
    });
    let d = he_nbglm::Data { counts, n, m, group, levels: levels.clone(), avg_len };
    let t0 = std::time::Instant::now();
    let fit = he_nbglm::fit(&d, 18)?;
    eprintln!("he_nbglm fit {:.2} s; trend {}; prior variance {:.4}; sf {:?}", t0.elapsed().as_secs_f64(), fit.trend, fit.prior_var, fit.sf);
    for note in &fit.notes {
        eprintln!("NOTE {note}");
    }
    let mut w = std::io::BufWriter::new(std::fs::File::create(dir.join("nbglm_fit.csv"))?);
    writeln!(w, "gene_id,baseMean,dispGeneEst,dispFit,dispersion,maxCooks")?;
    for i in 0..n {
        writeln!(w, "{},{},{},{},{},{}", ids[i], fit.base_mean[i], fit.disp_gene_est[i], fit.disp_fit[i], fit.dispersion[i], fit.max_cooks[i])?;
    }
    for c in &args[1..] {
        let (a, b) = c.split_once(':').unwrap();
        let (la, lb) = (levels.iter().position(|l| l == a).unwrap(), levels.iter().position(|l| l == b).unwrap());
        let r = he_nbglm::results(&d, &fit, la, lb);
        let mut w = std::io::BufWriter::new(std::fs::File::create(dir.join(format!("nbglm_{a}_v_{b}.csv")))?);
        writeln!(w, "gene_id,baseMean,log2FoldChange,lfcSE,stat,pvalue,padj")?;
        for i in 0..n {
            writeln!(w, "{},{},{},{},{},{},{}", ids[i], fit.base_mean[i], r.lfc[i], r.se[i], r.stat[i], r.pvalue[i], r.padj[i])?;
        }
        eprintln!(
            "{c}: padj<0.05 {}; Cook's {}; filter theta {:.3} cutoff {:.3}",
            r.padj.iter().filter(|&&q| q < 0.05).count(),
            r.cooks_outlier,
            r.filter_theta,
            r.filter_cutoff
        );
    }
    Ok(())
}
