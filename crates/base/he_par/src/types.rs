//! Every data structure of the pool: the queues, task groups, serial executors and budgets. The other modules hold their functions.
use std::any::Any;
use std::collections::VecDeque;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

/// A queued task: its work, its label (`Stat`) and when it was queued.
pub(crate) struct Job {
    pub(crate) f: Box<dyn FnOnce() + Send + 'static>,
    pub(crate) tag: &'static str,
    pub(crate) at: Option<Instant>,
    /// the stage of the code that queued it (`stage`): the task's time is the stage's, its own tasks are queued in it too
    pub(crate) stage: StageOf,
}

/// A stage of a program (`he_par::stage`): its name and the lowest lane its tasks go into (`LOW` for work nobody waits for soon).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StageOf {
    pub name: &'static str,
    pub floor: Lane,
}

/// The time the threads spent in each stage (ns): one record per thread, summed by `stages`.
pub(crate) type StageTimes = Arc<Mutex<Vec<(&'static str, u64)>>>;

/// What the pool recorded of the tasks of one label (nanoseconds).
#[derive(Clone, Copy, Debug, Default)]
pub struct Stat {
    pub tasks: u64,
    /// running
    pub busy: u64,
    /// queued before a thread took them
    pub wait: u64,
    /// the longest single task
    pub max: u64,
}

/// Called on every panic of a task: its label and its message (a server logs it; the task's group keeps the first one for `wait`).
pub type PanicHook = Arc<dyn Fn(&'static str, &str) + Send + Sync>;

/// A task waiting for its share of a budget.
pub(crate) type Waiting = Box<dyn FnOnce(Grant) + Send + 'static>;

/// The queue a task goes into: a free thread takes the first task of the lowest lane.
pub type Lane = usize;

pub const LANES: usize = 6;
/// work a caller waits for (the parts of `map`, `fold`, `join`, `scope`)
pub const JOIN: Lane = 0;
/// the start of a pipeline (reading input; usually held back by a budget)
pub const SOURCE: Lane = 1;
/// serial executors (stages that keep an order)
pub const ORDER: Lane = 2;
pub const HIGH: Lane = 3;
pub const NORMAL: Lane = 4;
pub const LOW: Lane = 5;

/// The pool: a fixed set of threads taking tasks from the lanes. Cheap to clone (a handle). A thread that waits for a group runs
/// queued tasks meanwhile, so a pool of 0 threads runs everything on the waiting caller (wasm).
#[derive(Clone)]
pub struct Pool(pub(crate) Arc<Shared>);

pub struct Shared {
    /// one per thread, and a last one for the callers outside the pool
    pub(crate) slots: Vec<Slot>,
    /// tasks queued per lane over all slots (a free thread skips the empty lanes without a lock)
    pub(crate) pending: [AtomicUsize; LANES],
    /// threads of the pool parked now or about to park (`Slot::park`): a push looks for one to wake only when there are some
    pub(crate) parked: AtomicUsize,
    /// threads waiting inside a main-line stage (`Pool::help_until`): they take no `LOW` task meanwhile, unless every thread is one
    pub(crate) picky: AtomicUsize,
    /// the next thread's queue `push_many` deals to
    pub(crate) rr: AtomicUsize,
    /// the pool stops
    pub(crate) stopped: AtomicBool,
    /// the lock the callers outside the pool wait under (`cv_out`; true: the pool stops)
    pub(crate) sleep: Mutex<bool>,
    /// callers outside the pool wait here for their condition (they run no tasks: the pool's threads alone are busy)
    pub(crate) cv_out: Condvar,
    pub(crate) width: usize,
    /// the process's memory budget (unlimited unless set)
    pub(crate) mem: Budget,
    /// start of the record (`reset_stats`)
    pub(crate) since: Mutex<Option<Instant>>,
    pub(crate) panics: AtomicU64,
    pub(crate) on_panic: Mutex<Option<PanicHook>>,
}

/// A thread's own queue (each with its own lock: a thread takes from its own first, then from the others) and its record.
#[derive(Default)]
pub struct Slot {
    pub(crate) q: Mutex<[VecDeque<Job>; LANES]>,
    /// tasks in `q` (all lanes; may lag behind `q` for a moment): a thread looking for work skips an empty slot without its lock
    pub(crate) n: AtomicUsize,
    /// the slot's thread parked: `AWAKE`, `IDLE` (waits for a task), `HELPING` (waits for a condition, runs tasks meanwhile) or `PICKY` (as `HELPING`, no `LOW` task); a
    /// waker that takes it back to `AWAKE` unparks the thread, so each sleeper is woken alone and no lock is taken on either side
    pub(crate) park: AtomicU8,
    pub(crate) thread: std::sync::OnceLock<std::thread::Thread>,
    pub(crate) stats: Mutex<Vec<(&'static str, Stat)>>,
    /// ns asleep
    pub(crate) idle: AtomicU64,
}

/// Tasks counted together: `wait` returns once all of them, and the tasks they spawned into the group, have run. A panic in one is
/// kept and raised by `wait`.
#[derive(Clone)]
pub struct Group(pub(crate) Arc<GroupIn>);

pub struct GroupIn {
    pub(crate) pool: Pool,
    pub(crate) n: AtomicUsize,
    pub(crate) panic: Mutex<Option<Box<dyn Any + Send>>>,
}

/// Tasks that may borrow from the caller's stack: `Pool::scope` returns only when they have run.
pub struct Scope<'s> {
    pub(crate) group: Group,
    pub(crate) _life: PhantomData<&'s mut &'s ()>,
}

/// A stage that takes its messages one at a time, in the order sent, on whatever thread is free: never more than one task of it
/// is queued or running, and none while its inbox is empty. Its state `S` is touched by that task only.
pub struct Serial<S, M>(pub(crate) Arc<SerialIn<S, M>>);

pub struct SerialIn<S, M> {
    pub(crate) group: Group,
    pub(crate) lane: Lane,
    pub(crate) tag: &'static str,
    /// messages, and whether a task drains them now
    pub(crate) inbox: Mutex<(VecDeque<M>, bool)>,
    pub(crate) state: Mutex<S>,
    pub(crate) f: Box<dyn Fn(&mut S, M) + Send + Sync>,
}

/// A `Serial` that takes numbered messages in the order of their numbers (0, 1, 2, ...), whatever order they are sent in: a
/// message that comes early waits until the ones before it have been taken.
pub struct Ordered<S, M> {
    pub(crate) st: Serial<Reorder<S, M>, (u64, M)>,
    pub(crate) f: Arc<dyn Fn(&mut S, M) + Send + Sync>,
}

pub struct Reorder<S, M> {
    pub(crate) next: u64,
    pub(crate) early: std::collections::BTreeMap<u64, M>,
    pub(crate) s: S,
}

/// An amount of something (bytes, batches) handed out in shares: a task that asks for more than is left waits, queued, until
/// earlier shares are given back. Shared by clones. A share larger than the whole is granted when nothing else is out.
#[derive(Clone)]
pub struct Budget(pub(crate) Arc<BudgetIn>);

pub struct BudgetIn {
    pub(crate) total: u64,
    pub(crate) st: Mutex<BudgetSt>,
}

#[derive(Default)]
pub struct BudgetSt {
    pub(crate) used: u64,
    pub(crate) peak: u64,
    pub(crate) waiting: VecDeque<(u64, Waiting)>,
}

/// A share of a budget, given back when dropped.
pub struct Grant {
    pub(crate) budget: Budget,
    pub(crate) amount: u64,
}

/// Parallel pipelines (`iter.rs`): a source over base indices 0..n and adapters over it, run on the process's pool in pieces of the
/// base indices. "Exact" pipelines give one item per base index (sources, `map`, `zip`, `enumerate`): they collect in place.
/// The items of a slice.
pub struct Slice<'a, T>(pub(crate) &'a [T]);

/// The items of a slice, mutable (each index is handed out once).
pub struct SliceMut<'a, T> {
    pub(crate) ptr: *mut T,
    pub(crate) len: usize,
    pub(crate) _life: PhantomData<&'a mut [T]>,
}

/// The indices `start..start + len`, as `I`.
pub struct Range<I = usize> {
    pub(crate) start: usize,
    pub(crate) len: usize,
    pub(crate) _i: PhantomData<fn() -> I>,
}

/// The items of a vector, moved out one by one (`taken` marks them); the ones not taken are dropped with it. `v` keeps the memory
/// with length 0.
pub struct Owned<T> {
    pub(crate) v: Vec<T>,
    pub(crate) len: usize,
    pub(crate) taken: Vec<std::sync::atomic::AtomicBool>,
}

/// Consecutive pieces of `size` items of a slice (the last shorter).
pub struct Chunks<'a, T> {
    pub(crate) s: &'a [T],
    pub(crate) size: usize,
}

/// Consecutive mutable pieces of `size` items of a slice.
pub struct ChunksMut<'a, T> {
    pub(crate) ptr: *mut T,
    pub(crate) len: usize,
    pub(crate) size: usize,
    pub(crate) _life: PhantomData<&'a mut [T]>,
}

pub struct Map<P, F> {
    pub(crate) p: P,
    pub(crate) f: F,
}

pub struct Zip<A, B> {
    pub(crate) a: A,
    pub(crate) b: B,
}

pub struct Enumerate<P>(pub(crate) P);

/// The items cloned (`cloned`, `copied`).
pub struct Cloned<P>(pub(crate) P);

/// `f(state, item)` with one `state = init()` per piece.
pub struct MapInit<P, I, F> {
    pub(crate) p: P,
    pub(crate) init: I,
    pub(crate) f: F,
}

/// The items of the items.
pub struct Flatten<P>(pub(crate) P);

pub struct Filter<P, F> {
    pub(crate) p: P,
    pub(crate) f: F,
}

pub struct FilterMap<P, F> {
    pub(crate) p: P,
    pub(crate) f: F,
}

pub struct FlatMap<P, F> {
    pub(crate) p: P,
    pub(crate) f: F,
}

/// Writes the items of one piece into its place of an output being collected (`iter.rs`): `n` written so far of `cap` (counted,
/// not compared by address: a zero-sized item does not move the pointer).
pub struct Writer<T> {
    pub(crate) p: *mut T,
    pub(crate) cap: usize,
    pub(crate) n: usize,
}

/// The start of an output shared by the pieces that write its disjoint parts.
pub(crate) struct Out<T>(pub(crate) *mut T);
