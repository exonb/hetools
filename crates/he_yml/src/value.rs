//! `Value` / `Mapping` / `Number`: the tree of a YAML document, with the names and methods of serde_yaml's types. Plain scalars
//! resolve as YAML 1.2 (core schema), as serde_yaml does: `~ null Null NULL` and nothing = null, `true / false` (any case form
//! True / TRUE) = bool, integers (decimal, 0x / 0o / 0b; a leading zero before digits keeps a string), floats (and .inf / .nan),
//! anything else a string.
use crate::parse::{Kind, Node, Style};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq)]
enum N {
    PosInt(u64),
    NegInt(i64),
    Float(f64),
}

/// a number; one read from text keeps its text when that differs from how it is written back (`1.50`, `0x10`, `1e5`), for a
/// string target that takes the text as written. Compared by value.
#[derive(Clone)]
pub struct Number(N, Option<Box<str>>);

impl PartialEq for Number {
    fn eq(&self, o: &Number) -> bool {
        self.0 == o.0
    }
}
impl fmt::Debug for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Number").field(&self.0).finish()
    }
}

impl Number {
    fn of(n: N, text: &str) -> Number {
        let mut x = Number(n, None);
        if x.to_string() != text {
            x.1 = Some(text.into());
        }
        x
    }
    /// the text the number was read from (as written back when it was not read from text)
    pub fn text(&self) -> std::borrow::Cow<'_, str> {
        match &self.1 {
            Some(t) => std::borrow::Cow::Borrowed(t),
            None => std::borrow::Cow::Owned(self.to_string()),
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self.0 {
            N::PosInt(u) => i64::try_from(u).ok(),
            N::NegInt(i) => Some(i),
            N::Float(_) => None,
        }
    }
    pub fn as_u64(&self) -> Option<u64> {
        match self.0 {
            N::PosInt(u) => Some(u),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        Some(match self.0 {
            N::PosInt(u) => u as f64,
            N::NegInt(i) => i as f64,
            N::Float(f) => f,
        })
    }
    pub fn is_i64(&self) -> bool {
        self.as_i64().is_some()
    }
    pub fn is_u64(&self) -> bool {
        self.as_u64().is_some()
    }
    pub fn is_f64(&self) -> bool {
        matches!(self.0, N::Float(_))
    }
}

impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            N::PosInt(u) => write!(f, "{u}"),
            N::NegInt(i) => write!(f, "{i}"),
            N::Float(x) if x.is_nan() => f.write_str(".nan"),
            N::Float(x) if x.is_infinite() => f.write_str(if x > 0.0 { ".inf" } else { "-.inf" }),
            N::Float(x) => f.write_str(&float_text(x)),
        }
    }
}

macro_rules! number_from {
    ($($t:ty => $e:expr),*) => {$(impl From<$t> for Number { fn from(v: $t) -> Number { #[allow(clippy::redundant_closure_call)] Number(($e)(v), None) } })*};
}
number_from!(
    u64 => N::PosInt, u32 => |v: u32| N::PosInt(v as u64), usize => |v: usize| N::PosInt(v as u64), u8 => |v: u8| N::PosInt(v as u64), u16 => |v: u16| N::PosInt(v as u64),
    isize => |v: isize| if v < 0 { N::NegInt(v as i64) } else { N::PosInt(v as u64) },
    i64 => |v: i64| if v < 0 { N::NegInt(v) } else { N::PosInt(v as u64) }, i32 => |v: i32| if v < 0 { N::NegInt(v as i64) } else { N::PosInt(v as u64) },
    i16 => |v: i16| if v < 0 { N::NegInt(v as i64) } else { N::PosInt(v as u64) }, i8 => |v: i8| if v < 0 { N::NegInt(v as i64) } else { N::PosInt(v as u64) },
    f64 => N::Float, f32 => |v: f32| N::Float(v as f64)
);

/// a finite float as its shortest text that reads back to the same value (std formatting), always marked as a float: `1.0`,
/// `0.25`, exponent form outside 1e-5 .. 1e16 (`1e-7`, `2.5e20`)
fn float_text(x: f64) -> String {
    let a = x.abs();
    if a != 0.0 && !(1e-5..1e16).contains(&a) {
        return format!("{x:e}");
    }
    let s = format!("{x}");
    if s.contains('.') { s } else { s + ".0" }
}

pub type Sequence = Vec<Value>;

#[derive(Clone, Debug, PartialEq, Default)]
pub enum Value {
    #[default]
    Null,
    Bool(bool),
    Number(Number),
    String(String),
    Sequence(Sequence),
    Mapping(Mapping),
}

/// an ordered map (insertion order kept), keys any value
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Mapping {
    m: Vec<(Value, Value)>,
}

/// what a value or a mapping can be indexed with: a key (str, String, Value) or, for a list, a position
pub trait Index {
    fn index_into<'v>(&self, v: &'v Value) -> Option<&'v Value>;
    fn index_into_mut<'v>(&self, v: &'v mut Value) -> Option<&'v mut Value>;
    fn is_key(&self, k: &Value) -> bool;
}
impl Index for usize {
    fn index_into<'v>(&self, v: &'v Value) -> Option<&'v Value> {
        v.as_sequence().and_then(|s| s.get(*self))
    }
    fn index_into_mut<'v>(&self, v: &'v mut Value) -> Option<&'v mut Value> {
        v.as_sequence_mut().and_then(|s| s.get_mut(*self))
    }
    fn is_key(&self, k: &Value) -> bool {
        matches!(k, Value::Number(n) if n.as_u64() == Some(*self as u64))
    }
}
impl Index for str {
    fn index_into<'v>(&self, v: &'v Value) -> Option<&'v Value> {
        v.as_mapping().and_then(|m| m.get(self))
    }
    fn index_into_mut<'v>(&self, v: &'v mut Value) -> Option<&'v mut Value> {
        v.as_mapping_mut().and_then(|m| m.get_mut(self))
    }
    /// a name matches a scalar key written as that text (`null:`, `true:`, `1:` are names too)
    fn is_key(&self, k: &Value) -> bool {
        match k {
            Value::String(s) => s == self,
            Value::Null => self == "null" || self == "~",
            Value::Bool(b) => self == if *b { "true" } else { "false" },
            Value::Number(n) => n.text() == self,
            _ => false,
        }
    }
}
impl Index for String {
    fn index_into<'v>(&self, v: &'v Value) -> Option<&'v Value> {
        self.as_str().index_into(v)
    }
    fn index_into_mut<'v>(&self, v: &'v mut Value) -> Option<&'v mut Value> {
        self.as_str().index_into_mut(v)
    }
    fn is_key(&self, k: &Value) -> bool {
        self.as_str().is_key(k)
    }
}
impl Index for Value {
    fn index_into<'v>(&self, v: &'v Value) -> Option<&'v Value> {
        match v {
            Value::Mapping(m) => m.get(self),
            Value::Sequence(s) => self.as_u64().and_then(|i| s.get(i as usize)),
            _ => None,
        }
    }
    fn index_into_mut<'v>(&self, v: &'v mut Value) -> Option<&'v mut Value> {
        match v {
            Value::Mapping(m) => m.get_mut(self),
            Value::Sequence(s) => self.as_u64().and_then(move |i| s.get_mut(i as usize)),
            _ => None,
        }
    }
    fn is_key(&self, k: &Value) -> bool {
        self == k
    }
}
impl<T: Index + ?Sized> Index for &T {
    fn index_into<'v>(&self, v: &'v Value) -> Option<&'v Value> {
        (**self).index_into(v)
    }
    fn index_into_mut<'v>(&self, v: &'v mut Value) -> Option<&'v mut Value> {
        (**self).index_into_mut(v)
    }
    fn is_key(&self, k: &Value) -> bool {
        (**self).is_key(k)
    }
}

impl Mapping {
    pub fn new() -> Mapping {
        Mapping::default()
    }
    pub fn with_capacity(n: usize) -> Mapping {
        Mapping { m: Vec::with_capacity(n) }
    }
    /// set `k` (in place when present); the old value
    pub fn insert(&mut self, k: Value, v: Value) -> Option<Value> {
        match self.m.iter_mut().find(|(x, _)| *x == k) {
            Some(e) => Some(std::mem::replace(&mut e.1, v)),
            None => {
                self.m.push((k, v));
                None
            }
        }
    }
    pub fn get<I: Index>(&self, k: I) -> Option<&Value> {
        self.m.iter().find(|(x, _)| k.is_key(x)).map(|e| &e.1)
    }
    pub fn get_mut<I: Index>(&mut self, k: I) -> Option<&mut Value> {
        self.m.iter_mut().find(|(x, _)| k.is_key(x)).map(|e| &mut e.1)
    }
    pub fn contains_key<I: Index>(&self, k: I) -> bool {
        self.m.iter().any(|(x, _)| k.is_key(x))
    }
    /// remove `k` (the others keep their order)
    pub fn remove<I: Index>(&mut self, k: I) -> Option<Value> {
        let i = self.m.iter().position(|(x, _)| k.is_key(x))?;
        Some(self.m.remove(i).1)
    }
    pub fn len(&self) -> usize {
        self.m.len()
    }
    pub fn is_empty(&self) -> bool {
        self.m.is_empty()
    }
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&Value, &Value)> + ExactSizeIterator {
        self.m.iter().map(|(k, v)| (k, v))
    }
    pub fn iter_mut(&mut self) -> impl DoubleEndedIterator<Item = (&Value, &mut Value)> + ExactSizeIterator {
        self.m.iter_mut().map(|(k, v)| (&*k, v))
    }
    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &Value> + ExactSizeIterator {
        self.m.iter().map(|e| &e.0)
    }
    pub fn values(&self) -> impl DoubleEndedIterator<Item = &Value> + ExactSizeIterator {
        self.m.iter().map(|e| &e.1)
    }
    pub fn values_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut Value> + ExactSizeIterator {
        self.m.iter_mut().map(|e| &mut e.1)
    }
}

impl IntoIterator for Mapping {
    type Item = (Value, Value);
    type IntoIter = std::vec::IntoIter<(Value, Value)>;
    fn into_iter(self) -> Self::IntoIter {
        self.m.into_iter()
    }
}
impl<'a> IntoIterator for &'a Mapping {
    type Item = (&'a Value, &'a Value);
    type IntoIter = std::iter::Map<std::slice::Iter<'a, (Value, Value)>, fn(&'a (Value, Value)) -> (&'a Value, &'a Value)>;
    fn into_iter(self) -> Self::IntoIter {
        self.m.iter().map(|(k, v)| (k, v))
    }
}
impl FromIterator<(Value, Value)> for Mapping {
    fn from_iter<T: IntoIterator<Item = (Value, Value)>>(it: T) -> Mapping {
        let mut m = Mapping::new();
        m.extend(it);
        m
    }
}
impl Extend<(Value, Value)> for Mapping {
    fn extend<T: IntoIterator<Item = (Value, Value)>>(&mut self, it: T) {
        for (k, v) in it {
            self.insert(k, v);
        }
    }
}

static NULL: Value = Value::Null;

impl<I: Index> std::ops::Index<I> for Value {
    type Output = Value;
    /// the value at `i`, null when absent
    fn index(&self, i: I) -> &Value {
        i.index_into(self).unwrap_or(&NULL)
    }
}

impl Value {
    pub fn get<I: Index>(&self, i: I) -> Option<&Value> {
        i.index_into(self)
    }
    pub fn get_mut<I: Index>(&mut self, i: I) -> Option<&mut Value> {
        i.index_into_mut(self)
    }
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }
    pub fn is_bool(&self) -> bool {
        matches!(self, Value::Bool(_))
    }
    pub fn is_number(&self) -> bool {
        matches!(self, Value::Number(_))
    }
    pub fn is_string(&self) -> bool {
        matches!(self, Value::String(_))
    }
    pub fn is_sequence(&self) -> bool {
        matches!(self, Value::Sequence(_))
    }
    pub fn is_mapping(&self) -> bool {
        matches!(self, Value::Mapping(_))
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Number(n) => n.as_i64(),
            _ => None,
        }
    }
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Value::Number(n) => n.as_u64(),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Number(n) => n.as_f64(),
            _ => None,
        }
    }
    pub fn as_sequence(&self) -> Option<&Sequence> {
        match self {
            Value::Sequence(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_sequence_mut(&mut self) -> Option<&mut Sequence> {
        match self {
            Value::Sequence(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_mapping(&self) -> Option<&Mapping> {
        match self {
            Value::Mapping(m) => Some(m),
            _ => None,
        }
    }
    pub fn as_mapping_mut(&mut self) -> Option<&mut Mapping> {
        match self {
            Value::Mapping(m) => Some(m),
            _ => None,
        }
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Value {
        Value::String(s.to_string())
    }
}
impl From<String> for Value {
    fn from(s: String) -> Value {
        Value::String(s)
    }
}
impl From<bool> for Value {
    fn from(b: bool) -> Value {
        Value::Bool(b)
    }
}
impl From<Mapping> for Value {
    fn from(m: Mapping) -> Value {
        Value::Mapping(m)
    }
}
impl<T: Into<Value>> From<Vec<T>> for Value {
    fn from(v: Vec<T>) -> Value {
        Value::Sequence(v.into_iter().map(Into::into).collect())
    }
}
macro_rules! value_from_num {
    ($($t:ty),*) => {$(impl From<$t> for Value { fn from(v: $t) -> Value { Value::Number(v.into()) } })*};
}
value_from_num!(u8, u16, u32, u64, usize, i8, i16, i32, i64, isize, f32, f64);

impl PartialEq<str> for Value {
    fn eq(&self, o: &str) -> bool {
        self.as_str() == Some(o)
    }
}
impl PartialEq<&str> for Value {
    fn eq(&self, o: &&str) -> bool {
        self.as_str() == Some(*o)
    }
}

/// a leading zero followed by digits only (`007`, `-01`) is a string in YAML 1.2
fn digits_but_not_number(s: &str) -> bool {
    let s = s.strip_prefix(['-', '+']).unwrap_or(s);
    s.len() > 1 && s.starts_with('0') && s[1..].bytes().all(|b| b.is_ascii_digit())
}

fn parse_int(s: &str) -> Option<N> {
    let (neg, body) = match s.as_bytes().first()? {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    let (radix, digits) = if let Some(x) = body.strip_prefix("0x") {
        (16, x)
    } else if let Some(x) = body.strip_prefix("0o") {
        (8, x)
    } else if let Some(x) = body.strip_prefix("0b") {
        (2, x)
    } else {
        (10, body)
    };
    if digits.is_empty() || !digits.bytes().all(|b| (b as char).is_digit(radix)) {
        return None;
    }
    let u = u64::from_str_radix(digits, radix).ok()?;
    if neg {
        if u == 0 {
            return Some(N::PosInt(0));
        }
        if u > i64::MAX as u64 + 1 {
            return None;
        }
        Some(N::NegInt((u as i128).wrapping_neg() as i64))
    } else {
        Some(N::PosInt(u))
    }
}

fn parse_float(s: &str) -> Option<f64> {
    match s {
        ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" => return Some(f64::INFINITY),
        "-.inf" | "-.Inf" | "-.INF" => return Some(f64::NEG_INFINITY),
        ".nan" | ".NaN" | ".NAN" => return Some(f64::NAN),
        _ => {}
    }
    // digits, one point, an exponent: Rust's own words (inf, nan, infinity) stay strings
    if !s.bytes().any(|b| b.is_ascii_digit()) || !s.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-')) {
        return None;
    }
    s.parse::<f64>().ok()
}

/// the value of a plain scalar
pub(crate) fn resolve(s: &str) -> Value {
    match s {
        "" | "~" | "null" | "Null" | "NULL" => return Value::Null,
        "true" | "True" | "TRUE" => return Value::Bool(true),
        "false" | "False" | "FALSE" => return Value::Bool(false),
        _ => {}
    }
    if digits_but_not_number(s) {
        return Value::String(s.to_string());
    }
    if let Some(n) = parse_int(s) {
        return Value::Number(Number::of(n, s));
    }
    if let Some(f) = parse_float(s) {
        return Value::Number(Number::of(N::Float(f), s));
    }
    Value::String(s.to_string())
}

/// a plain scalar would be read as something else than this string (it needs quotes when written)
pub(crate) fn plain_is_not_string(s: &str) -> bool {
    !matches!(resolve(s), Value::String(_)) || digits_but_not_number(s)
}

impl Value {
    /// the value of a parsed node (numbers keep their text)
    pub(crate) fn of_node(n: Node) -> Value {
        match n.kind {
            Kind::Scalar(s, Style::Text) => Value::String(s),
            Kind::Scalar(s, Style::Plain) => match resolve(&s) {
                Value::String(_) => Value::String(s),
                v => v,
            },
            Kind::Seq(v) => Value::Sequence(v.into_iter().map(Value::of_node).collect()),
            Kind::Map(e) => Value::Mapping(Mapping { m: e.into_iter().map(|(k, v)| (Value::of_node(k), Value::of_node(v))).collect() }),
        }
    }
}

impl Mapping {
    /// append without looking for the key (the caller knows it is new)
    pub(crate) fn push(&mut self, k: Value, v: Value) {
        self.m.push((k, v));
    }
}

pub(crate) static EMPTY: Mapping = Mapping { m: Vec::new() };
