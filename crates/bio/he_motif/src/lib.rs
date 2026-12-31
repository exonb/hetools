//! RNA binding motifs for splicing questions.
//!
//! * [`read_meme`]: position weight matrices from a MEME motif file (alphabet ACGU or ACGT; letter-probability rows).
//! * [`Pwm::hits`]: the start positions where a sequence (sense strand, DNA or RNA letters) scores at least a relative score
//!   (0 = the matrix minimum, 1 = its maximum; 0.85 is usual for 6-8 letter RNA motifs). Log-odds against a uniform background with
//!   a small pseudocount, so an absent letter is unlikely, not impossible.
//! * [`Region`] / [`exon_regions`]: an exon with its two flanking introns (upstream, exon, downstream), on the gene's strand.
//! * [`enrichment`]: hits of one region against the pooled rate of the same region kind over a background of exons (Poisson upper
//!   tail): a motif cluster at one exon, not a motif that is everywhere.
//!
//! The motif position rules of splicing (a repressor upstream of an exon represses it, downstream activates it, etc.) are read by the
//! caller from the region of the hits.
use anyhow::{bail, Context, Result};

/// One position weight matrix: log-odds per position for A, C, G, U.
#[derive(Debug, Clone)]
pub struct Pwm {
    /// the motif name in the file
    pub name: String,
    /// the protein: the upper-case symbol read from the name (`oRNA254_PTBP1__1_` -> PTBP1, `RNCMPT00001_A1CF_Homo_sapiens` -> A1CF)
    pub protein: String,
    pub lo: Vec<[f32; 4]>,
    min: f32,
    max: f32,
}

/// The protein symbol in a motif name.
pub fn protein_of(name: &str) -> String {
    let mut parts = name.split('_').filter(|p| !p.is_empty());
    let first = parts.next().unwrap_or(name);
    let sym = if first.starts_with("oRNA") || first.starts_with("RNCMPT") || first.starts_with("M0") { parts.next().unwrap_or(first) } else { first };
    sym.to_uppercase()
}

/// Matrices of a MEME file.
pub fn read_meme(text: &str) -> Result<Vec<Pwm>> {
    let mut out = Vec::new();
    let mut lines = text.lines().peekable();
    while let Some(l) = lines.next() {
        let l = l.trim();
        let Some(rest) = l.strip_prefix("MOTIF") else { continue };
        let name = rest.split_whitespace().next().context("MOTIF without a name")?.to_string();
        // up to the matrix header
        let mut w = 0usize;
        for h in lines.by_ref() {
            let h = h.trim();
            if h.starts_with("letter-probability") {
                let wpos = h.split_whitespace().position(|t| t == "w=").context("letter-probability without w=")?;
                w = h.split_whitespace().nth(wpos + 1).and_then(|t| t.parse().ok()).context("bad w=")?;
                break;
            }
        }
        if w == 0 {
            bail!("motif {}: no letter-probability matrix", name);
        }
        let mut lo = Vec::with_capacity(w);
        while lo.len() < w {
            let r = lines.next().with_context(|| format!("motif {}: matrix cut short", name))?;
            let v: Vec<f32> = r.split_whitespace().filter_map(|t| t.parse().ok()).collect();
            if v.len() < 4 {
                continue;
            }
            let s: f32 = v[..4].iter().sum::<f32>().max(1e-9);
            let row: [f32; 4] = std::array::from_fn(|i| ((v[i] / s * 0.97 + 0.0075) / 0.25).log2());
            lo.push(row);
        }
        let min = lo.iter().map(|r| r.iter().cloned().fold(f32::INFINITY, f32::min)).sum();
        let max = lo.iter().map(|r| r.iter().cloned().fold(f32::NEG_INFINITY, f32::max)).sum();
        out.push(Pwm { protein: protein_of(&name), name, lo, min, max });
    }
    Ok(out)
}

fn code(c: u8) -> Option<usize> {
    match c {
        b'A' | b'a' => Some(0),
        b'C' | b'c' => Some(1),
        b'G' | b'g' => Some(2),
        b'T' | b't' | b'U' | b'u' => Some(3),
        _ => None,
    }
}

impl Pwm {
    pub fn width(&self) -> usize {
        self.lo.len()
    }

    /// Start positions scoring at least `rel` of the way from the minimum to the maximum score (windows with N skipped).
    pub fn hits(&self, seq: &[u8], rel: f32) -> Vec<usize> {
        let w = self.lo.len();
        let thr = self.min + rel * (self.max - self.min);
        let mut out = Vec::new();
        if seq.len() < w {
            return out;
        }
        'pos: for i in 0..=seq.len() - w {
            let mut s = 0f32;
            for (k, row) in self.lo.iter().enumerate() {
                match code(seq[i + k]) {
                    Some(c) => s += row[c],
                    None => continue 'pos,
                }
            }
            if s >= thr {
                out.push(i);
            }
        }
        out
    }
}

/// The reverse complement (DNA letters).
pub fn revcomp(s: &[u8]) -> Vec<u8> {
    s.iter()
        .rev()
        .map(|c| match c.to_ascii_uppercase() {
            b'A' => b'T',
            b'C' => b'G',
            b'G' => b'C',
            b'T' | b'U' => b'A',
            x => x,
        })
        .collect()
}

/// The three regions of an exon on its gene's strand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Region {
    Upstream,
    Exon,
    Downstream,
}

impl Region {
    pub fn name(self) -> &'static str {
        match self {
            Region::Upstream => "upstream intron",
            Region::Exon => "exon",
            Region::Downstream => "downstream intron",
        }
    }
}

/// Genome intervals (0-based, half-open) of the regions of exon [s, e) on `strand` (b'+' / b'-'), `flank` bases of intron on each side.
pub fn exon_regions(s: i64, e: i64, strand: u8, flank: i64) -> [(Region, i64, i64); 3] {
    let left = (s - flank).max(0);
    if strand == b'-' {
        [(Region::Upstream, e, e + flank), (Region::Exon, s, e), (Region::Downstream, left, s)]
    } else {
        [(Region::Upstream, left, s), (Region::Exon, s, e), (Region::Downstream, e, e + flank)]
    }
}

/// Poisson upper tail P(X >= k) for mean m.
pub fn poisson_sf(k: usize, m: f64) -> f64 {
    if k == 0 {
        return 1.0;
    }
    if m <= 0.0 {
        return 0.0;
    }
    // 1 - P(X <= k - 1), summed term by term
    let mut term = (-m).exp();
    let mut cdf = term;
    for i in 1..k {
        term *= m / i as f64;
        cdf += term;
    }
    (1.0 - cdf).max(0.0)
}

/// One region against the background: hits, bases, the expected hits at the pooled rate, the Poisson upper tail.
#[derive(Debug, Clone, Copy)]
pub struct Enr {
    pub hits: usize,
    pub bases: usize,
    pub expected: f64,
    pub p: f64,
}

/// Hits of a region against the pooled hit rate per base of the same region kind (`bg_hits` / `bg_bases`).
pub fn enrichment(hits: usize, bases: usize, bg_hits: usize, bg_bases: usize) -> Enr {
    let rate = if bg_bases > 0 { bg_hits as f64 / bg_bases as f64 } else { 0.0 };
    let expected = rate * bases as f64;
    Enr { hits, bases, expected, p: poisson_sf(hits, expected) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEME: &str = "MEME version 4\n\nALPHABET= ACGU\n\nMOTIF oRNA254_PTBP1__1_\nletter-probability matrix: alength= 4 w= 4 nsites= 20 E= 0\n\
        0 1 0 0\n0 0 0 1\n0 0 0 1\n0 1 0 0\n";

    #[test]
    fn reads_and_scans() {
        let m = read_meme(MEME).unwrap();
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].protein, "PTBP1");
        assert_eq!(m[0].width(), 4);
        assert_eq!(m[0].hits(b"AACTTCAACUUCA", 0.99), vec![2, 8]);
        assert!(m[0].hits(b"AAAAAAA", 0.85).is_empty());
    }

    #[test]
    fn names_and_regions() {
        assert_eq!(protein_of("RNCMPT00001_A1CF_Homo_sapiens"), "A1CF");
        assert_eq!(protein_of("oRNA275_RBFOX2"), "RBFOX2");
        let r = exon_regions(1000, 1100, b'-', 300);
        assert_eq!(r[0], (Region::Upstream, 1100, 1400));
        assert_eq!(revcomp(b"ACGTN"), b"NACGT".to_vec());
    }

    #[test]
    fn poisson() {
        assert!((poisson_sf(1, 1.0) - (1.0 - (-1f64).exp())).abs() < 1e-12);
        assert_eq!(poisson_sf(0, 3.0), 1.0);
        let e = enrichment(10, 300, 100, 30000);
        assert!(e.expected - 1.0 < 1e-9 && e.p < 1e-6);
    }
}
