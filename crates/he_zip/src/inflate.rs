//! Inflate (RFC 1951). One decoder for slices and streams: it pulls its input from a `BufRead` and writes into a buffer that holds
//! what it wrote before, so a stream only has to keep the last 32 KiB there.
//!
//! Codes are looked up in tables of two levels. An entry says all about a symbol, so that a match costs one shift for its code and
//! extra bits together; an entry for literals and lengths holds as many symbols as its index has bits for: up to three literals, or
//! up to two and the length after them.
//!
//! ```text
//! bits  0-5   the bits it takes (codes and extra bits)
//! bits  6-7   literals: how many
//! bits  8-11  the bits of the codes alone (a link: the index bits of the second table)
//! bit   12    neither literal nor length nor distance: a link (bit 13), the end of the block (bit 14), or no valid code
//! bit   15    a length (after the literals)
//! bits 16-31  the base of the length or distance (a link: where the second table starts)
//! bits 32-55  the literals
//! ```
use crate::backend::bad;
use std::io::{self, BufRead};
use std::mem::MaybeUninit;

const LITERALS: u32 = 3 << 6;
const OTHER: u32 = 1 << 12;
const LINK: u32 = 1 << 13;
const END: u32 = 1 << 14;
const LENGTH: u32 = 1 << 15;

/// index bits of the first tables
const LEN_ROOT: u32 = 10;
const DIST_ROOT: u32 = 9;
/// Sizes with the second tables: at most 2342 and 592 entries for complete codes of 288 and 32 symbols (a power of two, so that an
/// index is masked and not checked).
const LEN_SIZE: usize = 4096;
const DIST_SIZE: usize = 1024;

/// The fast loop runs while this much input and room is left: more than one round of it reads and writes.
const IN_LEFT: usize = 16;
const OUT_LEFT: usize = 336;

/// The furthest a match reaches back.
pub(crate) const WINDOW: usize = 1 << 15;

/// base and extra bits of the symbols of lengths (from 257) and distances
pub(crate) const LENGTHS: [(u16, u8); 29] = {
    let mut t = [(0, 0); 29];
    let (mut i, mut base) = (0, 3);
    while i < 28 {
        let extra = if i < 8 { 0 } else { i / 4 - 1 };
        t[i] = (base, extra as u8);
        base += 1 << extra;
        i += 1;
    }
    t[28] = (258, 0);
    t
};
pub(crate) const DISTANCES: [(u16, u8); 30] = {
    let mut t = [(0, 0); 30];
    let (mut i, mut base) = (0, 1);
    while i < 30 {
        let extra = if i < 4 { 0 } else { i / 2 - 1 };
        t[i] = (base, extra as u8);
        base += 1 << extra;
        i += 1;
    }
    t
};
/// the order in which a block's header gives the lengths of the codes for code lengths
pub(crate) const ORDER: [u8; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

/// The entries without the bits of the code.
static LEN_ENTRIES: [u64; 288] = {
    let mut t = [OTHER as u64; 288];
    let mut i = 0;
    while i < 256 {
        t[i] = 1 << 6 | (i as u64) << 32;
        i += 1;
    }
    t[256] = (OTHER | END) as u64;
    let mut i = 0;
    while i < 29 {
        t[257 + i] = (LENGTHS[i].0 as u64) << 16 | LENGTH as u64 | LENGTHS[i].1 as u64;
        i += 1;
    }
    t
};
static DIST_ENTRIES: [u32; 32] = {
    let mut t = [OTHER; 32];
    let mut i = 0;
    while i < 30 {
        t[i] = (DISTANCES[i].0 as u32) << 16 | DISTANCES[i].1 as u32;
        i += 1;
    }
    t
};
static CODE_ENTRIES: [u32; 19] = {
    let mut t = [0; 19];
    let mut i = 0;
    while i < 19 {
        t[i] = (i as u32) << 16;
        i += 1;
    }
    t
};

/// An entry of a table: with literals in 64 bits, without them in 32.
trait Entry: Copy + From<u32> + std::ops::Add<Output = Self> {}
impl Entry for u32 {}
impl Entry for u64 {}

/// The tables of the code whose symbols have the lengths `lens` (0: not used), into `t`. The code must be complete; one code of one
/// bit alone, or none, is also taken, and what it leaves open is no valid code.
fn build<E: Entry>(lens: &[u8], entries: &[E], root: u32, t: &mut [E]) -> Result<(), &'static str> {
    let mut count = [0u16; 16];
    lens.iter().for_each(|&l| count[l as usize] += 1);
    count[0] = 0;
    let max = (1..16).rev().find(|&l| count[l] > 0).unwrap_or(0) as u32;
    let open = count[1..].iter().fold(1i32, |open, &n| if open < 0 { open } else { 2 * open - n as i32 });
    if open < 0 {
        return Err("too many codes");
    }
    if open > 0 && max > 1 {
        return Err("an incomplete code");
    }
    // the symbols by length, then by value
    let mut at = [0u16; 17];
    for l in 1..16 {
        at[l + 1] = at[l] + count[l];
    }
    let mut syms = [0u16; 288];
    let mut to = at;
    for (s, &l) in lens.iter().enumerate() {
        if l > 0 {
            syms[to[l as usize] as usize] = s as u16;
            to[l as usize] += 1;
        }
    }
    let entry = |s: u16, l: u32| entries[s as usize] + E::from(l * 0x101);
    // `code` counts from its highest bit down: codes are read from their first bit
    let next = |code: u32, l: u32| {
        let open = code ^ ((1 << l) - 1);
        if open == 0 {
            return 0;
        }
        let top = 1 << open.ilog2();
        code & (top - 1) | top
    };
    // the first table doubles with every length: what it holds is valid whatever the next bit is
    t[0] = E::from(OTHER | 1);
    let mut code = 0;
    for l in 1..=root {
        t.copy_within(0..1 << (l - 1), 1 << (l - 1));
        for &s in &syms[at[l as usize] as usize..at[l as usize + 1] as usize] {
            t[code as usize] = entry(s, l);
            code = next(code, l);
        }
    }
    let (mut free, mut head, mut bits) = (1usize << root, u32::MAX, 0);
    for l in root + 1..=max {
        for i in at[l as usize]..at[l as usize + 1] {
            let first = code & ((1 << root) - 1);
            if first != head {
                // a second table for the codes that start so: with the bits of the longest of them
                head = first;
                bits = l - root;
                let mut room = 1i32 << bits;
                let mut left = count[l as usize] as i32 - (i - at[l as usize]) as i32;
                while bits + root < max && room > left {
                    room = 2 * (room - left);
                    bits += 1;
                    left = count[(bits + root) as usize] as i32;
                }
                t[first as usize] = E::from(OTHER | LINK | root | bits << 8 | (free as u32) << 16);
                free += 1 << bits;
                if free > t.len() {
                    return Err("tables too large");
                }
            }
            let e = entry(syms[i as usize], l - root);
            let table = &mut t[free - (1 << bits)..free];
            table[(code >> root) as usize..].iter_mut().step_by(1 << (l - root)).for_each(|x| *x = e);
            code = next(code, l);
        }
    }
    Ok(())
}

/// Entries of a literal become entries of all symbols that the index holds the codes of whole: see the top.
fn join(t: &mut [u64; LEN_SIZE]) {
    const ONE: u32 = 1 << 6;
    const KIND: u32 = LITERALS | OTHER;
    let codes = |e: u64| e as u32 >> 8 & 15;
    // the literal `e` before the symbols of `f`
    let before = |e: u64, f: u64| (e & 0xff_0000_0fff) + (f & 0xffff_ffff) + (f >> 32 << 40);
    // (downwards: an entry looks at entries before it, which are still single)
    for i in (0..1usize << LEN_ROOT).rev() {
        let e = t[i];
        if e as u32 & KIND != ONE {
            continue;
        }
        let one = codes(e);
        let f = t[i >> one];
        let two = one + codes(f);
        if two > LEN_ROOT || f as u32 & OTHER != 0 {
            continue;
        }
        let g = t[i >> two];
        t[i] = before(e, if f as u32 & LENGTH == 0 && two + codes(g) <= LEN_ROOT && g as u32 & OTHER == 0 { before(f, g) } else { f });
    }
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    /// before the header of a block
    Head,
    /// in a stored block, so many bytes before its end
    Stored(usize),
    Codes,
}

/// Why `run` came back.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Step {
    /// the stream is over; what follows it was not consumed
    Done,
    /// what comes next has no room
    Full,
    /// the input at hand is used up, and there is output
    Pause,
}

pub(crate) struct Inflate {
    /// bits read and not used; those above `n` are 0
    bits: u64,
    n: u32,
    state: State,
    last: bool,
    /// the tables hold the fixed codes
    fixed: bool,
    /// the input at hand was used up
    dry: bool,
    /// where the output of this stream starts in the buffer: a match reaches back no further
    pub(crate) start: usize,
    lens: [u64; LEN_SIZE],
    dists: [u32; DIST_SIZE],
}

type Room = [MaybeUninit<u8>];

impl Inflate {
    pub(crate) fn new() -> Inflate {
        Inflate { bits: 0, n: 0, state: State::Head, last: false, fixed: false, dry: false, start: 0, lens: [0; LEN_SIZE], dists: [0; DIST_SIZE] }
    }

    /// For a new stream, whose output starts at `start`.
    pub(crate) fn reset(&mut self, start: usize) {
        (self.bits, self.n, self.state, self.last, self.dry, self.start) = (0, 0, State::Head, false, false, start);
    }

    /// On with the stream: from `r` into `out` from `pos` on. All before `pos` is written, and at least the last 32 KiB of it (or all
    /// since `start`) are what this stream gave before. After an error `pos` counts what was right before it.
    pub(crate) fn run<R: BufRead>(&mut self, r: &mut R, out: &mut Room, pos: &mut usize) -> io::Result<Step> {
        let from = *pos;
        loop {
            if self.state == State::Head && self.last {
                return Ok(Step::Done);
            }
            if self.dry && *pos > from {
                return Ok(Step::Pause);
            }
            match self.state {
                State::Head => self.head(r)?,
                State::Stored(0) => self.state = State::Head,
                State::Stored(left) => {
                    let c = chunk(r)?;
                    if c.is_empty() {
                        return Err(cut());
                    }
                    let n = c.len().min(left).min(out.len() - *pos);
                    if n == 0 {
                        return Ok(Step::Full);
                    }
                    out[*pos..*pos + n].write_copy_of_slice(&c[..n]);
                    self.dry = n == c.len();
                    r.consume(n);
                    *pos += n;
                    self.state = State::Stored(left - n);
                }
                State::Codes => {
                    if out.len() - *pos >= OUT_LEFT {
                        let c = chunk(r)?;
                        if c.len() >= IN_LEFT {
                            let (used, end) = self.fast(c, out, pos);
                            self.dry = used == c.len();
                            r.consume(used);
                            if end? {
                                self.state = State::Head;
                                continue;
                            }
                        }
                    }
                    if !self.token(r, out, pos)? {
                        return Ok(Step::Full);
                    }
                }
            }
        }
    }

    /// At least `n` bits at hand (48 at most). It reads no byte that is not needed for them.
    #[inline]
    fn need<R: BufRead>(&mut self, r: &mut R, n: u32) -> io::Result<()> {
        while self.n < n {
            let c = chunk(r)?;
            let Some(&b) = c.first() else { return Err(cut()) };
            self.dry = c.len() == 1;
            r.consume(1);
            self.bits |= (b as u64) << self.n;
            self.n += 8;
        }
        Ok(())
    }
    #[inline]
    fn take<R: BufRead>(&mut self, r: &mut R, n: u32) -> io::Result<usize> {
        self.need(r, n)?;
        let x = self.bits & ((1 << n) - 1);
        self.bits >>= n;
        self.n -= n;
        Ok(x as usize)
    }

    /// The entry of the next symbols, and the bits up to their end (with the extra bits), all at hand. (With bits missing the entry
    /// may be a wrong one, but then it also asks for more.)
    fn length<R: BufRead>(&mut self, r: &mut R) -> io::Result<(u64, u32)> {
        loop {
            let mut e = self.lens[self.bits as usize & ((1 << LEN_ROOT) - 1)];
            let mut end = e as u32 & 63;
            if e as u32 & LINK != 0 && end <= self.n {
                e = second(&self.lens, e as u32, self.bits >> end);
                end += e as u32 & 63;
            }
            if end <= self.n {
                return Ok((e, end));
            }
            self.need(r, self.n + 1)?;
        }
    }
    /// The same of a distance that starts `at` bits further on.
    fn distance<R: BufRead>(&mut self, r: &mut R, at: u32) -> io::Result<(u32, u32)> {
        loop {
            let b = self.bits >> at;
            let mut d = self.dists[b as usize & ((1 << DIST_ROOT) - 1)];
            let mut end = at + (d & 63);
            if d & LINK != 0 && end <= self.n {
                d = second(&self.dists, d, self.bits >> end);
                end += d & 63;
            }
            if end <= self.n {
                return Ok((d, end));
            }
            self.need(r, self.n + 1)?;
        }
    }

    /// The symbols of one entry (with the distance) from any input into any room; false when there is no room for them.
    fn token<R: BufRead>(&mut self, r: &mut R, out: &mut Room, pos: &mut usize) -> io::Result<bool> {
        let (long, mut end) = self.length(r)?;
        let e = long as u32;
        let (mut len, mut dist) = (0, 0);
        if e & OTHER != 0 {
            if e & END == 0 {
                return Err(bad("deflate: an invalid literal or length"));
            }
            self.state = State::Head;
        } else if e & LENGTH != 0 {
            len = value(e, self.bits >> (end - (e & 63)));
            let d;
            (d, end) = self.distance(r, end)?;
            if d & OTHER != 0 {
                return Err(bad("deflate: an invalid distance"));
            }
            dist = value(d, self.bits >> (end - (d & 63)));
        }
        let count = ((e & LITERALS) >> 6) as usize;
        if count + len > out.len() - *pos {
            return Ok(false);
        }
        out[*pos..*pos + count].write_copy_of_slice(&(long >> 32).to_le_bytes()[..count]);
        *pos += count;
        if dist > *pos - self.start {
            return Err(bad("deflate: a match before the start"));
        }
        for i in *pos..*pos + len {
            out[i] = out[i - dist];
        }
        *pos += len;
        self.bits >>= end;
        self.n -= end;
        Ok(true)
    }

    /// The header of a block.
    fn head<R: BufRead>(&mut self, r: &mut R) -> io::Result<()> {
        self.last = self.take(r, 1)? == 1;
        match self.take(r, 2)? {
            0 => {
                // from the next whole byte on (fewer than 8 bits are at hand)
                (self.bits, self.n) = (0, 0);
                let len = self.take(r, 16)?;
                if self.take(r, 16)? != len ^ 0xffff {
                    return Err(bad("deflate: an invalid stored block"));
                }
                self.state = State::Stored(len);
                return Ok(());
            }
            1 => {
                if !self.fixed {
                    let mut l = [8u8; 288];
                    l[144..256].fill(9);
                    l[256..280].fill(7);
                    self.tables(&l, &[5; 32])?;
                    self.fixed = true;
                }
            }
            2 => self.dynamic(r)?,
            _ => return Err(bad("deflate: an invalid type of block")),
        }
        self.state = State::Codes;
        Ok(())
    }

    fn tables(&mut self, lens: &[u8], dists: &[u8]) -> io::Result<()> {
        self.fixed = false;
        build(lens, &LEN_ENTRIES, LEN_ROOT, &mut self.lens).map_err(|e| bad(format!("deflate: literals and lengths: {e}")))?;
        build(dists, &DIST_ENTRIES, DIST_ROOT, &mut self.dists).map_err(|e| bad(format!("deflate: distances: {e}")))?;
        join(&mut self.lens);
        Ok(())
    }

    /// The codes of a block that brings its own.
    fn dynamic<R: BufRead>(&mut self, r: &mut R) -> io::Result<()> {
        let lens = self.take(r, 5)? + 257;
        let dists = self.take(r, 5)? + 1;
        let codes = self.take(r, 4)? + 4;
        if lens > 286 || dists > 30 {
            return Err(bad("deflate: too many symbols"));
        }
        let mut l = [0u8; 19];
        for &i in &ORDER[..codes] {
            l[i as usize] = self.take(r, 3)? as u8;
        }
        let mut t = [0u32; 128];
        build(&l, &CODE_ENTRIES, 7, &mut t).map_err(|e| bad(format!("deflate: code lengths: {e}")))?;
        if l.iter().filter(|&&l| l > 0).count() < 2 {
            return Err(bad("deflate: code lengths: an incomplete code"));
        }
        let mut l = [0u8; 286 + 30];
        let mut i = 0;
        while i < lens + dists {
            let mut e = t[self.bits as usize & 127];
            while e & 63 > self.n {
                self.need(r, self.n + 1)?;
                e = t[self.bits as usize & 127];
            }
            self.bits >>= e & 63;
            self.n -= e & 63;
            let (x, n) = match e >> 16 {
                x @ 0..16 => (x as u8, 1),
                16 if i == 0 => return Err(bad("deflate: a repeated length before the first")),
                16 => (l[i - 1], 3 + self.take(r, 2)?),
                17 => (0, 3 + self.take(r, 3)?),
                _ => (0, 11 + self.take(r, 7)?),
            };
            let Some(to) = l[..lens + dists].get_mut(i..i + n) else { return Err(bad("deflate: too many lengths")) };
            to.fill(x);
            i += n;
        }
        if l[256] == 0 {
            return Err(bad("deflate: no code for the end of a block"));
        }
        self.tables(&l[..lens], &l[lens..lens + dists])
    }

    /// Symbols from `c` while input and room are plenty: the bytes used, and whether the block ended.
    fn fast(&mut self, c: &[u8], out: &mut Room, pos: &mut usize) -> (usize, io::Result<bool>) {
        let (mut at, mut end) = (0, Ok(false));
        if self.n > 0 {
            // the bits at hand, and the first bytes of `c` once more
            let mut b = [0u8; 8 + 40];
            b[..8].copy_from_slice(&(self.bits << (64 - self.n)).to_le_bytes());
            let n = c.len().min(40);
            b[8..8 + n].copy_from_slice(&c[..n]);
            at = 64 - self.n as usize;
            end = self.best(&b[..8 + n], &mut at, out, pos);
            if at < 64 {
                self.bits >>= self.n - (64 - at as u32);
                self.n = 64 - at as u32;
                return (0, end.map_err(bad));
            }
            at -= 64;
        }
        if end == Ok(false) {
            end = self.best(c, &mut at, out, pos);
        }
        let used = at.div_ceil(8);
        self.n = (8 * used - at) as u32;
        self.bits = if self.n > 0 { c[used - 1] as u64 >> (8 - self.n) } else { 0 };
        (used, end.map_err(bad))
    }

    fn best(&self, c: &[u8], at: &mut usize, out: &mut Room, pos: &mut usize) -> Result<bool, &'static str> {
        #[cfg(target_arch = "x86_64")]
        if crate::backend::wide() {
            #[target_feature(enable = "avx2,bmi1,bmi2")]
            fn wide(z: &Inflate, c: &[u8], at: &mut usize, out: &mut Room, pos: &mut usize) -> Result<bool, &'static str> {
                z.rounds(c, at, out, pos)
            }
            // SAFETY: the features were just seen
            return unsafe { wide(self, c, at, out, pos) };
        }
        self.rounds(c, at, out, pos)
    }

    /// The fast loop, from the bit `from` of `c` on; `from` is left at the first bit not used.
    #[inline(always)]
    fn rounds(&self, c: &[u8], from: &mut usize, out: &mut Room, pos: &mut usize) -> Result<bool, &'static str> {
        let (Some(in_end), Some(out_end)) = (c.len().checked_sub(IN_LEFT), out.len().checked_sub(OUT_LEFT)) else { return Ok(false) };
        assert!(self.start <= *pos);
        let (src, dst) = (c.as_ptr(), out.as_mut_ptr().cast::<u8>());
        let (lens, dists, start) = (&self.lens, &self.dists, self.start);
        let (mut at, mut o) = (*from, *pos);
        if at >> 3 > in_end || o > out_end {
            return Ok(false);
        }
        // (a shift takes the lowest 6 bits of an entry: the bits of its symbols)
        // 57 bits at least, from the bit `at` on
        macro_rules! word {
            () => {
                // SAFETY: a round starts at the byte `in_end` at most and takes 48 bits at most: the word is in `c`
                u64::from_le(unsafe { src.add(at >> 3).cast::<u64>().read_unaligned() }) >> (at & 7)
            };
        }
        let first = |bits: u64| lens[bits as usize & ((1 << LEN_ROOT) - 1)];
        let mut bits = word!();
        let mut long = first(bits);
        let end = loop {
            // here `bits` is a fresh word, and `long` the entry of its first bits
            if at >> 3 > in_end || o > out_end {
                break Ok(false);
            }
            let mut e = long as u32;
            // SAFETY: a round starts at `out_end` at most and writes at most two of these before a match
            unsafe { dst.add(o).cast::<u32>().write_unaligned(((long >> 32) as u32).to_le()) };
            o += (e >> 6 & 3) as usize;
            let mut before = bits;
            bits = bits.wrapping_shr(e);
            at += (e & 63) as usize;
            if e & (LENGTH | OTHER) == 0 {
                // (found before the new word is there: its first bits are known)
                long = first(bits);
                bits = word!();
                continue;
            }
            if e & OTHER != 0 {
                if e & LINK != 0 {
                    long = second(lens, e, bits);
                    e = long as u32;
                    // SAFETY: as above
                    unsafe { dst.add(o).cast::<u32>().write_unaligned(((long >> 32) as u32).to_le()) };
                    o += (e >> 6 & 3) as usize;
                    before = bits;
                    at += (e & 63) as usize;
                    bits = word!();
                    if e & (LENGTH | OTHER) == 0 {
                        long = first(bits);
                        continue;
                    }
                }
                if e & OTHER != 0 {
                    break if e & END != 0 { Ok(true) } else { Err("deflate: an invalid literal or length") };
                }
            }
            let len = value(e, before);
            // 41 bits at least are left; a distance takes 28 at most, the next entry's index 11
            let mut d = dists[bits as usize & ((1 << DIST_ROOT) - 1)];
            if d & OTHER != 0 {
                if d & LINK != 0 {
                    bits = bits.wrapping_shr(d);
                    at += (d & 63) as usize;
                    d = second(dists, d, bits);
                }
                if d & OTHER != 0 {
                    break Err("deflate: an invalid distance");
                }
            }
            let dist = value(d, bits);
            bits = bits.wrapping_shr(d);
            at += (d & 63) as usize;
            if dist > o - start {
                break Err("deflate: a match before the start");
            }
            long = first(bits);
            bits = word!();
            // SAFETY: the source starts in what is written, and up to 63 bytes more than `len` (258 at most) have room
            unsafe { copy(dst.add(o), dist, len) };
            o += len;
        };
        (*from, *pos) = (at, o);
        end
    }
}

/// The entry in the second table that `link` leads to, for the bits after the link's.
#[inline(always)]
fn second<E: Entry, const N: usize>(t: &[E; N], link: u32, bits: u64) -> E {
    const { assert!(N.is_power_of_two()) };
    t[((link >> 16) as usize + (bits as usize & ((1 << (link >> 8 & 15)) - 1))) & (N - 1)]
}

/// A length or distance: its base and the extra bits after its code.
#[inline(always)]
fn value(e: u32, bits: u64) -> usize {
    (e >> 16) as usize + ((bits & ((1u64 << (e & 63)) - 1)) >> (e >> 8 & 15)) as usize
}

/// times a word of so many bytes: the word again and again
const REPEAT: [u64; 8] = [0, 0x0101_0101_0101_0101, 0x0001_0001_0001_0001, 0x0001_0000_0100_0001, 1 << 32 | 1, 1 << 40 | 1, 1 << 48 | 1, 1 << 56 | 1];

/// A match of `len` bytes from `dist` before `to`.
///
/// SAFETY: the `dist` bytes before `to` are written, and `len` + 63 bytes from `to` on may be.
#[inline(always)]
unsafe fn copy(to: *mut u8, dist: usize, len: usize) {
    /// SAFETY: `N` bytes may be read `dist` before `to` and written at `to`.
    #[inline(always)]
    unsafe fn step<const N: usize>(to: *mut u8, dist: usize) {
        // SAFETY: as the caller says
        unsafe { to.cast::<[u8; N]>().write_unaligned(to.sub(dist).cast::<[u8; N]>().read_unaligned()) }
    }
    // SAFETY: every step reads bytes that are written, by an earlier step at the latest
    unsafe {
        let end = to.add(len);
        let mut to = to;
        if dist >= 32 {
            loop {
                step::<32>(to, dist);
                step::<32>(to.add(32), dist);
                to = to.add(64);
                if to >= end {
                    return;
                }
            }
        }
        if dist >= 16 {
            while to < end {
                step::<16>(to, dist);
                to = to.add(16);
            }
        } else if dist >= 8 {
            while to < end {
                step::<8>(to, dist);
                to = to.add(8);
            }
        } else {
            // the last `dist` bytes again and again: as many whole times as a word holds
            let mut x = 0u64;
            for i in 1..=dist {
                x = x << 8 | *to.sub(i) as u64;
            }
            x = x.wrapping_mul(REPEAT[dist & 7]);
            while to < end {
                to.cast::<u64>().write_unaligned(x.to_le());
                to = to.add(8 / dist * dist);
            }
        }
    }
}

/// The input at hand, empty only at its end.
#[inline(always)]
pub(crate) fn chunk<R: BufRead>(r: &mut R) -> io::Result<&[u8]> {
    while let Err(e) = r.fill_buf() {
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
    r.fill_buf()
}

pub(crate) fn cut() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "deflate: the input ends within the stream")
}
