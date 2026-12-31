//! ClientHello, ServerHello and extensions: reading and writing.
use crate::types::Alert;
use crate::wire::{all, frame, numbers, put, Wire};

type Result<T> = std::result::Result<T, Alert>;

/// Handshake messages.
pub mod kind {
    pub const CLIENT_HELLO: u8 = 1;
    pub const SERVER_HELLO: u8 = 2;
    pub const NEW_SESSION_TICKET: u8 = 4;
    pub const ENCRYPTED_EXTENSIONS: u8 = 8;
    pub const CERTIFICATE: u8 = 11;
    pub const CERTIFICATE_REQUEST: u8 = 13;
    pub const CERTIFICATE_VERIFY: u8 = 15;
    pub const FINISHED: u8 = 20;
    pub const KEY_UPDATE: u8 = 24;
    pub const MESSAGE_HASH: u8 = 254;
}

/// Extensions.
pub mod ext {
    pub const SERVER_NAME: u16 = 0;
    pub const SUPPORTED_GROUPS: u16 = 10;
    pub const SIGNATURE_ALGORITHMS: u16 = 13;
    pub const ALPN: u16 = 16;
    pub const PRE_SHARED_KEY: u16 = 41;
    pub const EARLY_DATA: u16 = 42;
    pub const SUPPORTED_VERSIONS: u16 = 43;
    pub const COOKIE: u16 = 44;
    pub const PSK_MODES: u16 = 45;
    pub const KEY_SHARE: u16 = 51;
    pub const QUIC: u16 = 0x39;
}

pub const LEGACY: u16 = 0x0303;
pub const TLS13: u16 = 0x0304;
pub const X25519: u16 = 0x001d;
pub const ECDSA_P256_SHA256: u16 = 0x0403;

/// The random of a ServerHello that is a HelloRetryRequest.
pub const RETRY: [u8; 32] = [
    0xcf, 0x21, 0xad, 0x74, 0xe5, 0x9a, 0x61, 0x11, 0xbe, 0x1d, 0x8c, 0x02, 0x1e, 0x65, 0xb8, 0x91, 0xc2, 0xa2, 0x11, 0x16, 0x7a, 0xbb, 0x8c, 0x5e,
    0x07, 0x9e, 0x09, 0xe2, 0xc8, 0xa8, 0x33, 0x9c,
];

/// A handshake message with its header.
pub fn message(kind: u8, f: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut o = vec![kind];
    frame::<3>(&mut o, f);
    o
}

pub fn put_extension(o: &mut Vec<u8>, id: u16, f: impl FnOnce(&mut Vec<u8>)) {
    put(o, id);
    frame::<2>(o, f);
}

/// The block at the end of a message; no type may come twice.
pub struct Extensions<'a>(pub Vec<(u16, &'a [u8])>);

impl<'a> Extensions<'a> {
    pub fn last(w: &mut Wire<'a>) -> Result<Extensions<'a>> {
        let list = all(w.framed::<2>()?, |w| Ok((w.u16()?, w.framed::<2>()?)))?;
        w.end()?;
        let mut ids: Vec<u16> = list.iter().map(|e| e.0).collect();
        ids.sort_unstable();
        if ids.windows(2).any(|w| w[0] == w[1]) {
            return Err(Alert::ILLEGAL_PARAMETER);
        }
        Ok(Extensions(list))
    }

    pub fn get(&self, id: u16) -> Option<&'a [u8]> {
        self.0.iter().find(|e| e.0 == id).map(|e| e.1)
    }

    /// The whole extension read by `f`.
    pub fn read<T>(&self, id: u16, f: impl FnOnce(&mut Wire<'a>) -> Result<T>) -> Result<Option<T>> {
        let Some(data) = self.get(id) else { return Ok(None) };
        let mut w = Wire(data);
        let o = f(&mut w)?;
        w.end()?;
        Ok(Some(o))
    }
}

/// A ClientHello that offers TLS 1.3; what is unknown in it is left out.
#[derive(Debug)]
pub struct ClientHello<'a> {
    pub random: [u8; 32],
    pub session: &'a [u8],
    pub suites: Vec<u16>,
    pub groups: Vec<u16>,
    pub schemes: Vec<u16>,
    pub x25519: Option<[u8; 32]>,
    pub server_name: Option<String>,
    pub alpn: Option<Vec<&'a [u8]>>,
    pub quic: Option<&'a [u8]>,
    pub early: bool,
}

/// The names of the ALPN extension.
pub fn names<'a>(w: &mut Wire<'a>) -> Result<Vec<&'a [u8]>> {
    let list = all(w.framed::<2>()?, Wire::framed::<1>)?;
    if list.is_empty() || list.iter().any(|n| n.is_empty()) {
        return Err(Alert::DECODE_ERROR);
    }
    Ok(list)
}

fn host(w: &mut Wire<'_>) -> Result<Option<String>> {
    let list = all(w.framed::<2>()?, |w| Ok((w.number::<1>()?, w.framed::<2>()?)))?;
    if list.is_empty() {
        return Err(Alert::DECODE_ERROR);
    }
    let mut hosts = list.iter().filter(|n| n.0 == 0);
    let Some((_, name)) = hosts.next() else { return Ok(None) };
    if hosts.next().is_some() || name.is_empty() || name.len() > 255 || !name.iter().all(u8::is_ascii_graphic) {
        return Err(Alert::ILLEGAL_PARAMETER);
    }
    Ok(Some(name.iter().map(|b| b.to_ascii_lowercase() as char).collect()))
}

impl<'a> ClientHello<'a> {
    pub fn read(body: &'a [u8]) -> Result<ClientHello<'a>> {
        let mut w = Wire(body);
        let version = w.u16()?;
        let random = w.array()?;
        let session = w.framed::<1>()?;
        let suites = numbers(w.framed::<2>()?)?;
        let compression = w.framed::<1>()?;
        if session.len() > 32 || compression.is_empty() {
            return Err(Alert::DECODE_ERROR);
        }
        // hellos of old have no extensions
        let x = if w.0.is_empty() { Extensions(Vec::new()) } else { Extensions::last(&mut w)? };
        let versions = x.read(ext::SUPPORTED_VERSIONS, |w| numbers(w.framed::<1>()?))?.unwrap_or_default();
        if version <= 0x0300 || !versions.contains(&TLS13) {
            return Err(Alert::PROTOCOL_VERSION);
        }
        if compression != [0] {
            return Err(Alert::ILLEGAL_PARAMETER);
        }
        if let Some(at) = x.0.iter().position(|e| e.0 == ext::PRE_SHARED_KEY) {
            if at + 1 != x.0.len() {
                return Err(Alert::ILLEGAL_PARAMETER);
            }
            x.get(ext::PSK_MODES).ok_or(Alert::MISSING_EXTENSION)?;
        }
        let list = |w: &mut Wire<'a>| numbers(w.framed::<2>()?);
        let schemes = x.read(ext::SIGNATURE_ALGORITHMS, list)?.ok_or(Alert::MISSING_EXTENSION)?;
        let groups = x.read(ext::SUPPORTED_GROUPS, list)?.ok_or(Alert::MISSING_EXTENSION)?;
        let shares = x.read(ext::KEY_SHARE, |w| all(w.framed::<2>()?, |w| Ok((w.u16()?, w.framed::<2>()?))))?;
        let shares = shares.ok_or(Alert::MISSING_EXTENSION)?;
        if shares.iter().any(|s| s.1.is_empty()) {
            return Err(Alert::DECODE_ERROR);
        }
        let mut ours = shares.iter().filter(|s| s.0 == X25519).map(|s| s.1);
        let x25519 = match (ours.next(), ours.next()) {
            (None, _) => None,
            (Some(s), None) => Some(s.try_into().map_err(|_| Alert::ILLEGAL_PARAMETER)?),
            _ => return Err(Alert::ILLEGAL_PARAMETER),
        };
        Ok(ClientHello {
            random,
            session,
            suites,
            groups,
            schemes,
            x25519,
            server_name: x.read(ext::SERVER_NAME, host)?.flatten(),
            alpn: x.read(ext::ALPN, names)?,
            quic: x.get(ext::QUIC),
            early: x.get(ext::EARLY_DATA).is_some(),
        })
    }
}

/// A ServerHello or HelloRetryRequest; `share`: of X25519, in a request only its number.
pub fn server_hello(random: &[u8; 32], session: &[u8], suite: u16, share: Option<&[u8; 32]>) -> Vec<u8> {
    message(kind::SERVER_HELLO, |o| {
        put(o, LEGACY);
        o.extend(random);
        frame::<1>(o, |o| o.extend(session));
        put(o, suite);
        o.push(0);
        frame::<2>(o, |o| {
            put_extension(o, ext::KEY_SHARE, |o| {
                put(o, X25519);
                if let Some(s) = share {
                    frame::<2>(o, |o| o.extend(s));
                }
            });
            put_extension(o, ext::SUPPORTED_VERSIONS, |o| put(o, TLS13));
        });
    })
}

/// What the CertificateVerify of a server signs.
pub fn to_sign(hash: &[u8; 32]) -> Vec<u8> {
    [&[b' '; 64][..], b"TLS 1.3, server CertificateVerify\0", hash].concat()
}
