//! The value tree and its text.
use std::fmt::{self, Write};

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Value {
    #[default]
    Null,
    Bool(bool),
    Number(Number),
    String(String),
    Array(Vec<Value>),
    Object(Map),
}

#[derive(Clone, Copy, Debug)]
pub struct Number(pub(crate) N);

#[derive(Clone, Copy, Debug)]
pub(crate) enum N {
    U(u64),
    /// negative
    I(i64),
    F(f64),
}

impl Number {
    pub fn as_u64(&self) -> Option<u64> {
        match self.0 {
            N::U(x) => Some(x),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self.0 {
            N::U(x) => i64::try_from(x).ok(),
            N::I(x) => Some(x),
            N::F(_) => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        Some(match self.0 {
            N::U(x) => x as f64,
            N::I(x) => x as f64,
            N::F(x) => x,
        })
    }
    pub fn is_f64(&self) -> bool {
        matches!(self.0, N::F(_))
    }
}

impl PartialEq for Number {
    fn eq(&self, o: &Number) -> bool {
        match (self.0, o.0) {
            (N::U(a), N::U(b)) => a == b,
            (N::I(a), N::I(b)) => a == b,
            (N::F(a), N::F(b)) => a == b,
            _ => false,
        }
    }
}

impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            N::U(x) => write!(f, "{x}"),
            N::I(x) => write!(f, "{x}"),
            N::F(x) if x.is_finite() => write!(f, "{x:?}"),
            N::F(_) => f.write_str("null"),
        }
    }
}

/// An object: its keys in the order they came. Looking a key up walks them (objects are small; use a map for a table).
#[derive(Clone, Debug, Default)]
pub struct Map(pub(crate) Vec<(String, Value)>);

/// the same keys with the same values, in any order
impl PartialEq for Map {
    fn eq(&self, o: &Map) -> bool {
        self.len() == o.len() && self.iter().all(|(k, v)| o.get(k) == Some(v))
    }
}

impl Map {
    pub fn new() -> Map {
        Map(Vec::new())
    }
    pub fn with_capacity(n: usize) -> Map {
        Map(Vec::with_capacity(n))
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn get(&self, k: &str) -> Option<&Value> {
        self.0.iter().find(|x| x.0 == k).map(|x| &x.1)
    }
    pub fn get_mut(&mut self, k: &str) -> Option<&mut Value> {
        self.0.iter_mut().find(|x| x.0 == k).map(|x| &mut x.1)
    }
    pub fn contains_key(&self, k: &str) -> bool {
        self.get(k).is_some()
    }
    /// the value it replaces, if any (the key keeps its place)
    pub fn insert(&mut self, k: impl Into<String>, v: Value) -> Option<Value> {
        let k = k.into();
        match self.get_mut(&k) {
            Some(x) => Some(std::mem::replace(x, v)),
            None => {
                self.0.push((k, v));
                None
            }
        }
    }
    pub fn remove(&mut self, k: &str) -> Option<Value> {
        self.0.iter().position(|x| x.0 == k).map(|i| self.0.remove(i).1)
    }
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&String, &Value)> + ExactSizeIterator {
        self.0.iter().map(|x| (&x.0, &x.1))
    }
    pub fn iter_mut(&mut self) -> impl DoubleEndedIterator<Item = (&String, &mut Value)> + ExactSizeIterator {
        self.0.iter_mut().map(|x| (&x.0, &mut x.1))
    }
    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &String> + ExactSizeIterator {
        self.0.iter().map(|x| &x.0)
    }
    pub fn values(&self) -> impl DoubleEndedIterator<Item = &Value> + ExactSizeIterator {
        self.0.iter().map(|x| &x.1)
    }
}

impl IntoIterator for Map {
    type Item = (String, Value);
    type IntoIter = std::vec::IntoIter<(String, Value)>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl<'a> IntoIterator for &'a Map {
    type Item = (&'a String, &'a Value);
    type IntoIter = std::iter::Map<std::slice::Iter<'a, (String, Value)>, fn(&'a (String, Value)) -> (&'a String, &'a Value)>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter().map(|x| (&x.0, &x.1))
    }
}

impl<K: Into<String>, V: Into<Value>> Extend<(K, V)> for Map {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, it: I) {
        it.into_iter().for_each(|(k, v)| {
            self.insert(k, v.into());
        });
    }
}

impl<K: Into<String>, V: Into<Value>> FromIterator<(K, V)> for Map {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(it: I) -> Map {
        let mut m = Map::new();
        m.extend(it);
        m
    }
}

/// what a value is indexed by: a key or a position
pub trait Index {
    fn of<'a>(&self, v: &'a Value) -> Option<&'a Value>;
    fn of_mut<'a>(&self, v: &'a mut Value) -> Option<&'a mut Value>;
    /// as `of_mut`; a missing key is made (null becomes an object), anything else that is not there panics
    fn made<'a>(&self, v: &'a mut Value) -> &'a mut Value;
}

impl Index for str {
    fn of<'a>(&self, v: &'a Value) -> Option<&'a Value> {
        v.as_object()?.get(self)
    }
    fn of_mut<'a>(&self, v: &'a mut Value) -> Option<&'a mut Value> {
        v.as_object_mut()?.get_mut(self)
    }
    fn made<'a>(&self, v: &'a mut Value) -> &'a mut Value {
        if v.is_null() {
            *v = Value::Object(Map::new());
        }
        let Value::Object(m) = v else { panic!("he_json: key {self:?} of a value that is not an object") };
        let i = m.0.iter().position(|x| x.0 == self).unwrap_or_else(|| {
            m.0.push((self.to_string(), Value::Null));
            m.0.len() - 1
        });
        &mut m.0[i].1
    }
}

impl Index for String {
    fn of<'a>(&self, v: &'a Value) -> Option<&'a Value> {
        self.as_str().of(v)
    }
    fn of_mut<'a>(&self, v: &'a mut Value) -> Option<&'a mut Value> {
        self.as_str().of_mut(v)
    }
    fn made<'a>(&self, v: &'a mut Value) -> &'a mut Value {
        self.as_str().made(v)
    }
}

impl Index for usize {
    fn of<'a>(&self, v: &'a Value) -> Option<&'a Value> {
        v.as_array()?.get(*self)
    }
    fn of_mut<'a>(&self, v: &'a mut Value) -> Option<&'a mut Value> {
        v.as_array_mut()?.get_mut(*self)
    }
    fn made<'a>(&self, v: &'a mut Value) -> &'a mut Value {
        self.of_mut(v).unwrap_or_else(|| panic!("he_json: no item {self}"))
    }
}

impl<T: Index + ?Sized> Index for &T {
    fn of<'a>(&self, v: &'a Value) -> Option<&'a Value> {
        (**self).of(v)
    }
    fn of_mut<'a>(&self, v: &'a mut Value) -> Option<&'a mut Value> {
        (**self).of_mut(v)
    }
    fn made<'a>(&self, v: &'a mut Value) -> &'a mut Value {
        (**self).made(v)
    }
}

static NULL: Value = Value::Null;

/// null where there is nothing
impl<I: Index> std::ops::Index<I> for Value {
    type Output = Value;
    fn index(&self, i: I) -> &Value {
        i.of(self).unwrap_or(&NULL)
    }
}

impl<I: Index> std::ops::IndexMut<I> for Value {
    fn index_mut(&mut self, i: I) -> &mut Value {
        i.made(self)
    }
}

impl Value {
    pub fn get<I: Index>(&self, i: I) -> Option<&Value> {
        i.of(self)
    }
    pub fn get_mut<I: Index>(&mut self, i: I) -> Option<&mut Value> {
        i.of_mut(self)
    }
    /// the value, null left in its place
    pub fn take(&mut self) -> Value {
        std::mem::take(self)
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
    pub fn is_array(&self) -> bool {
        matches!(self, Value::Array(_))
    }
    pub fn is_object(&self) -> bool {
        matches!(self, Value::Object(_))
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(x) => Some(*x),
            _ => None,
        }
    }
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Value::Number(x) => x.as_u64(),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Number(x) => x.as_i64(),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Number(x) => x.as_f64(),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(x) => Some(x),
            _ => None,
        }
    }
    pub fn as_array(&self) -> Option<&Vec<Value>> {
        match self {
            Value::Array(x) => Some(x),
            _ => None,
        }
    }
    pub fn as_array_mut(&mut self) -> Option<&mut Vec<Value>> {
        match self {
            Value::Array(x) => Some(x),
            _ => None,
        }
    }
    pub fn as_object(&self) -> Option<&Map> {
        match self {
            Value::Object(x) => Some(x),
            _ => None,
        }
    }
    pub fn as_object_mut(&mut self) -> Option<&mut Map> {
        match self {
            Value::Object(x) => Some(x),
            _ => None,
        }
    }

    pub(crate) fn write(&self, s: &mut String) {
        match self {
            Value::Null => s.push_str("null"),
            Value::Bool(x) => s.push_str(if *x { "true" } else { "false" }),
            Value::Number(x) => _ = write!(s, "{x}"),
            Value::String(x) => quote(x, s),
            Value::Array(a) => {
                s.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        s.push(',');
                    }
                    x.write(s);
                }
                s.push(']');
            }
            Value::Object(m) => {
                s.push('{');
                for (i, (k, x)) in m.iter().enumerate() {
                    if i > 0 {
                        s.push(',');
                    }
                    quote(k, s);
                    s.push(':');
                    x.write(s);
                }
                s.push('}');
            }
        }
    }

    pub(crate) fn write_pretty(&self, s: &mut String, deep: usize) {
        let line = |s: &mut String, d: usize| {
            s.push('\n');
            (0..d).for_each(|_| s.push_str("  "));
        };
        match self {
            Value::Array(a) if !a.is_empty() => {
                for (i, x) in a.iter().enumerate() {
                    s.push(if i > 0 { ',' } else { '[' });
                    line(s, deep + 1);
                    x.write_pretty(s, deep + 1);
                }
                line(s, deep);
                s.push(']');
            }
            Value::Object(m) if !m.is_empty() => {
                for (i, (k, x)) in m.iter().enumerate() {
                    s.push(if i > 0 { ',' } else { '{' });
                    line(s, deep + 1);
                    quote(k, s);
                    s.push_str(": ");
                    x.write_pretty(s, deep + 1);
                }
                line(s, deep);
                s.push('}');
            }
            v => v.write(s),
        }
    }
}

/// `x` as a JSON string
pub(crate) fn quote(x: &str, s: &mut String) {
    s.reserve(x.len() + 2);
    s.push('"');
    let mut from = 0;
    for (i, b) in x.bytes().enumerate() {
        if b >= 0x20 && b != b'"' && b != b'\\' {
            continue;
        }
        s.push_str(&x[from..i]);
        from = i + 1;
        match b {
            b'"' => s.push_str("\\\""),
            b'\\' => s.push_str("\\\\"),
            b'\n' => s.push_str("\\n"),
            b'\r' => s.push_str("\\r"),
            b'\t' => s.push_str("\\t"),
            b => _ = write!(s, "\\u{b:04x}"),
        }
    }
    s.push_str(&x[from..]);
    s.push('"');
}

/// one line of JSON
impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = String::new();
        self.write(&mut s);
        f.write_str(&s)
    }
}

impl From<Map> for Value {
    fn from(m: Map) -> Value {
        Value::Object(m)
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
    fn from(x: bool) -> Value {
        Value::Bool(x)
    }
}
impl<T: Into<Value>> From<Vec<T>> for Value {
    fn from(a: Vec<T>) -> Value {
        a.into_iter().collect()
    }
}
impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(a: Option<T>) -> Value {
        a.map_or(Value::Null, Into::into)
    }
}
impl<T: Into<Value>> FromIterator<T> for Value {
    fn from_iter<I: IntoIterator<Item = T>>(it: I) -> Value {
        Value::Array(it.into_iter().map(Into::into).collect())
    }
}

macro_rules! nums {
    ($($t:ty)*) => {$(
        impl From<$t> for Value {
            fn from(x: $t) -> Value {
                crate::ToJson::to_json(&x)
            }
        }
        impl PartialEq<$t> for Value {
            fn eq(&self, x: &$t) -> bool {
                *self == Value::from(*x)
            }
        }
    )*};
}
nums!(u8 u16 u32 u64 usize i8 i16 i32 i64 isize f32 f64);

impl PartialEq<str> for Value {
    fn eq(&self, x: &str) -> bool {
        self.as_str() == Some(x)
    }
}
impl PartialEq<&str> for Value {
    fn eq(&self, x: &&str) -> bool {
        self.as_str() == Some(x)
    }
}
impl PartialEq<String> for Value {
    fn eq(&self, x: &String) -> bool {
        self.as_str() == Some(x)
    }
}
impl PartialEq<bool> for Value {
    fn eq(&self, x: &bool) -> bool {
        self.as_bool() == Some(*x)
    }
}
