//! The strong level: all matches of a block from trees, then the cheapest way through it, by what each step costs with the
//! statistics of the way before (of the last block, then of this one).
use super::dec::{BLOCK, LL_CODES, ML_CODES};
use super::enc::{ll_code, ml_code, value_of, Block, WINDOW};
use super::find::take;
use crate::copy::common;
use crate::tree::{Match, Tree};

/// shortest match, and one so long that it is taken without looking further
const MIN: usize = 3;
const LONG: usize = 256;
const DEPTH: usize = 32;
/// ways through a block, each with the statistics of the one before
const WAYS: usize = 1;
/// one bit, as a cost
const BIT: f32 = 256.0;

/// The cheapest way to every place of a block: what it costs and its last step, a match (`len` > 0) or a literal; known once the
/// place is reached: the literals behind the last match and the last distances.
#[derive(Default)]
struct Ways {
    cost: Vec<u32>,
    len: Vec<u32>,
    dist: Vec<u32>,
    at: Vec<(u32, [u32; 3])>,
}

/// what every symbol costs, the bits that follow it included
struct Costs {
    lit: [u32; 256],
    ll: [u32; 36],
    ml: [u32; 53],
    of: [u32; 32],
}

pub(super) struct Parser {
    tree: Tree,
    found: Vec<Match>,
    /// per place of the block where its matches start in `found`
    at: Vec<u32>,
    ways: Ways,
    costs: Option<Costs>,
}

impl Parser {
    pub(super) fn new(n: usize) -> Parser {
        Parser { tree: Tree::new(n, WINDOW, MIN, DEPTH, LONG), found: Vec::new(), at: Vec::new(), ways: Ways::default(), costs: None }
    }

    pub(super) fn pass(&mut self, raw: &[u8], from: usize, to: usize) {
        (from..to.min(raw.len().saturating_sub(4))).for_each(|p| self.tree.skip(raw, p, raw.len()));
    }

    pub(super) fn block(&mut self, raw: &[u8], from: usize, to: usize, rep: &mut [u32; 3], b: &mut Block) {
        self.found.clear();
        self.at.clear();
        let mut known = 0;
        for p in from..to {
            self.at.push(self.found.len() as u32);
            if p + 4 > raw.len() {
                continue;
            }
            // (inside a long match nothing is searched)
            if p < known {
                self.tree.skip(raw, p, raw.len());
                continue;
            }
            self.tree.find(raw, p, raw.len(), to, &mut self.found);
            if let Some(m) = self.found.last().filter(|m| self.at[p - from] < self.found.len() as u32 && m.len as usize >= LONG) {
                known = p + m.len as usize;
            }
        }
        self.at.push(self.found.len() as u32);
        let first = self.costs.is_none();
        if first {
            self.costs = Some(Costs::guess(&raw[from..to]));
        }
        let start = *rep;
        for way in 0..WAYS + 2 * first as usize {
            if way > 0 {
                b.seqs.clear();
                b.lits.clear();
            }
            *rep = start;
            self.way(raw, from, to, rep, b);
            self.costs = Some(Costs::of(b));
        }
    }

    /// Find the cheapest way with the costs known and put it into `b`.
    fn way(&mut self, raw: &[u8], from: usize, to: usize, rep: &mut [u32; 3], b: &mut Block) {
        let n = to - from;
        debug_assert!(n <= BLOCK);
        let c = self.costs.as_ref().unwrap();
        let ll: Vec<u32> = (0..64).map(|k| c.ll[ll_code(k) as usize]).collect();
        let ll = |k: u32| if k < 64 { ll[k as usize] } else { c.ll[ll_code(k.min(BLOCK as u32 - 1)) as usize] };
        let ml: Vec<u32> = (0..LONG as u32).map(|k| c.ml[ml_code(k) as usize]).collect();
        let Ways { cost, len, dist, at } = &mut self.ways;
        cost.clear();
        cost.resize(n + 1, u32::MAX >> 1);
        len.resize(n + 1, 0);
        dist.resize(n + 1, 0);
        at.resize(n + 1, (0, [0; 3]));
        cost[0] = ll(0);
        len[0] = 0;
        let mut i = 0;
        while i < n {
            let (run, rep) = match len[i] as usize {
                0 if i == 0 => (0, *rep),
                0 => (at[i - 1].0 + 1, at[i - 1].1),
                k => {
                    let (run, mut rep) = at[i - k];
                    value_of(dist[i], run, &mut rep);
                    (0, rep)
                }
            };
            at[i] = (run, rep);
            let p = from + i;
            let here = cost[i];
            let one = here + c.lit[raw[p] as usize] + ll(run + 1) - ll(run);
            if one < cost[i + 1] {
                cost[i + 1] = one;
                len[i + 1] = 0;
            }
            // matches: the last distances first, then the ones found
            let mut long = Match::default();
            let mut go = |m: Match, value: u32, from: usize| {
                if m.len as usize >= LONG {
                    if m.len > long.len {
                        long = m;
                    }
                    return;
                }
                let base = here + ll(0) + c.of[value.ilog2() as usize];
                let span = i + from..i + m.len as usize + 1;
                for (((cost, len), dist), (k, ml)) in cost[span.clone()].iter_mut().zip(&mut len[span.clone()]).zip(&mut dist[span]).zip((from as u32..).zip(&ml[from..])) {
                    let new = base + ml;
                    let better = new < *cost;
                    *cost = if better { new } else { *cost };
                    *len = if better { k } else { *len };
                    *dist = if better { m.dist } else { *dist };
                }
            };
            let names = if run > 0 { rep } else { [rep[1], rep[2], rep[0].wrapping_sub(1)] };
            for (v, &d) in names.iter().enumerate() {
                if d > 0 && d as usize <= p.min(WINDOW) {
                    let len = common(raw, p - d as usize, p, to);
                    if len >= MIN {
                        go(Match { len: len as u32, dist: d }, v as u32 + 1, MIN);
                    }
                }
            }
            let mut from = MIN;
            for &m in &self.found[self.at[i] as usize..self.at[i + 1] as usize] {
                if m.len as usize >= from {
                    go(m, m.dist + 3, from);
                    from = m.len as usize + 1;
                }
            }
            if long.len > 0 {
                i += long.len as usize;
                (cost[i], len[i], dist[i]) = (here + ll(0), long.len, long.dist);
            } else {
                i += 1;
            }
        }
        // back along the way, then forward
        let mut steps = Vec::new();
        let mut i = n;
        while i > 0 {
            let k = len[i] as usize;
            i -= k.max(1);
            if k > 0 {
                steps.push((from + i, k, dist[i + k] as usize));
            }
        }
        let mut anchor = from;
        for (p, len, dist) in steps.into_iter().rev() {
            take(raw, anchor, p, dist, len, rep, b);
            anchor = p + len;
        }
        b.lits.extend_from_slice(&raw[anchor..to]);
    }
}

impl Costs {
    /// before anything is known: the bytes as they are, codes that are all alike
    fn guess(raw: &[u8]) -> Costs {
        let mut lit = [0u32; 256];
        raw.iter().for_each(|&x| lit[x as usize] += 1);
        Costs {
            lit: bits(&lit, |_| 0),
            ll: std::array::from_fn(|i| ((4.0 + LL_CODES[i].1 as f32) * BIT) as u32),
            ml: std::array::from_fn(|i| ((5.0 + ML_CODES[i].1 as f32) * BIT) as u32),
            of: std::array::from_fn(|i| ((4.0 + i as f32) * BIT) as u32),
        }
    }
    fn of(b: &Block) -> Costs {
        let (mut lit, mut ll, mut ml, mut of) = ([0u32; 256], [0u32; 36], [0u32; 53], [0u32; 32]);
        b.lits.iter().for_each(|&x| lit[x as usize] += 1);
        for s in &b.seqs {
            ll[ll_code(s.lit) as usize] += 1;
            ml[ml_code(s.len) as usize] += 1;
            of[s.value.ilog2() as usize] += 1;
        }
        Costs { lit: bits(&lit, |_| 0), ll: bits(&ll, |i| LL_CODES[i].1), ml: bits(&ml, |i| ML_CODES[i].1), of: bits(&of, |i| i as u8) }
    }
}

/// the entropy of every symbol (each taken to occur once more than counted) and its extra bits
fn bits<const N: usize>(c: &[u32; N], extra: impl Fn(usize) -> u8) -> [u32; N] {
    let total = (c.iter().sum::<u32>() + N as u32) as f32;
    std::array::from_fn(|i| (((total / (c[i] + 1) as f32).log2() + extra(i) as f32) * BIT) as u32)
}
