//! Typed reading and writing without serde: [`FromYml`] reads a value from a `Value` (errors name the key path), [`ToYml`] writes
//! one, [`YmlKeys`] lists a struct's keys. `#[derive(Yml)]` writes the three for named-field structs and unit enums.
//!
//! Scalars: an integer reads only an integer (a decimal point or out of range is an error); a float reads integers too and
//! `.nan` / `.inf`; a string reads any scalar as written (`1.50`, `0x10`; null is the empty text). Null is also the empty list,
//! map or struct (a key written without a value, as templates do) and `None`.
use crate::parse::{Kind, Node};
use crate::value::{Index, Mapping, Number, Value, EMPTY};
use crate::{emit, parse, Error, Result};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

pub trait ToYml {
    fn to_yml(&self) -> Value;
    /// left out when written as a struct field (`None`)
    #[doc(hidden)]
    fn yml_omit(&self) -> bool {
        false
    }
}

pub trait FromYml: Sized {
    fn from_yml(v: &Value, at: &Path<'_>) -> Result<Self>;
}

/// the keys a struct reads (renamed, skipped fields left out)
pub trait YmlKeys {
    const KEYS: &'static [&'static str];
}

/// where a value sits in the document, for errors: `deg.perm`, `groups[1].name`; built on the stack while reading
#[derive(Clone, Copy, Debug)]
pub enum Path<'a> {
    Root,
    Key(&'a Path<'a>, &'a str),
    Index(&'a Path<'a>, usize),
}

impl<'a> Path<'a> {
    pub fn key<'b>(&'b self, k: &'b str) -> Path<'b> {
        Path::Key(self, k)
    }
    pub fn index(&'a self, i: usize) -> Path<'a> {
        Path::Index(self, i)
    }
    pub(crate) fn segs(&self) -> Vec<Seg> {
        let mut v = Vec::new();
        let mut p = self;
        loop {
            match p {
                Path::Root => break,
                Path::Key(up, k) => {
                    v.push(Seg::Key(k.to_string()));
                    p = up;
                }
                Path::Index(up, i) => {
                    v.push(Seg::Index(*i));
                    p = up;
                }
            }
        }
        v.reverse();
        v
    }
}

impl fmt::Display for Path<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Path::Root => Ok(()),
            Path::Key(Path::Root, k) => f.write_str(k),
            Path::Key(up, k) => write!(f, "{up}.{k}"),
            Path::Index(up, i) => write!(f, "{up}[{i}]"),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Seg {
    Key(String),
    Index(usize),
}

/// the line of the node at `path` (the key's line for a key; the deepest node found)
fn line_of(n: &Node, path: &[Seg]) -> usize {
    let (mut cur, mut line) = (n, n.line);
    for s in path {
        match (s, &cur.kind) {
            (Seg::Key(k), Kind::Map(e)) => match e.iter().find(|(kn, _)| matches!(&kn.kind, Kind::Scalar(t, _) if t == k)) {
                Some((kn, vn)) => {
                    line = kn.line;
                    cur = vn;
                }
                None => break,
            },
            (Seg::Index(i), Kind::Seq(v)) => match v.get(*i) {
                Some(x) => {
                    line = x.line;
                    cur = x;
                }
                None => break,
            },
            _ => break,
        }
    }
    line
}

pub fn from_str<T: FromYml>(s: &str) -> Result<T> {
    let v = Value::of_node(parse::parse(s)?);
    T::from_yml(&v, &Path::Root).map_err(|e| match parse::parse(s) {
        Ok(n) if e.line == 0 => {
            let l = line_of(&n, &e.path);
            e.with_line(l)
        }
        _ => e,
    })
}

/// bytes of a file (`decode`)
pub fn from_slice<T: FromYml>(b: &[u8]) -> Result<T> {
    from_str(&crate::decode(b)?)
}

pub fn from_value<T: FromYml>(v: &Value) -> Result<T> {
    T::from_yml(v, &Path::Root)
}

pub fn to_value<T: ToYml + ?Sized>(v: &T) -> Value {
    v.to_yml()
}

pub fn to_string<T: ToYml + ?Sized>(v: &T) -> Result<String> {
    emit::emit(&v.to_yml())
}

// ------------------------------------------------------------------------------------------------ errors

/// how a value is named in an error
fn got(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.text().into_owned(),
        Value::String(s) => format!("the text {s:?}"),
        Value::Sequence(_) => "a list".into(),
        Value::Mapping(_) => "a mapping".into(),
    }
}

impl Error {
    /// `<at>: expected <what>, got <v>`
    pub fn expected(at: &Path<'_>, what: &str, v: &Value) -> Error {
        Error::new(at, format_args!("expected {what}, got {}", got(v)))
    }
}

/// the text of a scalar as written (null: empty); None for a list or a mapping
pub fn scalar_text(v: &Value) -> Option<Cow<'_, str>> {
    Some(match v {
        Value::Null => Cow::Borrowed(""),
        Value::Bool(b) => Cow::Borrowed(if *b { "true" } else { "false" }),
        Value::Number(n) => n.text(),
        Value::String(s) => Cow::Borrowed(s),
        _ => return None,
    })
}

// ------------------------------------------------------------------------------------------------ for the generated code

/// the mapping of a struct (null: empty)
pub fn map<'v>(v: &'v Value, at: &Path<'_>) -> Result<&'v Mapping> {
    match v {
        Value::Mapping(m) => Ok(m),
        Value::Null => Ok(&EMPTY),
        _ => Err(Error::expected(at, "a mapping", v)),
    }
}

/// every key of `m` is one of `keys`
pub fn strict(m: &Mapping, at: &Path<'_>, keys: &[&str]) -> Result<()> {
    for k in m.keys() {
        if !keys.iter().any(|s| Index::is_key(*s, k)) {
            let t = if k.is_null() { Cow::Borrowed("null") } else { scalar_text(k).unwrap_or(Cow::Borrowed("?")) };
            return Err(Error::new(&at.key(&t), format_args!("unknown key (known: {})", keys.join(", "))));
        }
    }
    Ok(())
}

pub fn missing(at: &Path<'_>, k: &str) -> Error {
    Error::new(at, format_args!("missing required key `{k}`"))
}

/// the name of a unit variant
pub fn name<'v>(v: &'v Value, at: &Path<'_>) -> Result<Cow<'v, str>> {
    match v {
        Value::Null | Value::Sequence(_) | Value::Mapping(_) => Err(Error::expected(at, "a name", v)),
        _ => Ok(scalar_text(v).unwrap_or_default()),
    }
}

pub fn variant(at: &Path<'_>, x: &str, names: &[&str]) -> Error {
    Error::new(at, format_args!("unknown value `{x}` (one of: {})", names.join(", ")))
}

/// a struct field: `k: v`, unless `v` is left out (`None`)
pub fn put<T: ToYml + ?Sized>(m: &mut Mapping, k: &str, v: &T) {
    if !v.yml_omit() {
        m.push(Value::String(k.to_string()), v.to_yml());
    }
}

// ------------------------------------------------------------------------------------------------ impls

impl ToYml for bool {
    fn to_yml(&self) -> Value {
        Value::Bool(*self)
    }
}
impl FromYml for bool {
    fn from_yml(v: &Value, at: &Path<'_>) -> Result<bool> {
        v.as_bool().ok_or_else(|| Error::expected(at, "true or false", v))
    }
}

macro_rules! ints {
    ($($t:ty),*) => {$(
        impl ToYml for $t {
            fn to_yml(&self) -> Value {
                Value::from(*self)
            }
        }
        impl FromYml for $t {
            fn from_yml(v: &Value, at: &Path<'_>) -> Result<$t> {
                let Value::Number(n) = v else { return Err(Error::expected(at, "an integer", v)) };
                if n.is_f64() {
                    return Err(Error::expected(at, "an integer", v));
                }
                let x = match n.as_i64() {
                    Some(i) => <$t>::try_from(i).ok(),
                    None => n.as_u64().and_then(|u| <$t>::try_from(u).ok()),
                };
                x.ok_or_else(|| Error::new(at, format_args!("{} is out of range ({}..={})", n.text(), <$t>::MIN, <$t>::MAX)))
            }
        }
    )*};
}
ints!(u8, u16, u32, u64, usize, i8, i16, i32, i64, isize);

impl ToYml for f64 {
    fn to_yml(&self) -> Value {
        Value::from(*self)
    }
}
impl FromYml for f64 {
    fn from_yml(v: &Value, at: &Path<'_>) -> Result<f64> {
        v.as_f64().ok_or_else(|| Error::expected(at, "a number", v))
    }
}
impl ToYml for f32 {
    /// the shortest text of the f32 (0.1, not 0.10000000149011612)
    fn to_yml(&self) -> Value {
        let x = if self.is_finite() { self.to_string().parse::<f64>().unwrap_or(*self as f64) } else { *self as f64 };
        Value::from(x)
    }
}
impl FromYml for f32 {
    fn from_yml(v: &Value, at: &Path<'_>) -> Result<f32> {
        f64::from_yml(v, at).map(|x| x as f32)
    }
}

impl ToYml for String {
    fn to_yml(&self) -> Value {
        Value::String(self.clone())
    }
}
impl ToYml for str {
    fn to_yml(&self) -> Value {
        Value::String(self.to_string())
    }
}
impl FromYml for String {
    fn from_yml(v: &Value, at: &Path<'_>) -> Result<String> {
        scalar_text(v).map(Cow::into_owned).ok_or_else(|| Error::expected(at, "text", v))
    }
}

impl ToYml for PathBuf {
    fn to_yml(&self) -> Value {
        Value::String(self.to_string_lossy().into_owned())
    }
}
impl FromYml for PathBuf {
    fn from_yml(v: &Value, at: &Path<'_>) -> Result<PathBuf> {
        String::from_yml(v, at).map(PathBuf::from)
    }
}

impl<T: ToYml> ToYml for Option<T> {
    fn to_yml(&self) -> Value {
        self.as_ref().map_or(Value::Null, T::to_yml)
    }
    fn yml_omit(&self) -> bool {
        self.is_none()
    }
}
impl<T: FromYml> FromYml for Option<T> {
    fn from_yml(v: &Value, at: &Path<'_>) -> Result<Option<T>> {
        if v.is_null() { Ok(None) } else { T::from_yml(v, at).map(Some) }
    }
}

impl<T: ToYml + ?Sized> ToYml for Box<T> {
    fn to_yml(&self) -> Value {
        (**self).to_yml()
    }
    fn yml_omit(&self) -> bool {
        (**self).yml_omit()
    }
}
impl<T: FromYml> FromYml for Box<T> {
    fn from_yml(v: &Value, at: &Path<'_>) -> Result<Box<T>> {
        T::from_yml(v, at).map(Box::new)
    }
}

impl<T: ToYml> ToYml for [T] {
    fn to_yml(&self) -> Value {
        Value::Sequence(self.iter().map(T::to_yml).collect())
    }
}
impl<T: ToYml> ToYml for Vec<T> {
    fn to_yml(&self) -> Value {
        self[..].to_yml()
    }
}
/// the items of a list (null: none)
fn items<'v>(v: &'v Value, at: &Path<'_>) -> Result<&'v [Value]> {
    match v {
        Value::Sequence(s) => Ok(s),
        Value::Null => Ok(&[]),
        _ => Err(Error::expected(at, "a list", v)),
    }
}
impl<T: FromYml> FromYml for Vec<T> {
    fn from_yml(v: &Value, at: &Path<'_>) -> Result<Vec<T>> {
        items(v, at)?.iter().enumerate().map(|(i, x)| T::from_yml(x, &at.index(i))).collect()
    }
}

impl<T: ToYml, const N: usize> ToYml for [T; N] {
    fn to_yml(&self) -> Value {
        self[..].to_yml()
    }
}
impl<T: FromYml, const N: usize> FromYml for [T; N] {
    fn from_yml(v: &Value, at: &Path<'_>) -> Result<[T; N]> {
        let s = items(v, at)?;
        if s.len() != N {
            return Err(Error::new(at, format_args!("expected a list of {N}, got {} items", s.len())));
        }
        let x: Vec<T> = Vec::from_yml(v, at)?;
        x.try_into().map_err(|_| Error::new(at, "list length"))
    }
}

macro_rules! tuples {
    ($($n:literal: $($t:ident $i:tt),*;)*) => {$(
        impl<$($t: ToYml),*> ToYml for ($($t,)*) {
            fn to_yml(&self) -> Value {
                Value::Sequence(vec![$(self.$i.to_yml()),*])
            }
        }
        impl<$($t: FromYml),*> FromYml for ($($t,)*) {
            fn from_yml(v: &Value, at: &Path<'_>) -> Result<Self> {
                match v {
                    Value::Sequence(s) if s.len() == $n => Ok(($($t::from_yml(&s[$i], &at.index($i))?,)*)),
                    _ => Err(Error::expected(at, concat!("a list of ", $n), v)),
                }
            }
        }
    )*};
}
tuples!(2: A 0, B 1; 3: A 0, B 1, C 2;);

impl<K: ToYml, T: ToYml> ToYml for BTreeMap<K, T> {
    fn to_yml(&self) -> Value {
        let mut m = Mapping::with_capacity(self.len());
        for (k, v) in self {
            m.push(k.to_yml(), v.to_yml());
        }
        Value::Mapping(m)
    }
}
impl<K: FromYml + Ord, T: FromYml> FromYml for BTreeMap<K, T> {
    fn from_yml(v: &Value, at: &Path<'_>) -> Result<BTreeMap<K, T>> {
        map(v, at)?
            .iter()
            .map(|(k, x)| {
                let t = scalar_text(k).unwrap_or(Cow::Borrowed("?"));
                let at = at.key(&t);
                Ok((K::from_yml(k, &at)?, T::from_yml(x, &at)?))
            })
            .collect()
    }
}

impl ToYml for Value {
    fn to_yml(&self) -> Value {
        self.clone()
    }
}
impl FromYml for Value {
    fn from_yml(v: &Value, _: &Path<'_>) -> Result<Value> {
        Ok(v.clone())
    }
}
impl ToYml for Mapping {
    fn to_yml(&self) -> Value {
        Value::Mapping(self.clone())
    }
}
impl FromYml for Mapping {
    fn from_yml(v: &Value, at: &Path<'_>) -> Result<Mapping> {
        map(v, at).cloned()
    }
}
impl ToYml for Number {
    fn to_yml(&self) -> Value {
        Value::Number(self.clone())
    }
}

impl<T: ToYml + ?Sized> ToYml for &T {
    fn to_yml(&self) -> Value {
        (**self).to_yml()
    }
    fn yml_omit(&self) -> bool {
        (**self).yml_omit()
    }
}
