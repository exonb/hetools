//! Parallel pipelines on the process's pool: a source over base indices `0..n`, adapters, and a terminal that runs the pipeline in
//! pieces of the base indices.
//!
//! * sources: `v.par()`, `v.par_mut()`, `v.par_chunks(k)`, `v.par_chunks_mut(k)` on slices and vectors (`ParSlice`); `into_par()`
//!   on a range of integers, a vector (its items moved out, the vector not copied) or `&Vec`; the free functions `par`, `par_mut`,
//!   `range`, `chunks`, `chunks_mut`.
//! * adapters: `map`, `map_init`, `cloned`, `copied`, `zip`, `enumerate`, `filter`, `filter_map`, `flat_map`, `flatten`.
//! * terminals: `collect` (a `Vec`, `Result<Vec, E>`, hash / B-tree maps and sets), `collect_into`, `for_each`, `fold`, `reduce`,
//!   `sum`, `count`, `min_by`, `max_by`, `any`, `all`, `unzip`.
//!
//! An exact pipeline gives one item per base index (a source, `map`, `map_init`, `cloned`, `zip`, `enumerate` of exact ones): it
//! collects in place, the output allocated once and every piece writing its items in their place. Others (`filter`, `filter_map`,
//! `flat_map`, `flatten`) collect each piece on its own and join the pieces once. A failed collect or a panic frees what was
//! written.
use crate::types::*;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{BuildHasher, Hash};
use std::ops::Range as R;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};

/// A pipeline over the base indices `0..base()`.
pub trait Par: Sized + Sync {
    type Item;
    /// one item per base index, in order
    const EXACT: bool;
    fn base(&self) -> usize;
    /// the item of base index `i` (exact pipelines only)
    fn get(&self, i: usize) -> Self::Item;
    /// the items of the base indices `r`, in order
    fn feed(&self, r: R<usize>, sink: &mut impl FnMut(Self::Item)) {
        r.for_each(|i| sink(self.get(i)));
    }

    fn map<F: Fn(Self::Item) -> O + Sync, O>(self, f: F) -> Map<Self, F> {
        Map { p: self, f }
    }
    /// `f(state, item)`, with one `state = init()` per piece (a scratch buffer, a workspace)
    fn map_init<S, I: Fn() -> S + Sync, F: Fn(&mut S, Self::Item) -> O + Sync, O>(self, init: I, f: F) -> MapInit<Self, I, F> {
        MapInit { p: self, init, f }
    }
    fn cloned<'a, T: Clone + 'a>(self) -> Cloned<Self>
    where
        Self: Par<Item = &'a T>,
    {
        Cloned(self)
    }
    fn copied<'a, T: Copy + 'a>(self) -> Cloned<Self>
    where
        Self: Par<Item = &'a T>,
    {
        Cloned(self)
    }
    fn flatten(self) -> Flatten<Self>
    where
        Self::Item: IntoIterator,
    {
        Flatten(self)
    }
    /// pairs with the items of `b` (both exact, of one length)
    fn zip<B: IntoPar>(self, b: B) -> Zip<Self, B::P> {
        let b = b.into_par();
        const { assert!(Self::EXACT && B::P::EXACT, "zip: both pipelines must be exact") };
        assert_eq!(self.base(), b.base(), "zip: pipelines of different lengths");
        Zip { a: self, b }
    }
    /// (index, item) of an exact pipeline
    fn enumerate(self) -> Enumerate<Self> {
        const { assert!(Self::EXACT, "enumerate: the pipeline must be exact") };
        Enumerate(self)
    }
    fn filter<F: Fn(&Self::Item) -> bool + Sync>(self, f: F) -> Filter<Self, F> {
        Filter { p: self, f }
    }
    fn filter_map<F: Fn(Self::Item) -> Option<O> + Sync, O>(self, f: F) -> FilterMap<Self, F> {
        FilterMap { p: self, f }
    }
    fn flat_map<F: Fn(Self::Item) -> I + Sync, I: IntoIterator>(self, f: F) -> FlatMap<Self, F> {
        FlatMap { p: self, f }
    }

    /// The items in order, in a collection (`Collect`): a `Vec` (in place), `Result<Vec<T>, E>` of `Result` items, a map or a set.
    fn collect<C: Collect<Self::Item>>(self) -> C {
        C::from_par(self)
    }
    /// The items in order, in one vector.
    fn collect_vec(self) -> Vec<Self::Item>
    where
        Self::Item: Send,
    {
        let mut v = Vec::new();
        self.collect_into(&mut v);
        v
    }
    /// The items in order, appended to `v` (an exact pipeline writes them in place).
    fn collect_into(self, v: &mut Vec<Self::Item>)
    where
        Self::Item: Send,
    {
        let pool = crate::global();
        if Self::EXACT {
            let r = fill_into::<Self::Item, std::convert::Infallible>(pool, self.base(), v, |r, w| {
                self.feed(r, &mut |x| w.put(x));
                Ok(())
            });
            if let Err(e) = r {
                match e {}
            }
        } else {
            join_pieces(
                v,
                pool.map_pieces(self.base(), |r| {
                    let mut v = Vec::new();
                    self.feed(r, &mut |x| v.push(x));
                    v
                }),
            )
        }
    }
    /// The pairs split into two vectors.
    fn unzip<A: Send, B: Send>(self) -> (Vec<A>, Vec<B>)
    where
        Self: Par<Item = (A, B)>,
    {
        let n = self.base();
        let (mut a, mut b) = (Vec::with_capacity(if Self::EXACT { n } else { 0 }), Vec::with_capacity(if Self::EXACT { n } else { 0 }));
        for (x, y) in self.collect_vec() {
            a.push(x);
            b.push(y);
        }
        (a, b)
    }
    /// The `Ok` items in order, or the first error (by position); what was collected is freed then.
    fn try_collect_vec<T: Send, E: Send>(self) -> Result<Vec<T>, E>
    where
        Self: Par<Item = Result<T, E>>,
    {
        let pool = crate::global();
        let take = |r: R<usize>, put: &mut dyn FnMut(T)| -> Result<(), E> {
            let mut err: Option<E> = None;
            self.feed(r, &mut |x| {
                if err.is_none() {
                    match x {
                        Ok(t) => put(t),
                        Err(e) => err = Some(e),
                    }
                }
            });
            err.map_or(Ok(()), Err)
        };
        if Self::EXACT {
            fill::<T, E>(pool, self.base(), |r, w| take(r, &mut |t| w.put(t)))
        } else {
            let parts: Vec<Result<Vec<T>, E>> = pool.map_pieces(self.base(), |r| {
                let mut v = Vec::new();
                take(r, &mut |t| v.push(t)).map(|_| v)
            });
            let mut v = Vec::new();
            join_pieces(&mut v, parts.into_iter().collect::<Result<Vec<_>, E>>()?);
            Ok(v)
        }
    }
    fn for_each(self, f: impl Fn(Self::Item) + Sync) {
        crate::global().pieces(self.base(), |r| self.feed(r, &mut |x| f(x)));
    }
    /// Each piece folded from `init()` with `f`, the pieces joined in order with `merge`.
    fn fold<A: Send>(self, init: impl Fn() -> A + Sync, f: impl Fn(A, Self::Item) -> A + Sync, merge: impl Fn(A, A) -> A) -> A {
        crate::global()
            .map_pieces(self.base(), |r| {
                let mut a = Some(init());
                self.feed(r, &mut |x| a = Some(f(a.take().unwrap(), x)));
                a.unwrap()
            })
            .into_iter()
            .reduce(merge)
            .unwrap_or_else(init)
    }
    /// The items combined with `op` (associative), `id()` the identity.
    fn reduce(self, id: impl Fn() -> Self::Item + Sync, op: impl Fn(Self::Item, Self::Item) -> Self::Item + Sync) -> Self::Item
    where
        Self::Item: Send,
    {
        self.fold(&id, &op, &op)
    }
    fn sum<S: Send + Default + std::ops::AddAssign<Self::Item> + std::ops::Add<Output = S>>(self) -> S {
        self.fold(
            S::default,
            |mut a, x| {
                a += x;
                a
            },
            |a, b| a + b,
        )
    }
    fn count(self) -> usize {
        self.fold(|| 0, |a, _| a + 1, |a, b| a + b)
    }
    /// the least item (the first of equal ones)
    fn min_by(self, cmp: impl Fn(&Self::Item, &Self::Item) -> std::cmp::Ordering + Sync) -> Option<Self::Item>
    where
        Self::Item: Send,
    {
        let keep = |a: Option<Self::Item>, x: Self::Item| match a {
            Some(a) if cmp(&x, &a).is_ge() => Some(a),
            _ => Some(x),
        };
        self.fold(|| None, keep, |a, b| match (a, b) {
            (Some(a), Some(b)) => Some(if cmp(&b, &a).is_lt() { b } else { a }),
            (a, b) => a.or(b),
        })
    }
    /// the greatest item (the last of equal ones)
    fn max_by(self, cmp: impl Fn(&Self::Item, &Self::Item) -> std::cmp::Ordering + Sync) -> Option<Self::Item>
    where
        Self::Item: Send,
    {
        self.min_by(|a, b| cmp(b, a).then(std::cmp::Ordering::Greater))
    }
    fn any(self, f: impl Fn(&Self::Item) -> bool + Sync) -> bool {
        self.fold(|| false, |a, x| a || f(&x), |a, b| a || b)
    }
    fn all(self, f: impl Fn(&Self::Item) -> bool + Sync) -> bool {
        self.fold(|| true, |a, x| a && f(&x), |a, b| a && b)
    }
}

/// The collections a pipeline collects into.
pub trait Collect<T>: Sized {
    fn from_par<P: Par<Item = T>>(p: P) -> Self;
}

impl<T: Send> Collect<T> for Vec<T> {
    fn from_par<P: Par<Item = T>>(p: P) -> Self {
        p.collect_vec()
    }
}

impl<T: Send, E: Send> Collect<Result<T, E>> for Result<Vec<T>, E> {
    fn from_par<P: Par<Item = Result<T, E>>>(p: P) -> Self {
        p.try_collect_vec()
    }
}

impl<K: Eq + Hash + Send, V: Send, S: BuildHasher + Default> Collect<(K, V)> for HashMap<K, V, S> {
    fn from_par<P: Par<Item = (K, V)>>(p: P) -> Self {
        p.collect_vec().into_iter().collect()
    }
}

impl<K: Eq + Hash + Send, S: BuildHasher + Default> Collect<K> for HashSet<K, S> {
    fn from_par<P: Par<Item = K>>(p: P) -> Self {
        p.collect_vec().into_iter().collect()
    }
}

impl<K: Ord + Send, V: Send> Collect<(K, V)> for BTreeMap<K, V> {
    fn from_par<P: Par<Item = (K, V)>>(p: P) -> Self {
        p.collect_vec().into_iter().collect()
    }
}

impl<K: Ord + Send> Collect<K> for BTreeSet<K> {
    fn from_par<P: Par<Item = K>>(p: P) -> Self {
        p.collect_vec().into_iter().collect()
    }
}

/// Pipelines and in-place sorts on a slice (or a vector).
pub trait ParSlice<T> {
    /// the items by reference
    fn par(&self) -> Slice<'_, T>
    where
        T: Sync;
    /// the items, mutable
    fn par_mut(&mut self) -> SliceMut<'_, T>
    where
        T: Send;
    /// pieces of `size` items (the last shorter)
    fn par_chunks(&self, size: usize) -> Chunks<'_, T>
    where
        T: Sync;
    fn par_chunks_mut(&mut self, size: usize) -> ChunksMut<'_, T>
    where
        T: Send;
    /// sorted in place on the process's pool (`Pool::sort_unstable_by`)
    fn par_sort_unstable_by(&mut self, cmp: impl Fn(&T, &T) -> std::cmp::Ordering + Sync)
    where
        T: Send;
    fn par_sort_unstable_by_key<K: Ord>(&mut self, key: impl Fn(&T) -> K + Sync)
    where
        T: Send;
    fn par_sort_unstable(&mut self)
    where
        T: Send + Ord;
    /// sorted stably on the process's pool (`Pool::sort_by`, one buffer of the slice's size)
    fn par_sort_by(&mut self, cmp: impl Fn(&T, &T) -> std::cmp::Ordering + Sync)
    where
        T: Send;
    fn par_sort_by_key<K: Ord>(&mut self, key: impl Fn(&T) -> K + Sync)
    where
        T: Send;
}

impl<T> ParSlice<T> for [T] {
    fn par(&self) -> Slice<'_, T>
    where
        T: Sync,
    {
        par(self)
    }
    fn par_mut(&mut self) -> SliceMut<'_, T>
    where
        T: Send,
    {
        par_mut(self)
    }
    fn par_chunks(&self, size: usize) -> Chunks<'_, T>
    where
        T: Sync,
    {
        chunks(self, size)
    }
    fn par_chunks_mut(&mut self, size: usize) -> ChunksMut<'_, T>
    where
        T: Send,
    {
        chunks_mut(self, size)
    }
    fn par_sort_unstable_by(&mut self, cmp: impl Fn(&T, &T) -> std::cmp::Ordering + Sync)
    where
        T: Send,
    {
        crate::global().sort_unstable_by(self, cmp)
    }
    fn par_sort_unstable_by_key<K: Ord>(&mut self, key: impl Fn(&T) -> K + Sync)
    where
        T: Send,
    {
        crate::global().sort_unstable_by(self, |a, b| key(a).cmp(&key(b)))
    }
    fn par_sort_unstable(&mut self)
    where
        T: Send + Ord,
    {
        crate::global().sort_unstable_by(self, T::cmp)
    }
    fn par_sort_by(&mut self, cmp: impl Fn(&T, &T) -> std::cmp::Ordering + Sync)
    where
        T: Send,
    {
        crate::global().sort_by(self, cmp)
    }
    fn par_sort_by_key<K: Ord>(&mut self, key: impl Fn(&T) -> K + Sync)
    where
        T: Send,
    {
        crate::global().sort_by_key(self, key)
    }
}

/// An integer type a range pipeline counts in.
pub trait Idx: Copy + PartialOrd + Send + Sync {
    fn to_base(self) -> usize;
    fn from_base(i: usize) -> Self;
}

macro_rules! idx {
    ($($t:ty),*) => {$(
        impl Idx for $t {
            #[inline]
            fn to_base(self) -> usize {
                self as usize
            }
            #[inline]
            fn from_base(i: usize) -> Self {
                i as $t
            }
        }
        impl IntoPar for std::ops::Range<$t> {
            type P = Range<$t>;
            fn into_par(self) -> Range<$t> {
                let (a, b) = (self.start.to_base(), self.end.to_base());
                Range { start: a, len: if self.end > self.start { b.wrapping_sub(a) } else { 0 }, _i: std::marker::PhantomData }
            }
        }
    )*};
}
idx!(usize, u32, u64, i32, i64);

/// What a pipeline can be made of: a pipeline, a slice or a vector by reference, a vector (its items moved out), a range.
pub trait IntoPar {
    type P: Par;
    fn into_par(self) -> Self::P;
}

impl<P: Par> IntoPar for P {
    type P = P;
    fn into_par(self) -> P {
        self
    }
}

impl<'a, T: Sync> IntoPar for &'a [T] {
    type P = Slice<'a, T>;
    fn into_par(self) -> Slice<'a, T> {
        Slice(self)
    }
}

impl<'a, T: Sync> IntoPar for &'a Vec<T> {
    type P = Slice<'a, T>;
    fn into_par(self) -> Slice<'a, T> {
        Slice(self)
    }
}

impl<T: Send> IntoPar for Vec<T> {
    type P = Owned<T>;
    fn into_par(mut self) -> Owned<T> {
        let len = self.len();
        // SAFETY: the items stay in the memory; `Owned` moves each out once or drops it
        unsafe { self.set_len(0) };
        Owned { v: self, len, taken: (0..len).map(|_| AtomicBool::new(false)).collect() }
    }
}

/// The items of `s` by reference.
pub fn par<T: Sync>(s: &[T]) -> Slice<'_, T> {
    Slice(s)
}

/// The items of `s`, mutable.
pub fn par_mut<T: Send>(s: &mut [T]) -> SliceMut<'_, T> {
    SliceMut { ptr: s.as_mut_ptr(), len: s.len(), _life: std::marker::PhantomData }
}

/// The indices `0..n`.
pub fn range(n: usize) -> Range {
    Range { start: 0, len: n, _i: std::marker::PhantomData }
}

/// The pieces of `size` items of `s` (the last shorter).
pub fn chunks<T: Sync>(s: &[T], size: usize) -> Chunks<'_, T> {
    assert!(size > 0, "chunks of 0 items");
    Chunks { s, size }
}

/// The mutable pieces of `size` items of `s` (the last shorter).
pub fn chunks_mut<T: Send>(s: &mut [T], size: usize) -> ChunksMut<'_, T> {
    assert!(size > 0, "chunks of 0 items");
    ChunksMut { ptr: s.as_mut_ptr(), len: s.len(), size, _life: std::marker::PhantomData }
}

impl<'a, T: Sync> Par for Slice<'a, T> {
    type Item = &'a T;
    const EXACT: bool = true;
    fn base(&self) -> usize {
        self.0.len()
    }
    fn get(&self, i: usize) -> &'a T {
        &self.0[i]
    }
    fn feed(&self, r: R<usize>, sink: &mut impl FnMut(&'a T)) {
        self.0[r].iter().for_each(sink);
    }
}

// SAFETY: every index is handed out once (the pieces of a pipeline are disjoint), so no two threads reach one item.
unsafe impl<T: Send> Sync for SliceMut<'_, T> {}
unsafe impl<T: Send> Send for SliceMut<'_, T> {}

impl<'a, T: Send> Par for SliceMut<'a, T> {
    type Item = &'a mut T;
    const EXACT: bool = true;
    fn base(&self) -> usize {
        self.len
    }
    fn get(&self, i: usize) -> &'a mut T {
        assert!(i < self.len);
        // SAFETY: in bounds; each index is asked for once
        unsafe { &mut *self.ptr.add(i) }
    }
}

impl<I: Idx> Par for Range<I> {
    type Item = I;
    const EXACT: bool = true;
    fn base(&self) -> usize {
        self.len
    }
    fn get(&self, i: usize) -> I {
        I::from_base(self.start.wrapping_add(i))
    }
}

// SAFETY: each item is moved out once (`taken`), by one thread.
unsafe impl<T: Send> Sync for Owned<T> {}

impl<T: Send> Par for Owned<T> {
    type Item = T;
    const EXACT: bool = true;
    fn base(&self) -> usize {
        self.len
    }
    fn get(&self, i: usize) -> T {
        assert!(i < self.len && !self.taken[i].swap(true, Relaxed), "an item of a vector moved out twice");
        // SAFETY: in bounds, not moved out before
        unsafe { std::ptr::read(self.v.as_ptr().add(i)) }
    }
}

impl<T> Drop for Owned<T> {
    fn drop(&mut self) {
        for (i, t) in self.taken.iter().enumerate() {
            if !t.load(Relaxed) {
                // SAFETY: in bounds, not moved out
                unsafe { std::ptr::drop_in_place(self.v.as_mut_ptr().add(i)) };
            }
        }
    }
}

impl<'a, T: Sync> Par for Chunks<'a, T> {
    type Item = &'a [T];
    const EXACT: bool = true;
    fn base(&self) -> usize {
        self.s.len().div_ceil(self.size)
    }
    fn get(&self, i: usize) -> &'a [T] {
        &self.s[i * self.size..((i + 1) * self.size).min(self.s.len())]
    }
}

// SAFETY: as `SliceMut`: the chunks of a pipeline are disjoint and each is handed out once.
unsafe impl<T: Send> Sync for ChunksMut<'_, T> {}
unsafe impl<T: Send> Send for ChunksMut<'_, T> {}

impl<'a, T: Send> Par for ChunksMut<'a, T> {
    type Item = &'a mut [T];
    const EXACT: bool = true;
    fn base(&self) -> usize {
        self.len.div_ceil(self.size)
    }
    fn get(&self, i: usize) -> &'a mut [T] {
        let a = i * self.size;
        assert!(a < self.len);
        let n = self.size.min(self.len - a);
        // SAFETY: in bounds; the chunks are disjoint and each is asked for once
        unsafe { std::slice::from_raw_parts_mut(self.ptr.add(a), n) }
    }
}

impl<P: Par, F: Fn(P::Item) -> O + Sync, O> Par for Map<P, F> {
    type Item = O;
    const EXACT: bool = P::EXACT;
    fn base(&self) -> usize {
        self.p.base()
    }
    fn get(&self, i: usize) -> O {
        (self.f)(self.p.get(i))
    }
    fn feed(&self, r: R<usize>, sink: &mut impl FnMut(O)) {
        self.p.feed(r, &mut |x| sink((self.f)(x)));
    }
}

impl<P: Par, S, I: Fn() -> S + Sync, F: Fn(&mut S, P::Item) -> O + Sync, O> Par for MapInit<P, I, F> {
    type Item = O;
    const EXACT: bool = P::EXACT;
    fn base(&self) -> usize {
        self.p.base()
    }
    fn get(&self, i: usize) -> O {
        (self.f)(&mut (self.init)(), self.p.get(i))
    }
    fn feed(&self, r: R<usize>, sink: &mut impl FnMut(O)) {
        let mut s = (self.init)();
        self.p.feed(r, &mut |x| sink((self.f)(&mut s, x)));
    }
}

impl<'a, T: Clone + 'a, P: Par<Item = &'a T>> Par for Cloned<P> {
    type Item = T;
    const EXACT: bool = P::EXACT;
    fn base(&self) -> usize {
        self.0.base()
    }
    fn get(&self, i: usize) -> T {
        self.0.get(i).clone()
    }
    fn feed(&self, r: R<usize>, sink: &mut impl FnMut(T)) {
        self.0.feed(r, &mut |x| sink(x.clone()));
    }
}

impl<P: Par> Par for Flatten<P>
where
    P::Item: IntoIterator,
{
    type Item = <P::Item as IntoIterator>::Item;
    const EXACT: bool = false;
    fn base(&self) -> usize {
        self.0.base()
    }
    fn get(&self, _: usize) -> Self::Item {
        unreachable!("flatten: not exact")
    }
    fn feed(&self, r: R<usize>, sink: &mut impl FnMut(Self::Item)) {
        self.0.feed(r, &mut |x| x.into_iter().for_each(&mut *sink));
    }
}

impl<A: Par, B: Par> Par for Zip<A, B> {
    type Item = (A::Item, B::Item);
    const EXACT: bool = true;
    fn base(&self) -> usize {
        self.a.base()
    }
    fn get(&self, i: usize) -> Self::Item {
        (self.a.get(i), self.b.get(i))
    }
}

impl<P: Par> Par for Enumerate<P> {
    type Item = (usize, P::Item);
    const EXACT: bool = true;
    fn base(&self) -> usize {
        self.0.base()
    }
    fn get(&self, i: usize) -> Self::Item {
        (i, self.0.get(i))
    }
    fn feed(&self, r: R<usize>, sink: &mut impl FnMut(Self::Item)) {
        let mut i = r.start;
        self.0.feed(r, &mut |x| {
            sink((i, x));
            i += 1;
        });
    }
}

impl<P: Par, F: Fn(&P::Item) -> bool + Sync> Par for Filter<P, F> {
    type Item = P::Item;
    const EXACT: bool = false;
    fn base(&self) -> usize {
        self.p.base()
    }
    fn get(&self, _: usize) -> P::Item {
        unreachable!("filter: not exact")
    }
    fn feed(&self, r: R<usize>, sink: &mut impl FnMut(P::Item)) {
        self.p.feed(r, &mut |x| {
            if (self.f)(&x) {
                sink(x)
            }
        });
    }
}

impl<P: Par, F: Fn(P::Item) -> Option<O> + Sync, O> Par for FilterMap<P, F> {
    type Item = O;
    const EXACT: bool = false;
    fn base(&self) -> usize {
        self.p.base()
    }
    fn get(&self, _: usize) -> O {
        unreachable!("filter_map: not exact")
    }
    fn feed(&self, r: R<usize>, sink: &mut impl FnMut(O)) {
        self.p.feed(r, &mut |x| {
            if let Some(y) = (self.f)(x) {
                sink(y)
            }
        });
    }
}

impl<P: Par, F: Fn(P::Item) -> I + Sync, I: IntoIterator> Par for FlatMap<P, F> {
    type Item = I::Item;
    const EXACT: bool = false;
    fn base(&self) -> usize {
        self.p.base()
    }
    fn get(&self, _: usize) -> I::Item {
        unreachable!("flat_map: not exact")
    }
    fn feed(&self, r: R<usize>, sink: &mut impl FnMut(I::Item)) {
        self.p.feed(r, &mut |x| (self.f)(x).into_iter().for_each(&mut *sink));
    }
}

impl<T> Writer<T> {
    /// Write the next item of the piece.
    #[inline]
    pub fn put(&mut self, x: T) {
        assert!(self.n < self.cap, "a piece wrote more items than its indices");
        // SAFETY: inside the piece's part of the output, not written before
        unsafe {
            self.p.write(x);
            self.p = self.p.add(1);
        }
        self.n += 1;
    }
}

impl<T> Clone for Out<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Out<T> {}

// SAFETY: the pieces write disjoint parts of the output.
unsafe impl<T: Send> Sync for Out<T> {}
unsafe impl<T: Send> Send for Out<T> {}

/// An output of `n` items written in place, piece by piece: `fill(r, w)` writes the items of the indices `r` in order with `w`, or
/// stops with an error. On an error (the first by position) or a panic, every item written is dropped and the memory freed.
pub(crate) fn fill<T: Send, E: Send>(pool: &Pool, n: usize, fill: impl Fn(R<usize>, &mut Writer<T>) -> Result<(), E> + Sync) -> Result<Vec<T>, E> {
    let mut v = Vec::new();
    fill_into(pool, n, &mut v, fill).map(|_| v)
}

/// `fill`, appending the `n` items to `v` (left as it was on an error or a panic).
pub(crate) fn fill_into<T: Send, E: Send>(
    pool: &Pool,
    n: usize,
    v: &mut Vec<T>,
    fill: impl Fn(R<usize>, &mut Writer<T>) -> Result<(), E> + Sync,
) -> Result<(), E> {
    v.reserve(n);
    let at = v.len();
    let out = Out(v.spare_capacity_mut().as_mut_ptr() as *mut T);
    let out = &out;
    // (start, written, outcome) of every piece
    let done: Vec<(usize, usize, Result<Result<(), E>, Box<dyn std::any::Any + Send>>)> = pool.map_pieces(n, |r| {
        // SAFETY: r lies inside 0..n, the capacity
        let mut w = Writer { p: unsafe { out.0.add(r.start) }, cap: r.len(), n: 0 };
        let start = r.start;
        let len = r.len();
        let res = catch_unwind(AssertUnwindSafe(|| fill(r, &mut w)));
        let res = match res {
            Ok(Ok(())) if w.n != len => Err(Box::new("a piece wrote fewer items than its indices") as Box<dyn std::any::Any + Send>),
            x => x,
        };
        (start, w.n, res)
    });
    let ok = done.iter().all(|d| matches!(d.2, Ok(Ok(()))));
    if ok {
        // SAFETY: every piece wrote all its items
        unsafe { v.set_len(at + n) };
        return Ok(());
    }
    // drop what was written, then report the first error or panic
    for (start, k, _) in &done {
        // SAFETY: the first `k` items of the piece are written, none dropped yet
        unsafe { std::ptr::drop_in_place(std::slice::from_raw_parts_mut(out.0.add(*start), *k)) };
    }
    for (_, _, r) in done {
        match r {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(e),
            Err(p) => resume_unwind(p),
        }
    }
    unreachable!()
}

/// The pieces' vectors appended to `out` (each item moved once).
fn join_pieces<T>(out: &mut Vec<T>, parts: Vec<Vec<T>>) {
    out.reserve(parts.iter().map(|p| p.len()).sum());
    for p in parts {
        out.extend(p);
    }
}
