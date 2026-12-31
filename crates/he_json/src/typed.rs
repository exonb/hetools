//! Rust values <-> JSON.
use crate::value::{quote, N};
use crate::{Error, Map, Number, Result, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

pub trait ToJson {
    fn to_json(&self) -> Value;
    fn write_json(&self, s: &mut String) {
        self.to_json().write(s)
    }
}

pub trait FromJson: Sized {
    fn from_json(v: Value) -> Result<Self>;
}

/// a map key: text in the file
pub trait Key: Sized {
    fn to_key(&self) -> String;
    fn from_key(k: String) -> Result<Self>;
}

/// what `#[derive(Json)]` calls
pub fn object(v: Value) -> Result<Map> {
    match v {
        Value::Object(m) => Ok(m),
        v => Err(Error::expected("an object", &v)),
    }
}
pub fn strict(m: &Map, keys: &[&str]) -> Result<()> {
    match m.keys().find(|k| !keys.contains(&k.as_str())) {
        Some(k) => Err(Error::new(format_args!("unknown key (known: {})", keys.join(", "))).under(k)),
        None => Ok(()),
    }
}
pub fn missing(k: &str) -> Error {
    Error::new(format_args!("missing required key `{k}`"))
}
pub fn name(v: Value) -> Result<String> {
    String::from_json(v)
}
pub fn variant(x: &str, names: &[&str]) -> Error {
    Error::new(format_args!("unknown value `{x}` (one of: {})", names.join(", ")))
}

impl ToJson for Value {
    fn to_json(&self) -> Value {
        self.clone()
    }
    fn write_json(&self, s: &mut String) {
        self.write(s)
    }
}
impl FromJson for Value {
    fn from_json(v: Value) -> Result<Value> {
        Ok(v)
    }
}
impl ToJson for Map {
    fn to_json(&self) -> Value {
        Value::Object(self.clone())
    }
}
impl FromJson for Map {
    fn from_json(v: Value) -> Result<Map> {
        object(v)
    }
}

macro_rules! ints {
    ($($t:ty)*) => {$(
        impl ToJson for $t {
            #[allow(unused_comparisons)]
            fn to_json(&self) -> Value {
                Value::Number(Number(if *self < 0 { N::I(*self as i64) } else { N::U(*self as u64) }))
            }
        }
        impl FromJson for $t {
            fn from_json(v: Value) -> Result<$t> {
                let n = match &v {
                    Value::Number(n) => match n.0 {
                        N::U(x) => <$t>::try_from(x).ok(),
                        N::I(x) => <$t>::try_from(x).ok(),
                        N::F(_) => None,
                    },
                    _ => None,
                };
                n.ok_or_else(|| Error::expected(concat!("an integer (", stringify!($t), ")"), &v))
            }
        }
        impl Key for $t {
            fn to_key(&self) -> String {
                self.to_string()
            }
            fn from_key(k: String) -> Result<$t> {
                k.parse().map_err(|_| Error::new(format_args!("the key `{k}` is not an integer")))
            }
        }
    )*};
}
ints!(u8 u16 u32 u64 usize i8 i16 i32 i64 isize);

/// null when not finite
impl ToJson for f64 {
    fn to_json(&self) -> Value {
        if self.is_finite() { Value::Number(Number(N::F(*self))) } else { Value::Null }
    }
}
impl FromJson for f64 {
    fn from_json(v: Value) -> Result<f64> {
        v.as_f64().ok_or_else(|| Error::expected("a number", &v))
    }
}
/// with the digits an f32 has (0.1, not 0.10000000149)
impl ToJson for f32 {
    fn to_json(&self) -> Value {
        self.to_string().parse::<f64>().map_or(Value::Null, |x| x.to_json())
    }
}
impl FromJson for f32 {
    fn from_json(v: Value) -> Result<f32> {
        f64::from_json(v).map(|x| x as f32)
    }
}

impl ToJson for bool {
    fn to_json(&self) -> Value {
        Value::Bool(*self)
    }
}
impl FromJson for bool {
    fn from_json(v: Value) -> Result<bool> {
        v.as_bool().ok_or_else(|| Error::expected("true or false", &v))
    }
}

impl ToJson for str {
    fn to_json(&self) -> Value {
        Value::String(self.to_string())
    }
    fn write_json(&self, s: &mut String) {
        quote(self, s)
    }
}
impl ToJson for String {
    fn to_json(&self) -> Value {
        Value::String(self.clone())
    }
    fn write_json(&self, s: &mut String) {
        quote(self, s)
    }
}
impl FromJson for String {
    fn from_json(v: Value) -> Result<String> {
        match v {
            Value::String(s) => Ok(s),
            v => Err(Error::expected("a text", &v)),
        }
    }
}
impl ToJson for char {
    fn to_json(&self) -> Value {
        Value::String(self.to_string())
    }
}
impl ToJson for Path {
    fn to_json(&self) -> Value {
        Value::String(self.to_string_lossy().into_owned())
    }
}
impl ToJson for PathBuf {
    fn to_json(&self) -> Value {
        self.as_path().to_json()
    }
}
impl FromJson for PathBuf {
    fn from_json(v: Value) -> Result<PathBuf> {
        String::from_json(v).map(PathBuf::from)
    }
}
impl ToJson for () {
    fn to_json(&self) -> Value {
        Value::Null
    }
}

macro_rules! through {
    ($([$($g:tt)*] $t:ty;)*) => {$(
        impl<$($g)*> ToJson for $t {
            fn to_json(&self) -> Value {
                (**self).to_json()
            }
            fn write_json(&self, s: &mut String) {
                (**self).write_json(s)
            }
        }
    )*};
}
through! {
    [T: ToJson + ?Sized] &T;
    [T: ToJson + ?Sized] &mut T;
    [T: ToJson + ?Sized] Box<T>;
    [T: ToJson + ?Sized] Arc<T>;
    [T: ToJson + ?Sized] Rc<T>;
    [T: ToJson + ToOwned + ?Sized] Cow<'_, T>;
}
impl<T: FromJson> FromJson for Box<T> {
    fn from_json(v: Value) -> Result<Box<T>> {
        T::from_json(v).map(Box::new)
    }
}

impl<T: ToJson> ToJson for Option<T> {
    fn to_json(&self) -> Value {
        self.as_ref().map_or(Value::Null, T::to_json)
    }
}
impl<T: FromJson> FromJson for Option<T> {
    fn from_json(v: Value) -> Result<Option<T>> {
        if v.is_null() { Ok(None) } else { T::from_json(v).map(Some) }
    }
}

fn items<T: FromJson, C: FromIterator<T>>(v: Value) -> Result<C> {
    match v {
        Value::Array(a) => a.into_iter().enumerate().map(|(i, x)| T::from_json(x).map_err(|e| e.under(i))).collect(),
        v => Err(Error::expected("a list", &v)),
    }
}

impl<T: ToJson> ToJson for [T] {
    fn to_json(&self) -> Value {
        Value::Array(self.iter().map(T::to_json).collect())
    }
}
impl<T: ToJson, const K: usize> ToJson for [T; K] {
    fn to_json(&self) -> Value {
        self.as_slice().to_json()
    }
}
impl<T: FromJson, const K: usize> FromJson for [T; K] {
    fn from_json(v: Value) -> Result<[T; K]> {
        items::<T, Vec<T>>(v)?.try_into().map_err(|a: Vec<T>| Error::new(format_args!("expected {K} items, got {}", a.len())))
    }
}

macro_rules! lists {
    ($($t:ident [$($b:tt)*])*) => {$(
        impl<T: ToJson> ToJson for $t<T> {
            fn to_json(&self) -> Value {
                Value::Array(self.iter().map(T::to_json).collect())
            }
        }
        impl<T: FromJson $($b)*> FromJson for $t<T> {
            fn from_json(v: Value) -> Result<$t<T>> {
                items(v)
            }
        }
    )*};
}
lists!(Vec [] VecDeque [] BTreeSet [+ Ord] HashSet [+ Eq + Hash]);

impl Key for String {
    fn to_key(&self) -> String {
        self.clone()
    }
    fn from_key(k: String) -> Result<String> {
        Ok(k)
    }
}
impl Key for &str {
    fn to_key(&self) -> String {
        self.to_string()
    }
    fn from_key(_: String) -> Result<Self> {
        Err(Error::new("a borrowed key is written only"))
    }
}

fn pairs<K: Key, V: FromJson, C: FromIterator<(K, V)>>(v: Value) -> Result<C> {
    object(v)?
        .into_iter()
        .map(|(k, x)| {
            let x = V::from_json(x).map_err(|e| e.under(&k))?;
            Ok((K::from_key(k)?, x))
        })
        .collect()
}
impl<K: Key, V: ToJson> ToJson for BTreeMap<K, V> {
    fn to_json(&self) -> Value {
        Value::Object(Map(self.iter().map(|(k, v)| (k.to_key(), v.to_json())).collect()))
    }
}
impl<K: Key + Ord, V: FromJson> FromJson for BTreeMap<K, V> {
    fn from_json(v: Value) -> Result<Self> {
        pairs(v)
    }
}
/// keys sorted, so that the same map gives the same text
impl<K: Key, V: ToJson> ToJson for HashMap<K, V> {
    fn to_json(&self) -> Value {
        let mut a: Vec<(String, Value)> = self.iter().map(|(k, v)| (k.to_key(), v.to_json())).collect();
        a.sort_by(|x, y| x.0.cmp(&y.0));
        Value::Object(Map(a))
    }
}
impl<K: Key + Eq + Hash, V: FromJson> FromJson for HashMap<K, V> {
    fn from_json(v: Value) -> Result<Self> {
        pairs(v)
    }
}

macro_rules! tuples {
    ($(($n:literal $($t:ident $i:tt)*))*) => {$(
        impl<$($t: ToJson),*> ToJson for ($($t,)*) {
            fn to_json(&self) -> Value {
                Value::Array(vec![$(self.$i.to_json()),*])
            }
        }
        impl<$($t: FromJson),*> FromJson for ($($t,)*) {
            fn from_json(v: Value) -> Result<Self> {
                let a: [Value; $n] = FromJson::from_json(v)?;
                let mut a = a.into_iter();
                Ok(($($t::from_json(a.next().unwrap_or_default()).map_err(|e| e.under($i))?,)*))
            }
        }
    )*};
}
tuples! { (1 A 0) (2 A 0 B 1) (3 A 0 B 1 C 2) (4 A 0 B 1 C 2 D 3) (5 A 0 B 1 C 2 D 3 E 4) (6 A 0 B 1 C 2 D 3 E 4 F 5) }
