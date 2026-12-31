//! Nucleotide sequence building blocks.
//!
//! - [`fasta`]: the records of a FASTA file held whole (`he_zip::whole`), found in parallel, borrowed; a record's sequence with
//!   its line breaks removed.
//! - [`twobit`]: 2-bit packing (A0 C1 G2 T3, four bases a byte) in either bit order, with the N runs (stored as A) and the
//!   soft-mask (lower-case) runs kept as sorted half-open `(start, end)` pairs.
pub mod fasta;
pub mod twobit;
