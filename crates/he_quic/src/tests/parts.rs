//! Ranges, buffers, frames and parameters against simple models and damaged bytes.
use super::*;
use crate::buffer::{Incoming, Outgoing};
use crate::frame::*;
use crate::params::Params;
use crate::ranges::Ranges;
use std::collections::BTreeSet;

#[test]
fn ranges_are_sets() {
    let mut d = Dice(3);
    for _ in 0..300 {
        let (mut r, mut m) = (Ranges::default(), BTreeSet::new());
        for _ in 0..60 {
            let a = d.below(80) as u64;
            let x = a..a + d.below(12) as u64;
            if d.chance(60) {
                r.insert(x.clone());
                m.extend(x.clone());
            } else {
                r.remove(x.clone());
                m.retain(|v| !x.contains(v));
            }
            let all: Vec<u64> = r.iter().cloned().flatten().collect();
            assert_eq!(all, m.iter().copied().collect::<Vec<_>>());
            assert!(r.iter().zip(r.iter().skip(1)).all(|(a, b)| a.end < b.start) && r.iter().all(|x| !x.is_empty()));
            assert!((0..95).all(|v| r.contains(v) == m.contains(&v)));
            let w: Vec<u64> = r.within(x.clone()).flatten().collect();
            assert_eq!(w, m.iter().copied().filter(|v| x.contains(v)).collect::<Vec<_>>());
        }
    }
}

/// Pieces that get lost, come twice and overlap, through both buffers.
#[test]
fn buffers_carry_everything() {
    let mut d = Dice(11);
    for _ in 0..200 {
        let all = d.bytes(20_000);
        let (mut out, mut inc, mut got, mut pushed) = (Outgoing::default(), Incoming::default(), Vec::new(), 0);
        let mut way: Vec<(u64, usize)> = Vec::new();
        while got.len() < all.len() {
            let n = d.below(3000).min(all.len() - pushed);
            out.push(&all[pushed..pushed + n]);
            pushed += n;
            while let Some((at, len)) = out.next(got.len() as u64 + 9000).filter(|_| way.len() < 12) {
                let len = len.min(1 + d.below(900));
                assert_eq!(out.slice(at, len), &all[at as usize..at as usize + len]);
                out.took(at, len);
                way.push((at, len));
            }
            if !way.is_empty() {
                let (at, len) = way.swap_remove(d.below(way.len()));
                let arrives = d.chance(80);
                if arrives {
                    assert!(inc.write(at, &all[at as usize..at as usize + len]));
                }
                // (an acknowledgement may get lost too)
                if arrives && d.chance(80) {
                    out.ack(at, len);
                } else {
                    out.lose(at, len);
                }
            }
            let n = d.below(inc.ready().len() + 1);
            got.extend_from_slice(&inc.ready()[..n]);
            inc.consume(n);
        }
        assert_eq!(got, all);
        way.drain(..).for_each(|(at, len)| out.ack(at, len));
        while let Some((at, len)) = out.next(u64::MAX) {
            out.took(at, len);
            out.ack(at, len);
        }
        assert_eq!((out.held(), out.end()), (0, all.len() as u64));
    }
}

fn samples() -> Vec<Vec<u8>> {
    let mut all = vec![vec![0, 0, 0], vec![1], vec![DONE as u8]];
    let mut add = |f: &dyn Fn(&mut Vec<u8>)| {
        let mut o = Vec::new();
        f(&mut o);
        all.push(o);
    };
    let ranges = [3..9u64, 20..21, 1000..70_000];
    add(&|o| put_ack(o, 500, ranges.iter().rev(), 1000));
    add(&|o| put_all(o, &[3, 100, 7, 1, 10, 5, 6, 1, 2, 3]));
    add(&|o| put_all(o, &[RESET, 4, 0x1234, 1 << 40]));
    add(&|o| put_all(o, &[STOP, 8, 99]));
    add(&|o| put_crypto(o, 70_000, b"hello"));
    add(&|o| {
        put_all(o, &[TOKEN]);
        put_sized(o, b"token");
    });
    add(&|o| put_stream(o, 12, 0, b"first", false));
    add(&|o| put_stream(o, 12, 1 << 33, b"more", true));
    for k in [MAX_DATA, MAX_STREAMS, MAX_STREAMS + 1, DATA_BLOCKED, STREAMS_BLOCKED, STREAMS_BLOCKED + 1, RETIRE] {
        add(&|o| put_all(o, &[k, 77_777]));
    }
    add(&|o| put_all(o, &[MAX_STREAM_DATA, 4, 77_777]));
    add(&|o| put_all(o, &[STREAM_BLOCKED, 4, 77_777]));
    add(&|o| {
        put_all(o, &[NEW_ID, 5, 2]);
        put_sized(o, &[7; 8]);
        o.extend([9; 16]);
    });
    add(&|o| {
        o.push(CHALLENGE as u8);
        o.extend([5; 8]);
    });
    add(&|o| {
        o.push(RESPONSE as u8);
        o.extend([5; 8]);
    });
    add(&|o| put_close(o, false, 10, "why"));
    add(&|o| put_close(o, true, 0x100, "because"));
    add(&|o| {
        o.push(DATAGRAM as u8 + 1);
        put_sized(o, b"datagram");
    });
    all
}

#[test]
fn frames_cut_and_damaged() {
    let mut d = Dice(17);
    for s in samples() {
        let mut b = &s[..];
        read(&mut b).unwrap_or_else(|e| panic!("{s:?}: {e:?}"));
        assert!(b.is_empty(), "{s:?}");
        for n in 0..s.len() {
            // a run of padding is good at any length; nothing else is good when cut
            assert_eq!(read(&mut &s[..n]).is_ok(), s[0] == 0 && n > 0, "{s:?} {n}");
        }
        for _ in 0..500 {
            let mut x = s.clone();
            let i = d.below(x.len());
            x[i] = d.next() as u8;
            let _ = read(&mut &x[..]);
        }
    }
    for _ in 0..100_000 {
        let n = 1 + d.below(40);
        let x = d.bytes(n);
        let mut b = &x[..];
        while !b.is_empty() && read(&mut b).is_ok() {}
    }
    // streams beyond the largest offset; an ACK of less than nothing; too many ranges; empty tokens and ids
    let mut o = Vec::new();
    put_all(&mut o, &[STREAM | 6, 0, (1 << 62) - 1, 1]);
    o.push(0);
    assert!(read(&mut &o[..]).is_err());
    for bad in [&[2, 5, 0, 0, 6][..], &[2, 5, 0, 1, 1, 3, 0], &[2, 5, 0, 60, 1, 0, 0], &[7, 0], &[0x18, 1, 2, 1, 1], &[0x18, 1, 1, 0], &[0x40, 1], &[0x1f], &[0x32]] {
        let long = [bad, &[0; 16]].concat();
        assert!(read(&mut &bad[..]).is_err() && (bad[0] == 2 || read(&mut &long[..]).is_err()), "{bad:?}");
    }
}

#[test]
fn acknowledgements_tell_the_ranges() {
    let ranges = [3..9u64, 20..21, 1000..70_000];
    let mut o = Vec::new();
    put_ack(&mut o, 500, ranges.iter().rev(), 1000);
    assert_eq!(read(&mut &o[..]), Ok(Frame::Ack { delay: 500, ranges: vec![1000..=69_999, 20..=20, 3..=8] }));
    // what does not fit is left out, the oldest first
    let many: Vec<_> = (0..500u64).map(|i| 10 * i..10 * i + 3).collect();
    for room in [40, 100, 1000] {
        let mut o = Vec::new();
        put_ack(&mut o, 0, many.iter().rev(), room);
        let Ok(Frame::Ack { ranges, .. }) = read(&mut &o[..]) else { panic!() };
        assert!(o.len() <= room && !ranges.is_empty() && ranges.iter().zip(many.iter().rev()).all(|(a, b)| *a == (b.start..=b.end - 1)));
    }
}

#[test]
fn parameters() {
    let p = Params {
        original: Cid::new(&[1; 8]),
        idle: 30_000,
        reset_token: Some([3; 16]),
        udp: 1500,
        data: 1 << 40,
        stream: [1, 2, 3],
        streams: [100, 1 << 60],
        ack_exponent: 10,
        ack_delay: 100,
        fixed: true,
        ids: 7,
        scid: Cid::new(&[]),
        retry: Cid::new(&[2; 20]),
        datagram: 65535,
    };
    let b = p.write();
    assert_eq!(Params::read(&b, true), Some(p.clone()));
    assert_eq!(Params::read(&b, false), None, "only servers say these");
    assert_eq!(Params::read(&[], true), Some(Params::default()));
    let mut d = Dice(23);
    for n in 0..b.len() {
        let _ = Params::read(&b[..n], true);
        for _ in 0..50 {
            let mut x = b.clone();
            x[n] = d.next() as u8;
            let _ = Params::read(&x, true);
        }
    }
    // twice; too small; too large; not a number; an address without its id
    for bad in [&[1, 1, 5, 1, 1, 5][..], &[3, 2, 0x44, 0xaf], &[0x0e, 1, 1], &[0x0a, 1, 21], &[0x0b, 4, 0x80, 0, 0x40, 0], &[4, 2, 1, 1], &[0x0c, 1, 0], &[0x0d, 1, 0], &[2, 1, 0]] {
        assert_eq!(Params::read(bad, true), None, "{bad:?}");
    }
    assert!(Params::read(&[0x1b, 3, 1, 2, 3], false).is_some(), "unknown ones are passed over");
}
