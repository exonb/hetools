//! A call on both targets at once, and the lane that runs the GPU's part (DESIGN.md, Execution).
//!
//! A call lays its items out once (those the device may take first, largest `order` first) and registers with the lane. The
//! lane takes chunks from the front, packs them straight into a slot's mapped buffers and submits them; while the device runs
//! one slot it packs the next. The pool's threads take blocks from the back and run them on the CPU; finished device chunks
//! come back as pieces, which the pool's threads take first and turn into results. Nothing is decided up front: whatever the
//! device does not take, the pool does.

use crate::audit::{self, Raw};
use crate::dev::{Buf, Gpu, Kernel, SHORT, SLOTS};
use crate::probe;
use crate::types::{Arg, ColSrc, KernelDef, RagSrc};
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::mem::MaybeUninit;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

const WG: usize = 64;
const GROUPS_MAX: usize = 65535;
/// a chunk aims at this long, packing to results, and is never sized past HARD_S: SLOTS of them behind each other, their items
/// costlier than those before, stay below the system's watchdog (2 s on Windows, which then resets the driver)
const TARGET_S: f64 = 0.1;
const HARD_S: f64 = 0.3;
/// items a chunk takes regardless of TARGET_S (the GPU needs tens of thousands of threads to fill)
const FILL: usize = 1 << 15;
/// the first chunk of a kernel (its speed unknown), and at most this much time of one pool thread
const FIRST: usize = 4096;
const FIRST_S: f64 = 0.25;
/// bytes of a resident table copied per step
const UP_PIECE: usize = 64 << 20;
/// a submit not done after this long: the device is gone
const GONE_S: f64 = 60.0;
/// a kernel's trial: at most this many items (more than one workgroup), of about this much CPU time, tables up to this many bytes
const TRY_ITEMS: usize = 96;
const TRY_S: f64 = 0.02;
const TRY_TABLES: usize = 128 << 20;
/// the audit of a chunk stops after this share of the chunk's time
const AUDIT_SHARE: f64 = 0.01;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One call of a kernel: what the generated host function hands over.
pub struct Launch<'a> {
    pub kernel: &'static KernelDef,
    pub n: usize,
    pub args: &'a [Arg<'a>],
    pub cost: &'a (dyn Fn(usize) -> u64 + Sync),
    pub order: Option<&'a (dyn Fn(usize) -> u64 + Sync)>,
    pub max: u64,
    pub min: u64,
    /// the item on the CPU as device words, for the trial and the audit
    pub raw: Raw<'a>,
}

/// What the device computed for one item: its output words and its puts' words (in device memory, valid during `fin`).
pub struct Got<'a> {
    k: &'static KernelDef,
    out: &'a [u32],
    rec: &'a [u32],
    put: &'a [u32],
}

impl<'a> Got<'a> {
    pub fn out(&self) -> &'a [u32] {
        self.out
    }
    /// the words of put `p` (its elements back to back)
    pub fn put(&self, p: usize) -> &'a [u32] {
        let (slot, w) = self.k.puts[p];
        let (off, len) = (self.rec[slot as usize] as usize, self.rec[slot as usize + 1] as usize * w as usize);
        &self.put[off..off + len]
    }
}

/// The call's results, written once each, by index, from any thread.
struct Outs<O>(Vec<MaybeUninit<O>>);
// SAFETY: every index is written by exactly one thread (the one that took its item)
unsafe impl<O: Send> Sync for Outs<O> {}
impl<O> Outs<O> {
    fn put(&self, i: usize, o: O) {
        // SAFETY: as above; i < n
        unsafe { (self.0.as_ptr() as *mut MaybeUninit<O>).add(i).write(MaybeUninit::new(o)) }
    }
}

impl Launch<'_> {
    /// Every item once: `cpu(i)` on the pool, or the kernel on the device and then `fin(i, got)` on the pool (an item that gave
    /// back: `cpu(i)`). In item order.
    pub fn share<O: Send>(self, cpu: &(dyn Fn(usize) -> O + Sync), fin: &(dyn Fn(usize, &Got) -> O + Sync)) -> Vec<O> {
        let (k, n) = (self.kernel, self.n);
        let dev_only = DEVICE_ONLY.load(Relaxed);
        if dev_only {
            device();
        }
        let Some(l) = (!POOL_ONLY.load(Relaxed)).then(lane).flatten().filter(|l| l.fits(k)) else {
            ON_POOL.fetch_add(n as u64, Relaxed);
            return he_par::map_range(n, cpu);
        };
        let costs: Vec<u64> = he_par::map_range(n, self.cost);
        if costs.iter().sum::<u64>() < self.min {
            ON_POOL.fetch_add(n as u64, Relaxed);
            return he_par::map_range(n, cpu);
        }
        let (mut dev, rest): (Vec<u32>, Vec<u32>) = (0..n as u32).partition(|&i| costs[i as usize] <= self.max);
        if dev.is_empty() {
            ON_POOL.fetch_add(n as u64, Relaxed);
            return he_par::map_range(n, cpu);
        }
        if let Some(o) = self.order {
            let mut keyed: Vec<(u64, u32)> = dev.iter().map(|&i| (o(i as usize), i)).collect();
            he_par::global().sort_by_key(&mut keyed, |x| std::cmp::Reverse(x.0));
            dev = keyed.into_iter().map(|x| x.1).collect();
        }
        let n_dev = dev.len();
        let mut perm = dev;
        perm.extend(rest);
        let mut cum = Vec::with_capacity(n + 1);
        cum.push(0u64);
        let mut sum = 0u64;
        for &i in &perm {
            sum += costs[i as usize];
            cum.push(sum);
        }
        let req = Arc::new(Req::new(l, k, self.args, self.raw, perm, cum, n_dev, dev_only));
        let out = Outs((0..n).map(|_| MaybeUninit::uninit()).collect());
        l.register(&req);
        let settle = Settle(l, &req);
        let w = he_par::width().max(1);
        loop {
            he_par::global().claim(w, |_| work(&req, &out, cpu, fin, w));
            if req.finished() {
                break;
            }
            he_par::global().help_until(|| req.has_work() || req.finished());
        }
        drop(settle);
        l.note_cpu(k, req.cpu_cost.load(Relaxed), req.cpu_ns.load(Relaxed));
        // SAFETY: every index was written (each item is taken exactly once: from the front, the back, or given back)
        out.0.into_iter().map(|x| unsafe { x.assume_init() }).collect()
    }
}

/// One thread's share of a call: device pieces first (they hold device memory), then items the device failed, then blocks
/// from the back; returns when none is at hand.
fn work<O>(req: &Req, out: &Outs<O>, cpu: &(dyn Fn(usize) -> O + Sync), fin: &(dyn Fn(usize, &Got) -> O + Sync), w: usize) {
    let k = req.k;
    loop {
        if let Some((mem, at, r)) = req.take_ready(w) {
            ON_DEVICE.fetch_add(r.len() as u64, Relaxed);
            for pos in r {
                let i = req.perm[pos] as usize;
                let g = mem.got(k, at.wrapping_add(pos));
                let o = if k.back != u32::MAX && g.out[k.back as usize] != 0 { cpu(i) } else { fin(i, &g) };
                out.put(i, o);
            }
            continue;
        }
        if let Some(pos) = lock(&req.redo).pop() {
            let i = req.perm[pos] as usize;
            out.put(i, cpu(i));
            ON_POOL.fetch_add(1, Relaxed);
            continue;
        }
        if let Some(r) = req.take_back(w) {
            let t = Instant::now();
            ON_POOL.fetch_add(r.len() as u64, Relaxed);
            for pos in r.clone() {
                let i = req.perm[pos] as usize;
                out.put(i, cpu(i));
            }
            req.cpu_ns.fetch_add(t.elapsed().as_nanos() as u64, Relaxed);
            req.cpu_cost.fetch_add(req.cum[r.end] - req.cum[r.start], Relaxed);
            continue;
        }
        return;
    }
}

/// On the way out of a call (also by a panic): the lane takes nothing more of it, and nothing of it is in flight.
struct Settle<'a>(&'static Lane, &'a Arc<Req>);
impl Drop for Settle<'_> {
    fn drop(&mut self) {
        let req = self.1;
        req.stop.store(true, Release);
        lock(&self.0.q).retain(|r| !Arc::ptr_eq(r, req));
        while req.flying.load(Acquire) > 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        lock(&req.ready).clear();
    }
}

static POOL_ONLY: AtomicBool = AtomicBool::new(false);
static DEVICE_ONLY: AtomicBool = AtomicBool::new(false);
static ON_DEVICE: AtomicU64 = AtomicU64::new(0);
static ON_POOL: AtomicU64 = AtomicU64::new(0);

/// Items of all kernels so far: (computed by the device, by the pool).
pub fn tally() -> (u64, u64) {
    (ON_DEVICE.load(Relaxed), ON_POOL.load(Relaxed))
}

/// Leave every item the device may take to the device (`false`: both targets again), to compare the two targets.
pub fn device_only(on: bool) {
    DEVICE_ONLY.store(on, Relaxed);
}

/// Run every kernel on the pool from now on (`false`: both targets again), e.g. to compare the two.
pub fn pool_only(on: bool) {
    POOL_ONLY.store(on, Relaxed);
}

/// Whether kernels may run on a device (one is open or opening), without waiting for it: worth preparing resident tables.
pub fn present() -> bool {
    lane().is_some_and(|l| l.state.load(Acquire) != DEAD)
}

/// The GPU's name and kind, None when kernels run on the pool only (no device, `HE_GPU=off`, or the device failed). Waits for
/// the device to open, at most 10 s.
pub fn device() -> Option<String> {
    let l = lane()?;
    // a broken driver may hang instead of failing: no name then, and the kernels run on the pool as they do meanwhile
    let t = Instant::now();
    while l.state.load(Acquire) == OPENING && t.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(1));
    }
    (l.state.load(Acquire) == UP).then(|| l.name.get().cloned()).flatten()
}

/// a device piece: positions `pos` of the request, the first at dispatch index `base` of the slot's results
struct Piece {
    pos: Range<usize>,
    next: usize,
    base: usize,
    mem: Arc<SlotMem>,
}

/// A finished slot's results in mapped memory. The lane packs the slot again only once every piece reading it is gone
/// (the lane keeps a `Weak`); the last one wakes the lane.
struct SlotMem {
    out: *const u32,
    ow: usize,
    items: *const u32,
    rec: usize,
    put: *const u32,
    n_put: usize,
}
// SAFETY: read-only views of mapped memory that the lane does not touch while a `SlotMem` exists
unsafe impl Send for SlotMem {}
unsafe impl Sync for SlotMem {}
impl SlotMem {
    fn got(&self, k: &'static KernelDef, j: usize) -> Got<'_> {
        // SAFETY: j is an item of this slot's dispatch; the buffers hold its words (see above)
        unsafe {
            Got {
                k,
                out: std::slice::from_raw_parts(self.out.add(j * self.ow), self.ow),
                rec: std::slice::from_raw_parts(self.items.add(j * self.rec), self.rec),
                put: std::slice::from_raw_parts(self.put, self.n_put),
            }
        }
    }
}
impl Drop for SlotMem {
    fn drop(&mut self) {
        if let Some(Some(l)) = LANE.get() {
            let _q = lock(&l.q);
            l.cv.notify_all();
        }
    }
}

/// A call as the lane sees it: its items in lane order and the caller's arguments (valid until the call returns, which waits
/// for `flying` to reach zero).
struct Req {
    lane: &'static Lane,
    k: &'static KernelDef,
    raw: Raw<'static>,
    args: &'static [Arg<'static>],
    /// the caller's index of each position; positions `..n_dev` may go to the device
    perm: Vec<u32>,
    /// cost before each position (n + 1)
    cum: Vec<u64>,
    n_dev: usize,
    /// the pool takes only what the device may not (`device_only`)
    dev_only: bool,
    /// positions not taken yet: front..back
    ends: Mutex<(usize, usize)>,
    uni: Vec<u32>,
    /// (bytes, length in bytes, resident id or 0)
    tabs: Vec<(*const u8, usize, u64)>,
    accs: Vec<&'static [std::sync::atomic::AtomicU32]>,
    ready: Mutex<VecDeque<Piece>>,
    /// positions the device failed on
    redo: Mutex<Vec<usize>>,
    /// chunks taken by the lane and not handed back yet
    flying: AtomicUsize,
    stop: AtomicBool,
    cpu_cost: AtomicU64,
    cpu_ns: AtomicU64,
}
// SAFETY: the raw table pointers and the arguments are the caller's, read while the call is pending (`Settle`)
unsafe impl Send for Req {}
unsafe impl Sync for Req {}

impl Req {
    #[allow(clippy::too_many_arguments)]
    fn new(lane: &'static Lane, k: &'static KernelDef, args: &[Arg], raw: Raw, perm: Vec<u32>, cum: Vec<u64>, n_dev: usize, dev_only: bool) -> Req {
        // SAFETY: the call does not return before the lane is done with the request (`Settle`)
        let (args, raw) = unsafe { (std::mem::transmute::<&[Arg], &'static [Arg<'static>]>(args), std::mem::transmute::<Raw, Raw<'static>>(raw)) };
        let (mut uni, mut tabs, mut lens, mut accs) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for a in args {
            match a {
                Arg::Uni(w) => uni.extend(w),
                Arg::Tab(b, n, id) => {
                    tabs.push((b.as_ptr(), b.len(), *id));
                    lens.push(*n as u32);
                }
                Arg::Acc(v) => accs.push(*v),
                _ => {}
            }
        }
        uni.extend(lens);
        uni.extend(accs.iter().map(|v| v.len() as u32));
        let back = perm.len();
        Req {
            lane,
            k,
            raw,
            args,
            perm,
            cum,
            n_dev,
            dev_only,
            ends: Mutex::new((0, back)),
            uni,
            tabs,
            accs,
            ready: Mutex::new(VecDeque::new()),
            redo: Mutex::new(Vec::new()),
            flying: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
            cpu_cost: AtomicU64::new(0),
            cpu_ns: AtomicU64::new(0),
        }
    }
    /// requests that may share a dispatch: one kernel, the same tables, no accumulators (those are the request's own)
    fn key(&self) -> (usize, &[(*const u8, usize, u64)], usize) {
        let own = if self.accs.is_empty() { 0 } else { self as *const Req as usize };
        (self.k as *const KernelDef as usize, &self.tabs, own)
    }
    fn rags(&self) -> impl Iterator<Item = &'static (dyn RagSrc + Sync)> + '_ {
        self.args.iter().filter_map(|a| if let Arg::Rag(r) = a { Some(*r) } else { None })
    }
    fn cols(&self) -> impl Iterator<Item = &'static (dyn ColSrc + Sync)> + '_ {
        self.args.iter().filter_map(|a| if let Arg::Col(c) = a { Some(*c) } else { None })
    }
    fn put_lens(&self) -> impl Iterator<Item = &'static (dyn Fn(usize) -> usize + Sync)> + '_ {
        self.args.iter().filter_map(|a| if let Arg::Put(f) = a { Some(*f) } else { None })
    }
    /// a block of device results: (memory, dispatch index of position 0 (wrapping), positions)
    fn take_ready(&self, w: usize) -> Option<(Arc<SlotMem>, usize, Range<usize>)> {
        let mut q = lock(&self.ready);
        let p = q.front_mut()?;
        let left = p.pos.end - p.next;
        let b = (left / (2 * w)).clamp(16, 1024).min(left);
        let r = p.next..p.next + b;
        p.next += b;
        let got = (p.mem.clone(), p.base.wrapping_sub(p.pos.start), r);
        if p.next == p.pos.end {
            q.pop_front();
        }
        Some(got)
    }
    /// the first position the pool may take, `front` the first not taken: with `device_only` the device's items are left to
    /// it as long as it takes them
    fn floor(&self, front: usize) -> usize {
        if self.dev_only && self.lane.fits(self.k) { front.max(self.n_dev) } else { front }
    }
    fn take_back(&self, w: usize) -> Option<Range<usize>> {
        let mut e = lock(&self.ends);
        let floor = self.floor(e.0);
        let left = e.1.saturating_sub(floor);
        if left == 0 {
            return None;
        }
        let b = (left / (4 * w)).clamp(1, 256);
        e.1 -= b;
        Some(e.1..e.1 + b)
    }
    /// something a pool thread can take now
    fn has_work(&self) -> bool {
        let e = lock(&self.ends);
        self.floor(e.0) < e.1 || !lock(&self.ready).is_empty() || !lock(&self.redo).is_empty()
    }
    fn finished(&self) -> bool {
        let e = lock(&self.ends);
        e.0 == e.1 && self.flying.load(Acquire) == 0 && lock(&self.ready).is_empty() && lock(&self.redo).is_empty()
    }
}

#[derive(Default, Clone, Copy)]
struct Rate {
    /// cost per second; 0 = not measured: the device's chunks beyond their latency, and one pool thread (smoothed)
    gpu: f64,
    cpu: f64,
    /// seconds a chunk takes beyond its cost / `gpu`
    lat: f64,
    /// cost per second of the device's whole chunks, latency included
    whole: f64,
    /// the recent chunks, the older the less: sums of 1, cost, seconds, cost^2, cost * seconds
    sum: [f64; 5],
}

impl Rate {
    /// A chunk done: seconds = lat + cost / gpu fitted to the recent ones.
    fn chunk(&mut self, c: f64, t: f64) {
        for (s, x) in self.sum.iter_mut().zip([1.0, c, t, c * c, c * t]) {
            *s = 0.9 * *s + x;
        }
        let [w, sc, st, scc, sct] = self.sum;
        let (c, t) = (sc / w, st / w);
        let (var, cov) = (scc / w - c * c, sct / w - c * t);
        // the rate without a latency is the least it can be; noise must not make it boundless
        let least = c / t;
        if var > 0.01 * c * c {
            self.gpu = if cov > 0.0 { var / cov } else { f64::MAX };
        }
        self.gpu = self.gpu.clamp(least, 20.0 * least);
        self.lat = t - c / self.gpu;
        self.whole = least;
    }
}

fn smooth(old: f64, x: f64) -> f64 {
    if old == 0.0 {
        x
    } else {
        0.7 * old + 0.3 * x
    }
}

const OPENING: u8 = 0;
const UP: u8 = 1;
const DEAD: u8 = 2;

struct Lane {
    state: AtomicU8,
    name: OnceLock<String>,
    /// shaderInt64 / shaderFloat64
    caps: OnceLock<(bool, bool)>,
    q: Mutex<Vec<Arc<Req>>>,
    cv: Condvar,
    rates: Mutex<HashMap<usize, Rate>>,
    /// kernels tried so far
    verdicts: Mutex<HashMap<usize, Verdict>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Verdict {
    /// its trial runs in a child process, since then
    Trying(Instant),
    Good,
    /// it crashed the driver or computed something else than the CPU: on the pool from then on
    Bad,
}

impl Lane {
    fn fits(&self, k: &KernelDef) -> bool {
        self.state.load(Acquire) == UP && self.caps.get().is_some_and(|&(i, f)| (!k.int64 || i) && (!k.float64 || f)) && self.verdict(k) != Some(Verdict::Bad)
    }
    fn verdict(&self, k: &KernelDef) -> Option<Verdict> {
        lock(&self.verdicts).get(&(k as *const KernelDef as usize)).copied()
    }
    /// A kernel's verdict, the first `Bad` final (and told: `why`); the lane and the waiting calls look again.
    fn judge(&self, k: &KernelDef, v: Verdict, why: &str) {
        {
            let mut m = lock(&self.verdicts);
            let old = m.entry(k as *const KernelDef as usize).or_insert(v);
            if *old == Verdict::Bad {
                return;
            }
            *old = v;
        }
        if v == Verdict::Bad {
            eprintln!("he_gpu: kernel {}: {why}; on the CPU from here", k.name);
        }
        drop(lock(&self.q));
        self.cv.notify_all();
        he_par::global().wake();
    }
    /// Trials that take too long are over.
    fn expire(&self) {
        let late: Vec<usize> = lock(&self.verdicts).iter().filter(|(_, v)| matches!(v, Verdict::Trying(t) if t.elapsed().as_secs_f64() > probe::GIVE_UP_S)).map(|x| *x.0).collect();
        for k in late {
            // SAFETY: the keys are addresses of `KernelDef` statics
            self.judge(unsafe { &*(k as *const KernelDef) }, Verdict::Bad, "no result of its trial");
        }
    }
    /// A pending call whose kernel has not been tried, held (`flying`) until its trial is laid out.
    fn untried(&self) -> Option<Arc<Req>> {
        let q = lock(&self.q);
        let r = q.iter().find(|r| !r.stop.load(Acquire) && self.verdict(r.k).is_none())?;
        r.flying.fetch_add(1, AcqRel);
        Some(r.clone())
    }
    fn register(&self, r: &Arc<Req>) {
        lock(&self.q).push(r.clone());
        self.cv.notify_all();
    }
    fn rate(&self, k: &KernelDef) -> Rate {
        lock(&self.rates).get(&(k as *const KernelDef as usize)).copied().unwrap_or_default()
    }
    fn note_cpu(&self, k: &KernelDef, cost: u64, ns: u64) {
        if ns > 1_000_000 {
            let mut m = lock(&self.rates);
            let r = m.entry(k as *const KernelDef as usize).or_default();
            r.cpu = smooth(r.cpu, cost as f64 / (ns as f64 * 1e-9));
        }
    }
    fn note_gpu(&self, k: &KernelDef, cost: u64, secs: f64) {
        let mut m = lock(&self.rates);
        m.entry(k as *const KernelDef as usize).or_default().chunk(cost as f64, secs.max(1e-4));
    }

    /// The next chunk: from the fronts of the requests of the first one's kernel and tables whose resident tables are up, about
    /// TARGET_S of work but at least FILL items, never past HARD_S, the device's share of what is left, `scr` scratch / put
    /// words or the workgroup limit. Each taken request's `flying` is raised.
    fn take(&self, ready: &HashSet<u64>, scr: u64, range: u64) -> Batch {
        let q = lock(&self.q);
        let usable = |r: &Req| {
            let e = lock(&r.ends);
            !r.stop.load(Acquire) && self.verdict(r.k) == Some(Verdict::Good) && e.0 < e.1.min(r.n_dev) && r.tabs.iter().all(|t| t.2 == 0 || ready.contains(&t.2))
        };
        let Some(first) = q.iter().find(|r| usable(r)) else {
            return Vec::new();
        };
        let k = first.k;
        let key: (usize, Vec<(*const u8, usize, u64)>, usize) = {
            let (a, b, c) = first.key();
            (a, b.to_vec(), c)
        };
        let rate = self.rate(k);
        // one chunk at a time until the kernel is measured
        if rate.gpu == 0.0 && q.iter().any(|r| std::ptr::eq(r.k, k) && r.flying.load(Acquire) > 0) {
            return Vec::new();
        }
        // calls pending side by side have the pool's threads between them
        let width = he_par::width().max(1) as f64 / q.iter().filter(|r| !r.stop.load(Acquire)).count().max(1) as f64;
        let (soft, hard, most) = if rate.gpu > 0.0 { (rate.gpu * TARGET_S, rate.whole * HARD_S, WG * GROUPS_MAX) } else { (f64::MAX, if rate.cpu > 0.0 { rate.cpu * FIRST_S } else { f64::MAX }, FIRST) };
        // no buffer past what a binding spans
        let most = most.min((range / 4 / k.rec.max(k.out_words).max(1) as u64) as usize);
        let mut dwords = 0u64;
        let (mut cost, mut words, mut pwords, mut n) = (0u64, 0u64, 0u64, 0usize);
        let mut out: Batch = Vec::new();
        for r in q.iter() {
            if r.key() != (key.0, &key.1[..], key.2) || !usable(r) {
                continue;
            }
            // the call's own pool rate once it has one, else the kernel's
            let (cc, cn) = (r.cpu_cost.load(Relaxed), r.cpu_ns.load(Relaxed));
            let cpu = if cn > 1_000_000 { cc as f64 / (cn as f64 * 1e-9) } else { rate.cpu } * width;
            let mut e = lock(&r.ends);
            let left = (r.cum[e.1] - r.cum[e.0]) as f64;
            let share = if r.dev_only {
                f64::MAX
            } else if rate.gpu > 0.0 && cpu > 0.0 { (left - rate.lat * cpu) * rate.gpu / (rate.gpu + cpu) } else { left / 2.0 };
            if share <= 0.0 && e.0 > 0 {
                continue;
            }
            let lens: Vec<_> = r.put_lens().collect();
            let rags: Vec<_> = r.rags().collect();
            let mut plens: Vec<u32> = Vec::new();
            let (start, mut j, before) = (e.0, e.0, cost);
            let full = loop {
                if j == e.1.min(r.n_dev) {
                    break false;
                }
                let i = r.perm[j] as usize;
                let c = r.cum[j + 1] - r.cum[j];
                let w: u64 = k.scrs.iter().map(|&(ri, add, ww)| (rags[ri as usize].elems(i) as u64 + add as u64) * ww as u64).sum();
                let pl: Vec<u32> = lens.iter().map(|f| f(i) as u32).collect();
                let pw: u64 = pl.iter().zip(k.puts).map(|(&l, &(_, ww))| l as u64 * ww as u64).sum();
                let dw: u64 = rags.iter().zip(k.rags).map(|(s, &(_, b))| (s.elems(i) as u64 * b as u64).div_ceil(4)).sum();
                let next = (cost + c) as f64;
                let mine = (cost - before + c) as f64;
                if n > 0 && ((next > soft && n >= FILL) || next > hard || (mine > share && j > start) || words + w > scr || (dwords + dw) * 4 > range || pwords + pw > scr || n == most) {
                    break true;
                }
                plens.extend(pl);
                cost += c;
                words += w;
                dwords += dw;
                pwords += pw;
                n += 1;
                j += 1;
            };
            if j > start {
                e.0 = j;
                r.flying.fetch_add(1, AcqRel);
                out.push(Take { req: r.clone(), pos: start..j, plens });
            }
            if full {
                break;
            }
        }
        out
    }
}

struct Take {
    req: Arc<Req>,
    pos: Range<usize>,
    /// put lengths (elements), item by item, put by put
    plens: Vec<u32>,
}
type Batch = Vec<Take>;

static LANE: OnceLock<Option<&'static Lane>> = OnceLock::new();

/// The process is ending: the lane finishes its submits and makes no more Vulkan calls; and whether it has done so.
static STOP: AtomicBool = AtomicBool::new(false);
static STOPPED: AtomicBool = AtomicBool::new(false);

/// Exit handler, registered once the driver is loaded, so it runs before the driver's own: a Vulkan call of the lane (freeing
/// a table, a late submit) beside the driver's teardown is a crash after all the work is done. (On Windows the lane's thread is
/// ended before the driver's teardown.)
#[cfg(unix)]
extern "C" fn stop_lane() {
    STOP.store(true, Release);
    if let Some(Some(l)) = LANE.get() {
        l.cv.notify_all();
    }
    let t = Instant::now();
    while !STOPPED.load(Acquire) && t.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[cfg(unix)]
fn stop_at_exit() {
    unsafe extern "C" {
        fn atexit(f: extern "C" fn()) -> i32;
    }
    // SAFETY: the C library's own function, given a handler that does not unwind
    unsafe { atexit(stop_lane) };
}
#[cfg(not(unix))]
fn stop_at_exit() {}

/// The lane, started at the first use: `HE_GPU` = off / 0 / cpu keeps every kernel on the pool (dev::pick for the rest). It
/// opens the device on its own thread; until then calls run on the pool.
fn lane() -> Option<&'static Lane> {
    *LANE.get_or_init(|| {
        let want = std::env::var("HE_GPU").unwrap_or_default();
        if matches!(want.to_ascii_lowercase().as_str(), "0" | "off" | "no" | "cpu" | "false") || he_par::width() == 0 {
            return None;
        }
        let lane: &'static Lane = Box::leak(Box::new(Lane {
            state: AtomicU8::new(OPENING),
            name: OnceLock::new(),
            caps: OnceLock::new(),
            q: Mutex::new(Vec::new()),
            cv: Condvar::new(),
            rates: Mutex::new(HashMap::new()),
            verdicts: Mutex::new(HashMap::new()),
        }));
        let spawned = std::thread::Builder::new().name("he_gpu".into()).spawn(move || match Ctx::new(&want) {
            Ok(ctx) => {
                let kind = if ctx.gpu.integrated { "integrated" } else { "discrete" };
                let _ = lane.name.set(format!("{} ({kind})", ctx.gpu.name));
                let _ = lane.caps.set((ctx.gpu.int64, ctx.gpu.float64));
                stop_at_exit();
                lane.state.store(UP, Release);
                serve(lane, ctx);
                STOPPED.store(true, Release);
            }
            Err(e) => {
                if want.eq_ignore_ascii_case("list") || e.ends_with(SHORT) {
                    eprintln!("he_gpu: {e}");
                }
                lane.state.store(DEAD, Release);
                lock(&UPS).pending.clear();
                he_par::global().wake();
            }
        });
        if spawned.is_err() {
            lane.state.store(DEAD, Release);
        }
        Some(lane)
    })
}

/// Resident tables: uploads queued (id, bytes, length, bytes copied) and tables dropped since (their device copies freed).
struct Ups {
    pending: VecDeque<(u64, usize, usize, usize)>,
    gone: Vec<u64>,
}
static UPS: Mutex<Ups> = Mutex::new(Ups { pending: VecDeque::new(), gone: Vec::new() });

/// Queue a resident table's upload (`Resident::new`).
pub(crate) fn upload(id: u64, b: &[u8]) {
    if let Some(l) = lane().filter(|l| l.state.load(Acquire) != DEAD) {
        lock(&UPS).pending.push_back((id, b.as_ptr() as usize, b.len(), 0));
        let _q = lock(&l.q);
        l.cv.notify_all();
    }
}

/// A resident table is dropped: its upload ends (after a piece being copied from it), its device copy is freed.
pub(crate) fn release(id: u64) {
    if LANE.get().is_some_and(|l| l.is_some()) {
        let mut u = lock(&UPS);
        u.pending.retain(|x| x.0 != id);
        u.gone.push(id);
    }
}

enum Flight {
    Run { batch: Batch, cost: u64, n: usize, n_put: usize, t0: Instant },
    Up { id: u64, last: bool },
}

fn serve(lane: &'static Lane, mut ctx: Ctx) {
    let trace = std::env::var_os("HE_GPU_TRACE").is_some();
    let mut fly: Vec<Option<(Flight, Instant)>> = (0..SLOTS).map(|_| None).collect();
    let mut held: Vec<Weak<SlotMem>> = (0..SLOTS).map(|_| Weak::new()).collect();
    loop {
        let stop = STOP.load(Acquire);
        if stop && fly.iter().all(|f| f.is_none()) {
            // The process is ending: this thread stays as it is and frees nothing. Its end runs the driver's per-thread
            // teardown beside the driver's own exit handler; seen 2026-12-30 with NVIDIA 580 on Linux: the two lock each
            // other, a driver thread spins and the process never ends, after all the output is written.
            STOPPED.store(true, Release);
            loop {
                std::thread::park();
            }
        }
        // (a net for builds that unwind; nothing in here is meant to panic)
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<(), String> {
            // finished submits: results to their requests
            for s in 0..SLOTS {
                let Some((f, t)) = fly[s].take() else { continue };
                let done = ctx.gpu.done(s);
                if !matches!(done, Ok(true)) {
                    let late = t.elapsed().as_secs_f64() > GONE_S;
                    fly[s] = Some((f, t));
                    match done {
                        Err(e) => return Err(e),
                        _ if late => return Err("GPU timeout".into()),
                        _ => continue,
                    }
                }
                match f {
                    Flight::Run { batch, cost, n, n_put, t0 } => {
                        let secs = t0.elapsed().as_secs_f64();
                        let Some(k) = batch.first().map(|b| b.req.k) else { continue };
                        let device = t.elapsed().as_secs_f64();
                        let ta = Instant::now();
                        match ctx.audit(s, &batch, n, n_put, secs) {
                            Ok(mem) if lane.verdict(k) == Some(Verdict::Good) => {
                                if trace {
                                    eprintln!("he_gpu: {} {n} items, cost {:.3e}: {:.1} ms (device {:.1}, audit {:.3})", k.name, cost as f64, secs * 1e3, device * 1e3, ta.elapsed().as_secs_f64() * 1e3);
                                }
                                lane.note_gpu(k, cost, secs);
                                match ctx.hand_back(s, mem, batch) {
                                    Ok(w) => held[s] = w,
                                    Err((e, batch)) => {
                                        fail(&batch);
                                        return Err(e);
                                    }
                                }
                            }
                            // dropped while this chunk was running
                            Ok(_) => fail(&batch),
                            Err(e) => {
                                probe::forget(&ctx.record(k));
                                lane.judge(k, Verdict::Bad, &e);
                                fail(&batch);
                            }
                        }
                    }
                    Flight::Up { id, last } => {
                        if last {
                            ctx.ready.insert(id);
                        }
                    }
                }
            }
            let up: Vec<u64> = fly.iter().filter_map(|f| if let Some((Flight::Up { id, .. }, _)) = f { Some(*id) } else { None }).collect();
            if !stop {
                ctx.drop_gone(&up);
            }
            lane.expire();
            if let Some(r) = if stop { None } else { lane.untried() } {
                ctx.try_out(lane, &r);
                r.flying.fetch_sub(1, AcqRel);
                he_par::global().wake();
            }
            // a free slot: the next chunk, else the next piece of an upload
            if let Some(s) = (0..SLOTS).find(|&s| !stop && fly[s].is_none() && held[s].strong_count() == 0) {
                let batch = lane.take(&ctx.ready, ctx.scr_words, ctx.gpu.max_range);
                if !batch.is_empty() {
                    let t0 = Instant::now();
                    match ctx.pack(s, &batch) {
                        Ok((cost, n, n_put)) => fly[s] = Some((Flight::Run { batch, cost, n, n_put, t0 }, Instant::now())),
                        Err(e) => {
                            fail(&batch);
                            return Err(e);
                        }
                    }
                    return Ok(());
                }
                if let Some(f) = ctx.upload_piece(s)? {
                    fly[s] = Some((f, Instant::now()));
                    return Ok(());
                }
            }
            // nothing to start: wait for the device, or for news (a call, a freed slot, an upload)
            let flying: Vec<usize> = (0..SLOTS).filter(|&s| fly[s].is_some()).collect();
            if flying.is_empty() {
                let q = lock(&lane.q);
                let _ = lane.cv.wait_timeout(q, Duration::from_millis(50));
            } else {
                ctx.gpu.wait_any(&flying, 500_000)?;
            }
            Ok(())
        }));
        let e = match r {
            Ok(Ok(())) => continue,
            Ok(Err(e)) => e,
            Err(_) => "the lane panicked".to_string(),
        };
        eprintln!("he_gpu: {e}; kernels on the CPU from here");
        lane.state.store(DEAD, Release);
        for (f, _) in fly.iter_mut().filter_map(|x| x.take()) {
            if let Flight::Run { batch, .. } = f {
                fail(&batch);
            }
        }
        lock(&UPS).pending.clear();
        he_par::global().wake();
        return;
    }
}

/// A chunk the device did not finish: its items to the pool.
fn fail(batch: &Batch) {
    for t in batch {
        lock(&t.req.redo).extend(t.pos.clone());
        t.req.flying.fetch_sub(1, AcqRel);
    }
    he_par::global().wake();
}

const B_ITEMS: usize = 0;
const B_DATA: usize = 1;
const B_UNI: usize = 2;
const B_OUT: usize = 3;
const B_SCR: usize = 4;
const B_GRP: usize = 5;
const B_PUT: usize = 6;
const B_TAB: usize = 7;

/// slices deduplicated by address: a multiplicative hash is enough
#[derive(Default)]
struct AddrHash(u64);
impl Hasher for AddrHash {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, b: &[u8]) {
        b.iter().for_each(|&x| self.write_u64(x as u64));
    }
    fn write_u64(&mut self, x: u64) {
        self.0 = (self.0.rotate_left(29) ^ x).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    fn write_usize(&mut self, x: usize) {
        self.write_u64(x as u64);
    }
}

/// host -> device copies (source, destination, bytes, destination offset), device -> host (bytes)
type Up<'a> = (&'a Buf, &'a Buf, u64, u64);
type Down<'a> = (&'a Buf, &'a Buf, u64);

/// A batch as laid out.
struct Laid {
    cost: u64,
    n: usize,
    n_put: usize,
    groups: usize,
    scr_words: u64,
    /// buffers with contents: (B_*, words)
    up: Vec<(usize, usize)>,
}

/// Where a batch is laid out: a slot's mapped buffers, or plain memory (a trial).
trait Mem {
    /// buffer `i` as `n` words; asked for once per batch and buffer
    fn words(&mut self, i: usize, n: usize) -> Result<&'static mut [u32], String>;
    /// the resident table is on the device already
    fn holds(&self, id: u64) -> bool;
    /// the most bytes one buffer may have
    fn range(&self) -> u64;
}

struct Slot<'a>(&'a mut Ctx, usize);
impl Mem for Slot<'_> {
    fn words(&mut self, i: usize, n: usize) -> Result<&'static mut [u32], String> {
        self.0.words(self.1, i, n)
    }
    fn holds(&self, id: u64) -> bool {
        id != 0
    }
    fn range(&self) -> u64 {
        self.0.gpu.max_range
    }
}

#[derive(Default)]
struct Heap(Vec<Vec<u32>>);
impl Mem for Heap {
    fn words(&mut self, i: usize, n: usize) -> Result<&'static mut [u32], String> {
        if self.0.len() <= i {
            self.0.resize_with(i + 1, Vec::new);
        }
        self.0[i] = vec![0; n];
        // SAFETY: the vector's own buffer, which stays where it is; it is read only after `lay`, when the slice is gone
        Ok(unsafe { std::slice::from_raw_parts_mut(self.0[i].as_mut_ptr(), n) })
    }
    fn holds(&self, _: u64) -> bool {
        false
    }
    fn range(&self) -> u64 {
        1 << 30
    }
}

/// Lay a batch out: records, rag words, uniforms, puts, scratch bases, tables and accumulators.
fn lay(batch: &Batch, mem: &mut dyn Mem) -> Result<Laid, String> {
    let first = &batch.first().ok_or("an empty batch")?.req;
    let k = first.k;
    let range = mem.range();
    let fits = |words: u64, what: &str| if words * 4 <= range { Ok(words as usize) } else { Err(format!("kernel {}: {} MB of {what} in one dispatch", k.name, words >> 18)) };
    let rec = k.rec as usize;
    let n: usize = batch.iter().map(|t| t.pos.len()).sum();
    fits(n as u64 * k.out_words as u64, "results")?;
    let n_items = fits(n as u64 * rec as u64, "items")?;
    let items = mem.words(B_ITEMS, n_items)?;
    items.fill(0);
    // rags: each distinct slice once, word-aligned (offsets first, then the copies)
    let mut distinct: Vec<(*const u8, usize, u32)> = Vec::new();
    let mut d_words = 0u64;
    for (ri, &(slot, _)) in k.rags.iter().enumerate() {
        let mut at: HashMap<(usize, usize), u32, BuildHasherDefault<AddrHash>> = HashMap::default();
        let mut j = 0;
        for t in batch {
            let src = t.req.rags().nth(ri).ok_or("a rag is missing")?;
            for pos in t.pos.clone() {
                let i = t.req.perm[pos] as usize;
                let b = src.bytes(i);
                let off = *at.entry((b.as_ptr() as usize, b.len())).or_insert_with(|| {
                    let o = d_words as u32;
                    distinct.push((b.as_ptr(), b.len(), o));
                    d_words += b.len().div_ceil(4) as u64;
                    o
                });
                items[j * rec + slot as usize] = off;
                items[j * rec + slot as usize + 1] = src.elems(i) as u32;
                j += 1;
            }
        }
    }
    let n_data = fits(d_words, "slices")?;
    let data = mem.words(B_DATA, n_data)?;
    for &(p, len, o) in &distinct {
        let dst = &mut data[o as usize..o as usize + len.div_ceil(4)];
        if let Some(l) = dst.last_mut() {
            *l = 0;
        }
        // SAFETY: the caller's slice (pending request), into its words
        unsafe { std::ptr::copy_nonoverlapping(p, dst.as_mut_ptr() as *mut u8, len) };
    }
    // columns, uniform bases, puts
    let n_uni = batch.iter().map(|t| t.req.uni.len()).sum::<usize>().max(1);
    let uni = mem.words(B_UNI, n_uni)?;
    let (mut j, mut u0, mut p0, mut cost) = (0usize, 0usize, 0u64, 0u64);
    for t in batch {
        let r = &t.req;
        uni[u0..u0 + r.uni.len()].copy_from_slice(&r.uni);
        let cols: Vec<_> = r.cols().collect();
        for (q, pos) in t.pos.clone().enumerate() {
            let i = r.perm[pos] as usize;
            let rw = &mut items[j * rec..(j + 1) * rec];
            rw[0] = u0 as u32;
            for (c, &(slot, w)) in cols.iter().zip(k.cols) {
                c.put(i, &mut rw[slot as usize..(slot + w) as usize]);
            }
            for (&(slot, w), &len) in k.puts.iter().zip(&t.plens[q * k.puts.len()..]) {
                rw[slot as usize] = p0 as u32;
                rw[slot as usize + 1] = len;
                p0 += len as u64 * w as u64;
            }
            j += 1;
        }
        cost += r.cum[t.pos.end] - r.cum[t.pos.start];
        u0 += r.uni.len();
    }
    let n_put = fits(p0, "puts")?.max(1);
    mem.words(B_PUT, n_put)?.fill(0);
    // scratch: per workgroup and scratch parameter, 64 lanes x the group's longest
    let ns = k.scrs.len();
    let groups = n.div_ceil(WG);
    let n_grp = (groups * ns).max(1);
    let grp = mem.words(B_GRP, n_grp)?;
    let mut base = 0u64;
    if ns > 0 {
        let mut lens: Vec<u64> = Vec::with_capacity(n * ns);
        for t in batch {
            let rags: Vec<_> = t.req.rags().collect();
            for pos in t.pos.clone() {
                let i = t.req.perm[pos] as usize;
                lens.extend(k.scrs.iter().map(|&(r, add, w)| (rags[r as usize].elems(i) as u64 + add as u64) * w as u64));
            }
        }
        for (g, group) in lens.chunks(WG * ns).enumerate() {
            for sc in 0..ns {
                grp[g * ns + sc] = base as u32;
                base += WG as u64 * group.iter().skip(sc).step_by(ns).max().copied().unwrap_or(0);
            }
        }
        fits(base, "scratch")?;
    }
    let mut up = vec![(B_ITEMS, n_items), (B_DATA, n_data), (B_UNI, n_uni), (B_GRP, n_grp), (B_PUT, n_put)];
    // tables: resident ones are up (`take`), the others copied with every dispatch; accumulators start at zero
    for (t, &(p, len, id)) in first.tabs.iter().enumerate() {
        if mem.holds(id) {
            continue;
        }
        let nw = fits(len.div_ceil(4) as u64, "tables")?.max(1);
        let w = mem.words(B_TAB + t, nw)?;
        // SAFETY: the table of a pending request
        unsafe { std::ptr::copy_nonoverlapping(p, w.as_mut_ptr() as *mut u8, len) };
        up.push((B_TAB + t, nw));
    }
    for (a, v) in first.accs.iter().enumerate() {
        let (i, nw) = (B_TAB + k.n_tab as usize + a, v.len().max(1));
        mem.words(i, nw)?.fill(0);
        up.push((i, nw));
    }
    Ok(Laid { cost, n, n_put, groups, scr_words: base, up })
}

pub(crate) struct Ctx {
    gpu: Gpu,
    kernels: HashMap<usize, Kernel>,
    /// per slot: mapped host buffers and their device copies (none when direct), by B_*
    host: Vec<Vec<Option<Buf>>>,
    dev: Vec<Vec<Option<Buf>>>,
    /// resident tables by id, and those fully uploaded
    resident: HashMap<u64, Buf>,
    ready: HashSet<u64>,
    /// scratch words one dispatch may use
    scr_words: u64,
    /// chunks audited (moves the audited positions)
    audits: u64,
    /// every item of every chunk is audited (`HE_GPU_AUDIT=all`), to check a kernel
    audit_all: bool,
}

/// `n` words of a mapped buffer
///
/// # Safety
/// `b` is mapped and holds at least n words; no submit is using it
unsafe fn words<'a>(b: &Buf, n: usize) -> &'a mut [u32] {
    // SAFETY: the caller's
    unsafe { std::slice::from_raw_parts_mut(b.ptr as *mut u32, n) }
}

/// buffer `i` of a slot's list
fn at(v: &[Option<Buf>], i: usize) -> Result<&Buf, String> {
    v.get(i).and_then(|b| b.as_ref()).ok_or_else(|| format!("buffer {i} is not there"))
}

impl Ctx {
    pub fn new(want: &str) -> Result<Ctx, String> {
        let gpu = Gpu::open(want)?;
        let scr_words = gpu.max_range.min(1 << 30) / 4;
        let none = || (0..SLOTS).map(|_| Vec::new()).collect();
        Ok(Ctx { gpu, kernels: HashMap::new(), host: none(), dev: none(), resident: HashMap::new(), ready: HashSet::new(), scr_words, audits: 0, audit_all: std::env::var("HE_GPU_AUDIT").is_ok_and(|v| v == "all") })
    }

    /// buffer `i` of slot `s` holds at least `bytes`: scratch on the device only; the rest a mapped host buffer (and a device
    /// copy unless direct)
    fn ensure(&mut self, s: usize, i: usize, bytes: u64) -> Result<(), String> {
        if self.host[s].len() <= i {
            self.host[s].resize_with(i + 1, || None);
            self.dev[s].resize_with(i + 1, || None);
        }
        let size = bytes.max(4096).next_power_of_two();
        let need_host = i != B_SCR;
        let need_dev = i == B_SCR || !self.gpu.direct;
        if need_host && self.host[s][i].as_ref().is_none_or(|b| b.size < bytes) {
            if let Some(b) = self.host[s][i].take() {
                self.gpu.free(b);
            }
            self.host[s][i] = Some(self.gpu.buffer(size, true)?);
        }
        if need_dev && self.dev[s][i].as_ref().is_none_or(|b| b.size < bytes) {
            if let Some(b) = self.dev[s][i].take() {
                self.gpu.free(b);
            }
            self.dev[s][i] = Some(self.gpu.buffer(size, false)?);
        }
        Ok(())
    }

    /// the mapped host buffer `i` of slot `s` as `n` words (sized first)
    fn words(&mut self, s: usize, i: usize, n: usize) -> Result<&'static mut [u32], String> {
        self.ensure(s, i, (n * 4) as u64)?;
        // SAFETY: mapped, at least n words; the slot is free (not submitted, no piece reads it), and the slice is not used
        // after the buffer could be replaced (each buffer is sized once per pack, before its slice is taken)
        Ok(unsafe { words(at(&self.host[s], i)?, n) })
    }

    /// free the device copies of dropped tables (not those a submitted upload is still writing)
    fn drop_gone(&mut self, busy: &[u64]) {
        let mut u = lock(&UPS);
        let gone = std::mem::take(&mut u.gone);
        u.gone.extend(gone.iter().filter(|id| busy.contains(id)));
        drop(u);
        for id in gone.into_iter().filter(|id| !busy.contains(id)) {
            self.ready.remove(&id);
            if let Some(b) = self.resident.remove(&id) {
                self.gpu.free(b);
            }
        }
    }

    /// The next piece of the first queued upload, into slot `s` (direct: copied in place, no submit).
    fn upload_piece(&mut self, s: usize) -> Result<Option<Flight>, String> {
        // the lock is held while copying from the table: its owner's drop (`release`) waits for it
        let mut u = lock(&UPS);
        let Some(&(id, p, len, done)) = u.pending.front() else { return Ok(None) };
        let bytes = (len.div_ceil(4).max(1) * 4) as u64;
        if !self.resident.contains_key(&id) {
            let b = self.gpu.buffer(bytes, self.gpu.direct)?;
            self.resident.insert(id, b);
        }
        let m = (len - done).min(UP_PIECE);
        let last = done + m == len;
        if last {
            u.pending.pop_front();
        } else if let Some(f) = u.pending.front_mut() {
            f.3 += m;
        }
        if self.gpu.direct {
            let dst = self.table(id)?.ptr;
            // SAFETY: the table lives (its drop waits for this lock); the buffer holds len bytes
            unsafe { std::ptr::copy_nonoverlapping((p as *const u8).add(done), dst.add(done), m) };
            if last {
                self.ready.insert(id);
            }
            return Ok(None);
        }
        let stage = self.words(s, B_DATA, m.div_ceil(4))?;
        // SAFETY: as above; the staging buffer holds m bytes
        unsafe { std::ptr::copy_nonoverlapping((p as *const u8).add(done), stage.as_mut_ptr() as *mut u8, m) };
        drop(u);
        let up = [(at(&self.host[s], B_DATA)?, self.table(id)?, m.div_ceil(4) as u64 * 4, done as u64)];
        self.gpu.submit(s, None, &[], &[], 0, &up, &[])?;
        Ok(Some(Flight::Up { id, last }))
    }

    fn table(&self, id: u64) -> Result<&Buf, String> {
        self.resident.get(&id).ok_or_else(|| "a resident table is not there".to_string())
    }

    /// Lay the batch out in slot `s`'s buffers and submit it; (cost, items, put words).
    fn pack(&mut self, s: usize, batch: &Batch) -> Result<(u64, usize, usize), String> {
        let l = lay(batch, &mut Slot(self, s))?;
        let first = &batch.first().ok_or("an empty batch")?.req;
        let k = first.k;
        let kid = k as *const KernelDef as usize;
        let n_out = l.n * k.out_words as usize;
        self.ensure(s, B_OUT, n_out as u64 * 4)?;
        self.ensure(s, B_SCR, l.scr_words * 4)?;
        let mut down = vec![(B_OUT, n_out), (B_PUT, l.n_put)];
        down.extend(first.accs.iter().zip(B_TAB + k.n_tab as usize..).map(|(v, i)| (i, v.len().max(1))));
        let n_bind = B_TAB + (k.n_tab + k.n_acc) as usize;
        let ids: Vec<u64> = (0..n_bind).map(|i| i.checked_sub(B_TAB).and_then(|t| first.tabs.get(t)).map_or(0, |t| t.2)).collect();
        if !self.kernels.contains_key(&kid) {
            let kern = self.gpu.kernel(k.spirv, n_bind as u32, 4)?;
            self.kernels.insert(kid, kern);
        }
        let kern = self.kernels.get(&kid).ok_or("the kernel is not there")?;
        self.submit(s, kern, l.n, l.groups, &ids, &l.up, &down)?;
        Ok((l.cost, l.n, l.n_put))
    }

    /// Dispatch on slot `s`'s buffers (`ids`: per binding a resident table's, or 0), the words of `up` copied to the device
    /// before and those of `down` back after it.
    #[allow(clippy::too_many_arguments)]
    fn submit(&self, s: usize, kern: &Kernel, n: usize, groups: usize, ids: &[u64], up: &[(usize, usize)], down: &[(usize, usize)]) -> Result<(), String> {
        let direct = self.gpu.direct;
        let (host, dev) = (&self.host[s], &self.dev[s]);
        let binds: Vec<&Buf> = ids
            .iter()
            .enumerate()
            .map(|(i, &id)| match id {
                0 if direct && i != B_SCR => at(host, i),
                0 => at(dev, i),
                id => self.table(id),
            })
            .collect::<Result<_, _>>()?;
        let (mut ups, mut downs): (Vec<Up>, Vec<Down>) = (Vec::new(), Vec::new());
        if !direct {
            for &(i, w) in up {
                ups.push((at(host, i)?, at(dev, i)?, w as u64 * 4, 0));
            }
            for &(i, w) in down {
                downs.push((at(dev, i)?, at(host, i)?, w as u64 * 4));
            }
        }
        self.gpu.submit(s, Some(kern), &binds, &(n as u32).to_le_bytes(), groups as u32, &ups, &downs)
    }

    /// The other side of `try_out`, in the child process: the job's module compiled, and run on its buffers.
    pub fn trial(&mut self, job: &probe::Job) -> Result<Vec<Vec<u32>>, String> {
        let kern = self.gpu.kernel(&job.spirv, job.binds.len() as u32, 4)?;
        if job.groups == 0 {
            return Ok(Vec::new());
        }
        let (mut up, mut down) = (Vec::new(), Vec::new());
        for (i, b) in job.binds.iter().enumerate() {
            if i == B_SCR {
                self.ensure(0, i, b.words as u64 * 4)?;
                continue;
            }
            let w = self.words(0, i, b.words.max(b.up.len()))?;
            w[..b.up.len()].copy_from_slice(&b.up);
            if !b.up.is_empty() {
                up.push((i, b.up.len()));
            }
            if b.down {
                down.push((i, b.words));
            }
        }
        self.submit(0, &kern, job.n as usize, job.groups as usize, &vec![0; job.binds.len()], &up, &down)?;
        while !self.gpu.done(0)? {
            self.gpu.wait_any(&[0], 100_000_000)?;
        }
        // SAFETY: the submit is done; the buffers hold their words
        down.iter().map(|&(i, w)| Ok(unsafe { words(at(&self.host[0], i)?, w) }.to_vec())).collect()
    }

    /// The name of a kernel's passed trial on this device.
    fn record(&self, k: &KernelDef) -> String {
        probe::record(&self.gpu.id, k.name, k.spirv)
    }

    /// A kernel seen for the first time: passed before, or its trial begins (DESIGN.md): the first items of the call computed
    /// here and laid out, a side thread to run them in a child process and compare.
    fn try_out(&self, lane: &'static Lane, req: &Arc<Req>) {
        let k = req.k;
        if let Some(d) = std::env::var_os("HE_GPU_DUMP") {
            let b: Vec<u8> = k.spirv.iter().flat_map(|w| w.to_le_bytes()).collect();
            let _ = std::fs::write(std::path::Path::new(&d).join(format!("{}.spv", k.name)), b);
        }
        let rec = self.record(k);
        if probe::passed(&rec) {
            return lane.judge(k, Verdict::Good, "");
        }
        if !probe::able() {
            return lane.judge(k, Verdict::Bad, "no child process can try it (he_gpu is not part of the executable)");
        }
        let t = Instant::now();
        let sums = audit::accs(req.accs.iter().map(|v| v.len()));
        let size = req.tabs.iter().map(|t| t.1).sum::<usize>() + req.accs.iter().map(|v| v.len() * 4).sum::<usize>();
        let most = if size <= TRY_TABLES { TRY_ITEMS.min(req.n_dev) } else { 0 };
        let mut wants = Vec::new();
        while wants.len() < most && (wants.is_empty() || t.elapsed().as_secs_f64() < TRY_S) {
            wants.push(audit::want(k, req.raw, req.perm[wants.len()] as usize, &sums));
        }
        let (job, n) = match self.job(req, wants.len()) {
            Ok(j) => (j, wants.len()),
            Err(e) => return lane.judge(k, Verdict::Bad, &e),
        };
        lane.judge(k, Verdict::Trying(Instant::now()), "");
        let trace = std::env::var_os("HE_GPU_TRACE").is_some();
        let side = move || {
            let r = probe::run(&job).and_then(|down| if n == 0 { Ok(()) } else { compare(k, &job, &down, &wants, &sums) });
            if trace {
                eprintln!("he_gpu: trial of {} ({n} items): {:.0} ms, {}", k.name, t.elapsed().as_secs_f64() * 1e3, if r.is_ok() { "passed" } else { "failed" });
            }
            match r {
                Ok(()) => {
                    probe::remember(&rec);
                    lane.judge(k, Verdict::Good, "")
                }
                Err(e) => lane.judge(k, Verdict::Bad, &e),
            }
        };
        if let Err(e) = std::thread::Builder::new().name("he_gpu trial".into()).spawn(side) {
            lane.judge(k, Verdict::Bad, &format!("no trial: {e}"));
        }
    }

    /// The trial of the first `n` items of a call (0: the module is only compiled).
    fn job(&self, req: &Arc<Req>, n: usize) -> Result<probe::Job, String> {
        let k = req.k;
        let n_bind = B_TAB + (k.n_tab + k.n_acc) as usize;
        let mut binds: Vec<probe::Bind> = (0..n_bind).map(|_| probe::Bind { up: Vec::new(), words: 1, down: false }).collect();
        let mut groups = 0;
        if n > 0 {
            let lens: Vec<_> = req.put_lens().collect();
            let plens = (0..n).flat_map(|j| lens.iter().map(move |f| (j, f))).map(|(j, f)| f(req.perm[j] as usize) as u32).collect();
            let mut mem = Heap::default();
            let l = lay(&vec![Take { req: req.clone(), pos: 0..n, plens }], &mut mem)?;
            groups = l.groups as u32;
            for (i, up) in mem.0.into_iter().enumerate() {
                binds[i].words = up.len().max(1);
                binds[i].up = up;
                binds[i].down = i == B_PUT || i >= B_TAB + k.n_tab as usize;
            }
            binds[B_OUT] = probe::Bind { up: Vec::new(), words: (n * k.out_words as usize).max(1), down: true };
            binds[B_SCR].words = l.scr_words.max(1) as usize;
        }
        Ok(probe::Job { spirv: k.spirv.to_vec(), n: n as u32, groups, binds })
    }

    /// The results of slot `s`'s finished dispatch, some of its items compared with the CPU (`secs`: the chunk's time).
    fn audit(&mut self, s: usize, batch: &Batch, n: usize, n_put: usize, secs: f64) -> Result<SlotMem, String> {
        let first = &batch.first().ok_or("an empty batch")?.req;
        let k = first.k;
        let host = &self.host[s];
        let mem = SlotMem {
            out: at(host, B_OUT)?.ptr as *const u32,
            ow: k.out_words as usize,
            items: at(host, B_ITEMS)?.ptr as *const u32,
            rec: k.rec as usize,
            put: at(host, B_PUT)?.ptr as *const u32,
            n_put,
        };
        self.audits += 1;
        let t0 = Instant::now();
        let mut slowest = (0u128, 0usize);
        let sums = audit::accs(first.accs.iter().map(|v| v.len()));
        let picked: Box<dyn Iterator<Item = usize>> = if self.audit_all { Box::new(0..n) } else { Box::new(audit::spread(n, self.audits.wrapping_mul(0x9e37_79b9_7f4a_7c15))) };
        for (done, mut j) in picked.enumerate() {
            if !self.audit_all && done >= 2 && t0.elapsed().as_secs_f64() > AUDIT_SHARE * secs {
                break;
            }
            let g = mem.got(k, j);
            let Some((t, pos)) = batch.iter().find_map(|t| {
                let hit = (j < t.pos.len()).then_some((t, t.pos.start + j));
                j = j.saturating_sub(t.pos.len());
                hit
            }) else {
                continue;
            };
            let i = t.req.perm[pos] as usize;
            let t1 = Instant::now();
            let want = audit::want(k, t.req.raw, i, &sums);
            slowest = slowest.max((t1.elapsed().as_nanos(), i));
            if let Some(e) = audit::differ(k, &want, &g) {
                return Err(format!("item {i} is {e}"));
            }
        }
        if self.audit_all {
            eprintln!("he_gpu: {}: all {n} items as on the CPU, mean {:.4} ms there, the slowest {:.4} ms (item {})", k.name, t0.elapsed().as_secs_f64() * 1e3 / n.max(1) as f64, slowest.0 as f64 * 1e-6, slowest.1);
        }
        Ok(mem)
    }

    /// An audited dispatch of slot `s`: accumulator sums into the caller's arrays, the results to the requests as pieces. The
    /// slot is free again once the returned `Weak` is dead.
    fn hand_back(&mut self, s: usize, mem: SlotMem, batch: Batch) -> Result<Weak<SlotMem>, (String, Batch)> {
        if let Some(first) = batch.first().map(|b| b.req.clone()) {
            let bufs: Result<Vec<&Buf>, String> = (0..first.accs.len()).map(|a| at(&self.host[s], B_TAB + first.k.n_tab as usize + a)).collect();
            let bufs = match bufs {
                Ok(b) => b,
                Err(e) => return Err((e, batch)),
            };
            for (v, b) in first.accs.iter().zip(bufs) {
                // SAFETY: the submit is done; the buffer holds the accumulator's words
                for (d, &x) in v.iter().zip(unsafe { words(b, v.len()) }.iter()) {
                    if x != 0 {
                        d.fetch_add(x, Relaxed);
                    }
                }
            }
        }
        let mem = Arc::new(mem);
        let mut base = 0;
        for t in batch {
            let len = t.pos.len();
            lock(&t.req.ready).push_back(Piece { next: t.pos.start, base, pos: t.pos, mem: mem.clone() });
            t.req.flying.fetch_sub(1, AcqRel);
            base += len;
        }
        let weak = Arc::downgrade(&mem);
        drop(mem);
        he_par::global().wake();
        Ok(weak)
    }
}

/// A trial's results against the CPU's: every item's, and the accumulators'.
fn compare(k: &'static KernelDef, job: &probe::Job, down: &[Vec<u32>], wants: &[audit::Want], sums: &[Vec<std::sync::atomic::AtomicU32>]) -> Result<(), String> {
    let [out, put, accs @ ..] = down else { return Err("results of its trial are missing".into()) };
    let (ow, rec) = (k.out_words as usize, k.rec as usize);
    for (j, w) in wants.iter().enumerate() {
        let (Some(out), Some(rec)) = (out.get(j * ow..(j + 1) * ow), job.binds[B_ITEMS].up.get(j * rec..(j + 1) * rec)) else {
            return Err("results of its trial are missing".into());
        };
        if let Some(e) = audit::differ(k, w, &Got { k, out, rec, put }) {
            return Err(format!("item {j} of its trial is {e}"));
        }
    }
    let same = accs.len() == sums.len() && accs.iter().zip(sums).all(|(d, c)| c.iter().zip(d).all(|(c, d)| c.load(Relaxed) == *d));
    if same { Ok(()) } else { Err("other sums in its trial".into()) }
}
