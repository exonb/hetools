//! Which steps to take: matches as they come (fast), or the cheapest way through a stretch of the input, by what each step costs
//! with the probabilities at its start.
use super::enc::slot;
use super::model::*;
use crate::copy::{common, u32_at, u64_at};
use crate::tree::{Match, Tree};
use crate::Level;
use std::sync::LazyLock;

/// A literal, a repeat of one of the last distances (`back` 0 to 3; with `len` 1 the short one), or a match (`back` - 4 is its
/// distance from 0).
#[derive(Clone, Copy, Debug)]
pub(super) struct Step {
    pub len: u32,
    pub back: u32,
}

const LITERAL: u32 = u32::MAX;

impl Step {
    pub(super) const fn literal() -> Step {
        Step { len: 1, back: LITERAL }
    }
    /// The last distances after this step.
    #[inline(always)]
    pub(super) fn apply(self, rep: &mut [u32; 4]) {
        match self.back {
            LITERAL | 0 => (),
            k @ 1..4 => rep[..=k as usize].rotate_right(1),
            d => *rep = [d - 4, rep[0], rep[1], rep[2]],
        }
    }
}

pub(super) enum Plan {
    Fast(Fast),
    Best(Box<Cheapest>),
}

impl Plan {
    pub(super) fn new(n: usize, window: usize, l: Level) -> Plan {
        let bits = |b: u32| b.min(n.max(256).ilog2() + 1);
        match l {
            Level::Fastest => Plan::Fast(Fast { short: vec![0; 1 << bits(16)], long: Vec::new(), window }),
            Level::Fast => Plan::Fast(Fast { short: vec![0; 1 << bits(17)], long: vec![0; 1 << bits(18)], window }),
            Level::Default => Plan::Best(Box::new(Cheapest::new(n, window, 20, 64))),
            Level::Best => Plan::Best(Box::new(Cheapest::new(n, window, 160, MAX))),
        }
    }

    /// Append the steps from `pos` on, at least one, as far as they are decided.
    pub(super) fn steps(&mut self, raw: &[u8], pos: usize, state: usize, rep: &[u32; 4], probs: &[Prob], out: &mut Vec<Step>) {
        match self {
            Plan::Fast(f) => f.steps(raw, pos, rep, out),
            Plan::Best(b) => b.steps(raw, pos, state, rep, probs, out),
        }
    }
}

/// the length of the match at `p` with distance `d` (from 0), up to `end`; 0 when there is none of 2 bytes
#[inline(always)]
fn repeats(raw: &[u8], p: usize, d: u32, end: usize) -> usize {
    let d = d as usize + 1;
    if d > p || p + 2 > end || raw[p - d] != raw[p] || raw[p - d + 1] != raw[p + 1] {
        return 0;
    }
    2 + common(raw, p - d + 2, p + 2, end)
}

/// The last place of every 4 bytes, and of every 8 (when wanted).
pub(super) struct Fast {
    short: Vec<u32>,
    long: Vec<u32>,
    window: usize,
}

impl Fast {
    fn put(table: &mut [u32], w: u64, p: usize) -> usize {
        let h = (w.wrapping_mul(0x9E3779B185EBCA87) >> (64 - table.len().trailing_zeros())) as usize;
        std::mem::replace(&mut table[h], p as u32) as usize
    }

    /// Literals up to a match (or many of them), and the match.
    fn steps(&mut self, raw: &[u8], pos: usize, rep: &[u32; 4], out: &mut Vec<Step>) {
        let mut p = pos;
        let mut quiet = 0;
        while p + 8 <= raw.len() {
            if p - pos >= MANY {
                return;
            }
            if quiet > 0 {
                quiet -= 1;
                out.push(Step::literal());
                p += 1;
                continue;
            }
            let end = raw.len().min(p + MAX);
            let mut again = Step { len: 0, back: 0 };
            for (k, &d) in rep.iter().enumerate() {
                let n = repeats(raw, p, d, end) as u32;
                if n > again.len {
                    again = Step { len: n, back: k as u32 };
                }
            }
            let w = u64_at(raw, p);
            let mut m = Match::default();
            let mut places = [Self::put(&mut self.short, w << 32, p), p];
            if !self.long.is_empty() {
                places[1] = Self::put(&mut self.long, w, p);
            }
            for a in places {
                if a < p && p - a <= self.window && u32_at(raw, a) == w as u32 {
                    let n = 4 + common(raw, a + 4, p + 4, end) as u32;
                    if n > m.len {
                        m = Match { len: n, dist: (p - a) as u32 };
                    }
                }
            }
            // a new distance costs as much as a few bytes more, the farther the more
            let price = 1 + (m.dist > 1 << 9) as u32 + (m.dist > 1 << 15) as u32;
            let s = if again.len >= 2 && again.len + price >= m.len {
                again
            } else if m.len >= 4 + (m.dist > 1 << 18) as u32 {
                Step { len: m.len, back: m.dist + 3 }
            } else {
                out.push(Step::literal());
                p += 1;
                quiet = (p - pos) >> 6;
                continue;
            };
            out.push(s);
            let stop = p + s.len as usize;
            for q in [p + 2, stop - 2, stop - 1] {
                if q > p && q + 8 <= raw.len() {
                    let w = u64_at(raw, q);
                    Self::put(&mut self.short, w << 32, q);
                    if !self.long.is_empty() {
                        Self::put(&mut self.long, w, q);
                    }
                }
            }
            return;
        }
        out.extend((p..raw.len()).map(|_| Step::literal()));
    }
}

/// one bit, as a cost
const BIT: f32 = 64.0;
/// the cost of a bit by the probability of what it is, in 16ths of it
static COST: LazyLock<[u32; 128]> = LazyLock::new(|| std::array::from_fn(|i| (-((i as f32 + 0.5) / 128.0).log2() * BIT) as u32));

/// places planned at once: a plan ends at the first place behind `FEW` that no match crosses, at `MANY` anyway
const FEW: usize = 512;
const MANY: usize = 4096;
/// bytes coded with one table of costs
const FRESH: usize = 2048;

pub(super) struct Cheapest {
    tree: Tree,
    nice: usize,
    found: Vec<Match>,
    ways: Ways,
    costs: Costs,
    /// where the costs were taken
    since: usize,
}

/// The cheapest way to every place: its cost and its last steps: one step (`len` 0: none), then, when `tail` > 0, a literal and
/// `tail` bytes more at the same distance. Known once the place is reached: the state and the last distances.
struct Ways {
    cost: Vec<u32>,
    len: Vec<u32>,
    back: Vec<u32>,
    tail: Vec<u32>,
    at: Vec<(usize, [u32; 4])>,
}

/// Costs that need many probabilities.
struct Costs {
    /// by the class of the length: the slot, and the whole distance below 128
    slot: [[u32; 64]; 4],
    near: [[u32; 128]; 4],
    align: [u32; 16],
    /// new and repeated distances, by the low bits of the position
    len: [[[u32; MAX + 1]; 4]; 2],
}

/// Costs of single bits.
struct Bits<'a> {
    p: &'a [Prob],
    c: &'static [u32; 128],
}
impl Bits<'_> {
    #[inline(always)]
    fn of(&self, at: usize, bit: u32) -> u32 {
        self.c[(self.p[at] as usize ^ (2047 & 0usize.wrapping_sub(bit as usize))) >> 4 & 127]
    }
    fn tree(&self, at: usize, v: usize, bits: u32) -> u32 {
        let (mut m, mut c) = (1, 0);
        for k in (0..bits).rev() {
            let b = v >> k & 1;
            c += self.of(at + m, b as u32);
            m = m << 1 | b;
        }
        c
    }
    fn tree_up(&self, at: usize, v: usize, bits: u32) -> u32 {
        let (mut m, mut c) = (1, 0);
        for k in 0..bits {
            let b = v >> k & 1;
            c += self.of(at + m, b as u32);
            m = m << 1 | b;
        }
        c
    }
    /// a literal behind the byte `before`; `same` is the byte at the last distance, when the state wants it
    #[inline(always)]
    fn literal(&self, x: u8, before: u8, same: Option<u8>) -> u32 {
        let t = LIT + 0x300 * (before >> 5) as usize;
        let x = x as usize | 0x100;
        let mut c = 0;
        let Some(same) = same else {
            for k in (0..8).rev() {
                c += self.of(t + (x >> (k + 1)), (x >> k & 1) as u32);
            }
            return c;
        };
        let (mut same, mut off) = (same as usize, 0x100);
        for k in (0..8).rev() {
            same <<= 1;
            let (b, d) = (same & off, x >> k & 1);
            c += self.of(t + off + b + (x >> (k + 1)), d as u32);
            off = b ^ (off & d.wrapping_sub(1));
        }
        c
    }
}

impl Costs {
    fn take(&mut self, b: &Bits) {
        for (class, (slots, near)) in self.slot.iter_mut().zip(&mut self.near).enumerate() {
            for (s, c) in slots.iter_mut().enumerate() {
                *c = b.tree(SLOT + (class << 6), s, 6) + if s >= 14 { (s as u32 / 2 - 5) * BIT as u32 } else { 0 };
            }
            for (d, c) in near.iter_mut().enumerate() {
                let s = slot(d as u32) as usize;
                let bits = if s < 4 { 0 } else { s as u32 / 2 - 1 };
                *c = slots[s] + if bits > 0 { b.tree_up(LOW + ((s - 4) << 5), d & ((1 << bits) - 1), bits) } else { 0 };
            }
        }
        self.align = std::array::from_fn(|v| b.tree_up(ALIGN, v, 4));
        for (kind, t) in self.len.iter_mut().zip([LEN, REP_LEN]) {
            let far: [u32; 256] = std::array::from_fn(|v| b.of(t, 1) + b.of(t + 1, 1) + b.tree(t + 2 + 256, v, 8));
            for (ps, c) in kind.iter_mut().enumerate() {
                for v in 0..8 {
                    c[MIN + v] = b.of(t, 0) + b.tree(t + 2 + (ps << 3), v, 3);
                    c[MIN + 8 + v] = b.of(t, 1) + b.of(t + 1, 0) + b.tree(t + 2 + 128 + (ps << 3), v, 3);
                }
                c[MIN + 16..].copy_from_slice(&far);
            }
        }
    }
    /// distance `d` (from 0) for a length of class `class`
    #[inline(always)]
    fn distance(&self, d: u32, class: usize) -> u32 {
        if d < 128 { self.near[class][d as usize] } else { self.slot[class][slot(d) as usize] + self.align[d as usize & 15] }
    }
}

impl Cheapest {
    fn new(n: usize, window: usize, depth: usize, nice: usize) -> Cheapest {
        let size = MANY + 2 * MAX + 2;
        let ways = Ways { cost: vec![0; size], len: vec![0; size], back: vec![0; size], tail: vec![0; size], at: vec![(0, [0; 4]); size] };
        let costs = Costs { slot: [[0; 64]; 4], near: [[0; 128]; 4], align: [0; 16], len: [[[0; MAX + 1]; 4]; 2] };
        Cheapest { tree: Tree::new(n, window, MIN, depth, nice), nice, found: Vec::new(), ways, costs, since: usize::MAX }
    }

    fn steps(&mut self, raw: &[u8], pos: usize, state: usize, rep: &[u32; 4], probs: &[Prob], out: &mut Vec<Step>) {
        let bits = Bits { p: probs, c: &COST };
        if self.since == usize::MAX || pos - self.since >= FRESH {
            self.costs.take(&bits);
            self.since = pos;
        }
        let costs = &self.costs;
        let Ways { cost, len, back, tail, at } = &mut self.ways;
        let left = raw.len() - pos;
        const NEVER: u32 = u32::MAX >> 1;
        cost[..=2 * MAX + 1].fill(NEVER);
        cost[0] = 0;
        // the farthest place reached, and places whose cost is set
        let (mut reach, mut clear) = (0usize, 2 * MAX + 1);
        let mut i = 0;
        // a long match that ends the plan
        let mut long = Step { len: 0, back: 0 };
        loop {
            if i > 0 {
                let from = i - len[i] as usize - if tail[i] > 0 { tail[i] as usize + 1 } else { 0 };
                let (mut s, mut r) = at[from];
                if len[i] > 0 {
                    let step = Step { len: len[i], back: back[i] };
                    s = match step.back {
                        LITERAL => AFTER_LIT[s] as usize,
                        0..4 if step.len == 1 => after_short(s),
                        0..4 => after_rep(s),
                        _ => after_match(s),
                    };
                    step.apply(&mut r);
                }
                if tail[i] > 0 {
                    s = after_rep(AFTER_LIT[s] as usize);
                }
                at[i] = (s, r);
            } else {
                at[0] = (state, *rep);
            }
            if i == left || i >= MANY || (i >= FEW && i == reach) {
                break;
            }
            let (state, rep) = at[i];
            let p = pos + i;
            let end = raw.len().min(p + MAX);
            if i + 2 * MAX + 1 > clear {
                let to = (i + 4 * MAX).min(cost.len());
                cost[clear + 1..to].fill(NEVER);
                clear = to - 1;
            }
            let ps = p & 3;
            let here = cost[i];
            // a literal, and the short repeat
            let is_match = IS_MATCH + (state << 4) + ps;
            let before = if p > 0 { raw[p - 1] } else { 0 };
            let d0 = rep[0] as usize + 1;
            let lit = here + bits.of(is_match, 0) + bits.literal(raw[p], before, (state >= 7).then(|| raw[p - d0]));
            if lit < cost[i + 1] {
                (cost[i + 1], len[i + 1], back[i + 1], tail[i + 1]) = (lit, 1, LITERAL, 0);
            }
            reach = reach.max(i + 1);
            let with = here + bits.of(is_match, 1);
            let again = with + bits.of(IS_REP + state, 1);
            let first = again + bits.of(IS_REP0 + state, 0);
            if d0 <= p && raw[p - d0] == raw[p] {
                let c = first + bits.of(IS_LONG + (state << 4) + ps, 0);
                if c < cost[i + 1] {
                    (cost[i + 1], len[i + 1], back[i + 1], tail[i + 1]) = (c, 1, 0, 0);
                }
            } else if d0 <= p {
                // a literal in the way of a repeat
                let n = repeats(raw, p + 1, rep[0], end);
                if n > 0 {
                    let s = AFTER_LIT[state] as usize;
                    let c = lit + longer(&bits, s, (p + 1) & 3) + costs.len[1][(p + 1) & 3][n];
                    let to = i + 1 + n;
                    if c < cost[to] {
                        (cost[to], len[to], back[to], tail[to]) = (c, 0, LITERAL, n as u32);
                    }
                    reach = reach.max(to);
                }
            }
            // `n` bytes at a distance, from length `from` on, `base` the cost without the length's (and the distance's) part
            let mut go = |n: usize, step_back: u32, from: usize, base: [u32; 4], kind: usize| {
                let lens = &costs.len[kind][ps];
                let mut from = from;
                // (the first lengths have distance costs of their own)
                while from <= n && from < MIN + 3 {
                    let c = base[from - MIN] + lens[from];
                    if c < cost[i + from] {
                        (cost[i + from], len[i + from], back[i + from], tail[i + from]) = (c, from as u32, step_back, 0);
                    }
                    from += 1;
                }
                if from <= n {
                    let span = i + from..i + n + 1;
                    let places = cost[span.clone()].iter_mut().zip(&mut len[span.clone()]).zip(back[span.clone()].iter_mut().zip(&mut tail[span]));
                    for (((cost, len), (back, tail)), (k, l)) in places.zip((from as u32..).zip(&lens[from..])) {
                        let c = base[3] + l;
                        let better = c < *cost;
                        *cost = if better { c } else { *cost };
                        *len = if better { k } else { *len };
                        *back = if better { step_back } else { *back };
                        *tail = if better { 0 } else { *tail };
                    }
                }
                reach = reach.max(i + n);
                // behind it a literal and the same distance again
                let q = p + n;
                let d = if step_back < 4 { rep[step_back as usize] } else { step_back - 4 };
                let end = raw.len().min(q + 1 + MAX);
                if q + 3 <= end {
                    let more = repeats(raw, q + 1, d, end);
                    if more > 0 {
                        let s = if kind == 0 { after_match(state) } else { after_rep(state) };
                        let c = base[(n - MIN).min(3)] + lens[n] + bits.of(IS_MATCH + (s << 4) + (q & 3), 0) + bits.literal(raw[q], raw[q - 1], Some(raw[q - 1 - d as usize]));
                        let c = c + longer(&bits, AFTER_LIT[s] as usize, (q + 1) & 3) + costs.len[1][(q + 1) & 3][more];
                        let to = i + n + 1 + more;
                        if c < cost[to] {
                            (cost[to], len[to], back[to], tail[to]) = (c, n as u32, step_back, more as u32);
                        }
                        reach = reach.max(to);
                    }
                }
            };
            // the last distances
            let mut most = 1;
            for (k, &d) in rep.iter().enumerate() {
                let n = repeats(raw, p, d, end);
                if n == 0 {
                    continue;
                }
                if n >= self.nice && n > long.len as usize {
                    long = Step { len: n as u32, back: k as u32 };
                }
                let c = match k {
                    0 => first + bits.of(IS_LONG + (state << 4) + ps, 1),
                    1 => again + bits.of(IS_REP0 + state, 1) + bits.of(IS_REP1 + state, 0),
                    _ => again + bits.of(IS_REP0 + state, 1) + bits.of(IS_REP1 + state, 1) + bits.of(IS_REP2 + state, k as u32 - 2),
                };
                go(n, k as u32, MIN, [c; 4], 1);
                most = most.max(n);
            }
            // new ones
            self.found.clear();
            if raw.len() - p >= 4 {
                self.tree.find(raw, p, raw.len(), end, &mut self.found);
            }
            if long.len == 0 {
                if let Some(m) = self.found.last().filter(|m| m.len as usize >= self.nice && m.len as usize > most) {
                    long = Step { len: m.len, back: m.dist + 3 };
                }
            }
            if long.len > 0 {
                break;
            }
            let base = with + bits.of(IS_REP + state, 0);
            let mut from = MIN;
            for m in &self.found {
                let n = m.len as usize;
                if n >= from {
                    go(n, m.dist + 3, from, std::array::from_fn(|k| base + costs.distance(m.dist - 1, k)), 0);
                    from = n + 1;
                }
            }
            i += 1;
        }
        // back along the way
        let start = out.len();
        if long.len > 0 {
            out.push(long);
            let p = pos + i;
            for q in p + 1..(p + long.len as usize).min(raw.len().saturating_sub(3)) {
                self.tree.skip(raw, q, raw.len());
            }
        }
        while i > 0 {
            if tail[i] > 0 {
                out.push(Step { len: tail[i], back: 0 });
                out.push(Step::literal());
            }
            if len[i] > 0 {
                out.push(Step { len: len[i], back: back[i] });
            }
            i -= len[i] as usize + if tail[i] > 0 { tail[i] as usize + 1 } else { 0 };
        }
        out[start..].reverse();
    }
}

/// what comes before the length of a repeat of the last distance
#[inline(always)]
fn longer(b: &Bits, s: usize, ps: usize) -> u32 {
    b.of(IS_MATCH + (s << 4) + ps, 1) + b.of(IS_REP + s, 1) + b.of(IS_REP0 + s, 0) + b.of(IS_LONG + (s << 4) + ps, 1)
}
