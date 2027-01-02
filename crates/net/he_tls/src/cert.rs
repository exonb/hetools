//! Certificates: a self-signed one made (RFC 5280), chain and key read from PEM (RFC 7468, 5958, 5915).
use crate::der::*;
use crate::types::Identity;
use he_crypt::{random, SigningKey};
use he_hash::{b64, sha256, unb64};
use std::io::{Error, ErrorKind, Result};
use std::net::IpAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The SHA-256 of a certificate in DER: what [`crate::Client::pins`] and the `serverCertificateHashes` of browsers want.
#[must_use]
pub fn fingerprint(certificate: &[u8]) -> [u8; 32] {
    sha256(certificate)
}

fn bad(what: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidData, what.into())
}

/// UTCTime until 2049, GeneralizedTime from then on.
pub(crate) fn time(t: SystemTime) -> Option<Vec<u8>> {
    let s = t.duration_since(UNIX_EPOCH).ok()?.as_secs();
    // days since 0000-03-01, in eras of 400 years: a year that begins with March has its leap day at the end
    let days = s / 86400 + 719468;
    let (era, day) = (days / 146097, days % 146097);
    let year = (day - day / 1460 + day / 36524 - day / 146096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let (d, m) = (day - (153 * month + 2) / 5 + 1, if month < 10 { month + 3 } else { month - 9 });
    let y = year + era * 400 + (m <= 2) as u64;
    let rest = format!("{m:02}{d:02}{:02}{:02}{:02}Z", s / 3600 % 24, s / 60 % 60, s % 60);
    match y {
        ..2050 => Some(item(0x17, &[format!("{:02}{rest}", y % 100).as_bytes()])),
        2050..10000 => Some(item(0x18, &[format!("{y}{rest}").as_bytes()])),
        _ => None,
    }
}

fn algorithm(oids: &[&[u8]]) -> Vec<u8> {
    let oids: Vec<_> = oids.iter().map(|o| item(OID, &[o])).collect();
    item(SEQUENCE, &[&oids.concat()])
}

/// id-ce-`id`
fn extension(id: u8, critical: bool, value: &[u8]) -> Vec<u8> {
    let critical: &[u8] = if critical { &[0x01, 0x01, 0xff] } else { &[] };
    item(SEQUENCE, &[&item(OID, &[&[0x55, 0x1d, id]]), critical, &item(OCTETS, &[value])])
}

fn alternative_name(name: &str) -> Result<Vec<u8>> {
    match name.parse() {
        Ok(IpAddr::V4(a)) => Ok(item(0x87, &[&a.octets()])),
        Ok(IpAddr::V6(a)) => Ok(item(0x87, &[&a.octets()])),
        Err(_) if (1..=253).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._*".contains(&b)) => {
            Ok(item(0x82, &[name.as_bytes()]))
        }
        Err(_) => Err(bad(format!("neither a host name nor an address: {name:?}"))),
    }
}

/// The blocks of a PEM text: label and contents. Text between them is passed over.
fn blocks(text: &str) -> Result<Vec<(&str, Vec<u8>)>> {
    let mut o = Vec::new();
    let mut rest = text;
    while let Some((_, r)) = rest.split_once("-----BEGIN ") {
        let (label, r) = r.split_once("-----").ok_or_else(|| bad("PEM: a BEGIN without its end"))?;
        let (data, r) = r.split_once(&format!("-----END {label}-----")).ok_or_else(|| bad(format!("PEM: no END {label}")))?;
        let data: String = data.split_ascii_whitespace().collect();
        o.push((label, unb64(&data).ok_or_else(|| bad(format!("PEM: {label} is not base64")))?));
        rest = r;
    }
    Ok(o)
}

/// The certificates of a PEM text in DER, as [`crate::Client::roots`] wants them.
pub fn certificates(text: &str) -> Result<Vec<Vec<u8>>> {
    Ok(blocks(text)?.into_iter().filter(|b| b.0 == "CERTIFICATE").map(|b| b.1).collect())
}

fn pem(label: &str, der: &[u8]) -> String {
    let text = b64(der);
    let lines: Vec<_> = text.as_bytes().chunks(64).map(|l| std::str::from_utf8(l).expect("base64")).collect();
    format!("-----BEGIN {label}-----\n{}\n-----END {label}-----\n", lines.join("\n"))
}

/// ECPrivateKey; a curve or public key that is given has to fit.
fn sec1(der: &[u8]) -> Option<SigningKey> {
    let mut d = Der::only(der)?;
    (d.expect(INTEGER)? == [1]).then_some(())?;
    let key = SigningKey::of(d.expect(OCTETS)?.try_into().ok()?)?;
    if let Some(curve) = d.optional(0xa0) {
        (curve == item(OID, &[P256])).then_some(())?;
    }
    if let Some(public) = d.optional(0xa1) {
        (point(Der(public).expect(BITS)?)? == *key.public()).then_some(())?;
    }
    d.0.is_empty().then_some(key)
}

fn pkcs8(der: &[u8]) -> Option<SigningKey> {
    let mut d = Der::only(der)?;
    matches!(d.expect(INTEGER)?, [0 | 1]).then_some(())?;
    is_p256(d.expect(SEQUENCE)?).then_some(())?;
    // attributes may follow
    sec1(d.expect(OCTETS)?)
}

impl Identity {
    /// A certificate signed by its own key, for host names and IP addresses. Browsers that are given its [`fingerprint`] accept at most
    /// 14 days of validity.
    pub fn self_signed(key: SigningKey, names: &[&str], from: SystemTime, valid: Duration) -> Result<Identity> {
        let first = names.first().ok_or_else(|| bad("a certificate needs a name"))?;
        let alternative = names.iter().map(|n| alternative_name(n)).collect::<Result<Vec<_>>>()?.concat();
        let until = from.checked_add(valid).and_then(time);
        let (from, until) = time(from).zip(until).ok_or_else(|| bad("the validity is out of range"))?;
        let mut serial = random::<16>();
        serial[0] = serial[0] & 0x7f | 0x40;
        // a common name has at most 64 characters
        let common = item(0x0c, &[if first.len() <= 64 { first.as_bytes() } else { b"self-signed" }]);
        let name = item(SEQUENCE, &[&item(0x31, &[&item(SEQUENCE, &[&item(OID, &[&[0x55, 0x04, 0x03]]), &common])])]);
        let extensions = [
            // subjectAltName, basicConstraints: no authority, keyUsage: digitalSignature, extKeyUsage: serverAuth
            extension(17, false, &item(SEQUENCE, &[&alternative])),
            extension(19, true, &item(SEQUENCE, &[])),
            extension(15, true, &[BITS, 2, 7, 0x80]),
            extension(37, false, &item(SEQUENCE, &[&item(OID, &[&[0x2b, 6, 1, 5, 5, 7, 3, 1]])])),
        ];
        let signed = item(
            SEQUENCE,
            &[
                &item(0xa0, &[&integer(&[2])]),
                &integer(&serial),
                &algorithm(&[ECDSA_SHA256]),
                &name,
                &item(SEQUENCE, &[&from, &until]),
                &name,
                &item(SEQUENCE, &[&algorithm(&[EC_PUBLIC_KEY, P256]), &item(BITS, &[&[0], key.public()])]),
                &item(0xa3, &[&item(SEQUENCE, &[&extensions.concat()])]),
            ],
        );
        let signature = item(BITS, &[&[0], &signature(&key.sign(&signed))]);
        let certificate = item(SEQUENCE, &[&signed, &algorithm(&[ECDSA_SHA256]), &signature]);
        Ok(Identity { chain: vec![certificate], key })
    }

    /// The certificates of one text, the server's own first, and the key of another (which may be the same one): PKCS#8 or SEC1, P-256,
    /// not encrypted. The key has to be that of the first certificate; the chain is not looked at.
    pub fn from_pem(certificates: &str, key: &str) -> Result<Identity> {
        let chain = self::certificates(certificates)?;
        let first = chain.first().ok_or_else(|| bad("no certificate in the text"))?;
        let public = certificate_key(first).ok_or_else(|| bad("the first certificate has no P-256 key"))?;
        let keys = blocks(key)?;
        let (label, der) = keys.iter().find(|b| b.0.ends_with("PRIVATE KEY")).ok_or_else(|| bad("no private key in the text"))?;
        let key = match *label {
            "PRIVATE KEY" => pkcs8(der),
            "EC PRIVATE KEY" => sec1(der),
            _ => return Err(bad(format!("{label}: only PRIVATE KEY and EC PRIVATE KEY can be read"))),
        };
        let key = key.ok_or_else(|| bad("the private key is damaged or not of P-256"))?;
        if *key.public() != public {
            return Err(bad("the private key does not belong to the first certificate"));
        }
        Ok(Identity { chain, key })
    }

    /// The chain and the key (PKCS#8, not encrypted) as [`Identity::from_pem`] reads them.
    #[must_use]
    pub fn to_pem(&self) -> (String, String) {
        let public = item(0xa1, &[&item(BITS, &[&[0], self.key.public()])]);
        let key = item(SEQUENCE, &[&integer(&[1]), &item(OCTETS, &[&self.key.bytes()]), &public]);
        let key = item(SEQUENCE, &[&integer(&[0]), &algorithm(&[EC_PUBLIC_KEY, P256]), &item(OCTETS, &[&key])]);
        (self.chain.iter().map(|c| pem("CERTIFICATE", c)).collect(), pem("PRIVATE KEY", &key))
    }

    /// [`fingerprint`] of the server's own certificate.
    #[must_use]
    pub fn fingerprint(&self) -> [u8; 32] {
        fingerprint(&self.chain[0])
    }
}

#[cfg(test)]
mod tests;
