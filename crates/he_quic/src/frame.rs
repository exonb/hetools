//! Frames (RFC 9000, 19; RFC 9221).
use crate::coding::{bytes, put, take, MAX};
use crate::types::{code, Cid, Fault};
use std::ops::RangeInclusive;

pub const ACK: u64 = 2;
pub const RESET: u64 = 4;
pub const STOP: u64 = 5;
pub const CRYPTO: u64 = 6;
pub const TOKEN: u64 = 7;
pub const STREAM: u64 = 8;
pub const MAX_DATA: u64 = 0x10;
pub const MAX_STREAM_DATA: u64 = 0x11;
pub const MAX_STREAMS: u64 = 0x12;
pub const DATA_BLOCKED: u64 = 0x14;
pub const STREAM_BLOCKED: u64 = 0x15;
pub const STREAMS_BLOCKED: u64 = 0x16;
pub const NEW_ID: u64 = 0x18;
pub const RETIRE: u64 = 0x19;
pub const CHALLENGE: u64 = 0x1a;
pub const RESPONSE: u64 = 0x1b;
pub const CLOSE: u64 = 0x1c;
pub const DONE: u64 = 0x1e;
pub const DATAGRAM: u64 = 0x30;

#[derive(Debug, PartialEq, Eq)]
pub enum Frame<'a> {
    Padding,
    Ping,
    /// the delay is in units of the sender; the ranges begin with the highest
    Ack { delay: u64, ranges: Vec<RangeInclusive<u64>> },
    Reset { id: u64, code: u64, size: u64 },
    Stop { id: u64, code: u64 },
    Crypto { at: u64, data: &'a [u8] },
    Token(&'a [u8]),
    Stream { id: u64, at: u64, data: &'a [u8], fin: bool },
    MaxData(u64),
    MaxStreamData { id: u64, max: u64 },
    MaxStreams { bidi: bool, max: u64 },
    DataBlocked,
    StreamBlocked { id: u64 },
    StreamsBlocked,
    NewId { seq: u64, retire: u64, id: Cid, token: [u8; 16] },
    Retire(u64),
    Challenge([u8; 8]),
    Response([u8; 8]),
    Close { app: bool, code: u64, reason: &'a [u8] },
    Done,
    Datagram(&'a [u8]),
}

/// The frame at the start of `b`, which moves behind it.
pub fn read<'a>(b: &mut &'a [u8]) -> Result<Frame<'a>, Fault> {
    frame(b).ok_or((code::FRAME_ENCODING, "a frame that can not be read"))
}

fn frame<'a>(b: &mut &'a [u8]) -> Option<Frame<'a>> {
    // every kind there is fits into the one byte it has to be written in
    let kind = bytes(b, 1)?[0] as u64;
    Some(match kind {
        0 => {
            *b = &b[b.iter().take_while(|x| **x == 0).count()..];
            Frame::Padding
        }
        1 => Frame::Ping,
        2 | 3 => {
            let (mut high, delay, more) = (take(b)?, take(b)?, take(b)?);
            let mut low = high.checked_sub(take(b)?)?;
            let mut ranges: Vec<_> = std::iter::once(low..=high).collect();
            // (every range takes two bytes at least)
            if more > b.len() as u64 / 2 {
                return None;
            }
            for _ in 0..more {
                high = low.checked_sub(take(b)?)?.checked_sub(2)?;
                low = high.checked_sub(take(b)?)?;
                ranges.push(low..=high);
            }
            if kind == 3 {
                for _ in 0..3 {
                    take(b)?;
                }
            }
            Frame::Ack { delay, ranges }
        }
        RESET => Frame::Reset { id: take(b)?, code: take(b)?, size: take(b)? },
        STOP => Frame::Stop { id: take(b)?, code: take(b)? },
        CRYPTO => {
            let (at, n) = (take(b)?, take(b)?);
            Frame::Crypto { at, data: bytes(b, n)? }.within(at, n)?
        }
        TOKEN => {
            let n = take(b).filter(|n| *n > 0)?;
            Frame::Token(bytes(b, n)?)
        }
        STREAM..=0xf => {
            let id = take(b)?;
            let at = if kind & 4 != 0 { take(b)? } else { 0 };
            let n = if kind & 2 != 0 { take(b)? } else { b.len() as u64 };
            Frame::Stream { id, at, data: bytes(b, n)?, fin: kind & 1 != 0 }.within(at, n)?
        }
        MAX_DATA => Frame::MaxData(take(b)?),
        MAX_STREAM_DATA => Frame::MaxStreamData { id: take(b)?, max: take(b)? },
        MAX_STREAMS | 0x13 => Frame::MaxStreams { bidi: kind == MAX_STREAMS, max: take(b).filter(|n| *n <= 1 << 60)? },
        DATA_BLOCKED => take(b).map(|_| Frame::DataBlocked)?,
        STREAM_BLOCKED => {
            let id = take(b)?;
            take(b)?;
            Frame::StreamBlocked { id }
        }
        STREAMS_BLOCKED | 0x17 => take(b).filter(|n| *n <= 1 << 60).map(|_| Frame::StreamsBlocked)?,
        NEW_ID => {
            let (seq, retire, n) = (take(b)?, take(b)?, bytes(b, 1)?[0]);
            let id = Cid::new(bytes(b, n as u64)?).filter(|_| n > 0 && retire <= seq)?;
            Frame::NewId { seq, retire, id, token: array(b)? }
        }
        RETIRE => Frame::Retire(take(b)?),
        CHALLENGE => Frame::Challenge(array(b)?),
        RESPONSE => Frame::Response(array(b)?),
        CLOSE | 0x1d => {
            let code = take(b)?;
            if kind == CLOSE {
                take(b)?;
            }
            let n = take(b)?;
            Frame::Close { app: kind != CLOSE, code, reason: bytes(b, n)? }
        }
        DONE => Frame::Done,
        DATAGRAM | 0x31 => {
            let n = if kind & 1 != 0 { take(b)? } else { b.len() as u64 };
            Frame::Datagram(bytes(b, n)?)
        }
        _ => return None,
    })
}

fn array<const N: usize>(b: &mut &[u8]) -> Option<[u8; N]> {
    bytes(b, N as u64)?.try_into().ok()
}

impl Frame<'_> {
    fn within(self, at: u64, n: u64) -> Option<Self> {
        (at + n <= MAX).then_some(self)
    }

    /// Whether it may be in packets of the first two levels (RFC 9000, 12.4).
    pub fn is_early(&self) -> bool {
        matches!(self, Frame::Padding | Frame::Ping | Frame::Ack { .. } | Frame::Crypto { .. } | Frame::Close { app: false, .. })
    }

    pub fn is_eliciting(&self) -> bool {
        !matches!(self, Frame::Padding | Frame::Ack { .. } | Frame::Close { .. })
    }

    /// It says nothing about where the other side is.
    pub fn is_probing(&self) -> bool {
        matches!(self, Frame::Padding | Frame::Challenge(_) | Frame::Response(_) | Frame::NewId { .. })
    }
}

/// A frame of integers only.
pub fn put_all(out: &mut Vec<u8>, all: &[u64]) {
    all.iter().for_each(|v| put(out, *v));
}

/// Acknowledges the highest of `ranges`, as many as `room` bytes hold.
pub fn put_ack<'a>(out: &mut Vec<u8>, delay: u64, mut ranges: impl Iterator<Item = &'a std::ops::Range<u64>>, room: usize) {
    let Some(top) = ranges.next() else { return };
    let (mut rest, mut n, mut low) = (Vec::new(), 0, top.start);
    for r in ranges.take(63) {
        if 32 + rest.len() + 16 > room {
            break;
        }
        put_all(&mut rest, &[low - r.end - 1, r.end - r.start - 1]);
        (n, low) = (n + 1, r.start);
    }
    put_all(out, &[ACK, top.end - 1, delay, n, top.end - top.start - 1]);
    out.extend(rest);
}

/// Bytes before the data of a stream frame of up to 16383 bytes.
pub fn stream_head(id: u64, at: u64) -> usize {
    3 + crate::coding::len(id) + if at > 0 { crate::coding::len(at) } else { 0 }
}

pub fn put_stream(out: &mut Vec<u8>, id: u64, at: u64, data: &[u8], fin: bool) {
    put_all(out, &[STREAM | ((at > 0) as u64) << 2 | 2 | fin as u64, id]);
    if at > 0 {
        put(out, at);
    }
    put_sized(out, data);
}

pub fn put_crypto(out: &mut Vec<u8>, at: u64, data: &[u8]) {
    put_all(out, &[CRYPTO, at]);
    put_sized(out, data);
}

pub fn put_sized(out: &mut Vec<u8>, data: &[u8]) {
    put(out, data.len() as u64);
    out.extend_from_slice(data);
}

pub fn put_close(out: &mut Vec<u8>, app: bool, code: u64, reason: &str) {
    put_all(out, &[CLOSE + app as u64, code]);
    if !app {
        put(out, 0);
    }
    put_sized(out, reason.as_bytes());
}
