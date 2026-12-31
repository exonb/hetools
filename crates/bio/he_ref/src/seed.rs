//! The seed index of a sequence file (schema `seed`, `schema/seed.hs`): every valid 32-mer of the genome found through its
//! minimizer, the leftmost of its 17 16-mers with the least `mkey` (rarer first, the whole-genome count known from `HEAVY_MIN`
//! on, then a hash of the code). The minimizer depends on the bases of a 32-mer only, so a 32-mer of a query finds every equal
//! valid 32-mer of the genome through the bucket of its own minimizer: candidates are the stored positions minus the
//! minimizer offset, checked against the genome. Only the forward strand is stored; query a sequence and its reverse
//! complement.
//!
//! Positions are on the genome of the sequence file as one 2-bit array (`SeqFile::genome`, record `c` from base
//! `SeqFile::start(c)`); the bases between records (padding to a byte) count as N (`layout`). A 16-mer at p is valid when it
//! lies inside one record and holds no N.
//!
//! Lookup is two reads: the block base of the code (`base`), then its run of bits (`bits`), then the positions (`pos`). The
//! file is mapped: a query touches a few pages, a whole read set the hot part of it.
use crate::schema::seed as s;
use crate::seq::SeqFile;
use crate::{err, ident, ident_src, put};
use he_block::{map::Map, BlockHead, Region};
use he_hash::Fp;
use he_par::prelude::*;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

pub const EXT: &str = "hseed";
/// 16-mer codes: k of the minimizers; a seed is a 32-mer (17 16-mers)
pub const K: usize = 16;
pub const NCODE: usize = 1 << 32;
/// `heavy` holds the whole-genome count of every 16-mer occurring at least this often
pub const HEAVY_MIN: u32 = 1024;

/// Where the seed index of a sequence file lives: beside it, `seed.hseed` for `seq.hseq` (a genome folder), else `X.hseed`.
pub fn path_of(seq: &Path) -> PathBuf {
    if seq.file_name().is_some_and(|n| n == crate::SEQ) {
        seq.with_file_name(crate::SEED)
    } else {
        crate::beside(seq, EXT)
    }
}

fn source_fp(seq: &SeqFile) -> u64 {
    Fp::new("he_ref seed").u64(s::VERSION as u64).u64(seq.content()).0
}

// ---------------------------------------------------------------------------------------
// codes
// ---------------------------------------------------------------------------------------

#[inline]
pub fn enc(b: u8) -> Option<u8> {
    match b {
        b'A' | b'a' => Some(0),
        b'C' | b'c' => Some(1),
        b'G' | b'g' => Some(2),
        b'T' | b't' => Some(3),
        _ => None,
    }
}

/// Reverse complement of a 16-mer code.
#[inline]
pub fn rc16(code: u32) -> u32 {
    let mut x = !code;
    x = ((x >> 2) & 0x3333_3333) | ((x & 0x3333_3333) << 2);
    x = ((x >> 4) & 0x0F0F_0F0F) | ((x & 0x0F0F_0F0F) << 4);
    x.swap_bytes()
}

/// Code of the first 16 bases of `s` (ACGT only), first base in the high bits.
pub fn code16(s: &[u8]) -> Option<u32> {
    if s.len() < K {
        return None;
    }
    s[..K].iter().try_fold(0u32, |c, &b| Some((c << 2) | enc(b)? as u32))
}

pub fn decode16(code: u32) -> String {
    (0..K).map(|i| b"ACGT"[((code >> (2 * (K - 1 - i))) & 3) as usize] as char).collect()
}

/// Base `i` of a 2-bit array (LSB first).
#[inline]
pub fn base(packed: &[u8], i: usize) -> u32 {
    ((packed[i >> 2] >> ((i & 3) * 2)) & 3) as u32
}

/// murmur3 finalizer: a bijection of u32
#[inline]
fn mix32(mut h: u32) -> u32 {
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^ (h >> 16)
}

/// Order of 16-mers for minimizers: rarer first (count known from HEAVY_MIN on, 0 below), then a hash of the code. Distinct
/// codes never tie, so the leftmost minimum of a 32-mer depends on its bases only.
#[inline]
pub fn mkey(count: u32, code: u32) -> u64 {
    ((count as u64) << 32) | mix32(code) as u64
}

// ---------------------------------------------------------------------------------------
// buckets
// ---------------------------------------------------------------------------------------

/// position of the k-th (0-based) set bit of x; k < popcount(x)
#[inline]
fn select64(x: u64, mut k: u32) -> u32 {
    let mut sh = 0u32;
    loop {
        let c = ((x >> sh) & 0xff).count_ones();
        if k < c {
            break;
        }
        k -= c;
        sh += 8;
    }
    let mut b = (x >> sh) & 0xff;
    for _ in 0..k {
        b &= b - 1;
    }
    sh + b.trailing_zeros()
}

/// bit position of the k-th (0-based) zero at or after bit p
#[inline]
fn zero_after(bits: &[u64], p: usize, mut k: u32) -> usize {
    let mut w = p >> 6;
    let mut x = !bits[w] & (!0u64 << (p & 63));
    loop {
        let c = x.count_ones();
        if k < c {
            return (w << 6) + select64(x, k) as usize;
        }
        k -= c;
        w += 1;
        x = !bits[w];
    }
}

/// [start, end) in `pos` of the entries of code c
#[inline]
pub fn bucket(base: &[u32], bits: &[u64], c: usize) -> (usize, usize) {
    let (blk, i) = (c >> 6, (c & 63) as u32);
    let p = (blk << 6) + base[blk] as usize;
    let s = if i == 0 { p } else { zero_after(bits, p, i - 1) + 1 };
    let e = zero_after(bits, s, 0);
    (s - c, e - c)
}

// ---------------------------------------------------------------------------------------
// the genome as seeded
// ---------------------------------------------------------------------------------------

/// The genome of a sequence file as the seeds see it: one 2-bit array of `len` bases, the records `(start, len)` on it, and
/// the N runs (half-open, sorted; the padding between records included).
pub struct Layout {
    pub len: u64,
    pub records: Vec<(u64, u64)>,
    pub nruns: Vec<(u32, u32)>,
}

pub fn layout(seq: &SeqFile) -> Layout {
    let len = 4 * seq.genome().len() as u64;
    let mut records = Vec::with_capacity(seq.n_chrom());
    let mut nruns = Vec::new();
    for c in 0..seq.n_chrom() {
        let (a, n) = (seq.start(c), seq.len(c));
        records.push((a, n));
        nruns.extend(seq.packed(c).1.iter().map(|r| (a as u32 + r[0], a as u32 + r[1])));
        let next = if c + 1 < seq.n_chrom() { seq.start(c + 1) } else { len };
        if a + n < next {
            nruns.push(((a + n) as u32, next as u32));
        }
    }
    Layout { len, records, nruns }
}

/// valid[p] = 16-mer at p inside one record and free of N.
fn valid_bits(l: &Layout) -> Vec<u64> {
    let len = l.len;
    let words = (len as usize).div_ceil(64);
    let mut v = vec![u64::MAX; words];
    let clear = |v: &mut Vec<u64>, a: u64, b: u64| {
        let (mut i, b) = (a as usize, b.min(len) as usize);
        while i < b {
            if i % 64 == 0 && i + 64 <= b {
                v[i / 64] = 0;
                i += 64;
            } else {
                v[i / 64] &= !(1u64 << (i % 64));
                i += 1;
            }
        }
    };
    let km1 = (K - 1) as u64;
    for &(start, n) in &l.records {
        let end = start + n;
        clear(&mut v, end.saturating_sub(km1).max(start), end);
        if n < K as u64 {
            clear(&mut v, start, end);
        }
    }
    for &(s, e) in &l.nruns {
        clear(&mut v, (s as u64).saturating_sub(km1), e as u64);
    }
    for i in len as usize..words * 64 {
        v[i / 64] &= !(1u64 << (i % 64));
    }
    v
}

#[inline]
fn is_valid(v: &[u64], p: usize) -> bool {
    (v[p >> 6] >> (p & 63)) & 1 == 1
}

fn as_atomic(s: &mut [u32]) -> &[AtomicU32] {
    // SAFETY: AtomicU32 has the same size and alignment as u32; the &mut borrow is exclusive.
    unsafe { &*(s as *mut [u32] as *const [AtomicU32]) }
}

fn as_atomic64(s: &mut [u64]) -> &[AtomicU64] {
    // SAFETY: AtomicU64 has the same size and alignment as u64 on 64-bit hosts; the &mut borrow is exclusive.
    unsafe { &*(s as *mut [u64] as *const [AtomicU64]) }
}

fn ranges(len: usize) -> Vec<(usize, usize)> {
    let step = 1usize << 24;
    let last = len.saturating_sub(K - 1);
    (0..last).step_by(step).map(|a| (a, (a + step).min(last))).collect()
}

/// Calls f(p, code) for every valid 16-mer start p in [a, b).
#[inline]
fn for_kmers(packed: &[u8], valid: &[u64], a: usize, b: usize, mut f: impl FnMut(usize, u32)) {
    let mut code: u32 = (a..a + K - 1).fold(0, |c, i| (c << 2) | base(packed, i));
    for p in a..b {
        code = (code << 2) | base(packed, p + K - 1);
        if is_valid(valid, p) {
            f(p, code);
        }
    }
}

/// whole-genome counts of the 16-mers occurring >= HEAVY_MIN times, sorted by code
fn heavy_counts(packed: &[u8], valid: &[u64], len: usize) -> Vec<(u32, u32)> {
    // 1/16 of the code space per pass (1 GB counters)
    let mut heavy: Vec<(u32, u32)> = vec![];
    for pass in 0..16u32 {
        let mut cnt = vec![0u32; 1 << 28];
        {
            let a = as_atomic(&mut cnt);
            ranges(len).par().for_each(|&(s, e)| {
                for_kmers(packed, valid, s, e, |_, c| {
                    if c >> 28 == pass {
                        a[(c & ((1 << 28) - 1)) as usize].fetch_add(1, Relaxed);
                    }
                })
            });
        }
        heavy.extend(cnt.par().enumerate().filter(|x| *x.1 >= HEAVY_MIN).map(|(i, &n)| ((pass << 28) | i as u32, n)).collect::<Vec<_>>());
    }
    heavy
}

/// the minimizer entries (code << 32 | position) of every valid 32-mer, sorted and deduplicated
fn minimizers(packed: &[u8], valid: &[u64], len: usize, heavy: &[(u32, u32)]) -> Result<Vec<u64>, String> {
    let heavy: he_hash::AHashMap<u32, u32> = heavy.iter().copied().collect();
    let key = |c: u32| mkey(heavy.get(&c).copied().unwrap_or(0), c);
    let last = len.saturating_sub(K - 1);
    let parts: Vec<Vec<u64>> = ranges(len)
        .par()
        .map(|&(s, e)| {
            let mut v = Vec::with_capacity((e - s) / 8);
            let (mut keys, mut codes) = ([0u64; 32], [0u32; 32]);
            let mut code: u32 = (s..s + K - 1).fold(0, |c, i| (c << 2) | base(packed, i));
            let (mut run, mut m, mut prev) = (0usize, usize::MAX, usize::MAX);
            for q in s..(e + K).min(last) {
                code = (code << 2) | base(packed, q + K - 1);
                if !is_valid(valid, q) {
                    run = 0;
                    m = usize::MAX;
                    continue;
                }
                let k = key(code);
                keys[q & 31] = k;
                codes[q & 31] = code;
                run += 1;
                // the 32-mer at p = q - 16 is valid when its 17 16-mers are
                if run <= K {
                    continue;
                }
                let p = q - K;
                if m == usize::MAX || m < p {
                    m = p;
                    for i in p + 1..=q {
                        if keys[i & 31] < keys[m & 31] {
                            m = i;
                        }
                    }
                } else if k < keys[m & 31] {
                    m = q;
                }
                if m != prev {
                    v.push(((codes[m & 31] as u64) << 32) | m as u64);
                    prev = m;
                }
            }
            v
        })
        .collect();
    let mut ent: Vec<u64> = parts.concat();
    drop(parts);
    ent.par_sort_unstable();
    ent.dedup();
    // check: the minimizer of sampled valid 32-mers, found by brute force, is stored
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    let (mut checked, mut tries) = (0, 0u64);
    while checked < 200_000 && tries < 100_000_000 && last > 2 * K {
        tries += 1;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let p = (x % (last - K) as u64) as usize;
        if !(p..=p + K).all(|q| is_valid(valid, q)) {
            continue;
        }
        let code_at = |q: usize| (0..K).fold(0u32, |c, i| (c << 2) | base(packed, q + i));
        let m = (p..=p + K).fold(p, |m, q| if key(code_at(q)) < key(code_at(m)) { q } else { m });
        if ent.binary_search(&(((code_at(m) as u64) << 32) | m as u64)).is_err() {
            return Err(format!("seed index: 32-mer at {p} not covered"));
        }
        checked += 1;
    }
    eprintln!("[seed] minimizers: {} of {last} positions, {checked} 32-mers checked", ent.len());
    Ok(ent)
}

/// (pos, bits, base) of sorted entries (code << 32 | position)
fn buckets(ent: Vec<u64>) -> Result<(Vec<u32>, Vec<u64>, Vec<u32>), String> {
    let n = ent.len();
    if n >= u32::MAX as usize {
        return Err("too many minimizers for u32 offsets".into());
    }
    let mut bits = vec![0u64; (NCODE + n) / 64 + 2];
    {
        let a = as_atomic64(&mut bits);
        ent.par().enumerate().for_each(|(j, &x)| {
            let b = (x >> 32) as usize + j;
            a[b >> 6].fetch_or(1u64 << (b & 63), Relaxed);
        });
    }
    let mut base = vec![0u32; NCODE / 64 + 1];
    base.par_chunks_mut(1 << 16).enumerate().for_each(|(ci, ch)| {
        let b0 = ci << 16;
        let mut j = ent.partition_point(|&x| ((x >> 32) as usize) < b0 * 64);
        for (k, slot) in ch.iter_mut().enumerate() {
            let lim = (b0 + k) * 64;
            while j < n && ((ent[j] >> 32) as usize) < lim {
                j += 1;
            }
            *slot = j as u32;
        }
    });
    let pos: Vec<u32> = ent.par().map(|&x| x as u32).collect();
    // check: the buckets of a sample of codes hold exactly their entries
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    for _ in 0..1_000_000 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let c = (x as u32) as usize;
        let lo = ent.partition_point(|&e| ((e >> 32) as usize) < c);
        let hi = ent.partition_point(|&e| ((e >> 32) as usize) <= c);
        if bucket(&base, &bits, c) != (lo, hi) {
            return Err(format!("seed index: bucket of {} inconsistent", decode16(c as u32)));
        }
    }
    Ok((pos, bits, base))
}

/// Build the seed index of `seq` at `out`.
pub fn build(seq: &SeqFile, out: &Path) -> io::Result<()> {
    let t0 = std::time::Instant::now();
    let l = layout(seq);
    if l.len >= u32::MAX as u64 {
        return Err(err(format!("{}: {} bases, more than u32 positions", seq.path.display(), l.len)));
    }
    let (packed, len) = (seq.genome(), l.len as usize);
    let valid = valid_bits(&l);
    let heavy = heavy_counts(packed, &valid, len);
    eprintln!("[seed] 16-mers occurring >= {HEAVY_MIN} times: {}, {:.0} s", heavy.len(), t0.elapsed().as_secs_f64());
    let ent = minimizers(packed, &valid, len, &heavy).map_err(err)?;
    drop(valid);
    let (pos, bits, base) = buckets(ent).map_err(err)?;
    let size = s::Size {
        pos: s::PosSize { rows: pos.len() as u64 },
        bits: s::BitsSize { rows: bits.len() as u64 },
        base: s::BaseSize { rows: base.len() as u64 },
        heavy: s::HeavySize { rows: heavy.len() as u64 },
    };
    let h = s::plan(&size, ident(source_fp(seq), pos.len() as u64)).map_err(err)?;
    let mut region = Region::new(h.size as usize);
    h.write(region.bytes_mut()).map_err(err)?;
    {
        let w = s::write(&h, region.bytes_mut(), &size).map_err(err)?;
        w.pos.pos.copy_from_slice(&pos);
        w.bits.w.copy_from_slice(&bits);
        w.base.n.copy_from_slice(&base);
        for (i, &(c, n)) in heavy.iter().enumerate() {
            w.heavy.code[i] = c;
            w.heavy.count[i] = n;
        }
    }
    drop((pos, bits, base));
    put(out, region.bytes())?;
    eprintln!("[seed] {}: {:.0} s", out.display(), t0.elapsed().as_secs_f64());
    Ok(())
}

/// A mapped seed index.
pub struct SeedFile {
    // views into the mapping, checked once; declared first so they drop first
    b: s::Block<'static>,
    heavy: he_hash::AHashMap<u32, u32>,
    _map: Map,
    pub path: PathBuf,
}

impl SeedFile {
    pub fn open(path: &Path) -> io::Result<SeedFile> {
        Self::open_for(path).map(|x| x.0)
    }

    fn open_for(path: &Path) -> io::Result<(SeedFile, u64)> {
        let f = std::fs::File::open(path).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
        let map = Map::new(&f)?;
        let head = BlockHead::read(&map).map_err(|e| err(format!("{}: {e}", path.display())))?;
        let b = s::read(&head, &map).map_err(|e| err(format!("{}: {e}", path.display())))?;
        if b.base.rows != NCODE / 64 + 1 || b.bits.rows != (NCODE + b.pos.rows) / 64 + 2 {
            return Err(err(format!("{}: table sizes do not fit", path.display())));
        }
        // SAFETY: the views point into the mapping, which lives (at a fixed address) as long as the SeedFile
        let b: s::Block<'static> = unsafe { std::mem::transmute::<s::Block<'_>, s::Block<'static>>(b) };
        let heavy = b.heavy.code.iter().copied().zip(b.heavy.count.iter().copied()).collect();
        Ok((SeedFile { b, heavy, _map: map, path: path.to_path_buf() }, ident_src(&head.ident)))
    }

    /// The seed index of `seq` (at `path`, default `path_of`), built first when missing or made from another genome.
    pub fn of(seq: &SeqFile, path: Option<&Path>) -> io::Result<SeedFile> {
        let p = path.map_or_else(|| path_of(&seq.path), Path::to_path_buf);
        if let Ok((f, src)) = SeedFile::open_for(&p) {
            if src == source_fp(seq) {
                return Ok(f);
            }
        }
        build(seq, &p)?;
        SeedFile::open(&p)
    }

    /// Whether the file at `path` is the current seed index of `seq`.
    pub fn current(seq: &SeqFile, path: &Path) -> bool {
        SeedFile::open_for(path).is_ok_and(|(_, src)| src == source_fp(seq))
    }

    /// Sorted positions where the forward 16-mer `code` is the minimizer of a valid 32-mer.
    #[inline]
    pub fn hits(&self, code: u32) -> &[u32] {
        let (s, e) = bucket(self.b.base.n, self.b.bits.w, code as usize);
        &self.b.pos.pos[s..e]
    }
    /// Whole-genome count of the 16-mer `code`: exact from HEAVY_MIN on, 0 below it.
    #[inline]
    pub fn count(&self, code: u32) -> u32 {
        self.heavy.get(&code).copied().unwrap_or(0)
    }
    #[inline]
    pub fn key(&self, code: u32) -> u64 {
        mkey(self.count(code), code)
    }
    /// The raw tables (prefetch hints, other layouts of the same lookup).
    pub fn tables(&self) -> (&[u32], &[u64], &[u32]) {
        (self.b.base.n, self.b.bits.w, self.b.pos.pos)
    }
    pub fn heavy(&self) -> &he_hash::AHashMap<u32, u32> {
        &self.heavy
    }
}
