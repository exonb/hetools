# hetools

<p>
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/language-Rust-cb7352?style=flat-square&amp;logo=rust&amp;logoColor=white" alt="Language: Rust"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-227e77?style=flat-square" alt="License: MIT"></a>
  <a href="https://exonb.com/"><img src="docs/exonb-badge.svg" alt="Project: exonb"></a>
  <a href="https://claude.ai/"><img src="https://img.shields.io/badge/built_with-Claude-D97757?style=flat-square&amp;logo=claude&amp;logoColor=white" alt="Built with Claude"></a>
</p>

The base libraries of `hesjc` (no command line). Developed in collaboration with [Claude](https://claude.ai/).

| crate | what |
|---|---|
| `he_hash` | fast fixed hash maps and sets (no random seed: the same order on every build and platform, wasm included) |
| `he_csv` | CSV / TSV tables: RFC 4180 reading and writing |
| `he_yml` | the YAML of the family's files, typed by `#[derive(Yml)]` |
| `he_json` | JSON: a value tree, `json!`, records typed by `#[derive(Json)]` |
| `he_http` | a small HTTP/1.1 server for programs that show or query their own data: GET (byte ranges) and POST, no dependencies, no TLS or authentication |
| `he_math` | special functions and continuous distributions (the module paths of statrs) |
| `he_stats` | statistics without any genomic notion: distributions, optimisers, linear algebra, the formula / GLM / quasi-likelihood engine of the design models, position models |
| `he_nbglm` | differential expression of a count matrix with a negative-binomial GLM (the published DESeq2 method, implemented independently) |
| `he_tx` | splicing from transcript quantifications (salmon, long-read counts): use of the pieces of a gene's transcripts tested between groups, a reading for few samples, gene DEG; builds for wasm |
| `he_decon` | cell-type deconvolution of bulk gene counts with a single-cell reference: gene matching and clean-up; BayesPrism's model computed by EM fixed point (as InstaPrism) with the gene-wise reference update and the per-sample expression of every type, MuSiC (cross-subject weighted NNLS, cell proportions, a condition-aware mode), marker NNLS; a fit check per sample |
| `he_hvb` | HVB3 bundles (`.hvb`, FORMAT.md): typed columnar tables as raw little-endian 8-aligned blobs viewed in place from a memory map (own FFI), dict / csr / utf8 / q16 / nlog10p columns, bins, texts, sections and report blocks, binary manifest at the tail; streaming writer, raw section copy; std only |
| [`he_sra`](crates/he_sra) | reads of a local unaligned SRA run (`.sra`) without NCBI's library: KAR archive, VDB column index, blobs and page maps decoded in pure Rust, spots split into mates as `fasterq-dump --split-files` (format notes: FORMAT.md) |
| [`hesync`](crates/hesync) | a program and library: one-way, list-driven mirror of data files from a slow share to a local disk (YAML list of folders / files, a read-only plan first, atomic copies with size check, never deletes, never writes the source, CSV log) |
| [`cache_latency`](crates/cache_latency) | a program: the latency of the processor caches and the memory, and the clock the processor really runs at |

`cargo test --profile quick --workspace`.

## License

Copyright (c) 2026 exonb project, <dev@exonb.com>. [MIT](LICENSE).
