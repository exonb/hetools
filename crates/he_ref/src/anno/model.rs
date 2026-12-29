//! The annotation while it is built: genes of one source read from a GTF, merged, given their derived fields, then written as
//! one block (`write`). Positions are 0-based half-open on the main annotation's chromosome names.

pub const NONE: u32 = u32::MAX;

pub mod bio {
    pub const OTHER: u8 = 0;
    pub const CODING: u8 = 1;
    pub const NMD: u8 = 2;
    pub const RETAINED_INTRON: u8 = 3;
    pub const LNC: u8 = 4;
    /// Ensembl / GENCODE biotype names, and the NCBI transcript biotypes (`mRNA` is coding when it has a CDS)
    pub fn code(s: &str) -> u8 {
        match s {
            "protein_coding" => CODING,
            "nonsense_mediated_decay" => NMD,
            "retained_intron" => RETAINED_INTRON,
            "lncRNA" | "lincRNA" | "antisense" | "lnc_RNA" | "antisense_RNA" => LNC,
            _ => OTHER,
        }
    }
}

pub mod tag {
    pub const BASIC: u16 = 1;
    pub const CANONICAL: u16 = 2;
    pub const MANE: u16 = 4;
    pub const MANE_PLUS: u16 = 8;
    pub const REFSEQ_SELECT: u16 = 16;
    pub const MAIN: u16 = 32;
    pub const NCBI: u16 = 64;
    pub const PREDICTED: u16 = 128;
    pub fn of(t: &str) -> u16 {
        match t {
            "basic" | "gencode_basic" => BASIC,
            "Ensembl_canonical" => CANONICAL,
            "MANE_Select" => MANE,
            "MANE_Plus_Clinical" => MANE_PLUS,
            "RefSeq Select" => REFSEQ_SELECT,
            _ => 0,
        }
    }
}

pub mod gflag {
    pub const MAIN: u8 = 1;
    pub const JOINED: u8 = 2;
    pub const ADDED: u8 = 4;
    /// the symbol is the NCBI one (the main gene had none)
    pub const NCBI_SYMBOL: u8 = 8;
}

#[derive(Clone, Debug, Default)]
pub struct Tx {
    pub id: String,
    pub name: String,
    pub biotype_name: String,
    pub biotype: u8,
    pub tags: u16,
    /// transcript_support_level as written
    pub tsl: String,
    /// exons as read, sorted by start
    pub exons: Vec<(u32, u32)>,
    /// CDS pieces (start, end, frame), sorted by start
    pub cds: Vec<(u32, u32, u8)>,
    pub start_codon: Option<(u32, u32)>,
    pub stop_codon: Option<(u32, u32)>,
    /// exon ids, one per exon (as read; "" when none)
    pub exon_ids: Vec<String>,
    pub ncbi_id: String,
    pub protein: String,
    pub ccds: String,
    pub product: String,
    /// db_xref values, comma-separated
    pub xref: String,
    /// more NCBI transcripts of the same intron chain
    pub alias: Vec<String>,
}

impl Tx {
    pub fn span(&self) -> (u32, u32) {
        (self.exons.first().map_or(0, |e| e.0), self.exons.iter().map(|e| e.1).max().unwrap_or(0))
    }
    pub fn introns(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.exons.windows(2).map(|w| (w[0].1, w[1].0))
    }
    pub fn cds_span(&self) -> Option<(u32, u32)> {
        Some((self.cds.first()?.0, self.cds.iter().map(|c| c.1).max()?))
    }
    pub fn cds_len(&self) -> u32 {
        self.cds.iter().map(|c| c.1 - c.0).sum()
    }
    pub fn len(&self) -> u32 {
        self.exons.iter().map(|e| e.1 - e.0).sum()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Gene {
    /// index into the chromosome names
    pub chrom: u32,
    /// 0 '+', 1 '-', 2 none
    pub strand: u8,
    pub id: String,
    pub symbol: String,
    pub biotype_name: String,
    pub biotype: u8,
    pub flags: u8,
    pub ncbi_id: String,
    pub ncbi_symbol: String,
    pub desc: String,
    /// GTF source column
    pub source: String,
    pub ncbi_biotype_name: String,
    pub ncbi_source: String,
    /// db_xref values, comma-separated
    pub xref: String,
    pub txs: Vec<Tx>,
    /// span of the gene line (NCBI genes may have no transcripts: pseudogenes)
    pub line: Option<(u32, u32)>,
    /// more names of the gene: the ids of NCBI single-exon transcripts folded into it
    pub alias: Vec<String>,
}

impl Gene {
    /// The union of the transcripts; the gene line without transcripts.
    pub fn span(&self) -> (u32, u32) {
        if self.txs.is_empty() {
            return self.line.unwrap_or((0, 0));
        }
        let s = self.txs.iter().map(|t| t.span().0).min().unwrap_or(0);
        let e = self.txs.iter().map(|t| t.span().1).max().unwrap_or(0);
        (s, e)
    }
}

/// One annotation as read from a GTF.
#[derive(Default)]
pub struct Source {
    pub chroms: Vec<String>,
    pub genes: Vec<Gene>,
}
