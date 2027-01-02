//! bcrypt, to check passwords that were kept with it (`$2y$…`, `$2a$…`, `$2b$…`). New ones are better kept with PBKDF2 (`sha256`).
use std::sync::OnceLock;

/// Length of its result.
pub const LEN: usize = 23;

/// 18 round keys, then four boxes of 256
type Fish = [u32; 18 + 1024];

/// It begins with the digits of pi: 16 atan(1/5) - 4 atan(1/239), in 32 bit places after the whole number, two more for the rounding.
fn pi() -> &'static Fish {
    const N: usize = 1 + 18 + 1024 + 2;
    fn div(a: &mut [u32; N], d: u64) {
        a.iter_mut().fold(0, |r, x| {
            let v = r << 32 | *x as u64;
            *x = (v / d) as u32;
            v % d
        });
    }
    fn add(a: &mut [u32; N], b: &[u32; N], minus: bool) {
        a.iter_mut().zip(b).rev().fold(0i64, |c, (x, y)| {
            let v = *x as i64 + if minus { -(*y as i64) } else { *y as i64 } + c;
            *x = v as u32;
            v >> 32
        });
    }
    static PI: OnceLock<Box<Fish>> = OnceLock::new();
    PI.get_or_init(|| {
        let mut sum = [0; N];
        for (m, x, less) in [(16, 5, false), (4, 239, true)] {
            let mut t = [0; N];
            t[0] = m;
            div(&mut t, x);
            for k in 0u64.. {
                if t.iter().all(|x| *x == 0) {
                    break;
                }
                let mut part = t;
                div(&mut part, 2 * k + 1);
                add(&mut sum, &part, (k % 2 == 1) != less);
                div(&mut t, x * x);
            }
        }
        Box::new(sum[1..N - 2].try_into().unwrap())
    })
}

fn encrypt(f: &Fish, mut l: u32, mut r: u32) -> (u32, u32) {
    let s = |n: usize, x: u32| f[18 + 256 * n + (x >> (24 - 8 * n) & 255) as usize];
    for k in &f[..16] {
        l ^= k;
        r ^= (s(0, l).wrapping_add(s(1, l)) ^ s(2, l)).wrapping_add(s(3, l));
        (l, r) = (r, l);
    }
    (r ^ f[17], l ^ f[16])
}

/// The bytes again and again, as big-endian words.
fn words(b: &[u8]) -> impl Iterator<Item = u32> + '_ {
    let mut i = b.iter().cycle();
    std::iter::repeat_with(move || (0..4).fold(0, |w, _| w << 8 | *i.next().unwrap() as u32))
}

fn expand(f: &mut Fish, key: &[u8], salt: &[u8]) {
    f[..18].iter_mut().zip(words(key)).for_each(|(x, k)| *x ^= k);
    let mut salt = words(salt);
    let (mut l, mut r) = (0, 0);
    for i in (0..f.len()).step_by(2) {
        (l, r) = encrypt(f, l ^ salt.next().unwrap(), r ^ salt.next().unwrap());
        (f[i], f[i + 1]) = (l, r);
    }
}

/// 2^`cost` rounds; `salt`: 16 bytes. Of a password the first 72 bytes count, the zero at its end included.
pub fn hash(password: &[u8], salt: &[u8], cost: u32) -> [u8; LEN] {
    let mut key = password.to_vec();
    key.push(0);
    key.truncate(72);
    let mut f = *pi();
    expand(&mut f, &key, salt);
    for _ in 0..1u64 << cost {
        expand(&mut f, &key, &[0]);
        expand(&mut f, salt, &[0]);
    }
    let mut out = [0; 24];
    for (o, t) in out.chunks_exact_mut(8).zip(b"OrpheanBeholderScryDoubt".chunks_exact(8)) {
        let mut w = words(t);
        let mut x = (w.next().unwrap(), w.next().unwrap());
        for _ in 0..64 {
            x = encrypt(&f, x.0, x.1);
        }
        o[..4].copy_from_slice(&x.0.to_be_bytes());
        o[4..].copy_from_slice(&x.1.to_be_bytes());
    }
    out[..LEN].try_into().unwrap()
}

/// `$2y$12$…` -> cost, salt, key
pub fn parse(s: &str) -> Option<(u32, Vec<u8>, Vec<u8>)> {
    let bytes = |s: &str| {
        let (mut o, mut v, mut n) = (Vec::new(), 0u32, 0);
        for c in s.bytes() {
            v = v << 6 | b"./ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789".iter().position(|x| *x == c)? as u32;
            n += 6;
            if n >= 8 {
                n -= 8;
                o.push((v >> n) as u8);
            }
        }
        Some(o)
    };
    let rest = ["$2y$", "$2a$", "$2b$"].iter().find_map(|p| s.strip_prefix(p))?;
    let (cost, text) = rest.split_once('$')?;
    let cost = cost.parse().ok().filter(|c| (4..=16).contains(c))?;
    (text.len() == 53 && text.is_ascii()).then_some(())?;
    Some((cost, bytes(&text[..22])?, bytes(&text[22..])?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known() {
        assert_eq!((pi()[0], pi()[17], pi()[1041]), (0x243f6a88, 0x8979fb1b, 0x3ac372e6));
        for (p, h) in [("U*U", "$2a$05$CCCCCCCCCCCCCCCCCCCCC.E5YPO9kmyuRGyh0XouQYb4YMJKvyOeW"), ("U*U*", "$2a$05$CCCCCCCCCCCCCCCCCCCCC.VGOzA784oUp/Z0DY336zx7pLYAy0lwK")] {
            let (cost, salt, key) = parse(h).unwrap();
            assert_eq!(hash(p.as_bytes(), &salt, cost)[..], key);
            assert_ne!(hash(b"U*V", &salt, cost)[..], key);
        }
    }
}
