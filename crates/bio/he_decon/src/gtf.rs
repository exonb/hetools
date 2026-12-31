//! Intron length per gene from a GTF: the gene's span minus the union of all its exons (every transcript). The covariate
//! of the protocol bias between single-nucleus references (intron reads counted) and exonic / probe-based bulk data.
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::Path;

fn attr<'a>(a: &'a str, key: &str) -> Option<&'a str> {
    let i = a.find(key)?;
    let rest = &a[i + key.len()..];
    let s = rest.find('"')? + 1;
    let e = rest[s..].find('"')? + s;
    Some(&rest[s..e])
}

/// gene id (without version) -> intron length in bp.
pub fn intron_lengths(path: &Path) -> Result<HashMap<String, f64>> {
    let f = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut span: HashMap<String, (u64, u64)> = HashMap::new();
    let mut exons: HashMap<String, Vec<(u64, u64)>> = HashMap::new();
    for line in BufReader::with_capacity(1 << 20, f).lines() {
        let line = line?;
        if line.starts_with('#') {
            continue;
        }
        let mut it = line.splitn(9, '\t');
        let (_, _, kind) = (it.next(), it.next(), it.next());
        let Some(kind) = kind else { continue };
        if kind != "gene" && kind != "exon" {
            continue;
        }
        let (Some(s), Some(e)) = (it.next(), it.next()) else { continue };
        let (Ok(s), Ok(e)) = (s.parse::<u64>(), e.parse::<u64>()) else { continue };
        let Some(a) = it.nth(3) else { continue };
        let Some(id) = attr(a, "gene_id ") else { continue };
        let id = id.split('.').next().unwrap_or(id).to_string();
        if kind == "gene" {
            span.insert(id, (s, e));
        } else {
            exons.entry(id).or_default().push((s, e));
        }
    }
    let mut out = HashMap::with_capacity(span.len());
    for (id, (s, e)) in span {
        let Some(mut iv) = exons.remove(&id) else { continue };
        iv.sort_unstable();
        let mut tot = 0u64;
        let (mut cs, mut ce) = iv[0];
        for &(a, b) in &iv[1..] {
            if a > ce {
                tot += ce - cs + 1;
                (cs, ce) = (a, b);
            } else {
                ce = ce.max(b);
            }
        }
        tot += ce - cs + 1;
        out.insert(id, (e - s + 1).saturating_sub(tot) as f64);
    }
    Ok(out)
}
