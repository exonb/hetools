# hetools

<p>
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/language-Rust-cb7352?style=flat-square&amp;logo=rust&amp;logoColor=white" alt="Language: Rust"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-227e77?style=flat-square" alt="License: MIT"></a>
  <a href="https://exonb.com/"><img src="docs/exonb-badge.svg" alt="Project: exonb"></a>
  <a href="https://claude.ai/"><img src="https://img.shields.io/badge/built_with-Claude-D97757?style=flat-square&amp;logo=claude&amp;logoColor=white" alt="Built with Claude"></a>
</p>

The base libraries of `hesjc` (no command line). Developed in collaboration with [Claude](https://claude.ai/).

The crates lie in `crates/<group>/`; a group uses only the groups named with it.

### `base`

general: threads, maps, compression, text and binary files, settings. Depends on `base` only.

| crate | what |
|---|---|
| `he_par` | One fixed thread pool with lane-ordered task queues: data-parallel map / fold / join, serial executors for ordered stages, memory budgets (std only; no threads on wasm, everything runs inline) |
| `he_flow` | A run as a graph of steps on the he_par pool: each step runs once its inputs are made, in its lane and after its share of a budget is free; a product is let go with its last reader |
| `he_hash` | fast fixed hash maps and sets (no random seed: the same order on every build and platform, wasm included) |
| `he_block` | Column blocks: one memory region (heap, memory-mapped file or shared memory) holding named, typed, 64-byte aligned columns behind a 16384-byte header |
| `he_zip` | Compression for every project: gzip / zlib / raw deflate in memory, gzip files and streams (auto-detected on reading), BGZF; LZ4, Zstandard, xz / LZMA and bzip2, both ways; zip files; all without a third-party crate; the backend and the parallel work stay inside |
| `he_bin` | An append-only binary cache file of named sections (fingerprint, schema version, parts read in parallel), filled by explicit column codecs: fixed-width numeric columns and packed string columns, no generic serialisation, no compression |
| `he_hvb` | HVB3 bundles (`.hvb`, FORMAT.md): typed columnar tables as raw little-endian 8-aligned blobs viewed in place from a memory map (own FFI), dict / csr / utf8 / q16 / nlog10p columns, bins, texts, sections and report blocks, binary manifest at the tail; streaming writer, raw section copy; std only |
| `he_h5` | A small pure-Rust HDF5 reader and writer for the files of single-cell / spatial tools: the 10x feature-barcode matrix (.h5, read and write), AnnData counts (.h5ad, read), 1-D datasets of integers, floats and strings, contiguous or chunked with gzip / shuffle / fletcher32 |
| `he_csv` | CSV / TSV tables: RFC 4180 reading and writing |
| `he_rec` | One type, one row: table rows (CSV / TSV), cells and binary records by #[derive(Rec)], no serde; the cell formats (Num, Fix, Sci, Nums, List, Na, B01, PyBool, Ints) |
| `he_rec_derive` | #[derive(Rec)] for he_rec: named-field structs (table rows, binary records) and unit enums (cells by name); plain TokenStream parsing, no syn / quote |
| `he_diff` | Texts by lines: what changed between two (Myers), and a three-way merge that says when it can not be done (std only, wasm too) |
| `he_twin` | An append-only log of text records for data that must not be lost: kept twice, each line with its number and checksum, each copy mended from the other |
| `he_json` | JSON: a value tree, `json!`, records typed by `#[derive(Json)]` |
| `he_yml` | the YAML of the family's files, typed by `#[derive(Yml)]` |
| `he_template` | Key tables of a shared project file: every program lists its keys (default, doc, adv) once; the template is written from them and each program reads its own section, skipping the keys of the others |
| `he_cli` | Command lines without a framework: positional words, options with values, named switches, help from the doc comment |
| `he_out` | Ownership of the files of a shared result folder: every program keeps a ledger of what it wrote (per step, with the fingerprint of the step's inputs) and clears only that |
| `he_qc` | Quality checks of a run: findings (stage, scope, value, limit, level, note), the thresholds that judge them, a process-wide collector any stage reports to, and the pure checks (design confounding, sample measures that follow the tested factor) |

### `algo`

algorithms: statistics, models, GPU kernels, pairwise alignment, cryptography. Depends on `base`.

| crate | what |
|---|---|
| `he_math` | special functions and continuous distributions (the module paths of statrs) |
| `he_stats` | statistics without any genomic notion: distributions, optimisers, linear algebra, the formula / GLM / quasi-likelihood engine of the design models, position models |
| `he_nbglm` | differential expression of a count matrix with a negative-binomial GLM (the published DESeq2 method, implemented independently) |
| `he_fdr` | FDR reference curves by label permutation: balanced splits, the curves of a method's tested units (nominal cut-off -> estimated false discovery proportion), their tables, and a scheduler that runs a program's test handler over the permutations with a cache of the tested units |
| `he_align` | Pairwise nucleotide alignment: Gotoh affine gaps (local, banded global), Karlin-Altschul statistics, dust, CIGAR (pure: wasm too) |
| `he_gpu` | Kernels written once (#[he_gpu::kernel], a Rust subset) run on a GPU through Vulkan compute loaded at run time (no crate, no SDK, no shader compiler) or on the he_par pool; batched Smith-Waterman |
| `he_gpu_macro` | #[he_gpu::kernel]: a Rust-subset function compiled to SPIR-V (GPU) and to a plain Rust function (CPU) from one parse; plain TokenStream parsing, no syn / quote |
| `he_crypt` | the few primitives of an encrypted connection: X25519, ECDSA P-256 (P-384 to verify), ChaCha20-Poly1305 (AVX2 when there), AES-128-GCM (AES-NI, VAES when there), HKDF, random bytes of the operating system, comparison in constant time; no third-party code |

### `bio`

genomics: references, sequencing runs, expression and splicing. Depends on `base`, `algo`.

| crate | what |
|---|---|
| `he_seq` | Nucleotide sequence: FASTA records over the bytes of a whole file (found in parallel), 2-bit packing in either bit order with N and soft-mask runs |
| `he_ref` | Reference genome files as he_block files built next to their sources on first use and memory-mapped: the sequence of a FASTA (2-bit, N and soft-mask runs) and the annotation of a GTF (Ensembl, with NCBI RefSeq merged in) |
| `he_geom` | Loci of the family: Region (chromosome, strand, span), Shape (the competing paths of a locus), keys and interval sets |
| [`he_sra`](crates/bio/he_sra) | reads of a local SRA run (`.sra`, aligned runs (cSRA) too) without NCBI's library: KAR archive, VDB column index, blobs and page maps decoded in pure Rust, spots split into mates as `fasterq-dump --split-files` (format notes: FORMAT.md) |
| `he_motif` | RNA binding motifs: MEME position weight matrices, sequence scanning by relative score, per-region enrichment against a pooled background (Poisson) |
| `he_deg` | Differential expression of a gene count matrix: the sample plan of a design, the pre-filter, the 3' bias fix, the NB GLM Wald test per contrast and the tests of a multi-group design model (he_nbglm), and their tables |
| `he_decon` | cell-type deconvolution of bulk gene counts with a single-cell reference: gene matching and clean-up; BayesPrism's model computed by EM fixed point (as InstaPrism) with the gene-wise reference update and the per-sample expression of every type, MuSiC (cross-subject weighted NNLS, cell proportions, a condition-aware mode), marker NNLS; a fit check per sample |
| `he_tx` | splicing from transcript quantifications (salmon, long-read counts): use of the pieces of a gene's transcripts tested between groups, a reading for few samples, gene DEG; builds for wasm |

### `net`

network and system services. Depends on `base`, `algo`.

| crate | what |
|---|---|
| `he_tls` | TLS 1.3 without third-party code: the handshake as a state machine without I/O (also for QUIC), a server for browsers and a small client that knows its server by the hash of the certificate, or by the authorities above it (ECDSA), self-signed certificates, PEM; a blocking stream whose halves work in two threads |
| `he_http` | a small HTTP/1.1 server for programs that show or query their own data: GET (byte ranges), POST, WebSocket, no dependencies, no TLS or authentication |
| `he_h2` | HTTP/2 at both ends (RFC 9113, HPACK, priorities; at the server also WebSocket over a stream): one state machine without I/O with bounds against abuse, a small blocking server with a thread per request, and a client whose request and answer may stream at the same time; no third-party crate |
| `he_udp` | a UDP socket that sends many datagrams in one call of the system (USO on Windows, GSO on Linux) and receives them so (GRO on Linux), one by one elsewhere, without fragments; no third-party code |
| `he_quic` | QUIC version 1 (RFC 9000, 9001, 9002, 9221) without third-party code: a connection and an endpoint as state machines without I/O, server and client (migration, key update, Retry, datagrams, size probing; no 0-RTT), and a blocking driver of many connections on one UDP socket, which hands the system many datagrams at once where it can (Windows, Linux) |
| `he_h3` | HTTP/3 (RFC 9114, QPACK without a dynamic table, WebSocket over a stream, priorities) and WebTransport as browsers speak it (draft 02), over `he_quic`: a server with the handler interface of `he_h2`, and a client for programs that know their server by its certificate; no third-party crate |
| `he_zmtp` | standard ZeroMQ (ZMTP 3.1; NULL, PLAIN, CURVE) without third-party code: the protocol without I/O, and sockets of all the usual kinds on blocking threads |
| `he_pg` | A synchronous PostgreSQL client over plain TCP: text parameters and results, cleartext / MD5 / SCRAM-SHA-256 logins, transactions, COPY |
| `he_smb` | an SMB 2.1 server for one user of this computer, without third-party code: whatever can list, read and write files becomes a drive that Windows (24H2 on), Linux and macOS mount with what they have; signed, NTLMv2, large reads side by side |
| `he_sstp` | a VPN server for the client that Windows has built in (SSTP): a program gets a network card without a driver; one client, IPv4, PAP within TLS 1.3, no third-party code |
| `he_cloud` | a directory of Windows whose files are elsewhere and are fetched when they are opened, over the Cloud Files interface of the system (own FFI, no third-party code): listing, fetching, removing and renaming asked of the program, versions, pinned files and freed room; empty on other systems |
| `he_shm` | memory shared by two programs of one computer, opened with a ticket, gone with the last of them (Windows, Linux) |

### `tools`

programs.

| crate | what |
|---|---|
| [`hesync`](crates/tools/hesync) | a program and library: one-way, list-driven mirror of data files from a slow share to a local disk (YAML list of folders / files, a read-only plan first, atomic copies with size check, never deletes, never writes the source, CSV log) |
| [`cache_latency`](crates/tools/cache_latency) | a program: the latency of the processor caches and the memory, and the clock the processor really runs at |

`cargo test --profile quick --workspace`.

## License

Copyright (c) 2026 exonb project, <dev@exonb.com>. [MIT](LICENSE).
