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
        let sent = Sent { at: self.t0 + ms * MS, len: 1200, eliciting: true, counted: true, way: 0, kept: vec![] };
        self.log.sent.insert(self.log.next, sent);
        self.log.next += 1;
        self.w.sent(1200);
    }

    /// Acknowledges numbers; gives how many counted as lost.
    fn ack(&mut self, ms: u32, r: std::ops::RangeInclusive<u64>) -> usize {
        let now = self.t0 + ms * MS;
        let busy = self.w.busy();
        let acked = self.log.on_ack(now, &[r], Duration::ZERO, &mut self.rtt, &mut self.w, 0).expect("numbers that were sent");
        let lost = self.lost(ms);
        self.w.arrived(&acked, busy, 0);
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

#[test]
fn the_window() {
    let mut l = Lab::new();
    assert_eq!(l.w.size, 12_000);
    (0..10).for_each(|_| l.send(0));
    // slow start doubles it
    assert_eq!((l.ack(100, 0..=9), l.w.size), (0, 24_000));
    // hardly used: it does not grow
    l.send(100);
    l.ack(200, 10..=10);
    assert_eq!(l.w.size, 24_000);
    // losses of one round halve it once
    (0..20).for_each(|_| l.send(200));
    assert_eq!((l.ack(300, 15..=20), l.w.size), (4, 12_000));
    assert_eq!((l.ack(301, 25..=30), l.w.size), (4, 12_000));
    // from there on one packet per round
    let first = l.log.next;
    (0..10).for_each(|_| l.send(310));
    assert_eq!((l.ack(410, first..=first + 9), l.w.size), (0, 13_200));
}

/// The table of section 7.6.3, with a shorter round trip.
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
        l.ack(520, 9..=9);
        // (what arrived has added one packet)
        assert_eq!(l.w.size == 3600, !gap, "{}", l.w.size);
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
