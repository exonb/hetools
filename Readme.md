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
| `he_crypt` | the few primitives of an encrypted connection: X25519, ECDSA P-256, ChaCha20-Poly1305 (AVX2 when there), AES-128-GCM (AES-NI, VAES when there), HKDF, random bytes of the operating system, comparison in constant time; no third-party code |
| `he_tls` | TLS 1.3 without third-party code: the handshake as a state machine without I/O (also for QUIC), a server for browsers and a small client that knows its server by the hash of the certificate (no chain validation), self-signed certificates, PEM; a blocking stream whose halves work in two threads |
| `he_csv` | CSV / TSV tables: RFC 4180 reading and writing |
| `he_yml` | the YAML of the family's files, typed by `#[derive(Yml)]` |
| `he_json` | JSON: a value tree, `json!`, records typed by `#[derive(Json)]` |
| `he_http` | a small HTTP/1.1 server for programs that show or query their own data: GET (byte ranges), POST, WebSocket, no dependencies, no TLS or authentication |
| `he_shm` | memory shared by two programs of one computer, opened with a ticket, gone with the last of them (Windows, Linux) |
| `he_zmtp` | standard ZeroMQ (ZMTP 3.1; NULL, PLAIN, CURVE) without third-party code: the protocol without I/O, and sockets of all the usual kinds on blocking threads |
| `he_smb` | an SMB 2.1 server for one user of this computer, without third-party code: whatever can list, read and write files becomes a drive that Windows (24H2 on), Linux and macOS mount with what they have; signed, NTLMv2, large reads side by side |
| `he_cloud` | a directory of Windows whose files are elsewhere and are fetched when they are opened, over the Cloud Files interface of the system (own FFI, no third-party code): listing, fetching, removing and renaming asked of the program, versions, pinned files and freed room; empty on other systems |
| `he_sstp` | a VPN server for the client that Windows has built in (SSTP): a program gets a network card without a driver; one client, IPv4, PAP within TLS 1.3, no third-party code |
| `he_h2` | HTTP/2 at both ends (RFC 9113, HPACK, priorities; at the server also WebSocket over a stream): one state machine without I/O with bounds against abuse, a small blocking server with a thread per request, and a client whose request and answer may stream at the same time; no third-party crate |
| `he_udp` | a UDP socket that sends many datagrams in one call of the system (USO on Windows, GSO on Linux) and receives them so (GRO on Linux), one by one elsewhere, without fragments; no third-party code |
| `he_quic` | QUIC version 1 (RFC 9000, 9001, 9002, 9221) without third-party code: a connection and an endpoint as state machines without I/O, server and client (migration, key update, Retry, datagrams, size probing; no 0-RTT), and a blocking driver of many connections on one UDP socket, which hands the system many datagrams at once where it can (Windows, Linux) |
| `he_h3` | HTTP/3 (RFC 9114, QPACK without a dynamic table, WebSocket over a stream, priorities) and WebTransport as browsers speak it (draft 02), over `he_quic`: a server with the handler interface of `he_h2`, and a client for programs that know their server by its certificate; no third-party crate |
| `he_math` | special functions and continuous distributions (the module paths of statrs) |
| `he_stats` | statistics without any genomic notion: distributions, optimisers, linear algebra, the formula / GLM / quasi-likelihood engine of the design models, position models |
| `he_nbglm` | differential expression of a count matrix with a negative-binomial GLM (the published DESeq2 method, implemented independently) |
| `he_tx` | splicing from transcript quantifications (salmon, long-read counts): use of the pieces of a gene's transcripts tested between groups, a reading for few samples, gene DEG; builds for wasm |
| `he_decon` | cell-type deconvolution of bulk gene counts with a single-cell reference: gene matching and clean-up; BayesPrism's model computed by EM fixed point (as InstaPrism) with the gene-wise reference update and the per-sample expression of every type, MuSiC (cross-subject weighted NNLS, cell proportions, a condition-aware mode), marker NNLS; a fit check per sample |
| `he_hvb` | HVB3 bundles (`.hvb`, FORMAT.md): typed columnar tables as raw little-endian 8-aligned blobs viewed in place from a memory map (own FFI), dict / csr / utf8 / q16 / nlog10p columns, bins, texts, sections and report blocks, binary manifest at the tail; streaming writer, raw section copy; std only |
| [`he_sra`](crates/he_sra) | reads of a local SRA run (`.sra`, aligned runs (cSRA) too) without NCBI's library: KAR archive, VDB column index, blobs and page maps decoded in pure Rust, spots split into mates as `fasterq-dump --split-files` (format notes: FORMAT.md) |
| [`hesync`](crates/hesync) | a program and library: one-way, list-driven mirror of data files from a slow share to a local disk (YAML list of folders / files, a read-only plan first, atomic copies with size check, never deletes, never writes the source, CSV log) |
| [`cache_latency`](crates/cache_latency) | a program: the latency of the processor caches and the memory, and the clock the processor really runs at |

`cargo test --profile quick --workspace`.

## License

Copyright (c) 2026 exonb project, <dev@exonb.com>. [MIT](LICENSE).
