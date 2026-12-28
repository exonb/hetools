//! [`ShardInterner`]: every distinct key gets one dense `u32` id, keys arriving in batches that are looked up in parallel.
//! One table of millions of keys is bound by cache misses and by its rehashes, on one thread; here the keys are split by
//! hash over [`SHARDS`] tables that the he_par pool fills side by side.
//!
//! Ids are deterministic (the same batches give the same ids, whatever the thread count): the new keys of a batch get the
//! next ids shard by shard, in first-seen order inside a shard. They are dense, but not in first-seen order over the batch.
use crate::{AHashMap, Build};
use std::borrow::Borrow;
use std::hash::{BuildHasher, Hash};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

pub const SHARDS: usize = 64;
/// marks a value inserted in the running batch whose id is not given yet (it holds the index into `Shard::new`)
const NEW: u32 = 1 << 31;

struct Shard<K> {
    map: AHashMap<K, u32>,
    /// running batch: positions of keys new to the shard, first-seen order; positions waiting for a new key's id
    /// as (position, index into `new`); the shard's first new id
    new: Vec<u32>,
    fix: Vec<(u32, u32)>,
    base: u32,
}

impl<K> Default for Shard<K> {
    fn default() -> Self {
        Shard { map: AHashMap::new(), new: vec![], fix: vec![], base: 0 }
    }
}

pub struct ShardInterner<K> {
    shards: Vec<Shard<K>>,
    len: usize,
}

/// The ids of one batch: `ids[i]` for `keys[i]` (`u32::MAX` where the key is `None`); `new` holds the positions of the
/// keys first seen in this batch, in id order (ids `first..first + new.len()`, `first` = the length before the batch).
pub struct Batch {
    pub ids: Vec<u32>,
    pub new: Vec<u32>,
}

impl<K> Default for ShardInterner<K> {
    fn default() -> Self {
        ShardInterner { shards: (0..SHARDS).map(|_| Shard::default()).collect(), len: 0 }
    }
}

impl<K: Hash + Eq + Send> ShardInterner<K> {
    pub fn new() -> Self {
        Self::default()
    }
    /// distinct keys so far (the next new id)
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    /// forgets every key: ids start again at 0
    pub fn clear(&mut self) {
        self.shards.iter_mut().for_each(|s| *s = Shard::default());
        self.len = 0;
    }
    /// Interns one batch of borrowed keys (`&[u8]` for `Box<[u8]>`, `&str` for `Box<str>` ...): only a key new to the
    /// interner is made into a `K`, the batch itself needs no allocation per key. Panics past 2^31 distinct keys.
    pub fn intern<Q>(&mut self, keys: &[Option<&Q>]) -> Batch
    where
        Q: ?Sized + Hash + Eq + Sync,
        K: Borrow<Q> + for<'a> From<&'a Q>,
    {
        assert!(self.len + keys.len() < NEW as usize, "ShardInterner: too many distinct keys");
        assert!(keys.len() < u32::MAX as usize, "ShardInterner: batch too large");
        // shard from bits 40..: the tables themselves use the low bits and the top 7
        let buckets = he_par::map_pieces(keys.len(), |r| {
            let bh = Build::default();
            let mut b = vec![vec![]; SHARDS];
            for i in r {
                if let Some(k) = &keys[i] {
                    b[(bh.hash_one(k) >> 40) as usize & (SHARDS - 1)].push(i as u32);
                }
            }
            b
        });
        let key = |p: u32| keys[p as usize].unwrap();
        let ids: Vec<AtomicU32> = (0..keys.len()).map(|_| AtomicU32::new(u32::MAX)).collect();
        let mut sh: Vec<(usize, &mut Shard<K>)> = self.shards.iter_mut().enumerate().collect();
        he_par::for_each_mut(&mut sh, |(s, d)| {
            d.new.clear();
            d.fix.clear();
            for &p in buckets.iter().flat_map(|b| &b[*s]) {
                let k = key(p);
                match d.map.get(k) {
                    Some(&v) if v & NEW == 0 => ids[p as usize].store(v, Relaxed),
                    Some(&v) => d.fix.push((p, v & !NEW)),
                    None => {
                        let j = d.new.len() as u32;
                        d.map.insert(K::from(k), j | NEW);
                        d.new.push(p);
                        d.fix.push((p, j));
                    }
                }
            }
        });
        let mut base = self.len as u32;
        for (_, d) in sh.iter_mut() {
            d.base = base;
            base += d.new.len() as u32;
        }
        he_par::for_each_mut(&mut sh, |(_, d)| {
            for &(p, j) in &d.fix {
                ids[p as usize].store(d.base + j, Relaxed);
            }
            for (j, &p) in d.new.iter().enumerate() {
                *d.map.get_mut(key(p)).unwrap() = d.base + j as u32;
            }
        });
        let new: Vec<u32> = sh.iter().flat_map(|(_, d)| d.new.iter().copied()).collect();
        self.len = base as usize;
        Batch { ids: ids.into_iter().map(AtomicU32::into_inner).collect(), new }
    }
}
