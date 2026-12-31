//! Transport parameters (RFC 9000, 18; RFC 9221, 3).
use crate::coding::{bytes, len, put, take};
use crate::ranges::Ranges;
use crate::types::Cid;

/// `Default` is what holds for the parameters that are not there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Params {
    pub original: Option<Cid>,
    /// milliseconds; 0: none
    pub idle: u64,
    pub reset_token: Option<[u8; 16]>,
    pub udp: u64,
    pub data: u64,
    /// for streams of both ways that the sender of these parameters opens, that the other side opens; for streams of one way
    pub stream: [u64; 3],
    /// both ways, one way
    pub streams: [u64; 2],
    pub ack_exponent: u32,
    /// milliseconds
    pub ack_delay: u64,
    pub fixed: bool,
    pub ids: u64,
    pub scid: Option<Cid>,
    pub retry: Option<Cid>,
    pub datagram: u64,
}

impl Default for Params {
    fn default() -> Params {
        Params {
            original: None,
            idle: 0,
            reset_token: None,
            udp: 65527,
            data: 0,
            stream: [0; 3],
            streams: [0; 2],
            ack_exponent: 3,
            ack_delay: 25,
            fixed: false,
            ids: 2,
            scid: None,
            retry: None,
            datagram: 0,
        }
    }
}

impl Params {
    pub fn write(&self) -> Vec<u8> {
        let mut o = Vec::new();
        let old = Params::default();
        for (id, v) in [(0, &self.original), (0x0f, &self.scid), (0x10, &self.retry)] {
            if let Some(v) = v {
                put(&mut o, id);
                put(&mut o, v.len() as u64);
                o.extend_from_slice(v);
            }
        }
        if let Some(t) = &self.reset_token {
            o.extend([2, 16]);
            o.extend(t);
        }
        let numbers = [
            (1, self.idle, old.idle),
            (3, self.udp, old.udp),
            (4, self.data, 0),
            (5, self.stream[0], 0),
            (6, self.stream[1], 0),
            (7, self.stream[2], 0),
            (8, self.streams[0], 0),
            (9, self.streams[1], 0),
            (0x0a, self.ack_exponent as u64, old.ack_exponent as u64),
            (0x0b, self.ack_delay, old.ack_delay),
            (0x0e, self.ids, old.ids),
            (0x20, self.datagram, 0),
        ];
        for (id, v, _) in numbers.into_iter().filter(|n| n.1 != n.2) {
            put(&mut o, id);
            put(&mut o, len(v) as u64);
            put(&mut o, v);
        }
        if self.fixed {
            o.extend([0x0c, 0]);
        }
        o
    }

    /// `server`: they come from a server, which may say more. None: they are not as they should be.
    pub fn read(mut b: &[u8], server: bool) -> Option<Params> {
        let (mut p, mut seen) = (Params::default(), Ranges::default());
        while !b.is_empty() {
            let (id, n) = (take(&mut b)?, take(&mut b)?);
            let mut v = bytes(&mut b, n)?;
            if seen.contains(id) || seen.len() > 64 || !server && matches!(id, 0 | 2 | 0x0d | 0x10) {
                return None;
            }
            seen.insert(id..id + 1);
            let mut number = |good: fn(u64) -> bool| take(&mut v).filter(|x| v.is_empty() && good(*x));
            match id {
                0 => p.original = Some(Cid::new(v)?),
                1 => p.idle = number(|_| true)?,
                2 => p.reset_token = Some(v.try_into().ok()?),
                3 => p.udp = number(|x| x >= 1200)?,
                4 => p.data = number(|_| true)?,
                5..=7 => p.stream[id as usize - 5] = number(|_| true)?,
                8 | 9 => p.streams[id as usize - 8] = number(|x| x <= 1 << 60)?,
                0x0a => p.ack_exponent = number(|x| x <= 20)? as u32,
                0x0b => p.ack_delay = number(|x| x < 1 << 14)?,
                0x0c => p.fixed = v.is_empty().then_some(true)?,
                // (an address that a server would like better is not used, but has to be well formed)
                0x0d => (v.len() >= 42 && (1..=20).contains(&v[24]) && v.len() == 41 + v[24] as usize).then_some(())?,
                0x0e => p.ids = number(|x| x >= 2)?,
                0x0f => p.scid = Some(Cid::new(v)?),
                0x10 => p.retry = Some(Cid::new(v)?),
                0x20 => p.datagram = number(|_| true)?,
                _ => {}
            }
        }
        Some(p)
    }
}
