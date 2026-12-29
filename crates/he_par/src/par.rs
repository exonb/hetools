//! Data-parallel work on the pool: `scope` (tasks borrowing from the caller), `map`, `fold`, `join`. The caller runs queued tasks
//! while it waits, so nesting them inside pool tasks neither blocks a thread nor adds one.
use crate::types::*;
use std::marker::PhantomData;
use std::ops::Range;
use std::panic::resume_unwind;

/// Waits for the scope's tasks also when the caller's closure panics (they may borrow what the unwinding frees).
struct WaitOnDrop<'a>(&'a Group);

impl Drop for WaitOnDrop<'_> {
    fn drop(&mut self) {
        let g = self.0;
        g.pool().help_until(|| g.idle());
    }
}

impl<'s> Scope<'s> {
    /// Queue `f`, which may borrow anything that outlives the scope.
    pub fn spawn(&self, f: impl FnOnce() + Send + 's) {
        let b: Box<dyn FnOnce() + Send + 's> = Box::new(f);
        // SAFETY: `Pool::scope` returns (or unwinds) only after every task of the group has run, so nothing `f` borrows is freed
        // while it may still run.
        let b: Box<dyn FnOnce() + Send + 'static> = unsafe { std::mem::transmute(b) };
        self.group.spawn(JOIN, "join", b);
    }
    /// Queue every task of `fs` at once (one lock and one wake-up round: the pieces of a parallel loop).
    pub fn spawn_all<F: FnOnce() + Send + 's>(&self, fs: impl IntoIterator<Item = F>) {
        let bs = fs.into_iter().map(|f| {
            let b: Box<dyn FnOnce() + Send + 's> = Box::new(f);
            // SAFETY: as `spawn`: the scope returns only after every task of the group has run
            let b: Box<dyn FnOnce() + Send + 'static> = unsafe { std::mem::transmute(b) };
            b
        });
        self.group.spawn_many(JOIN, "join", bs);
    }
    /// Queue `f` in `lane`, recorded under `tag`; `f` gets the scope, to queue more tasks (the steps of a graph that follow it).
    pub fn spawn_in(&self, lane: Lane, tag: &'static str, f: impl FnOnce(&Scope<'s>) + Send + 's) {
        let g = self.group.clone();
        let b: Box<dyn FnOnce() + Send + 's> = Box::new(move || f(&Scope { group: g, _life: PhantomData }));
        // SAFETY: as `spawn`: the scope returns only after every task of the group, and every task they queued, has run
        let b: Box<dyn FnOnce() + Send + 'static> = unsafe { std::mem::transmute(b) };
        self.group.spawn(lane, tag, b);
    }
    /// `spawn_in` once `amount` of `budget` is free; `f` holds the share and gives it back by dropping it. The task counts in the
    /// scope while it waits for its share.
    pub fn spawn_with(&self, lane: Lane, tag: &'static str, budget: &Budget, amount: u64, f: impl FnOnce(&Scope<'s>, Grant) + Send + 's) {
        let g = self.group.clone();
        let b: Box<dyn FnOnce(Grant) + Send + 's> = Box::new(move |gr| f(&Scope { group: g, _life: PhantomData }, gr));
        // SAFETY: as `spawn`: `Group::spawn_with` counts the task in the group from now, so the scope waits for it, granted or not
        let b: Box<dyn FnOnce(Grant) + Send + 'static> = unsafe { std::mem::transmute(b) };
        self.group.spawn_with(lane, tag, budget, amount, b);
    }
}

impl Pool {
    /// Run `f` with a scope for tasks that borrow from the caller; return once all of them have run (raising a panic of one).
    pub fn scope<'s, R>(&self, f: impl FnOnce(&Scope<'s>) -> R) -> R {
        let s = Scope { group: self.group(), _life: PhantomData };
        let r = {
            let _w = WaitOnDrop(&s.group);
            f(&s)
        };
        if let Some(p) = s.group.0.panic.lock().unwrap().take() {
            resume_unwind(p);
        }
        r
    }
    /// `0..n` cut into about four pieces per thread (one piece without threads), in order.
    pub fn ranges(&self, n: usize) -> Vec<Range<usize>> {
        let parts = (self.width() * 4).max(1).min(n.max(1));
        let size = n.div_ceil(parts).max(1);
        (0..n).step_by(size).map(|a| a..(a + size).min(n)).collect()
    }
    /// `f(0) .. f(k - 1)` on the pool, in no order: one runner task per thread (at most `k`), each taking the next index from a
    /// shared counter until none is left; the caller takes indices as well, also a thread outside the pool (its work goes on at once
    /// while the runners may wait behind long tasks). The indices are handed out without the queue: a loop of many short pieces
    /// costs one queued task per thread, not one per piece. The call returns once every
    /// index is done, not once every runner has run: a runner that a thread takes up late, when the indices are gone, costs the
    /// caller nothing (with work smaller than the pool, the threads that arrive in time do it all).
    pub fn claim(&self, k: usize, f: impl Fn(usize) + Sync) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        if k <= 1 || self.width() <= 1 {
            return (0..k).for_each(f);
        }
        struct St {
            next: AtomicUsize,
            done: AtomicUsize,
            panic: std::sync::Mutex<Option<Box<dyn std::any::Any + Send>>>,
        }
        let st = std::sync::Arc::new(St { next: AtomicUsize::new(0), done: AtomicUsize::new(0), panic: std::sync::Mutex::new(None) });
        let fr: &(dyn Fn(usize) + Sync) = &f;
        // SAFETY: `f` is called only for an index a runner has claimed (< k), and this call returns only once all k of them are
        // done (`done` == k, counted after each call returns, also on a panic); a runner that runs later claims nothing and touches
        // only the shared counters it owns a share of.
        let fp: &'static (dyn Fn(usize) + Sync) = unsafe { std::mem::transmute(fr) };
        // a runner that a waiting thread took up (`pool::helping`) does one index, then queues a new runner for the rest and gives
        // the thread back: else the thread stays in this loop until every index is claimed, and what it waits for waits as long
        fn run(st: &std::sync::Arc<St>, k: usize, f: &'static (dyn Fn(usize) + Sync), g: &Group, yields: bool) {
            loop {
                let i = st.next.fetch_add(1, Ordering::Relaxed);
                if i >= k {
                    break;
                }
                if let Err(p) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(i))) {
                    st.panic.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(p);
                }
                if st.done.fetch_add(1, Ordering::AcqRel) + 1 == k {
                    g.pool().wake();
                }
                if yields && crate::pool::helping() && st.next.load(Ordering::Relaxed) < k {
                    let (st, g2) = (st.clone(), g.clone());
                    g.spawn(JOIN, "claim", move || run(&st, k, f, &g2, true));
                    break;
                }
            }
        }
        let inline = self.me().is_some();
        let runners = k.min(self.width()) - usize::from(inline);
        let g = self.group();
        g.spawn_many(
            JOIN,
            "claim",
            (0..runners).map(|_| {
                let (st, g2) = (st.clone(), g.clone());
                move || run(&st, k, fp, &g2, true)
            }),
        );
        run(&st, k, fp, &g, false);
        self.help_until(|| st.done.load(Ordering::Acquire) == k);
        let panicked = st.panic.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(p) = panicked {
            resume_unwind(p);
        }
    }
    /// `f` on every piece of `0..n` (`ranges`).
    pub fn pieces(&self, n: usize, f: impl Fn(Range<usize>) + Sync) {
        let rs = self.ranges(n);
        self.claim(rs.len(), |i| f(rs[i].clone()));
    }
    /// `f(0) .. f(n - 1)` in order, computed in pieces on the pool, each written in its place of the output.
    pub fn map_range<R: Send>(&self, n: usize, f: impl Fn(usize) -> R + Sync) -> Vec<R> {
        match crate::iter::fill::<R, std::convert::Infallible>(self, n, |r, w| {
            r.for_each(|i| w.put(f(i)));
            Ok(())
        }) {
            Ok(v) => v,
            Err(e) => match e {},
        }
    }
    /// `f` of every item, in order.
    pub fn map<T: Sync, R: Send>(&self, items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
        self.map_range(items.len(), |i| f(&items[i]))
    }
    /// `f` of every piece of `0..n` (`ranges`), in order: for work that keeps a buffer through its piece.
    pub fn map_pieces<R: Send>(&self, n: usize, f: impl Fn(Range<usize>) -> R + Sync) -> Vec<R> {
        let rs = self.ranges(n);
        if rs.len() <= 1 {
            return rs.into_iter().map(f).collect();
        }
        let outs: Vec<std::sync::Mutex<Option<R>>> = rs.iter().map(|_| std::sync::Mutex::new(None)).collect();
        self.claim(rs.len(), |i| *outs[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(f(rs[i].clone())));
        outs.into_iter().map(|o| o.into_inner().unwrap_or_else(|e| e.into_inner()).expect("piece ran")).collect()
    }
    /// Fold `0..n`: each piece from `init()` with `f`, the pieces joined in order with `merge`.
    pub fn fold<A: Send>(&self, n: usize, init: impl Fn() -> A + Sync, f: impl Fn(&mut A, usize) + Sync, merge: impl Fn(A, A) -> A) -> A {
        self.map_pieces(n, |r| {
            let mut a = init();
            r.for_each(|i| f(&mut a, i));
            a
        })
        .into_iter()
        .reduce(merge)
        .unwrap_or_else(init)
    }
    /// `f` on every item, in place.
    pub fn for_each_mut<T: Send>(&self, items: &mut [T], f: impl Fn(&mut T) + Sync) {
        let rs = self.ranges(items.len());
        if rs.len() <= 1 {
            return items.iter_mut().for_each(f);
        }
        let mut rest: &mut [T] = items;
        let parts: Vec<std::sync::Mutex<Option<&mut [T]>>> = rs
            .into_iter()
            .map(|r| {
                let (a, b) = std::mem::take(&mut rest).split_at_mut(r.len());
                rest = b;
                std::sync::Mutex::new(Some(a))
            })
            .collect();
        self.claim(parts.len(), |i| {
            if let Some(a) = parts[i].lock().unwrap_or_else(|e| e.into_inner()).take() {
                a.iter_mut().for_each(&f);
            }
        });
    }
    /// `f` on every index of `0..n`.
    pub fn for_range(&self, n: usize, f: impl Fn(usize) + Sync) {
        self.map_pieces(n, |r| r.for_each(&f));
    }
    /// Sort in place on the pool, without copies: the median is put in its place (`select_nth_unstable_by`, in place), the halves
    /// on either side are sorted as two tasks, down to pieces of about a quarter thread's share, which are sorted alone. Not stable.
    pub fn sort_unstable_by<T: Send>(&self, v: &mut [T], cmp: impl Fn(&T, &T) -> std::cmp::Ordering + Sync) {
        fn go<T: Send, F: Fn(&T, &T) -> std::cmp::Ordering + Sync>(p: &Pool, v: &mut [T], cmp: &F, min: usize) {
            if v.len() <= min {
                return v.sort_unstable_by(cmp);
            }
            let mid = v.len() / 2;
            v.select_nth_unstable_by(mid, cmp);
            let (a, b) = v.split_at_mut(mid);
            p.join(|| go(p, a, cmp, min), || go(p, &mut b[1..], cmp, min));
        }
        let min = (v.len() / (self.width() * 4).max(1)).max(1 << 12);
        go(self, v, &cmp, min)
    }
    pub fn sort_unstable<T: Send + Ord>(&self, v: &mut [T]) {
        self.sort_unstable_by(v, |a, b| a.cmp(b))
    }
    pub fn sort_unstable_by_key<T: Send, K: Ord>(&self, v: &mut [T], key: impl Fn(&T) -> K + Sync) {
        self.sort_unstable_by(v, |a, b| key(a).cmp(&key(b)))
    }
    /// Stable sort on the pool: pieces sorted stably side by side (`slice::sort_by`), then merged pairwise, round by round, between
    /// `v` and one buffer of `v.len()` items (a stable merge needs one; the items are moved bitwise, never cloned). Each merge is cut
    /// at split points into independent pieces, so every round runs on all threads. If `cmp` panics, `v` keeps every item once.
    pub fn sort_by<T: Send>(&self, v: &mut [T], cmp: impl Fn(&T, &T) -> std::cmp::Ordering + Sync) {
        let n = v.len();
        let grain = (n / (self.width() * 4).max(1)).max(1 << 12);
        if n <= grain {
            return v.sort_by(cmp);
        }
        let cmp = &cmp;
        self.scope(|s| {
            for c in v.chunks_mut(grain) {
                s.spawn(move || c.sort_by(cmp));
            }
        });
        let mut buf: Vec<T> = Vec::with_capacity(n);
        let (vp, bp) = (Out(v.as_mut_ptr()), Out(buf.as_mut_ptr()));
        let (mut run, mut in_v) = (grain, true);
        while run < n {
            let (src, dst) = if in_v { (vp, bp) } else { (bp, vp) };
            let mut tasks = Vec::new();
            for a in (0..n).step_by(2 * run) {
                let (m, e) = ((a + run).min(n), (a + 2 * run).min(n));
                merge_cuts((a, m), (m, e), a, src, cmp, grain, &mut tasks);
            }
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.scope(|s| {
                    for (x, y, at) in tasks {
                        // SAFETY: the pieces read disjoint runs of `src` and write disjoint parts of `dst`
                        s.spawn(move || unsafe { merge_into(src, x, y, dst, at, cmp) });
                    }
                })
            }));
            if let Err(p) = r {
                if !in_v {
                    // SAFETY: `src` (the buffer) holds every item once; `v` was being overwritten
                    unsafe { std::ptr::copy_nonoverlapping(bp.0, vp.0, n) };
                }
                resume_unwind(p);
            }
            in_v = !in_v;
            run *= 2;
        }
        if !in_v {
            // SAFETY: the buffer holds the sorted items; `v` takes them back, the buffer is freed without dropping any
            unsafe { std::ptr::copy_nonoverlapping(bp.0, vp.0, n) };
        }
    }
    pub fn sort_by_key<T: Send, K: Ord>(&self, v: &mut [T], key: impl Fn(&T) -> K + Sync) {
        self.sort_by(v, |a, b| key(a).cmp(&key(b)))
    }
    /// `f` of every item, taking them, in order.
    pub fn map_owned<T: Send, R: Send>(&self, items: Vec<T>, f: impl Fn(T) -> R + Sync) -> Vec<R> {
        let mut slots: Vec<Option<T>> = items.into_iter().map(Some).collect();
        let mut out: Vec<Option<R>> = (0..slots.len()).map(|_| None).collect();
        let f = &f;
        let mut pairs: Vec<(&mut Option<T>, &mut Option<R>)> = slots.iter_mut().zip(out.iter_mut()).collect();
        self.for_each_mut(&mut pairs, |(t, r)| **r = Some(f(t.take().unwrap())));
        drop(pairs);
        out.into_iter().map(|r| r.unwrap()).collect()
    }
    /// Fold the items: each piece from `init()` with `f`, the pieces joined in order with `merge`.
    pub fn fold_items<T: Sync, A: Send>(&self, items: &[T], init: impl Fn() -> A + Sync, f: impl Fn(A, &T) -> A + Sync, merge: impl Fn(A, A) -> A) -> A {
        self.map_pieces(items.len(), |r| items[r].iter().fold(init(), &f)).into_iter().reduce(merge).unwrap_or_else(init)
    }
    /// `a` on the pool and `b` here, both results.
    pub fn join<A: Send, B>(&self, a: impl FnOnce() -> A + Send, b: impl FnOnce() -> B) -> (A, B) {
        let mut ra: Option<A> = None;
        let rb = self.scope(|s| {
            let ra = &mut ra;
            s.spawn(move || *ra = Some(a()));
            b()
        });
        (ra.expect("join: task ran"), rb)
    }
}

/// The pieces of merging the sorted runs `x` and `y` of `src` into `dst` at `at`: cut at the middle of the longer run, the other run
/// split where its items stop being less (`x` first among equals), until a piece has at most `grain` items.
fn merge_cuts<T, F: Fn(&T, &T) -> std::cmp::Ordering>(
    x: (usize, usize),
    y: (usize, usize),
    at: usize,
    src: Out<T>,
    cmp: &F,
    grain: usize,
    tasks: &mut Vec<((usize, usize), (usize, usize), usize)>,
) {
    let (nx, ny) = (x.1 - x.0, y.1 - y.0);
    if nx + ny <= grain || nx == 0 || ny == 0 {
        return tasks.push((x, y, at));
    }
    // SAFETY: the runs lie inside `src` and hold valid items
    let item = |i: usize| unsafe { &*src.0.add(i) };
    let (xm, ym) = if nx >= ny {
        let xm = x.0 + nx / 2;
        let p = item(xm);
        (xm, first(y, |j| !cmp(item(j), p).is_lt()))
    } else {
        let ym = y.0 + ny / 2;
        let p = item(ym);
        (first(x, |i| cmp(item(i), p).is_gt()), ym)
    };
    merge_cuts((x.0, xm), (y.0, ym), at, src, cmp, grain, tasks);
    merge_cuts((xm, x.1), (ym, y.1), at + (xm - x.0) + (ym - y.0), src, cmp, grain, tasks);
}

/// The first index of `r` where `yes` holds (`yes` false then true along `r`), or `r.1`.
fn first(r: (usize, usize), yes: impl Fn(usize) -> bool) -> usize {
    let (mut lo, mut hi) = r;
    while lo < hi {
        let m = lo + (hi - lo) / 2;
        if yes(m) {
            hi = m;
        } else {
            lo = m + 1;
        }
    }
    lo
}

/// Merge the sorted runs `x`, `y` of `src` into `dst` from `at`, stably, moving the items bitwise.
///
/// # Safety
/// The runs and the output are in bounds; no other piece touches them.
unsafe fn merge_into<T, F: Fn(&T, &T) -> std::cmp::Ordering>(src: Out<T>, x: (usize, usize), y: (usize, usize), dst: Out<T>, at: usize, cmp: &F) {
    let (mut i, mut j, mut o) = (x.0, y.0, at);
    while i < x.1 && j < y.1 {
        let k = if cmp(&*src.0.add(j), &*src.0.add(i)).is_lt() {
            j += 1;
            j - 1
        } else {
            i += 1;
            i - 1
        };
        std::ptr::copy_nonoverlapping(src.0.add(k), dst.0.add(o), 1);
        o += 1;
    }
    std::ptr::copy_nonoverlapping(src.0.add(i), dst.0.add(o), x.1 - i);
    std::ptr::copy_nonoverlapping(src.0.add(j), dst.0.add(o + x.1 - i), y.1 - j);
}
