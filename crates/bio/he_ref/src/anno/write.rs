//! `Laid` -> one block of schema `anno`.
use super::derive::Laid;
use super::model::NONE;
use crate::err;
use crate::schema::anno as s;
use he_block::Region;
use std::io;

/// The exon ids of transcript `k` when one differs from the gene's exon table, comma-separated; else "".
fn own_ids(g: &super::derive::LGene, k: usize, t: &super::model::Tx) -> String {
    let ix = &g.tx_exons[k];
    let differs = t.exon_ids.len() == ix.len() && t.exon_ids.iter().zip(ix).any(|(id, &x)| !id.is_empty() && *id != g.exon_ids[x as usize]);
    if differs {
        t.exon_ids.join(",")
    } else {
        String::new()
    }
}

fn span(v: Option<(u32, u32)>) -> (u32, u32) {
    v.unwrap_or((NONE, NONE))
}

pub fn region(l: &Laid, source: &[(String, String)], ident: [u8; 32]) -> io::Result<Region> {
    let gs = &l.genes;
    let txs = || gs.iter().flat_map(|g| g.g.txs.iter());
    let n_tx = txs().count() as u64;
    let n_exon: u64 = gs.iter().map(|g| g.exons.len() as u64).sum();
    let n_cds: u64 = txs().map(|t| t.cds.len() as u64).sum();
    let n_intron: u64 = gs.iter().map(|g| g.introns.len() as u64).sum();
    let gsum = |f: &dyn Fn(&super::derive::LGene) -> usize| gs.iter().map(f).sum::<usize>() as u64;
    let tsum = |f: &dyn Fn(&super::model::Tx) -> usize| txs().map(f).sum::<usize>() as u64;
    let size = s::Size {
        chrom: s::ChromSize { rows: l.chroms.len() as u64, name: l.chroms.iter().map(|c| c.len() as u64).sum() },
        gene: s::GeneSize {
            rows: gs.len() as u64,
            id: gsum(&|g| g.g.id.len()),
            symbol: gsum(&|g| g.g.symbol.len()),
            ncbi_id: gsum(&|g| g.g.ncbi_id.len()),
            ncbi_symbol: gsum(&|g| g.g.ncbi_symbol.len()),
            desc: gsum(&|g| g.g.desc.len()),
            xref: gsum(&|g| g.g.xref.len()),
            alias: gsum(&|g| g.g.alias.iter().map(|a| a.len() + 1).sum::<usize>().saturating_sub(1)),
        },
        tx: s::TxSize {
            rows: n_tx,
            exons: gsum(&|g| g.tx_exons.iter().map(|v| v.len()).sum()),
            id: tsum(&|t| t.id.len()),
            name: tsum(&|t| t.name.len()),
            ncbi_id: tsum(&|t| t.ncbi_id.len()),
            protein: tsum(&|t| t.protein.len()),
            ccds: tsum(&|t| t.ccds.len()),
            product: tsum(&|t| t.product.len()),
            xref: tsum(&|t| t.xref.len()),
            alias: tsum(&|t| t.alias.iter().map(|a| a.len() + 1).sum::<usize>().saturating_sub(1)),
            exon_ids: gsum(&|g| g.g.txs.iter().enumerate().map(|(k, t)| own_ids(g, k, t).len()).sum()),
        },
        exon: s::ExonSize { rows: n_exon, id: gsum(&|g| g.exon_ids.iter().map(|x| x.len()).sum()) },
        cds: s::CdsSize { rows: n_cds },
        intron: s::IntronSize { rows: n_intron },
        junction: s::JunctionSize { rows: l.junctions.len() as u64 },
        site: s::SiteSize { rows: l.sites.len() as u64 },
        name: s::NameSize { rows: l.names.len() as u64, key: l.names.iter().map(|x| x.0.len() as u64).sum(), hits: l.names.iter().map(|x| x.1.len() as u64).sum() },
        biotype: s::BiotypeSize { rows: l.biotypes.len() as u64, name: l.biotypes.iter().map(|x| x.0.len() as u64).sum() },
        label: s::LabelSize { rows: l.labels.len() as u64, name: l.labels.iter().map(|x| x.len() as u64).sum() },
        source: s::SourceSize { rows: source.len() as u64, key: source.iter().map(|x| x.0.len() as u64).sum(), value: source.iter().map(|x| x.1.len() as u64).sum() },
    };
    let h = s::plan(&size, ident).map_err(err)?;
    let mut r = Region::new(h.size as usize);
    h.write(r.bytes_mut()).map_err(err)?;
    let mut w = s::write(&h, r.bytes_mut(), &size).map_err(err)?;

    for (i, c) in l.chroms.iter().enumerate() {
        w.chrom.name.push_str(c).map_err(err)?;
        w.chrom.len[i] = l.chrom_len[i];
        w.chrom.gene_lo[i] = gs.partition_point(|g| (g.g.chrom as usize) < i) as u32;
        w.chrom.gene_hi[i] = gs.partition_point(|g| (g.g.chrom as usize) <= i) as u32;
    }
    let (mut ti, mut ei, mut ci, mut ii) = (0u32, 0u32, 0u32, 0u32);
    let mut maxend = 0u32;
    for (gi, g) in gs.iter().enumerate() {
        let x = &mut w.gene;
        if gi == 0 || gs[gi - 1].g.chrom != g.g.chrom {
            maxend = 0;
        }
        maxend = maxend.max(g.end);
        x.chrom[gi] = g.g.chrom;
        x.start[gi] = g.start;
        x.end[gi] = g.end;
        x.maxend[gi] = maxend;
        x.strand[gi] = g.g.strand;
        x.biotype[gi] = l.bt(&g.g.biotype_name, g.g.biotype);
        x.source[gi] = l.label(&g.g.source);
        x.ncbi_biotype[gi] = if g.g.ncbi_biotype_name.is_empty() { 0 } else { l.bt(&g.g.ncbi_biotype_name, super::model::bio::code(&g.g.ncbi_biotype_name)) };
        x.ncbi_source[gi] = l.label(&g.g.ncbi_source);
        x.flags[gi] = g.g.flags;
        x.tx_lo[gi] = ti;
        x.tx_hi[gi] = ti + g.g.txs.len() as u32;
        x.exon_lo[gi] = ei;
        x.exon_hi[gi] = ei + g.exons.len() as u32;
        x.intron_lo[gi] = ii;
        x.intron_hi[gi] = ii + g.introns.len() as u32;
        x.main_tx[gi] = if g.main_tx == NONE { NONE } else { ti + g.main_tx };
        x.exonic[gi] = g.exonic;
        for (col, v) in [(&mut x.id, &g.g.id), (&mut x.symbol, &g.g.symbol), (&mut x.ncbi_id, &g.g.ncbi_id), (&mut x.ncbi_symbol, &g.g.ncbi_symbol), (&mut x.desc, &g.g.desc), (&mut x.xref, &g.g.xref)] {
            col.push_str(v).map_err(err)?;
        }
        x.alias.push_str(&g.g.alias.join(",")).map_err(err)?;
        for (k, t) in g.g.txs.iter().enumerate() {
            let y = &mut w.tx;
            let r = ti as usize;
            let (s0, e0) = t.span();
            y.gene[r] = gi as u32;
            y.start[r] = s0;
            y.end[r] = e0;
            y.tags[r] = t.tags;
            y.biotype[r] = l.bt(&t.biotype_name, t.biotype);
            y.tsl[r] = l.label(&t.tsl);
            y.exons.push(&g.tx_exons[k]).map_err(err)?;
            y.alias.push_str(&t.alias.join(",")).map_err(err)?;
            y.exon_ids.push_str(&own_ids(g, k, t)).map_err(err)?;
            y.cds_lo[r] = ci;
            y.cds_hi[r] = ci + t.cds.len() as u32;
            (y.cds_s[r], y.cds_e[r]) = span(t.cds_span());
            (y.start_codon_s[r], y.start_codon_e[r]) = span(t.start_codon);
            (y.stop_codon_s[r], y.stop_codon_e[r]) = span(t.stop_codon);
            for (col, v) in [(&mut y.id, &t.id), (&mut y.name, &t.name), (&mut y.ncbi_id, &t.ncbi_id), (&mut y.protein, &t.protein), (&mut y.ccds, &t.ccds), (&mut y.product, &t.product), (&mut y.xref, &t.xref)] {
                col.push_str(v).map_err(err)?;
            }
            for &(a, b, f) in &t.cds {
                let c = ci as usize;
                w.cds.start[c] = a;
                w.cds.end[c] = b;
                w.cds.frame[c] = f;
                ci += 1;
            }
            ti += 1;
        }
        for (k, &(a, b)) in g.exons.iter().enumerate() {
            let e = ei as usize;
            w.exon.start[e] = a;
            w.exon.end[e] = b;
            w.exon.flags[e] = g.exon_flags[k];
            w.exon.id.push_str(&g.exon_ids[k]).map_err(err)?;
            ei += 1;
        }
        for (k, &(a, b)) in g.introns.iter().enumerate() {
            let i = ii as usize;
            w.intron.start[i] = a;
            w.intron.end[i] = b;
            w.intron.flags[i] = g.intron_flags[k];
            ii += 1;
        }
    }
    for (i, &(c, a, b, m)) in l.junctions.iter().enumerate() {
        (w.junction.chrom[i], w.junction.start[i], w.junction.end[i], w.junction.strand[i]) = (c, a, b, m);
    }
    for (i, &(c, p, m)) in l.sites.iter().enumerate() {
        (w.site.chrom[i], w.site.pos[i], w.site.mask[i]) = (c, p, m);
    }
    for (k, v) in &l.names {
        w.name.key.push_str(k).map_err(err)?;
        w.name.hits.push(v).map_err(err)?;
    }
    for (i, (n, c)) in l.biotypes.iter().enumerate() {
        w.biotype.name.push_str(n).map_err(err)?;
        w.biotype.class[i] = *c;
    }
    for n in &l.labels {
        w.label.name.push_str(n).map_err(err)?;
    }
    for (k, v) in source {
        w.source.key.push_str(k).map_err(err)?;
        w.source.value.push_str(v).map_err(err)?;
    }
    drop(w);
    Ok(r)
}
