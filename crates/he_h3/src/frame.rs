//! Frames, types of streams and settings (RFC 9114, 6.2 and 7; RFC 9297; WebTransport draft 02).
use he_quic::coding::{len, put, take};

pub const DATA: u64 = 0;
pub const HEADERS: u64 = 1;
pub const CANCEL_PUSH: u64 = 3;
pub const SETTINGS: u64 = 4;
pub const PUSH_PROMISE: u64 = 5;
pub const GOAWAY: u64 = 7;
pub const MAX_PUSH: u64 = 0xd;
pub const PRIORITY: u64 = 0xf0700;
pub const PRIORITY_PUSH: u64 = 0xf0701;
/// not a frame: the rest of the stream belongs to the session named where the length would be
pub const SESSION_BIDI: u64 = 0x41;

pub mod stream {
    pub const CONTROL: u64 = 0;
    pub const PUSH: u64 = 1;
    pub const ENCODER: u64 = 2;
    pub const DECODER: u64 = 3;
    pub const SESSION: u64 = 0x54;
}

pub mod setting {
    pub const FIELDS: u64 = 6;
    pub const CONNECT: u64 = 8;
    pub const DATAGRAM: u64 = 0x33;
    /// of a draft, which browsers send too
    pub const DATAGRAM_04: u64 = 0xff_d277;
    pub const WEBTRANSPORT: u64 = 0x2b60_3742;
}

/// Capsules (RFC 9297, 3).
pub mod capsule {
    pub const DATAGRAM: u64 = 0;
    pub const CLOSE: u64 = 0x2843;
}

/// Frames that only mean something on the other kind of stream, or never (those of HTTP/2 that are gone).
pub fn is_known(kind: u64) -> bool {
    matches!(kind, 0..=9 | MAX_PUSH | PRIORITY | PRIORITY_PUSH)
}

pub enum Next {
    /// kind, length, bytes of the header
    Frame(u64, u64, usize),
    Wait,
    /// nothing follows
    End,
    /// the stream ends within the header
    Cut,
}

/// The header of a frame; capsules have the same.
pub fn next(d: &[u8], ends: bool) -> Next {
    let mut b = d;
    match (take(&mut b), take(&mut b)) {
        (Some(kind), Some(n)) => Next::Frame(kind, n, d.len() - b.len()),
        _ if !ends => Next::Wait,
        _ if d.is_empty() => Next::End,
        _ => Next::Cut,
    }
}

pub fn put_frame(o: &mut Vec<u8>, kind: u64, payload: &[u8]) {
    put(o, kind);
    put(o, payload.len() as u64);
    o.extend_from_slice(payload);
}

pub fn put_ints(o: &mut Vec<u8>, kind: u64, v: &[u64]) {
    put(o, kind);
    put(o, v.iter().map(|v| len(*v) as u64).sum());
    v.iter().for_each(|v| put(o, *v));
}
