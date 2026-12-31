//! A GTF (Ensembl / GENCODE or NCBI RefSeq) -> `Source`: genes keyed by (chromosome, gene_id), transcripts by transcript_id,
//! 0-based half-open. Lines are cut out in parallel (he_seq::gtf), then grouped in file order.
use super::model::*;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq)]
enum K {
    Gene,
    Tx,
    Exon,
    Cds,
    Start,
    Stop,
}

struct Rec<'a> {
    k: K,
    chrom: &'a str,
    s: u32,
    e: u32,
    strand: u8,
    frame: u8,
    source: &'a str,
    gene: &'a str,
    tx: &'a str,
    attrs: &'a str,
}

fn rec(l: he_seq::gtf::Line<'_>) -> Option<Rec<'_>> {
    let k = match l.feature {
        "gene" => K::Gene,
        "transcript" => K::Tx,
        "exon" => K::Exon,
        "CDS" => K::Cds,
        "start_codon" => K::Start,
        "stop_codon" => K::Stop,
        _ => return None,
    };
    let [gene, tx] = he_seq::gtf::attrs(l.attrs, ["gene_id", "transcript_id"]);
    if gene.is_empty() || (k != K::Gene && tx.is_empty()) {
        return None;
    }
    let (s, e) = l.span0();
    Some(Rec { k, chrom: l.chrom, s, e, strand: l.strand, frame: l.frame, source: l.source, gene, tx, attrs: l.attrs })
}

/// The db_xref values of an attribute string, comma-separated.
fn xrefs(a: &str) -> String {
    he_seq::gtf::pairs(a).filter(|(k, _)| *k == "db_xref").map(|(_, v)| v).collect::<Vec<_>>().join(",")
}

fn widen(v: &mut Option<(u32, u32)>, s: u32, e: u32) {
    *v = Some(v.map_or((s, e), |(a, b)| (a.min(s), b.max(e))));
}

/// Read a GTF held whole.
pub fn read(b: &[u8]) -> Source {
    let recs = he_seq::gtf::parse(b, rec);
    let mut src = Source::default();
    let mut chrom_ix: HashMap<&str, u32> = HashMap::new();
    let mut gene_ix: HashMap<(u32, &str), usize> = HashMap::new();
    let mut tx_ix: HashMap<(usize, &str), usize> = HashMap::new();
    let mut gene_attrs: Vec<Option<&str>> = Vec::new();
    for r in &recs {
        let c = *chrom_ix.entry(r.chrom).or_insert_with(|| {
            src.chroms.push(r.chrom.to_string());
            src.chroms.len() as u32 - 1
        });
        let gi = *gene_ix.entry((c, r.gene)).or_insert_with(|| {
            src.genes.push(Gene { chrom: c, strand: r.strand, id: r.gene.to_string(), source: r.source.to_string(), ..Default::default() });
            gene_attrs.push(None);
            src.genes.len() - 1
        });
        if r.k == K::Gene {
            gene_attrs[gi] = Some(r.attrs);
            src.genes[gi].source = r.source.to_string();
            src.genes[gi].line = Some((r.s, r.e));
            continue;
        }
        if gene_attrs[gi].is_none() {
            // genes without a gene line take their fields from their first transcript line
            gene_attrs[gi] = Some(r.attrs);
        }
        let g = &mut src.genes[gi];
        let ti = *tx_ix.entry((gi, r.tx)).or_insert_with(|| {
            let a = r.attrs;
            let [name, bt, bt2, tsl_v, ccds, product] =
                he_seq::gtf::attrs(a, ["transcript_name", "transcript_biotype", "transcript_type", "transcript_support_level", "ccds_id", "product"]);
            let tags = he_seq::gtf::tags(a).fold(0, |m, t| m | tag::of(t));
            g.txs.push(Tx {
                id: r.tx.to_string(),
                name: name.to_string(),
                biotype_name: if bt.is_empty() { bt2 } else { bt }.to_string(),
                tags,
                tsl: tsl_v.to_string(),
                xref: xrefs(a),
                ccds: ccds.to_string(),
                product: product.to_string(),
                ..Default::default()
            });
            g.txs.len() - 1
        });
        let t = &mut g.txs[ti];
        match r.k {
            K::Exon => {
                t.exons.push((r.s, r.e));
                t.exon_ids.push(he_seq::gtf::attr(r.attrs, "exon_id").unwrap_or("").to_string());
                if t.product.is_empty() {
                    if let Some(p) = he_seq::gtf::attr(r.attrs, "product") {
                        t.product = p.to_string();
                    }
                }
            }
            K::Cds => {
                t.cds.push((r.s, r.e, r.frame));
                if t.protein.is_empty() {
                    t.protein = he_seq::gtf::attr(r.attrs, "protein_id").unwrap_or("").to_string();
                }
            }
            K::Start => widen(&mut t.start_codon, r.s, r.e),
            K::Stop => widen(&mut t.stop_codon, r.s, r.e),
            K::Tx => {
                if t.xref.is_empty() {
                    t.xref = xrefs(r.attrs);
                }
                // the tags of a transcript line (a transcript may have them only there)
                t.tags |= he_seq::gtf::tags(r.attrs).fold(0, |m, x| m | tag::of(x));
            }
            K::Gene => unreachable!(),
        }
    }
    for (g, a) in src.genes.iter_mut().zip(gene_attrs) {
        let a = a.unwrap_or("");
        let [name, ncbi_name, bt, bt2, desc] = he_seq::gtf::attrs(a, ["gene_name", "gene", "gene_biotype", "gene_type", "description"]);
        g.symbol = if name.is_empty() { ncbi_name } else { name }.to_string();
        g.biotype_name = if bt.is_empty() { bt2 } else { bt }.to_string();
        g.biotype = bio::code(&g.biotype_name);
        g.desc = desc.to_string();
        g.xref = xrefs(a);
        g.ncbi_id = he_seq::gtf::pairs(a).find_map(|(k, v)| (k == "db_xref").then(|| v.strip_prefix("GeneID:")).flatten()).unwrap_or("").to_string();
        for t in &mut g.txs {
            let mut ex: Vec<((u32, u32), String)> = t.exons.drain(..).zip(t.exon_ids.drain(..)).collect();
            ex.sort_by_key(|x| x.0);
            ex.dedup_by_key(|x| x.0);
            (t.exons, t.exon_ids) = ex.into_iter().unzip();
            t.cds.sort_unstable();
            t.biotype = match t.biotype_name.as_str() {
                "mRNA" | "" if !t.cds.is_empty() => bio::CODING,
                x => bio::code(x),
            };
        }
        g.txs.retain(|t| !t.exons.is_empty());
    }
    src.genes.retain(|g| !g.txs.is_empty() || g.line.is_some());
    src
}
