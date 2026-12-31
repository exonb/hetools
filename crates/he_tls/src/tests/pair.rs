//! Client and server against each other in memory.
use super::*;

const SUITES: [Suite; 2] = [Suite::Aes128Gcm, Suite::ChaCha20Poly1305];

#[test]
fn whole_connections() {
    let mut rng = Rng(1);
    for suite in SUITES {
        for shares in [true, false] {
            let (mut c, mut s) = (Side::client(&[suite], shares), Side::server());
            assert_eq!(talk(&mut c, &mut s), [Ok(()); 2]);
            assert!(c.done && s.done);
            let info = s.receiver.info();
            assert_eq!((info.suite, info.alpn.as_deref(), info.server_name.as_deref()), (Some(suite), Some(&b"http/1.1"[..]), Some("localhost")));
            assert_eq!((c.receiver.info().suite, c.receiver.info().alpn.as_deref()), (Some(suite), Some(&b"http/1.1"[..])));
            for n in [1, 0, 100, 16383, 16384, 16385, 100_000] {
                let (up, down) = (rng.bytes(n), rng.bytes(n + 3));
                c.sender.data(&up, &mut c.wire);
                s.sender.data(&down, &mut s.wire);
                assert_eq!(talk(&mut c, &mut s), [Ok(()); 2]);
                assert!(std::mem::take(&mut s.data) == up && std::mem::take(&mut c.data) == down);
                if n == 100 {
                    c.sender.update(true, &mut c.wire);
                    s.sender.update(true, &mut s.wire);
                }
                if n == 16384 {
                    s.sender.update(false, &mut s.wire);
                    s.sender.update(true, &mut s.wire);
                }
            }
            c.sender.alert(Alert::CLOSE_NOTIFY, &mut c.wire);
            // what comes after the end is not looked at
            c.wire.extend([1, 2, 3]);
            s.sender.data(b"last", &mut s.wire);
            assert_eq!(talk(&mut c, &mut s), [Ok(()); 2]);
            assert!(s.closed && !c.closed && c.data == b"last");
        }
    }
}

/// The flights of a handshake: how many there are, and what one of them is for whom.
fn flights(shares: bool) -> usize {
    if shares { 3 } else { 5 }
}

/// A new handshake whose flight `at` (0 is the ClientHello) goes through `change`; whether the receiver of it, and the other, finished.
fn through(shares: bool, at: usize, change: impl Fn(&mut Vec<u8>)) -> (Result<(), Error>, bool, usize) {
    let suite = [SUITES[at % 2]];
    let mut sides = [Side::client(&suite, shares), Side::server()];
    sides[0].run().unwrap();
    for i in 0..flights(shares) {
        let mut d = sides[i % 2].sent();
        let len = d.len();
        if i == at {
            change(&mut d);
        }
        let r = sides[(i + 1) % 2].take(&d);
        if i == at {
            // the server is done when it has the last flight, the client when it has the one before; carry on to see the other side
            let mut ok = r.is_ok();
            let mut next = i + 1;
            while ok && next < flights(shares) {
                let d = sides[next % 2].sent();
                ok = sides[(next + 1) % 2].take(&d).is_ok();
                next += 1;
            }
            return (r, sides[0].done && sides[1].done, len);
        }
        r.unwrap();
    }
    unreachable!()
}

/// Every single byte counts, but for the version in the head of records without protection, which has to be ignored.
#[test]
fn damaged_everywhere() {
    for shares in [true, false] {
        for at in 0..flights(shares) {
            let (_, done, len) = through(shares, at, |_| {});
            assert!(done);
            for i in 0..len {
                for bits in [1, 0x80, 0xff] {
                    let ignored = std::cell::Cell::new(false);
                    let (_, done, _) = through(shares, at, |d| {
                        // walk to the record that byte i is in
                        let mut start = 0;
                        while i < d.len() && start + 5 + d[start + 3] as usize * 256 + d[start + 4] as usize <= i {
                            start += 5 + d[start + 3] as usize * 256 + d[start + 4] as usize;
                        }
                        ignored.set(d[start] != 23 && (1..3).contains(&(i.wrapping_sub(start))));
                        // signatures have no fixed length
                        if i < d.len() {
                            d[i] ^= bits;
                        } else {
                            d[0] ^= bits;
                        }
                    });
                    assert_eq!(done, ignored.get(), "retry {}, flight {at}, byte {i} of {len}, ^ {bits}", !shares);
                }
            }
        }
    }
}

/// A flight that ends early is waited for, and never good enough.
#[test]
fn cut_everywhere() {
    for shares in [true, false] {
        for at in 0..flights(shares) {
            let len = through(shares, at, |_| {}).2;
            for n in 1..=len {
                let whole = std::cell::Cell::new(false);
                let (r, done, _) = through(shares, at, |d| {
                    // a change_cipher_spec record at the end may be missing
                    whole.set(n == 6 && d.ends_with(&[20, 3, 3, 0, 1, 1]));
                    d.truncate(d.len().saturating_sub(n));
                });
                assert_eq!((r, done), (Ok(()), whole.get()), "flight {at}, {n} missing of {len}");
            }
        }
    }
}

/// Pieces of any size; and the last byte of a flight brings the answer.
#[test]
fn byte_by_byte() {
    let mut rng = Rng(2);
    for most in [1, 3, 50, 1000] {
        let (mut c, mut s) = (Side::client(&SUITES, false), Side::server());
        c.run().unwrap();
        while !(c.wire.is_empty() && s.wire.is_empty()) {
            for up in [true, false] {
                let (from, to) = if up { (&mut c, &mut s) } else { (&mut s, &mut c) };
                let d = from.sent();
                let mut rest = &d[..];
                while !rest.is_empty() {
                    let (a, b) = rest.split_at((1 + rng.below(most)).min(rest.len()));
                    to.take(a).unwrap();
                    rest = b;
                }
            }
        }
        assert!(c.done && s.done);
    }
}

/// After the handshake: changed, repeated, left out, exchanged records.
#[test]
fn records_in_order() {
    let mut rng = Rng(3);
    for suite in SUITES {
        for case in 0..60 {
            let (mut c, mut s) = connected(&[suite]);
            let mut records: Vec<Vec<u8>> = Vec::new();
            for i in 0..4u8 {
                c.sender.data(&[i; 40], &mut c.wire);
                records.push(c.sent());
            }
            let alert = match case % 4 {
                0 => {
                    let i = rng.below(records[1].len());
                    let i = if i == 0 || i == 3 || i == 4 { 5 } else { i };
                    records[1][i] ^= 1 << rng.below(8);
                    Alert::BAD_RECORD_MAC
                }
                1 => {
                    records[2] = records[1].clone();
                    Alert::BAD_RECORD_MAC
                }
                2 => {
                    records.remove(1);
                    Alert::BAD_RECORD_MAC
                }
                _ => {
                    records.swap(1, 2);
                    Alert::BAD_RECORD_MAC
                }
            };
            assert_eq!(s.take(&records.concat()), Err(Error::Here(alert)));
            assert!(s.data.len() <= 80 && s.data.starts_with(&[0; 40]));
            assert_eq!(s.run(), Err(Error::Here(alert)), "an error stays");
        }
    }
}

/// A key is left before it is worn out, and only for AES that is soon; the other side follows.
#[test]
fn key_is_renewed() {
    let (mut c, mut s) = connected(&[Suite::Aes128Gcm]);
    c.sender.wear(1 << 24);
    s.receiver.wear(1 << 24);
    c.sender.data(b"a", &mut c.wire);
    c.sender.data(b"b", &mut c.wire);
    assert_eq!(c.wire.len(), (5 + 5 + 17) + 2 * (5 + 1 + 17));
    assert_eq!(talk(&mut c, &mut s), [Ok(()); 2]);
    assert_eq!(s.data, b"ab");
}
