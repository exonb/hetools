//! JSON with the names of serde_json (`from_str`, `from_slice`, `from_value`, `to_value`, `to_string`, `to_vec`, `Value`, `Map`,
//! `json!`). No serde.
//!
//! Typed reading and writing go through [`FromJson`] / [`ToJson`], written by `#[derive(Json)]` for named-field structs (a missing
//! key takes the field of `Self::default()`; `#[rec("key")]`, `#[rec(skip)]`, `#[rec(required)]`, container `#[rec(strict)]`) and
//! unit enums (by variant name). Errors name the key path (`jobs.2.pid: expected an integer, got "x"`).
//!
//! Objects keep the order of their keys. Integers keep their 64 bits; a float that is not finite is written as null.
mod parse;
mod typed;
mod value;

extern crate self as he_json;

pub use he_rec_derive::Json;
pub use typed::{FromJson, Key, ToJson};
pub use value::{Index, Map, Number, Value};

use std::fmt;

#[derive(Clone, Debug)]
pub struct Error {
    /// key path, outermost first
    path: Vec<String>,
    msg: String,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(msg: impl fmt::Display) -> Error {
        Error { path: Vec::new(), msg: msg.to_string() }
    }
    pub fn expected(what: &str, v: &Value) -> Error {
        let got = match v {
            Value::Array(_) => "a list".into(),
            Value::Object(_) => "an object".into(),
            v => v.to_string(),
        };
        Error::new(format_args!("expected {what}, got {got}"))
    }
    /// the same error seen from the container that holds the value under `k`
    pub fn under(mut self, k: impl fmt::Display) -> Error {
        self.path.insert(0, k.to_string());
        self
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.path.is_empty() {
            write!(f, "{}: ", self.path.join("."))?;
        }
        f.write_str(&self.msg)
    }
}

impl std::error::Error for Error {}

impl From<Error> for std::io::Error {
    fn from(e: Error) -> Self {
        std::io::Error::new(std::io::ErrorKind::InvalidData, e)
    }
}

pub fn from_str<T: FromJson>(s: &str) -> Result<T> {
    T::from_json(parse::parse(s)?)
}

pub fn from_slice<T: FromJson>(b: &[u8]) -> Result<T> {
    from_str(std::str::from_utf8(b).map_err(Error::new)?)
}

pub fn from_value<T: FromJson>(v: Value) -> Result<T> {
    T::from_json(v)
}

pub fn to_value<T: ToJson + ?Sized>(v: &T) -> Value {
    v.to_json()
}

pub fn to_string<T: ToJson + ?Sized>(v: &T) -> String {
    let mut s = String::new();
    v.write_json(&mut s);
    s
}

/// indented by two spaces
pub fn to_string_pretty<T: ToJson + ?Sized>(v: &T) -> String {
    let mut s = String::new();
    v.to_json().write_pretty(&mut s, 0);
    s
}

pub fn to_vec<T: ToJson + ?Sized>(v: &T) -> Vec<u8> {
    to_string(v).into_bytes()
}

/// `json!({"a": 1, "b": [x, null], (key): {"c": y.len()}})`: values are any expression that is [`ToJson`] (taken by reference).
#[macro_export]
macro_rules! json {
    (null) => { $crate::Value::Null };
    ([]) => { $crate::Value::Array(::std::vec::Vec::new()) };
    ({}) => { $crate::Value::Object($crate::Map::new()) };
    ([ $($t:tt)+ ]) => {{ let mut a = ::std::vec::Vec::<$crate::Value>::new(); $crate::__json_list!(a $($t)+); $crate::Value::Array(a) }};
    ({ $($t:tt)+ }) => {{ let mut m = $crate::Map::new(); $crate::__json_keys!(m $($t)+); $crate::Value::Object(m) }};
    ($e:expr) => { $crate::ToJson::to_json(&$e) };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __json_list {
    ($a:ident) => {};
    ($a:ident null $(, $($r:tt)*)?) => { $a.push($crate::Value::Null); $crate::__json_list!($a $($($r)*)?); };
    ($a:ident [ $($t:tt)* ] $(, $($r:tt)*)?) => { $a.push($crate::json!([ $($t)* ])); $crate::__json_list!($a $($($r)*)?); };
    ($a:ident { $($t:tt)* } $(, $($r:tt)*)?) => { $a.push($crate::json!({ $($t)* })); $crate::__json_list!($a $($($r)*)?); };
    ($a:ident $e:expr $(, $($r:tt)*)?) => { $a.push($crate::ToJson::to_json(&$e)); $crate::__json_list!($a $($($r)*)?); };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __json_keys {
    ($m:ident) => {};
    ($m:ident $k:tt : null $(, $($r:tt)*)?) => { $m.insert(::std::string::String::from($k), $crate::Value::Null); $crate::__json_keys!($m $($($r)*)?); };
    ($m:ident $k:tt : [ $($t:tt)* ] $(, $($r:tt)*)?) => { $m.insert(::std::string::String::from($k), $crate::json!([ $($t)* ])); $crate::__json_keys!($m $($($r)*)?); };
    ($m:ident $k:tt : { $($t:tt)* } $(, $($r:tt)*)?) => { $m.insert(::std::string::String::from($k), $crate::json!({ $($t)* })); $crate::__json_keys!($m $($($r)*)?); };
    ($m:ident $k:tt : $e:expr $(, $($r:tt)*)?) => { $m.insert(::std::string::String::from($k), $crate::ToJson::to_json(&$e)); $crate::__json_keys!($m $($($r)*)?); };
}

/// What the generated code uses.
#[doc(hidden)]
pub mod __private {
    pub use crate::typed::{missing, name, object, strict, variant};
}

#[cfg(test)]
mod tests;
