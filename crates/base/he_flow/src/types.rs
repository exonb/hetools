//! The graph, its nodes and the slots of their products.
use he_par::{Budget, Grant, Lane};
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Arc, Mutex};

/// A product's write-once slot: its value (shared by its readers while they run) and the budget share its node held, both let go
/// when the last reader counted for it is done.
pub struct Slot<T> {
    pub(crate) v: Mutex<Option<Arc<T>>>,
    pub(crate) held: Mutex<Option<Grant>>,
    pub(crate) readers: AtomicUsize,
}

/// The writer of a slot (moved into the node that makes the product).
pub struct Wr<T>(pub(crate) Arc<Slot<T>>);

/// A reader of a slot, counted when the graph is built (moved into a node that reads the product); done when dropped.
pub struct Rd<T> {
    pub(crate) s: Arc<Slot<T>>,
    pub(crate) v: Option<Arc<T>>,
}

/// A node of a graph.
pub type Id = usize;

pub(crate) type Body<'n> = Box<dyn FnOnce(Option<Grant>) -> anyhow::Result<()> + Send + 'n>;

/// A step: its name (one per node, for the plan and the watcher), kind (the pool's label), lane, budget share (budget, amount),
/// the nodes it runs after and its work.
pub(crate) struct Node<'n> {
    pub(crate) name: String,
    pub(crate) kind: &'static str,
    pub(crate) lane: Lane,
    pub(crate) share: Option<(usize, u64)>,
    pub(crate) after: Vec<Id>,
    pub(crate) body: Mutex<Option<Body<'n>>>,
}

/// What a budget counts: bytes (shown in GB in the plan) or a number of things.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Unit {
    Bytes,
    Count,
}

/// A run's steps and the budgets they take shares of. Built before anything runs; `run` runs it on the process's pool.
pub struct Graph<'n> {
    pub(crate) nodes: Vec<Node<'n>>,
    pub(crate) budgets: Vec<(&'static str, Unit, Budget)>,
}

/// Sees every node run (`node`: around its work, on the thread that runs it). The default does nothing.
pub trait Watch: Sync {
    fn node(&self, name: &str, work: &mut dyn FnMut()) {
        let _ = name;
        work()
    }
}

/// A watcher that does nothing.
pub struct Quiet;

/// A graph running: what each node waits for, and the first error.
pub(crate) struct Exec<'g, 'n> {
    pub(crate) g: &'g Graph<'n>,
    pub(crate) next: Vec<Vec<Id>>,
    pub(crate) pending: Vec<AtomicUsize>,
    pub(crate) err: Mutex<Option<anyhow::Error>>,
    pub(crate) failed: AtomicBool,
    pub(crate) watch: &'g dyn Watch,
}
