//! [SPEC_GEOM] One coordinate system for every object of the family. Two base types, every algorithm's object is one of them plus its
//! own annotation:
//! - [`Region`]: a locus, chromosome + strand + span `[s, e)` (12 bytes, Copy): a gene, a seg, a coseg (a set of adjacent segs), a
//!   bin of the flattened annotation, the span of a cluster / LSV / reef;
//! - [`Shape`]: the competing paths of one locus, each a set of coordinate pieces (junctions, retained stretches, covered bodies): two
//!   paths = a binary choice (the sjc, the unit the arbiter tests; an event is a shape with a type label), n paths = a junction module
//!   (LeafCutter cluster, MAJIQ LSV, reefbond bond). Its region is the span of its pieces.
//! Keys, overlap, splitting into binary choices, projection onto the seg layer and grouping by overlap are done here, from the
//! coordinates alone; the type of an event (SE / A3SS / ...) is a label read from the shape, never part of the identity.
//!
//! Coordinates are 0-based half-open: an exon piece `[s, e)`, a junction `[js, je)` (js = end of the upstream exon, je = start of the
//! downstream exon), a retained intron `[js, je)`.
use std::collections::HashMap;
use std::fmt;
use std::sync::{OnceLock, RwLock};

pub mod graph;
pub use graph::{Cut, Edge, Graph, Node};

/// a half-open interval in the i64 form the rest of the code uses
pub type Iv = (i64, i64);
/// a stored position (every chromosome is shorter than 4 Gb)
pub type Pos = u32;

// ---------------------------------------------------------------------------------------
// chromosome and strand
// ---------------------------------------------------------------------------------------

/// A chromosome: an index into the process-wide name table (2 bytes instead of a String). `Chr::of("chr1")` interns the name;
/// the same name gives the same id everywhere in the run. Stored (`Bin`) and debug-printed as its name (the id depends on the order of
/// interning, so a digest of a `Debug` text stays the same across runs).
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Chr(pub u16);

struct ChromTable {
    names: Vec<&'static str>,
    ids: HashMap<&'static str, u16>,
}

fn table() -> &'static RwLock<ChromTable> {
    static T: OnceLock<RwLock<ChromTable>> = OnceLock::new();
    T.get_or_init(|| RwLock::new(ChromTable { names: vec![""], ids: HashMap::from([("", 0)]) }))
}

impl Chr {
    /// the id of a chromosome name (interned on first use); `Chr(0)` is the empty name
    pub fn of(name: &str) -> Chr {
        if let Some(&i) = table().read().unwrap().ids.get(name) {
            return Chr(i);
        }
        let mut t = table().write().unwrap();
        if let Some(&i) = t.ids.get(name) {
            return Chr(i);
        }
        let n: &'static str = Box::leak(name.to_string().into_boxed_str());
        let i = u16::try_from(t.names.len()).expect("more than 65535 chromosome names");
        t.names.push(n);
        t.ids.insert(n, i);
        Chr(i)
    }
    pub fn name(self) -> &'static str {
        table().read().unwrap().names.get(self.0 as usize).copied().unwrap_or("")
    }
}

/// chromosomes order by name, so sorted output does not depend on the order in which names were interned
impl Ord for Chr {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        if self.0 == o.0 { std::cmp::Ordering::Equal } else { self.name().cmp(o.name()) }
    }
}
impl PartialOrd for Chr {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl std::ops::Deref for Chr {
    type Target = str;
    fn deref(&self) -> &str {
        self.name()
    }
}
impl From<&str> for Chr {
    fn from(s: &str) -> Chr {
        Chr::of(s)
    }
}
impl From<&String> for Chr {
    fn from(s: &String) -> Chr {
        Chr::of(s)
    }
}
impl PartialEq<str> for Chr {
    fn eq(&self, o: &str) -> bool {
        self.name() == o
    }
}
impl PartialEq<&str> for Chr {
    fn eq(&self, o: &&str) -> bool {
        self.name() == *o
    }
}
impl PartialEq<String> for Chr {
    fn eq(&self, o: &String) -> bool {
        self.name() == o.as_str()
    }
}
impl PartialEq<Chr> for String {
    fn eq(&self, o: &Chr) -> bool {
        self.as_str() == o.name()
    }
}
impl PartialEq<Chr> for str {
    fn eq(&self, o: &Chr) -> bool {
        self == o.name()
    }
}
impl PartialEq<Chr> for &str {
    fn eq(&self, o: &Chr) -> bool {
        *self == o.name()
    }
}
impl fmt::Debug for Chr {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Chr({:?})", self.name())
    }
}
impl fmt::Display for Chr {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(self.name())
    }
}
/// by its name (the codes are this process's)
impl he_rec::Bin for Chr {
    fn put_bin(&self, out: &mut Vec<u8>) {
        he_rec::Bin::put_bin(self.name(), out)
    }
}
impl he_rec::FromBin for Chr {
    fn get_bin(b: &mut he_rec::BinIn<'_>) -> he_rec::Result<Self> {
        <&'static str as he_rec::FromBin>::get_bin(b).map(Chr::of)
    }
}
impl he_rec::Cell for Chr {
    fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(self.name().as_bytes())
    }
    fn put_col(&self, c: &mut he_rec::ColData) {
        c.str(self.name())
    }
    fn fmt() -> he_rec::Fmt {
        he_rec::Fmt::Str
    }
    fn fmt_of(&self) -> he_rec::Fmt {
        he_rec::Fmt::Str
    }
}
impl he_rec::FromCell for Chr {
    fn get(s: &[u8]) -> he_rec::Result<Self> {
        <&'static str as he_rec::FromCell>::get(s).map(Chr::of)
    }
}
he_rec::cell_cols!(Chr);
he_rec::elem_cells!(Chr);

/// Strand: three states, an unstranded library has no strand.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, he_rec::Bin)]
pub enum Strand {
    Plus,
    Minus,
    #[default]
    Unknown,
}

impl Strand {
    /// from the byte the tables and the annotation use (`+`, `-`, anything else = unknown)
    pub fn of(b: u8) -> Strand {
        match b {
            b'+' => Strand::Plus,
            b'-' => Strand::Minus,
            _ => Strand::Unknown,
        }
    }
    pub fn byte(self) -> u8 {
        match self {
            Strand::Plus => b'+',
            Strand::Minus => b'-',
            Strand::Unknown => b'.',
        }
    }
    pub fn char(self) -> char {
        self.byte() as char
    }
}

// ---------------------------------------------------------------------------------------
// region: the base locus
// ---------------------------------------------------------------------------------------

/// A locus: chromosome, strand and the span `[s, e)` (0-based half-open). The base of every object of the family; an algorithm's
/// object is a region (or a [`Shape`]) plus its own annotation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, he_rec::Bin)]
pub struct Region {
    pub chr: Chr,
    pub strand: Strand,
    pub s: Pos,
    pub e: Pos,
}

impl Region {
    pub fn new(chr: Chr, strand: Strand, iv: Iv) -> Region {
        Region { chr, strand, s: iv.0.max(0) as Pos, e: iv.1.max(0) as Pos }
    }
    /// the span of a set of intervals (empty: `[0, 0)`)
    pub fn over(chr: Chr, strand: Strand, ivs: &[Iv]) -> Region {
        let s = ivs.iter().map(|x| x.0).min().unwrap_or(0);
        let e = ivs.iter().map(|x| x.1).max().unwrap_or(0);
        Region::new(chr, strand, (s, e))
    }
    /// from the chromosome name and the strand byte of the tables
    pub fn of(chrom: &str, strand: u8, iv: Iv) -> Region {
        Region::new(Chr::of(chrom), Strand::of(strand), iv)
    }
    pub fn iv(&self) -> Iv {
        (self.s as i64, self.e as i64)
    }
    pub fn len(&self) -> u32 {
        self.e.saturating_sub(self.s)
    }
    pub fn is_empty(&self) -> bool {
        self.e <= self.s
    }
    /// same chromosome and strand, overlapping spans
    pub fn overlaps(&self, o: &Region) -> bool {
        self.chr == o.chr && self.strand == o.strand && self.s < o.e && o.s < self.e
    }
    /// same chromosome and strand, `o` inside
    pub fn contains(&self, o: &Region) -> bool {
        self.chr == o.chr && self.strand == o.strand && self.s <= o.s && o.e <= self.e
    }
    /// the smallest region holding both (same chromosome and strand)
    pub fn hull(&self, o: &Region) -> Region {
        Region { s: self.s.min(o.s), e: self.e.max(o.e), ..*self }
    }
    /// the same span on another strand
    pub fn on(&self, strand: Strand) -> Region {
        Region { strand, ..*self }
    }
    /// `chr:strand:s-e`: the region key of one stretch
    pub fn key(&self) -> String {
        region_key(self.chr.name(), self.strand.byte(), &[self.iv()])
    }
}

/// Anything with a locus.
pub trait Located {
    fn region(&self) -> Region;
}

impl Located for Region {
    fn region(&self) -> Region {
        *self
    }
}

// ---------------------------------------------------------------------------------------
// pieces and paths
// ---------------------------------------------------------------------------------------

/// What a read does over a piece: covers it (exon body), jumps it (a junction), or runs through it unspliced (a retained intron).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, he_rec::Bin)]
pub enum Role {
    /// a retained intron (sorted first, as in the sjc key: `R js-je`)
    Retain,
    /// a junction
    Jump,
    /// a covered stretch (exon piece, seg)
    Body,
}

/// One coordinate piece of a path (12 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, he_rec::Bin)]
pub struct Piece {
    pub role: Role,
    pub s: Pos,
    pub e: Pos,
}

impl Piece {
    pub fn new(role: Role, iv: Iv) -> Piece {
        Piece { role, s: iv.0 as Pos, e: iv.1 as Pos }
    }
    pub fn jump(iv: Iv) -> Piece {
        Piece::new(Role::Jump, iv)
    }
    pub fn retain(iv: Iv) -> Piece {
        Piece::new(Role::Retain, iv)
    }
    pub fn body(iv: Iv) -> Piece {
        Piece::new(Role::Body, iv)
    }
    pub fn iv(&self) -> Iv {
        (self.s as i64, self.e as i64)
    }
    fn text(&self) -> String {
        match self.role {
            Role::Retain => format!("R{}-{}", self.s, self.e),
            Role::Jump => format!("{}-{}", self.s, self.e),
            Role::Body => format!("B{}-{}", self.s, self.e),
        }
    }
}

/// One path: the pieces one form of the choice is made of (sorted, no duplicates).
pub type Path = Vec<Piece>;

fn norm(mut p: Path) -> Path {
    p.sort_unstable();
    p.dedup();
    p
}

// ---------------------------------------------------------------------------------------
// units
// ---------------------------------------------------------------------------------------

/// The competing paths of one locus: chromosome, strand and its paths (sorted pieces each).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, he_rec::Bin)]
pub struct Shape {
    pub chr: Chr,
    pub strand: Strand,
    pub paths: Vec<Path>,
}

impl Shape {
    pub fn new(chr: Chr, strand: Strand, paths: Vec<Path>) -> Shape {
        Shape { chr, strand, paths: paths.into_iter().map(norm).collect() }
    }
    /// two junction paths (+ an optional retained stretch on the first): the bin level
    pub fn bin(chrom: &str, strand: u8, a: &[Iv], ir: Option<Iv>, b: &[Iv]) -> Shape {
        let pa = a.iter().map(|&j| Piece::jump(j)).chain(ir.map(Piece::retain)).collect();
        let pb = b.iter().map(|&j| Piece::jump(j)).collect();
        Shape::new(Chr::of(chrom), Strand::of(strand), vec![pa, pb])
    }
    /// a stretch (coseg, region key): one path of Body pieces
    pub fn stretch(chrom: &str, strand: u8, segs: &[Iv]) -> Shape {
        Shape::new(Chr::of(chrom), Strand::of(strand), vec![segs.iter().map(|&s| Piece::body(s)).collect()])
    }
    /// a junction module (graph level): its junctions and retained introns, one path per junction / retained intron (each is one way
    /// through the module); `binaries` reads the competing pairs from it
    pub fn module(chrom: &str, strand: u8, juncs: &[Iv], retained: &[Iv]) -> Shape {
        let paths = juncs.iter().map(|&j| vec![Piece::jump(j)]).chain(retained.iter().map(|&r| vec![Piece::retain(r)])).collect();
        Shape::new(Chr::of(chrom), Strand::of(strand), paths)
    }
    pub fn pieces(&self) -> impl Iterator<Item = &Piece> {
        self.paths.iter().flatten()
    }
    fn of_role(&self, r: Role) -> Vec<Iv> {
        let mut v: Vec<Iv> = self.pieces().filter(|p| p.role == r).map(Piece::iv).collect();
        v.sort_unstable();
        v.dedup();
        v
    }
    /// every junction of the unit, sorted
    pub fn jumps(&self) -> Vec<Iv> {
        self.of_role(Role::Jump)
    }
    pub fn retained(&self) -> Vec<Iv> {
        self.of_role(Role::Retain)
    }
    pub fn bodies(&self) -> Vec<Iv> {
        self.of_role(Role::Body)
    }
    /// the whole range of the shape
    pub fn span(&self) -> Option<Iv> {
        let lo = self.pieces().map(|p| p.s).min()?;
        let hi = self.pieces().map(|p| p.e).max()?;
        Some((lo as i64, hi as i64))
    }
    /// the region of the shape: its chromosome, strand and the span of its pieces (empty without pieces)
    pub fn region(&self) -> Region {
        Region::new(self.chr, self.strand, self.span().unwrap_or((0, 0)))
    }
    /// same chromosome and strand, and the spans overlap
    pub fn overlaps(&self, o: &Shape) -> bool {
        self.chr == o.chr && self.strand == o.strand && matches!((self.span(), o.span()), (Some(a), Some(b)) if overlaps(a, b))
    }
    /// The pieces of path `i` that tell it apart: those not in every other path.
    pub fn distinguishing(&self, i: usize) -> Path {
        self.paths[i].iter().filter(|p| !self.paths.iter().enumerate().all(|(k, q)| k == i || q.contains(p))).copied().collect()
    }
    /// [PLAN_keys §1] The sjc key: the distinguishing pieces of each path, paths sorted, `chr:strand:pathA|pathB`; a junction is
    /// `js-je`, a retained intron `Rjs-je`, a covered stretch `Bs-e`. It does not depend on the order of the paths or on any type.
    pub fn sjc_key(&self) -> String {
        let c = self.canonical();
        let text = |p: &Path| p.iter().map(Piece::text).collect::<Vec<_>>().join(",");
        format!("{}:{}:{}", c.chr, c.strand.char(), c.paths.iter().map(text).collect::<Vec<_>>().join("|"))
    }
    /// The identity of the choice as a value (the sjc key without its text): the distinguishing pieces of each path, paths sorted.
    /// Two shapes describe the same choice when their canonical forms are equal; it hashes and orders, so it keys a map in memory.
    pub fn canonical(&self) -> Shape {
        let mut paths: Vec<Path> = (0..self.paths.len()).map(|i| self.distinguishing(i)).collect();
        paths.sort_unstable();
        Shape { chr: self.chr, strand: self.strand, paths }
    }
    /// A stable 64-bit hash of the canonical form (the same in every run and on every machine): a cache key.
    pub fn stable_hash(&self) -> u64 {
        let c = self.canonical();
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut put = |x: u64| {
            for b in x.to_le_bytes() {
                h ^= b as u64;
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        };
        for b in c.chr.name().bytes() {
            put(b as u64);
        }
        put(c.strand.byte() as u64);
        for p in &c.paths {
            put(u64::MAX);
            for x in p {
                put(x.role as u64);
                put(x.s as u64);
                put(x.e as u64);
            }
        }
        h
    }
    /// [SPEC_GEOM §3] The stretch that one form keeps and the other splices out. Two paths: what the first keeps (the second's junctions
    /// minus the first's), or else what the second keeps; a retained stretch cuts it to the retained part. One path of bodies: the bodies.
    /// n paths: the union over the competing pairs. Empty when nothing is kept.
    pub fn kept(&self) -> Vec<Iv> {
        match self.paths.len() {
            0 => Vec::new(),
            1 => iv_union(&self.paths[0].iter().map(Piece::iv).collect::<Vec<_>>()),
            2 => kept_of(&self.paths[0], &self.paths[1]),
            _ => iv_union(&self.binaries().iter().flat_map(|u| u.kept()).collect::<Vec<_>>()),
        }
    }
    /// [SPEC_GEOM §3] Which of two paths keeps `region` (the inclusion path of an event in the direction used here): the path whose own stretch
    /// (what the other path splices out, plus its retained / covered pieces) overlaps the region. None without two paths or a match.
    pub fn keeper(&self, region: &[Iv]) -> Option<usize> {
        if self.paths.len() != 2 {
            return None;
        }
        let cut = |p: &Path| iv_union(&p.iter().filter(|x| x.role == Role::Jump).map(Piece::iv).collect::<Vec<_>>());
        let own = |i: usize| {
            let (a, b) = (&self.paths[i], &self.paths[1 - i]);
            let mut k = iv_minus(&cut(b), &cut(a));
            k.extend(a.iter().filter(|x| x.role != Role::Jump).map(Piece::iv));
            iv_union(&k)
        };
        let r = iv_union(region);
        (0..2).find(|&i| !iv_meet(&own(i), &r).is_empty())
    }
    /// The two paths as (inclusion, exclusion): the inclusion path keeps `region` (`keeper`); the order of the key when none does.
    pub fn oriented(&self, region: &[Iv]) -> Option<(&Path, &Path)> {
        if self.paths.len() != 2 {
            return None;
        }
        let i = self.keeper(region).unwrap_or(0);
        Some((&self.paths[i], &self.paths[1 - i]))
    }
    /// `chr:strand:s-e,s-e` of the kept stretch: the region key
    pub fn region_key(&self) -> String {
        region_key(self.chr.name(), self.strand.byte(), &self.kept())
    }
    /// `LABEL:chr:strand:s-e,...`: the bin key of a typed reading
    pub fn bin_key(&self, label: &str) -> String {
        bin_key(label, self.chr.name(), self.strand.byte(), &self.kept())
    }
    /// [SPEC_GEOM §4] Split into binary units: every pair of paths that compete (their spans overlap: one molecule cannot carry both).
    /// A bin or event is its own only binary unit; a stretch has none.
    pub fn binaries(&self) -> Vec<Shape> {
        if self.paths.len() < 2 {
            return Vec::new();
        }
        if self.paths.len() == 2 {
            return vec![self.clone()];
        }
        let span = |p: &Path| -> Iv { (p.iter().map(|x| x.s).min().unwrap_or(0) as i64, p.iter().map(|x| x.e).max().unwrap_or(0) as i64) };
        let mut out = Vec::new();
        for a in 0..self.paths.len() {
            for b in a + 1..self.paths.len() {
                if overlaps(span(&self.paths[a]), span(&self.paths[b])) {
                    out.push(Shape::new(self.chr, self.strand, vec![self.paths[a].clone(), self.paths[b].clone()]));
                }
            }
        }
        out
    }
    /// [SPEC_GEOM §5] The seg-layer pieces the unit's kept stretch covers: index ranges `[i0, i1)` into `cuts` (sorted cut points of
    /// the seg layer, seg `i` = `[cuts[i], cuts[i + 1])`).
    pub fn seg_ranges(&self, cuts: &[i64]) -> Vec<(usize, usize)> {
        seg_ranges(&self.kept(), cuts)
    }
    /// Parse a key back into a unit: the sjc form `chr:strand:a|b` (bin), the region form `chr:strand:s-e,...` (one Body path) or
    /// the bin form `LABEL:chr:strand:s-e,...` (the label dropped). None for `NA`, a complex `method:id` or anything else.
    pub fn parse(key: &str) -> Option<Shape> {
        let f: Vec<&str> = key.split(':').collect();
        let (chrom, st, body) = match f.len() {
            3 => (f[0], f[1], f[2]),
            4 => (f[1], f[2], f[3]),
            _ => return None,
        };
        let st = *st.as_bytes().first()?;
        if !matches!(st, b'+' | b'-' | b'.') {
            return None;
        }
        let piece = |t: &str, dflt: Role| -> Option<Piece> {
            let (role, t) = match t.as_bytes().first()? {
                b'R' => (Role::Retain, &t[1..]),
                b'B' => (Role::Body, &t[1..]),
                _ => (dflt, t),
            };
            let (a, b) = t.split_once('-')?;
            Some(Piece::new(role, (a.trim().parse().ok()?, b.trim().parse().ok()?)))
        };
        let path = |t: &str, dflt: Role| -> Option<Path> { if t.is_empty() { Some(Vec::new()) } else { t.split(',').map(|x| piece(x, dflt)).collect() } };
        let paths = if body.contains('|') { body.split('|').map(|p| path(p, Role::Jump)).collect::<Option<Vec<_>>>()? } else { vec![path(body, Role::Body)?] };
        Some(Shape::new(Chr::of(chrom), Strand::of(st), paths))
    }
}

/// What path `a` keeps against path `b` (or, if nothing, what `b` keeps against `a`): the junction cover of one minus the other's,
/// cut to a retained stretch when one is there.
fn kept_of(a: &Path, b: &Path) -> Vec<Iv> {
    let cut = |p: &Path| iv_union(&p.iter().filter(|x| x.role == Role::Jump).map(Piece::iv).collect::<Vec<_>>());
    let keep = |p: &Path| iv_union(&p.iter().filter(|x| x.role != Role::Jump).map(Piece::iv).collect::<Vec<_>>());
    let (ca, cb) = (cut(a), cut(b));
    let mut r = iv_minus(&cb, &ca);
    let mut kept_by = a;
    if r.is_empty() {
        r = iv_minus(&ca, &cb);
        kept_by = b;
    }
    let held = keep(kept_by);
    if !held.is_empty() {
        let t = iv_meet(&r, &held);
        if !t.is_empty() {
            r = t;
        } else if r.is_empty() {
            r = held;
        }
    }
    r
}

/// Groups of units that overlap (same chromosome and strand, overlapping spans, transitively): the group id of every unit, ids
/// numbered in the order of the first member. Units without pieces get their own group.
pub fn group(units: &[Shape]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..units.len()).collect();
    order.sort_by_key(|&i| (units[i].chr, units[i].strand, units[i].span()));
    let mut comp = vec![usize::MAX; units.len()];
    let mut k = 0;
    let mut runs: Vec<Vec<usize>> = Vec::new();
    while k < order.len() {
        let u0 = &units[order[k]];
        let Some((_, mut hi)) = u0.span() else {
            runs.push(vec![order[k]]);
            k += 1;
            continue;
        };
        let mut e = k + 1;
        while e < order.len() {
            let u = &units[order[e]];
            match u.span() {
                Some((s, t)) if u.chr == u0.chr && u.strand == u0.strand && s < hi => hi = hi.max(t),
                _ => break,
            }
            e += 1;
        }
        runs.push(order[k..e].to_vec());
        k = e;
    }
    runs.sort_by_key(|r| *r.iter().min().unwrap());
    for (g, r) in runs.iter().enumerate() {
        for &i in r {
            comp[i] = g;
        }
    }
    comp
}

/// Index ranges `[i0, i1)` of the seg layer (`cuts` sorted, seg `i` = `[cuts[i], cuts[i+1])`) that the stretches cover.
pub fn seg_ranges(segs: &[Iv], cuts: &[i64]) -> Vec<(usize, usize)> {
    if cuts.len() < 2 {
        return Vec::new();
    }
    let n = cuts.len() - 1;
    segs.iter()
        .filter_map(|&(s, e)| {
            let i0 = cuts.partition_point(|&c| c <= s).saturating_sub(1);
            let i1 = cuts.partition_point(|&c| c < e).min(n);
            (i0 < i1 && cuts[i0] < e && s < cuts[n]).then_some((i0, i1))
        })
        .collect()
}

// ---------------------------------------------------------------------------------------
// keys of stretches
// ---------------------------------------------------------------------------------------

/// Segments of a key: sorted, merged, `s-e,s-e`.
pub fn segs_str(segs: &[Iv]) -> String {
    iv_union(segs).iter().map(|s| format!("{}-{}", s.0, s.1)).collect::<Vec<_>>().join(",")
}

/// `TYPE:chrom:strand:segments`: the bin key of one binary stretch, also the event key of a classic event (its members' union).
pub fn bin_key(label: &str, chrom: &str, strand: u8, segs: &[Iv]) -> String {
    format!("{}:{}:{}:{}", label, chrom, strand as char, segs_str(segs))
}

/// `chrom:strand:segments`: the region key, the union of the stretches.
pub fn region_key(chrom: &str, strand: u8, segs: &[Iv]) -> String {
    format!("{}:{}:{}", chrom, strand as char, segs_str(segs))
}

/// The segments of a bin / event / region key (the part after the last `:`); empty when it has none.
pub fn key_segs(key: &str) -> Vec<Iv> {
    let Some((_, s)) = key.rsplit_once(':') else { return Vec::new() };
    parse_ivs(s, ',')
}

/// `s-e<sep>s-e` -> intervals (a leading `R` / `B` is dropped; bad items skipped).
pub fn parse_ivs(s: &str, sep: char) -> Vec<Iv> {
    s.split(sep)
        .filter_map(|x| {
            let x = x.trim().trim_start_matches(['R', 'B']);
            let (a, b) = x.split_once('-')?;
            Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
        })
        .collect()
}

/// `chr1:10-20;chr1:30-40` (the `region_0b` columns) -> [(10, 20), (30, 40)]; `NA` -> [].
pub fn parse_regions(s: &str) -> Vec<Iv> {
    s.split(';')
        .filter_map(|x| {
            let (a, b) = x.rsplit_once(':')?.1.split_once('-')?;
            Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
        })
        .collect()
}

// ---------------------------------------------------------------------------------------
// interval sets
// ---------------------------------------------------------------------------------------

/// Do two half-open intervals overlap?
pub fn overlaps(a: Iv, b: Iv) -> bool {
    a.0 < b.1 && b.0 < a.1
}

/// Sorted, disjoint union of the intervals (empty ones dropped). Overlapping intervals merge; intervals that only touch stay apart, so a
/// region key keeps the boundaries of the stretches it is made of (two adjacent alternative-site stretches are two stretches).
pub fn iv_union(v: &[Iv]) -> Vec<Iv> {
    let mut s: Vec<Iv> = v.iter().copied().filter(|x| x.0 < x.1).collect();
    s.sort_unstable();
    s.dedup();
    let mut out: Vec<Iv> = Vec::with_capacity(s.len());
    for x in s {
        match out.last_mut() {
            Some(l) if x.0 < l.1 => l.1 = l.1.max(x.1),
            _ => out.push(x),
        }
    }
    out
}

/// `a` without `b` (both from `iv_union`).
pub fn iv_minus(a: &[Iv], b: &[Iv]) -> Vec<Iv> {
    let mut out = Vec::new();
    for &(s, e) in a {
        let mut lo = s;
        for &(bs, be) in b.iter().filter(|x| x.0 < e && x.1 > s) {
            if bs > lo {
                out.push((lo, bs));
            }
            lo = lo.max(be);
        }
        if lo < e {
            out.push((lo, e));
        }
    }
    out
}

/// Intersection of `a` and `b` (both from `iv_union`).
pub fn iv_meet(a: &[Iv], b: &[Iv]) -> Vec<Iv> {
    let mut out = Vec::new();
    for &(s, e) in a {
        for &(bs, be) in b {
            let (lo, hi) = (s.max(bs), e.min(be));
            if lo < hi {
                out.push((lo, hi));
            }
        }
    }
    iv_union(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn se() -> Shape {
        Shape::bin("chr19", b'+', &[(100, 200), (300, 400)], None, &[(100, 400)])
    }

    #[test]
    fn chr_is_two_bytes_and_round_trips() {
        assert_eq!(std::mem::size_of::<Chr>(), 2);
        assert_eq!(std::mem::size_of::<Region>(), 12);
        assert_eq!(std::mem::size_of::<Piece>(), 12);
        let a = Chr::of("chrTest1");
        assert_eq!(Chr::of("chrTest1"), a);
        assert_eq!(a.name(), "chrTest1");
        assert!(Chr::of("chrTest2") > a);
    }

    #[test]
    fn region_basics() {
        let a = Region::of("chr1", b'+', (10, 100));
        let b = Region::of("chr1", b'+', (50, 200));
        assert!(a.overlaps(&b) && !a.overlaps(&b.on(Strand::Minus)) && !a.contains(&b));
        assert_eq!(a.hull(&b).iv(), (10, 200));
        assert_eq!(a.key(), "chr1:+:10-100");
        assert_eq!(se().region(), Region::of("chr19", b'+', (100, 400)));
    }

    #[test]
    fn keys_of_a_bin() {
        assert_eq!(se().sjc_key(), "chr19:+:100-200,300-400|100-400");
        assert_eq!(se().kept(), vec![(200, 300)]);
        assert_eq!(se().bin_key("SE"), "SE:chr19:+:200-300");
        assert_eq!(se().region_key(), "chr19:+:200-300");
        // the order of the paths does not matter
        let r = Shape::bin("chr19", b'+', &[(100, 400)], None, &[(300, 400), (100, 200)]);
        assert_eq!(r.sjc_key(), se().sjc_key());
        assert_eq!(r.canonical(), se().canonical());
        assert_eq!(r.stable_hash(), se().stable_hash());
        assert_eq!(r.kept(), se().kept());
        // retention
        let ri = Shape::bin("chr19", b'-', &[], Some((100, 400)), &[(100, 400)]);
        assert_eq!(ri.sjc_key(), "chr19:-:R100-400|100-400");
        assert_eq!(ri.kept(), vec![(100, 400)]);
        let part = Shape::bin("chr1", b'+', &[], Some((100, 300)), &[(100, 900)]);
        assert_eq!(part.kept(), vec![(100, 300)]);
    }

    #[test]
    fn keys_parse_back() {
        for k in ["chr19:+:100-200,300-400|100-400", "chr19:-:R100-400|100-400"] {
            assert_eq!(Shape::parse(k).unwrap().sjc_key(), k);
        }
        let u = Shape::parse("SE:chr1:+:200-300,400-500").unwrap();
        assert_eq!(u.kept(), vec![(200, 300), (400, 500)]);
        assert_eq!(u.region_key(), "chr1:+:200-300,400-500");
        assert!(Shape::parse("NA").is_none());
        assert!(Shape::parse("rmats:123").is_none());
        assert_eq!(key_segs("chr1:+:1-4,5-9"), vec![(1, 4), (5, 9)]);
        assert_eq!(segs_str(&[(5, 9), (1, 3), (2, 4)]), "1-4,5-9");
        assert_eq!(parse_regions("chr1:10-20;chr1:30-40"), vec![(10, 20), (30, 40)]);
    }

    #[test]
    fn the_inclusion_path_keeps_the_region() {
        // the key sorts the paths; the region tells which one is the inclusion
        let u = Shape::parse("chr1:+:100-200,300-400|100-400").unwrap();
        let (inc, exc) = u.oriented(&[(200, 300)]).unwrap();
        assert_eq!((inc.len(), exc.len()), (2, 1));
        let ri = Shape::parse("chr1:+:R100-400|100-400").unwrap();
        assert_eq!(ri.oriented(&[(100, 400)]).unwrap().0[0].role, Role::Retain);
        // MXE: each path keeps one exon
        let mxe = Shape::parse("chr1:+:10-20,30-60|10-40,50-60").unwrap();
        assert_eq!(mxe.oriented(&[(40, 50)]).unwrap().0, &mxe.paths[1]);
        assert_eq!(mxe.oriented(&[(20, 30)]).unwrap().0, &mxe.paths[0]);
    }

    #[test]
    fn a_module_splits_into_its_competing_pairs() {
        // three junctions from one donor: 3 competing pairs; a junction further on does not compete with the first
        let m = Shape::module("chr1", b'+', &[(100, 200), (100, 300), (100, 400), (500, 600)], &[]);
        let b = m.binaries();
        assert_eq!(b.len(), 3);
        assert!(b.iter().all(|u| u.paths.len() == 2));
        assert_eq!(m.kept(), vec![(200, 400)]);
        // a bin is its own binary unit, and goes back to the module's junctions
        let one = &b[0];
        assert_eq!(one.binaries(), vec![one.clone()]);
        assert!(one.jumps().iter().all(|j| m.jumps().contains(j)));
    }

    #[test]
    fn projection_onto_the_seg_layer() {
        let cuts = [100, 200, 250, 300, 400];
        assert_eq!(se().seg_ranges(&cuts), vec![(1, 3)]);
        assert_eq!(seg_ranges(&[(210, 240)], &cuts), vec![(1, 2)]);
        assert_eq!(seg_ranges(&[(0, 50), (500, 600)], &cuts), vec![]);
    }

    #[test]
    fn grouping_by_overlap() {
        let a = Shape::stretch("chr1", b'+', &[(10, 100)]);
        let b = Shape::stretch("chr1", b'+', &[(8, 90)]);
        let c = Shape::stretch("chr1", b'+', &[(200, 300)]);
        let d = Shape::stretch("chr1", b'-', &[(10, 100)]);
        assert_eq!(group(&[a.clone(), b, c, d]), vec![0, 0, 1, 2]);
        assert!(a.overlaps(&se_on("chr1")));
    }

    fn se_on(c: &str) -> Shape {
        Shape::bin(c, b'+', &[(5, 20), (40, 60)], None, &[(5, 60)])
    }
}
