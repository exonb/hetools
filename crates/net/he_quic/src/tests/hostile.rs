//! What a side may do that means harm: with the keys, and without them.
use super::*;
use crate::frame::*;
use crate::packet::*;

/// The error by which the server ends a connection after a packet with this payload.
fn verdict(lim: Config, payload: &[u8]) -> Option<u64> {
    let mut p = Pair::with([Config::default(), lim], FAIR, 1);
    p.connected();
    p.rest(1);
    let (d, at, home) = (forge(&mut p.c, payload), p.at, p.home);
    p.deliver(at, home, d);
    let end = p.s.values_mut().next().and_then(end_of);
    match end {
        Some(End::Here { app: false, code, .. }) => Some(code),
        None => None,
        e => panic!("{e:?}"),
    }
}

fn all(v: &[u64]) -> Vec<u8> {
    let mut o = Vec::new();
    put_all(&mut o, v);
    o
}

fn stream(id: u64, at: u64, n: usize, fin: bool) -> Vec<u8> {
    let mut o = Vec::new();
    put_stream(&mut o, id, at, &vec![0; n], fin);
    o
}

#[test]
fn rules_that_are_broken() {
    let lim = Config { stream_window: 1000, conn_window: 1500, bidi: 2, uni: 2, ..Config::default() };
    let new_id = |seq: u64, retire: u64, id: u8, token: u8| [&all(&[NEW_ID, seq, retire])[..], &[8], &[id; 8], &[token; 16]].concat();
    use crate::types::code::*;
    let cases: &[(&str, Vec<u8>, Option<u64>)] = &[
        ("a ping", vec![1], None),
        ("nothing but padding", vec![0; 5], None),
        ("an unknown frame", vec![0x21, 0, 0, 0], Some(FRAME_ENCODING)),
        ("a stream up to the limit", stream(0, 0, 1000, true), None),
        ("a stream beyond its window", stream(0, 0, 1001, false), Some(FLOW_CONTROL)),
        ("a byte far away", stream(0, 1 << 50, 1, false), Some(FLOW_CONTROL)),
        ("streams beyond the common window", [stream(0, 999, 1, false), stream(4, 500, 1, false)].concat(), Some(FLOW_CONTROL)),
        ("a stream too many", stream(8, 0, 1, false), Some(STREAM_LIMIT)),
        ("a stream one way too many", stream(10, 0, 1, false), Some(STREAM_LIMIT)),
        ("a stream of the server that there is not", stream(1, 0, 1, false), Some(STREAM_STATE)),
        ("data on a stream that only the server sends on", stream(3, 0, 1, false), Some(STREAM_STATE)),
        ("another size", [stream(0, 0, 10, true), stream(0, 0, 11, true)].concat(), Some(FINAL_SIZE)),
        ("data beyond the end", [stream(0, 0, 10, true), stream(0, 10, 1, false)].concat(), Some(FINAL_SIZE)),
        ("an end before the data", [stream(0, 0, 10, false), stream(0, 0, 9, true)].concat(), Some(FINAL_SIZE)),
        ("a reset of another size", [stream(0, 0, 10, true), all(&[RESET, 0, 1, 11])].concat(), Some(FINAL_SIZE)),
        ("a reset with more than allowed", all(&[RESET, 0, 1, 1001]), Some(FLOW_CONTROL)),
        ("a reset of a stream of ours", all(&[RESET, 3, 1, 0]), Some(STREAM_STATE)),
        ("a stop of a stream that only the client sends on", all(&[STOP, 2, 1]), Some(STREAM_STATE)),
        ("a stop of a stream of ours that there is not", all(&[STOP, 1, 1]), Some(STREAM_STATE)),
        ("a window for a stream of the client one way", all(&[MAX_STREAM_DATA, 2, 1]), Some(STREAM_STATE)),
        ("more streams than there are ids", all(&[MAX_STREAMS, (1 << 60) + 1]), Some(FRAME_ENCODING)),
        ("an acknowledgement of the future", all(&[ACK, 1 << 30, 0, 0, 0]), Some(PROTOCOL_VIOLATION)),
        ("a token", [&all(&[TOKEN, 1])[..], &[1]].concat(), Some(PROTOCOL_VIOLATION)),
        ("a confirmation", vec![DONE as u8], Some(PROTOCOL_VIOLATION)),
        ("handshake bytes", all(&[6, 0, 4, 0, 0, 0, 0]), Some(CRYPTO + 10)),
        ("handshake bytes far away", [&all(&[6, 70_000, 1])[..], &[1]].concat(), Some(CRYPTO_BUFFER)),
        ("an id that was given with another token", new_id(1, 0, 1, 2), Some(PROTOCOL_VIOLATION)),
        ("ids without end", new_id(9, 0, 1, 2), Some(CONNECTION_ID_LIMIT)),
        ("all ids replaced", new_id(9, 9, 1, 2), None),
        ("an id given back that never was", all(&[RETIRE, 99]), Some(PROTOCOL_VIOLATION)),
        ("the id in use given back", all(&[RETIRE, 0]), Some(PROTOCOL_VIOLATION)),
        ("another id given back", all(&[RETIRE, 1]), None),
        ("an answer to no question", [&[RESPONSE as u8][..], &[1; 8]].concat(), None),
        ("a datagram", [&[DATAGRAM as u8][..], &[1; 8]].concat(), None),
    ];
    for (what, payload, want) in cases {
        assert_eq!(verdict(lim, payload), *want, "{what}");
    }
    assert_eq!(verdict(Config { datagrams: 0, ..lim }, &[DATAGRAM as u8, 1]), Some(PROTOCOL_VIOLATION));
    // reserved bits, and no frames at all
    let mut p = Pair::new(FAIR, 1);
    p.connected();
    p.rest(1);
    let mut o = Vec::new();
    let draft = put_short(&mut o, &p.c.their_id(0), false, p.c.spaces[APP].log.next, 4);
    o[0] |= 0x10;
    o.extend([1; 4]);
    let end = o.len() + 16;
    o.resize(end, 0);
    draft.seal(&mut o, end, p.c.spaces[APP].tx.as_ref().unwrap());
    let (at, home) = (p.at, p.home);
    p.deliver(at, home, o);
    assert!(matches!(end_of(p.server()), Some(End::Here { code: PROTOCOL_VIOLATION, .. })));
}

/// A number that was left out on purpose: who acknowledges all below the highest has not looked.
#[test]
fn guessed_acknowledgements() {
    let mut p = Pair::new(FAIR, 1);
    p.connected();
    p.rest(1);
    p.server().skip_in = 1;
    let id = p.server().open(false).unwrap();
    p.server().push(id, &[1; 5000]).unwrap();
    p.flush();
    let top = p.server().spaces[APP].log.next - 1;
    let (d, at, home) = (forge(&mut p.c, &all(&[ACK, top, 0, 0, top])), p.at, p.home);
    p.deliver(at, home, d);
    assert!(matches!(end_of(p.server()), Some(End::Here { code: code::PROTOCOL_VIOLATION, .. })));
}

/// Every datagram of a handshake, cut at every place and with every byte damaged: nothing breaks, and the real one still counts.
#[test]
fn cut_and_damaged_datagrams() {
    let mut p = Pair::new(FAIR, 1);
    let mut dice = Dice(77);
    let mut seen = 0;
    while seen < 14 {
        p.flush();
        let Some((_, (from, to, d))) = p.way.pop_first() else {
            if p.step(p.now + Duration::from_secs(5)) {
                continue;
            }
            break;
        };
        seen += 1;
        // (every place would be 1200 handshakes; near the borders of the headers each one)
        let places: Vec<usize> = (0..60.min(d.len())).chain((60..d.len()).step_by(7)).collect();
        for n in places {
            let mut x = d.clone();
            x[n] ^= 1 << dice.below(8);
            for bad in [d[..n].to_vec(), x] {
                let last = p.s.len();
                // (answers to other versions and unknown ids are nothing that one can check)
                p.log = Some(Vec::new());
                p.deliver(from, to, bad);
                p.log = None;
                let bad = end_of(&mut p.c).or_else(|| p.s.values_mut().find_map(end_of));
                assert!(p.s.len() <= last.max(1) && bad.is_none(), "place {n} of datagram {seen}: {bad:?} {} {to}", p.s.len());
            }
        }
        p.deliver(from, to, d);
    }
    assert!(seen >= 8 && p.run(20, |p| p.c.confirmed), "{seen}");
}

/// Noise and half good frames with the right keys: errors, but nothing breaks, in both directions.
#[test]
fn nonsense_with_the_keys() {
    let mut dice = Dice(99);
    let kinds = [0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 0x30, 0x31];
    for round in 0..400 {
        let mut p = Pair::new(FAIR, round);
        p.connected();
        let ours: Vec<u64> = [true, false].iter().filter_map(|b| p.c.open(*b)).collect();
        let theirs: Vec<u64> = [true, false].iter().filter_map(|b| p.server().open(*b)).collect();
        ours.iter().for_each(|id| p.c.push(*id, b"hello").unwrap());
        theirs.iter().for_each(|id| p.server().push(*id, b"hello").unwrap());
        for _ in 0..60 {
            let mut o = Vec::new();
            for _ in 0..1 + dice.below(4) {
                o.push(kinds[dice.below(kinds.len())]);
                for _ in 0..dice.below(6) {
                    match dice.below(6) {
                        0..4 => crate::coding::put(&mut o, dice.below(12) as u64),
                        4 => crate::coding::put(&mut o, dice.next() >> (2 + dice.below(60))),
                        _ => o.push(dice.next() as u8),
                    }
                }
            }
            let (at, home) = (p.at, p.home);
            if dice.chance(50) {
                let d = forge(&mut p.c, &o);
                p.deliver(at, home, d);
            } else {
                let Some(s) = p.s.values_mut().next() else { break };
                let d = forge(s, &o);
                p.deliver(home, at, d);
            }
            p.step(p.now + Duration::from_millis(20));
            if !p.c.is_open() || p.s.values().all(|s| !s.is_open()) {
                break;
            }
        }
        p.rest(100);
        assert!(p.c.is_over() && p.s.is_empty() && p.end.is_empty(), "round {round}");
    }
}

/// Questions about the way are answered one by one, whatever comes; ids that are given back are replaced, no more.
#[test]
fn floods() {
    let mut p = Pair::new(FAIR, 1);
    p.connected();
    p.rest(1);
    let (at, home) = (p.at, p.home);
    p.log = Some(Vec::new());
    let many: Vec<u8> = (0..100u8).flat_map(|i| [&[CHALLENGE as u8][..], &[i; 8]].concat()).collect();
    for _ in 0..100 {
        let d = forge(&mut p.c, &many);
        p.deliver(at, home, d);
        let one = forge(&mut p.c, &[CHALLENGE as u8, 1, 2, 3, 4, 5, 6, 7, 8]);
        p.deliver(at, home, one);
        p.flush();
    }
    let answers = p.log.take().unwrap();
    assert!(answers.len() <= 220, "{} datagrams for 200", answers.len());
    // the same from many addresses: a few ways at most
    for i in 0..200u16 {
        let d = forge(&mut p.c, &[CHALLENGE as u8, 1, 2, 3, 4, 5, 6, 7, 8]);
        p.deliver(addr(&format!("203.0.113.9:{}", 1000 + i)), home, d);
    }
    assert!(p.server().ways.len() <= 4 && p.server().peer() == at);
    // streams opened and broken off at once: only as many as the server lets go
    let mut n = 0;
    for id in (0..4000).step_by(4) {
        let d = forge(&mut p.c, &all(&[RESET, id, 1, 0]));
        p.deliver(at, home, d);
        if !p.server().is_open() {
            break;
        }
        n += 1;
    }
    assert_eq!(n, 100, "without a word of the application no more come");
}

/// Holes in a stream cost memory only up to the window, in time that does not grow with their number.
#[test]
fn a_stream_of_holes() {
    let mut p = Pair::new(FAIR, 1);
    p.connected();
    p.rest(1);
    let (at, home) = (p.at, p.home);
    let mut k = 0u64;
    while p.server().is_open() && k < 100_000 {
        let d = forge(&mut p.c, &(0..100).flat_map(|i| stream(0, 2 * (k + i) + 1, 1, false)).collect::<Vec<_>>());
        p.deliver(at, home, d);
        k += 100;
    }
    assert!((4096..4200).contains(&k), "given up after {k}");
}

/// Packets of the data that come before the handshake is over wait, but only a few.
#[test]
fn early_packets() {
    let mut p = Pair::new(FAIR, 1);
    p.run(5, |p| !p.s.is_empty());
    let (at, home) = (p.at, p.home);
    let id = p.server().ours[0].1;
    for i in 0..100 {
        p.deliver(at, home, [&[0x40][..], &id, &[i; 40]].concat());
    }
    assert_eq!(p.server().early.len(), 10);
    assert!(p.run(5, |p| p.c.confirmed && p.server().early.is_empty()));
}
