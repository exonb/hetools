//! Reference genome files, each one he_block (`he_block::schema` schemas in `schema/`): mapped as they are, no parsing on open.
//!
//! - [`seq`]: the sequence of a FASTA (`X.fa[.gz]` -> `X.hseq`): 2-bit per chromosome, N and soft-mask runs, MD5 per chromosome.
//! - [`anno`]: the annotation of a GTF (`X.gtf[.gz]` -> `X.hanno`), optionally with a second one (NCBI RefSeq) merged in:
//!   genes, transcripts, each gene's distinct exons and introns, CDS, the junction / splice-site / name tables.
//! - [`seed`]: the seed index of a sequence file (`X.hseq` -> `X.hseed`): every valid 32-mer of the genome found through its
//!   16-mer minimizer (sequence search and read alignment).
//!
//! A file is built next to its source the first time it is opened ([`seq::SeqFile::of`]); its header keeps the fingerprint of
//! the source (name, size, modification time), so a changed source is rebuilt and an unchanged one is only mapped.
/// The generated block views (`schema/*.hs`).
#[allow(clippy::all)]
pub mod schema {
    include!(concat!(env!("OUT_DIR"), "/seq.rs"));
    include!(concat!(env!("OUT_DIR"), "/anno.rs"));
    include!(concat!(env!("OUT_DIR"), "/seed.rs"));
}

pub mod anno;
pub mod pcr;
pub mod search;
pub mod seed;
pub mod seq;

/// The file names of one assembly folder (`<spec>/`), as a server reads them.
pub const SEQ: &str = "seq.hseq";
pub const ANNO: &str = "anno.hanno";
pub const SEED: &str = "seed.hseed";

use std::path::{Path, PathBuf};

/// `X.fa` / `X.fa.gz` -> `X.<ext>` beside it.
pub(crate) fn beside(src: &Path, ext: &str) -> PathBuf {
    let name = src.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let stem = name.strip_suffix(".gz").unwrap_or(&name);
    let stem = Path::new(stem).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    src.with_file_name(format!("{stem}.{ext}"))
}

/// The header ident: source fingerprint, then content fingerprint (little-endian u64s).
pub(crate) fn ident(src: u64, content: u64) -> [u8; 32] {
    let mut b = [0u8; 32];
    b[..8].copy_from_slice(&src.to_le_bytes());
    b[8..16].copy_from_slice(&content.to_le_bytes());
    b
}

pub(crate) fn ident_src(id: &[u8; 32]) -> u64 {
    u64::from_le_bytes(id[..8].try_into().unwrap())
}

/// Write a block region to `path` through a temporary file in the same folder (readers never see half a file).
pub(crate) fn put(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("{}.part", path.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

pub(crate) fn err(e: impl std::fmt::Display) -> std::io::Error {
    std::io::Error::other(e.to_string())
}
