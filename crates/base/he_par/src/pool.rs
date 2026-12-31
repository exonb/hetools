//! The pool's threads, task groups, serial executors and budgets.
use crate::types::*;
use std::collections::VecDeque;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::sync::atomic::{fence, AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

/// the time now (none on wasm, which has no clock in std)
pub(crate) fn now() -> Option<Instant> {
    if cfg!(target_arch = "wasm32") {
        None
    } else {
        Some(Instant::now())
    }
}

fn ns(a: Option<Instant>, b: Option<Instant>) -> u64 {
    match (a, b) {
        (Some(a), Some(b)) => b.saturating_duration_since(a).as_nanos() as u64,
        _ => 0,
    }
}

thread_local! {
    /// the pool this thread belongs to (its address) and its slot; (0, 0) outside every pool
    static WORKER: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
    /// time of the tasks run inside the current one (ns)
    static NESTED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// the stage this thread works in now, and since when (None: asleep, or never in a stage)
    static STAGE: std::cell::Cell<(StageOf, Option<Instant>)> = std::cell::Cell::new((StageOf::default(), None));
    /// picky waits (`Pool::help_until`) this thread is inside: counted once per thread in `Shared::picky`
    static PICKY_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// tasks this thread runs while it waits for something else (`Pool::help_until`), one inside the other
    static HELP_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// this thread's record of the stages (registered in `TIMES` on first use)
    static MINE: StageTimes = {
        let t: StageTimes = Default::default();
        TIMES.lock().unwrap_or_else(|e| e.into_inner()).push(t.clone());
        t
    };
}

/// This thread runs a task while it waits for another (`help_until`): a long task should give the thread back soon (`Pool::claim`).
pub(crate) fn helping() -> bool {
    HELP_DEPTH.with(|d| d.get() > 0)
}

/// the stage records of every thread that worked in a stage
static TIMES: Mutex<Vec<StageTimes>> = Mutex::new(Vec::new());

/// Add this thread's time in its stage since the last change to the stage's record; the clock goes on from now (None: stays off).
fn flush(restart: bool) {
    let (st, since) = STAGE.with(|x| x.get());
    let t = now();
    if let Some(a) = since {
        if !st.name.is_empty() {
            let d = ns(Some(a), t);
            MINE.with(|m| {
                let mut v = m.lock().unwrap_or_else(|e| e.into_inner());
                match v.iter_mut().find(|x| x.0 == st.name) {
                    Some(x) => x.1 += d,
                    None => v.push((st.name, d)),
                }
            });
        }
    }
    STAGE.with(|x| x.set((st, if restart { t } else { None })));
}

/// Switch this thread to stage `st` (its time so far goes to the previous one); returns the previous one.
pub(crate) fn enter(st: StageOf) -> StageOf {
    flush(true);
    STAGE.with(|x| {
        let (old, since) = x.get();
        x.set((st, since));
        old
    })
}

/// This thread's stage now.
pub(crate) fn current() -> StageOf {
    STAGE.with(|x| x.get().0)
}

/// The thread waits (sleeps): its time stops counting until `resume`.
fn pause() {
    flush(false);
}

fn resume() {
    STAGE.with(|x| {
        let (st, _) = x.get();
        x.set((st, now()));
    });
}

/// Back to the previous stage when dropped (also on a panic).
pub(crate) struct Leave(pub(crate) StageOf);

impl Drop for Leave {
    fn drop(&mut self) {
        enter(self.0);
    }
}

/// The time (s) every thread spent in each stage so far, most first: work of several stages running side by side is told apart
/// (the threads' busy time, not the wall time of the stage).
pub fn stages() -> Vec<(&'static str, f64)> {
    flush(true);
    let mut out: Vec<(&'static str, u64)> = Vec::new();
    for t in TIMES.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        for (k, d) in t.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            match out.iter_mut().find(|x| x.0 == *k) {
                Some(x) => x.1 += d,
                None => out.push((k, *d)),
            }
        }
    }
    out.sort_by_key(|x| std::cmp::Reverse(x.1));
    out.into_iter().map(|(k, d)| (k, d as f64 / 1e9)).collect()
}

/// Forget the stage records so far.
pub fn reset_stages() {
    flush(true);
    for t in TIMES.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        t.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// the message of a panic payload
fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "panic".into())
}

/// how long a thread looks for a task before it parks (µs; the length of a pause instruction differs by CPU, so by the clock),
/// then rounds giving up the core before it parks
const SPIN_US: u64 = 100;
/// parked threads a batch of tasks wakes itself (`push_many`); the threads it wakes wake the others
const WAKE_FIRST: usize = 2;
const YIELDS: usize = 16;

/// `Slot::park`
pub(crate) const AWAKE: u8 = 0;
pub(crate) const IDLE: u8 = 1;
pub(crate) const HELPING: u8 = 2;
pub(crate) const PICKY: u8 = 3;
/// the highest lane a picky waiter takes
const PICKY_CAP: Lane = LOW - 1;

/// One thread's part in `Shared::picky` while it waits in a main-line stage; let go on the way out (also on a panic).
struct PickyWait<'a>(&'a AtomicUsize);

impl<'a> PickyWait<'a> {
    fn enter(n: &'a AtomicUsize) -> PickyWait<'a> {
        if PICKY_DEPTH.with(|d| d.replace(d.get() + 1)) == 0 {
            n.fetch_add(1, Ordering::SeqCst);
        }
        PickyWait(n)
    }
}

impl Drop for PickyWait<'_> {
    fn drop(&mut self) {
        if PICKY_DEPTH.with(|d| d.replace(d.get() - 1)) == 1 {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn worker(p: Pool, me: usize) {
    WORKER.with(|x| x.set((p.id(), me)));
    let _ = p.0.slots[me].thread.set(std::thread::current());
    loop {
        if let Some(j) = p.pop(Some(me), LANES - 1) {
            p.run(j, me);
            continue;
        }
        if !p.sleep_unless(me, IDLE, LANES - 1, || false) {
            return;
        }
    }
}

impl Pool {
    /// A pool of `width` threads (0: none, tasks run on the callers that wait) and a memory budget of `mem` (None: unlimited).
    pub fn new(width: usize, mem: Option<u64>) -> Pool {
        let p = Pool(Arc::new(Shared {
            slots: (0..=width).map(|_| Slot::default()).collect(),
            pending: Default::default(),
            parked: AtomicUsize::new(0),
            picky: AtomicUsize::new(0),
            rr: AtomicUsize::new(0),
            stopped: AtomicBool::new(false),
            sleep: Mutex::new(false),
            cv_out: Condvar::new(),
            width,
            mem: Budget::new(mem.unwrap_or(u64::MAX)),
            since: Mutex::new(now()),
            panics: AtomicU64::new(0),
            on_panic: Mutex::new(None),
        }));
        #[cfg(not(target_arch = "wasm32"))]
        for i in 0..width {
            let w = p.clone();
            std::thread::Builder::new().name(format!("he-par-{i}")).spawn(move || worker(w, i)).expect("he_par: start a thread");
        }
        p
    }
    fn id(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
    }
    /// this thread's slot when it is one of this pool's threads
    pub(crate) fn me(&self) -> Option<usize> {
        let (id, i) = WORKER.with(|x| x.get());
        (id == self.id()).then_some(i)
    }
    /// the number of threads
    pub fn width(&self) -> usize {
        self.0.width
    }
    /// the memory budget of the pool (bytes)
    pub fn mem(&self) -> &Budget {
        &self.0.mem
    }
    /// A new group of tasks on this pool.
    pub fn group(&self) -> Group {
        Group(Arc::new(GroupIn { pool: self.clone(), n: AtomicUsize::new(0), panic: Mutex::new(None) }))
    }
    /// Stop the threads once the queues are empty (a pool made for a while; the process's pool runs to the end).
    pub fn stop(&self) {
        self.0.stopped.store(true, Ordering::SeqCst);
        *self.0.sleep.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.0.cv_out.notify_all();
        for s in &self.0.slots {
            s.park.store(AWAKE, Ordering::SeqCst);
            if let Some(t) = s.thread.get() {
                t.unpark();
            }
        }
    }
    /// Call `f` on every panic of a task from now on (label, message): a server logs them. The pool goes on either way.
    pub fn on_panic(&self, f: impl Fn(&'static str, &str) + Send + Sync + 'static) {
        *self.0.on_panic.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(f));
    }
    /// panics of tasks so far
    pub fn panics(&self) -> u64 {
        self.0.panics.load(Ordering::Relaxed)
    }
    pub(crate) fn panicked(&self, tag: &'static str, p: &(dyn std::any::Any + Send)) {
        self.0.panics.fetch_add(1, Ordering::Relaxed);
        let hook = self.0.on_panic.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(h) = hook {
            let msg = panic_text(p);
            // a hook that panics itself is not run again for its own panic
            let _ = catch_unwind(AssertUnwindSafe(|| h(tag, &msg)));
        }
    }
    /// Queue a task: into this thread's own queue (a thread of the pool) or the callers' one.
    pub(crate) fn push(&self, lane: Lane, job: Job) {
        self.enqueue(lane, 1, |q| q.push_back(job));
    }
    /// Queue tasks at once (the runners of a parallel loop), dealt over the threads' own queues from a rotating start: each thread
    /// takes its task from its own queue, so the threads do not all wait in turn on the lock of one queue (the others' are still
    /// open to stealing). Only the first parked owners are woken here; each thread that takes a task wakes the next one while tasks
    /// are left (`pop`), so the wake-ups spread over the threads instead of one caller making them one by one.
    pub(crate) fn push_many(&self, lane: Lane, jobs: Vec<Job>) {
        let (k, w) = (jobs.len(), self.0.width);
        if k <= 1 || w <= 1 {
            for j in jobs {
                self.push(lane, j);
            }
            return;
        }
        let lane = lane.min(LANES - 1);
        let start = self.0.rr.fetch_add(k, Ordering::Relaxed);
        let mut owners = Vec::with_capacity(k);
        for (i, j) in jobs.into_iter().enumerate() {
            let o = (start + i) % w;
            let s = &self.0.slots[o];
            s.q.lock().unwrap_or_else(|e| e.into_inner())[lane].push_back(j);
            s.n.fetch_add(1, Ordering::SeqCst);
            owners.push(o);
        }
        self.0.pending[lane].fetch_add(k, Ordering::SeqCst);
        if self.0.parked.load(Ordering::SeqCst) > 0 {
            let mut woken = 0;
            for o in owners {
                let s = &self.0.slots[o];
                if woken < WAKE_FIRST && s.park.compare_exchange(IDLE, AWAKE, Ordering::SeqCst, Ordering::Relaxed).is_ok() {
                    if let Some(t) = s.thread.get() {
                        t.unpark();
                    }
                    woken += 1;
                }
            }
            if woken == 0 {
                self.unpark(1, lane);
            }
        }
    }
    /// `put` the `k` tasks into lane `lane` of this thread's queue (the callers' one outside the pool), then wake up to `k` sleepers.
    fn enqueue(&self, lane: Lane, k: usize, put: impl FnOnce(&mut VecDeque<Job>)) {
        let lane = lane.min(LANES - 1);
        let s = &self.0.slots[self.me().unwrap_or(self.0.width)];
        put(&mut s.q.lock().unwrap_or_else(|e| e.into_inner())[lane]);
        s.n.fetch_add(k, Ordering::SeqCst);
        self.0.pending[lane].fetch_add(k, Ordering::SeqCst);
        if self.0.parked.load(Ordering::SeqCst) > 0 {
            self.unpark(k, lane);
        }
    }
    /// Wake up to `k` parked threads for tasks of `lane`: idle ones first, then those waiting for a group (they run tasks while they
    /// wait); the picky waiters only for a lane they take, or when every thread is one.
    fn unpark(&self, mut k: usize, lane: Lane) {
        let all = lane <= PICKY_CAP || self.0.picky.load(Ordering::SeqCst) >= self.0.width;
        let states: &[u8] = if all { &[IDLE, HELPING, PICKY] } else { &[IDLE, HELPING] };
        for &state in states {
            for s in &self.0.slots {
                if k == 0 {
                    return;
                }
                if s.park.compare_exchange(state, AWAKE, Ordering::SeqCst, Ordering::Relaxed).is_ok() {
                    if let Some(t) = s.thread.get() {
                        t.unpark();
                    }
                    k -= 1;
                }
            }
        }
    }
    /// The first task of the lowest lane up to `cap` that has one: from the own queue, then the callers', then the other threads'
    /// (from the next one on). Empty queues are passed by their count, without their lock.
    fn pop(&self, me: Option<usize>, cap: Lane) -> Option<Job> {
        // slots 0..width are the threads', `width` the callers'
        let w = self.0.width;
        let start = me.unwrap_or(w);
        for lane in 0..=cap.min(LANES - 1) {
            if self.0.pending[lane].load(Ordering::SeqCst) == 0 {
                continue;
            }
            let others = (1..=w).map(|k| (start + k) % (w + 1)).filter(|&s| s != w);
            for slot in std::iter::once(start).chain((start != w).then_some(w)).chain(others) {
                let s = &self.0.slots[slot];
                if s.n.load(Ordering::SeqCst) == 0 {
                    continue;
                }
                let mut q = s.q.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(j) = q[lane].pop_front() {
                    drop(q);
                    s.n.fetch_sub(1, Ordering::SeqCst);
                    // tasks left and threads parked: wake one more (the wake-ups of a batch spread this way)
                    if self.0.pending[lane].fetch_sub(1, Ordering::SeqCst) > 1 && self.0.parked.load(Ordering::SeqCst) > 0 {
                        self.unpark(1, lane);
                    }
                    return Some(j);
                }
            }
        }
        None
    }
    /// a task queued in a lane up to `cap`
    fn queued(&self, cap: Lane) -> bool {
        self.0.pending[..=cap.min(LANES - 1)].iter().any(|x| x.load(Ordering::SeqCst) > 0)
    }
    /// Sleep until a task of a lane up to `cap` is queued or (`state` `HELPING` / `PICKY`: a thread waiting for `done`) `wake` is
    /// called, unless one is queued or `done`
    /// holds already (checked after announcing the sleep, so no push or wake in between is missed). A short spin on the counts
    /// comes first: work cut into many short rounds (an EM step after another) finds its next tasks without a sleep and a wake-up
    /// through the lock (`SPIN_US`). False: the pool stops.
    fn sleep_unless(&self, me: usize, state: u8, cap: Lane, done: impl Fn() -> bool) -> bool {
        let t0 = now();
        let mut yields = 0;
        for i in 0usize.. {
            if self.queued(cap) || done() {
                return !self.0.stopped.load(Ordering::SeqCst);
            }
            if i % 64 != 63 || ns(t0, now()) < SPIN_US * 1000 {
                std::hint::spin_loop();
            } else if yields < YIELDS {
                yields += 1;
                std::thread::yield_now();
            } else {
                break;
            }
        }
        // announce the sleep, then look once more: a push (or `wake`) after this sees the state and unparks the thread, one before
        // it is seen here (the fences order the announcement against the condition on both sides); an unpark that comes when the
        // thread does not park after all leaves a token, which only makes a later park return at once
        let s = &self.0.slots[me];
        s.park.store(state, Ordering::SeqCst);
        self.0.parked.fetch_add(1, Ordering::SeqCst);
        fence(Ordering::SeqCst);
        if !self.queued(cap) && !done() && !self.0.stopped.load(Ordering::SeqCst) {
            let t = now();
            pause();
            std::thread::park();
            resume();
            s.idle.fetch_add(ns(t, now()), Ordering::Relaxed);
        }
        s.park.store(AWAKE, Ordering::SeqCst);
        self.0.parked.fetch_sub(1, Ordering::SeqCst);
        !self.0.stopped.load(Ordering::SeqCst)
    }
    /// Run a task and record it under its label in the slot of the thread.
    fn run(&self, j: Job, slot: usize) {
        let t = now();
        // the time of the tasks this one runs while it waits is theirs: kept apart from its own
        let outer = NESTED.with(|x| x.replace(0));
        let back = enter(j.stage);
        (j.f)();
        enter(back);
        let all = ns(t, now());
        let inner = NESTED.with(|x| x.replace(outer + all));
        let (wait, busy) = (ns(j.at, t), all.saturating_sub(inner));
        let mut st = self.0.slots[slot].stats.lock().unwrap_or_else(|e| e.into_inner());
        let i = match st.iter().position(|x| x.0 == j.tag) {
            Some(i) => i,
            None => {
                st.push((j.tag, Stat::default()));
                st.len() - 1
            }
        };
        let s = &mut st[i].1;
        s.tasks += 1;
        s.busy += busy;
        s.wait += wait;
        s.max = s.max.max(busy);
    }
    /// What the pool recorded since it started or the last reset.
    pub fn stats(&self) -> (Vec<(&'static str, Stat)>, u64, u64) {
        let mut tags: Vec<(&'static str, Stat)> = Vec::new();
        let mut idle = 0;
        for sl in &self.0.slots {
            idle += sl.idle.load(Ordering::Relaxed);
            for (t, x) in sl.stats.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                match tags.iter_mut().find(|y| y.0 == *t) {
                    Some(y) => {
                        y.1.tasks += x.tasks;
                        y.1.busy += x.busy;
                        y.1.wait += x.wait;
                        y.1.max = y.1.max.max(x.max);
                    }
                    None => tags.push((t, *x)),
                }
            }
        }
        (tags, idle, ns(*self.0.since.lock().unwrap_or_else(|e| e.into_inner()), now()))
    }
    /// Start the record again (and the peak of the memory budget).
    pub fn reset_stats(&self) {
        for sl in &self.0.slots {
            sl.stats.lock().unwrap_or_else(|e| e.into_inner()).clear();
            sl.idle.store(0, Ordering::Relaxed);
        }
        *self.0.since.lock().unwrap_or_else(|e| e.into_inner()) = now();
        self.0.mem.reset_peak();
    }
    /// The record as a table: per label the tasks, their time running (s) and its share of all, the mean / longest task (ms), the
    /// mean wait in the queue (ms); then the use of the threads (busy over threads x wall time), the memory budget's peak and the
    /// process's peak resident memory.
    pub fn report(&self) -> String {
        let (mut tags, idle, wall) = self.stats();
        tags.sort_by_key(|t| std::cmp::Reverse(t.1.busy));
        let all: u64 = tags.iter().map(|t| t.1.busy).sum();
        let ms = |x: u64| x as f64 / 1e6;
        let mut out = format!("{:<14}{:>10}{:>10}{:>7}{:>9}{:>9}{:>9}\n", "task", "n", "busy s", "%", "mean ms", "max ms", "wait ms");
        for (tag, s) in &tags {
            let n = s.tasks.max(1) as f64;
            out += &format!(
                "{:<14}{:>10}{:>10.1}{:>7.1}{:>9.2}{:>9.1}{:>9.2}\n",
                tag,
                s.tasks,
                s.busy as f64 / 1e9,
                100.0 * s.busy as f64 / all.max(1) as f64,
                ms(s.busy) / n,
                ms(s.max),
                ms(s.wait) / n
            );
        }
        let width = self.width().max(1) as f64;
        out += &format!(
            "threads {}, wall {:.1} s, busy {:.1}% (idle {:.1} s), panics {}, memory budget peak {}, peak resident {}",
            self.width(),
            wall as f64 / 1e9,
            100.0 * all as f64 / (width * wall.max(1) as f64),
            idle as f64 / 1e9,
            self.panics(),
            gib(self.0.mem.peak()),
            peak_rss().map_or("-".into(), gib)
        );
        out
    }
    /// Wake every thread that waits for a condition: something it checks has changed. The idle threads sleep on.
    pub fn wake(&self) {
        fence(Ordering::SeqCst);
        if self.0.parked.load(Ordering::SeqCst) > 0 {
            for s in &self.0.slots {
                if s.park.compare_exchange(HELPING, AWAKE, Ordering::SeqCst, Ordering::Relaxed).is_ok() || s.park.compare_exchange(PICKY, AWAKE, Ordering::SeqCst, Ordering::Relaxed).is_ok() {
                    if let Some(t) = s.thread.get() {
                        t.unpark();
                    }
                }
            }
        }
        let _g = self.0.sleep.lock().unwrap_or_else(|e| e.into_inner());
        self.0.cv_out.notify_all();
    }
    /// Wait until `done` holds. A thread of the pool runs queued tasks meanwhile (parking when there is none); a caller outside
    /// the pool only sleeps, so that just the pool's threads are busy, unless the pool has none (then the caller runs them).
    /// What changes `done` calls `wake` after the change, so no change is missed (a caller outside checks it under the pool's
    /// sleep lock; a thread of the pool announces its park before it checks).
    /// `done` must not queue a task or drop a `Grant` (both may take that lock).
    pub fn help_until(&self, done: impl Fn() -> bool) {
        let me = self.me();
        if me.is_none() && self.0.width > 0 {
            let mut g = self.0.sleep.lock().unwrap_or_else(|e| e.into_inner());
            pause();
            while !done() {
                g = self.0.cv_out.wait(g).unwrap_or_else(|e| e.into_inner());
            }
            resume();
            return;
        }
        let slot = me.unwrap_or(self.0.width);
        // a thread of a main-line stage takes no `LOW` task while it waits: one would hold it (and the work it waits for) as long as
        // that task runs, side work before the main line. Unless every thread waits so (then nobody else would run them).
        let _picky = (me.is_some() && current().floor < LOW).then(|| PickyWait::enter(&self.0.picky));
        loop {
            if done() {
                return;
            }
            let cap = if _picky.is_some() && self.0.picky.load(Ordering::SeqCst) < self.0.width { PICKY_CAP } else { LANES - 1 };
            if let Some(j) = self.pop(me, cap) {
                HELP_DEPTH.with(|d| d.set(d.get() + 1));
                self.run(j, slot);
                HELP_DEPTH.with(|d| d.set(d.get() - 1));
                continue;
            }
            assert!(me.is_some(), "he_par: waiting with no task to run on a pool without threads");
            if !self.sleep_unless(slot, if cap < LANES - 1 { PICKY } else { HELPING }, cap, &done) {
                return;
            }
        }
    }
}

impl Group {
    pub fn pool(&self) -> &Pool {
        &self.0.pool
    }
    /// Queue `f` in `lane`, recorded under `tag`.
    pub fn spawn(&self, lane: Lane, tag: &'static str, f: impl FnOnce() + Send + 'static) {
        self.0.n.fetch_add(1, Ordering::AcqRel);
        let g = self.clone();
        let stage = current();
        self.0.pool.push(lane.max(stage.floor), Job { f: Box::new(move || g.run(tag, f)), tag, at: now(), stage });
    }
    /// Queue every task of `fs` in `lane` at once (the pieces of a parallel loop: one lock and one wake-up round for all).
    pub fn spawn_many<F: FnOnce() + Send + 'static>(&self, lane: Lane, tag: &'static str, fs: impl IntoIterator<Item = F>) {
        let stage = current();
        let at = now();
        let jobs: Vec<Job> = fs
            .into_iter()
            .map(|f| {
                let g = self.clone();
                Job { f: Box::new(move || g.run(tag, f)), tag, at, stage }
            })
            .collect();
        self.0.n.fetch_add(jobs.len(), Ordering::AcqRel);
        self.0.pool.push_many(lane.max(stage.floor), jobs);
    }
    /// Queue `f` in `lane` once `amount` of `budget` is free; `f` holds the share (`Grant`) and gives it back by dropping it. The task
    /// counts in the group from now.
    pub fn spawn_with(&self, lane: Lane, tag: &'static str, budget: &Budget, amount: u64, f: impl FnOnce(Grant) + Send + 'static) {
        self.0.n.fetch_add(1, Ordering::AcqRel);
        let g = self.clone();
        let stage = current();
        let lane = lane.max(stage.floor);
        budget.acquire(
            amount,
            Box::new(move |grant| {
                let p = g.0.pool.clone();
                p.push(lane, Job { f: Box::new(move || g.run(tag, move || f(grant))), tag, at: now(), stage });
            }),
        );
    }
    fn run(&self, tag: &'static str, f: impl FnOnce()) {
        if let Err(p) = catch_unwind(AssertUnwindSafe(f)) {
            self.fail(tag, p);
        }
        if self.0.n.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.pool.wake();
        }
    }
    /// A task of the group panicked: the pool counts it (and calls its hook); the group keeps the first panic for `wait`.
    pub(crate) fn fail(&self, tag: &'static str, p: Box<dyn std::any::Any + Send>) {
        self.0.pool.panicked(tag, &*p);
        let mut slot = self.0.panic.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(p);
        }
    }
    /// The first panic of the group's tasks, taken (a server that does not `wait` looks at it).
    pub fn take_panic(&self) -> Option<Box<dyn std::any::Any + Send>> {
        self.0.panic.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
    /// no task of the group is queued, waiting or running
    pub fn idle(&self) -> bool {
        self.0.n.load(Ordering::Acquire) == 0
    }
    /// a task of the group has panicked
    pub fn failed(&self) -> bool {
        self.0.panic.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }
    /// Run queued tasks (of any group) until the group is idle; raise a panic of one of its tasks.
    pub fn wait(&self) {
        self.0.pool.help_until(|| self.idle());
        if let Some(p) = self.take_panic() {
            resume_unwind(p);
        }
    }
}

impl Budget {
    pub fn new(total: u64) -> Budget {
        Budget(Arc::new(BudgetIn { total, st: Mutex::new(BudgetSt::default()) }))
    }
    pub fn total(&self) -> u64 {
        self.0.total
    }
    /// the amount handed out now
    pub fn used(&self) -> u64 {
        self.0.st.lock().unwrap_or_else(|e| e.into_inner()).used
    }
    /// the most handed out at once
    pub fn peak(&self) -> u64 {
        self.0.st.lock().unwrap_or_else(|e| e.into_inner()).peak
    }
    pub fn reset_peak(&self) {
        let mut st = self.0.st.lock().unwrap_or_else(|e| e.into_inner());
        st.peak = st.used;
    }
    fn fits(&self, st: &BudgetSt, amount: u64) -> bool {
        st.used == 0 || st.used.saturating_add(amount) <= self.0.total
    }
    /// Call `then` with a share of `amount` now, or once enough is given back (in the order asked). `then` must not block: it
    /// queues the task that uses the share.
    pub(crate) fn acquire(&self, amount: u64, then: Waiting) {
        let mut st = self.0.st.lock().unwrap_or_else(|e| e.into_inner());
        if st.waiting.is_empty() && self.fits(&st, amount) {
            st.used += amount;
            st.peak = st.peak.max(st.used);
            drop(st);
            then(Grant { budget: self.clone(), amount });
        } else {
            st.waiting.push_back((amount, then));
        }
    }
    /// A share of `amount` if it is free now.
    pub fn try_take(&self, amount: u64) -> Option<Grant> {
        let mut st = self.0.st.lock().unwrap_or_else(|e| e.into_inner());
        (st.waiting.is_empty() && self.fits(&st, amount)).then(|| {
            st.used += amount;
            st.peak = st.peak.max(st.used);
            Grant { budget: self.clone(), amount }
        })
    }
    fn give_back(&self, amount: u64) {
        let mut ready: Vec<(u64, Waiting)> = Vec::new();
        {
            let mut st = self.0.st.lock().unwrap_or_else(|e| e.into_inner());
            st.used -= amount;
            while let Some(&(a, _)) = st.waiting.front() {
                if !self.fits(&st, a) {
                    break;
                }
                st.used += a;
                st.peak = st.peak.max(st.used);
                ready.push(st.waiting.pop_front().unwrap());
            }
        }
        for (a, then) in ready {
            then(Grant { budget: self.clone(), amount: a });
        }
    }
}

impl Grant {
    pub fn amount(&self) -> u64 {
        self.amount
    }
}

impl Drop for Grant {
    fn drop(&mut self) {
        if self.amount > 0 {
            self.budget.give_back(self.amount);
        }
    }
}

impl<S: Send + 'static, M: Send + 'static> Serial<S, M> {
    /// A stage with state `state` that takes every message with `f`, its tasks in `group` and `lane`.
    pub fn new(group: &Group, lane: Lane, tag: &'static str, state: S, f: impl Fn(&mut S, M) + Send + Sync + 'static) -> Serial<S, M> {
        Serial(Arc::new(SerialIn { group: group.clone(), lane, tag, inbox: Mutex::new((VecDeque::new(), false)), state: Mutex::new(state), f: Box::new(f) }))
    }
    /// Hand a message to the stage (queues its task when none is queued or running).
    pub fn send(&self, m: M) {
        let mut ib = self.0.inbox.lock().unwrap_or_else(|e| e.into_inner());
        ib.0.push_back(m);
        if !ib.1 {
            ib.1 = true;
            drop(ib);
            Self::schedule(self.0.clone());
        }
    }
    fn schedule(s: Arc<SerialIn<S, M>>) {
        let (g, lane, tag) = (s.group.clone(), s.lane, s.tag);
        g.spawn(lane, tag, move || Self::drain(s));
    }
    /// Take the messages; after a few, queue the rest as a new task so that other lanes get their turn. A message whose handling
    /// panics is reported (the pool's hook, the group's first panic) and the stage goes on with the next: it never stops taking
    /// messages, and its state stays usable (what the failed message changed of it stays as it was left).
    fn drain(s: Arc<SerialIn<S, M>>) {
        let mut state = s.state.lock().unwrap_or_else(|e| e.into_inner());
        for _ in 0..32 {
            let m = {
                let mut ib = s.inbox.lock().unwrap_or_else(|e| e.into_inner());
                match ib.0.pop_front() {
                    Some(m) => m,
                    None => {
                        ib.1 = false;
                        return;
                    }
                }
            };
            if let Err(p) = catch_unwind(AssertUnwindSafe(|| (s.f)(&mut state, m))) {
                s.group.fail(s.tag, p);
            }
        }
        drop(state);
        Self::schedule(s);
    }
    /// Work on the state (when the stage is idle, e.g. after its group's `wait`).
    pub fn with<R>(&self, f: impl FnOnce(&mut S) -> R) -> R {
        f(&mut self.0.state.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

impl<S, M> Clone for Serial<S, M> {
    fn clone(&self) -> Self {
        Serial(self.0.clone())
    }
}

impl<S: Send + 'static, M: Send + 'static> Ordered<S, M> {
    /// A stage with state `state` that takes message 0, 1, 2, ... with `f`, its tasks in `group` and `lane`.
    pub fn new(group: &Group, lane: Lane, tag: &'static str, state: S, f: impl Fn(&mut S, M) + Send + Sync + 'static) -> Ordered<S, M> {
        let f: Arc<dyn Fn(&mut S, M) + Send + Sync> = Arc::new(f);
        let g = f.clone();
        let st = Serial::new(group, lane, tag, Reorder { next: 0, early: std::collections::BTreeMap::new(), s: state }, move |r: &mut Reorder<S, M>, (i, m)| {
            if i != r.next {
                r.early.insert(i, m);
                return;
            }
            g(&mut r.s, m);
            r.next += 1;
            while let Some(m) = r.early.remove(&r.next) {
                g(&mut r.s, m);
                r.next += 1;
            }
        });
        Ordered { st, f }
    }
    /// Hand message number `i` to the stage.
    pub fn send(&self, i: u64, m: M) {
        self.st.send((i, m))
    }
    /// Work on the state (when the stage is idle, e.g. after its group's `wait`).
    pub fn with<R>(&self, f: impl FnOnce(&mut S) -> R) -> R {
        self.st.with(|r| f(&mut r.s))
    }
    /// The number of the first message missing while later ones wait (when the stage is idle).
    pub fn gap(&self) -> Option<u64> {
        self.st.with(|r| (!r.early.is_empty()).then_some(r.next))
    }
    /// Take the waiting messages in their order, past the missing ones (when the stage is idle: the end of a stream cut short).
    pub fn flush(&self) {
        self.st.with(|r| {
            for (i, m) in std::mem::take(&mut r.early) {
                (self.f)(&mut r.s, m);
                r.next = i + 1;
            }
        })
    }
}

impl<S, M> Clone for Ordered<S, M> {
    fn clone(&self) -> Self {
        Ordered { st: self.st.clone(), f: self.f.clone() }
    }
}

fn gib(b: u64) -> String {
    if b == u64::MAX || b == 0 {
        return "-".into();
    }
    format!("{:.2} GiB", b as f64 / (1u64 << 30) as f64)
}

/// the process's peak resident memory (`rss`)
pub fn peak_rss() -> Option<u64> {
    rss().map(|x| x.1)
}

/// The process's resident memory in bytes, now and at its peak (Linux: /proc/self/status; Windows: the working set; macOS: the
/// peak for both).
pub fn rss() -> Option<(u64, u64)> {
    #[cfg(windows)]
    {
        #[repr(C)]
        #[derive(Default)]
        struct Counters {
            size: u32,
            faults: u32,
            peak_ws: usize,
            ws: usize,
            rest: [usize; 6],
        }
        extern "system" {
            fn GetCurrentProcess() -> isize;
            fn K32GetProcessMemoryInfo(process: isize, c: *mut Counters, size: u32) -> i32;
        }
        let n = std::mem::size_of::<Counters>() as u32;
        let mut c = Counters { size: n, ..Default::default() };
        // SAFETY: plain FFI calls; the struct has the layout of PROCESS_MEMORY_COUNTERS and is given with its size.
        let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, n) };
        return (ok != 0).then_some((c.ws as u64, c.peak_ws as u64));
    }
    #[cfg(target_os = "macos")]
    return mac::peak_rss().map(|x| (x, x));
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let s = std::fs::read_to_string("/proc/self/status").ok()?;
        let kb = |k: &str| s.lines().find(|l| l.starts_with(k))?.split_whitespace().nth(1)?.parse::<u64>().ok().map(|x| x * 1024);
        Some((kb("VmRSS:")?, kb("VmHWM:")?))
    }
}

#[cfg(target_os = "macos")]
mod mac {
    extern "C" {
        fn getrusage(who: i32, usage: *mut i64) -> i32;
        fn mach_host_self() -> u32;
        fn host_page_size(host: u32, size: *mut usize) -> i32;
        fn host_statistics64(host: u32, flavor: i32, info: *mut u32, count: *mut u32) -> i32;
    }

    pub fn peak_rss() -> Option<u64> {
        // struct rusage: two timevals of 16 bytes, then 14 longs, the first of which is ru_maxrss (bytes on macOS)
        let mut u = [0i64; 18];
        // SAFETY: the buffer has the size of struct rusage; 0 = RUSAGE_SELF
        (unsafe { getrusage(0, u.as_mut_ptr()) } == 0).then_some(u[4] as u64)
    }

    /// free and inactive pages
    pub fn available_mem() -> Option<u64> {
        const HOST_VM_INFO64: i32 = 4;
        // vm_statistics64 as 32-bit words (free, active, inactive, wired, ...); u64 storage for its alignment. The kernel fills
        // at most `n` words
        let mut v = [0u64; 32];
        let (mut n, mut page) = (64u32, 0usize);
        // SAFETY: both calls write inside the buffers given with their sizes
        let ok = unsafe {
            let host = mach_host_self();
            host_page_size(host, &mut page) == 0 && host_statistics64(host, HOST_VM_INFO64, v.as_mut_ptr().cast(), &mut n) == 0
        };
        let (free, inactive) = (v[0] & 0xffff_ffff, v[1] & 0xffff_ffff);
        (ok && page > 0).then(|| (free + inactive) * page as u64)
    }
}

/// Ask Windows for full speed (HighQoS). It takes a process without a window in front for background work and, on a CPU with
/// performance and efficient cores, may keep all its threads on the efficient ones, even on mains power with the others idle.
/// The priority of the process stays as it is. Windows that does not know the setting refuses it: nothing changes.
pub(crate) fn full_speed() {
    #[cfg(windows)]
    {
        const POWER_THROTTLING: i32 = 4;
        const EXECUTION_SPEED: u32 = 1;
        #[repr(C)]
        struct Throttling {
            version: u32,
            control: u32,
            state: u32,
        }
        extern "system" {
            fn GetCurrentProcess() -> isize;
            fn SetProcessInformation(process: isize, class: i32, info: *const Throttling, size: u32) -> i32;
        }
        // execution speed is set by us (control), its throttling off (state)
        let t = Throttling { version: 1, control: EXECUTION_SPEED, state: 0 };
        // SAFETY: plain FFI calls; the struct is initialised, given with its size and only read.
        unsafe { SetProcessInformation(GetCurrentProcess(), POWER_THROTTLING, &t, std::mem::size_of::<Throttling>() as u32) };
    }
}

/// Memory the system can still hand out (physical, and the container limit on Linux).
pub fn available_mem() -> Option<u64> {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct MemStatus {
            length: u32,
            load: u32,
            total_phys: u64,
            avail_phys: u64,
            total_page: u64,
            avail_page: u64,
            total_virt: u64,
            avail_virt: u64,
            avail_ext: u64,
        }
        extern "system" {
            fn GlobalMemoryStatusEx(b: *mut MemStatus) -> i32;
        }
        let mut m = MemStatus { length: std::mem::size_of::<MemStatus>() as u32, load: 0, total_phys: 0, avail_phys: 0, total_page: 0, avail_page: 0, total_virt: 0, avail_virt: 0, avail_ext: 0 };
        // SAFETY: plain FFI call filling a correctly sized, initialised struct.
        let ok = unsafe { GlobalMemoryStatusEx(&mut m) };
        return if ok != 0 { Some(m.avail_phys) } else { None };
    }
    #[cfg(target_os = "macos")]
    return mac::available_mem();
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let rd = |p: &str| std::fs::read_to_string(p).ok();
        let mut avail = rd("/proc/meminfo").and_then(|s| {
            s.lines().find(|l| l.starts_with("MemAvailable:")).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<u64>().ok()).map(|kb| kb * 1024)
        });
        // container / job limit: headroom = limit - usage of every cgroup from our own up to the root (cgroup v2:
        // a systemd scope, Slurm job or nested container is not the root of /sys/fs/cgroup), then the v1 root
        let cg = |lim: String, cur: String| -> Option<u64> {
            let l = rd(&lim)?.trim().parse::<u64>().ok()?; // "max" = no limit: skipped
            let c = rd(&cur)?.trim().parse::<u64>().ok()?;
            Some(l.saturating_sub(c))
        };
        let mut dirs: Vec<String> = Vec::new();
        if let Some(p) = rd("/proc/self/cgroup").and_then(|s| s.lines().find_map(|l| l.strip_prefix("0::").map(|p| p.trim().to_string()))) {
            let mut p = p.trim_end_matches('/').to_string();
            loop {
                dirs.push(format!("/sys/fs/cgroup{p}"));
                match p.rfind('/') {
                    Some(i) if !p.is_empty() => p.truncate(i),
                    _ => break,
                }
            }
        }
        if !dirs.iter().any(|d| d == "/sys/fs/cgroup") {
            dirs.push("/sys/fs/cgroup".into());
        }
        let v2 = dirs.into_iter().map(|d| cg(format!("{d}/memory.max"), format!("{d}/memory.current")));
        let v1 = std::iter::once(cg("/sys/fs/cgroup/memory/memory.limit_in_bytes".into(), "/sys/fs/cgroup/memory/memory.usage_in_bytes".into()));
        for c in v2.chain(v1).flatten() {
            avail = Some(avail.map_or(c, |a| a.min(c)));
        }
        avail
    }
}
