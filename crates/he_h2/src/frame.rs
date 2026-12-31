//! Frames as they lie on the wire (RFC 9113, 4 and 6).
use crate::types::Code;

pub const PREFACE: &[u8; 24] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
/// the longest payload, both ways: the smallest the protocol allows, so that urgent things never wait long
pub const FRAME_MAX: usize = 1 << 14;
pub const WINDOW_MAX: i64 = (1 << 31) - 1;
pub const ID_MAX: u32 = (1 << 31) - 1;

pub const DATA: u8 = 0;
pub const HEADERS: u8 = 1;
pub const PRIORITY: u8 = 2;
pub const RST_STREAM: u8 = 3;
pub const SETTINGS: u8 = 4;
pub const PUSH_PROMISE: u8 = 5;
pub const PING: u8 = 6;
pub const GOAWAY: u8 = 7;
pub const WINDOW_UPDATE: u8 = 8;
pub const CONTINUATION: u8 = 9;
pub const PRIORITY_UPDATE: u8 = 16;

pub const END_STREAM: u8 = 1;
pub const ACK: u8 = 1;
pub const END_HEADERS: u8 = 4;
pub const PADDED: u8 = 8;
pub const WITH_PRIORITY: u8 = 32;

pub const HEADER_TABLE_SIZE: u16 = 1;
pub const ENABLE_PUSH: u16 = 2;
pub const MAX_CONCURRENT_STREAMS: u16 = 3;
pub const INITIAL_WINDOW_SIZE: u16 = 4;
pub const MAX_FRAME_SIZE: u16 = 5;
pub const MAX_HEADER_LIST_SIZE: u16 = 6;
pub const ENABLE_CONNECT_PROTOCOL: u16 = 8;
pub const NO_RFC7540_PRIORITIES: u16 = 9;

#[derive(Clone, Copy, Debug)]
pub struct Frame<'a> {
    pub kind: u8,
    pub flags: u8,
    pub id: u32,
    pub payload: &'a [u8],
}

pub fn be32(b: &[u8]) -> u32 {
    b[..4].iter().fold(0, |n, &x| n << 8 | x as u32)
}

impl<'a> Frame<'a> {
    /// The frame at the start of `b`, if it is there whole.
    pub fn read(b: &'a [u8]) -> Result<Option<Frame<'a>>, Code> {
        let Some((h, rest)) = b.split_at_checked(9) else { return Ok(None) };
        let len = (be32(h) >> 8) as usize;
        if len > FRAME_MAX {
            return Err(Code::FrameSize);
        }
        Ok(rest.get(..len).map(|payload| Frame { kind: h[3], flags: h[4], id: be32(&h[5..]) & ID_MAX, payload }))
    }

    pub fn has(&self, flag: u8) -> bool {
        self.flags & flag != 0
    }

    /// The payload without padding.
    pub fn unpadded(&self) -> Result<&'a [u8], Code> {
        if !self.has(PADDED) {
            return Ok(self.payload);
        }
        let (&pad, rest) = self.payload.split_first().ok_or(Code::FrameSize)?;
        rest.len().checked_sub(pad as usize).map(|n| &rest[..n]).ok_or(Code::Protocol)
    }

    pub fn exactly(&self, len: usize) -> Result<&'a [u8], Code> {
        if self.payload.len() == len { Ok(self.payload) } else { Err(Code::FrameSize) }
    }
}

pub fn put_head(out: &mut Vec<u8>, len: usize, kind: u8, flags: u8, id: u32) {
    out.extend_from_slice(&(len as u32).to_be_bytes()[1..]);
    out.extend_from_slice(&[kind, flags]);
    out.extend_from_slice(&id.to_be_bytes());
}

pub fn put_frame(out: &mut Vec<u8>, kind: u8, flags: u8, id: u32, payload: &[u8]) {
    put_head(out, payload.len(), kind, flags, id);
    out.extend_from_slice(payload);
}

pub fn put_rst(out: &mut Vec<u8>, id: u32, code: Code) {
    put_frame(out, RST_STREAM, 0, id, &(code as u32).to_be_bytes());
}

pub fn put_window(out: &mut Vec<u8>, id: u32, more: i64) {
    put_frame(out, WINDOW_UPDATE, 0, id, &(more as u32).to_be_bytes());
}

pub fn put_settings(out: &mut Vec<u8>, all: &[(u16, u32)]) {
    put_head(out, 6 * all.len(), SETTINGS, 0, 0);
    for (k, v) in all {
        out.extend_from_slice(&k.to_be_bytes());
        out.extend_from_slice(&v.to_be_bytes());
    }
}

/// A field block, cut into HEADERS and CONTINUATION frames.
pub fn put_headers(out: &mut Vec<u8>, id: u32, block: &[u8], ends: bool) {
    let mut parts = block.chunks(FRAME_MAX).peekable();
    let (mut kind, mut flags) = (HEADERS, if ends { END_STREAM } else { 0 });
    while let Some(p) = parts.next() {
        put_frame(out, kind, flags | if parts.peek().is_none() { END_HEADERS } else { 0 }, id, p);
        (kind, flags) = (CONTINUATION, 0);
    }
}
