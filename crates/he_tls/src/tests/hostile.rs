//! What a peer may send that it should not.
use super::*;
use crate::hello::{kind, server_hello, to_sign, RETRY};
use crate::schedule::{app_secrets, finished, handshake_secrets, RecordKey};
use he_crypt::{random, Secret};
use he_hash::Sha256;

fn answer(h: &Hello) -> Result<(), Alert> {
    Handshake::server(&server(), None).read(Level::Initial, &h.message())
}

fn changed(f: impl FnOnce(&mut Hello)) -> Result<(), Alert> {
    let mut h = Hello::new(&Secret::new().public());
    f(&mut h);
    answer(&h)
}

#[test]
fn client_hellos() {
    assert_eq!(changed(|_| {}), Ok(()));
    // earlier versions
    assert_eq!(changed(|h| h.set(ext::SUPPORTED_VERSIONS, None)), Err(Alert::PROTOCOL_VERSION));
    assert_eq!(changed(|h| h.set(ext::SUPPORTED_VERSIONS, Some(vec![2, 3, 3]))), Err(Alert::PROTOCOL_VERSION));
    assert_eq!(changed(|h| h.version = 0x0300), Err(Alert::PROTOCOL_VERSION));
    let old = message(1, |o| {
        o.extend([3, 1]);
        o.extend([5; 32]);
        o.extend([0, 0, 2, 0, 0x2f, 1, 0]);
    });
    assert_eq!(Handshake::server(&server(), None).read(Level::Initial, &old), Err(Alert::PROTOCOL_VERSION));
    // nothing in common
    assert_eq!(changed(|h| h.suites = vec![0x1302]), Err(Alert::HANDSHAKE_FAILURE));
    assert_eq!(changed(|h| h.set(ext::SIGNATURE_ALGORITHMS, Some(list(&[0x0804])))), Err(Alert::HANDSHAKE_FAILURE));
    assert_eq!(changed(|h| h.set(ext::SUPPORTED_GROUPS, Some(list(&[0x17])))), Err(Alert::HANDSHAKE_FAILURE));
    assert_eq!(changed(|h| h.set(ext::ALPN, Some(b"\0\x03\x02h3".to_vec()))), Err(Alert::NO_APPLICATION_PROTOCOL));
    // something is missing
    for id in [ext::SIGNATURE_ALGORITHMS, ext::SUPPORTED_GROUPS, ext::KEY_SHARE] {
        assert_eq!(changed(|h| h.set(id, None)), Err(Alert::MISSING_EXTENSION));
    }
    assert_eq!(changed(|h| (h.set(ext::PSK_MODES, None), h.set(ext::PRE_SHARED_KEY, Some(vec![1]))).0), Err(Alert::MISSING_EXTENSION));
    // allowed, and not allowed
    for id in [ext::SERVER_NAME, ext::ALPN, ext::PSK_MODES] {
        assert_eq!(changed(|h| h.set(id, None)), Ok(()));
    }
    assert_eq!(changed(|h| h.session.clear()), Ok(()));
    assert_eq!(changed(|h| h.set(ext::PRE_SHARED_KEY, Some(vec![1]))), Ok(()));
    assert_eq!(changed(|h| h.extensions.insert(0, (ext::PRE_SHARED_KEY, vec![1]))), Err(Alert::ILLEGAL_PARAMETER));
    assert_eq!(changed(|h| h.compression = vec![0, 1]), Err(Alert::ILLEGAL_PARAMETER));
    assert_eq!(changed(|h| h.extensions.push((0x3a3a, vec![]))), Err(Alert::ILLEGAL_PARAMETER));
    assert_eq!(changed(|h| h.set(ext::QUIC, Some(vec![]))), Err(Alert::UNSUPPORTED_EXTENSION));
    for name in ["0005000002612000", "00080000016100000162", "0003000000"] {
        assert!(changed(|h| h.set(ext::SERVER_NAME, Some(hex(name)))).is_err(), "{name}");
    }
    // shares: points of small order, of wrong length, twice; none at all is asked for
    let share = [1; 32];
    for (s, r) in [
        (shares(&[(X25519, &[0; 32])]), Err(Alert::ILLEGAL_PARAMETER)),
        (shares(&[(X25519, &share[1..])]), Err(Alert::ILLEGAL_PARAMETER)),
        (shares(&[(X25519, &share), (X25519, &share)]), Err(Alert::ILLEGAL_PARAMETER)),
        (shares(&[(X25519, &[])]), Err(Alert::DECODE_ERROR)),
        (shares(&[]), Ok(())),
        (shares(&[(0x11ec, &[1; 1216])]), Ok(())),
    ] {
        assert_eq!(changed(|h| h.set(ext::KEY_SHARE, Some(s))), r);
    }
    // broken lengths
    assert_eq!(changed(|h| h.session = vec![0; 33]), Err(Alert::DECODE_ERROR));
    assert_eq!(changed(|h| h.tail = vec![0]), Err(Alert::DECODE_ERROR));
    assert_eq!(changed(|h| h.suites.clear()), Err(Alert::DECODE_ERROR));
    assert_eq!(changed(|h| h.compression.clear()), Err(Alert::DECODE_ERROR));
    for d in [vec![], vec![0, 0], vec![0, 1, 4], vec![0, 3, 4, 3, 8], vec![0, 2, 4, 3, 0]] {
        assert_eq!(changed(|h| h.set(ext::SIGNATURE_ALGORITHMS, Some(d))), Err(Alert::DECODE_ERROR));
    }
}

/// Lengths are judged before anything is kept, and messages by the moment they come in.
#[test]
fn frames() {
    let read = |d: &[u8]| Handshake::server(&server(), None).read(Level::Initial, d);
    assert_eq!(read(&[1, 1, 0, 1]), Err(Alert::DECODE_ERROR));
    assert_eq!(read(&[1, 0, 255, 255]), Ok(()));
    for k in (0..=255).filter(|k| *k != 1) {
        assert_eq!(read(&[k, 0, 0, 1]), Err(Alert::UNEXPECTED_MESSAGE));
    }
    let hello = Hello::new(&Secret::new().public()).message();
    assert_eq!(read(&[&hello[..], &[0]].concat()), Err(Alert::UNEXPECTED_MESSAGE));
    let mut h = Handshake::server(&server(), None);
    h.read(Level::Initial, &hello).unwrap();
    assert_eq!(h.read(Level::Initial, &hello), Err(Alert::UNEXPECTED_MESSAGE));
    assert_eq!(h.read(Level::Handshake, &[]), Ok(()));

    let first = |d: &[u8]| Side::server().take(d);
    assert_eq!(first(b"GET / HTTP/1.1\r\n\r\n"), Err(Error::Here(Alert::UNEXPECTED_MESSAGE)));
    assert_eq!(first(&[22, 3, 1, 0x40, 1]), Err(Error::Here(Alert::RECORD_OVERFLOW)));
    assert_eq!(first(&[22, 3, 1, 0, 0]), Err(Error::Here(Alert::UNEXPECTED_MESSAGE)));
    assert_eq!(first(&[20, 3, 3, 0, 1, 1]), Err(Error::Here(Alert::UNEXPECTED_MESSAGE)));
    assert_eq!(first(&[23, 3, 3, 0, 1, 1]), Err(Error::Here(Alert::UNEXPECTED_MESSAGE)));
    assert_eq!(first(&[21, 3, 3, 0, 2, 2, 48]), Err(Error::There(Alert::UNKNOWN_CA)));
    assert_eq!(first(&[21, 3, 3, 0, 1, 2]), Err(Error::Here(Alert::DECODE_ERROR)));
    // an alert between the parts of a hello
    assert_eq!(first(&[22, 3, 1, 0, 2, 1, 0, 21, 3, 3, 0, 2, 1, 0]), Err(Error::Here(Alert::UNEXPECTED_MESSAGE)));
}

/// Protected records with contents that are not allowed; sealed with the right key.
#[test]
fn inner_records() {
    let sealed = |inner: &[u8]| {
        let (mut c, mut s) = connected(&[Suite::Aes128Gcm]);
        c.sender.inner(inner, &mut c.wire);
        let r = s.take(&c.sent());
        r.map(|()| s.data)
    };
    let here = |a| Err(Error::Here(a));
    assert_eq!(sealed(b"ab\x17"), Ok(b"ab".to_vec()));
    assert_eq!(sealed(b"ab\0\x17\0\0\0"), Ok(b"ab\0".to_vec()));
    assert_eq!(sealed(&[&[7; 16384][..], &[23]].concat()), Ok(vec![7; 16384]));
    assert_eq!(sealed(&[&[7; 16384][..], &[23, 0]].concat()), here(Alert::RECORD_OVERFLOW));
    assert_eq!(sealed(&[]), here(Alert::UNEXPECTED_MESSAGE));
    assert_eq!(sealed(&[0; 9]), here(Alert::UNEXPECTED_MESSAGE));
    assert_eq!(sealed(&[1, 20]), here(Alert::UNEXPECTED_MESSAGE));
    assert_eq!(sealed(&[22]), here(Alert::UNEXPECTED_MESSAGE));
    assert_eq!(sealed(&[1, 99]), here(Alert::UNEXPECTED_MESSAGE));
    assert_eq!(sealed(&[2, 21]), here(Alert::DECODE_ERROR));
    assert_eq!(sealed(&[1, 0, 1, 0, 21]), here(Alert::DECODE_ERROR));
    assert_eq!(sealed(&[1, 40, 21]), Err(Error::There(Alert::HANDSHAKE_FAILURE)));
    assert_eq!(sealed(&[1, 90, 21]), Ok(vec![]));
    // KeyUpdate: a value that does not exist, a wrong length, more behind it; tickets are for clients
    assert_eq!(sealed(&[24, 0, 0, 1, 2, 22]), here(Alert::ILLEGAL_PARAMETER));
    assert_eq!(sealed(&[24, 0, 0, 0, 22]), here(Alert::DECODE_ERROR));
    assert_eq!(sealed(&[24, 0, 0, 1, 0, 24, 22]), here(Alert::UNEXPECTED_MESSAGE));
    assert_eq!(sealed(&[4, 0, 0, 1, 0, 22]), here(Alert::UNEXPECTED_MESSAGE));
    // the pretence is over
    let (_, mut s) = connected(&[Suite::Aes128Gcm]);
    assert_eq!(s.take(&[20, 3, 3, 0, 1, 1]), Err(Error::Here(Alert::UNEXPECTED_MESSAGE)));
    // a ticket is passed over by a client, in parts too
    let (mut c, mut s) = connected(&[Suite::Aes128Gcm]);
    for part in [&[4, 0, 0, 3, 1, 22][..], &[1, 1, 22], b"x\x17"] {
        s.sender.inner(part, &mut s.wire);
    }
    assert_eq!(c.take(&s.sent()), Ok(()));
    assert_eq!(c.data, b"x");
    s.sender.inner(&[4, 0, 0, 3, 1, 22], &mut s.wire);
    s.sender.inner(b"x\x17", &mut s.wire);
    assert_eq!(c.take(&s.sent()), Err(Error::Here(Alert::UNEXPECTED_MESSAGE)));
}

/// A client written by hand to the end, independent of the one under test. With early data, which has to be skipped.
fn by_hand(retry: bool, early: &[usize]) -> Result<Vec<u8>, Error> {
    let secret = Secret::new();
    let mut h = Hello::new(&secret.public());
    if !early.is_empty() {
        h.set(ext::EARLY_DATA, Some(vec![]));
    }
    let record = |kind: u8, d: &[u8]| [&[kind, 3, 1, (d.len() >> 8) as u8, d.len() as u8], d].concat();
    let junk: Vec<u8> = early.iter().flat_map(|n| record(23, &vec![0x55; *n])).collect();
    let mut s = Side::server();
    let mut hash = Sha256::default();
    if retry {
        let mut first = h.clone();
        first.set(ext::KEY_SHARE, Some(shares(&[(0x11ec, &[3; 1216])])));
        let m = first.message();
        s.take(&[record(22, &m), junk.clone()].concat())?;
        let request = s.sent();
        let len = request.len();
        assert_eq!(request[len - 6..], [20, 3, 3, 0, 1, 1]);
        assert_eq!(request[5 + 6..][..32], RETRY);
        hash.update(&[&[254, 0, 0, 32][..], &he_hash::sha256(&m), &request[5..len - 6]].concat());
        h.set(ext::EARLY_DATA, None);
    }
    let m = h.message();
    hash.update(&m);
    s.take(&[record(22, &m), if retry { vec![] } else { junk }].concat())?;
    let flight = s.sent();
    let len = 5 + (flight[3] as usize * 256 + flight[4] as usize);
    let (hello, rest) = flight.split_at(len);
    hash.update(&hello[5..]);
    let theirs = hello.windows(8).position(|w| w == [0, 51, 0, 36, 0, 29, 0, 32]).unwrap() + 8;
    let shared = secret.agree(hello[theirs..][..32].try_into().unwrap()).unwrap();
    let ([mine, _], master) = handshake_secrets(&shared, &hash.clone().finish());
    let rest = if retry { rest } else { rest.strip_prefix(&[20, 3, 3, 0, 1, 1]).unwrap() };
    let mut opened = rest.to_vec();
    let (head, body) = opened.split_first_chunk_mut::<5>().unwrap();
    let (d, tag) = body.split_last_chunk_mut().unwrap();
    let ([_, server], _) = handshake_secrets(&shared, &hash.clone().finish());
    assert!(RecordKey::new(Suite::Aes128Gcm, server).open(head, d, tag));
    hash.update(&d[..d.len() - 1]);
    let suite = Some(Suite::Aes128Gcm);
    let (mut out, mut wire) = (Sender::new(false), Vec::new());
    out.apply(suite, &Event::WriteKey(Level::Handshake, mine), &mut wire);
    let now = hash.finish();
    out.apply(suite, &Event::Send(Level::Handshake, message(20, |o| o.extend(finished(&mine, &now)))), &mut wire);
    out.apply(suite, &Event::WriteKey(Level::App, app_secrets(&master, &now)[0]), &mut wire);
    out.data(b"by hand", &mut wire);
    s.take(&wire)?;
    assert!(s.done);
    Ok(s.data)
}

#[test]
fn early_data() {
    let good = Ok(b"by hand".to_vec());
    for retry in [false, true] {
        assert_eq!(by_hand(retry, &[]), good);
        assert_eq!(by_hand(retry, &[17, 20, 16000]), good);
        assert_eq!(by_hand(retry, &[16384; 4]), good);
    }
    assert_eq!(by_hand(false, &[16384, 16384, 16384, 16384, 17]), Err(Error::Here(Alert::BAD_RECORD_MAC)));
    assert_eq!(by_hand(true, &[16384, 16384, 16384, 16384, 17]), Err(Error::Here(Alert::UNEXPECTED_MESSAGE)));
}

/// After a HelloRetryRequest the rest of the hello has to stay.
#[test]
fn second_hello() {
    let share = Secret::new().public();
    let second = |f: fn(&mut Hello)| {
        let mut h = Hello::new(&share);
        let mut first = h.clone();
        first.set(ext::KEY_SHARE, Some(shares(&[])));
        let mut s = Handshake::server(&server(), None);
        s.read(Level::Initial, &first.message()).unwrap();
        f(&mut h);
        s.read(Level::Initial, &h.message())
    };
    assert_eq!(second(|_| {}), Ok(()));
    assert_eq!(second(|h| h.suites = vec![0x1303]), Err(Alert::ILLEGAL_PARAMETER));
    assert_eq!(second(|h| h.session = vec![8; 32]), Err(Alert::ILLEGAL_PARAMETER));
    assert_eq!(second(|h| h.set(ext::KEY_SHARE, Some(shares(&[])))), Err(Alert::ILLEGAL_PARAMETER));
    assert_eq!(second(|h| h.set(ext::EARLY_DATA, Some(vec![]))), Err(Alert::ILLEGAL_PARAMETER));
}

/// What a server may answer to a client that has sent its share.
#[test]
fn server_hellos() {
    let share = Secret::new().public();
    // `f` gets the session id to be repeated
    let read = |shares: bool, f: &dyn Fn(&[u8]) -> Vec<Vec<u8>>| {
        let mut h = Handshake::client_with(&client(), None, &[Suite::Aes128Gcm], shares);
        let Some(Event::Send(_, hello)) = h.next_event() else { panic!() };
        f(&hello[39..71]).iter().try_for_each(|m| h.read(Level::Initial, m))
    };
    let r = random();
    let one = |f: &dyn Fn(&[u8]) -> Vec<u8>| read(true, &|s| vec![f(s)]);
    assert_eq!(one(&|s| server_hello(&r, s, 0x1301, Some(&share))), Ok(()));
    assert_eq!(one(&|s| server_hello(&r, &s[1..], 0x1301, Some(&share))), Err(Alert::ILLEGAL_PARAMETER));
    assert_eq!(one(&|s| server_hello(&r, s, 0x1303, Some(&share))), Err(Alert::ILLEGAL_PARAMETER));
    assert_eq!(one(&|s| server_hello(&r, s, 0x1301, Some(&[0; 32]))), Err(Alert::ILLEGAL_PARAMETER));
    assert_eq!(one(&|s| server_hello(&r, s, 0x1301, None)), Err(Alert::DECODE_ERROR));
    // TLS 1.2
    let old = |s: &[u8]| message(2, |o| o.extend([&[3, 3][..], &r, &[32], s, &[0xc0, 0x2b, 0]].concat()));
    assert_eq!(one(&old), Err(Alert::PROTOCOL_VERSION));
    // a share was there, so there is nothing to ask for
    let retry = |s: &[u8]| server_hello(&RETRY, s, 0x1301, None);
    assert_eq!(one(&retry), Err(Alert::ILLEGAL_PARAMETER));
    assert_eq!(read(false, &|s| vec![retry(s)]), Ok(()));
    assert_eq!(read(false, &|s| vec![retry(s), retry(s)]), Err(Alert::UNEXPECTED_MESSAGE));
    assert_eq!(read(false, &|s| vec![retry(s), server_hello(&r, s, 0x1301, Some(&share))]), Ok(()));
    assert_eq!(read(false, &|s| vec![server_hello(&r, s, 0x1301, Some(&share))]), Err(Alert::ILLEGAL_PARAMETER));
}

/// A server that wants another path through the client: a cookie, a certificate asked for, messages that are wrong. `flight` makes the
/// messages after the ServerHello, Finished aside, from the transcript so far.
fn against(c: &Client, flight: &dyn Fn(&mut Vec<u8>)) -> Result<Vec<Event>, Alert> {
    let mut h = Handshake::client_with(c, None, &[Suite::Aes128Gcm], true);
    let Some(Event::Send(_, first)) = h.next_event() else { panic!() };
    let session = &first[39..71];
    let cookie = message(2, |o| {
        o.extend([&[3, 3][..], &RETRY, &[32], session, &[0x13, 1, 0]].concat());
        o.extend(hex("0010002b00020304002c000600040a0b0c0d"));
    });
    h.read(Level::Initial, &cookie)?;
    assert_eq!(h.next_event(), Some(Event::Compat));
    let Some(Event::Send(_, second)) = h.next_event() else { panic!() };
    assert!(second.windows(10).any(|w| w == [0, 44, 0, 6, 0, 4, 10, 11, 12, 13]));
    let at = second.windows(10).position(|w| *w == [0, 51, 0, 38, 0, 36, 0, 29, 0, 32]).unwrap() + 10;
    let secret = Secret::new();
    let hello = server_hello(&random(), session, 0x1301, Some(&secret.public()));
    h.read(Level::Initial, &hello)?;
    let mut m = [&[254, 0, 0, 32][..], &he_hash::sha256(&first), &cookie, &second, &hello].concat();
    let shared = secret.agree(second[at..][..32].try_into().unwrap()).unwrap();
    let ([_, server], _) = handshake_secrets(&shared, &he_hash::sha256(&m));
    let before = m.len();
    flight(&mut m);
    let mac = finished(&server, &he_hash::sha256(&m));
    m.extend(message(kind::FINISHED, |o| o.extend(mac)));
    h.read(Level::Handshake, &m[before..])?;
    assert!(h.is_done());
    Ok(std::iter::from_fn(|| h.next_event()).collect())
}

#[test]
fn server_flights() {
    let id = server().identity.clone();
    let extensions = |x: &str| message(kind::ENCRYPTED_EXTENSIONS, |o| frame::<2>(o, |o| o.extend(hex(x))));
    let certificate = |cert: &[u8], x: &[u8]| {
        message(kind::CERTIFICATE, |o| {
            o.push(0);
            frame::<3>(o, |o| {
                frame::<3>(o, |o| o.extend(cert));
                frame::<2>(o, |o| o.extend(x));
            });
        })
    };
    let verify = |key: &SigningKey, scheme: u16, m: &[u8]| {
        message(kind::CERTIFICATE_VERIFY, |o| {
            put(o, scheme);
            frame::<2>(o, |o| o.extend(crate::der::signature(&key.sign(&to_sign(&he_hash::sha256(m))))));
        })
    };
    let request = message(kind::CERTIFICATE_REQUEST, |o| o.extend(hex("000008000d000400020403")));
    let all = |x: &str, cert: &[u8], key: &SigningKey, scheme: u16, request: &[u8], cert_x: &[u8]| {
        against(&client(), &|m| {
            m.extend(extensions(x));
            m.extend(request);
            m.extend(certificate(cert, cert_x));
            let v = verify(key, scheme, m);
            m.extend(v);
        })
    };
    let (cert, key) = (&id.chain[0][..], &id.key);
    let good = all("", cert, key, 0x0403, &[], &[]).unwrap();
    assert_eq!(good.iter().filter(|e| matches!(e, Event::Send(..))).count(), 1);
    // an empty certificate message for one that is asked for
    let asked = all("", cert, key, 0x0403, &request, &[]).unwrap();
    assert!(asked.iter().any(|e| matches!(e, Event::Send(Level::Handshake, d) if d.starts_with(&[11, 0, 0, 4, 0, 0, 0, 0, 20]))));
    assert_eq!(all("", cert, key, 0x0403, &[&request[..], &request].concat(), &[]), Err(Alert::UNEXPECTED_MESSAGE));
    // server_name, ALPN
    assert!(all("0000000000100005000302", cert, key, 0x0403, &[], &[]).is_err());
    assert!(all("00000000", cert, key, 0x0403, &[], &[]).is_ok());
    assert!(all("0010000b000908687474702f312e31", cert, key, 0x0403, &[], &[]).is_ok());
    assert_eq!(all("001000050003026832", cert, key, 0x0403, &[], &[]), Err(Alert::ILLEGAL_PARAMETER));
    assert_eq!(all("abcd0000", cert, key, 0x0403, &[], &[]), Err(Alert::UNSUPPORTED_EXTENSION));
    assert_eq!(all("00390000", cert, key, 0x0403, &[], &[]), Err(Alert::UNSUPPORTED_EXTENSION));
    assert_eq!(all("002b00020304", cert, key, 0x0403, &[], &[]), Err(Alert::ILLEGAL_PARAMETER));
    // the certificate, its key, its signature
    assert_eq!(all("", cert, key, 0x0403, &[], &[0, 5, 0, 0]), Err(Alert::UNSUPPORTED_EXTENSION));
    assert_eq!(all("", &identity().chain[0], key, 0x0403, &[], &[]), Err(Alert::CERTIFICATE_UNKNOWN));
    assert_eq!(all("", cert, &SigningKey::new(), 0x0403, &[], &[]), Err(Alert::DECRYPT_ERROR));
    assert_eq!(all("", cert, key, 0x0804, &[], &[]), Err(Alert::ILLEGAL_PARAMETER));
    // parts left out
    assert_eq!(against(&client(), &|m| m.extend(extensions(""))), Err(Alert::UNEXPECTED_MESSAGE));
    let no_proof = |m: &mut Vec<u8>| m.extend([extensions(""), certificate(cert, &[])].concat());
    assert_eq!(against(&client(), &no_proof), Err(Alert::UNEXPECTED_MESSAGE));
    let empty = |m: &mut Vec<u8>| m.extend([extensions(""), message(kind::CERTIFICATE, |o| o.extend([0; 4]))].concat());
    assert_eq!(against(&client(), &empty), Err(Alert::DECODE_ERROR));
    // nobody is known: nobody is accepted
    let nobody = Client::default();
    let r = against(&nobody, &|m| {
        m.extend(extensions(""));
        m.extend(certificate(cert, &[]));
    });
    assert_eq!(r, Err(Alert::CERTIFICATE_UNKNOWN));
}

/// Rubbish and damaged messages without protection, where nothing but the parsers stands in the way: any answer will do but a panic.
#[test]
fn noise() {
    let mut rng = Rng(4);
    let hello = Hello::new(&Secret::new().public()).message();
    for i in 0..30_000 {
        let mut m = hello.clone();
        for _ in 0..1 + rng.below(4) {
            let at = rng.below(m.len());
            match rng.below(4) {
                0 => m[at] = rng.next() as u8,
                1 => m[at] = [0, 1, 0x7f, 0xff][rng.below(4)],
                2 => drop(m.drain(at..(at + rng.below(9)).min(m.len()))),
                _ => {
                    let more = rng.bytes(3);
                    m.splice(at..at, more);
                }
            }
            if m.len() < 8 {
                break;
            }
        }
        // a true length, so that the contents are read
        if m.len() >= 4 && i % 8 != 0 {
            let n = (m.len() - 4).to_be_bytes();
            m[..4].copy_from_slice(&[1, n[5], n[6], n[7]]);
        }
        let _ = Handshake::server(&server(), None).read(Level::Initial, &m);
        if i % 10 == 0 && m.len() > 4 {
            m[0] = 2;
            let _ = Handshake::client(&client(), None).read(Level::Initial, &m);
        }
        let len = rng.below(300);
        let _ = Side::server().take(&rng.bytes(len));
        let _ = crate::der::certificate_key(&m);
    }
}
