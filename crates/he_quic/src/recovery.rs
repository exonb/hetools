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

const STARTUP: f64 = 2.89;
const CYCLE: [f64; 8] = [1.25, 0.75, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0];
/// a round that loses more than this part means that the way is too full
const LOSSY: f64 = 0.03;
/// rounds the best rate is remembered for
const MEMORY: u64 = 10;
/// acknowledgements and threads are late by about so many seconds
const LATE: f64 = 0.004;
const LOOK_AGAIN: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Startup,
    Drain,
    Probe(usize),
    /// little is on the way for a moment, to see the bare round trip
    Look,
}

/// The state of deliveries when a packet went, to find the rate when it has arrived.
#[derive(Clone, Copy)]
pub struct Mark {
    delivered: u64,
    delivered_at: Instant,
    first_at: Instant,
    /// there was not enough to send: it says nothing about the limit
    idle: bool,
}

/// How much may be on the way, and how fast it goes. Both follow a model of the way (the rate of its narrowest place, the shortest round
/// trip), as BBR does, and not the first loss: a line that loses a packet now and then is used all the same. The rate is probed a little
/// above and below in turn; a round that loses more than `LOSSY` lowers it, so that others get their share, but
/// not below what has got through.
pub struct Window {
    pub size: u64,
    /// bytes on the way
    pub flight: u64,
    mtu: u64,
    /// before the way is known
    first: u64,
    /// bytes that may go at once
    tokens: f64,
    filled: Option<Instant>,
    /// nothing goes until there is room for a good part again: so datagrams go, and are acknowledged, many at a time
    rests: bool,

    delivered: u64,
    /// when the last ones arrived, and when the last of these had been sent
    times: Option<(Instant, Instant)>,
    idle_until: u64,
    round: u64,
    round_end: u64,
    round_from: u64,
    round_lost: u64,
    round_at: Option<Instant>,
    /// (round, bytes per second)
    rates: Vec<(u64, f64)>,
    rate: f64,
    full: (f64, u32),
    mode: Mode,
    since: Option<Instant>,
    /// seconds; the shortest there was, when, and the shortest since a new look began
    trip: f64,
    trip_at: Option<Instant>,
    seen: f64,
}

impl Window {
    pub fn new(mtu: usize) -> Window {
        let mtu = mtu as u64;
        let size = (10 * mtu).min(14720.max(2 * mtu));
        Window {
            size, flight: 0, mtu, first: size, tokens: size as f64, filled: None, rests: false, delivered: 0, times: None, idle_until: 0, round: 0, round_end: 0, round_from: 0, round_lost: 0, round_at: None,
            rates: Vec::new(), rate: 0.0, full: (0.0, 0), mode: Mode::Startup, since: None, trip: f64::INFINITY, trip_at: None, seen: f64::INFINITY,
        }
    }

    pub fn set_mtu(&mut self, mtu: usize) {
        self.mtu = mtu as u64;
        self.resize();
    }

    /// Bytes that fill the way.
    fn way(&self) -> f64 {
        self.rate * (self.trip + LATE)
    }

    fn resize(&mut self) {
        let least = 4.0 * self.mtu as f64;
        let size = match self.mode {
            _ if self.rate == 0.0 => self.first as f64,
            // (never less than there was before the way was known: the first rates are those of a few packets)
            Mode::Startup => (STARTUP * self.rate * self.trip + self.rate * LATE + 2.0 * least).max(self.first as f64),
            Mode::Drain => STARTUP * self.rate * self.trip + self.rate * LATE + 2.0 * least,
            Mode::Probe(_) => 2.0 * self.rate * self.trip + self.rate * LATE + 2.0 * least,
            Mode::Look => self.way() / 2.0,
        };
        self.size = size.max(least) as u64;
    }

    /// There is nothing to send, though something might go.
    pub fn idle(&mut self) {
        self.idle_until = self.delivered + self.flight + 1;
    }

    /// What is new of an acknowledgement, after its losses have counted.
    pub fn arrived(&mut self, now: Instant, acked: &[Sent], way: u32) {
        let ours = || acked.iter().filter(|s| s.counted && s.way == way);
        let Some(s) = ours().max_by_key(|s| s.at) else { return };
        self.delivered += ours().map(|s| s.len as u64).sum::<u64>();
        self.times = Some((now, s.at));
        let trip = now.saturating_duration_since(s.at).as_secs_f64().max(1e-6);
        self.seen = self.seen.min(trip);
        if trip <= self.trip {
            (self.trip, self.trip_at) = (trip, Some(now));
        }
        let m = &s.mark;
        // (what came in a bunch did not go so fast)
        let took = now.saturating_duration_since(m.delivered_at).max(s.at.saturating_duration_since(m.first_at)).as_secs_f64();
        let rate = (self.delivered - m.delivered) as f64 / took.max(1e-6);
        if (!m.idle || rate > self.rate) && took >= self.trip.min(1.0) {
            self.rates.push((self.round, rate));
            self.best();
        }
        if m.delivered >= self.round_end {
            self.turn(now, m.idle);
        }
        self.steer(now, trip);
        self.resize();
    }

    fn best(&mut self) {
        self.rate = self.rates.iter().map(|r| r.1).fold(0.0, f64::max);
    }

    /// A round trip is over; one without enough to send does not age the rates.
    fn turn(&mut self, now: Instant, idle: bool) {
        let went = self.delivered - self.round_from;
        let all = went + self.round_lost;
        let through = self.round_at.replace(now).map_or(0.0, |t| went as f64 / now.saturating_duration_since(t).as_secs_f64().max(1e-6));
        let lossy = self.round_lost as f64 > LOSSY * all as f64 && self.round_lost > 2 * self.mtu;
        (self.round, self.round_end, self.round_from, self.round_lost) = (self.round + !idle as u64, self.delivered + self.flight, self.delivered, 0);
        // (the last one is kept, however old: a pause does not make the way slower)
        let (old, last) = (self.round.saturating_sub(MEMORY), self.rates.len().saturating_sub(1));
        let mut i = 0;
        self.rates.retain(|r| {
            i += 1;
            r.0 >= old || i > last
        });
        if lossy && !idle {
            let least = through.min(self.rate);
            self.rates.iter_mut().for_each(|r| r.1 = (r.1 * 0.85).max(least));
        }
        self.best();
        if self.mode == Mode::Startup && !idle {
            self.full = if self.rate >= self.full.0 * 1.25 { (self.rate, 0) } else { (self.full.0, self.full.1 + 1) };
            if self.full.1 >= 3 || lossy {
                self.mode = Mode::Drain;
            }
        }
    }

    fn steer(&mut self, now: Instant, trip: f64) {
        let spent = now.saturating_duration_since(*self.since.get_or_insert(now)).as_secs_f64();
        let little = self.flight as f64 <= self.way();
        let to = match self.mode {
            Mode::Drain if little => Mode::Probe(2),
            Mode::Probe(_) if self.trip_at.is_some_and(|t| now.saturating_duration_since(t) > LOOK_AGAIN) => {
                self.seen = f64::INFINITY;
                Mode::Look
            }
            Mode::Look if spent > (2.0 * trip).max(0.02) && self.seen.is_finite() => {
                (self.trip, self.trip_at) = (self.seen, Some(now));
                Mode::Probe(0)
            }
            Mode::Probe(1) if little => Mode::Probe(2),
            Mode::Probe(i) if spent > self.trip.max(LATE) => Mode::Probe((i + 1) % CYCLE.len()),
            _ => return,
        };
        (self.mode, self.since) = (to, Some(now));
    }

    fn lost(&mut self, bytes: u64) {
        self.round_lost += bytes;
    }

    /// Nothing gets through any more: what was known does not hold.
    fn jammed(&mut self) {
        *self = Window { flight: self.flight, delivered: self.delivered, round_end: self.delivered, round_from: self.delivered, first: 2 * self.mtu, ..Window::new(self.mtu as usize) };
        self.size = self.first;
    }

    fn speed(&self, rtt: &Rtt) -> f64 {
        if self.rate == 0.0 {
            return 1.25 * self.size as f64 / rtt.smooth.as_secs_f64().max(1e-6);
        }
        self.rate
            * match self.mode {
                Mode::Startup => STARTUP,
                Mode::Drain => 1.0 / STARTUP,
                Mode::Probe(i) => CYCLE[i],
                Mode::Look => 1.0,
            }
    }

    /// When a packet of `len` bytes may go to keep the pace.
    pub fn pace(&mut self, now: Instant, len: usize, rtt: &Rtt) -> Result<(), Instant> {
        let rate = self.speed(rtt);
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

    /// Something goes.
    pub fn sent(&mut self, now: Instant, len: usize) -> Mark {
        if self.flight == 0 {
            self.times = Some((now, now));
        }
        self.flight += len as u64;
        self.tokens -= len as f64;
        self.mark(now)
    }

    /// For what does not count.
    pub fn mark(&self, now: Instant) -> Mark {
        let (delivered_at, first_at) = self.times.unwrap_or((now, now));
        Mark { delivered: self.delivered, delivered_at, first_at, idle: self.idle_until > self.delivered }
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
    pub mark: Mark,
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
        let (mut jam, mut gone) = (false, 0);
        let mut out = Vec::with_capacity(lost.len());
        for n in lost {
            let Some(s) = self.sent.remove(&n) else { continue };
            let follows = before.is_some_and(|b| n == b + 1 || n == b + 2 && self.skipped == Some(b + 1));
            before = Some(n);
            if s.counted && s.way == way {
                w.flight -= s.len as u64;
                let probe = s.kept.iter().any(|k| matches!(k, Kept::Mtu(_)));
                if !probe {
                    gone += s.len as u64;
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
        w.lost(gone);
        if jam {
            w.jammed();
        }
        out
    }
}
