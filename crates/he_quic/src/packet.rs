//! Headers of packets (RFC 9000, 17), and their protection (RFC 9001, 5.4).
use crate::coding::{bytes, put, take};
use crate::keys::{retry_tag, Keys, TAG};
use crate::types::Cid;

pub const V1: u32 = 1;
/// the smallest datagram that may begin a connection, and that every way has to carry
pub const LEAST: usize = 1200;
pub const LONG: u8 = 0x80;
const FIXED: u8 = 0x40;
pub const PHASE: u8 = 0x04;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Initial = 0,
    Early = 1,
    Handshake = 2,
    Retry = 3,
}

/// What every version of QUIC has in a long header.
pub struct Ids<'a> {
    pub version: u32,
    pub dcid: &'a [u8],
    pub scid: &'a [u8],
    pub rest: &'a [u8],
}

pub fn ids(d: &[u8]) -> Option<Ids<'_>> {
    let mut b = d.get(1..)?;
    let version = u32::from_be_bytes(bytes(&mut b, 4)?.try_into().ok()?);
    let mut id = || {
        let n = bytes(&mut b, 1)?[0];
        bytes(&mut b, n as u64)
    };
    Some(Ids { version, dcid: id()?, scid: id()?, rest: b })
}

/// A packet of version 1 with a long header.
pub struct Long<'a> {
    pub kind: Kind,
    pub dcid: Cid,
    pub scid: Cid,
    /// for a Retry: all up to the tag
    pub token: &'a [u8],
    /// where the packet number is
    pub pn: usize,
    pub end: usize,
}

pub fn long(d: &[u8]) -> Option<Long<'_>> {
    let i = ids(d).filter(|i| i.version == V1 && d[0] & FIXED != 0)?;
    let (dcid, scid, mut b) = (Cid::new(i.dcid)?, Cid::new(i.scid)?, i.rest);
    let kind = [Kind::Initial, Kind::Early, Kind::Handshake, Kind::Retry][(d[0] >> 4 & 3) as usize];
    if kind == Kind::Retry {
        let token = b.split_last_chunk::<TAG>()?.0;
        return Some(Long { kind, dcid, scid, token, pn: d.len(), end: d.len() });
    }
    let mut token = &[][..];
    if kind == Kind::Initial {
        let n = take(&mut b)?;
        token = bytes(&mut b, n)?;
    }
    let len = take(&mut b)?;
    let pn = d.len() - b.len();
    bytes(&mut b, len)?;
    Some(Long { kind, dcid, scid, token, pn, end: pn + len as usize })
}

/// The number whose lowest `8 * len` bits are `low`, closest to the one expected (RFC 9000, A.3).
pub fn whole_number(expected: u64, low: u64, len: usize) -> u64 {
    let window = 1u64 << (8 * len);
    let near = expected & !(window - 1) | low;
    if near + window / 2 <= expected && near + window < 1 << 62 {
        near + window
    } else if near > expected + window / 2 && near >= window {
        near - window
    } else {
        near
    }
}

/// Bytes that the number needs so that whoever has seen `acked` last can tell it (RFC 9000, A.2); 2 at least.
pub fn number_len(pn: u64, acked: Option<u64>) -> usize {
    match pn - acked.map_or(0, |a| a.min(pn)) + 1 {
        0..0x8000 => 2,
        0x8000..0x80_0000 => 3,
        _ => 4,
    }
}

/// A header without its protection.
pub struct Opened {
    pub first: u8,
    pub pn: u64,
    /// where the payload begins
    pub body: usize,
}

/// Takes the mask off the header of a packet whose number is at `pn`. None: too short.
pub fn unmask(d: &mut [u8], pn: usize, keys: &Keys, expected: u64) -> Option<Opened> {
    let sample = d.get(pn + 4..pn + 20)?.first_chunk()?;
    let mask = keys.mask(sample);
    let first = d[0] ^ mask[0] & if d[0] & LONG != 0 { 0x0f } else { 0x1f };
    d[0] = first;
    let len = (first & 3) as usize + 1;
    d[pn..pn + len].iter_mut().zip(&mask[1..]).for_each(|(b, m)| *b ^= m);
    let low = d[pn..pn + len].iter().fold(0, |a, b| a << 8 | *b as u64);
    Some(Opened { first, pn: whole_number(expected, low, len), body: pn + len })
}

/// A packet that is being written: its header is there, room for the tag is not.
pub struct Draft {
    pub start: usize,
    /// where its number is
    at: usize,
    pub pn: u64,
    len: usize,
}

/// The header of a long packet, with room for its length.
pub fn put_long(out: &mut Vec<u8>, kind: Kind, dcid: &[u8], scid: &[u8], token: &[u8], pn: u64, len: usize) -> Draft {
    let start = out.len();
    out.push(LONG | FIXED | (kind as u8) << 4 | (len - 1) as u8);
    out.extend(V1.to_be_bytes());
    for id in [dcid, scid] {
        out.push(id.len() as u8);
        out.extend_from_slice(id);
    }
    if kind == Kind::Initial {
        put(out, token.len() as u64);
        out.extend_from_slice(token);
    }
    out.extend([0x40, 0]);
    put_number(out, start, pn, len)
}

pub fn put_short(out: &mut Vec<u8>, dcid: &[u8], phase: bool, pn: u64, len: usize) -> Draft {
    let start = out.len();
    out.push(FIXED | if phase { PHASE } else { 0 } | (len - 1) as u8);
    out.extend_from_slice(dcid);
    put_number(out, start, pn, len)
}

fn put_number(out: &mut Vec<u8>, start: usize, pn: u64, len: usize) -> Draft {
    let at = out.len();
    out.extend_from_slice(&pn.to_be_bytes()[8 - len..]);
    Draft { start, at, pn, len }
}

impl Draft {
    /// Seals the packet that ends at `end` with room for the tag; the payload has at least 4 bytes less those of the number.
    pub fn seal(&self, out: &mut [u8], end: usize, keys: &Keys) {
        let d = &mut out[self.start..end];
        let (at, body) = (self.at - self.start, self.at - self.start + self.len);
        if d[0] & LONG != 0 {
            let n = (d.len() - at) as u16;
            d[at - 2..at].copy_from_slice(&(n | 0x4000).to_be_bytes());
        }
        let (head, rest) = d.split_at_mut(body);
        let (data, tag) = rest.split_last_chunk_mut::<TAG>().expect("room for the tag");
        *tag = keys.seal(self.pn, head, data);
        let mask = keys.mask(d[at + 4..].first_chunk().expect("a payload long enough for the sample"));
        d[0] ^= mask[0] & if d[0] & LONG != 0 { 0x0f } else { 0x1f };
        d[at..body].iter_mut().zip(&mask[1..]).for_each(|(b, m)| *b ^= m);
    }

    /// Fills up a payload that is too short for the sample.
    pub fn fill(&self, out: &mut Vec<u8>) {
        out.resize(out.len().max(self.at + 4), 0);
    }
}

/// The answer to a packet of an unknown version.
pub fn negotiation(i: &Ids, noise: u8) -> Vec<u8> {
    let mut o = vec![LONG | FIXED | noise];
    o.extend([0; 4]);
    for id in [i.scid, i.dcid] {
        o.push(id.len() as u8);
        o.extend_from_slice(id);
    }
    o.extend(V1.to_be_bytes());
    // a version that nobody knows, so that clients do not rely on the list (RFC 9000, 15)
    o.extend([0x1a, 0x2a, 0x3a, 0x4a]);
    o
}

pub fn retry(dcid: &[u8], scid: &[u8], token: &[u8], original: &[u8]) -> Vec<u8> {
    let mut o = vec![LONG | FIXED | (Kind::Retry as u8) << 4 | 0x0f];
    o.extend(V1.to_be_bytes());
    for id in [dcid, scid] {
        o.push(id.len() as u8);
        o.extend_from_slice(id);
    }
    o.extend_from_slice(token);
    let tag = retry_tag(original, &o);
    o.extend(tag);
    o
}
