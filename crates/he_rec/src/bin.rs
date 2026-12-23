//! Binary records: little-endian fixed-width numbers (`usize` / `isize` as 8 bytes), `bool` and the `Option` tag one byte, `char`
//! as `u32`, text / lists / maps a `u64` length before their items, tuples / arrays / structs their items in order. Slices of
//! numbers are written and read in bulk.
use crate::{Error, Fix, Ints, List, Na, Num, Nums, PyBool, Result, Sci, B01};
use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{BuildHasher, Hash};
use std::rc::Rc;
use std::sync::Arc;

/// A value written as bytes (appended to `out`).
pub trait Bin {
    fn put_bin(&self, out: &mut Vec<u8>);
    /// the items of a list (numbers override it: one bulk copy)
    fn put_slice(xs: &[Self], out: &mut Vec<u8>)
    where
        Self: Sized,
    {
        for x in xs {
            x.put_bin(out);
        }
    }
}

/// A value read from bytes (advancing `b`).
pub trait FromBin: Sized {
    fn get_bin(b: &mut BinIn<'_>) -> Result<Self>;
    /// `n` items of a list
    fn get_vec(n: usize, b: &mut BinIn<'_>) -> Result<Vec<Self>> {
        let mut v = Vec::with_capacity(n.min(b.rest()));
        for _ in 0..n {
            v.push(Self::get_bin(b)?);
        }
        Ok(v)
    }
}

/// The bytes of a record being read: a cursor, and what owns the bytes when they are a mapped file (a reader of it). A value that
/// wrote itself 8-aligned ([`pad`]) can then be read back as a view of the mapping instead of a copy; the record must start
/// 8-aligned in the owner's memory.
pub struct BinIn<'a> {
    b: &'a [u8],
    at: usize,
    owner: Option<&'a (dyn Any + Send + Sync)>,
}

impl<'a> BinIn<'a> {
    pub fn new(b: &'a [u8]) -> BinIn<'a> {
        BinIn { b, at: 0, owner: None }
    }
    /// bytes owned by `owner` (e.g. an `Arc` of the reader of a mapped file)
    pub fn mapped(b: &'a [u8], owner: &'a (dyn Any + Send + Sync)) -> BinIn<'a> {
        BinIn { b, at: 0, owner: Some(owner) }
    }
    pub fn owner(&self) -> Option<&'a (dyn Any + Send + Sync)> {
        self.owner
    }
    /// bytes left
    pub fn rest(&self) -> usize {
        self.b.len() - self.at
    }
    #[inline]
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.rest() < n {
            return Err(Error::msg(format!("binary record ends early: {n} bytes wanted, {} left", self.rest())));
        }
        let h = &self.b[self.at..self.at + n];
        self.at += n;
        Ok(h)
    }
    /// skip the padding [`pad`] wrote before an aligned value
    pub fn align(&mut self, k: usize) -> Result<()> {
        let n = (k - self.at % k) % k;
        self.take(n).map(|_| ())
    }
}

/// zeros until `out` (a record from its start) is `k`-aligned: a value written after it can be viewed in place ([`BinIn`])
pub fn pad(out: &mut Vec<u8>, k: usize) {
    let n = (k - out.len() % k) % k;
    out.resize(out.len() + n, 0);
}

/// `v` as bytes
pub fn to_bin<T: Bin + ?Sized>(v: &T) -> Vec<u8> {
    let mut out = Vec::new();
    v.put_bin(&mut out);
    out
}

/// A `T` from all of `b`
pub fn from_bin<T: FromBin>(b: &[u8]) -> Result<T> {
    from_bin_in(BinIn::new(b))
}

/// A `T` from all of `b` (e.g. [`BinIn::mapped`])
pub fn from_bin_in<T: FromBin>(mut b: BinIn<'_>) -> Result<T> {
    let v = T::get_bin(&mut b)?;
    if b.rest() > 0 {
        return Err(Error::msg(format!("{} bytes left after the record", b.rest())));
    }
    Ok(v)
}

#[inline]
fn put_len(n: usize, out: &mut Vec<u8>) {
    out.extend_from_slice(&(n as u64).to_le_bytes());
}

#[inline]
fn get_len(b: &mut BinIn<'_>) -> Result<usize> {
    usize::try_from(u64::get_bin(b)?).map_err(|_| Error::msg("binary length beyond usize"))
}

// ------------------------------------------------------------------------------------------------ numbers

macro_rules! num_bin {
    ($($t:ty),*) => {$(
        impl Bin for $t {
            #[inline]
            fn put_bin(&self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.to_le_bytes());
            }
            fn put_slice(xs: &[Self], out: &mut Vec<u8>) {
                out.reserve(xs.len() * size_of::<$t>());
                for x in xs {
                    out.extend_from_slice(&x.to_le_bytes());
                }
            }
        }
        impl FromBin for $t {
            #[inline]
            fn get_bin(b: &mut BinIn<'_>) -> Result<Self> {
                let h = b.take(size_of::<$t>())?;
                Ok(<$t>::from_le_bytes(h.try_into().expect("width")))
            }
            fn get_vec(n: usize, b: &mut BinIn<'_>) -> Result<Vec<Self>> {
                let w = size_of::<$t>();
                let h = b.take(n.checked_mul(w).ok_or_else(|| Error::msg("binary length overflow"))?)?;
                Ok(h.chunks_exact(w).map(|c| <$t>::from_le_bytes(c.try_into().expect("width"))).collect())
            }
        }
    )*};
}
num_bin!(i8, i16, i32, i64, i128, u8, u16, u32, u64, u128, f32, f64);

impl Bin for usize {
    #[inline]
    fn put_bin(&self, out: &mut Vec<u8>) {
        (*self as u64).put_bin(out)
    }
}
impl FromBin for usize {
    #[inline]
    fn get_bin(b: &mut BinIn<'_>) -> Result<Self> {
        usize::try_from(u64::get_bin(b)?).map_err(|_| Error::msg("usize out of range"))
    }
}
impl Bin for isize {
    #[inline]
    fn put_bin(&self, out: &mut Vec<u8>) {
        (*self as i64).put_bin(out)
    }
}
impl FromBin for isize {
    #[inline]
    fn get_bin(b: &mut BinIn<'_>) -> Result<Self> {
        isize::try_from(i64::get_bin(b)?).map_err(|_| Error::msg("isize out of range"))
    }
}

impl Bin for bool {
    #[inline]
    fn put_bin(&self, out: &mut Vec<u8>) {
        out.push(*self as u8)
    }
}
impl FromBin for bool {
    #[inline]
    fn get_bin(b: &mut BinIn<'_>) -> Result<Self> {
        match u8::get_bin(b)? {
            0 => Ok(false),
            1 => Ok(true),
            x => Err(Error::msg(format!("bool byte {x}"))),
        }
    }
}

impl Bin for char {
    fn put_bin(&self, out: &mut Vec<u8>) {
        (*self as u32).put_bin(out)
    }
}
impl FromBin for char {
    fn get_bin(b: &mut BinIn<'_>) -> Result<Self> {
        let u = u32::get_bin(b)?;
        char::from_u32(u).ok_or_else(|| Error::msg(format!("char {u:#x}")))
    }
}

impl Bin for () {
    fn put_bin(&self, _: &mut Vec<u8>) {}
}
impl FromBin for () {
    fn get_bin(_: &mut BinIn<'_>) -> Result<Self> {
        Ok(())
    }
}

// ------------------------------------------------------------------------------------------------ text

impl Bin for str {
    fn put_bin(&self, out: &mut Vec<u8>) {
        put_len(self.len(), out);
        out.extend_from_slice(self.as_bytes());
    }
}

fn get_str<'a>(b: &mut BinIn<'a>) -> Result<&'a str> {
    let n = get_len(b)?;
    std::str::from_utf8(b.take(n)?).map_err(|_| Error::msg("binary text is not UTF-8"))
}

impl Bin for String {
    #[inline]
    fn put_bin(&self, out: &mut Vec<u8>) {
        self.as_str().put_bin(out)
    }
}

/// (`Box<str>`, `Arc<str>`, `Rc<str>` are written as their `str`)
macro_rules! text_from_bin {
    ($($t:ty),*) => {$(
        impl FromBin for $t {
            #[inline]
            fn get_bin(b: &mut BinIn<'_>) -> Result<Self> {
                get_str(b).map(<$t>::from)
            }
        }
    )*};
}
text_from_bin!(String, Box<str>, Arc<str>, Rc<str>);

/// a name of a fixed set, kept once ([`crate::intern`])
impl FromBin for &'static str {
    fn get_bin(b: &mut BinIn<'_>) -> Result<Self> {
        get_str(b).map(crate::intern)
    }
}

// ------------------------------------------------------------------------------------------------ containers

impl<T: Bin + ?Sized> Bin for &T {
    #[inline]
    fn put_bin(&self, out: &mut Vec<u8>) {
        (**self).put_bin(out)
    }
}

macro_rules! box_bin {
    ($($p:ident),*) => {$(
        impl<T: Bin + ?Sized> Bin for $p<T> {
            #[inline]
            fn put_bin(&self, out: &mut Vec<u8>) {
                (**self).put_bin(out)
            }
        }
        impl<T: FromBin> FromBin for $p<T> {
            #[inline]
            fn get_bin(b: &mut BinIn<'_>) -> Result<Self> {
                T::get_bin(b).map($p::new)
            }
        }
    )*};
}
box_bin!(Box, Arc, Rc);

impl<T: Bin> Bin for [T] {
    fn put_bin(&self, out: &mut Vec<u8>) {
        put_len(self.len(), out);
        T::put_slice(self, out);
    }
}
impl<T: Bin> Bin for Vec<T> {
    #[inline]
    fn put_bin(&self, out: &mut Vec<u8>) {
        self.as_slice().put_bin(out)
    }
}
impl<T: FromBin> FromBin for Vec<T> {
    fn get_bin(b: &mut BinIn<'_>) -> Result<Self> {
        let n = get_len(b)?;
        T::get_vec(n, b)
    }
}
impl<T: FromBin> FromBin for Box<[T]> {
    fn get_bin(b: &mut BinIn<'_>) -> Result<Self> {
        Vec::<T>::get_bin(b).map(Vec::into_boxed_slice)
    }
}

/// no length: the width is in the type
impl<T: Bin, const N: usize> Bin for [T; N] {
    fn put_bin(&self, out: &mut Vec<u8>) {
        T::put_slice(self, out)
    }
}
impl<T: FromBin, const N: usize> FromBin for [T; N] {
    fn get_bin(b: &mut BinIn<'_>) -> Result<Self> {
        let v = T::get_vec(N, b)?;
        Ok(v.try_into().unwrap_or_else(|_| unreachable!("N items read")))
    }
}

impl<T: Bin> Bin for Option<T> {
    fn put_bin(&self, out: &mut Vec<u8>) {
        match self {
            None => out.push(0),
            Some(x) => {
                out.push(1);
                x.put_bin(out);
            }
        }
    }
}
impl<T: FromBin> FromBin for Option<T> {
    fn get_bin(b: &mut BinIn<'_>) -> Result<Self> {
        match u8::get_bin(b)? {
            0 => Ok(None),
            1 => T::get_bin(b).map(Some),
            x => Err(Error::msg(format!("Option tag {x}"))),
        }
    }
}

macro_rules! tuple_bin {
    ($($t:ident $i:tt),+) => {
        impl<$($t: Bin),+> Bin for ($($t,)+) {
            fn put_bin(&self, out: &mut Vec<u8>) {
                $(self.$i.put_bin(out);)+
            }
        }
        impl<$($t: FromBin),+> FromBin for ($($t,)+) {
            fn get_bin(b: &mut BinIn<'_>) -> Result<Self> {
                Ok(($($t::get_bin(b)?,)+))
            }
        }
    };
}
tuple_bin!(A 0);
tuple_bin!(A 0, B 1);
tuple_bin!(A 0, B 1, C 2);
tuple_bin!(A 0, B 1, C 2, D 3);
tuple_bin!(A 0, B 1, C 2, D 3, E 4);
tuple_bin!(A 0, B 1, C 2, D 3, E 4, F 5);
tuple_bin!(A 0, B 1, C 2, D 3, E 4, F 5, G 6);
tuple_bin!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7);

impl<K: Bin, V: Bin, S> Bin for HashMap<K, V, S> {
    fn put_bin(&self, out: &mut Vec<u8>) {
        put_len(self.len(), out);
        for (k, v) in self {
            k.put_bin(out);
            v.put_bin(out);
        }
    }
}
impl<K: FromBin + Eq + Hash, V: FromBin, S: BuildHasher + Default> FromBin for HashMap<K, V, S> {
    fn get_bin(b: &mut BinIn<'_>) -> Result<Self> {
        let n = get_len(b)?;
        let mut m = HashMap::with_capacity_and_hasher(n.min(b.rest()), S::default());
        for _ in 0..n {
            let k = K::get_bin(b)?;
            m.insert(k, V::get_bin(b)?);
        }
        Ok(m)
    }
}

impl<K: Bin, V: Bin> Bin for BTreeMap<K, V> {
    fn put_bin(&self, out: &mut Vec<u8>) {
        put_len(self.len(), out);
        for (k, v) in self {
            k.put_bin(out);
            v.put_bin(out);
        }
    }
}
impl<K: FromBin + Ord, V: FromBin> FromBin for BTreeMap<K, V> {
    fn get_bin(b: &mut BinIn<'_>) -> Result<Self> {
        let n = get_len(b)?;
        let mut m = BTreeMap::new();
        for _ in 0..n {
            let k = K::get_bin(b)?;
            m.insert(k, V::get_bin(b)?);
        }
        Ok(m)
    }
}

impl<T: Bin, S> Bin for HashSet<T, S> {
    fn put_bin(&self, out: &mut Vec<u8>) {
        put_len(self.len(), out);
        for x in self {
            x.put_bin(out);
        }
    }
}
impl<T: FromBin + Eq + Hash, S: BuildHasher + Default> FromBin for HashSet<T, S> {
    fn get_bin(b: &mut BinIn<'_>) -> Result<Self> {
        let n = get_len(b)?;
        let mut m = HashSet::with_capacity_and_hasher(n.min(b.rest()), S::default());
        for _ in 0..n {
            m.insert(T::get_bin(b)?);
        }
        Ok(m)
    }
}

impl<T: Bin> Bin for BTreeSet<T> {
    fn put_bin(&self, out: &mut Vec<u8>) {
        put_len(self.len(), out);
        for x in self {
            x.put_bin(out);
        }
    }
}
impl<T: FromBin + Ord> FromBin for BTreeSet<T> {
    fn get_bin(b: &mut BinIn<'_>) -> Result<Self> {
        let n = get_len(b)?;
        let mut m = BTreeSet::new();
        for _ in 0..n {
            m.insert(T::get_bin(b)?);
        }
        Ok(m)
    }
}

// ------------------------------------------------------------------------------------------------ the family's cells

macro_rules! f64_cell_bin {
    ($([$($g:tt)*] $t:ty => $c:expr),*) => {$(
        impl<$($g)*> Bin for $t {
            #[inline]
            fn put_bin(&self, out: &mut Vec<u8>) {
                self.0.put_bin(out)
            }
        }
        impl<$($g)*> FromBin for $t {
            #[inline]
            fn get_bin(b: &mut BinIn<'_>) -> Result<Self> {
                f64::get_bin(b).map($c)
            }
        }
    )*};
}
f64_cell_bin!([] Num => Num, [const D: usize] Fix<D> => Fix, [const D: usize] Sci<D> => Sci);

macro_rules! newtype_bin {
    ($([$($g:tt)*] $t:ty => $c:expr, $inner:ty),*) => {$(
        impl<$($g)*> Bin for $t {
            #[inline]
            fn put_bin(&self, out: &mut Vec<u8>) {
                self.0.put_bin(out)
            }
        }
        impl<$($g)*> FromBin for $t {
            #[inline]
            fn get_bin(b: &mut BinIn<'_>) -> Result<Self> {
                <$inner>::get_bin(b).map($c)
            }
        }
    )*};
}
newtype_bin!(
    [] Nums => Nums, Vec<f64>,
    [] Ints => Ints, Vec<i64>,
    [] B01 => B01, bool,
    [] PyBool => PyBool, bool,
    [T: Bin + FromBin] List<T> => List, Vec<T>,
    [T: Bin + FromBin] Na<T> => Na, Option<T>
);
