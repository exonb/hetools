//! An added annotation (NCBI RefSeq) merged into the main one (Ensembl). The main annotation stays as it is: its genes, ids,
//! exons and transcripts; the added one only joins it.
//!
//! Chromosomes: an added chromosome is used only when it maps to a main one (the NCBI assembly report: RefSeq accession ->
//! sequence name / GenBank accession / UCSC name, lengths equal; else the same name up to a `chr` prefix), and only when its
//! introns line up with the main annotation (`Check`): a shifted or another assembly's chromosome matches almost none of the main
//! introns and, with the sequence file, its introns are not GT-AG. Such chromosomes are left out and reported.
//!
//! Transcripts, each on its own (same strand throughout), by their own evidence first:
//! - the same intron chain as main transcripts (single-exon: the same exon): nothing is added; every such main transcript takes
//!   the NCBI id (`ncbi_id`; NM_ before NR_ before XM_ before XR_) and the tag NCBI (and RefSeq Select);
//! - else it joins the overlapping main gene whose splice sites it shares the most;
//! - else (no splice site shared, single-exon ones included) it follows its NCBI gene: into the main gene that gene joined,
//!   else into the added gene of that NCBI gene. Nothing is dropped.
//!
//! Genes: an NCBI gene joins the main gene most of its transcripts joined (same chain or shared sites); one with no such
//! transcript joins, on the same strand and overlapping, the main gene with its symbol as gene name, else the same start and end,
//! else a shared start or end (largest overlap first). Of the NCBI genes joining one main gene, the one of the same symbol, then
//! the most transcripts, gives the gene its GeneID, symbol and description; the others' GeneIDs and symbols become aliases. NCBI
//! genes that join none become added genes (`ncbi:<GeneID>`).
use super::model::*;
use crate::seq::SeqFile;
use std::collections::{HashMap, HashSet};

/// What happened to one added chromosome.
#[derive(Clone, Debug)]
pub struct ChromCheck {
    pub added: String,
    pub main: Option<String>,
    /// introns of the added annotation there, and how many of them are introns of the main annotation
    pub introns: usize,
    pub same: usize,
    /// GT-AG / GC-AG / AT-AC introns out of those read from the sequence file (None: no sequence file)
    pub canonical: Option<(usize, usize)>,
    pub used: bool,
    pub why: String,
}

#[derive(Default, Debug)]
pub struct Stat {
    pub chroms: Vec<ChromCheck>,
    pub same_chain: usize,
    pub joined_tx: usize,
    pub added_tx: usize,
    pub joined_genes: usize,
    pub added_genes: usize,
    /// NCBI genes joined to a main gene that took another NCBI gene's GeneID (kept as aliases)
    pub alias_genes: usize,
    /// NCBI genes without transcripts (gene lines only) joined to a main gene, and those left out
    pub bare_joined: usize,
    pub bare_left: usize,
}

/// RefSeq accession -> the names it is known by (assembly report columns).
pub fn report_names(text: &str) -> HashMap<String, (Vec<String>, u64)> {
    let mut m = HashMap::new();
    for l in text.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()) {
        let c: Vec<&str> = l.split('\t').map(|x| x.trim()).collect();
        if c.len() < 10 {
            continue;
        }
        // Sequence-Name, Sequence-Role, Assigned-Molecule, Assigned-Molecule-Location/Type, GenBank-Accn, Relationship,
        // RefSeq-Accn, Assembly-Unit, Sequence-Length, UCSC-style-name
        // the molecule name only for the molecule itself (alternate loci and patches carry their chromosome there too)
        let molecule = if c[1] == "assembled-molecule" { c[2] } else { "" };
        let names: Vec<String> = [c[0], molecule, c[4], c[9]].iter().filter(|x| !x.is_empty() && **x != "na").map(|x| x.to_string()).collect();
        let len = c[8].parse().unwrap_or(0);
        if c[6] != "na" {
            m.insert(c[6].to_string(), (names, len));
        }
    }
    m
}

fn bare(s: &str) -> &str {
    s.strip_prefix("chr").unwrap_or(s)
}

fn same_name(a: &str, b: &str) -> bool {
    let (a, b) = (bare(a), bare(b));
    a == b || (matches!(a, "M" | "MT") && matches!(b, "M" | "MT"))
}

/// Added chromosome index -> main chromosome index.
fn map_chroms(main: &Source, add: &Source, report: Option<&HashMap<String, (Vec<String>, u64)>>, seq: Option<&SeqFile>) -> Vec<(Option<u32>, String)> {
    let find = |n: &str| main.chroms.iter().position(|m| same_name(m, n)).map(|i| i as u32);
    add.chroms
        .iter()
        .map(|a| {
            if let Some((names, len)) = report.and_then(|r| r.get(a)) {
                for n in names {
                    if let Some(i) = find(n) {
                        let main_len = seq.and_then(|s| s.chrom(&main.chroms[i as usize]).map(|c| s.len(c)));
                        return match main_len {
                            Some(l) if *len != 0 && l != *len => (None, format!("report length {len} != sequence length {l}")),
                            _ => (Some(i), format!("assembly report: {n}")),
                        };
                    }
                }
                return (None, "no main chromosome of the report's names".into());
            }
            match find(a) {
                Some(i) => (Some(i), "same name".into()),
                None => (None, "no main chromosome of that name".into()),
            }
        })
        .collect()
}

fn canonical(seq: &SeqFile, c: usize, strand: u8, s: u32, e: u32) -> bool {
    if e < s + 4 || e as u64 > seq.len(c) {
        return false;
    }
    let d = seq.fetch(c, s as u64, s as u64 + 2).to_ascii_uppercase();
    let a = seq.fetch(c, e as u64 - 2, e as u64).to_ascii_uppercase();
    let m = [&d[..], &a[..]].concat();
    match strand {
        0 => matches!(&m[..], b"GTAG" | b"GCAG" | b"ATAC"),
        1 => matches!(&m[..], b"CTAC" | b"CTGC" | b"GTAT"),
        _ => false,
    }
}

type Chain = (u32, u8, Vec<(u32, u32)>);

fn chain_key(chrom: u32, strand: u8, t: &Tx) -> Chain {
    if t.exons.len() == 1 {
        (chrom, strand, t.exons.clone())
    } else {
        (chrom, strand, t.introns().collect())
    }
}

fn rank(id: &str) -> u8 {
    ["NM_", "NR_", "XM_", "XR_"].iter().position(|p| id.starts_with(p)).unwrap_or(4) as u8
}

fn overlap(a: (u32, u32), b: (u32, u32)) -> u32 {
    a.1.min(b.1).saturating_sub(a.0.max(b.0))
}

/// Merge `add` into `main` (in place).
pub fn merge(main: &mut Source, mut add: Source, report: Option<&HashMap<String, (Vec<String>, u64)>>, seq: Option<&SeqFile>) -> Stat {
    let mut st = Stat::default();
    let cmap = map_chroms(main, &add, report, seq);

    // main introns / sites by chromosome, and genes by (chrom, strand)
    let mut introns: HashSet<(u32, u8, u32, u32)> = HashSet::new();
    let mut chains: HashMap<Chain, Vec<(usize, usize)>> = HashMap::new();
    let mut by_cs: HashMap<(u32, u8), Vec<usize>> = HashMap::new();
    for (gi, g) in main.genes.iter().enumerate() {
        by_cs.entry((g.chrom, g.strand)).or_default().push(gi);
        for (ti, t) in g.txs.iter().enumerate() {
            for (s, e) in t.introns() {
                introns.insert((g.chrom, g.strand, s, e));
            }
            chains.entry(chain_key(g.chrom, g.strand, t)).or_default().push((gi, ti));
        }
    }
    let spans: Vec<(u32, u32)> = main.genes.iter().map(|g| g.span()).collect();
    let sites: Vec<HashSet<u32>> = main
        .genes
        .iter()
        .map(|g| g.txs.iter().flat_map(|t| t.introns().flat_map(|(s, e)| [s, e])).collect())
        .collect();

    // chromosome checks
    let mut ok = vec![false; add.chroms.len()];
    for (ci, (m, why)) in cmap.iter().enumerate() {
        let mut c = ChromCheck { added: add.chroms[ci].clone(), main: m.map(|i| main.chroms[i as usize].clone()), introns: 0, same: 0, canonical: None, used: false, why: why.clone() };
        if let Some(mi) = *m {
            let sc = seq.and_then(|s| s.chrom(&main.chroms[mi as usize]));
            let mut can = (0usize, 0usize);
            for g in add.genes.iter().filter(|g| g.chrom == ci as u32) {
                for t in &g.txs {
                    for (s, e) in t.introns() {
                        c.introns += 1;
                        c.same += introns.contains(&(mi, g.strand, s, e)) as usize;
                        if let (Some(sq), Some(cc)) = (seq, sc) {
                            can.1 += 1;
                            can.0 += canonical(sq, cc, g.strand, s, e) as usize;
                        }
                    }
                }
            }
            if sc.is_some() {
                c.canonical = Some(can);
            }
            // an offset or another assembly: almost no shared intron, splice motifs at random
            let shared = c.introns == 0 || c.same * 10 >= c.introns || c.introns < 20;
            let motif = c.canonical.is_none_or(|(k, n)| n == 0 || k * 10 >= n * 9);
            c.used = shared && motif && (c.introns >= 20 || c.canonical.is_some_and(|(k, n)| n > 0 && k * 10 >= n * 9) || c.why.starts_with("assembly report"));
            if !c.used {
                c.why = format!("{}; left out: {} of {} introns shared{}", c.why, c.same, c.introns, c.canonical.map_or(String::new(), |(k, n)| format!(", {k} of {n} canonical")));
            }
        }
        ok[ci] = c.used;
        st.chroms.push(c);
    }

    // transcripts: the same chain, else the main gene of the most shared splice sites, else (no evidence of their own) by gene
    let mut votes: HashMap<usize, HashMap<usize, usize>> = HashMap::new();
    let aspans: Vec<(u32, u32)> = add.genes.iter().map(|g| g.span()).collect();
    let bare: Vec<bool> = add.genes.iter().map(|g| g.txs.is_empty()).collect();
    let mut joins: Vec<(usize, Tx)> = Vec::new();
    let mut follow: Vec<(usize, Tx)> = Vec::new();
    for (agi, ag) in add.genes.iter_mut().enumerate() {
        if !ok[ag.chrom as usize] {
            continue;
        }
        let mc = cmap[ag.chrom as usize].0.unwrap();
        let cands = by_cs.get(&(mc, ag.strand)).map(|v| v.as_slice()).unwrap_or(&[]);
        for t in std::mem::take(&mut ag.txs) {
            if let Some(hit) = chains.get(&chain_key(mc, ag.strand, &t)) {
                st.same_chain += 1;
                *votes.entry(agi).or_default().entry(hit[0].0).or_default() += 1;
                for &(g, x) in hit {
                    let m = &mut main.genes[g].txs[x];
                    if m.ncbi_id.is_empty() {
                        m.ncbi_id = t.id.clone();
                    } else if rank(&t.id) < rank(&m.ncbi_id) {
                        let old = std::mem::replace(&mut m.ncbi_id, t.id.clone());
                        m.alias.push(old);
                    } else {
                        m.alias.push(t.id.clone());
                    }
                    m.tags |= tag::NCBI | (t.tags & tag::REFSEQ_SELECT);
                    if m.product.is_empty() {
                        m.product = t.product.clone();
                    }
                    if m.xref.is_empty() {
                        m.xref = t.xref.clone();
                    }
                }
                continue;
            }
            let sp = t.span();
            let best = cands
                .iter()
                .filter(|&&g| overlap(spans[g], sp) > 0)
                .map(|&g| (t.introns().flat_map(|(s, e)| [s, e]).filter(|p| sites[g].contains(p)).count(), std::cmp::Reverse(g)))
                .filter(|x| x.0 > 0)
                .max();
            match best {
                Some((_, std::cmp::Reverse(g))) => {
                    *votes.entry(agi).or_default().entry(g).or_default() += 1;
                    joins.push((g, t));
                }
                None => follow.push((agi, t)),
            }
        }
    }

    // genes: by votes, else by name / ends; per main gene, its own NCBI gene: the same symbol, then the most votes
    let mut joined: HashMap<usize, usize> = HashMap::new();
    let mut claims: HashMap<usize, Vec<(bool, usize, std::cmp::Reverse<usize>)>> = HashMap::new();
    for (agi, ag) in add.genes.iter().enumerate() {
        if !ok[ag.chrom as usize] {
            continue;
        }
        let v = votes.get(&agi);
        let to = v.and_then(|v| v.iter().max_by_key(|(g, n)| (**n, std::cmp::Reverse(**g))).map(|(g, _)| *g)).or_else(|| {
            let mc = cmap[ag.chrom as usize].0.unwrap();
            let sp = aspans[agi];
            let c = by_cs.get(&(mc, ag.strand))?;
            let pick = |f: &dyn Fn(usize) -> bool| c.iter().copied().filter(|&g| overlap(spans[g], sp) > 0 && f(g)).max_by_key(|&g| (overlap(spans[g], sp), std::cmp::Reverse(g)));
            pick(&|g| !ag.symbol.is_empty() && main.genes[g].symbol == ag.symbol)
                .or_else(|| pick(&|g| spans[g] == sp))
                .or_else(|| pick(&|g| spans[g].0 == sp.0 || spans[g].1 == sp.1))
        });
        if bare[agi] && to.is_none() {
            st.bare_left += 1;
        }
        if let Some(g) = to {
            st.bare_joined += bare[agi] as usize;
            joined.insert(agi, g);
            let same = !ag.symbol.is_empty() && main.genes[g].symbol == ag.symbol;
            let n = v.and_then(|v| v.get(&g)).copied().unwrap_or(0);
            claims.entry(g).or_default().push((same, n, std::cmp::Reverse(agi)));
        }
    }
    for (g, cl) in claims {
        let own = cl.iter().max().unwrap().2 .0;
        let m = &mut main.genes[g];
        let ag = &add.genes[own];
        m.ncbi_id = ag.ncbi_id.clone();
        m.ncbi_symbol = ag.symbol.clone();
        m.desc = ag.desc.clone();
        m.ncbi_biotype_name = ag.biotype_name.clone();
        m.ncbi_source = ag.source.clone();
        m.xref = ag.xref.clone();
        m.flags |= gflag::JOINED;
        if m.symbol.is_empty() && !ag.symbol.is_empty() {
            m.symbol = ag.symbol.clone();
            m.flags |= gflag::NCBI_SYMBOL;
        }
        st.joined_genes += 1;
        for &(_, _, std::cmp::Reverse(o)) in cl.iter().filter(|c| c.2 .0 != own) {
            let ag = &add.genes[o];
            st.alias_genes += 1;
            for k in [if ag.ncbi_id.is_empty() { String::new() } else { format!("GENEID:{}", ag.ncbi_id) }, ag.symbol.clone()] {
                if !k.is_empty() && !m.alias.contains(&k) {
                    m.alias.push(k);
                }
            }
        }
    }

    let added_tags = |t: &mut Tx| {
        t.ncbi_id = t.id.clone();
        t.tags |= tag::NCBI | if t.id.starts_with("XM_") || t.id.starts_with("XR_") { tag::PREDICTED } else { 0 };
    };
    for (g, mut t) in joins {
        added_tags(&mut t);
        main.genes[g].txs.push(t);
        st.joined_tx += 1;
    }
    let mut new_genes: HashMap<usize, Gene> = HashMap::new();
    for (agi, mut t) in follow {
        added_tags(&mut t);
        if let Some(&g) = joined.get(&agi) {
            main.genes[g].txs.push(t);
            st.joined_tx += 1;
            continue;
        }
        let ag = &add.genes[agi];
        st.added_tx += 1;
        new_genes
            .entry(agi)
            .or_insert_with(|| Gene {
                chrom: cmap[ag.chrom as usize].0.unwrap(),
                strand: ag.strand,
                id: if ag.ncbi_id.is_empty() { format!("ncbi:{}", ag.id) } else { format!("ncbi:{}", ag.ncbi_id) },
                symbol: ag.symbol.clone(),
                biotype_name: ag.biotype_name.clone(),
                biotype: ag.biotype,
                flags: gflag::ADDED,
                ncbi_id: ag.ncbi_id.clone(),
                ncbi_symbol: ag.symbol.clone(),
                desc: ag.desc.clone(),
                source: ag.source.clone(),
                ncbi_biotype_name: ag.biotype_name.clone(),
                ncbi_source: ag.source.clone(),
                xref: ag.xref.clone(),
                txs: vec![],
                line: None,
                alias: vec![],
            })
            .txs
            .push(t);
    }
    let mut ng: Vec<(usize, Gene)> = new_genes.into_iter().collect();
    ng.sort_by_key(|x| x.0);
    st.added_genes = ng.len();
    main.genes.extend(ng.into_iter().map(|x| x.1));
    st
}
