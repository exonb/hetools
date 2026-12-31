//! A run as a graph of steps: each step is a node that reads the products of the nodes before it and writes its own into a
//! write-once slot. The graph is built before anything runs (`plan` lists it); a node is queued on the process's pool (he_par) once
//! every node it runs after is done, in its lane, after its share of a budget is free. A product is let go when its last reader is
//! done (the readers are counted when the graph is built), with the share its node held. A node that reads a product must not ask
//! for a share of the budget that product holds beyond what is left with it held (it would wait for itself).
//!
//! ```ignore
//! let mut g = Graph::new();
//! let mem = g.budget("memory", Unit::Bytes, 8 << 30);
//! let (a, b) = (slot::<A>(), slot::<B>());
//! let (w, r) = (Wr::of(&a), rd(&a));
//! let ia = g.add("make a", "a", NORMAL, Some((mem, 1 << 30)), &[], move |gr| Ok(w.hold(make_a(), gr)));
//! let wb = Wr::of(&b);
//! g.add("make b", "b", NORMAL, None, &[Some(ia)], move |_| { let mut r = r; Ok(wb.put(make_b(r.get().unwrap()))) });
//! g.run(&Quiet)?;
//! ```
//!
//! The work inside a node uses the same pool (he_par's `map`, `Group`, `Ordered` ...): no node starts threads of its own, and the
//! pool's width is the only limit on threads.
mod types;

pub use types::{Graph, Id, Quiet, Rd, Slot, Unit, Watch, Wr};
/// The pool's lanes, for the nodes.
pub use he_par::{Lane, HIGH, LOW, NORMAL, ORDER};

use anyhow::Result;
use he_par::{Budget, Grant, Scope};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use types::{Exec, Node};

impl Watch for Quiet {}

/// A new empty slot.
pub fn slot<T>() -> Arc<Slot<T>> {
    Arc::new(Slot { v: Mutex::new(None), held: Mutex::new(None), readers: AtomicUsize::new(0) })
}

/// A reader of `s`, counted now.
pub fn rd<T>(s: &Arc<Slot<T>>) -> Rd<T> {
    s.readers.fetch_add(1, Ordering::AcqRel);
    Rd { s: s.clone(), v: None }
}

impl<T> Wr<T> {
    pub fn of(s: &Arc<Slot<T>>) -> Wr<T> {
        Wr(s.clone())
    }
    pub fn put(self, v: T) {
        self.hold(v, None)
    }
    /// None: the slot stays empty (its readers read None)
    pub fn put_opt(self, v: Option<T>) {
        if let Some(v) = v {
            self.put(v)
        }
    }
    /// `v` with the share `g` it holds: both let go with the value (at once without a reader)
    pub fn hold(self, v: T, g: Option<Grant>) {
        if self.0.readers.load(Ordering::Acquire) == 0 {
            return;
        }
        *self.0.v.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(v));
        *self.0.held.lock().unwrap_or_else(|e| e.into_inner()) = g;
    }
}

impl<T> Rd<T> {
    /// the product (None: its node is off, or wrote none)
    pub fn get(&mut self) -> Option<&T> {
        if self.v.is_none() {
            self.v = self.s.v.lock().unwrap_or_else(|e| e.into_inner()).clone();
        }
        self.v.as_deref()
    }
    /// the product itself, for its only reader
    pub fn take(mut self) -> Option<T> {
        self.v = None;
        let v = self.s.v.lock().unwrap_or_else(|e| e.into_inner()).take()?;
        Some(Arc::try_unwrap(v).unwrap_or_else(|_| panic!("he_flow: a product taken by one of several readers")))
    }
}

impl<T> Drop for Rd<T> {
    fn drop(&mut self) {
        self.v = None;
        if self.s.readers.fetch_sub(1, Ordering::AcqRel) == 1 {
            drop(self.s.v.lock().unwrap_or_else(|e| e.into_inner()).take());
            drop(self.s.held.lock().unwrap_or_else(|e| e.into_inner()).take());
        }
    }
}

impl Default for Graph<'_> {
    fn default() -> Self {
        Graph { nodes: Vec::new(), budgets: Vec::new() }
    }
}

impl<'n> Graph<'n> {
    pub fn new() -> Self {
        Self::default()
    }

    /// A budget of `total` the nodes take shares of (`add`'s `share`: its index and the amount).
    pub fn budget(&mut self, name: &'static str, unit: Unit, total: u64) -> usize {
        self.budgets.push((name, unit, Budget::new(total)));
        self.budgets.len() - 1
    }

    /// Add a node after the nodes `after` (None: a node that is off, nothing to wait for). `body` gets the share it holds (its
    /// budget's, when it has one): dropped, or kept with its product (`Wr::hold`).
    #[allow(clippy::too_many_arguments)]
    pub fn add(&mut self, name: impl Into<String>, kind: &'static str, lane: Lane, share: Option<(usize, u64)>, after: &[Option<Id>], body: impl FnOnce(Option<Grant>) -> Result<()> + Send + 'n) -> Id {
        let after = after.iter().flatten().copied().collect();
        self.nodes.push(Node { name: name.into(), kind, lane, share, after, body: Mutex::new(Some(Box::new(body))) });
        self.nodes.len() - 1
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// The plan, one line each: the steps and budgets, then every node with what it runs after and its share.
    pub fn plan(&self) -> Vec<String> {
        let amount = |u: Unit, a: u64| match u {
            Unit::Bytes => format!("{:.1} GB", a as f64 / (1u64 << 30) as f64),
            Unit::Count => a.to_string(),
        };
        let budgets: Vec<String> = self.budgets.iter().map(|(n, u, b)| format!("{n} {}", amount(*u, b.total()))).collect();
        let mut out = vec![format!("graph: {} steps; budgets: {}", self.nodes.len(), budgets.join(", "))];
        for n in &self.nodes {
            let after: Vec<&str> = n.after.iter().map(|&a| self.nodes[a].name.as_str()).collect();
            let share = match n.share {
                Some((b, a)) => {
                    let (bn, u, _) = &self.budgets[b];
                    match u {
                        Unit::Bytes => format!(", {} of {bn}", amount(*u, a)),
                        Unit::Count => format!(", {a} of {bn}"),
                    }
                }
                None => String::new(),
            };
            out.push(format!("graph: {} after [{}]{}", n.name, after.join(", "), share));
        }
        out
    }

    /// Run every node; the first error of a node (the nodes not started by then do not run).
    pub fn run(self, watch: &dyn Watch) -> Result<()> {
        let n = self.nodes.len();
        let mut next = vec![Vec::new(); n];
        for (i, nd) in self.nodes.iter().enumerate() {
            for &a in &nd.after {
                assert!(a < i, "he_flow: node {} runs after a later node", nd.name);
                next[a].push(i);
            }
        }
        let ex = Exec { pending: self.nodes.iter().map(|nd| AtomicUsize::new(nd.after.len())).collect(), g: &self, next, err: Mutex::new(None), failed: AtomicBool::new(false), watch };
        he_par::global().scope(|s| {
            for i in (0..n).filter(|&i| self.nodes[i].after.is_empty()) {
                submit(&ex, s, i);
            }
        });
        match ex.err.into_inner().unwrap_or_else(|e| e.into_inner()) {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

fn submit<'s, 'n: 's>(ex: &'s Exec<'s, 'n>, s: &Scope<'s>, i: usize) {
    let nd = &ex.g.nodes[i];
    match nd.share {
        Some((b, amount)) => s.spawn_with(nd.lane, nd.kind, &ex.g.budgets[b].2, amount, move |s, gr| step(ex, s, i, Some(gr))),
        None => s.spawn_in(nd.lane, nd.kind, move |s| step(ex, s, i, None)),
    }
}

/// Node `i` runs (unless a node has failed); the nodes that waited for it alone are queued.
fn step<'s, 'n: 's>(ex: &'s Exec<'s, 'n>, s: &Scope<'s>, i: usize, mut gr: Option<Grant>) {
    let nd = &ex.g.nodes[i];
    let Some(body) = nd.body.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    if ex.failed.load(Ordering::Acquire) {
        return;
    }
    let mut body = Some(body);
    let mut r = Ok(());
    ex.watch.node(&nd.name, &mut || r = (body.take().expect("he_flow: a node run twice"))(gr.take()));
    match r {
        Err(e) => {
            ex.failed.store(true, Ordering::Release);
            ex.err.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(e);
        }
        Ok(()) => {
            for &j in &ex.next[i] {
                if ex.pending[j].fetch_sub(1, Ordering::AcqRel) == 1 {
                    submit(ex, s, j);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn products_flow_and_are_let_go() {
        he_par::init(Some(4), None);
        let mut g = Graph::new();
        let mem = g.budget("memory", Unit::Bytes, 10);
        let (a, b) = (slot::<Vec<u32>>(), slot::<u32>());
        let wa = Wr::of(&a);
        let ia = g.add("a", "a", NORMAL, Some((mem, 10)), &[], move |gr| {
            wa.hold((1..=10).collect(), gr);
            Ok(())
        });
        let (r1, r2, wb) = (rd(&a), rd(&a), Wr::of(&b));
        let ib = g.add("b", "b", NORMAL, None, &[Some(ia)], move |_| {
            let mut r1 = r1;
            wb.put(r1.get().unwrap().iter().sum());
            Ok(())
        });
        let out = Arc::new(Mutex::new(0));
        let (o, rb) = (out.clone(), rd(&b));
        g.add("c", "c", NORMAL, None, &[Some(ib)], move |_| {
            let mut r2 = r2;
            *o.lock().unwrap() = rb.take().unwrap() + r2.get().unwrap().len() as u32;
            Ok(())
        });
        assert_eq!(g.plan().len(), 4);
        g.run(&Quiet).unwrap();
        assert_eq!(*out.lock().unwrap(), 65);
    }
}
