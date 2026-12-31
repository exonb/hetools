//! Loss, round trips and the window, by the numbers (RFC 9002).
use super::*;
use crate::recovery::*;

const MS: Duration = Duration::from_millis(1);

struct Lab {
    t0: Instant,
    log: Log,
    rtt: Rtt,
    w: Window,
}

impl Lab {
    fn new() -> Lab {
        Lab { t0: Instant::now(), log: Log::default(), rtt: Rtt::new(), w: Window::new(1200) }
    }

    fn send(&mut self, ms: u32) {
        let at = self.t0 + ms * MS;
        let mark = self.w.sent(at, 1200);
        let sent = Sent { at, len: 1200, eliciting: true, counted: true, way: 0, mark, kept: vec![] };
        self.log.sent.insert(self.log.next, sent);
        self.log.next += 1;
    }

    /// Acknowledges numbers; gives how many counted as lost.
    fn ack(&mut self, ms: u32, r: std::ops::RangeInclusive<u64>) -> usize {
        let now = self.t0 + ms * MS;
        let acked = self.log.on_ack(now, &[r], Duration::ZERO, &mut self.rtt, &mut self.w, 0).expect("numbers that were sent");
        let lost = self.lost(ms);
        self.w.arrived(now, &acked, 0);
        lost
    }

    fn lost(&mut self, ms: u32) -> usize {
        let timeout = self.rtt.timeout() + 25 * MS;
        self.log.find_lost(self.t0 + ms * MS, &self.rtt, timeout, &mut self.w, 0).len()
    }
}

#[test]
fn round_trips() {
    let mut r = Rtt::new();
    let now = Instant::now();
    assert_eq!(r.timeout(), 333 * MS + 666 * MS);
    r.sample(now, 100 * MS, 50 * MS);
    assert_eq!((r.smooth, r.var, r.min), (100 * MS, 50 * MS, 100 * MS));
    // 200 less the delay of 20; then the delay would go below the least and does not count
    r.sample(now, 200 * MS, 20 * MS);
    assert_eq!((r.smooth, r.var), (110 * MS, Duration::from_micros(57_500)));
    r.sample(now, 110 * MS, 20 * MS);
    assert_eq!(r.smooth, 110 * MS);
}

#[test]
fn overtaken_or_too_old() {
    let mut l = Lab::new();
    for i in 0..5 {
        l.send(i);
    }
    // 4 arrived: 0 and 1 were overtaken by three, 2 and 3 wait for 9/8 of a round trip
    assert_eq!((l.ack(100, 4..=4), l.w.flight), (2, 2400));
    let at = l.log.loss_at.unwrap() - l.t0;
    assert_eq!(at, Duration::from_micros(2_000 + 96_000 * 9 / 8));
    assert_eq!((l.lost(109), l.lost(110), l.lost(112), l.w.flight), (0, 1, 1, 0));
    assert!(l.log.loss_at.is_none());
}

/// A way that carries one packet per millisecond, 100 ms there and back, and loses every `nth`; gives the rate at the end (packets per
/// ms) and what was on the way, in fillings of it.
fn drive(nth: u64) -> (f64, f64) {
    let (mut l, mut free, mut way) = (Lab::new(), 0f64, std::collections::VecDeque::new());
    let (mut got, mut out) = (0, 0f64);
    const END: u32 = 8000;
    for ms in 0..END {
        while way.front().is_some_and(|x: &(f64, u64)| x.0 <= ms as f64) {
            let (_, n) = way.pop_front().unwrap();
            if nth == 0 || n % nth != 0 {
                l.ack(ms, n..=n);
                got += (ms >= END / 2) as u32;
            }
        }
        l.lost(ms);
        let now = l.t0 + ms * MS;
        while l.w.fits(1200) && l.w.pace(now, 1200, &l.rtt).is_ok() {
            free = free.max(ms as f64) + 1.0;
            way.push_back((free + 100.0, l.log.next));
            l.send(ms);
        }
        out = out.max(if ms >= END / 2 { l.w.flight as f64 / 120_000.0 } else { 0.0 });
    }
    (got as f64 / (END / 2) as f64, out)
}

#[test]
fn the_way_is_used_whatever_it_loses_now_and_then() {
    for (nth, least) in [(0, 0.93), (1000, 0.93), (100, 0.92), (50, 0.9), (20, 0.85)] {
        let (rate, out) = drive(nth);
        assert!(rate > least && out < 2.3, "one of {nth} lost: {rate:.3} of the way used, filled {out:.2} times");
    }
}

/// A run of losses that takes longer than three timeouts: from the beginning again, with next to nothing.
#[test]
fn a_jam() {
    for gap in [false, true] {
        let mut l = Lab::new();
        l.send(0);
        l.ack(20, 0..=0);
        // 3 * (20 + 40 + 25) = 255 ms
        for i in 0..8 {
            l.send(100 + i * 40);
        }
        l.send(500);
        if gap {
            // one in the middle arrived: no run is long enough
            l.ack(330, 5..=5);
        }
        l.lost(519);
        let now = l.t0 + 520 * MS;
        l.log.on_ack(now, &[9..=9], Duration::ZERO, &mut l.rtt, &mut l.w, 0).unwrap();
        l.lost(520);
        assert_eq!(l.w.size == 2400, !gap, "{}", l.w.size);
    }
}

#[test]
fn never_sent_or_left_out() {
    let mut l = Lab::new();
    (0..3).for_each(|_| l.send(0));
    l.log.skipped = Some(1);
    for r in [3..=3, 0..=9, 0..=2, 1..=1] {
        assert!(l.log.on_ack(l.t0, &[r], Duration::ZERO, &mut l.rtt, &mut l.w, 0).is_none());
    }
    assert_eq!(l.ack(1, 2..=2), 0);
}
