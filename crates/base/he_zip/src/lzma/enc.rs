//! The LZMA encoder: the steps that a plan chose (`parse`), coded with the model, in one stream or in chunks.
use super::model::*;
use super::parse::{Plan, Step};
use crate::Level;

/// how far back the matches of a level lie at most
pub(super) fn window(l: Level) -> usize {
    match l {
        Level::Fastest => 1 << 20,
        Level::Fast => 4 << 20,
        Level::Default => 8 << 20,
        Level::Best => 16 << 20,
    }
}

/// The range encoder. `low` has a 33rd bit for the carry, which runs into `cache` and the 0xff bytes (`held` in all) behind it.
struct Range {
    low: u64,
    range: u32,
    cache: u8,
    held: usize,
    out: Vec<u8>,
}

impl Range {
    fn new() -> Range {
        Range { low: 0, range: u32::MAX, cache: 0, held: 1, out: Vec::new() }
    }

    #[inline(always)]
    fn shift(&mut self) {
        if self.low < 0xff00_0000 || self.low > u32::MAX as u64 {
            let carry = (self.low >> 32) as u8;
            self.out.push(self.cache.wrapping_add(carry));
            for _ in 1..self.held {
                self.out.push(0xffu8.wrapping_add(carry));
            }
            self.held = 0;
            self.cache = (self.low >> 24) as u8;
        }
        self.held += 1;
        self.low = (self.low & 0x00ff_ffff) << 8;
    }

    #[inline(always)]
    fn bit(&mut self, q: &mut Prob, bit: u32) {
        let v = *q as u32;
        let bound = (self.range >> 11) * v;
        if bit == 0 {
            self.range = bound;
            *q = (v + ((2048 - v) >> 5)) as Prob;
        } else {
            self.low += bound as u64;
            self.range -= bound;
            *q = (v - (v >> 5)) as Prob;
        }
        if self.range < 1 << 24 {
            self.range <<= 8;
            self.shift();
        }
    }

    /// `n` bits of even chance
    fn plain(&mut self, v: u32, n: u32) {
        for k in (0..n).rev() {
            self.range >>= 1;
            self.low += (self.range & 0u32.wrapping_sub(v >> k & 1)) as u64;
            if self.range < 1 << 24 {
                self.range <<= 8;
                self.shift();
            }
        }
    }

    fn tree(&mut self, t: &mut [Prob], v: usize, bits: u32) {
        let mut m = 1;
        for k in (0..bits).rev() {
            let b = v >> k & 1;
            self.bit(&mut t[m], b as u32);
            m = m << 1 | b;
        }
    }
    fn tree_up(&mut self, t: &mut [Prob], v: usize, bits: u32) {
        let mut m = 1;
        for k in 0..bits {
            let b = v >> k & 1;
            self.bit(&mut t[m], b as u32);
            m = m << 1 | b;
        }
    }

    fn finish(&mut self) -> Vec<u8> {
        for _ in 0..5 {
            self.shift();
        }
        std::mem::replace(self, Range::new()).out
    }
}

/// The slot of a distance (from 0): its highest bit and the one below it.
#[inline(always)]
pub(super) fn slot(d: u32) -> u32 {
    if d < 4 {
        return d;
    }
    let k = d.ilog2();
    k << 1 | (d >> (k - 1) & 1)
}

pub(super) struct Coder<'a> {
    raw: &'a [u8],
    pos: usize,
    probs: Vec<Prob>,
    state: usize,
    rep: [u32; 4],
    rc: Range,
    plan: Plan,
    /// the steps planned, the next one last
    steps: Vec<Step>,
}

impl<'a> Coder<'a> {
    pub(super) fn new(raw: &'a [u8], window: usize, l: Level) -> Coder<'a> {
        let probs = vec![HALF; Props::default().probs()];
        Coder { raw, pos: 0, probs, state: 0, rep: [0; 4], rc: Range::new(), plan: Plan::new(raw.len(), window, l), steps: Vec::new() }
    }

    pub(super) fn pos(&self) -> usize {
        self.pos
    }

    /// Code what comes next, `raw` bytes at most, into `coded` bytes at most.
    pub(super) fn chunk(&mut self, raw: usize, coded: usize) -> Vec<u8> {
        let from = self.pos;
        while self.pos < self.raw.len() {
            if self.steps.is_empty() {
                self.plan.steps(self.raw, self.pos, self.state, &self.rep, &self.probs, &mut self.steps);
                self.steps.reverse();
            }
            let s = self.steps[self.steps.len() - 1];
            // (a step takes 20 bytes at most, the end of the stream 5)
            if self.pos - from + s.len as usize > raw || self.rc.out.len() + self.rc.held + 32 > coded {
                break;
            }
            self.steps.pop();
            self.step(s);
        }
        self.rc.finish()
    }

    /// Start with a new state; the steps already planned no longer know the last distances.
    pub(super) fn forget(&mut self) {
        let mut rep = self.rep;
        for s in self.steps.iter_mut().rev() {
            let last = rep;
            s.apply(&mut rep);
            if s.back < 4 {
                *s = if s.len == 1 { Step::literal() } else { Step { len: s.len, back: last[s.back as usize] + 4 } };
            }
        }
        self.probs.fill(HALF);
        self.state = 0;
        self.rep = [0; 4];
    }

    fn step(&mut self, s: Step) {
        let ps = self.pos & 3;
        let state = self.state;
        let (rc, probs) = (&mut self.rc, &mut self.probs[..]);
        let len = s.len as usize;
        if s.back == Step::literal().back {
            rc.bit(&mut probs[IS_MATCH + (state << 4) + ps], 0);
            let before = if self.pos > 0 { self.raw[self.pos - 1] } else { 0 };
            let x = self.raw[self.pos] as usize;
            let t = &mut probs[LIT + 0x300 * (before >> 5) as usize..][..0x300];
            if state < 7 {
                rc.tree(t, x, 8);
            } else {
                let mut same = self.raw[self.pos - 1 - self.rep[0] as usize] as usize;
                let (mut m, mut off) = (1, 0x100);
                for k in (0..8).rev() {
                    same <<= 1;
                    let (b, d) = (same & off, x >> k & 1);
                    rc.bit(&mut t[off + b + m], d as u32);
                    m = m << 1 | d;
                    off = if d == 1 { b } else { off ^ b };
                }
            }
            self.state = AFTER_LIT[state] as usize;
        } else if s.back < 4 {
            rc.bit(&mut probs[IS_MATCH + (state << 4) + ps], 1);
            rc.bit(&mut probs[IS_REP + state], 1);
            rc.bit(&mut probs[IS_REP0 + state], (s.back > 0) as u32);
            if s.back == 0 {
                rc.bit(&mut probs[IS_LONG + (state << 4) + ps], (len > 1) as u32);
            } else {
                rc.bit(&mut probs[IS_REP1 + state], (s.back > 1) as u32);
                if s.back > 1 {
                    rc.bit(&mut probs[IS_REP2 + state], (s.back > 2) as u32);
                }
            }
            if len > 1 {
                length(rc, &mut probs[REP_LEN..REP_LEN + LEN_SIZE], len, ps);
                self.state = after_rep(state);
            } else {
                self.state = after_short(state);
            }
        } else {
            rc.bit(&mut probs[IS_MATCH + (state << 4) + ps], 1);
            rc.bit(&mut probs[IS_REP + state], 0);
            length(rc, &mut probs[LEN..LEN + LEN_SIZE], len, ps);
            distance(rc, probs, s.back - 4, len);
            self.state = after_match(state);
        }
        s.apply(&mut self.rep);
        self.pos += len;
    }

    fn marker(&mut self) {
        let ps = self.pos & 3;
        self.rc.bit(&mut self.probs[IS_MATCH + (self.state << 4) + ps], 1);
        self.rc.bit(&mut self.probs[IS_REP + self.state], 0);
        length(&mut self.rc, &mut self.probs[LEN..LEN + LEN_SIZE], MIN, ps);
        distance(&mut self.rc, &mut self.probs, u32::MAX, MIN);
    }
}

fn length(rc: &mut Range, t: &mut [Prob], len: usize, ps: usize) {
    let n = len - MIN;
    rc.bit(&mut t[0], (n >= 8) as u32);
    if n < 8 {
        return rc.tree(&mut t[2 + (ps << 3)..], n, 3);
    }
    rc.bit(&mut t[1], (n >= 16) as u32);
    if n < 16 {
        rc.tree(&mut t[2 + 128 + (ps << 3)..], n - 8, 3);
    } else {
        rc.tree(&mut t[2 + 256..], n - 16, 8);
    }
}

fn distance(rc: &mut Range, probs: &mut [Prob], d: u32, len: usize) {
    let slot = slot(d) as usize;
    rc.tree(&mut probs[SLOT + ((len - MIN).min(3) << 6)..], slot, 6);
    if slot < 4 {
        return;
    }
    let bits = (slot as u32 >> 1) - 1;
    if slot < 14 {
        rc.tree_up(&mut probs[LOW + ((slot - 4) << 5)..], d as usize & ((1 << bits) - 1), bits);
    } else {
        rc.plain(d >> 4 & ((1 << (bits - 4)) - 1), bits - 4);
        rc.tree_up(&mut probs[ALIGN..], d as usize & 15, 4);
    }
}

pub(super) fn stream(raw: &[u8], l: Level, marker: bool) -> Vec<u8> {
    let mut c = Coder::new(raw, window(l), l);
    if !marker {
        return c.chunk(usize::MAX, usize::MAX);
    }
    // (all steps, then the marker, before the range coder is closed)
    while c.pos < raw.len() {
        if c.steps.is_empty() {
            c.plan.steps(raw, c.pos, c.state, &c.rep, &c.probs, &mut c.steps);
            c.steps.reverse();
        }
        let s = c.steps.pop().unwrap();
        c.step(s);
    }
    c.marker();
    c.rc.finish()
}
