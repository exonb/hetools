//! Binary manifest: fixed-size little-endian records, then the string area (FORMAT.md).
use crate::types::*;
use crate::{Error, Result};

pub const HEADER: usize = 72;
pub const SECTION: usize = 32;
pub const TABLE: usize = 32;
pub const COLUMN: usize = 88;
pub const BIN: usize = 32;
pub const TEXT: usize = 32;
pub const BLOCK: usize = 24;
pub const KV: usize = 24;

struct Enc(Vec<u8>);

impl Enc {
    fn u8(&mut self, x: u8) {
        self.0.push(x);
    }
    fn u16(&mut self, x: u16) {
        self.0.extend_from_slice(&x.to_le_bytes());
    }
    fn u32(&mut self, x: u32) {
        self.0.extend_from_slice(&x.to_le_bytes());
    }
    fn u64(&mut self, x: u64) {
        self.0.extend_from_slice(&x.to_le_bytes());
    }
    fn f64(&mut self, x: f64) {
        self.0.extend_from_slice(&x.to_le_bytes());
    }
    fn s(&mut self, s: Str) {
        self.u32(s.off);
        self.u32(s.len);
    }
    fn pad(&mut self, n: usize) {
        self.0.extend(std::iter::repeat_n(0, n));
    }
}

pub fn encode(m: &Manifest) -> Vec<u8> {
    let n = HEADER
        + m.sections.len() * SECTION
        + m.tables.len() * TABLE
        + m.columns.len() * COLUMN
        + m.bins.len() * BIN
        + m.texts.len() * TEXT
        + m.blocks.len() * BLOCK
        + m.kvs.len() * KV
        + m.strings.len();
    let mut e = Enc(Vec::with_capacity(n));
    let h = &m.header;
    e.u8(h.kind);
    e.pad(3);
    for c in [m.sections.len(), m.tables.len(), m.columns.len(), m.bins.len(), m.texts.len(), m.blocks.len(), m.kvs.len()] {
        e.u32(c as u32);
    }
    e.u32(m.strings.len() as u32);
    e.u32(h.kv_first);
    e.u32(h.kv_count);
    e.pad(4);
    e.s(h.program);
    e.s(h.version);
    e.u64(h.created);
    for s in &m.sections {
        e.s(s.name);
        e.s(s.inputs);
        e.u64(s.fingerprint);
        e.u32(s.kv_first);
        e.u32(s.kv_count);
    }
    for t in &m.tables {
        e.s(t.name);
        e.u64(t.rows);
        e.u32(t.section);
        e.u32(t.col_first);
        e.u32(t.col_count);
        e.u32(t.flags);
    }
    for c in &m.columns {
        e.s(c.name);
        e.s(c.na);
        e.u8(c.ty);
        e.u8(c.code);
        e.u8(c.dp);
        e.u8(c.flags);
        e.u32(c.width);
        e.u64(c.len);
        e.u64(c.offset);
        e.u64(c.bytes);
        e.f64(c.scale);
        e.f64(c.zero);
        e.u64(c.missing);
        e.u32(c.link);
        e.pad(4);
        e.s(c.fmt);
    }
    for b in &m.bins {
        e.s(b.name);
        e.u32(b.section);
        e.u8(b.codec);
        e.pad(3);
        e.u64(b.offset);
        e.u64(b.bytes);
    }
    for t in &m.texts {
        e.s(t.name);
        e.u32(t.section);
        e.pad(4);
        e.u64(t.offset);
        e.u64(t.bytes);
    }
    for b in &m.blocks {
        e.u16(b.ty);
        e.pad(2);
        e.u32(b.parent);
        e.u32(b.first_child);
        e.u32(b.child_count);
        e.u32(b.kv_first);
        e.u32(b.kv_count);
    }
    for k in &m.kvs {
        e.s(k.key);
        e.u8(k.kind);
        e.pad(7);
        e.u64(k.value);
    }
    e.0.extend_from_slice(&m.strings);
    debug_assert_eq!(e.0.len(), n);
    e.0
}

struct Dec<'a> {
    b: &'a [u8],
    at: usize,
}

impl Dec<'_> {
    fn take<const N: usize>(&mut self) -> [u8; N] {
        let x = self.b[self.at..self.at + N].try_into().unwrap();
        self.at += N;
        x
    }
    fn u8(&mut self) -> u8 {
        self.take::<1>()[0]
    }
    fn u16(&mut self) -> u16 {
        u16::from_le_bytes(self.take())
    }
    fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.take())
    }
    fn u64(&mut self) -> u64 {
        u64::from_le_bytes(self.take())
    }
    fn f64(&mut self) -> f64 {
        f64::from_le_bytes(self.take())
    }
    fn s(&mut self) -> Str {
        Str { off: self.u32(), len: self.u32() }
    }
    fn skip(&mut self, n: usize) {
        self.at += n;
    }
}

pub fn decode(b: &[u8]) -> Result<Manifest> {
    if b.len() < HEADER {
        return Err(Error::new("manifest shorter than its header"));
    }
    let mut d = Dec { b, at: 0 };
    let kind = d.u8();
    d.skip(3);
    let counts: Vec<usize> = (0..7).map(|_| d.u32() as usize).collect();
    let nstr = d.u32() as usize;
    let (kv_first, kv_count) = (d.u32(), d.u32());
    d.skip(4);
    let header = Header { kind, program: d.s(), version: d.s(), created: d.u64(), kv_first, kv_count };
    let need = HEADER
        + counts[0] * SECTION
        + counts[1] * TABLE
        + counts[2] * COLUMN
        + counts[3] * BIN
        + counts[4] * TEXT
        + counts[5] * BLOCK
        + counts[6] * KV
        + nstr;
    if need != b.len() {
        return Err(Error::new(format!("manifest holds {} bytes, its counts need {need}", b.len())));
    }
    let sections = (0..counts[0])
        .map(|_| SectionRec { name: d.s(), inputs: d.s(), fingerprint: d.u64(), kv_first: d.u32(), kv_count: d.u32() })
        .collect();
    let tables = (0..counts[1])
        .map(|_| TableRec { name: d.s(), rows: d.u64(), section: d.u32(), col_first: d.u32(), col_count: d.u32(), flags: d.u32() })
        .collect();
    let columns = (0..counts[2])
        .map(|_| {
            ColRec {
                name: d.s(),
                na: d.s(),
                ty: d.u8(),
                code: d.u8(),
                dp: d.u8(),
                flags: d.u8(),
                width: d.u32(),
                len: d.u64(),
                offset: d.u64(),
                bytes: d.u64(),
                scale: d.f64(),
                zero: d.f64(),
                missing: d.u64(),
                link: d.u32(),
                fmt: {
                    d.skip(4);
                    d.s()
                },
            }
        })
        .collect();
    let bins = (0..counts[3])
        .map(|_| {
            let (name, section, codec) = (d.s(), d.u32(), d.u8());
            d.skip(3);
            BinRec { name, section, codec, offset: d.u64(), bytes: d.u64() }
        })
        .collect();
    let texts = (0..counts[4])
        .map(|_| {
            let (name, section) = (d.s(), d.u32());
            d.skip(4);
            TextRec { name, section, offset: d.u64(), bytes: d.u64() }
        })
        .collect();
    let blocks = (0..counts[5])
        .map(|_| {
            let ty = d.u16();
            d.skip(2);
            BlockRec { ty, parent: d.u32(), first_child: d.u32(), child_count: d.u32(), kv_first: d.u32(), kv_count: d.u32() }
        })
        .collect();
    let kvs = (0..counts[6])
        .map(|_| {
            let (key, kind) = (d.s(), d.u8());
            d.skip(7);
            KvRec { key, kind, value: d.u64() }
        })
        .collect();
    let strings = b[d.at..].to_vec();
    let m = Manifest { header, sections, tables, columns, bins, texts, blocks, kvs, strings };
    check(&m)?;
    Ok(m)
}

/// Every string, index and range inside the manifest.
fn check(m: &Manifest) -> Result<()> {
    let ns = m.strings.len() as u64;
    let s_ok = |s: Str| s.off as u64 + s.len as u64 <= ns && std::str::from_utf8(&m.strings[s.off as usize..(s.off + s.len) as usize]).is_ok();
    let range = |first: u32, count: u32, n: usize| first as u64 + count as u64 <= n as u64 || count == 0;
    let ix = |i: u32, n: usize| i == NONE || (i as usize) < n;
    let (nk, nc, nt, nsec, nb) = (m.kvs.len(), m.columns.len(), m.tables.len(), m.sections.len(), m.blocks.len());
    let bad = |what: &str| Err(Error::new(format!("manifest: bad {what}")));
    if !s_ok(m.header.program) || !s_ok(m.header.version) || !range(m.header.kv_first, m.header.kv_count, nk) {
        return bad("header");
    }
    if m.sections.iter().any(|s| !s_ok(s.name) || !s_ok(s.inputs) || !range(s.kv_first, s.kv_count, nk)) {
        return bad("section");
    }
    if m.tables.iter().any(|t| !s_ok(t.name) || !ix(t.section, nsec) || !range(t.col_first, t.col_count, nc)) {
        return bad("table");
    }
    for c in &m.columns {
        let ty = ColType::from_u8(c.ty);
        let link_ok = match ty {
            Some(ColType::Dict) => (c.link as usize) < nt,
            Some(ColType::Csr) => (c.link as usize) < nc,
            Some(_) => true,
            None => false,
        };
        if !s_ok(c.name) || !s_ok(c.na) || !link_ok {
            return bad("column");
        }
    }
    if m.bins.iter().any(|b| !s_ok(b.name) || !ix(b.section, nsec)) || m.texts.iter().any(|t| !s_ok(t.name) || !ix(t.section, nsec)) {
        return bad("bin or text");
    }
    if m.blocks.iter().any(|b| !ix(b.parent, nb) || !range(b.first_child, b.child_count, nb) || !range(b.kv_first, b.kv_count, nk)) {
        return bad("block");
    }
    for k in &m.kvs {
        let sv = k.kind != 3 || s_ok(Str { off: k.value as u32, len: (k.value >> 32) as u32 });
        if !s_ok(k.key) || k.kind > 4 || !sv {
            return bad("key-value");
        }
    }
    Ok(())
}

impl Manifest {
    pub fn str(&self, s: Str) -> &str {
        // checked at decode
        std::str::from_utf8(&self.strings[s.off as usize..(s.off + s.len) as usize]).unwrap_or("")
    }

    pub fn value(&self, k: &KvRec) -> Value {
        match k.kind {
            0 => Value::U64(k.value),
            1 => Value::I64(k.value as i64),
            2 => Value::F64(f64::from_bits(k.value)),
            3 => Value::Str(self.str(Str { off: k.value as u32, len: (k.value >> 32) as u32 }).to_string()),
            _ => Value::Bool(k.value != 0),
        }
    }

    pub fn kv_range(&self, first: u32, count: u32) -> impl Iterator<Item = (&str, Value)> + '_ {
        self.kvs[first as usize..(first + count) as usize].iter().map(|k| (self.str(k.key), self.value(k)))
    }
}

/// Builds the string area, each distinct string stored once.
#[derive(Default)]
pub struct Strings {
    pub bytes: Vec<u8>,
    seen: std::collections::HashMap<String, Str>,
}

impl Strings {
    pub fn add(&mut self, s: &str) -> Str {
        if let Some(&x) = self.seen.get(s) {
            return x;
        }
        let x = Str { off: self.bytes.len() as u32, len: s.len() as u32 };
        self.bytes.extend_from_slice(s.as_bytes());
        self.seen.insert(s.to_string(), x);
        x
    }

    pub fn kv(&mut self, key: &str, v: &Value) -> KvRec {
        let key = self.add(key);
        let value = match v {
            Value::U64(x) => *x,
            Value::I64(x) => *x as u64,
            Value::F64(x) => x.to_bits(),
            Value::Bool(b) => *b as u64,
            Value::Str(s) => {
                let s = self.add(s);
                s.off as u64 | (s.len as u64) << 32
            }
        };
        KvRec { key, kind: v.kind(), value }
    }
}
