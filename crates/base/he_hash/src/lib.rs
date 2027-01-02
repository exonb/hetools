//! `AHashMap` / `AHashSet` (the names the code used with ahash): std `HashMap` / `HashSet` with a fixed Fx-style hasher (the
//! word-at-a-time multiply of rustc's FxHasher, finished by a mixing step so that every bit of the result depends on the input).
//! No random seed: iteration order is the same on every build and platform. Not for untrusted keys (no DoS resistance).
//! [`Fp`]: a stable fingerprint (FNV-1a over tagged parts: names, numbers, file identities) for caches.
//! [`Md5`]: the MD5 of a stream, for file identities that `md5sum` can check.
//! [`sha256()`], [`sha384()`], [`blake3()`]: of whole messages; the first also of a stream.
//! [`bcrypt`]: passwords that other programs kept with it.
//! [`ShardInterner`] (feature `par`): dense ids for keys interned in parallel batches.
pub mod fp;
pub use fp::Fp;
pub mod crc32c;
pub use crc32c::crc32c;
pub mod base64;
pub use base64::{b64, unb64};
pub mod bcrypt;
pub mod blake3;
pub use blake3::blake3;
pub mod md5;
pub mod pool;
pub use md5::{md5_hex, Md5};
pub mod sha256;
pub use sha256::{hmac_sha256, pbkdf2_sha256, sha256, Sha256};
pub mod sha384;
pub use sha384::sha384;
pub use pool::{Interner, StrCol};
#[cfg(feature = "par")]
pub mod shard;
#[cfg(feature = "par")]
pub use shard::ShardInterner;

use std::borrow::Borrow;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::ops::{Deref, DerefMut};

const K: u64 = 0x517c_c1b7_2722_0a95;

#[derive(Clone, Copy, Default, Debug)]
pub struct AHasher {
    h: u64,
}

impl AHasher {
    #[inline]
    fn add(&mut self, w: u64) {
        self.h = (self.h.rotate_left(5) ^ w).wrapping_mul(K);
    }
}

impl Hasher for AHasher {
    #[inline]
    fn write(&mut self, b: &[u8]) {
        let mut c = b.chunks_exact(8);
        for w in &mut c {
            self.add(u64::from_le_bytes(w.try_into().unwrap()));
        }
        let r = c.remainder();
        if !r.is_empty() {
            let mut t = [0u8; 8];
            t[..r.len()].copy_from_slice(r);
            self.add(u64::from_le_bytes(t) ^ ((r.len() as u64) << 56));
        }
    }
    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(i as u64);
    }
    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add(i as u64);
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(i as u64);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }
    #[inline]
    fn finish(&self) -> u64 {
        // mix (murmur3 finaliser): the table uses both the high and the low bits
        let mut x = self.h;
        x ^= x >> 33;
        x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
        x ^= x >> 33;
        x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
        x ^ (x >> 33)
    }
}

pub type Build = BuildHasherDefault<AHasher>;

#[derive(Clone, Debug)]
pub struct AHashMap<K, V>(HashMap<K, V, Build>);

#[derive(Clone, Debug)]
pub struct AHashSet<T>(HashSet<T, Build>);

impl<K, V> AHashMap<K, V> {
    pub fn new() -> Self {
        AHashMap(HashMap::default())
    }
    pub fn with_capacity(n: usize) -> Self {
        AHashMap(HashMap::with_capacity_and_hasher(n, Build::default()))
    }
    pub fn into_keys(self) -> std::collections::hash_map::IntoKeys<K, V> {
        self.0.into_keys()
    }
    pub fn into_values(self) -> std::collections::hash_map::IntoValues<K, V> {
        self.0.into_values()
    }
    pub fn into_inner(self) -> HashMap<K, V, Build> {
        self.0
    }
}
impl<T> AHashSet<T> {
    pub fn new() -> Self {
        AHashSet(HashSet::default())
    }
    pub fn with_capacity(n: usize) -> Self {
        AHashSet(HashSet::with_capacity_and_hasher(n, Build::default()))
    }
}

impl<K, V> Default for AHashMap<K, V> {
    fn default() -> Self {
        Self::new()
    }
}
impl<T> Default for AHashSet<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, V> Deref for AHashMap<K, V> {
    type Target = HashMap<K, V, Build>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl<K, V> DerefMut for AHashMap<K, V> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
impl<T> Deref for AHashSet<T> {
    type Target = HashSet<T, Build>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl<T> DerefMut for AHashSet<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<K: Eq + Hash, V: PartialEq> PartialEq for AHashMap<K, V> {
    fn eq(&self, o: &Self) -> bool {
        self.0 == o.0
    }
}
impl<K: Eq + Hash, V: Eq> Eq for AHashMap<K, V> {}
impl<T: Eq + Hash> PartialEq for AHashSet<T> {
    fn eq(&self, o: &Self) -> bool {
        self.0 == o.0
    }
}
impl<T: Eq + Hash> Eq for AHashSet<T> {}

impl<K: Eq + Hash, V> FromIterator<(K, V)> for AHashMap<K, V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(it: I) -> Self {
        AHashMap(HashMap::from_iter(it))
    }
}
impl<T: Eq + Hash> FromIterator<T> for AHashSet<T> {
    fn from_iter<I: IntoIterator<Item = T>>(it: I) -> Self {
        AHashSet(HashSet::from_iter(it))
    }
}
impl<K: Eq + Hash, V> Extend<(K, V)> for AHashMap<K, V> {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, it: I) {
        self.0.extend(it)
    }
}
impl<'a, K: Eq + Hash + Copy + 'a, V: Copy + 'a> Extend<(&'a K, &'a V)> for AHashMap<K, V> {
    fn extend<I: IntoIterator<Item = (&'a K, &'a V)>>(&mut self, it: I) {
        self.0.extend(it)
    }
}
impl<T: Eq + Hash> Extend<T> for AHashSet<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, it: I) {
        self.0.extend(it)
    }
}
impl<'a, T: Eq + Hash + Copy + 'a> Extend<&'a T> for AHashSet<T> {
    fn extend<I: IntoIterator<Item = &'a T>>(&mut self, it: I) {
        self.0.extend(it)
    }
}
impl<K: Eq + Hash, V, const N: usize> From<[(K, V); N]> for AHashMap<K, V> {
    fn from(a: [(K, V); N]) -> Self {
        a.into_iter().collect()
    }
}
impl<T: Eq + Hash, const N: usize> From<[T; N]> for AHashSet<T> {
    fn from(a: [T; N]) -> Self {
        a.into_iter().collect()
    }
}

impl<K, V> IntoIterator for AHashMap<K, V> {
    type Item = (K, V);
    type IntoIter = std::collections::hash_map::IntoIter<K, V>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}
impl<'a, K, V> IntoIterator for &'a AHashMap<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = std::collections::hash_map::Iter<'a, K, V>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}
impl<'a, K, V> IntoIterator for &'a mut AHashMap<K, V> {
    type Item = (&'a K, &'a mut V);
    type IntoIter = std::collections::hash_map::IterMut<'a, K, V>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter_mut()
    }
}
impl<T> IntoIterator for AHashSet<T> {
    type Item = T;
    type IntoIter = std::collections::hash_set::IntoIter<T>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}
impl<'a, T> IntoIterator for &'a AHashSet<T> {
    type Item = &'a T;
    type IntoIter = std::collections::hash_set::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<K: Eq + Hash + Borrow<Q>, Q: Eq + Hash + ?Sized, V> std::ops::Index<&Q> for AHashMap<K, V> {
    type Output = V;
    fn index(&self, k: &Q) -> &V {
        &self.0[k]
    }
}
