//! What a sender knows about the way: round trips, what is out there and what got lost, how much may go (RFC 9002).
use crate::types::Kept;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// the grain of timers
pub const GRAIN: Duration = Duration::from_millis(1);
const FIRST_RTT: Duration = Duration::from_millis(333);
/// packets that are worth a burst
const MANY: f64 = 32.0;
/// packets that may overtake one before it counts as lost
const OVERTAKEN: u64 = 3;
/// so many probe timeouts long nothing arrived: the way is jammed
const JAMMED: u32 = 3;

pub struct Rtt {
    pub latest: Duration,
    pub smooth: Duration,
    pub var: Duration,
    pub min: Duration,
    /// when the first sample came
    pub since: Option<Instant>,
}

impl Rtt {
    pub fn new() -> Rtt {
        Rtt { latest: FIRST_RTT, smooth: FIRST_RTT, var: FIRST_RTT / 2, min: Duration::MAX, since: None }
    }

    /// `delay`: how long the other side says it has waited.
    pub fn sample(&mut self, now: Instant, latest: Duration, delay: Duration) {
        self.latest = latest;
        self.min = self.min.min(latest);
        if self.since.is_none() {
            (self.smooth, self.var, self.since) = (latest, latest / 2, Some(now));
            return;
        }
        let rtt = if latest >= self.min + delay { latest - delay } else { latest };
        self.var = (self.var * 3 + self.smooth.abs_diff(rtt)) / 4;
        self.smooth = (self.smooth * 7 + rtt) / 8;
    }

    /// Without the delay of acknowledgements.
    pub fn timeout(&self) -> Duration {
        self.smooth + (self.var * 4).max(GRAIN)
    }

    /// After this time a packet that was overtaken is lost.
    fn patience(&self) -> Duration {
        (self.smooth.max(self.latest) * 9 / 8).max(GRAIN)
    }
}

/// The window of NewReno, with a pace.
pub struct Window {
    pub size: u64,
    slow_until: u64,
    /// bytes on the way
    pub flight: u64,
    /// losses of what was sent before count no more
    recovery: Option<Instant>,
    /// acknowledged since the window has grown last
    acked: u64,
    mtu: u64,
    /// bytes that may go at once
    tokens: f64,
    filled: Option<Instant>,
    /// nothing goes until there is room for a good part again: so datagrams go, and are acknowledged, many at a time
    rests: bool,
}

impl Window {
    pub fn new(mtu: usize) -> Window {
        let mtu = mtu as u64;
        let size = (10 * mtu).min(14720.max(2 * mtu));
        Window { size, slow_until: u64::MAX, flight: 0, recovery: None, acked: 0, mtu, tokens: size as f64, filled: None, rests: false }
    }

    pub fn set_mtu(&mut self, mtu: usize) {
        self.mtu = mtu as u64;
        self.size = self.size.max(2 * self.mtu);
    }

    /// Grows with what has arrived, after the losses have counted. `busy`: the window was in use.
    pub fn arrived(&mut self, acked: &[Sent], busy: bool, way: u32) {
        let since = self.recovery;
        for s in acked.iter().filter(|s| busy && s.counted && s.way == way && since.is_none_or(|r| s.at > r)) {
            self.grow(s.len as u64);
        }
    }

    fn grow(&mut self, size: u64) {
        if self.size < self.slow_until {
            self.size += size;
        } else {
            self.acked += size;
            if self.acked >= self.size {
                self.acked -= self.size;
                self.size += self.mtu;
            }
        }
    }

    /// A packet sent at that time was lost.
    fn lost(&mut self, now: Instant, sent: Instant) {
        if self.recovery.is_none_or(|r| sent > r) {
            self.recovery = Some(now);
            self.size = (self.size / 2).max(2 * self.mtu);
            (self.slow_until, self.acked) = (self.size, 0);
        }
    }

    fn jammed(&mut self) {
        (self.size, self.recovery, self.acked) = (2 * self.mtu, None, 0);
    }

    pub fn busy(&self) -> bool {
        self.flight + 3 * self.mtu >= self.size || self.size < self.slow_until && 2 * self.flight >= self.size
    }

    /// When a packet of `len` bytes may go to keep the pace: a little faster than a window in a round trip.
    pub fn pace(&mut self, now: Instant, len: usize, rtt: &Rtt) -> Result<(), Instant> {
        let rate = 1.25 * self.size as f64 / rtt.smooth.as_secs_f64().max(1e-6);
        let most = (10.0 * self.mtu as f64).max(rate * 0.002);
        let since = now.saturating_duration_since(*self.filled.get_or_insert(now)).as_secs_f64();
        self.tokens = (self.tokens + since * rate).min(most);
        self.filled = Some(now);
        // half a millisecond's worth
        let enough = if self.rests { (rate * 0.0005).min(MANY * self.mtu as f64).max(len as f64) } else { len as f64 };
        let missing = enough - self.tokens;
        // (less than a byte would be no time at all)
        self.rests = missing >= 1.0;
        if !self.rests { Ok(()) } else { Err(now + Duration::from_secs_f64(missing / rate).max(Duration::from_micros(1))) }
    }

    /// Whether a packet of `len` bytes fits.
    pub fn fits(&mut self, len: usize) -> bool {
        let left = self.size.saturating_sub(self.flight);
        let enough = if self.rests { (self.size / 8).min(MANY as u64 * self.mtu) } else { 0 };
        let good = left >= enough.max(len as u64);
        self.rests |= !good;
        good
    }

    pub fn sent(&mut self, len: usize) {
        self.flight += len as u64;
        self.tokens -= len as f64;
    }
}

/// A packet that is on its way.
pub struct Sent {
    pub at: Instant,
    pub len: usize,
    pub eliciting: bool,
    /// it counts for the window
    pub counted: bool,
    /// the way it took: another one says nothing about this one
    pub way: u32,
    pub kept: Vec<Kept>,
}

/// The packets of one number space.
#[derive(Default)]
pub struct Log {
    pub next: u64,
    pub sent: BTreeMap<u64, Sent>,
    /// a number that was left out: who acknowledges it is guessing
    pub skipped: Option<u64>,
    pub acked: Option<u64>,
    /// when the next one counts as lost
    pub loss_at: Option<Instant>,
    /// when the last one was sent that asks for an answer
    pub last: Option<Instant>,
}

impl Log {
    pub fn eliciting(&self) -> bool {
        self.sent.values().any(|s| s.eliciting && s.counted)
    }

    /// Takes everything off the way.
    pub fn clear(&mut self, w: &mut Window, way: u32) {
        w.flight -= self.sent.values().filter(|s| s.counted && s.way == way).map(|s| s.len as u64).sum::<u64>();
        (self.loss_at, self.last) = (None, None);
        self.sent.clear();
    }

    /// The ranges, highest first, are acknowledged: the packets that were not before. None: not all of it was ever sent.
    pub fn on_ack(&mut self, now: Instant, ranges: &[std::ops::RangeInclusive<u64>], delay: Duration, rtt: &mut Rtt, w: &mut Window, way: u32) -> Option<Vec<Sent>> {
        let top = *ranges.first()?.end();
        if top >= self.next || self.skipped.is_some_and(|s| ranges.iter().any(|r| r.contains(&s))) {
            return None;
        }
        let (mut acked, mut newest) = (Vec::new(), None);
        for r in ranges {
            while let Some((&n, _)) = self.sent.range(r.clone()).next() {
                let s = self.sent.remove(&n)?;
                if n == top {
                    newest = Some((s.at, s.way));
                }
                acked.push(s);
            }
        }
        self.acked = self.acked.max(Some(top));
        if let Some((at, _)) = newest.filter(|n| n.1 == way && acked.iter().any(|s| s.eliciting)) {
            rtt.sample(now, now.saturating_duration_since(at), delay);
        }
        for s in acked.iter().filter(|s| s.counted && s.way == way) {
            w.flight -= s.len as u64;
        }
        Some(acked)
    }

    /// Takes out what counts as lost by now. `timeout`: with the delay of acknowledgements.
    pub fn find_lost(&mut self, now: Instant, rtt: &Rtt, timeout: Duration, w: &mut Window, way: u32) -> Vec<Sent> {
        self.loss_at = None;
        let Some(top) = self.acked else { return Vec::new() };
        let patience = rtt.patience();
        let mut lost = Vec::new();
        for (&n, s) in self.sent.range(..top) {
            if n + OVERTAKEN <= top || s.at + patience <= now {
                lost.push(n);
            } else {
                self.loss_at = Some(self.loss_at.map_or(s.at + patience, |t| t.min(s.at + patience)));
            }
        }
        // a run of lost packets with none in between that arrived
        let (mut run, mut before): (Option<Instant>, _) = (None, None);
        let (mut jam, mut last) = (false, None);
        let mut out = Vec::with_capacity(lost.len());
        for n in lost {
            let Some(s) = self.sent.remove(&n) else { continue };
            let follows = before.is_some_and(|b| n == b + 1 || n == b + 2 && self.skipped == Some(b + 1));
            before = Some(n);
            if s.counted && s.way == way {
                w.flight -= s.len as u64;
                let probe = s.kept.iter().any(|k| matches!(k, Kept::Mtu(_)));
                if !probe {
                    last = last.max(Some(s.at));
                }
                if !follows {
                    run = None;
                }
                if s.eliciting && rtt.since.is_some_and(|t| s.at > t) {
                    jam |= s.at.saturating_duration_since(*run.get_or_insert(s.at)) > timeout * JAMMED;
                }
            }
            out.push(s);
        }
        if let Some(at) = last {
            w.lost(now, at);
        }
        if jam {
            w.jammed();
        }
        out
    }
}
