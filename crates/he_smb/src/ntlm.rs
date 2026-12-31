//! The login: NTLMv2 (MS-NLMP), bare or within SPNEGO. MD4, MD5 and RC4 are what it prescribes; it only keeps other users of this
//! computer out, with a password that a program has made.
use crate::wire::{utf16, At, Put};
use he_hash::Md5;

const SIG: &[u8] = b"NTLMSSP\0";
const OID: [u8; 12] = [0x06, 0x0a, 0x2b, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x02, 0x02, 0x0a];
const KEY_EXCH: u32 = 0x4000_0000;
/// unicode, target, sign, NTLM, always sign, a server, extended session security, target info, version, 128 bits, key exchange, 56 bits
const FLAGS: u32 = 0x1 | 0x4 | 0x10 | 0x200 | 0x8000 | 0x2_0000 | 0x8_0000 | 0x80_0000 | 0x200_0000 | 0x2000_0000 | KEY_EXCH | 0x8000_0000;

fn md4(d: &[u8]) -> [u8; 16] {
    let mut m = d.to_vec();
    m.push(0x80);
    m.resize(m.len().next_multiple_of(64), 0);
    if m.len() - d.len() < 9 {
        m.resize(m.len() + 64, 0);
    }
    let n = m.len();
    m[n - 8..].copy_from_slice(&(d.len() as u64 * 8).to_le_bytes());
    let mut h = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    for b in m.chunks_exact(64) {
        let x: [u32; 16] = std::array::from_fn(|i| b.u32(i * 4));
        let mut s = h;
        for i in 0..48 {
            let [a, b, c, d] = s;
            let (f, k, r) = match i / 16 {
                0 => ((b & c) | (!b & d), i, [3, 7, 11, 19][i % 4]),
                1 => (((b & c) | (b & d) | (c & d)).wrapping_add(0x5a827999), i % 4 * 4 + i % 16 / 4, [3, 5, 9, 13][i % 4]),
                _ => ((b ^ c ^ d).wrapping_add(0x6ed9eba1), [0, 8, 4, 12, 2, 10, 6, 14, 1, 9, 5, 13, 3, 11, 7, 15][i % 16], [3, 9, 11, 15][i % 4]),
            };
            s = [d, a.wrapping_add(f).wrapping_add(x[k]).rotate_left(r), b, c];
        }
        h.iter_mut().zip(s).for_each(|(h, s)| *h = h.wrapping_add(s));
    }
    let mut o = [0; 16];
    o.chunks_exact_mut(4).zip(h).for_each(|(o, h)| o.copy_from_slice(&h.to_le_bytes()));
    o
}

fn hmac_md5(key: &[u8; 16], parts: &[&[u8]]) -> [u8; 16] {
    let pad = |x: u8| -> [u8; 64] { std::array::from_fn(|i| key.get(i).copied().unwrap_or(0) ^ x) };
    let run = |first: &[u8], parts: &[&[u8]]| {
        let mut h = Md5::new();
        h.update(first);
        parts.iter().for_each(|p| h.update(p));
        h.digest()
    };
    let inner = run(&pad(0x36), parts);
    run(&pad(0x5c), &[&inner])
}

fn rc4(key: &[u8], d: &[u8]) -> Vec<u8> {
    let mut s: [u8; 256] = std::array::from_fn(|i| i as u8);
    let mut j = 0u8;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, j as usize);
    }
    let (mut i, mut j) = (0u8, 0u8);
    d.iter()
        .map(|x| {
            i = i.wrapping_add(1);
            j = j.wrapping_add(s[i as usize]);
            s.swap(i as usize, j as usize);
            x ^ s[s[i as usize].wrapping_add(s[j as usize]) as usize]
        })
        .collect()
}

fn der(tag: u8, body: &[&[u8]]) -> Vec<u8> {
    let n: usize = body.iter().map(|b| b.len()).sum();
    let mut o = vec![tag];
    match n {
        0..=127 => o.push(n as u8),
        128..=255 => o.extend([0x81, n as u8]),
        _ => o.extend([0x82, (n >> 8) as u8, n as u8]),
    }
    body.iter().for_each(|b| o.extend(*b));
    o
}

/// What the server says first: this login and no other.
pub fn hint() -> Vec<u8> {
    let mechs = der(0xa0, &[&der(0x30, &[&OID])]);
    der(0x60, &[&[0x06, 0x06, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x02], &der(0xa0, &[&der(0x30, &[&mechs])])])
}

/// One login on its way.
pub struct Login {
    challenge: [u8; 8],
    /// the client speaks without SPNEGO
    bare: bool,
}

pub enum Step {
    /// send this and wait for more
    More(Vec<u8>),
    /// it is the user; the key of the session
    In(Vec<u8>, [u8; 16]),
    No,
}

impl Login {
    pub fn new(challenge: [u8; 8]) -> Login {
        Login { challenge, bare: false }
    }

    pub fn step(&mut self, token: &[u8], user: &str, password: &str, now: u64) -> Step {
        let Some(at) = token.windows(8).position(|w| w == SIG) else {
            // (it began with another kind of login: ask for this one)
            return Step::More(der(0xa1, &[&der(0x30, &[&[0xa0, 3, 0x0a, 1, 1], &der(0xa1, &[&OID])])]));
        };
        let m = &token[at..];
        match m.get(8) {
            Some(1) => {
                self.bare = at == 0;
                let c = self.challenge(now);
                Step::More(if self.bare { c } else { der(0xa1, &[&der(0x30, &[&[0xa0, 3, 0x0a, 1, 1], &der(0xa1, &[&OID]), &der(0xa2, &[&der(4, &[&c])])])]) })
            }
            Some(3) => match self.proof(m, user, password) {
                Some(key) => Step::In(if self.bare { Vec::new() } else { der(0xa1, &[&der(0x30, &[&[0xa0, 3, 0x0a, 1, 0]])]) }, key),
                None => Step::No,
            },
            _ => Step::No,
        }
    }

    fn challenge(&self, now: u64) -> Vec<u8> {
        let name = utf16("NODE");
        let mut info = Vec::new();
        for (id, v) in [(2, &name[..]), (1, &name), (4, &name), (3, &name), (7, &now.to_le_bytes()), (0, &[])] {
            info.p16(id).p16(v.len() as u16).extend(v);
        }
        let mut o = SIG.to_vec();
        o.p32(2).p16(name.len() as u16).p16(name.len() as u16).p32(56).p32(FLAGS).extend(self.challenge);
        o.p64(0).p16(info.len() as u16).p16(info.len() as u16).p32(56 + name.len() as u32);
        // version 10.0, NTLM revision 15
        o.extend([10, 0, 0, 0, 0, 0, 0, 15]);
        o.extend(name);
        o.extend(info);
        o
    }

    fn proof(&self, m: &[u8], user: &str, password: &str) -> Option<[u8; 16]> {
        let field = |at: usize| {
            let (n, from) = (m.get(at..at + 2)?.u16(0) as usize, m.get(at + 4..at + 8)?.u32(0) as usize);
            m.get(from..from.checked_add(n)?)
        };
        let (nt, domain, name, sealed) = (field(20)?, field(28)?, field(36)?, field(52)?);
        let flags = m.get(60..64)?.u32(0);
        if nt.len() < 24 || !name.text().eq_ignore_ascii_case(user) {
            return None;
        }
        let own = hmac_md5(&md4(&utf16(password)), &[&utf16(&name.text().to_uppercase()), domain]);
        let proof = hmac_md5(&own, &[&self.challenge, &nt[16..]]);
        if proof.iter().zip(&nt[..16]).fold(0, |a, (x, y)| a | (x ^ y)) != 0 {
            return None;
        }
        let key = hmac_md5(&own, &[&proof]);
        if flags & KEY_EXCH == 0 { Some(key) } else { rc4(&key, sealed).try_into().ok() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn known_answers() {
        assert_eq!(hex(&md4(b"")), "31d6cfe0d16ae931b73c59d7e0c089c0");
        assert_eq!(hex(&md4(b"message digest")), "d9130a8164549fe818874806e1c7014b");
        assert_eq!(hex(&md4(&b"1234567890".repeat(8))), "e33b4ddc9c38f2199c3e7b164fcc0536");
        assert_eq!(hex(&hmac_md5(&[0x0b; 16], &[b"Hi ", b"There"])), "9294727a3638bb1c13f48ef8158bfc9d");
        assert_eq!(hex(&rc4(b"Key", b"Plaintext")), "bbf316e8d940af0ad3");
        // MS-NLMP 4.2.4: NTOWFv2 of Password, USER, Domain
        assert_eq!(hex(&hmac_md5(&md4(&utf16("Password")), &[&utf16("USER"), &utf16("Domain")])), "0c868a403bfd7a93a3001ef22ef02e3f");
    }
}
