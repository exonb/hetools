//! One fixed pool of threads for the whole process, fed by task queues.
//!
//! * The pool has `width` threads, started once; no task starts a thread. A free thread takes the first task of the lowest lane
//!   (`JOIN` before `SOURCE` before `ORDER` ... before `LOW`), so work that someone waits for goes first.
//! * Tasks never block on each other. A caller that waits (`Group::wait`, `scope`, `map`, ...) runs queued tasks meanwhile; a pool
//!   of 0 threads runs everything on that caller (the wasm build has no threads).
//! * `Serial` is a stage that must keep an order (reading a file, a consumer of numbered parts): one task at a time, on any thread,
//!   only while it has messages. `Ordered` is one that takes numbered messages in the order of their numbers, sent in any order.
//! * `Budget` hands out an amount (bytes, batches) in shares: `Group::spawn_with` queues a task only once its share is free, and the
//!   share comes back when the task drops it. The pool carries one for the process's memory (`Pool::mem`, unlimited unless set).
//!
//! * Pipelines (`iter.rs`): `par(&v).zip(&w).map(f).collect_vec()`, `range(n).filter(..).sum()`, `par_mut(&mut v).for_each(..)`; an
//!   exact pipeline (one item per index) collects in place, without a copy.
//!
//! * Stages (`stage`, `stage_low`): a name for a part of a program; the threads' time in it, its tasks' included, is summed per
//!   stage (`stages`), so parts running side by side are each measured; `stage_low` puts its tasks behind the others.
//!
//! `global()` is the process's pool: `init` sets its width and memory before the first use, else it has one thread per core.
pub mod iter;
pub mod par;
pub mod pool;
pub mod types;

pub use iter::{chunks, chunks_mut, par, par_mut, range, Collect, Idx, IntoPar, Par, ParSlice};

/// The pipeline traits: `use he_par::prelude::*;`
pub mod prelude {
    pub use crate::iter::{IntoPar, Par, ParSlice};
}

pub use pool::{available_mem, peak_rss, reset_stages, rss, stages};
pub use types::{Budget, Grant, Group, Lane, Ordered, Pool, Scope, Serial, Stat, StageOf, HIGH, JOIN, LANES, LOW, NORMAL, ORDER, SOURCE};

use std::sync::OnceLock;

static GLOBAL: OnceLock<Pool> = OnceLock::new();

/// The process's pool starts: the process computes, whatever window it has.
fn start(width: usize, mem: Option<u64>) -> Pool {
    pool::full_speed();
    Pool::new(width, mem)
}

/// threads of the process's pool when `init` was not called: one per core (none on wasm)
pub fn default_width() -> usize {
    if cfg!(target_arch = "wasm32") {
        0
    } else {
        std::thread::available_parallelism().map_or(1, |n| n.get())
    }
}

/// Set the process's pool: `width` threads (None: one per core), `mem` bytes of memory budget (None: unlimited). Only the first
/// call (or first use) counts; returns whether this one did.
pub fn init(width: Option<usize>, mem: Option<u64>) -> bool {
    let mut made = false;
    GLOBAL.get_or_init(|| {
        made = true;
        start(width.unwrap_or_else(default_width), mem)
    });
    made
}

/// The process's pool.
pub fn global() -> &'static Pool {
    GLOBAL.get_or_init(|| start(default_width(), None))
}

/// The process's pool's threads (at least 1: the share of work to plan for).
pub fn width() -> usize {
    global().width().max(1)
}
/// `Pool::map` on the process's pool.
pub fn map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    global().map(items, f)
}
/// `Pool::map_range` on the process's pool.
pub fn map_range<R: Send>(n: usize, f: impl Fn(usize) -> R + Sync) -> Vec<R> {
    global().map_range(n, f)
}
/// `Pool::map_owned` on the process's pool.
pub fn map_owned<T: Send, R: Send>(items: Vec<T>, f: impl Fn(T) -> R + Sync) -> Vec<R> {
    global().map_owned(items, f)
}
/// `Pool::map_pieces` on the process's pool.
pub fn map_pieces<R: Send>(n: usize, f: impl Fn(std::ops::Range<usize>) -> R + Sync) -> Vec<R> {
    global().map_pieces(n, f)
}
/// `Pool::fold` on the process's pool.
pub fn fold<A: Send>(n: usize, init: impl Fn() -> A + Sync, f: impl Fn(&mut A, usize) + Sync, merge: impl Fn(A, A) -> A) -> A {
    global().fold(n, init, f, merge)
}
/// `Pool::fold_items` on the process's pool.
pub fn fold_items<T: Sync, A: Send>(items: &[T], init: impl Fn() -> A + Sync, f: impl Fn(A, &T) -> A + Sync, merge: impl Fn(A, A) -> A) -> A {
    global().fold_items(items, init, f, merge)
}
/// `Pool::for_each_mut` on the process's pool.
pub fn for_each_mut<T: Send>(items: &mut [T], f: impl Fn(&mut T) + Sync) {
    global().for_each_mut(items, f)
}
/// `Pool::for_range` on the process's pool.
pub fn for_range(n: usize, f: impl Fn(usize) + Sync) {
    global().for_range(n, f)
}
/// `Pool::join` on the process's pool.
pub fn join<A: Send, B>(a: impl FnOnce() -> A + Send, b: impl FnOnce() -> B) -> (A, B) {
    global().join(a, b)
}
/// Run `f` as stage `name` of the program: this thread's time in it and the time of every task it queues (and theirs, down the
/// line) is the stage's (`stages`), whichever thread runs them; the tasks keep the lane floor of the stage around it.
pub fn stage<R>(name: &'static str, f: impl FnOnce() -> R) -> R {
    let floor = pool::current().floor;
    let _back = pool::Leave(pool::enter(StageOf { name, floor }));
    f()
}

/// `stage`, its tasks in the `LOW` lane or later: work nobody waits for soon (curves beside the main line) fills the threads the
/// other stages leave free.
pub fn stage_low<R>(name: &'static str, f: impl FnOnce() -> R) -> R {
    let _back = pool::Leave(pool::enter(StageOf { name, floor: LOW }));
    f()
}

/// `Pool::sort_unstable_by` on the process's pool.
pub fn sort_unstable_by<T: Send>(v: &mut [T], cmp: impl Fn(&T, &T) -> std::cmp::Ordering + Sync) {
    global().sort_unstable_by(v, cmp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    #[test]
    fn map_fold_join_nested_any_width() {
        for w in [0, 1, 3, 8] {
            let p = Pool::new(w, None);
            let v: Vec<u64> = (0..1000).collect();
            let sq = p.map(&v, |x| {
                // nested work inside a task: the waiting task helps
                let inner = p.map_range(10, |i| i as u64);
                x * x + inner.iter().sum::<u64>()
            });
            assert_eq!(sq, v.iter().map(|x| x * x + 45).collect::<Vec<_>>());
            assert_eq!(p.fold(1000, || 0u64, |a, i| *a += i as u64, |a, b| a + b), 499500);
            assert_eq!(p.join(|| 1, || 2), (1, 2));
            let mut big: Vec<u64> = (0..100_000u64).map(|i| (i * 7919) % 100_003).collect();
            let mut want = big.clone();
            want.sort_unstable();
            p.sort_unstable(&mut big);
            assert_eq!(big, want);
            let mut m = vec![1u32; 5000];
            p.for_each_mut(&mut m, |x| *x += 1);
            assert!(m.iter().all(|&x| x == 2));
            assert_eq!(p.map_owned(vec![String::from("a"), String::from("b")], |s| s + "!"), vec!["a!", "b!"]);
            p.stop();
        }
    }

    #[test]
    fn serial_keeps_order_and_budget_holds_back() {
        for w in [0, 2, 6] {
            let p = Pool::new(w, None);
            let g = p.group();
            let s: Serial<Vec<usize>, usize> = Serial::new(&g, ORDER, "collect", Vec::new(), |v, m| v.push(m));
            let b = Budget::new(3);
            let live = Arc::new(AtomicUsize::new(0));
            let most = Arc::new(Mutex::new(0usize));
            for i in 0..50 {
                let (s, live, most) = (s.clone(), live.clone(), most.clone());
                // each task holds one unit: never more than 3 at once
                g.spawn_with(NORMAL, "unit", &b, 1, move |grant| {
                    let n = live.fetch_add(1, Ordering::SeqCst) + 1;
                    let mut m = most.lock().unwrap();
                    *m = (*m).max(n);
                    drop(m);
                    live.fetch_sub(1, Ordering::SeqCst);
                    drop(grant);
                    let _ = i;
                    s.send(i);
                });
            }
            g.wait();
            assert!(*most.lock().unwrap() <= 3);
            let got = s.with(std::mem::take);
            let mut sorted = got.clone();
            sorted.sort_unstable();
            assert_eq!(sorted, (0..50).collect::<Vec<_>>());
            assert_eq!(b.used(), 0);
            assert!(b.peak() <= 3);
            assert!(p.report().contains("collect"));
            p.stop();
        }
    }

    #[test]
    fn pipelines() {
        let v: Vec<u64> = (0..50_000).collect();
        let w: Vec<u64> = v.iter().map(|x| x * 2).collect();
        assert_eq!(par(&v).zip(&w).map(|(a, b)| a + b).collect_vec(), v.iter().map(|x| x * 3).collect::<Vec<_>>());
        assert_eq!(range(1000).filter(|i| i % 3 == 0).map(|i| i as u64).sum::<u64>(), (0..1000u64).filter(|i| i % 3 == 0).sum::<u64>());
        assert_eq!(par(&v).enumerate().filter_map(|(i, &x)| (x % 7 == 0).then_some(i)).collect_vec().len(), v.iter().filter(|&&x| x % 7 == 0).count());
        assert_eq!(chunks(&v, 1000).flat_map(|c| c.iter().take(2).copied()).count(), 100);
        let mut m = v.clone();
        par_mut(&mut m).for_each(|x| *x += 1);
        assert_eq!(m[0], 1);
        chunks_mut(&mut m, 333).for_each(|c| c.reverse());
        assert_eq!(m[0], 333);
        assert_eq!(par(&v).max_by(|a, b| a.cmp(b)), Some(&49_999));
        assert!(par(&v).any(|&&x| x == 77) && par(&v).all(|&&x| x < 50_000));
        // a failed collect frees what it wrote (strings: a leak would show under miri / sanitizers)
        let r: Result<Vec<String>, usize> = range(10_000).map(|i| if i == 6000 { Err(i) } else { Ok(i.to_string()) }).try_collect_vec();
        assert_eq!(r, Err(6000));
        let r: Result<Vec<String>, usize> = range(10_000).map(|i| Ok(i.to_string())).try_collect_vec();
        assert_eq!(r.unwrap()[9999], "9999");
        let p = std::panic::catch_unwind(|| range(10_000).map(|i| if i == 4321 { panic!("x") } else { i.to_string() }).collect_vec());
        assert!(p.is_err());
        // zero-sized items (a map for its effects only)
        assert_eq!(range(10_000).map(|_| ()).collect_vec().len(), 10_000);
        assert_eq!(global().map_range(10_000, |_| ()).len(), 10_000);
        let mut z = vec![(); 10_000];
        global().sort_by(&mut z, |a, b| a.cmp(b));
        // method sources, owned vectors, typed ranges, generic collect
        let names: Vec<String> = (0..5000).map(|i| i.to_string()).collect();
        let lens: Vec<usize> = names.clone().into_par().map(|s| s.len()).collect();
        assert_eq!(lens.iter().sum::<usize>(), names.iter().map(|s| s.len()).sum::<usize>());
        let half: Vec<String> = names.clone().into_par().filter(|s| s.len() == 3).collect(); // the rest dropped by the pipeline
        assert_eq!(half.len(), 900);
        let m: std::collections::HashMap<u32, u32> = (0..1000u32).into_par().map(|i| (i, i * i)).collect();
        assert_eq!(m[&31], 961);
        let r: Result<Vec<u32>, String> = (5..10i64).into_par().map(|i| if i < 0 { Err("neg".into()) } else { Ok(i as u32) }).collect();
        assert_eq!(r.unwrap(), vec![5, 6, 7, 8, 9]);
        let sq: Vec<u64> = v.par().copied().map_init(Vec::new, |buf: &mut Vec<u64>, x| {
            buf.push(x);
            x * x
        }).collect();
        assert_eq!(sq[300], 90_000);
        let mut all = vec![7u64];
        names.par().map(|s| s.bytes().map(|b| b as u64)).flatten().collect_into(&mut all);
        assert_eq!(all.len(), 1 + names.iter().map(|s| s.len()).sum::<usize>());
        let (a, b): (Vec<usize>, Vec<u64>) = v.par().enumerate().map(|(i, &x)| (i, x)).unzip();
        assert_eq!((a[9], b[9]), (9, 9));
        assert_eq!(v.par().copied().reduce(|| 0, |a, b| a.max(b)), 49_999);
        let mut s: Vec<u32> = (0..200_000u32).map(|i| i.wrapping_mul(2_654_435_761) % 1000).collect();
        let mut t = s.clone();
        t.sort_unstable();
        global().sort_unstable(&mut s);
        assert_eq!(s, t);
        s.reverse();
        s.par_sort_unstable_by_key(|&x| x);
        assert_eq!(s, t);
        // stable: pairs (key, position) sorted by key keep positions ascending, at every width; Strings check no double drop
        for w in [0, 1, 3, 8] {
            let p = Pool::new(w, None);
            for n in [0, 5, 5000, 100_000] {
                let mut x: Vec<(u32, usize, String)> = (0..n).map(|i| ((i as u32).wrapping_mul(2_654_435_761) % 97, i, i.to_string())).collect();
                p.sort_by(&mut x, |a, b| a.0.cmp(&b.0));
                assert!(x.windows(2).all(|w| w[0].0 < w[1].0 || (w[0].0 == w[1].0 && w[0].1 < w[1].1)), "width {w} n {n}");
                assert!(x.iter().all(|e| e.2 == e.1.to_string()));
            }
        }
        // a panicking comparison leaves every item once
        let mut x: Vec<String> = (0..100_000).map(|i| ((i * 7919) % 100_003).to_string()).collect();
        let k = std::sync::atomic::AtomicUsize::new(0);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            global().sort_by(&mut x, |a, b| {
                if k.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 1_500_000 {
                    panic!("cmp")
                }
                a.cmp(b)
            })
        }));
        assert!(r.is_err());
        let mut y = x.clone();
        y.sort();
        y.dedup();
        assert_eq!(y.len(), 100_000);
    }

    #[test]
    fn a_panic_stops_nothing() {
        for w in [0, 3] {
            let p = Pool::new(w, None);
            let seen = Arc::new(Mutex::new(Vec::<String>::new()));
            let s2 = seen.clone();
            p.on_panic(move |tag, msg| s2.lock().unwrap().push(format!("{tag}: {msg}")));
            let g = p.group();
            let st: Serial<Vec<u32>, u32> = Serial::new(&g, ORDER, "stage", Vec::new(), |v, m| {
                assert!(m != 3, "bad message");
                v.push(m)
            });
            for i in 0..8 {
                st.send(i);
            }
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| g.wait()));
            assert!(r.is_err());
            // the stage took every other message, and takes new ones
            st.send(9);
            g.wait();
            assert_eq!(st.with(std::mem::take), vec![0, 1, 2, 4, 5, 6, 7, 9]);
            assert_eq!(p.panics(), 1);
            assert_eq!(seen.lock().unwrap().as_slice(), ["stage: bad message"]);
            // the threads are all still there
            assert_eq!(p.map_range(100, |i| i).len(), 100);
            p.stop();
        }
    }

    #[test]
    fn panic_reaches_the_waiter() {
        let p = Pool::new(2, None);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p.map_range(100, |i| if i == 57 { panic!("x") } else { i })));
        assert!(r.is_err());
        assert_eq!(p.map_range(3, |i| i), vec![0, 1, 2]);
        p.stop();
    }

    #[test]
    fn stages_split_side_by_side_work() {
        // spin for `ms` of thread time
        let spin = |ms: u64| {
            let t = std::time::Instant::now();
            let mut x = 0u64;
            while t.elapsed().as_millis() < ms as u128 {
                x = x.wrapping_add(std::hint::black_box(1));
            }
            x
        };
        let n = |name: &str| stages().iter().find(|x| x.0 == name).map_or(0.0, |x| x.1);
        let (a0, b0) = (n("st_a"), n("st_b"));
        let v: Vec<u64> = (0..16).collect();
        join(
            || stage("st_a", || map(&v, |_| spin(20))),
            || stage_low("st_b", || map(&v[..8], |_| spin(20))),
        );
        let (a, b) = (n("st_a") - a0, n("st_b") - b0);
        // 16 and 8 tasks of 20 ms each, whatever threads ran them
        assert!(a >= 0.3 && a < 0.6, "st_a {a}");
        assert!(b >= 0.15 && b < 0.35, "st_b {b}");
    }
}
