//! A table as columns: the values of each column in a typed buffer ([`ColData`]) with the text format of its cells ([`Fmt`]). A
//! program stores the columns (binary) and makes the text only when a table is exported: [`render`] gives exactly the text the cell
//! itself writes ([`crate::Cell::put`]).
//!
//! A missing value (`None` of an `Option` / [`crate::Na`]) is a sentinel of the column's type: `i64::MAX`, `u64::MAX`, [`F64_NA`],
//! `u8::MAX` for bools, `u32::MAX` for string codes. A missing list is stored as an empty one.
use crate::fmt::{num, put_f32, put_f64};
use crate::{Error, Result};
use std::collections::HashMap;
use std::fmt as sfmt;
use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
use std::io::Write;
use std::str::FromStr;

/// The text format of a cell, kept with its column (its tag, `Display` / `FromStr`, e.g. `na:list:fix:2`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fmt {
    /// 6 significant digits, non-finite `NA` ([`crate::Num`])
    Num,
    /// `D` decimals, non-finite `NA`
    Fix(u8),
    /// scientific, `D` decimals, non-finite `NA`
    Sci(u8),
    /// the shortest text that reads back (`1.0`, `1e-7`, `NaN`)
    F64,
    F32,
    Int,
    /// `true` / `false`
    Bool,
    /// `1` / `0`
    B01,
    /// `True` / `False`
    PyBool,
    Str,
    /// items `;`-joined, an empty list `NA`
    List(Box<Fmt>),
    /// numbers ([`Fmt::Num`]) `,`-joined, empty when none
    Nums,
    /// integers `,`-joined, empty when none
    Ints,
    /// a set of flags stored as the bits of an integer: the names of the bits set (bit k: name k), `;`-joined, `NA` when none (tag
    /// `bits:a,b,c`)
    Bits(Vec<String>),
    /// a missing value (or an empty list) is `NA`
    Na(Box<Fmt>),
    /// a missing value is an empty cell
    Opt(Box<Fmt>),
}

impl sfmt::Display for Fmt {
    fn fmt(&self, f: &mut sfmt::Formatter) -> sfmt::Result {
        match self {
            Fmt::Num => f.write_str("num"),
            Fmt::Fix(d) => write!(f, "fix:{d}"),
            Fmt::Sci(d) => write!(f, "sci:{d}"),
            Fmt::F64 => f.write_str("f64"),
            Fmt::F32 => f.write_str("f32"),
            Fmt::Int => f.write_str("int"),
            Fmt::Bool => f.write_str("bool"),
            Fmt::B01 => f.write_str("b01"),
            Fmt::PyBool => f.write_str("pybool"),
            Fmt::Str => f.write_str("str"),
            Fmt::List(x) => write!(f, "list:{x}"),
            Fmt::Nums => f.write_str("nums"),
            Fmt::Ints => f.write_str("ints"),
            Fmt::Bits(n) => write!(f, "bits:{}", n.join(",")),
            Fmt::Na(x) => write!(f, "na:{x}"),
            Fmt::Opt(x) => write!(f, "opt:{x}"),
        }
    }
}

impl FromStr for Fmt {
    type Err = Error;
    fn from_str(s: &str) -> Result<Fmt> {
        let (head, rest) = s.split_once(':').unwrap_or((s, ""));
        let digits = |r: &str| r.parse::<u8>().map_err(|_| Error::msg(format!("cell format {s:?}")));
        Ok(match head {
            "num" => Fmt::Num,
            "fix" => Fmt::Fix(digits(rest)?),
            "sci" => Fmt::Sci(digits(rest)?),
            "f64" => Fmt::F64,
            "f32" => Fmt::F32,
            "int" => Fmt::Int,
            "bool" => Fmt::Bool,
            "b01" => Fmt::B01,
            "pybool" => Fmt::PyBool,
            "str" => Fmt::Str,
            "nums" => Fmt::Nums,
            "ints" => Fmt::Ints,
            "list" => Fmt::List(Box::new(rest.parse()?)),
            "bits" => Fmt::Bits(if rest.is_empty() { Vec::new() } else { rest.split(',').map(String::from).collect() }),
            "na" => Fmt::Na(Box::new(rest.parse()?)),
            "opt" => Fmt::Opt(Box::new(rest.parse()?)),
            _ => return Err(Error::msg(format!("cell format {s:?}"))),
        })
    }
}

/// One stored value, as read back from a column.
#[derive(Clone, Debug, PartialEq)]
pub enum Val<'a> {
    Na,
    F64(f64),
    F32(f32),
    I64(i64),
    U64(u64),
    Bool(bool),
    Str(&'a str),
    List(Vec<Val<'a>>),
}

/// The names of the bits of `k` set, `;`-joined, `NA` when none.
pub fn bits(names: &[String], k: u64, out: &mut Vec<u8>) {
    if k == 0 {
        out.extend_from_slice(b"NA");
        return;
    }
    let mut first = true;
    for (i, n) in names.iter().enumerate().take(64) {
        if k >> i & 1 == 1 {
            if !first {
                out.push(b';');
            }
            out.extend_from_slice(n.as_bytes());
            first = false;
        }
    }
}

/// The text of a stored value in format `f` (the text the cell writes itself).
pub fn render(f: &Fmt, v: &Val<'_>, out: &mut Vec<u8>) {
    match (f, v) {
        (Fmt::Na(x), v) => match v {
            Val::Na => out.extend_from_slice(b"NA"),
            Val::List(l) if l.is_empty() => out.extend_from_slice(b"NA"),
            v => render(x, v, out),
        },
        (Fmt::Opt(_), Val::Na) => {}
        (Fmt::Opt(x), v) => render(x, v, out),
        (Fmt::List(_), Val::List(l)) if l.is_empty() => out.extend_from_slice(b"NA"),
        (Fmt::List(x), Val::List(l)) => join(x, l, b';', out),
        (Fmt::Nums, Val::List(l)) => join(&Fmt::Num, l, b',', out),
        (Fmt::Ints, Val::List(l)) => join(&Fmt::Int, l, b',', out),
        (Fmt::Bits(n), Val::U64(k)) => bits(n, *k, out),
        (Fmt::Bits(n), Val::I64(k)) => bits(n, *k as u64, out),
        (_, Val::Na) => out.extend_from_slice(b"NA"),
        (f, v) => {
            let x = match *v {
                Val::F64(x) => x,
                Val::F32(x) => x as f64,
                Val::I64(x) => x as f64,
                Val::U64(x) => x as f64,
                _ => f64::NAN,
            };
            match (f, v) {
                (Fmt::Num, _) => out.extend_from_slice(num(x).as_bytes()),
                (Fmt::Fix(d), _) if x.is_finite() => {
                    let _ = write!(out, "{:.*}", *d as usize, x);
                }
                (Fmt::Sci(d), _) if x.is_finite() => {
                    let _ = write!(out, "{:.*e}", *d as usize, x);
                }
                (Fmt::Fix(_) | Fmt::Sci(_), _) => out.extend_from_slice(b"NA"),
                (Fmt::F32, Val::F32(y)) => put_f32(*y, out),
                (Fmt::F32, _) => put_f32(x as f32, out),
                (Fmt::F64, _) => put_f64(x, out),
                (_, Val::I64(n)) => {
                    let _ = write!(out, "{n}");
                }
                (_, Val::U64(n)) => {
                    let _ = write!(out, "{n}");
                }
                (Fmt::B01, Val::Bool(b)) => out.push(if *b { b'1' } else { b'0' }),
                (Fmt::PyBool, Val::Bool(b)) => out.extend_from_slice(if *b { b"True" } else { b"False" }),
                (_, Val::Bool(b)) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
                (_, Val::Str(s)) => out.extend_from_slice(s.as_bytes()),
                (_, Val::List(l)) => join(f, l, b';', out),
                (_, _) => put_f64(x, out),
            }
        }
    }
}

fn join(f: &Fmt, l: &[Val<'_>], sep: u8, out: &mut Vec<u8>) {
    for (i, v) in l.iter().enumerate() {
        if i > 0 {
            out.push(sep);
        }
        render(f, v, out);
    }
}

// ------------------------------------------------------------------------------------------------ columns being written

pub const I64_NA: i64 = i64::MAX;
pub const U64_NA: u64 = u64::MAX;
/// a NaN no computation makes (a quiet NaN with a payload)
pub const F64_NA: u64 = 0x7FF8_0000_4E41_4E41;
pub const F32_NA: u32 = 0x7FC0_4E41;
pub const BOOL_NA: u8 = u8::MAX;
pub const CODE_NA: u32 = u32::MAX;

/// Distinct strings in first-seen order, each kept once.
#[derive(Clone, Debug, Default)]
pub struct Strs {
    bytes: Vec<u8>,
    /// end of string i in `bytes`
    ends: Vec<usize>,
    /// hash -> code (a collision rehashes with the next salt)
    ix: HashMap<u64, u32, BuildHasherDefault<Ident>>,
}

/// the hash is the key
#[derive(Default)]
pub struct Ident(u64);

impl std::hash::Hasher for Ident {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, _: &[u8]) {
        unreachable!("u64 keys only")
    }
    fn write_u64(&mut self, x: u64) {
        self.0 = x;
    }
}

impl Strs {
    pub fn len(&self) -> usize {
        self.ends.len()
    }
    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }
    pub fn get(&self, i: u32) -> &str {
        let i = i as usize;
        let s = if i == 0 { 0 } else { self.ends[i - 1] };
        std::str::from_utf8(&self.bytes[s..self.ends[i]]).expect("UTF-8 kept")
    }
    pub fn iter(&self) -> impl Iterator<Item = &str> + '_ {
        (0..self.len() as u32).map(|i| self.get(i))
    }
    /// the code of `s`, added when new
    pub fn code(&mut self, s: &str) -> u32 {
        let hasher = BuildHasherDefault::<DefaultHasher>::default();
        for salt in 0u64.. {
            let h = hasher.hash_one((salt, s));
            match self.ix.get(&h) {
                Some(&c) if self.get(c) == s => return c,
                Some(_) => continue,
                None => {
                    self.bytes.extend_from_slice(s.as_bytes());
                    self.ends.push(self.bytes.len());
                    let c = (self.ends.len() - 1) as u32;
                    self.ix.insert(h, c);
                    return c;
                }
            }
        }
        unreachable!("a free salt")
    }
}

/// The values of one column, typed by its first value.
#[derive(Clone, Debug)]
pub enum ColData {
    /// rows so far, all missing (the type comes with the first value)
    Unset(usize),
    /// 0 / 1, [`BOOL_NA`]
    Bool(Vec<u8>),
    I64(Vec<i64>),
    U64(Vec<u64>),
    F64(Vec<f64>),
    F32(Vec<f32>),
    /// codes into the column's strings, [`CODE_NA`]
    Str(Vec<u32>, Strs),
    /// row i is child rows `off[i] .. off[i + 1]`
    List(Vec<u32>, Box<ColData>),
}

impl Default for ColData {
    fn default() -> ColData {
        ColData::Unset(0)
    }
}

macro_rules! push_kind {
    ($name:ident, $t:ty, $var:ident, $na:expr) => {
        #[inline]
        pub fn $name(&mut self, x: $t) {
            if let ColData::Unset(n) = *self {
                *self = ColData::$var(vec![$na; n]);
            }
            match self {
                ColData::$var(v) => v.push(x),
                c => panic!("a {} cell in a {} column", stringify!($var), c.kind()),
            }
        }
    };
}

impl ColData {
    pub fn kind(&self) -> &'static str {
        match self {
            ColData::Unset(_) => "unset",
            ColData::Bool(_) => "Bool",
            ColData::I64(_) => "I64",
            ColData::U64(_) => "U64",
            ColData::F64(_) => "F64",
            ColData::F32(_) => "F32",
            ColData::Str(..) => "Str",
            ColData::List(..) => "List",
        }
    }

    pub fn rows(&self) -> usize {
        match self {
            ColData::Unset(n) => *n,
            ColData::Bool(v) => v.len(),
            ColData::I64(v) => v.len(),
            ColData::U64(v) => v.len(),
            ColData::F64(v) => v.len(),
            ColData::F32(v) => v.len(),
            ColData::Str(v, _) => v.len(),
            ColData::List(off, _) => off.len() - 1,
        }
    }

    push_kind!(i64, i64, I64, I64_NA);
    push_kind!(u64, u64, U64, U64_NA);
    push_kind!(f64, f64, F64, f64::from_bits(F64_NA));
    push_kind!(f32, f32, F32, f32::from_bits(F32_NA));

    #[inline]
    pub fn bool(&mut self, b: bool) {
        if let ColData::Unset(n) = *self {
            *self = ColData::Bool(vec![BOOL_NA; n]);
        }
        match self {
            ColData::Bool(v) => v.push(b as u8),
            c => panic!("a Bool cell in a {} column", c.kind()),
        }
    }

    #[inline]
    pub fn str(&mut self, s: &str) {
        if let ColData::Unset(n) = *self {
            *self = ColData::Str(vec![CODE_NA; n], Strs::default());
        }
        match self {
            ColData::Str(v, d) => {
                let c = d.code(s);
                v.push(c);
            }
            c => panic!("a Str cell in a {} column", c.kind()),
        }
    }

    /// One row of a list: `f` pushes its items into the child column.
    #[inline]
    pub fn list(&mut self, f: impl FnOnce(&mut ColData)) {
        if let ColData::Unset(n) = *self {
            *self = ColData::List(vec![0; n + 1], Box::default());
        }
        match self {
            ColData::List(off, child) => {
                f(child);
                off.push(u32::try_from(child.rows()).expect("a list column of fewer than 2^32 items"));
            }
            c => panic!("a List cell in a {} column", c.kind()),
        }
    }

    /// A missing value.
    #[inline]
    pub fn missing(&mut self) {
        match self {
            ColData::Unset(n) => *n += 1,
            ColData::Bool(v) => v.push(BOOL_NA),
            ColData::I64(v) => v.push(I64_NA),
            ColData::U64(v) => v.push(U64_NA),
            ColData::F64(v) => v.push(f64::from_bits(F64_NA)),
            ColData::F32(v) => v.push(f32::from_bits(F32_NA)),
            ColData::Str(v, _) => v.push(CODE_NA),
            ColData::List(off, _) => off.push(*off.last().expect("offsets start with 0")),
        }
    }

    /// The rows of `o` after these (the parts of a table written in parallel).
    pub fn append(&mut self, o: ColData) {
        match (&mut *self, o) {
            (_, ColData::Unset(m)) => (0..m).for_each(|_| self.missing()),
            (ColData::Unset(n), o) => {
                let n = *n;
                *self = o;
                self.prepend_missing(n);
            }
            (ColData::Bool(a), ColData::Bool(b)) => a.extend(b),
            (ColData::I64(a), ColData::I64(b)) => a.extend(b),
            (ColData::U64(a), ColData::U64(b)) => a.extend(b),
            (ColData::F64(a), ColData::F64(b)) => a.extend(b),
            (ColData::F32(a), ColData::F32(b)) => a.extend(b),
            (ColData::Str(a, d), ColData::Str(b, e)) => {
                let map: Vec<u32> = e.iter().map(|s| d.code(s)).collect();
                a.extend(b.into_iter().map(|c| if c == CODE_NA { CODE_NA } else { map[c as usize] }));
            }
            (ColData::List(a, c), ColData::List(b, d)) => {
                let base = *a.last().expect("offsets start with 0");
                a.extend(b[1..].iter().map(|x| x + base));
                c.append(*d);
            }
            (a, b) => panic!("appending a {} column to a {} one", b.kind(), a.kind()),
        }
    }

    fn prepend_missing(&mut self, n: usize) {
        if n == 0 {
            return;
        }
        let mut head = match self {
            ColData::Unset(_) => ColData::Unset(0),
            ColData::Bool(_) => ColData::Bool(Vec::new()),
            ColData::I64(_) => ColData::I64(Vec::new()),
            ColData::U64(_) => ColData::U64(Vec::new()),
            ColData::F64(_) => ColData::F64(Vec::new()),
            ColData::F32(_) => ColData::F32(Vec::new()),
            ColData::Str(..) => ColData::Str(Vec::new(), Strs::default()),
            ColData::List(..) => ColData::List(vec![0], Box::default()),
        };
        (0..n).for_each(|_| head.missing());
        head.append(std::mem::take(self));
        *self = head;
    }

    /// Value of row `i`.
    pub fn val(&self, i: usize) -> Val<'_> {
        match self {
            ColData::Unset(_) => Val::Na,
            ColData::Bool(v) => if v[i] == BOOL_NA { Val::Na } else { Val::Bool(v[i] == 1) },
            ColData::I64(v) => if v[i] == I64_NA { Val::Na } else { Val::I64(v[i]) },
            ColData::U64(v) => if v[i] == U64_NA { Val::Na } else { Val::U64(v[i]) },
            ColData::F64(v) => if v[i].to_bits() == F64_NA { Val::Na } else { Val::F64(v[i]) },
            ColData::F32(v) => if v[i].to_bits() == F32_NA { Val::Na } else { Val::F32(v[i]) },
            ColData::Str(v, d) => if v[i] == CODE_NA { Val::Na } else { Val::Str(d.get(v[i])) },
            ColData::List(off, c) => Val::List((off[i] as usize..off[i + 1] as usize).map(|k| c.val(k)).collect()),
        }
    }
}

/// One column of a table: its name, the format of its cells and its values.
#[derive(Clone, Debug)]
pub struct Column {
    pub name: String,
    pub fmt: Fmt,
    pub data: ColData,
}
