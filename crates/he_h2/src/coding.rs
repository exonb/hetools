//! Integers with a prefix and strings, plain or in the Huffman code (RFC 7541, 5 and appendix B): the same in HPACK and in the
//! QPACK of HTTP/3 (RFC 9204, 4.1).
use crate::types::Flaw;

/// Bits of the code of every byte, and of the end of string; the code is canonical, so that they determine it.
const LEN: [u8; 257] = [
    13, 23, 28, 28, 28, 28, 28, 28, 28, 24, 30, 28, 28, 30, 28, 28, 28, 28, 28, 28, 28, 28, 30, 28, 28, 28, 28, 28, 28, 28, 28, 28, //
    6, 10, 10, 12, 13, 6, 8, 11, 10, 10, 8, 11, 8, 6, 6, 6, 5, 5, 5, 6, 6, 6, 6, 6, 6, 6, 7, 8, 15, 6, 12, 10, //
    13, 6, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 8, 7, 8, 13, 19, 13, 14, 6, //
    15, 5, 6, 5, 6, 5, 6, 6, 6, 5, 7, 7, 6, 6, 6, 5, 6, 7, 6, 5, 5, 6, 7, 7, 7, 7, 7, 15, 11, 14, 13, 28, //
    20, 22, 20, 20, 22, 22, 22, 23, 22, 23, 23, 23, 23, 23, 24, 23, 24, 24, 22, 23, 24, 23, 23, 23, 23, 21, 22, 23, 22, 23, 23, 24, //
    22, 21, 20, 22, 22, 23, 23, 21, 23, 22, 22, 24, 21, 22, 23, 23, 21, 21, 22, 21, 23, 22, 23, 23, 20, 22, 22, 22, 23, 22, 22, 23, //
    26, 26, 20, 19, 22, 23, 22, 25, 26, 26, 26, 27, 27, 26, 24, 25, 19, 21, 26, 27, 27, 26, 27, 24, 21, 21, 26, 26, 28, 27, 27, 27, //
    20, 24, 20, 21, 22, 21, 21, 23, 22, 22, 25, 25, 24, 24, 26, 23, 26, 27, 26, 26, 27, 27, 27, 27, 27, 28, 27, 27, 27, 27, 27, 26, //
    30,
];
const MAX: usize = 30;
const EOS: u16 = 256;

struct Code {
    code: [u32; 257],
    /// the symbols in the order of their codes
    order: [u16; 257],
    /// for a length: the first code, its place in `order`, and the first 32 bits that are beyond this length
    first: [(u32, usize, u64); MAX + 1],
    /// symbol and length for the first 8 bits; length 0: a longer code
    short: [(u8, u8); 256],
}

static HUFF: Code = {
    let mut c = Code { code: [0; 257], order: [0; 257], first: [(0, 0, 0); MAX + 1], short: [(0, 0); 256] };
    let (mut code, mut n, mut len) = (0u32, 0, 1);
    while len <= MAX {
        code <<= 1;
        c.first[len].0 = code;
        c.first[len].1 = n;
        let mut s = 0;
        while s < 257 {
            if LEN[s] as usize == len {
                (c.code[s], c.order[n]) = (code, s as u16);
                if len <= 8 {
                    let (mut i, end) = ((code as usize) << (8 - len), (code as usize + 1) << (8 - len));
                    while i < end {
                        c.short[i] = (s as u8, len as u8);
                        i += 1;
                    }
                }
                code += 1;
                n += 1;
            }
            s += 1;
        }
        c.first[len].2 = (code as u64) << (32 - len);
        len += 1;
    }
    c
};

/// Bytes of `s` in the Huffman code.
pub fn huffman_len(s: &[u8]) -> usize {
    s.iter().map(|&c| LEN[c as usize] as usize).sum::<usize>().div_ceil(8)
}

pub fn huffman_encode(s: &[u8], out: &mut Vec<u8>) {
    let (mut acc, mut have) = (0u64, 0);
    for &c in s {
        acc = acc << LEN[c as usize] | HUFF.code[c as usize] as u64;
        have += LEN[c as usize] as u32;
        while have >= 8 {
            have -= 8;
            out.push((acc >> have) as u8);
        }
    }
    if have > 0 {
        out.push((acc << (8 - have)) as u8 | 0xff >> have);
    }
}

pub fn huffman_decode(s: &[u8], out: &mut Vec<u8>) -> Result<(), Flaw> {
    let (mut s, mut acc, mut have) = (s.iter(), 0u64, 0u32);
    loop {
        while have <= 56 {
            let Some(&b) = s.next() else { break };
            acc |= (b as u64) << (56 - have);
            have += 8;
        }
        if have == 0 {
            return Ok(());
        }
        // what lies beyond the end reads as ones, as the padding must
        let w = ((acc | u64::MAX.checked_shr(have).unwrap_or(0)) >> 32) as u32;
        let (sym, len) = match HUFF.short[(w >> 24) as usize] {
            (_, 0) => {
                let len = (9..MAX).find(|&l| (w as u64) < HUFF.first[l].2).unwrap_or(MAX);
                let (code, at, _) = HUFF.first[len];
                (HUFF.order[at + ((w >> (32 - len)) - code) as usize], len as u32)
            }
            (s, len) => (s as u16, len as u32),
        };
        if len > have {
            return if have < 8 && w == u32::MAX { Ok(()) } else { Err(Flaw::Bad) };
        }
        if sym == EOS {
            return Err(Flaw::Bad);
        }
        out.push(sym as u8);
        acc <<= len;
        have -= len;
    }
}

/// `v` in the low `bits` of a byte whose upper ones are `first`, and further bytes as needed.
pub fn put_int(out: &mut Vec<u8>, first: u8, bits: u32, v: u64) {
    let full = (1u64 << bits) - 1;
    if v < full {
        return out.push(first | v as u8);
    }
    out.push(first | full as u8);
    let mut v = v - full;
    while v >= 128 {
        out.push(v as u8 | 128);
        v >>= 7;
    }
    out.push(v as u8);
}

/// The integer at the start of `b`, which moves behind it; at most 63 bits in at most 9 further bytes.
pub fn take_int(b: &mut &[u8], bits: u32) -> Result<u64, Flaw> {
    let (&c, mut rest) = b.split_first().ok_or(Flaw::Cut)?;
    let full = (1u64 << bits) - 1;
    let mut v = c as u64 & full;
    if v == full {
        let mut shift = 0;
        loop {
            let (&c, r) = rest.split_first().ok_or(Flaw::Cut)?;
            rest = r;
            v += ((c & 127) as u64) << shift;
            shift += 7;
            if c < 128 {
                break;
            }
            if shift > 56 {
                return Err(Flaw::Bad);
            }
        }
    }
    *b = rest;
    Ok(v)
}

/// A string: the bit above the `bits` of its length tells the Huffman code, which is taken when it is not longer.
pub fn put_str(out: &mut Vec<u8>, first: u8, bits: u32, s: &[u8], huffman: bool) {
    match huffman_len(s) {
        n if huffman && n <= s.len() => {
            put_int(out, first | 1 << bits, bits, n as u64);
            huffman_encode(s, out);
        }
        _ => {
            put_int(out, first, bits, s.len() as u64);
            out.extend_from_slice(s);
        }
    }
}

/// Appends the string at the start of `b`, which moves behind it.
pub fn take_str(b: &mut &[u8], bits: u32, out: &mut Vec<u8>) -> Result<(), Flaw> {
    let (mut r, coded) = (*b, b.first().is_some_and(|c| c & 1 << bits != 0));
    let n = usize::try_from(take_int(&mut r, bits)?).map_err(|_| Flaw::Bad)?;
    let (s, rest) = r.split_at_checked(n).ok_or(Flaw::Cut)?;
    if coded {
        huffman_decode(s, out)?;
    } else {
        out.extend_from_slice(s);
    }
    *b = rest;
    Ok(())
}
