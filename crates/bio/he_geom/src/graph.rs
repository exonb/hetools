//! The splice graph of one locus: the pieces between consecutive cut points (nodes, `Role::Body`) and the junctions between them
//! (edges, `Role::Jump`). Every path of the locus is a walk over it (a [`Shape`] reads as nodes and edges), and the units of the
//! algorithms are parts of it: a run of nodes (coseg), the edges that land on / leave / span a run, the edges of one splice site.
//! The graph holds the topology only; counts live next to it, aligned with `nodes` / `edges`.
use crate::{Chr, Iv, Pos, Region, Strand};

/// Why a cut point is there (the strongest reason wins).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Cut {
    /// an end of a junction
    Junction = 1,
    /// an annotated exon bound or an end of the locus
    Annotation = 2,
    /// a coverage step only
    Step = 3,
}

/// One piece between two cut points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Node {
    pub s: Pos,
    pub e: Pos,
    /// inside an annotated exon
    pub exonic: bool,
    /// the cut at its left end (`s`)
    pub cut: Cut,
}

impl Node {
    pub fn iv(&self) -> Iv {
        (self.s as i64, self.e as i64)
    }
}

/// One junction (intron `[js, je)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Edge {
    pub js: Pos,
    pub je: Pos,
    pub annotated: bool,
}

impl Edge {
    pub fn iv(&self) -> Iv {
        (self.js as i64, self.je as i64)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Graph {
    /// chromosome, strand and the span of the nodes
    pub at: Region,
    /// in genomic order, contiguous
    pub nodes: Vec<Node>,
    /// sorted by (js, je)
    pub edges: Vec<Edge>,
    /// edge indices sorted by (je, js): the edges by their right end (`edges` itself is the index by the left end)
    by_je: Vec<u32>,
}

impl Graph {
    /// The graph of the cut points `cuts` (each with its reason; the first and the last bound the locus) and the edges. `exonic(s, e)`:
    /// whether a piece lies in an annotated exon.
    pub fn new(chr: Chr, strand: Strand, mut cuts: Vec<(i64, Cut)>, mut edges: Vec<Edge>, exonic: impl Fn(i64, i64) -> bool) -> Graph {
        // one reason per point: the strongest (smallest)
        cuts.sort_unstable();
        cuts.dedup_by_key(|c| c.0);
        let nodes: Vec<Node> = cuts.windows(2).filter(|w| w[1].0 > w[0].0).map(|w| Node { s: w[0].0 as Pos, e: w[1].0 as Pos, exonic: exonic(w[0].0, w[1].0), cut: w[0].1 }).collect();
        edges.sort_unstable();
        edges.dedup_by_key(|a| (a.js, a.je));
        let mut by_je: Vec<u32> = (0..edges.len() as u32).collect();
        by_je.sort_unstable_by_key(|&k| (edges[k as usize].je, edges[k as usize].js));
        let at = Region::new(chr, strand, (nodes.first().map_or(0, |n| n.s as i64), nodes.last().map_or(0, |n| n.e as i64)));
        Graph { at, nodes, edges, by_je }
    }
    /// edges whose right end is `x` (they land on a piece starting at `x`)
    pub fn landing(&self, x: i64) -> &[u32] {
        let je = |k: &u32| self.edges[*k as usize].je as i64;
        &self.by_je[self.by_je.partition_point(|k| je(k) < x)..self.by_je.partition_point(|k| je(k) <= x)]
    }
    /// edges whose left end is `x` (they leave a piece ending at `x`)
    pub fn leaving(&self, x: i64) -> std::ops::Range<u32> {
        let js = |a: &Edge| a.js as i64;
        self.edges.partition_point(|a| js(a) < x) as u32..self.edges.partition_point(|a| js(a) <= x) as u32
    }
    /// edges that jump over `[s, e)`
    pub fn spanning(&self, s: i64, e: i64) -> impl Iterator<Item = u32> + '_ {
        let (s, e) = (s as Pos, e as Pos);
        let end = self.edges.partition_point(|a| a.js <= s);
        (0..end as u32).filter(move |&k| self.edges[k as usize].je >= e)
    }
    /// the arc `[js, je)`
    pub fn edge(&self, iv: Iv) -> Option<u32> {
        self.edges.binary_search_by_key(&iv, |a| a.iv()).ok().map(|k| k as u32)
    }
    /// every arc end
    pub fn sites(&self) -> impl Iterator<Item = i64> + '_ {
        self.edges.iter().flat_map(|a| [a.js as i64, a.je as i64])
    }
    /// the node holding position `x`
    pub fn node_at(&self, x: i64) -> Option<usize> {
        let k = self.nodes.partition_point(|n| (n.e as i64) <= x);
        (k < self.nodes.len() && self.nodes[k].s as i64 <= x).then_some(k)
    }
    /// the cut at the right end of node `k`
    pub fn cut_r(&self, k: usize) -> Cut {
        self.nodes.get(k + 1).map_or(Cut::Annotation, |n| n.cut)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nodes_and_arcs() {
        let cuts = vec![(100, Cut::Annotation), (200, Cut::Junction), (300, Cut::Junction), (250, Cut::Step), (400, Cut::Annotation), (200, Cut::Annotation)];
        let edges = vec![Edge { js: 200, je: 300, annotated: true }, Edge { js: 150, je: 300, annotated: false }];
        let g = Graph::new(Chr::of("chr1"), Strand::Plus, cuts, edges, |s, e| s < 200 || e > 300);
        assert_eq!(g.nodes.iter().map(|n| (n.s, n.e, n.cut)).collect::<Vec<_>>(), vec![(100, 200, Cut::Annotation), (200, 250, Cut::Junction), (250, 300, Cut::Step), (300, 400, Cut::Junction)]);
        assert_eq!(g.landing(300).len(), 2);
        assert_eq!(g.leaving(200), 1..2);
        assert_eq!(g.spanning(200, 250).collect::<Vec<_>>(), vec![0, 1]);
        assert_eq!(g.node_at(260), Some(2));
        assert_eq!(g.edge((150, 300)), Some(0));
        assert_eq!(g.at.iv(), (100, 400));
    }
}
