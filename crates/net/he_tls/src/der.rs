//! The little ASN.1 there is to certificates, keys and signatures: strict DER, read and written.

pub const SEQUENCE: u8 = 0x30;
pub const INTEGER: u8 = 0x02;
pub const BITS: u8 = 0x03;
pub const OCTETS: u8 = 0x04;
pub const OID: u8 = 0x06;

/// 1.2.840.10045.2.1
pub const EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
/// 1.2.840.10045.3.1.7
pub const P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
/// 1.2.840.10045.4.3.2
pub const ECDSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
/// 1.3.132.0.34
pub const P384: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x22];
/// 1.2.840.10045.4.3.3
pub const ECDSA_SHA384: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03];

/// Reads one item after the other.
pub struct Der<'a>(pub &'a [u8]);

impl<'a> Der<'a> {
    /// Tag and contents; `None` for all that DER does not allow. Tags of more than one byte do not occur here.
    pub fn item(&mut self) -> Option<(u8, &'a [u8])> {
        let (&[tag, first], mut rest) = self.0.split_first_chunk::<2>()?;
        let len = if first < 0x80 {
            first as usize
        } else {
            let (bytes, r) = rest.split_at_checked((first & 0x7f) as usize).filter(|b| (1..=4).contains(&b.0.len()))?;
            rest = r;
            // the shortest form only
            Some(bytes.iter().fold(0, |n, b| n << 8 | *b as usize)).filter(|n| *n >= 0x80 && bytes[0] != 0)?
        };
        let (contents, rest) = rest.split_at_checked(len)?;
        self.0 = rest;
        Some((tag, contents))
    }

    pub fn expect(&mut self, tag: u8) -> Option<&'a [u8]> {
        self.item().filter(|i| i.0 == tag).map(|i| i.1)
    }

    /// The one item there is, a sequence.
    pub fn only(data: &'a [u8]) -> Option<Der<'a>> {
        let mut d = Der(data);
        let inner = d.expect(SEQUENCE)?;
        d.0.is_empty().then_some(Der(inner))
    }

    /// Pass over an item that may be missing.
    pub fn optional(&mut self, tag: u8) -> Option<&'a [u8]> {
        if self.0.first() == Some(&tag) { self.expect(tag) } else { None }
    }
}

pub fn item(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let len: usize = parts.iter().map(|p| p.len()).sum();
    let mut o = vec![tag];
    if len < 0x80 {
        o.push(len as u8);
    } else {
        let b = len.to_be_bytes();
        let b = &b[b.iter().take_while(|b| **b == 0).count()..];
        o.push(0x80 | b.len() as u8);
        o.extend(b);
    }
    o.extend(parts.concat());
    o
}

/// A number that is not negative, highest byte first.
pub fn integer(n: &[u8]) -> Vec<u8> {
    let n = &n[n.iter().take_while(|b| **b == 0).count().min(n.len() - 1)..];
    item(INTEGER, &[if n[0] >= 0x80 { &[0] } else { &[] }, n])
}

/// (r, s) as DER.
pub fn signature(rs: &[u8; 64]) -> Vec<u8> {
    item(SEQUENCE, &[&integer(&rs[..32]), &integer(&rs[32..])])
}

/// (r, s) out of DER; `None` if one of them is negative or has more than 256 bits.
pub fn read_signature(der: &[u8]) -> Option<[u8; 64]> {
    halves::<32>(der)?.as_flattened().try_into().ok()
}

/// The same for numbers of N bytes.
pub fn halves<const N: usize>(der: &[u8]) -> Option<[[u8; N]; 2]> {
    let mut d = Der::only(der)?;
    let mut o = [[0; N]; 2];
    for half in &mut o {
        let n = match d.expect(INTEGER)? {
            [0, rest @ ..] if rest.first().is_some_and(|b| *b >= 0x80) => rest,
            [0] => &[],
            n if n.first().is_some_and(|b| (1..0x80).contains(b)) => n,
            _ => return None,
        };
        half[N.checked_sub(n.len())?..].copy_from_slice(n);
    }
    d.0.is_empty().then_some(o)
}

/// The algorithm of a key: P-256 or nothing.
pub fn is_p256(algorithm: &[u8]) -> bool {
    let mut d = Der(algorithm);
    d.expect(OID) == Some(EC_PUBLIC_KEY) && d.expect(OID) == Some(P256) && d.0.is_empty()
}

/// The contents of a bit string that is an uncompressed point.
pub fn point(bits: &[u8]) -> Option<[u8; 65]> {
    bits.strip_prefix(&[0])?.try_into().ok()
}

/// The public key of an X.509 certificate, if it is one of P-256. Nothing else in the certificate is judged.
pub fn certificate_key(certificate: &[u8]) -> Option<[u8; 65]> {
    let mut signed = Der(Der::only(certificate)?.expect(SEQUENCE)?);
    signed.optional(0xa0);
    signed.expect(INTEGER)?;
    // algorithm, issuer, validity, subject
    for _ in 0..4 {
        signed.expect(SEQUENCE)?;
    }
    let mut key = Der(signed.expect(SEQUENCE)?);
    is_p256(key.expect(SEQUENCE)?).then_some(())?;
    point(key.expect(BITS)?).filter(|_| key.0.is_empty())
}
