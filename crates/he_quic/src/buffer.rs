//! The bytes of one direction of a stream: put into order when they come, kept until they are acknowledged when they go.
use crate::ranges::Ranges;

/// holes in what was received: one packet in two lost over some MB
const HOLES: usize = 4096;

/// Bytes behind a part that is not needed any more.
#[derive(Default)]
struct Tail {
    buf: Vec<u8>,
    head: usize,
}

impl Tail {
    fn drop_front(&mut self, n: usize) {
        self.head += n;
        if self.head == self.buf.len() {
            self.buf.clear();
            self.head = 0;
        } else if self.head >= 4096 && self.head > self.buf.len() / 2 {
            self.buf.drain(..self.head);
            self.head = 0;
        }
    }

    fn bytes(&self) -> &[u8] {
        &self.buf[self.head..]
    }
}

#[derive(Default)]
pub struct Incoming {
    data: Tail,
    /// everything before is consumed
    pub at: u64,
    have: Ranges,
}

impl Incoming {
    /// All before `at` is consumed.
    pub fn since(at: u64) -> Incoming {
        Incoming { at, ..Incoming::default() }
    }

    /// How far the caller lets the bytes reach beyond [`Incoming::at`] is the memory this takes. false: too many holes.
    #[must_use]
    pub fn write(&mut self, at: u64, data: &[u8]) -> bool {
        let skip = self.at.saturating_sub(at).min(data.len() as u64) as usize;
        let (at, data) = (at + skip as u64, &data[skip..]);
        if data.is_empty() {
            return true;
        }
        let (from, buf) = (self.data.head + (at - self.at) as usize, &mut self.data.buf);
        if from == buf.len() {
            buf.extend_from_slice(data);
        } else {
            if from + data.len() > buf.len() {
                buf.resize(from + data.len(), 0);
            }
            buf[from..from + data.len()].copy_from_slice(data);
        }
        self.have.insert(at..at + data.len() as u64);
        self.have.len() <= HOLES
    }

    /// The end of what is there without a hole.
    pub fn reach(&self) -> u64 {
        self.have.first().filter(|r| r.start == self.at).map_or(self.at, |r| r.end)
    }

    pub fn ready(&self) -> &[u8] {
        &self.data.bytes()[..(self.reach() - self.at) as usize]
    }

    pub fn consume(&mut self, n: usize) {
        assert!(n as u64 <= self.reach() - self.at, "consumed more than there was");
        self.data.drop_front(n);
        self.have.remove(self.at..self.at + n as u64);
        self.at += n as u64;
    }

    /// Something is there beyond a hole.
    pub fn is_empty(&self) -> bool {
        self.have.is_empty()
    }
}

#[derive(Default)]
pub struct Outgoing {
    data: Tail,
    /// everything before is acknowledged
    at: u64,
    acked: Ranges,
    /// to be sent again
    lost: Ranges,
    /// everything from here on was never sent
    pub sent: u64,
}

impl Outgoing {
    pub fn push(&mut self, d: &[u8]) {
        self.data.buf.extend_from_slice(d);
    }

    pub fn end(&self) -> u64 {
        self.at + self.held() as u64
    }

    /// Bytes not acknowledged, sent or not.
    pub fn held(&self) -> usize {
        self.data.bytes().len()
    }

    /// The next piece to send, what was lost first; new bytes only up to `limit`.
    pub fn next(&self, limit: u64) -> Option<(u64, usize)> {
        if let Some(r) = self.lost.first() {
            return Some((r.start, (r.end - r.start) as usize));
        }
        let end = self.end().min(limit);
        (self.sent < end).then(|| (self.sent, (end - self.sent) as usize))
    }

    pub fn slice(&self, at: u64, len: usize) -> &[u8] {
        let from = (at - self.at) as usize;
        &self.data.bytes()[from..from + len]
    }

    pub fn took(&mut self, at: u64, len: usize) {
        let end = at + len as u64;
        self.lost.remove(at..end);
        self.sent = self.sent.max(end);
    }

    pub fn lose(&mut self, at: u64, len: usize) {
        let r = at.max(self.at)..(at + len as u64).max(self.at);
        self.lost.insert(r.clone());
        for x in self.acked.within(r) {
            self.lost.remove(x);
        }
    }

    pub fn ack(&mut self, at: u64, len: usize) {
        let r = at.max(self.at)..(at + len as u64).max(self.at);
        self.lost.remove(r.clone());
        self.acked.insert(r);
        if let Some(r) = self.acked.first().filter(|r| r.start == self.at).cloned() {
            self.acked.pop_first();
            self.data.drop_front((r.end - self.at) as usize);
            self.at = r.end;
        }
    }

    /// Everything that was sent has to go again.
    pub fn again(&mut self) {
        self.lose(self.at, (self.sent - self.at) as usize);
    }

    pub fn clear(&mut self) {
        *self = Outgoing { at: self.sent, sent: self.sent, ..Outgoing::default() };
    }
}
