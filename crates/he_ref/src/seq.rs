//! The sequence file: one row per FASTA record (schema `seq`, `schema/seq.hs`).
use crate::schema::seq as s;
use crate::{beside, err, ident, ident_src, put};
use he_block::{map::Map, BlockHead, Region};
use he_hash::{Fp, Md5};
use he_seq::twobit::{self, Order};
use std::io;
use std::path::{Path, PathBuf};

pub const EXT: &str = "hseq";

/// Where the sequence file of `fa` lives: beside it, `X.hseq`.
pub fn path_of(fa: &Path) -> PathBuf {
    beside(fa, EXT)
}
const ORDER: Order = Order::Lsb;

/// A mapped sequence file.
pub struct SeqFile {
    // views into `map`, checked once when opened; declared before `map`, so they are dropped first
    b: s::Block<'static>,
    names: std::collections::HashMap<String, usize>,
    head: BlockHead,
    _map: Map,
    pub path: PathBuf,
}

/// The fingerprint a sequence file keeps of its FASTA.
/// A sequence name without `chr`, M as MT (to match UCSC and Ensembl names).
fn bare(n: &str) -> String {
    let n = n.strip_prefix("chr").unwrap_or(n);
    if n == "M" { "MT".into() } else { n.to_string() }
}

pub fn source_fp(fa: &Path) -> u64 {
    Fp::new("he_ref seq").u64(s::VERSION as u64).file_portable(fa).0
}

struct Rec {
    name: String,
    len: u64,
    md5: [u8; 16],
    bits: Vec<u8>,
    nrun: Vec<u32>,
    soft: Vec<u32>,
}

fn flat(v: Vec<twobit::Run>) -> Vec<u32> {
    v.as_flattened().to_vec()
}

/// Build the sequence file of `fa` (plain or gzip) at `out`.
pub fn build(fa: &Path, out: &Path) -> io::Result<()> {
    let b = he_zip::whole(fa)?;
    let recs = he_seq::fasta::records(&b);
    let mut ix: Vec<usize> = (0..recs.len()).collect();
    ix.sort_by_key(|&i| std::cmp::Reverse(recs[i].body.len()));
    let mut done: Vec<(usize, Rec)> = he_par::map_owned(ix, |i| {
        let r = recs[i];
        let seq = r.seq();
        if seq.len() >= u32::MAX as usize {
            return (i, Err(format!("{}: {} bases, more than u32 positions", r.name(), seq.len())));
        }
        let mut h = Md5::new();
        let mut buf = vec![0u8; 1 << 16];
        for c in seq.chunks(buf.len()) {
            let u = &mut buf[..c.len()];
            u.copy_from_slice(c);
            u.make_ascii_uppercase();
            h.update(u);
        }
        let (bits, n, m) = twobit::encode(&seq, ORDER);
        (i, Ok(Rec { name: r.name().to_string(), len: seq.len() as u64, md5: h.digest(), bits, nrun: flat(n), soft: flat(m) }))
    })
    .into_iter()
    .map(|(i, r)| r.map(|r| (i, r)))
    .collect::<Result<_, String>>()
    .map_err(err)?;
    done.sort_by_key(|x| x.0);
    let recs: Vec<Rec> = done.into_iter().map(|x| x.1).collect();
    if let Some(d) = recs.iter().map(|r| &r.name).enumerate().find(|(i, n)| recs[..*i].iter().any(|r| &r.name == *n)) {
        return Err(err(format!("{}: record name {:?} twice", fa.display(), d.1)));
    }

    let sum = |f: fn(&Rec) -> usize| recs.iter().map(f).sum::<usize>() as u64;
    let size = s::Size {
        chrom: s::ChromSize {
            rows: recs.len() as u64,
            name: sum(|r| r.name.len()),
            md5: 16 * recs.len() as u64,
            bits: sum(|r| r.bits.len()),
            nrun: sum(|r| r.nrun.len()),
            soft: sum(|r| r.soft.len()),
        },
    };
    let content = recs.iter().fold(Fp::new("seq content"), |f, r| f.str(&r.name).u64(r.len).bytes(&r.md5)).0;
    let h = s::plan(&size, ident(source_fp(fa), content)).map_err(err)?;
    let mut region = Region::new(h.size as usize);
    h.write(region.bytes_mut()).map_err(err)?;
    {
        let mut w = s::write(&h, region.bytes_mut(), &size).map_err(err)?;
        let c = &mut w.chrom;
        for (i, r) in recs.iter().enumerate() {
            c.name.push_str(&r.name).map_err(err)?;
            c.len[i] = r.len;
            c.md5.push(&r.md5).map_err(err)?;
            c.bits.push(&r.bits).map_err(err)?;
            c.nrun.push(&r.nrun).map_err(err)?;
            c.soft.push(&r.soft).map_err(err)?;
        }
    }
    put(out, region.bytes())
}

impl SeqFile {
    /// Map a sequence file.
    pub fn open(path: &Path) -> io::Result<SeqFile> {
        let f = std::fs::File::open(path).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
        let map = Map::new(&f)?;
        let head = BlockHead::read(&map).map_err(|e| err(format!("{}: {e}", path.display())))?;
        let b = s::read(&head, &map).map_err(|e| err(format!("{}: {e}", path.display())))?;
        // SAFETY: the views point into the mapping, which lives (at a fixed address) as long as the SeqFile
        let b: s::Block<'static> = unsafe { std::mem::transmute::<s::Block<'_>, s::Block<'static>>(b) };
        let mut names = std::collections::HashMap::new();
        for i in 0..b.chrom.rows {
            names.insert(b.chrom.name.str(i).to_string(), i);
        }
        for i in 0..b.chrom.rows {
            names.entry(bare(b.chrom.name.str(i))).or_insert(i);
        }
        Ok(SeqFile { b, names, head, _map: map, path: path.to_path_buf() })
    }

    /// The sequence file of `fa` (at `path`, default beside it: `X.hseq`), built first when missing or made from another state
    /// of `fa`.
    pub fn of(fa: &Path, path: Option<&Path>) -> io::Result<SeqFile> {
        let p = path.map_or_else(|| path_of(fa), Path::to_path_buf);
        if let Ok(f) = SeqFile::open(&p) {
            if ident_src(&f.head.ident) == source_fp(fa) {
                return Ok(f);
            }
        }
        build(fa, &p)?;
        SeqFile::open(&p)
    }

    /// The sequence file beside `fa` (`X.hseq`) when it is there and was made from this state of `fa`; none is built.
    pub fn found(fa: &Path) -> Option<SeqFile> {
        let f = SeqFile::open(&path_of(fa)).ok()?;
        (ident_src(&f.head.ident) == source_fp(fa)).then_some(f)
    }

    fn b(&self) -> &s::Block<'_> {
        &self.b
    }

    pub fn n_chrom(&self) -> usize {
        self.b.chrom.rows
    }
    pub fn name(&self, c: usize) -> &str {
        self.b.chrom.name.str(c)
    }
    /// Record of a name (`chr` prefix and M / MT tolerated).
    pub fn chrom(&self, name: &str) -> Option<usize> {
        self.names.get(name).or_else(|| self.names.get(&bare(name))).copied()
    }
    pub fn len(&self, c: usize) -> u64 {
        self.b().chrom.len[c]
    }
    pub fn md5(&self, c: usize) -> [u8; 16] {
        self.b().chrom.md5.get(c).try_into().unwrap()
    }
    /// The content fingerprint (names, lengths and MD5s of every record).
    pub fn content(&self) -> u64 {
        u64::from_le_bytes(self.head.ident[8..16].try_into().unwrap())
    }
    /// The packed bases of record `c` (LSB first) and its N / soft-mask runs.
    pub fn packed(&self, c: usize) -> (&[u8], &[twobit::Run], &[twobit::Run]) {
        let b = self.b();
        (b.chrom.bits.get(c), b.chrom.nrun.get(c).as_chunks::<2>().0, b.chrom.soft.get(c).as_chunks::<2>().0)
    }
    /// Bases `start..end` of record `c` as text: upper case, lower case where soft-masked, 'N' in N runs.
    pub fn fetch(&self, c: usize, start: u64, end: u64) -> Vec<u8> {
        let (bits, n, m) = self.packed(c);
        let end = end.min(self.len(c)).max(start);
        twobit::decode(bits, ORDER, start as usize, end as usize, n, m)
    }
    /// The genome as one 2-bit array (LSB first): every record's packed bases back to back, each from a byte boundary.
    pub fn genome(&self) -> &[u8] {
        self.b().chrom.bits.items()
    }
    /// Where record `c` starts on `genome`, in bases (4 times its byte offset).
    pub fn start(&self, c: usize) -> u64 {
        4 * self.b().chrom.bits.offsets()[c]
    }
    /// The 2-bit code of base `i` of record `c` (N is 0, as stored).
    pub fn code(&self, c: usize, i: u64) -> u8 {
        twobit::at(self.packed(c).0, i as usize, ORDER)
    }
}
