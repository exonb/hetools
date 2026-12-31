//! The handshake as QUIC uses it.
use super::*;

type Keys = Vec<(Level, [u8; 32])>;

fn drive(h: &mut Handshake) -> (Vec<(Level, Vec<u8>)>, Keys, Keys, bool) {
    let mut o = (Vec::new(), Vec::new(), Vec::new(), false);
    while let Some(e) = h.next_event() {
        match e {
            Event::Send(l, d) => o.0.push((l, d)),
            Event::ReadKey(l, s) => o.1.push((l, s)),
            Event::WriteKey(l, s) => o.2.push((l, s)),
            Event::Done => o.3 = true,
            Event::Compat | Event::KeyUpdate { .. } => panic!("not with QUIC: {e:?}"),
        }
    }
    o
}

#[test]
fn levels_and_secrets() {
    for shares in [true, false] {
        let mut c = Handshake::client_with(&client(), Some(b"from client".to_vec()), &Suite::ALL, shares);
        let mut s = Handshake::server(&server(), Some(b"from server".to_vec()));
        let mut keys: [(Keys, Keys, bool); 2] = Default::default();
        loop {
            let mut quiet = true;
            for (i, keys) in keys.iter_mut().enumerate() {
                let (from, to) = if i == 0 { (&mut c, &mut s) } else { (&mut s, &mut c) };
                let (sent, read, write, done) = drive(from);
                keys.0.extend(read);
                keys.1.extend(write);
                keys.2 |= done;
                for (level, d) in sent {
                    quiet = false;
                    d.chunks(7).for_each(|d| to.read(level, d).unwrap());
                }
            }
            if quiet {
                break;
            }
        }
        let [c_keys, s_keys] = keys;
        assert!(c_keys.2 && s_keys.2);
        assert_eq!(c_keys.0, s_keys.1);
        assert_eq!(c_keys.1, s_keys.0);
        assert_eq!(c_keys.0.iter().map(|k| k.0).collect::<Vec<_>>(), [Level::Handshake, Level::App]);
        assert_eq!(s.info().quic.as_deref(), Some(&b"from client"[..]));
        assert_eq!(c.info().quic.as_deref(), Some(&b"from server"[..]));
        // QUIC has its own way to new keys, and its server takes nothing more
        assert_eq!(c.read(Level::App, &[24, 0, 0, 1, 0]), Err(Alert::UNEXPECTED_MESSAGE));
        assert_eq!(s.read(Level::App, &[24, 0, 0, 1, 0]), Err(Alert::UNEXPECTED_MESSAGE));
    }
}

#[test]
fn what_quic_forbids() {
    let answer = |f: fn(&mut Hello)| {
        let mut h = Hello::new(&he_crypt::Secret::new().public());
        h.session.clear();
        h.set(ext::QUIC, Some(vec![1]));
        f(&mut h);
        Handshake::server(&server(), Some(vec![])).read(Level::Initial, &h.message())
    };
    assert_eq!(answer(|_| {}), Ok(()));
    assert_eq!(answer(|h| h.set(ext::QUIC, None)), Err(Alert::MISSING_EXTENSION));
    assert_eq!(answer(|h| h.set(ext::ALPN, None)), Err(Alert::NO_APPLICATION_PROTOCOL));
    assert_eq!(answer(|h| h.session = vec![1; 32]), Err(Alert::ILLEGAL_PARAMETER));
    // a wrong level
    let mut s = Handshake::server(&server(), Some(vec![]));
    assert_eq!(s.read(Level::Handshake, &[1]), Err(Alert::UNEXPECTED_MESSAGE));
}

/// The ClientHello of RFC 9001, appendix A.2, is answered.
#[test]
fn hello_of_rfc9001() {
    let Some(t) = kept::named("rfc9001.txt") else { return };
    let s = Arc::new(Server { identity: identity(), alpn: vec![b"alpn".to_vec()] });
    let mut h = Handshake::server(&s, Some(vec![]));
    assert_eq!(h.read(Level::Initial, &hex(&t["HELLO"])), Ok(()));
    let info = h.info();
    assert_eq!((info.server_name.as_deref(), info.alpn.as_deref()), (Some("example.com"), Some(&b"alpn"[..])));
    assert_eq!(info.quic.as_ref().map(Vec::len), Some(50));
}
