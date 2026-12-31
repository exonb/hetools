//! The LZMA decoder: range decoder, model and copies in one loop.
use super::model::*;
use crate::copy::{copy_back, copy_back_exact};

/// bytes that may be read behind the last one of the stream: one symbol takes 20 at most
const PAD: usize = 32;

pub(super) struct Decoder {
    probs: Vec<Prob>,
    props: Props,
    state: usize,
    rep: [u32; 4],
}

/// The range decoder between two calls: where it reads next, and its numbers.
#[derive(Clone, Copy)]
pub(super) struct Range {
    pub at: usize,
    range: u32,
    code: u32,
}

/// The output: `pos` bytes of it are written, the dictionary starts at `base`; the content ends at `limit`, `room` bytes are there.
pub(super) struct Out {
    pub to: *mut u8,
    pub base: usize,
    pub pos: usize,
    pub limit: usize,
    pub room: usize,
    pub dict: usize,
}

#[derive(Debug, PartialEq, Clone, Copy)]
pub(super) enum Stop {
    /// `limit` is reached
    Full,
    /// there may be no room for the next match
    Room,
    /// the input is used up to the place given
    Input,
    /// the end marker
    Marker,
}

impl Range {
    /// The 5 bytes a stream begins with; the first one is 0.
    pub(super) fn new(z: &[u8], at: usize) -> Option<Range> {
        let b = z.get(at..at + 5)?;
        let code = u32::from_be_bytes([b[1], b[2], b[3], b[4]]);
        (b[0] == 0 && code != u32::MAX).then_some(Range { at: at + 5, range: u32::MAX, code })
    }
    /// At a clean end nothing is left in the decoder.
    pub(super) fn finished(&self) -> bool {
        self.code == 0
    }
}

impl Decoder {
    pub(super) fn new(props: Props) -> Decoder {
        let mut d = Decoder { probs: Vec::new(), props, state: 0, rep: [0; 4] };
        d.reset(props);
        d
    }

    /// Forget all statistics.
    pub(super) fn reset(&mut self, props: Props) {
        self.probs.clear();
        self.probs.resize(props.probs(), HALF);
        self.props = props;
        self.state = 0;
        self.rep = [0; 4];
    }

    /// Decode the stream that ends at `end`, until the content's limit, the end marker or the end of the room. None when the data is
    /// damaged or ends early.
    ///
    /// # Safety
    /// `out` must hold what it says.
    pub(super) unsafe fn stream(&mut self, z: &[u8], end: usize, rc: &mut Range, out: &mut Out) -> Option<Stop> {
        // (a symbol may start where the input ends: the range decoder holds 4 bytes)
        if end + 1 + PAD > z.len() {
            if end > PAD && rc.at < end - PAD {
                // SAFETY: as the caller's
                match unsafe { self.run(&z[..end], end - PAD, rc, out)? } {
                    Stop::Input => (),
                    s => return Some(s),
                }
            }
            let mut tail = [0u8; 2 * PAD + 1];
            let (from, n) = (rc.at, end.checked_sub(rc.at)?);
            tail[..n].copy_from_slice(&z[from..end]);
            rc.at = 0;
            // SAFETY: as the caller's
            let s = unsafe { self.run(&tail[..n + 1 + PAD], n + 1, rc, out) };
            rc.at += from;
            return s.filter(|&s| s != Stop::Input && rc.at <= end);
        }
        // SAFETY: as the caller's
        let s = unsafe { self.run(z, end + 1, rc, out) };
        s.filter(|&s| s != Stop::Input && rc.at <= end)
    }

    /// Decode until the output is full, the end marker comes, or a symbol would start at `stop` or behind it (`stop + PAD` bytes
    /// must be there).
    ///
    /// # Safety
    /// `out` must hold what it says.
    unsafe fn run(&mut self, z: &[u8], stop: usize, rc: &mut Range, out: &mut Out) -> Option<Stop> {
        assert!(stop + PAD <= z.len() && out.pos <= out.limit.min(out.room));
        // SAFETY: as the caller's
        #[cfg(target_arch = "x86_64")]
        if is_x86_feature_detected!("bmi1") && is_x86_feature_detected!("bmi2") {
            #[target_feature(enable = "bmi1,bmi2")]
            unsafe fn bmi(d: &mut Decoder, z: &[u8], stop: usize, rc: &mut Range, out: &mut Out) -> Option<Stop> {
                unsafe { d.any(z, stop, rc, out) }
            }
            return unsafe { bmi(self, z, stop, rc, out) };
        }
        unsafe { self.any(z, stop, rc, out) }
    }

    #[inline(always)]
    unsafe fn any(&mut self, z: &[u8], stop: usize, rc: &mut Range, out: &mut Out) -> Option<Stop> {
        let Range { at: mut i, mut range, mut code } = *rc;
        let probs = self.probs.as_mut_ptr();
        let zp = z.as_ptr();
        let (to, base) = (out.to, out.base);
        let mut p = out.pos;
        let mut state = self.state;
        let mut rep = self.rep;
        let (lc, lp, pb) = (self.props.lc as u32, (1usize << self.props.lp) - 1, (1usize << self.props.pb) - 1);

        // SAFETY of everything below: a symbol starts before `stop` and reads 20 bytes at most, PAD are there behind it. The
        // places of the probabilities stay inside by their making: every tree index is below the tree's size. The distances are
        // checked against what is written since `base`, the lengths against `limit`.
        macro_rules! normal {
            () => {
                if range < 1 << 24 {
                    range <<= 8;
                    code = code << 8 | unsafe { *zp.add(i) } as u32;
                    i += 1;
                }
            };
        }
        // a bit that decides the way
        macro_rules! bit {
            ($at:expr, $zero:block, $one:block) => {{
                normal!();
                let q = unsafe { &mut *probs.add($at) };
                let v = *q as u32;
                let bound = (range >> 11) * v;
                if code < bound {
                    range = bound;
                    *q = (v + ((2048 - v) >> 5)) as Prob;
                    $zero
                } else {
                    range -= bound;
                    code -= bound;
                    *q = (v - (v >> 5)) as Prob;
                    $one
                }
            }};
        }
        // a bit of a value, without a branch: 0 or 1, and all ones for 0
        macro_rules! digit {
            ($at:expr) => {{
                normal!();
                let q = unsafe { &mut *probs.add($at) };
                let v = *q as u32;
                let bound = (range >> 11) * v;
                let rest = code.wrapping_sub(bound);
                let zero = 0u32.wrapping_sub((code < bound) as u32);
                range = (range - bound) ^ (((range - bound) ^ bound) & zero);
                code = rest.wrapping_add(bound & zero);
                // v + (2048 - v) / 32 or v - v / 32
                *q = v.wrapping_sub(((v as i32).wrapping_sub(((2048 - 31) & zero) as i32) >> 5) as u32) as Prob;
                (zero.wrapping_add(1), zero)
            }};
        }
        macro_rules! tree {
            ($base:expr, $bits:literal) => {{
                let (base, mut m) = ($base, 1usize);
                for _ in 0..$bits {
                    m = m << 1 | digit!(base + m).0 as usize;
                }
                m - (1 << $bits)
            }};
        }
        macro_rules! length {
            ($base:expr, $ps:expr) => {{
                let base = $base;
                bit!(base, { tree!(base + 2 + ($ps << 3), 3) }, {
                    bit!(base + 1, { 8 + tree!(base + 2 + 128 + ($ps << 3), 3) }, { 16 + tree!(base + 2 + 256, 8) })
                }) + MIN
            }};
        }

        // a symbol that starts below this fits into the room
        let fits = if out.limit <= out.room { out.limit } else { out.room.saturating_sub(MAX) };
        let end = loop {
            if p >= fits {
                if p < out.limit {
                    break Stop::Room;
                }
                normal!();
                break Stop::Full;
            }
            if i >= stop {
                break Stop::Input;
            }
            let ps = (p - base) & pb;
            bit!(
                IS_MATCH + (state << 4) + ps,
                {
                    let before = if p > base { unsafe { *to.add(p - 1) } } else { 0 } as usize;
                    let ctx = LIT + 0x300 * ((((p - base) & lp) << lc) + (before << lc >> 8));
                    let mut m = 1usize;
                    if state >= 7 {
                        let mut same = unsafe { *to.add(p - 1 - rep[0] as usize) } as usize;
                        // 0x100 while all bits so far were those of the byte at the last distance
                        let mut off = 0x100usize;
                        for _ in 0..8 {
                            same <<= 1;
                            let b = same & off;
                            let (d, zero) = digit!(ctx + off + b + m);
                            m = m << 1 | d as usize;
                            off = b ^ (off & zero as usize);
                        }
                    } else {
                        for _ in 0..8 {
                            m = m << 1 | digit!(ctx + m).0 as usize;
                        }
                    }
                    unsafe { *to.add(p) = m as u8 };
                    p += 1;
                    state = AFTER_LIT[state] as usize;
                    continue;
                },
                {}
            );
            let len;
            bit!(
                IS_REP + state,
                {
                    len = length!(LEN, ps);
                    state = after_match(state);
                    let slot = tree!(SLOT + ((len - MIN).min(3) << 6), 6);
                    let d = if slot < 4 {
                        slot as u32
                    } else {
                        let bits = (slot as u32 >> 1) - 1;
                        let high = (2 | (slot as u32 & 1)) << bits;
                        if slot < 14 {
                            let base = LOW + ((slot - 4) << 5);
                            let (mut m, mut v) = (1usize, 0);
                            for k in 0..bits {
                                let d = digit!(base + m).0;
                                m = m << 1 | d as usize;
                                v |= d << k;
                            }
                            high + v
                        } else {
                            let mut v = 0u32;
                            for _ in 0..bits - 4 {
                                normal!();
                                range >>= 1;
                                let rest = code.wrapping_sub(range);
                                let zero = 0u32.wrapping_sub(rest >> 31);
                                code = rest.wrapping_add(range & zero);
                                v = (v << 1).wrapping_add(zero.wrapping_add(1));
                            }
                            let (mut m, mut low) = (1usize, 0);
                            for k in 0..4 {
                                let d = digit!(ALIGN + m).0;
                                m = m << 1 | d as usize;
                                low |= d << k;
                            }
                            high.wrapping_add(v << 4) + low
                        }
                    };
                    rep = [d, rep[0], rep[1], rep[2]];
                    if d == u32::MAX {
                        normal!();
                        break Stop::Marker;
                    }
                },
                {
                    if p == base {
                        return None;
                    }
                    bit!(
                        IS_REP0 + state,
                        {
                            bit!(
                                IS_LONG + (state << 4) + ps,
                                {
                                    state = after_short(state);
                                    let d = rep[0] as usize;
                                    if d >= p - base {
                                        return None;
                                    }
                                    unsafe { *to.add(p) = *to.add(p - 1 - d) };
                                    p += 1;
                                    continue;
                                },
                                {}
                            )
                        },
                        {
                            bit!(IS_REP1 + state, { rep.swap(0, 1) }, {
                                bit!(IS_REP2 + state, { rep = [rep[2], rep[0], rep[1], rep[3]] }, { rep = [rep[3], rep[0], rep[1], rep[2]] })
                            })
                        }
                    );
                    len = length!(REP_LEN, ps);
                    state = after_rep(state);
                }
            );
            let d = rep[0] as usize;
            if d >= p - base || d >= out.dict || len > out.limit - p {
                return None;
            }
            unsafe {
                if out.room - p >= MAX + 16 {
                    copy_back(to.add(p), d + 1, len);
                } else {
                    copy_back_exact(to.add(p), d + 1, len);
                }
            }
            p += len;
        };
        *rc = Range { at: i, range, code };
        self.state = state;
        self.rep = rep;
        out.pos = p;
        Some(end)
    }
}
