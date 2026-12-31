//! Compressed blocks: literals, sequences, and the copies they stand for (section 3.1.1.3 to 3.1.1.5).
use super::bits::Back;
use super::fse::{Decoder, Shares, MAX_LOG};
use super::huf;
use crate::copy::{copy_back, copy_back_exact, copy_over};
use std::ptr::copy_nonoverlapping;
use std::sync::LazyLock;

/// most bytes of a block, raw or not
pub(super) const BLOCK: usize = 128 << 10;
/// bytes that may be read after the literals
const PAD: usize = 32;

pub(super) const LL: Shares = Shares::fixed(&[4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1, -1, -1, -1, -1], 6);
pub(super) const ML: Shares = Shares::fixed(
    &[1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1],
    6,
);
pub(super) const OF: Shares = Shares::fixed(&[1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1], 5);

/// Per code the smallest length and the bits added to it.
pub(super) const LL_CODES: [(u32, u8); 36] = {
    let mut t = [(0, 0); 36];
    let bits = [1, 1, 1, 1, 2, 2, 3, 3, 4, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
    let (mut i, mut from) = (0, 0);
    while i < 36 {
        let b = if i < 16 { 0 } else { bits[i - 16] };
        t[i] = (from, b);
        from += 1 << b;
        i += 1;
    }
    t
};
pub(super) const ML_CODES: [(u32, u8); 53] = {
    let mut t = [(0, 0); 53];
    let bits = [1, 1, 1, 1, 2, 2, 3, 3, 4, 4, 5, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
    let (mut i, mut from) = (0, 3);
    while i < 53 {
        let b = if i < 32 { 0 } else { bits[i - 32] };
        t[i] = (from, b);
        from += 1 << b;
        i += 1;
    }
    t
};
/// offset codes that this decoder takes: offsets of up to 32 bits
const OF_CODES: usize = 32;
fn of_code(c: u8) -> (u32, u8) {
    (1 << c, c)
}

/// the tables of the three kinds of codes when the format's own shares are used
static FIXED: LazyLock<[Decoder; 3]> = LazyLock::new(|| [Decoder::new(&LL, |c| LL_CODES[c as usize]), Decoder::new(&OF, of_code), Decoder::new(&ML, |c| ML_CODES[c as usize])]);

enum Tab {
    None,
    Fixed,
    Own(Box<Decoder>),
}

/// What a block leaves to the next one of its frame.
pub(super) struct State {
    huf: Box<huf::Table>,
    huf_known: bool,
    /// literal lengths, offsets, match lengths
    tabs: [Tab; 3],
    rep: [u32; 3],
    lits: Vec<u8>,
    pub window: u64,
}

/// Where a block goes: `hist` bytes of the frame lie before `to`; `room` bytes may be written there, `cap` of them count.
pub(super) struct Place {
    pub to: *mut u8,
    pub hist: usize,
    pub room: usize,
    pub cap: usize,
}

impl State {
    pub(super) fn new(window: u64) -> State {
        State { huf: Box::new([0; 1 << 11]), huf_known: false, tabs: [Tab::None, Tab::None, Tab::None], rep: [1, 4, 8], lits: Vec::new(), window }
    }

    /// Decode the compressed block `z[at..end]`; the bytes it holds, None when it is damaged.
    ///
    /// # Safety
    /// `to` must hold what it says.
    pub(super) unsafe fn block(&mut self, z: &[u8], at: usize, end: usize, to: &Place) -> Option<usize> {
        let mut buf = std::mem::take(&mut self.lits);
        let r = self.parts(z, at, end, to, &mut buf);
        self.lits = buf;
        r
    }

    unsafe fn parts(&mut self, z: &[u8], at: usize, end: usize, to: &Place, buf: &mut Vec<u8>) -> Option<usize> {
        let z = z.get(..end)?;
        let (lits, at) = self.literals(z, at, buf)?;
        let first = *z.get(at)? as usize;
        let (n, mut at) = match first {
            0..128 => (first, at + 1),
            128..255 => ((first - 128) << 8 | *z.get(at + 1)? as usize, at + 2),
            _ => (*z.get(at + 1)? as usize + ((*z.get(at + 2)? as usize) << 8) + 0x7f00, at + 3),
        };
        if n == 0 {
            if at != end || lits.n > to.cap {
                return None;
            }
            // SAFETY: `cap` bytes may be written, `lits` holds n
            unsafe { copy_nonoverlapping(lits.p, to.to, lits.n) };
            return Some(lits.n);
        }
        let modes = *z.get(at)?;
        at += 1;
        if modes & 3 != 0 {
            return None;
        }
        type Code = fn(u8) -> (u32, u8);
        let kinds: [(usize, u32, Code); 3] = [(36, 9, |c| LL_CODES[c as usize]), (OF_CODES, 8, of_code), (53, 9, |c| ML_CODES[c as usize])];
        for (i, (symbols, log, code)) in kinds.into_iter().enumerate() {
            match modes >> (6 - 2 * i) & 3 {
                0 => self.tabs[i] = Tab::Fixed,
                1 => {
                    let s = *z.get(at)?;
                    at += 1;
                    if s as usize >= symbols {
                        return None;
                    }
                    self.tabs[i] = Tab::Own(Box::new(Decoder::one(code(s))));
                }
                2 => {
                    let (s, used) = Shares::read(&z[at..], symbols, log)?;
                    at += used;
                    self.tabs[i] = Tab::Own(Box::new(Decoder::new(&s, code)));
                }
                _ => (),
            }
        }
        let fixed = &*FIXED;
        let tab = |i: usize| match &self.tabs[i] {
            Tab::None => None,
            Tab::Fixed => Some(&fixed[i]),
            Tab::Own(d) => Some(&**d),
        };
        let tabs = [tab(0)?, tab(1)?, tab(2)?];
        let r = Back::new(z, at, end)?;
        // SAFETY: as the caller's
        unsafe { run(r, n, tabs, &lits, &mut self.rep, self.window, to) }
    }

    /// The literals of a block, and where its sequences start.
    fn literals<'a>(&mut self, z: &'a [u8], at: usize, buf: &'a mut Vec<u8>) -> Option<(Lits, usize)> {
        let head = z.get(at..).filter(|h| !h.is_empty())?;
        let kind = head[0] & 3;
        let word = (0..5).fold(0u64, |w, i| w | (head.get(i).copied().unwrap_or(0) as u64) << (8 * i));
        let form = word >> 2 & 3;
        if kind < 2 {
            let (n, used) = match form {
                1 => ((word >> 4) as usize & 0xfff, 2),
                3 => ((word >> 4) as usize & 0xfffff, 3),
                _ => ((word >> 3) as usize & 31, 1),
            };
            let at = at + used;
            if n > BLOCK {
                return None;
            }
            if kind == 1 {
                let x = *z.get(at)?;
                buf.clear();
                buf.resize(n + PAD, x);
                return Some((Lits { p: buf.as_ptr(), n }, at + 1));
            }
            let b = z.get(at..at + n)?;
            if z.len() - (at + n) >= PAD {
                return Some((Lits { p: b.as_ptr(), n }, at + n));
            }
            buf.clear();
            buf.extend_from_slice(b);
            buf.resize(n + PAD, 0);
            return Some((Lits { p: buf.as_ptr(), n }, at + n));
        }
        let (bits, used) = [(10, 3), (10, 3), (14, 4), (18, 5)][form as usize];
        let n = (word >> 4) as usize & ((1 << bits) - 1);
        let size = (word >> (4 + bits)) as usize & ((1 << bits) - 1);
        let mut at = at + used;
        let end = at + size;
        if n > BLOCK || n == 0 || end > z.len() {
            return None;
        }
        if kind == 2 {
            self.huf_known = false;
            at += huf::read(&z[at..end], &mut self.huf)?;
            self.huf_known = true;
        } else if !self.huf_known {
            return None;
        }
        if buf.len() < n + PAD {
            buf.resize(n + PAD, 0);
        }
        if form == 0 {
            huf::one(z, at, end, &self.huf, &mut buf[..n])?;
        } else {
            huf::four(z, at, end, &self.huf, &mut buf[..n])?;
        }
        Some((Lits { p: buf.as_ptr(), n }, end))
    }
}

/// `n` literals at `p`, `PAD` readable bytes behind them
struct Lits {
    p: *const u8,
    n: usize,
}

/// Decode `n` sequences and do what they say.
///
/// # Safety
/// `to` must hold what it says, `lits` too.
#[inline(always)]
unsafe fn run_any(mut r: Back, n: usize, [ll, of, ml]: [&Decoder; 3], lits: &Lits, reps: &mut [u32; 3], window: u64, to: &Place) -> Option<usize> {
    let mut s = [r.take(ll.log) as usize, r.take(of.log) as usize, r.take(ml.log) as usize];
    let mut rep = *reps;
    let (mut o, mut l) = (0usize, 0usize);
    let window = window.min(usize::MAX as u64) as usize;
    const MASK: usize = (1 << MAX_LOG) - 1;
    for i in (0..n).rev() {
        if !r.fill() {
            return None;
        }
        let (cl, co, cm) = (ll.t[s[0] & MASK], of.t[s[1] & MASK], ml.t[s[2] & MASK]);
        let value = co.base.wrapping_add(r.take(co.extra as u32) as u32);
        // (three codes, 26 bits, follow the lengths' at most 32)
        let many = co.extra + cm.extra + cl.extra > 30;
        if many && !r.fill() {
            return None;
        }
        let m = cm.base as usize + r.take(cm.extra as u32) as usize;
        let k = cl.base as usize + r.take(cl.extra as u32) as usize;
        if many && !r.fill() {
            return None;
        }
        if i > 0 {
            s[0] = cl.next as usize + r.take(cl.bits as u32) as usize;
            s[2] = cm.next as usize + r.take(cm.bits as u32) as usize;
            s[1] = co.next as usize + r.take(co.bits as u32) as usize;
        }
        let dist = if value > 3 {
            rep = [value - 3, rep[0], rep[1]];
            value - 3
        } else {
            let which = value - 1 + (k == 0) as u32;
            let d = if which == 3 { rep[0].wrapping_sub(1) } else { rep[which as usize] };
            if which > 1 {
                rep[2] = rep[1];
            }
            if which > 0 {
                rep[1] = rep[0];
                rep[0] = d;
            }
            d
        } as usize;
        // SAFETY: with 32 bytes of room behind the match the copies stay inside; else they are exact
        unsafe {
            let (src, d) = (lits.p.add(l), to.to.add(o));
            if k > lits.n - l || dist == 0 || dist > to.hist + o + k || dist > window {
                return None;
            }
            if o + k + m + 32 <= to.room {
                copy_nonoverlapping(src, d, 16);
                if k > 16 {
                    copy_over(src.add(16), d.add(16), k - 16);
                }
                copy_back(d.add(k), dist, m);
            } else {
                if o + k + m > to.cap {
                    return None;
                }
                copy_nonoverlapping(src, d, k);
                copy_back_exact(d.add(k), dist, m);
            }
        }
        l += k;
        o += k + m;
    }
    if r.left() != 0 || o + (lits.n - l) > to.cap {
        return None;
    }
    *reps = rep;
    // SAFETY: inside `cap`
    unsafe { copy_nonoverlapping(lits.p.add(l), to.to.add(o), lits.n - l) };
    Some(o + lits.n - l)
}

/// `run_any`, compiled a second time for processors with BMI2 (shifts by a variable count).
///
/// # Safety
/// As `run_any`.
unsafe fn run(r: Back, n: usize, t: [&Decoder; 3], lits: &Lits, rep: &mut [u32; 3], window: u64, to: &Place) -> Option<usize> {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("bmi1") && is_x86_feature_detected!("bmi2") {
        #[target_feature(enable = "bmi1,bmi2")]
        unsafe fn bmi(r: Back, n: usize, t: [&Decoder; 3], lits: &Lits, rep: &mut [u32; 3], window: u64, to: &Place) -> Option<usize> {
            unsafe { run_any(r, n, t, lits, rep, window, to) }
        }
        // SAFETY: the processor has these instructions
        return unsafe { bmi(r, n, t, lits, rep, window, to) };
    }
    unsafe { run_any(r, n, t, lits, rep, window, to) }
}
