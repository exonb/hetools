//! Integers of variable length (RFC 9000, 16); HTTP/3 uses them too.

/// The largest value that can be written.
pub const MAX: u64 = (1 << 62) - 1;

pub const fn len(v: u64) -> usize {
    match v {
        0..0x40 => 1,
        0x40..0x4000 => 2,
        0x4000..0x4000_0000 => 4,
        _ => 8,
    }
}

pub fn put(out: &mut Vec<u8>, v: u64) {
    match len(v) {
        1 => out.push(v as u8),
        2 => out.extend((v as u16 | 0x4000).to_be_bytes()),
        4 => out.extend((v as u32 | 0x8000_0000).to_be_bytes()),
        _ => {
            assert!(v <= MAX, "an integer of 62 bits");
            out.extend((v | 0xc000_0000_0000_0000).to_be_bytes());
        }
    }
}

/// The integer at the start of `b`, which moves behind it; None: it is cut off, and `b` stays.
pub fn take(b: &mut &[u8]) -> Option<u64> {
    let n = 1 << (b.first()? >> 6);
    let (v, rest) = b.split_at_checked(n)?;
    *b = rest;
    Some(v[1..].iter().fold(v[0] as u64 & 0x3f, |a, x| a << 8 | *x as u64))
}

/// `n` bytes from the start of `b`, which moves behind them.
pub fn bytes<'a>(b: &mut &'a [u8], n: u64) -> Option<&'a [u8]> {
    let (v, rest) = b.split_at_checked(usize::try_from(n).ok()?)?;
    *b = rest;
    Some(v)
}
