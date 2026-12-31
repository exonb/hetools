//! 2-bit packing: A0 C1 G2 T3, four bases a byte. `Msb`: base i at bits `6 - 2 (i % 4)` (UCSC-like, read byte by byte);
//! `Lsb`: base i at bits `2 (i % 4)` (eight bytes read as one little-endian u64 hold 32 bases in order). Anything but ACGT is
//! stored as A plus an N run; lower case is a soft-mask run. Runs are sorted half-open `[start, end]` pairs (arrays: a flat `u32` column is `as_chunks::<2>()` of it).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    Msb,
    Lsb,
}

pub type Run = [u32; 2];

#[inline(always)]
fn shift(o: Order, i: usize) -> u32 {
    match o {
        Order::Msb => (6 - 2 * (i % 4)) as u32,
        Order::Lsb => (2 * (i % 4)) as u32,
    }
}

#[inline(always)]
pub fn code(c: u8) -> Option<u8> {
    match c {
        b'A' | b'a' => Some(0),
        b'C' | b'c' => Some(1),
        b'G' | b'g' => Some(2),
        b'T' | b't' => Some(3),
        _ => None,
    }
}

fn push(v: &mut Vec<Run>, i: u32) {
    match v.last_mut() {
        Some([_, e]) if *e == i => *e += 1,
        _ => v.push([i, i + 1]),
    }
}

/// Packed bases, N runs, soft-mask runs.
pub fn encode(seq: &[u8], o: Order) -> (Vec<u8>, Vec<Run>, Vec<Run>) {
    let mut out = vec![0u8; seq.len().div_ceil(4)];
    let (mut n, mut m) = (Vec::new(), Vec::new());
    for (i, &c) in seq.iter().enumerate() {
        let k = code(c).unwrap_or_else(|| {
            push(&mut n, i as u32);
            0
        });
        if c.is_ascii_lowercase() {
            push(&mut m, i as u32);
        }
        out[i / 4] |= k << shift(o, i);
    }
    (out, n, m)
}

/// The base code at `i`.
#[inline(always)]
pub fn at(packed: &[u8], i: usize, o: Order) -> u8 {
    (packed[i / 4] >> shift(o, i)) & 3
}

/// Bases `start..end` as text: upper case, lower case inside `soft`, 'N' inside `n`.
pub fn decode(packed: &[u8], o: Order, start: usize, end: usize, n: &[Run], soft: &[Run]) -> Vec<u8> {
    const B: [u8; 4] = *b"ACGT";
    let mut out: Vec<u8> = (start..end).map(|i| B[at(packed, i, o) as usize]).collect();
    for_runs(soft, start, end, |s, e| out[s - start..e - start].make_ascii_lowercase());
    for_runs(n, start, end, |s, e| out[s - start..e - start].fill(b'N'));
    out
}

/// The runs clipped to `[start, end)`: `f(s, e)`.
pub fn for_runs(runs: &[Run], start: usize, end: usize, mut f: impl FnMut(usize, usize)) {
    let first = runs.partition_point(|&[_, e]| e as usize <= start);
    for &[s, e] in &runs[first..] {
        let (s, e) = (s as usize, e as usize);
        if s >= end {
            break;
        }
        f(s.max(start), e.min(end));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn both_orders() {
        let s = b"ACGTNNacgtTTGCAnA";
        let want: Vec<u8> = s.iter().map(|&c| if c == b'n' { b'N' } else { c }).collect();
        for o in [Order::Msb, Order::Lsb] {
            let (p, n, m) = encode(s, o);
            assert_eq!(decode(&p, o, 0, s.len(), &n, &m), want);
            assert_eq!(decode(&p, o, 3, 9, &n, &m), b"TNNacg");
            assert_eq!(n, [[4, 6], [15, 16]]);
        }
        assert_eq!(encode(b"ACGT", Order::Msb).0, [0b00_01_10_11]);
        assert_eq!(encode(b"ACGT", Order::Lsb).0, [0b11_10_01_00]);
    }
}
