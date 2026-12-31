//! Frames and blocks to write: the sequences found, in the cheapest of the forms the format has.
use super::bits::Writer;
use super::dec::{BLOCK, LL, LL_CODES, ML, ML_CODES, OF};
use super::find::Finder;
use super::fse::{Encoder, Shares, MAX_LOG, SYMBOLS};
use super::huf::Code;
use super::MAGIC;
use crate::xxh::xxh64;
use crate::Level;
use std::sync::LazyLock;

/// raw bytes of the frames that a large input is split into
pub(super) fn part(l: Level) -> usize {
    match l {
        Level::Fastest | Level::Fast => 4 << 20,
        Level::Default => 8 << 20,
        Level::Best => 4 * WINDOW,
    }
}
/// how far back a match may lie; only frames of `Best` are longer
pub(super) const WINDOW: usize = 8 << 20;

/// `lit` literals, then a match of `len` bytes; `value` is its distance as the format codes it (1 to 3: one of the last ones).
#[derive(Clone, Copy, Debug)]
pub(super) struct Seq {
    pub lit: u32,
    pub value: u32,
    pub len: u32,
}

/// The sequences of a block, and all its literals.
#[derive(Default)]
pub(super) struct Block {
    pub seqs: Vec<Seq>,
    pub lits: Vec<u8>,
}

/// The value for distance `d` after `lit` literals; the last three distances `rep` become those after it.
#[inline(always)]
pub(super) fn value_of(d: u32, lit: u32, rep: &mut [u32; 3]) -> u32 {
    let names = if lit > 0 { *rep } else { [rep[1], rep[2], rep[0].wrapping_sub(1)] };
    let v = if d == names[0] {
        1
    } else if d == names[1] {
        2
    } else if d == names[2] {
        3
    } else {
        d + 3
    };
    // how many of the old distances move back by one
    let moved = if v > 3 { 3 } else { v - 1 + (lit == 0) as u32 };
    if moved > 1 {
        rep[2] = rep[1];
    }
    if moved > 0 {
        rep[1] = rep[0];
    }
    rep[0] = d;
    v
}

const LL_SMALL: [u8; 64] = small(&LL_CODES, 0);
const ML_SMALL: [u8; 131] = small(&ML_CODES, 3);
/// the code of every small length
const fn small<const N: usize, const M: usize>(codes: &[(u32, u8); M], from: usize) -> [u8; N] {
    let mut t = [0; N];
    let (mut i, mut c) = (from, 0);
    while i < N {
        while c + 1 < M && codes[c + 1].0 <= i as u32 {
            c += 1;
        }
        t[i] = c as u8;
        i += 1;
    }
    t
}
#[inline(always)]
pub(super) fn ll_code(n: u32) -> u8 {
    if n < 64 { LL_SMALL[n as usize] } else { n.ilog2() as u8 + 19 }
}
#[inline(always)]
pub(super) fn ml_code(n: u32) -> u8 {
    if n < 131 { ML_SMALL[n as usize] } else { (n - 3).ilog2() as u8 + 36 }
}

/// The tables a block leaves to the next one, as the decoder will have them.
#[derive(Clone, Default)]
struct Kept {
    huf: Option<Code>,
    /// literal lengths, offsets, match lengths
    seq: [Option<(Shares, Encoder)>; 3],
}

static FIXED: LazyLock<[(Shares, Encoder); 3]> = LazyLock::new(|| [LL, OF, ML].map(|s| (s, Encoder::new(&s))));

pub(super) fn frame(raw: &[u8], l: Level) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() / 2 + 64);
    out.extend_from_slice(&MAGIC.to_le_bytes());
    // up to the window the content is one segment, no window apart from it; its size is stated in 1, 2 or 4 bytes; with a checksum
    let n = raw.len();
    let (form, size, len) = if n < 256 { (0, n, 1) } else if n < 65536 + 256 { (1, n - 256, 2) } else { (2, n, 4) };
    if n <= WINDOW {
        out.push(form << 6 | 32 | 4);
    } else {
        out.extend_from_slice(&[form << 6 | 4, (WINDOW.ilog2() as u8 - 10) << 3]);
    }
    out.extend_from_slice(&(size as u32).to_le_bytes()[..len]);
    let mut find = Finder::new(n, l);
    let (mut kept, mut rep) = (Kept::default(), [1, 4, 8]);
    let mut b = Block::default();
    let mut from = 0;
    loop {
        let to = (from + BLOCK).min(n);
        let part = &raw[from..to];
        let last = to == n;
        let head = |kind: u32, n: usize| (last as u32 | kind << 1 | (n as u32) << 3).to_le_bytes();
        let same = from > 0 && part.iter().all(|&x| x == part[0]);
        let before = (rep, out.len());
        out.extend_from_slice(&[0; 3]);
        let mut size = usize::MAX;
        if !same {
            b.seqs.clear();
            b.lits.clear();
            find.block(raw, from, to, &mut rep, &mut b);
            if part.len() > 6 {
                let mut next = kept.clone();
                size = write(&b, &mut next, &mut out);
                if size < part.len() {
                    kept = next;
                }
            }
        }
        if same {
            // (not as the first block of a frame, which some old decoders do not take)
            out[before.1..before.1 + 3].copy_from_slice(&head(1, part.len())[..3]);
            out.push(part[0]);
            find.pass(raw, from, to);
        } else if size < part.len() {
            out[before.1..before.1 + 3].copy_from_slice(&head(2, size)[..3]);
        } else {
            rep = before.0;
            out.truncate(before.1);
            out.extend_from_slice(&head(0, part.len())[..3]);
            out.extend_from_slice(part);
        }
        from = to;
        if last {
            break;
        }
    }
    out.extend_from_slice(&(xxh64(raw) as u32).to_le_bytes());
    out
}

/// Append the content of a compressed block; its size.
fn write(b: &Block, kept: &mut Kept, out: &mut Vec<u8>) -> usize {
    let from = out.len();
    literals(&b.lits, &mut kept.huf, out);
    sequences(&b.seqs, &mut kept.seq, out);
    out.len() - from
}

fn literals(b: &[u8], kept: &mut Option<Code>, out: &mut Vec<u8>) {
    let n = b.len();
    let plain = |kind: u32, out: &mut Vec<u8>| {
        let n = n as u32;
        let (h, len) = if n < 32 { (n << 3, 1) } else if n < 4096 { (n << 4 | 4, 2) } else { (n << 4 | 12, 3) };
        out.extend_from_slice(&(h | kind).to_le_bytes()[..len]);
    };
    let mut c = [0u32; 256];
    count(b, &mut c);
    let kinds = c.iter().filter(|&&x| x > 0).count();
    if kinds == 1 && n > 3 {
        plain(1, out);
        out.push(b[0]);
        return;
    }
    let raw = |out: &mut Vec<u8>| {
        plain(0, out);
        out.extend_from_slice(b);
    };
    if kinds < 2 || n < 16 {
        return raw(out);
    }
    let code = Code::new(&c);
    let about = |bits: usize, head: usize| bits / 8 + head + if n < 1024 { 4 } else { 14 };
    let old = kept.as_ref().and_then(|k| k.cost(&c)).map(|bits| about(bits, 0)).unwrap_or(usize::MAX);
    // (a new code is described only when it can win)
    let bits = code.cost(&c).unwrap();
    let new = if about(bits, 2) < old.min(n) { code.describe().map(|d| (about(bits, d.len()), d)) } else { None };
    let (size, desc) = match new {
        Some((size, d)) if size < old => (size, Some(d)),
        _ => (old, None),
    };
    // (an eighth of a percent has to be won for the work of decoding)
    if size.saturating_add(n / 64 + 1) >= n {
        return raw(out);
    }
    let kind = if desc.is_some() { 2u64 } else { 3 };
    if desc.is_some() {
        *kept = Some(code);
    }
    let code = kept.as_ref().unwrap();
    let (form, bits, len) = if n < 1024 { (0, 10, 3) } else if n < 16384 { (2, 14, 4) } else { (3, 18, 5) };
    let head = out.len();
    out.extend_from_slice(&[0; 5][..len]);
    let from = out.len();
    out.extend_from_slice(&desc.unwrap_or_default());
    if form == 0 {
        code.write(b, out);
    } else {
        let jump = out.len();
        out.extend_from_slice(&[0; 6]);
        for (i, s) in b.chunks(n.div_ceil(4)).enumerate() {
            let from = out.len();
            code.write(s, out);
            let size = (out.len() - from) as u16;
            if i < 3 {
                out[jump + 2 * i..jump + 2 * i + 2].copy_from_slice(&size.to_le_bytes());
            }
        }
    }
    let size = out.len() - from;
    let h = kind | form << 2 | (n as u64) << 4 | (size as u64) << (4 + bits);
    out[head..head + len].copy_from_slice(&h.to_le_bytes()[..len]);
}

/// Count bytes, in four tables so that runs of one byte do not wait for themselves.
fn count(b: &[u8], c: &mut [u32; 256]) {
    let mut t = [[0u32; 256]; 4];
    let (words, rest) = b.as_chunks::<4>();
    for w in words {
        for (t, &x) in t.iter_mut().zip(w) {
            t[x as usize] += 1;
        }
    }
    rest.iter().for_each(|&x| t[0][x as usize] += 1);
    for (i, c) in c.iter_mut().enumerate() {
        *c += t.iter().map(|t| t[i]).sum::<u32>();
    }
}

fn sequences(seqs: &[Seq], kept: &mut [Option<(Shares, Encoder)>; 3], out: &mut Vec<u8>) {
    let n = seqs.len();
    match n {
        0..128 => out.push(n as u8),
        128..0x7f00 => out.extend_from_slice(&[(n >> 8) as u8 + 128, n as u8]),
        _ => out.extend_from_slice(&[255, (n - 0x7f00) as u8, ((n - 0x7f00) >> 8) as u8]),
    }
    if n == 0 {
        return;
    }
    let codes: Vec<[u8; 3]> = seqs.iter().map(|s| [ll_code(s.lit), s.value.ilog2() as u8, ml_code(s.len)]).collect();
    let mut c = [[0u32; SYMBOLS]; 3];
    for x in &codes {
        for k in 0..3 {
            c[k][x[k] as usize] += 1;
        }
    }
    let modes = out.len();
    out.push(0);
    let mut enc = Vec::with_capacity(3);
    for k in 0..3 {
        let (mode, e) = table(&c[k], n, &FIXED[k], &mut kept[k], if k == 1 { 8 } else { MAX_LOG }, out);
        out[modes] |= mode << (6 - 2 * k);
        enc.push(e);
    }
    let [ll, of, ml] = &enc[..] else { unreachable!() };
    let mut w = Writer::new(out);
    let last = codes[n - 1];
    let mut s = [ll.first(last[0]), of.first(last[1]), ml.first(last[2])];
    // the decoder goes from the first sequence to the last, reading backwards: so everything is written the other way round
    for (i, (q, c)) in seqs.iter().zip(&codes).enumerate().rev() {
        if i + 1 < n {
            of.put(&mut s[1], c[1], &mut w);
            ml.put(&mut s[2], c[2], &mut w);
            ll.put(&mut s[0], c[0], &mut w);
        }
        let ((lb, le), (mb, me)) = (LL_CODES[c[0] as usize], ML_CODES[c[2] as usize]);
        if le + me > 24 {
            w.flush();
        }
        w.put((q.lit - lb) as u64, le as u32);
        w.put((q.len - mb) as u64, me as u32);
        w.flush();
        w.put((q.value - (1 << c[1])) as u64, c[1] as u32);
        w.flush();
    }
    ml.end(s[2], &mut w);
    of.end(s[1], &mut w);
    ll.end(s[0], &mut w);
    w.finish(true);
}

/// Choose the table for the codes counted in `c`, write its description; its mode.
fn table(c: &[u32; SYMBOLS], n: usize, fixed: &'static (Shares, Encoder), kept: &mut Option<(Shares, Encoder)>, max_log: u32, out: &mut Vec<u8>) -> (u8, Encoder) {
    let kinds = c.iter().filter(|&&x| x > 0).count();
    let (mut mode, mut best) = (0, fixed.0.cost(c).unwrap_or(f32::MAX));
    if let Some(bits) = kept.as_ref().and_then(|k| k.0.cost(c)) {
        if bits <= best {
            (mode, best) = (3, bits);
        }
    }
    if kinds == 1 {
        if best > 8.0 {
            out.push(c.iter().position(|&x| x > 0).unwrap() as u8);
            *kept = None;
            return (1, Encoder::one());
        }
    } else {
        let need = (kinds.ilog2() + 2).max(5);
        let log = n.ilog2().saturating_sub(1).clamp(need, max_log.max(need)).min(max_log);
        let s = Shares::from_counts(c, log);
        let mut d = Vec::new();
        s.write(&mut d);
        if s.cost(c).unwrap() + 8.0 * (d.len() as f32) < best {
            out.extend_from_slice(&d);
            let e = Encoder::new(&s);
            *kept = Some((s, e.clone()));
            return (2, e);
        }
    }
    if mode == 0 {
        *kept = Some(fixed.clone());
    }
    (mode, kept.as_ref().unwrap().1.clone())
}
