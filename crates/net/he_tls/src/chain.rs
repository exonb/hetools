//! Whether a certificate is that of a web server with some name (RFC 5280, RFC 6125), for a client that is given the authorities it
//! trusts. ECDSA alone: P-256 with SHA-256, P-384 with SHA-384. An authority that is limited to some names is not taken, as the
//! limits are not understood here. Whether a certificate was revoked is not asked.
use crate::cert::time;
use crate::der::*;
use crate::types::Alert;
use he_crypt::{p256_verify, p384_verify};
use std::time::SystemTime;

/// Authorities between the server and a root.
const DEPTH: usize = 4;

enum Key {
    P256([u8; 65]),
    P384([u8; 97]),
}

struct Cert<'a> {
    signed: &'a [u8],
    algorithm: &'a [u8],
    signature: &'a [u8],
    issuer: &'a [u8],
    subject: &'a [u8],
    /// `YYYYMMDDhhmmssZ`
    from: String,
    until: String,
    key: Option<Key>,
    /// an authority, and how many others may be below it
    authority: Option<Option<usize>>,
    /// the first byte of keyUsage
    usage: Option<u8>,
    for_servers: bool,
    names: Vec<&'a [u8]>,
    /// something in it has to be understood, and is not
    strange: bool,
}

fn moment((tag, t): (u8, &[u8])) -> Option<String> {
    let t = std::str::from_utf8(t).ok()?;
    let digits = t.strip_suffix('Z')?.bytes().all(|b| b.is_ascii_digit());
    match (tag, t.len()) {
        (0x17, 13) if digits => Some(format!("{}{t}", if t < "50" { "20" } else { "19" })),
        (0x18, 15) if digits => Some(t.into()),
        _ => None,
    }
}

fn key(mut d: Der) -> Option<Key> {
    let (mut algorithm, bits) = (Der(d.expect(SEQUENCE)?), d.expect(BITS)?.strip_prefix(&[0])?);
    (algorithm.expect(OID)? == EC_PUBLIC_KEY).then_some(())?;
    match algorithm.expect(OID)? {
        P256 => bits.try_into().ok().map(Key::P256),
        P384 => bits.try_into().ok().map(Key::P384),
        _ => None,
    }
}

impl<'a> Cert<'a> {
    fn read(der: &'a [u8]) -> Option<Cert<'a>> {
        let mut whole = Der::only(der)?;
        let rest = whole.0;
        let mut d = Der(whole.expect(SEQUENCE)?);
        let signed = &rest[..rest.len() - whole.0.len()];
        let (algorithm, signature) = (whole.expect(SEQUENCE)?, whole.expect(BITS)?.strip_prefix(&[0])?);
        d.optional(0xa0);
        d.expect(INTEGER)?;
        (whole.0.is_empty() && d.expect(SEQUENCE)? == algorithm).then_some(())?;
        let issuer = d.expect(SEQUENCE)?;
        let mut valid = Der(d.expect(SEQUENCE)?);
        let (from, until) = (moment(valid.item()?)?, moment(valid.item()?)?);
        let subject = d.expect(SEQUENCE)?;
        let key = key(Der(d.expect(SEQUENCE)?));
        (d.optional(0x81), d.optional(0x82));
        let mut c = Cert {
            signed, algorithm, signature, issuer, subject, from, until, key,
            authority: None, usage: None, for_servers: true, names: Vec::new(), strange: false,
        };
        if let Some(x) = d.optional(0xa3) {
            let mut x = Der::only(x)?;
            while !x.0.is_empty() {
                c.extension(Der(x.expect(SEQUENCE)?))?;
            }
        }
        d.0.is_empty().then_some(c)
    }

    fn extension(&mut self, mut x: Der<'a>) -> Option<()> {
        let id = x.expect(OID)?;
        let critical = x.optional(0x01).is_some_and(|b| b != [0]);
        let value = x.expect(OCTETS)?;
        match id {
            // basicConstraints
            [0x55, 0x1d, 19] => {
                let mut d = Der::only(value)?;
                if d.optional(0x01).is_some_and(|b| b != [0]) {
                    let below = d.optional(INTEGER).map(|n| n.iter().fold(0usize, |x, b| x.saturating_mul(256).saturating_add(*b as usize)));
                    self.authority = Some(below);
                }
            }
            // keyUsage
            [0x55, 0x1d, 15] => self.usage = Some(*Der(value).expect(BITS)?.get(1).unwrap_or(&0)),
            // subjectAltName
            [0x55, 0x1d, 17] => {
                let mut d = Der::only(value)?;
                while !d.0.is_empty() {
                    let (tag, name) = d.item()?;
                    if tag == 0x82 {
                        self.names.push(name);
                    }
                }
            }
            // extKeyUsage: serverAuth, or any
            [0x55, 0x1d, 37] => {
                let mut d = Der::only(value)?;
                self.for_servers = false;
                while !d.0.is_empty() {
                    self.for_servers |= matches!(d.expect(OID)?, [0x2b, 6, 1, 5, 5, 7, 3, 1] | [0x55, 0x1d, 37, 0]);
                }
            }
            // nameConstraints
            [0x55, 0x1d, 30] => self.strange = true,
            _ => self.strange |= critical,
        }
        Some(())
    }

    fn may(&self, usage: u8) -> bool {
        !self.strange && self.for_servers && self.usage.is_none_or(|u| u & usage != 0)
    }

    fn holds(&self, now: &str) -> bool {
        self.from.as_str() <= now && now <= self.until.as_str()
    }

    fn is_signed_by(&self, by: &Cert) -> bool {
        let mut a = Der(self.algorithm);
        match (a.expect(OID), &by.key) {
            (Some(ECDSA_SHA256), Some(Key::P256(k))) => read_signature(self.signature).is_some_and(|s| p256_verify(k, self.signed, &s)),
            (Some(ECDSA_SHA384), Some(Key::P384(k))) => {
                halves::<48>(self.signature).and_then(|s| s.as_flattened().try_into().ok()).is_some_and(|s| p384_verify(k, self.signed, &s))
            }
            _ => false,
        }
    }
}

/// `*` stands for one whole label, the first.
fn is_named(pattern: &[u8], host: &str) -> bool {
    let Ok(p) = std::str::from_utf8(pattern) else { return false };
    let same = |a: &str, b: &str| !a.is_empty() && a.eq_ignore_ascii_case(b);
    match (p.strip_prefix("*."), host.split_once('.')) {
        (Some(p), Some((first, rest))) => !first.is_empty() && p.contains('.') && same(p, rest),
        (Some(_), None) => false,
        (None, _) => same(p, host),
    }
}

/// The key of the server `host`, whose certificate is the first of `chain`; the others are in any order.
pub(crate) fn judge(chain: &[&[u8]], roots: &[Vec<u8>], host: &str, now: SystemTime) -> Result<[u8; 65], Alert> {
    let now = time(now).and_then(|t| moment(Der(&t).item()?)).ok_or(Alert::INTERNAL_ERROR)?;
    let mut cert = Cert::read(chain.first().ok_or(Alert::DECODE_ERROR)?).ok_or(Alert::BAD_CERTIFICATE)?;
    let Some(Key::P256(key)) = cert.key else { return Err(Alert::UNSUPPORTED_CERTIFICATE) };
    if !cert.holds(&now) {
        return Err(Alert::CERTIFICATE_EXPIRED);
    }
    // digitalSignature
    if !cert.may(0x80) || !cert.names.iter().any(|n| is_named(n, host)) {
        return Err(Alert::CERTIFICATE_UNKNOWN);
    }
    let roots: Vec<_> = roots.iter().filter_map(|r| Cert::read(r)).filter(|r| r.holds(&now)).collect();
    for depth in 0..=DEPTH {
        if roots.iter().any(|r| r.subject == cert.issuer && cert.is_signed_by(r)) {
            return Ok(key);
        }
        // keyCertSign
        let above = |c: &Cert| c.subject == cert.issuer && c.authority.is_some_and(|n| n.is_none_or(|n| n >= depth)) && c.may(0x04) && c.holds(&now);
        let next = chain[1..].iter().filter_map(|c| Cert::read(c)).find(|c| above(c) && cert.is_signed_by(c));
        cert = next.ok_or(Alert::UNKNOWN_CA)?;
    }
    Err(Alert::UNKNOWN_CA)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{certificates, Identity, SigningKey};
    use std::time::{Duration, UNIX_EPOCH};

    /// 2027-01-01, when this chain was sent by api.cloudflare.com
    fn day() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_798_761_600)
    }

    #[test]
    fn a_server_of_the_web() {
        let (chain, roots) = (certificates(include_str!("chain/server.pem")).unwrap(), certificates(include_str!("chain/root.pem")).unwrap());
        let c: Vec<&[u8]> = chain.iter().map(Vec::as_slice).collect();
        let host = "api.cloudflare.com";
        assert!(judge(&c, &roots, host, day()).is_ok());
        assert!(judge(&c, &roots, "x.API.cloudflare.com", day()).is_ok());
        for h in ["cloudflare.com", "x.y.api.cloudflare.com", ".api.cloudflare.com", "api.cloudflare.com.evil.example", ""] {
            assert_eq!(judge(&c, &roots, h, day()), Err(Alert::CERTIFICATE_UNKNOWN), "{h}");
        }
        let year = Duration::from_secs(365 * 86400);
        assert_eq!(judge(&c, &roots, host, day() + year), Err(Alert::CERTIFICATE_EXPIRED));
        assert_eq!(judge(&c, &roots, host, day() - year), Err(Alert::CERTIFICATE_EXPIRED));
        assert_eq!(judge(&c, &[], host, day()), Err(Alert::UNKNOWN_CA));
        assert_eq!(judge(&c[..1], &roots, host, day()), Err(Alert::UNKNOWN_CA));
        // every byte of the first two counts
        for (k, at) in [(0, 200), (0, chain[0].len() - 5), (1, 300), (1, chain[1].len() - 5)] {
            let mut other = chain.clone();
            other[k][at] ^= 1;
            let c: Vec<&[u8]> = other.iter().map(Vec::as_slice).collect();
            assert!(judge(&c, &roots, host, day()).is_err(), "{k} {at}");
        }
    }

    /// The owner of some certificate is no authority, and nobody vouches for himself.
    #[test]
    fn who_is_no_authority() {
        let made = Identity::self_signed(SigningKey::new(), &["a.example"], day(), Duration::from_secs(86400)).unwrap();
        let c: Vec<&[u8]> = vec![&made.chain[0], &made.chain[0]];
        assert_eq!(judge(&c, &[], "a.example", day()), Err(Alert::UNKNOWN_CA));
        assert!(judge(&c[..1], &made.chain, "a.example", day()).is_ok());
    }
}
