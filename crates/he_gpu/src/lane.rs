//! `Launch`: where a call runs, and the lane that runs GPU work.
//!
//! A call goes to the pool when the work is small, there is no usable device, the lane is backed up, or the kernel has been
//! measured slower on the GPU than on the pool. Otherwise the caller packs its items (rag slices once each, word-aligned;
//! items sorted by `order` so a warp gets similar lengths) and queues the request; the lane thread concatenates queued requests
//! of the same kernel and tables into one dispatch (about TARGET_S of work, sized by measured throughput) and writes the
//! results back. The caller computes its CPU share (items above `max`) meanwhile, then helps the pool until its request is
//! done. Results do not depend on where an item ran (see DESIGN.md for floats).

use crate::dev::{Buf, Gpu, Kernel};
use crate::types::{Arg, KernelDef};
use std::cell::UnsafeCell;
use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Instant;

const WG: usize = 64;
const GROUPS_MAX: usize = 65535;
/// a dispatch aims at this long on the device, and is never sized past HARD_S (the driver's watchdog is ~2 s)
const TARGET_S: f64 = 0.25;
const HARD_S: f64 = 1.0;
/// items a dispatch takes regardless of TARGET_S (the GPU needs tens of thousands of threads to fill)
const FILL: usize = 1 << 15;
/// the first dispatch of a kernel (its speed unknown)
const FIRST: usize = 4096;
/// the GPU stays in use while it is at least this fraction of the pool's speed on a kernel
const KEEP: f64 = 0.8;
/// a kernel routed to the pool for being slower is retried on the GPU every this many calls
const RETRY: u64 = 16;

pub struct Launch<'a> {
    pub kernel: &'static KernelDef,
    pub n: usize,
    pub args: &'a [Arg<'a>],
    pub cost: &'a (dyn Fn(usize) -> u64 + Sync),
    pub order: Option<&'a (dyn Fn(usize) -> u64 + Sync)>,
    pub max: u64,
    pub min: u64,
    /// the words of item i's put p, computed on the GPU, to the caller's output
    pub put: &'a (dyn Fn(usize, usize, &[u32]) + Sync),
}

impl Launch<'_> {
    pub fn run<O: Send>(self, cpu: &(dyn Fn(usize) -> O + Sync), dec: &(dyn Fn(&[u32]) -> O + Sync)) -> Vec<O> {
        let k = self.kernel;
        let costs: Vec<u64> = he_par::map_range(self.n, self.cost);
        let total: u64 = costs.iter().sum();
        let lane = if total >= self.min && !POOL_ONLY.load(Relaxed) { lane().filter(|l| l.usable(k)) } else { None };
        let pool = |idx: Option<&[u32]>| -> Vec<O> {
            match idx {
                None => he_par::map_range(self.n, cpu),
                Some(ix) => he_par::map(ix, |&i| cpu(i as usize)),
            }
        };
        let Some(l) = lane.filter(|l| l.choose(k)) else {
            let t = Instant::now();
            let r = pool(None);
            if let Some(l) = lane {
                l.note_cpu(k, total, t.elapsed().as_secs_f64());
            }
            return r;
        };
        let (gi, ci): (Vec<u32>, Vec<u32>) = (0..self.n as u32).partition(|&i| costs[i as usize] <= self.max);
        if gi.is_empty() {
            return pool(None);
        }
        let req = Arc::new(pack(k, self.args, gi, &costs, self.order));
        let _wait = Wait(&req);
        if !l.submit(req.clone()) {
            return pool(None);
        }
        let mut out: Vec<Option<O>> = (0..self.n).map(|_| None).collect();
        for (&i, r) in ci.iter().zip(pool(Some(&ci))) {
            out[i as usize] = Some(r);
        }
        he_par::global().help_until(|| req.state.load(Acquire) != PENDING);
        if req.state.load(Acquire) == DONE {
            // SAFETY: the lane wrote every result before DONE (release / acquire) and does not touch them after
            let res = unsafe { &*req.res.get() };
            let accs = self.args.iter().filter_map(|a| if let Arg::Acc(v) = a { Some(*v) } else { None });
            // SAFETY: as `res`
            for (dst, src) in accs.zip(unsafe { &*req.acc_res.get() }) {
                for (d, &s) in dst.iter().zip(src) {
                    if s != 0 {
                        d.fetch_add(s, Relaxed);
                    }
                }
            }
            let ow = k.out_words as usize;
            // SAFETY: as `res`
            let pres = unsafe { &*req.put_res.get() };
            let rec = k.rec as usize;
            let got: Vec<O> = he_par::map_range(req.perm.len(), |j| {
                let i = req.perm[j] as usize;
                for (p, &(slot, w)) in k.puts.iter().enumerate() {
                    let at = j * rec + slot as usize;
                    let (off, len) = (req.items[at] as usize, req.items[at + 1] as usize * w as usize);
                    (self.put)(i, p, &pres[off..off + len]);
                }
                dec(&res[j * ow..(j + 1) * ow])
            });
            for (&i, r) in req.perm.iter().zip(got) {
                out[i as usize] = Some(r);
            }
        } else {
            for (&i, r) in req.perm.iter().zip(pool(Some(&req.perm))) {
                out[i as usize] = Some(r);
            }
        }
        out.into_iter().map(|x| x.unwrap()).collect()
    }
}

/// resident tables dropped since the last dispatch (their device copies are freed then)
static RELEASED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

pub(crate) fn release(id: u64) {
    if LANE.get().is_some_and(|l| l.is_some()) {
        RELEASED.lock().unwrap_or_else(|e| e.into_inner()).push(id);
    }
}

static POOL_ONLY: AtomicBool = AtomicBool::new(false);

/// Run every kernel on the pool from now on (`false`: back to choosing), e.g. to compare the two targets.
pub fn pool_only(on: bool) {
    POOL_ONLY.store(on, Relaxed);
}

/// The GPU's name and kind, None when kernels run on the pool only (no device, `HE_GPU=off`, or the device failed).
pub fn device() -> Option<String> {
    lane().filter(|l| !l.dead.load(Relaxed)).map(|l| l.name.clone())
}

const PENDING: u8 = 0;
const DONE: u8 = 1;
const FAILED: u8 = 2;

/// a packed request: owned, except the tables (borrowed until the caller's `Wait` lets go)
struct Req {
    k: &'static KernelDef,
    /// item records in packed order (uniform base 0, rag offsets into `data`)
    items: Vec<u32>,
    data: Vec<u32>,
    /// uniform words, then the tables' lengths
    uni: Vec<u32>,
    /// (bytes, length in bytes, resident id or 0)
    tabs: Vec<(*const u8, usize, u64)>,
    /// accumulator lengths, and the sums the lane gathered for them
    accs: Vec<usize>,
    acc_res: UnsafeCell<Vec<Vec<u32>>>,
    cost: Vec<u64>,
    total: u64,
    /// the caller's index of each packed item
    perm: Vec<u32>,
    res: UnsafeCell<Vec<u32>>,
    /// put words before each packed item (n + 1), and the put words the lane gathered
    pbase: Vec<u32>,
    put_res: UnsafeCell<Vec<u32>>,
    left: AtomicUsize,
    state: AtomicU8,
}
// SAFETY: `res` is written by the lane only while pending and read by the caller after DONE; the table pointers are read
// while pending, and the caller does not return before the request settles (`Wait`)
unsafe impl Send for Req {}
unsafe impl Sync for Req {}

impl Req {
    /// requests that may share a dispatch: one kernel, the same tables, no accumulators (those are the request's own)
    fn key(&self) -> (usize, &[(*const u8, usize, u64)], usize) {
        let own = if self.accs.is_empty() { 0 } else { self as *const Req as usize };
        (self.k as *const KernelDef as usize, &self.tabs, own)
    }
    /// scratch words item j needs, per scratch parameter
    fn scr_words(&self, j: usize, s: usize) -> u64 {
        let (ri, add, w) = self.k.scrs[s];
        let slot = self.k.rags[ri as usize].0 as usize;
        (self.items[j * self.k.rec as usize + slot + 1] as u64 + add as u64) * w as u64
    }
}

struct Wait<'a>(&'a Arc<Req>);
impl Drop for Wait<'_> {
    fn drop(&mut self) {
        while self.0.state.load(Acquire) == PENDING {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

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

fn pack(k: &'static KernelDef, args: &[Arg], mut gi: Vec<u32>, costs: &[u64], order: Option<&(dyn Fn(usize) -> u64 + Sync)>) -> Req {
    if let Some(o) = order {
        let key: Vec<u64> = gi.iter().map(|&i| o(i as usize)).collect();
        let mut ix: Vec<usize> = (0..gi.len()).collect();
        ix.sort_by_key(|&j| std::cmp::Reverse(key[j]));
        gi = ix.into_iter().map(|j| gi[j]).collect();
    }
    let rec = k.rec as usize;
    let mut items = vec![0u32; gi.len() * rec];
    let mut data: Vec<u32> = Vec::new();
    let mut uni: Vec<u32> = Vec::new();
    let mut tabs = Vec::new();
    let mut tab_lens = Vec::new();
    let mut accs = Vec::new();
    let mut put_lens: Vec<&(dyn Fn(usize) -> usize + Sync)> = Vec::new();
    let (mut ri, mut ci) = (0usize, 0usize);
    for a in args {
        match a {
            Arg::Rag(src) => {
                let slot = k.rags[ri].0 as usize;
                let mut at: HashMap<(usize, usize), u32, BuildHasherDefault<AddrHash>> = HashMap::default();
                for (j, &i) in gi.iter().enumerate() {
                    let b = src.bytes(i as usize);
                    let off = *at.entry((b.as_ptr() as usize, b.len())).or_insert_with(|| {
                        let o = data.len() as u32;
                        let (whole, rest) = b.split_at(b.len() & !3);
                        data.extend(whole.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])));
                        if !rest.is_empty() {
                            data.push(rest.iter().enumerate().fold(0u32, |w, (i, &x)| w | (x as u32) << (8 * i)));
                        }
                        o
                    });
                    items[j * rec + slot] = off;
                    items[j * rec + slot + 1] = src.elems(i as usize) as u32;
                }
                ri += 1;
            }
            Arg::Col(src) => {
                let (slot, w) = (k.cols[ci].0 as usize, k.cols[ci].1 as usize);
                use he_par::Par;
                he_par::chunks_mut(&mut items, rec).enumerate().for_each(|(j, r)| src.put(gi[j] as usize, &mut r[slot..slot + w]));
                ci += 1;
            }
            Arg::Uni(w) => uni.extend(w),
            Arg::Tab(b, n, id) => {
                tabs.push((b.as_ptr(), b.len(), *id));
                tab_lens.push(*n as u32);
            }
            Arg::Acc(v) => accs.push(v.len()),
            Arg::Put(f) => put_lens.push(*f),
        }
    }
    // an item's puts back to back, items in packed order
    let lens: Vec<u32> = if put_lens.is_empty() {
        Vec::new()
    } else {
        let np = put_lens.len();
        he_par::map_range(gi.len() * np, |x| put_lens[x % np](gi[x / np] as usize) as u32)
    };
    let mut pbase = Vec::with_capacity(gi.len() + 1);
    let mut pw = 0u32;
    for j in 0..gi.len() {
        pbase.push(pw);
        for (p, &(slot, w)) in k.puts.iter().enumerate() {
            let len = lens[j * k.puts.len() + p];
            items[j * rec + slot as usize] = pw;
            items[j * rec + slot as usize + 1] = len;
            pw += len * w;
        }
    }
    pbase.push(pw);
    uni.extend(tab_lens);
    uni.extend(accs.iter().map(|&n| n as u32));
    let cost: Vec<u64> = gi.iter().map(|&i| costs[i as usize]).collect();
    let n = gi.len();
    let total = cost.iter().sum();
    let acc_res = UnsafeCell::new(accs.iter().map(|&n| vec![0u32; n]).collect());
    Req { k, items, data, uni, tabs, accs, acc_res, cost, total, perm: gi, res: UnsafeCell::new(vec![0; n * k.out_words as usize]), pbase, put_res: UnsafeCell::new(vec![0; pw as usize]), left: AtomicUsize::new(n), state: AtomicU8::new(PENDING) }
}

#[derive(Default, Clone, Copy)]
struct Rate {
    /// cost per second, smoothed; 0 = not measured: whole dispatches (packing included), on the device, on the pool
    gpu: f64,
    dev: f64,
    cpu: f64,
    calls: u64,
}

struct Lane {
    name: String,
    int64: bool,
    float64: bool,
    /// requests, with how far the lane has taken them (items, cost)
    q: Mutex<VecDeque<(Arc<Req>, usize, u64)>>,
    cv: Condvar,
    dead: AtomicBool,
    rates: Mutex<HashMap<usize, Rate>>,
}

type Batch = Vec<(Arc<Req>, std::ops::Range<usize>)>;

fn smooth(old: f64, x: f64) -> f64 {
    if old == 0.0 {
        x
    } else {
        0.7 * old + 0.3 * x
    }
}

impl Lane {
    fn usable(&self, k: &KernelDef) -> bool {
        !self.dead.load(Relaxed) && (!k.int64 || self.int64) && (!k.float64 || self.float64) && self.backlog() < 0.5
    }
    /// the GPU unless it has been measured clearly slower than the pool for this kernel (then a retry now and then)
    fn choose(&self, k: &KernelDef) -> bool {
        let mut m = self.rates.lock().unwrap_or_else(|e| e.into_inner());
        let r = m.entry(k as *const KernelDef as usize).or_default();
        r.calls += 1;
        r.gpu == 0.0 || r.cpu == 0.0 || r.gpu >= KEEP * r.cpu || r.calls % RETRY == 0
    }
    fn note_cpu(&self, k: &KernelDef, cost: u64, secs: f64) {
        if secs > 1e-3 {
            let mut m = self.rates.lock().unwrap_or_else(|e| e.into_inner());
            let r = m.entry(k as *const KernelDef as usize).or_default();
            r.cpu = smooth(r.cpu, cost as f64 / secs);
        }
    }
    fn note_gpu(&self, k: &KernelDef, cost: u64, secs: f64, dev: f64) {
        let mut m = self.rates.lock().unwrap_or_else(|e| e.into_inner());
        let r = m.entry(k as *const KernelDef as usize).or_default();
        r.gpu = smooth(r.gpu, cost as f64 / secs.max(1e-4));
        r.dev = smooth(r.dev, cost as f64 / dev.max(1e-4));
    }
    fn dev_rate(&self, k: &KernelDef) -> f64 {
        self.rates.lock().unwrap_or_else(|e| e.into_inner()).get(&(k as *const KernelDef as usize)).map_or(0.0, |r| r.dev)
    }
    /// device seconds queued, not yet taken (estimated; kernels not measured yet count nothing)
    fn backlog(&self) -> f64 {
        let q = self.q.lock().unwrap_or_else(|e| e.into_inner());
        let m = self.rates.lock().unwrap_or_else(|e| e.into_inner());
        q.iter()
            .map(|(r, _, taken)| {
                let rate = m.get(&(r.k as *const KernelDef as usize)).map_or(0.0, |x| x.dev);
                if rate > 0.0 {
                    (r.total - taken) as f64 / rate
                } else {
                    0.0
                }
            })
            .sum()
    }

    fn submit(&self, r: Arc<Req>) -> bool {
        let mut q = self.q.lock().unwrap_or_else(|e| e.into_inner());
        if self.dead.load(Relaxed) {
            return false;
        }
        q.push_back((r, 0, 0));
        self.cv.notify_one();
        true
    }

    /// the next dispatch: requests of the front request's kernel and tables (whole, or the front one in part): about TARGET_S
    /// of device time but at least FILL items, never past HARD_S, `scr` scratch words or the workgroup limit
    fn take(&self, scr: u64) -> Batch {
        let mut q = self.q.lock().unwrap_or_else(|e| e.into_inner());
        while q.is_empty() {
            q = self.cv.wait(q).unwrap_or_else(|e| e.into_inner());
        }
        let rate = self.dev_rate(q[0].0.k);
        let (soft, hard, most) = if rate > 0.0 { (rate * TARGET_S, rate * HARD_S, WG * GROUPS_MAX) } else { (f64::MAX, f64::MAX, FIRST) };
        let key: (usize, Vec<(*const u8, usize, u64)>, usize) = {
            let (a, b, c) = q[0].0.key();
            (a, b.to_vec(), c)
        };
        let (mut cost, mut words, mut pwords, mut n) = (0u64, 0u64, 0u64, 0usize);
        let mut out = Vec::new();
        let mut i = 0;
        while i < q.len() {
            if q[i].0.key() != (key.0, &key.1[..], key.2) {
                i += 1;
                continue;
            }
            let (req, cur, taken) = (q[i].0.clone(), q[i].1, q[i].2);
            let before = cost;
            let mut j = cur;
            let full = loop {
                if j == req.perm.len() {
                    break false;
                }
                let c = req.cost[j];
                let w: u64 = (0..req.k.scrs.len()).map(|s| req.scr_words(j, s)).sum::<u64>();
                let pw = (req.pbase[j + 1] - req.pbase[j]) as u64;
                let next = (cost + c) as f64;
                if n > 0 && (next > soft && n >= FILL || next > hard || words + w > scr || pwords + pw > scr || n == most) {
                    break true;
                }
                cost += c;
                words += w;
                pwords += pw;
                n += 1;
                j += 1;
            };
            if j > cur {
                out.push((req.clone(), cur..j));
            }
            if full {
                q[i].1 = j;
                q[i].2 = taken + cost - before;
                break;
            }
            q.remove(i);
        }
        out
    }

    fn fail_all(&self, batch: &Batch) {
        let mut q = self.q.lock().unwrap_or_else(|e| e.into_inner());
        self.dead.store(true, Relaxed);
        for r in batch.iter().map(|x| &x.0).chain(q.iter().map(|x| &x.0)) {
            r.state.store(FAILED, Release);
        }
        q.clear();
    }
}

static LANE: OnceLock<Option<&'static Lane>> = OnceLock::new();

/// The lane, started at the first call: `HE_GPU` = off / 0 / cpu keeps every kernel on the pool (dev::pick for the rest).
fn lane() -> Option<&'static Lane> {
    *LANE.get_or_init(|| {
        let want = std::env::var("HE_GPU").unwrap_or_default();
        if matches!(want.to_ascii_lowercase().as_str(), "0" | "off" | "no" | "cpu" | "false") || he_par::width() == 0 {
            return None;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new().name("he_gpu".into()).spawn(move || match Ctx::new(&want) {
            Ok(ctx) => {
                let kind = if ctx.gpu.integrated { "integrated" } else { "discrete" };
                let lane: &'static Lane = Box::leak(Box::new(Lane {
                    name: format!("{} ({kind})", ctx.gpu.name),
                    int64: ctx.gpu.int64,
                    float64: ctx.gpu.float64,
                    q: Mutex::new(VecDeque::new()),
                    cv: Condvar::new(),
                    dead: AtomicBool::new(false),
                    rates: Mutex::new(HashMap::new()),
                }));
                let _ = tx.send(Some(lane));
                serve(lane, ctx);
            }
            Err(e) => {
                if want.eq_ignore_ascii_case("list") {
                    eprintln!("he_gpu: {e}");
                }
                let _ = tx.send(None);
            }
        });
        spawned.ok().and_then(|_| rx.recv().ok().flatten())
    })
}

fn serve(lane: &'static Lane, mut ctx: Ctx) {
    let trace = std::env::var_os("HE_GPU_TRACE").is_some();
    loop {
        let batch = lane.take(ctx.scr_words);
        let k = batch[0].0.k;
        let t0 = Instant::now();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ctx.dispatch(&batch)));
        match r {
            Ok(Ok((cost, run))) => {
                let secs = t0.elapsed().as_secs_f64().max(1e-4);
                if trace {
                    let n: usize = batch.iter().map(|x| x.1.len()).sum();
                    eprintln!("he_gpu: {} {n} items, cost {cost:.3e}: {:.1} ms (device {:.1})", k.name, secs * 1e3, run * 1e3, cost = cost as f64);
                }
                lane.note_gpu(k, cost, secs, run);
                for (req, rg) in &batch {
                    if req.left.fetch_sub(rg.len(), AcqRel) == rg.len() {
                        req.state.store(DONE, Release);
                    }
                }
            }
            Ok(Err(e)) => {
                eprintln!("he_gpu: {}: {e}; kernels on the CPU from here", k.name);
                lane.fail_all(&batch);
            }
            Err(_) => {
                eprintln!("he_gpu: {}: the lane panicked; kernels on the CPU from here", k.name);
                lane.fail_all(&batch);
            }
        }
        he_par::global().wake();
    }
}

const B_ITEMS: usize = 0;
const B_DATA: usize = 1;
const B_UNI: usize = 2;
const B_OUT: usize = 3;
const B_SCR: usize = 4;
const B_GRP: usize = 5;
const B_PUT: usize = 6;
const B_TAB: usize = 7;

struct Ctx {
    gpu: Gpu,
    kernels: HashMap<usize, Kernel>,
    host: Vec<Option<Buf>>,
    dev: Vec<Option<Buf>>,
    /// resident tables by id
    resident: HashMap<u64, Buf>,
    /// scratch words one dispatch may use
    scr_words: u64,
}

impl Ctx {
    fn new(want: &str) -> Result<Ctx, String> {
        let gpu = Gpu::open(want)?;
        let scr_words = gpu.max_range.min(1 << 30) / 4;
        Ok(Ctx { gpu, kernels: HashMap::new(), host: Vec::new(), dev: Vec::new(), resident: HashMap::new(), scr_words })
    }

    /// buffer `i` holds at least `bytes`: scratch / outputs-only on the device; the rest a mapped host buffer (and a device
    /// copy unless direct)
    fn ensure(&mut self, i: usize, bytes: u64) -> Result<(), String> {
        if self.host.len() <= i {
            self.host.resize_with(i + 1, || None);
            self.dev.resize_with(i + 1, || None);
        }
        let size = bytes.max(4096).next_power_of_two();
        let need_host = i != B_SCR;
        let need_dev = i == B_SCR || !self.gpu.direct;
        if need_host && self.host[i].as_ref().is_none_or(|b| b.size < bytes) {
            if let Some(b) = self.host[i].take() {
                self.gpu.free(b);
            }
            self.host[i] = Some(self.gpu.buffer(size, true)?);
        }
        if need_dev && self.dev[i].as_ref().is_none_or(|b| b.size < bytes) {
            if let Some(b) = self.dev[i].take() {
                self.gpu.free(b);
            }
            self.dev[i] = Some(self.gpu.buffer(size, false)?);
        }
        Ok(())
    }

    /// the mapped host buffer `i` as `n` words (sized first)
    fn words(&mut self, i: usize, n: usize) -> Result<&'static mut [u32], String> {
        self.ensure(i, (n * 4) as u64)?;
        let h = self.host[i].as_ref().unwrap();
        // SAFETY: mapped, at least n words, aligned; no submit is running, and the slice is not used after the buffer could
        // be replaced (each buffer is sized once per dispatch, before its slice is taken)
        Ok(unsafe { std::slice::from_raw_parts_mut(h.ptr as *mut u32, n) })
    }

    /// concatenate the batch into the buffers, run, hand out the results; (cost, seconds on the device)
    fn dispatch(&mut self, batch: &Batch) -> Result<(u64, f64), String> {
        let k = batch[0].0.k;
        let kid = k as *const KernelDef as usize;
        if !self.kernels.contains_key(&kid) {
            if let Some(d) = std::env::var_os("HE_GPU_DUMP") {
                let b: Vec<u8> = k.spirv.iter().flat_map(|w| w.to_le_bytes()).collect();
                let _ = std::fs::write(std::path::Path::new(&d).join(format!("{}.spv", k.name)), b);
            }
            let kern = self.gpu.kernel(k.spirv, B_TAB as u32 + k.n_tab + k.n_acc, 4)?;
            self.kernels.insert(kid, kern);
        }
        let rec = k.rec as usize;
        let n: usize = batch.iter().map(|x| x.1.len()).sum();
        let n_data: usize = batch.iter().map(|x| x.0.data.len()).sum();
        let n_uni: usize = batch.iter().map(|x| x.0.uni.len()).sum();
        let items = self.words(B_ITEMS, n * rec)?;
        let data = self.words(B_DATA, n_data)?;
        let uni = self.words(B_UNI, n_uni.max(1))?;
        let n_put: usize = batch.iter().map(|(r, rg)| (r.pbase[rg.end] - r.pbase[rg.start]) as usize).sum();
        let (mut io, mut d0, mut u0, mut p0, mut cost) = (0usize, 0u32, 0u32, 0u32, 0u64);
        for (req, rg) in batch {
            let pb = req.pbase[rg.start];
            data[d0 as usize..d0 as usize + req.data.len()].copy_from_slice(&req.data);
            uni[u0 as usize..u0 as usize + req.uni.len()].copy_from_slice(&req.uni);
            let src = &req.items[rg.start * rec..rg.end * rec];
            items[io..io + src.len()].copy_from_slice(src);
            for r in items[io..io + src.len()].chunks_exact_mut(rec) {
                r[0] = u0;
                for &(slot, _) in k.rags {
                    r[slot as usize] += d0;
                }
                for &(slot, _) in k.puts {
                    r[slot as usize] = r[slot as usize] - pb + p0;
                }
            }
            cost += req.cost[rg.clone()].iter().sum::<u64>();
            io += src.len();
            d0 += req.data.len() as u32;
            u0 += req.uni.len() as u32;
            p0 += req.pbase[rg.end] - pb;
        }
        // puts start at zero
        self.words(B_PUT, n_put.max(1))?.fill(0);
        // scratch: per workgroup and scratch parameter, 64 lanes x the group's longest
        let ns = k.scrs.len();
        let groups = n.div_ceil(WG);
        let grp = self.words(B_GRP, (groups * ns).max(1))?;
        let mut base = 0u64;
        if ns > 0 {
            let mut lens: Vec<u64> = Vec::with_capacity(n * ns);
            for (req, rg) in batch {
                for j in rg.clone() {
                    lens.extend((0..ns).map(|s| req.scr_words(j, s)));
                }
            }
            for g in 0..groups {
                for s in 0..ns {
                    grp[g * ns + s] = base as u32;
                    let m = (g * WG..((g + 1) * WG).min(n)).map(|j| lens[j * ns + s]).max().unwrap_or(0);
                    base += WG as u64 * m;
                }
            }
        }
        for id in std::mem::take(&mut *RELEASED.lock().unwrap_or_else(|e| e.into_inner())) {
            if let Some(b) = self.resident.remove(&id) {
                self.gpu.free(b);
            }
        }
        // tables: resident ones uploaded once (through a staging buffer unless direct), the others with every dispatch
        let first = batch[0].0.clone();
        let mut stage: Vec<Buf> = Vec::new();
        let mut first_up: Vec<(usize, u64, u64)> = Vec::new();
        for (t, &(p, len, id)) in first.tabs.iter().enumerate() {
            let bytes = (len.div_ceil(4).max(1) * 4) as u64;
            if id != 0 {
                if !self.resident.contains_key(&id) {
                    let host = self.gpu.buffer(bytes, true)?;
                    // SAFETY: the table of a pending request (its caller waits); the buffer holds at least len bytes
                    unsafe { std::ptr::copy_nonoverlapping(p, host.ptr, len) };
                    if self.gpu.direct {
                        self.resident.insert(id, host);
                    } else {
                        let dev = self.gpu.buffer(bytes, false)?;
                        first_up.push((stage.len(), id, bytes));
                        stage.push(host);
                        self.resident.insert(id, dev);
                    }
                }
                continue;
            }
            let w = self.words(B_TAB + t, len.div_ceil(4).max(1))?;
            // SAFETY: as above
            unsafe { std::ptr::copy_nonoverlapping(p, w.as_mut_ptr() as *mut u8, len) };
        }
        // accumulators: zero, added into on the device, read back
        let n_tab = k.n_tab as usize;
        for (a, &len) in first.accs.iter().enumerate() {
            self.words(B_TAB + n_tab + a, len.max(1))?.fill(0);
        }
        let out_bytes = (n * k.out_words as usize * 4) as u64;
        self.ensure(B_OUT, out_bytes)?;
        self.ensure(B_SCR, base * 4)?;
        let direct = self.gpu.direct;
        let nb = B_TAB + n_tab + k.n_acc as usize;
        let res_id = |i: usize| if (B_TAB..B_TAB + n_tab).contains(&i) { first.tabs[i - B_TAB].2 } else { 0 };
        let binds: Vec<&Buf> = (0..nb)
            .map(|i| match res_id(i) {
                0 if direct && i != B_SCR => self.host[i].as_ref().unwrap(),
                0 => self.dev[i].as_ref().unwrap(),
                id => &self.resident[&id],
            })
            .collect();
        let mut sizes: Vec<(usize, u64)> = vec![(B_ITEMS, (n * rec * 4) as u64), (B_DATA, (n_data * 4) as u64), (B_UNI, (n_uni * 4) as u64), (B_GRP, (groups * ns * 4) as u64), (B_PUT, (n_put.max(1) * 4) as u64)];
        for (t, &(_, len, id)) in first.tabs.iter().enumerate() {
            if id == 0 {
                sizes.push((B_TAB + t, (len.div_ceil(4).max(1) * 4) as u64));
            }
        }
        for (a, &len) in first.accs.iter().enumerate() {
            sizes.push((B_TAB + n_tab + a, (len.max(1) * 4) as u64));
        }
        let (up, down): (Vec<(&Buf, &Buf, u64)>, Vec<(&Buf, &Buf, u64)>) = if direct {
            (Vec::new(), Vec::new())
        } else {
            let mut up: Vec<(&Buf, &Buf, u64)> = sizes.iter().map(|&(i, b)| (self.host[i].as_ref().unwrap(), self.dev[i].as_ref().unwrap(), b)).collect();
            up.extend(first_up.iter().map(|&(s, id, b)| (&stage[s], &self.resident[&id], b)));
            let mut down = vec![
                (self.dev[B_OUT].as_ref().unwrap(), self.host[B_OUT].as_ref().unwrap(), out_bytes),
                (self.dev[B_PUT].as_ref().unwrap(), self.host[B_PUT].as_ref().unwrap(), (n_put.max(1) * 4) as u64),
            ];
            for (a, &len) in first.accs.iter().enumerate() {
                let i = B_TAB + n_tab + a;
                down.push((self.dev[i].as_ref().unwrap(), self.host[i].as_ref().unwrap(), (len.max(1) * 4) as u64));
            }
            (up, down)
        };
        let t = Instant::now();
        let ran = self.gpu.run(&self.kernels[&kid], &binds, &(n as u32).to_le_bytes(), groups as u32, &up, &down);
        for s in stage {
            self.gpu.free(s);
        }
        ran?;
        let run = t.elapsed().as_secs_f64();
        let h = self.host[B_OUT].as_ref().unwrap();
        let ow = k.out_words as usize;
        // SAFETY: the submit is done; the buffer holds n * ow words
        let res = unsafe { std::slice::from_raw_parts(h.ptr as *const u32, n * ow) };
        let mut at = 0;
        for (req, rg) in batch {
            let m = rg.len() * ow;
            // SAFETY: the lane is the only writer of `res` while the request is pending; this range belongs to this batch
            unsafe { (&mut *req.res.get())[rg.start * ow..rg.end * ow].copy_from_slice(&res[at..at + m]) };
            at += m;
        }
        let h = self.host[B_PUT].as_ref().unwrap();
        // SAFETY: the submit is done; the buffer holds n_put words
        let pres = unsafe { std::slice::from_raw_parts(h.ptr as *const u32, n_put) };
        let mut at = 0;
        for (req, rg) in batch {
            let (a, b) = (req.pbase[rg.start] as usize, req.pbase[rg.end] as usize);
            // SAFETY: as `res`
            unsafe { (&mut *req.put_res.get())[a..b].copy_from_slice(&pres[at..at + b - a]) };
            at += b - a;
        }
        // accumulators belong to one request (`key`): add this dispatch's sums to its gathered ones
        for (a, &len) in first.accs.iter().enumerate() {
            let h = self.host[B_TAB + n_tab + a].as_ref().unwrap();
            // SAFETY: the submit is done; the buffer holds len words
            let sums = unsafe { std::slice::from_raw_parts(h.ptr as *const u32, len) };
            // SAFETY: the lane is the only writer of acc_res while the request is pending
            let dst = unsafe { &mut (&mut *first.acc_res.get())[a] };
            for (d, &s) in dst.iter_mut().zip(sums) {
                *d = d.wrapping_add(s);
            }
        }
        Ok((cost, run))
    }
}
