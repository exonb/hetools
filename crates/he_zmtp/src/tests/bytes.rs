//! No sockets here: bytes in, bytes out.
use super::*;
use crate::subs::Subs;

fn hex(s: &str) -> Vec<u8> {
    let s: Vec<u8> = s.bytes().filter(|c| !c.is_ascii_whitespace()).collect();
    s.chunks(2).map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 16).unwrap()).collect()
}

fn all(tx: &mut Tx) -> Vec<u8> {
    tx.take().iter().flat_map(|p| p.to_vec()).collect()
}

fn give(rx: &mut Rx, mut b: &[u8]) {
    while !b.is_empty() {
        let s = rx.space();
        let n = s.len().min(b.len());
        s[..n].copy_from_slice(&b[..n]);
        rx.filled(n);
        b = &b[n..];
    }
}

/// Everything `b` makes, given in pieces of `step`.
fn gots(rx: &mut Rx, b: &[u8], step: usize) -> Result<Vec<Got>, Bad> {
    let mut v = Vec::new();
    for c in b.chunks(step) {
        let mut c = c;
        while !c.is_empty() {
            let s = rx.space();
            assert!(!s.is_empty(), "there is always room for more");
            let n = s.len().min(c.len());
            s[..n].copy_from_slice(&c[..n]);
            rx.filled(n);
            c = &c[n..];
            while let Some(g) = rx.next()? {
                v.push(g);
            }
        }
    }
    Ok(v)
}

fn setup() -> Arc<Setup> {
    Arc::new(Setup::default())
}

const GREET: &str = "ff 00 00 00 00 00 00 00 00 7f 03 01 4e554c4c 00000000 00000000 00000000 00000000 00
    00000000 00000000 00000000 00000000 00000000 00000000 00000000 000000";
/// The worked example of 37/ZMTP. (It gives 41 and 28 as sizes of the bodies: its columns count 41 and 28 from the name on.)
const DEALER: &str = "04 29 05 5245414459 0b 536f636b65742d54797065 00000006 4445414c4552 08 4964656e74697479 00000000";
const ROUTER: &str = "04 1c 05 5245414459 0b 536f636b65742d54797065 00000006 524f55544552";

#[test]
fn worked_example() {
    let mut d = Conn::new(Kind::Dealer, setup(), false);
    let g = hex(GREET);
    assert_eq!(g.len(), GREETING);
    assert_eq!(all(&mut d.tx), g);
    // the other side's first part, the rest, its READY
    give(&mut d.rx, &g[..11]);
    assert!(d.step().unwrap().is_none());
    give(&mut d.rx, &g[11..]);
    assert!(d.step().unwrap().is_none());
    assert_eq!(all(&mut d.tx), hex(DEALER));
    give(&mut d.rx, &hex(ROUTER));
    let p = d.step().unwrap().unwrap();
    assert_eq!((p.kind, p.minor, p.identity.len()), (Kind::Router, 1, 0));

    // seen from the ROUTER: it answers when it has been spoken to
    let mut r = Conn::new(Kind::Router, setup(), true);
    all(&mut r.tx);
    give(&mut r.rx, &g);
    assert!(r.step().unwrap().is_none());
    assert_eq!(all(&mut r.tx), b"");
    give(&mut r.rx, &hex(DEALER));
    assert_eq!(r.step().unwrap().unwrap().kind, Kind::Dealer);
    // (we say our identity, empty here, as the grammar lets every peer do)
    assert_eq!(all(&mut r.tx), [&hex("04 29 05 5245414459 0b 536f636b65742d54797065 00000006 524f55544552")[..], &hex("08 4964656e74697479 00000000")].concat());
}

/// Lengths around the change from short to long frames, and commands, byte for byte.
#[test]
fn frames() {
    let mut tx = Tx::new();
    tx.message(&["", "ab"].into());
    assert_eq!(all(&mut tx), hex("01 00 00 02 6162"));
    tx.message(&vec![7u8; 255].into());
    assert_eq!(all(&mut tx)[..2], [0, 255]);
    tx.message(&vec![7u8; 256].into());
    assert_eq!(all(&mut tx)[..9], [2, 0, 0, 0, 0, 0, 0, 1, 0]);
    tx.message(&[vec![7u8; 70_000], vec![]].into());
    assert_eq!(all(&mut tx)[..9], [3, 0, 0, 0, 0, 0, 1, 0x11, 0x70]);
    tx.subscribe(true, b"A");
    tx.subscribe(false, b"A");
    assert_eq!(all(&mut tx), hex("04 0b 09 535542534352494245 41  04 08 06 43414e43454c 41"));
    tx.ping(300, b"xy");
    tx.pong(b"xy");
    assert_eq!(all(&mut tx), hex("04 09 04 50494e47 012c 7879  04 07 04 504f4e47 7879"));
    // as 3.0 does it: messages, and no PING
    tx.minor = 0;
    tx.subscribe(true, b"A");
    tx.subscribe(false, b"A");
    tx.ping(300, b"xy");
    assert_eq!(all(&mut tx), hex("00 02 01 41  00 02 00 41"));
}

/// The same comes out whatever the pieces it comes in; bodies are not copied on the way out.
#[test]
fn any_pieces() {
    let mut tx = Tx::new();
    let big = Part::from((0..3_000_000u32).map(|i| ((i * 7) >> 3) as u8).collect::<Vec<u8>>());
    let m: Message = vec!["a".into(), Part::default(), big.clone(), vec![1; 8192].into(), vec![2; 8191].into()].into();
    tx.message(&m);
    tx.subscribe(true, b"");
    tx.message(&"end".into());
    let out = tx.take();
    assert!(out.iter().any(|p| p.as_ptr() == big.as_ptr()));
    let b: Vec<u8> = out.iter().flat_map(|p| p.to_vec()).collect();
    for step in [997, 8191, 8192, 65_536, 65_537, 1 << 20, 1 << 24] {
        let mut rx = Rx::new(1 << 24);
        let g = gots(&mut rx, &b, step).unwrap();
        assert!(g == [Got::Message(m.clone()), Got::Subscribe("".into()), Got::Message("end".into())], "pieces of {step}");
    }
    let mut rx = Rx::new(1 << 24);
    assert_eq!(gots(&mut rx, &b[b.len() - 17..], 1).unwrap(), [Got::Subscribe("".into()), Got::Message("end".into())]);
}

/// A PING may come between the parts of a message (libzmq does that).
#[test]
fn command_between_parts() {
    let g = gots(&mut Rx::new(1000), &hex("01 01 61  04 07 04 50494e47 0000  04 05 04 4a4f494e  00 01 62"), 1).unwrap();
    assert_eq!(g, [Got::Ping { ttl: 0, context: "".into() }, Got::Message(["a", "b"].into())]);
}

#[test]
fn limits() {
    let most = |b: &str| gots(&mut Rx::new(1000), &hex(b), 1);
    // a claim is refused before anything is set aside for it
    assert_eq!(most("02 7fffffffffffffff"), Err(Bad::Large));
    assert_eq!(most("02 ffffffffffffffff"), Err(Bad::Large));
    assert_eq!(most("06 0000000000010001"), Err(Bad::Large));
    assert_eq!(most(&"01 00".repeat(100)), Err(Bad::Large), "parts without bytes cost as well");
    assert!(most(&"01 00".repeat(14)).is_ok());
    for (b, what) in [("08 00", "reserved"), ("05 00", "a command has no more"), ("80 00", "reserved"), ("04 00", "no name"), ("04 01 00", "no name"), ("04 02 05 41", "a cut name"), ("04 02 01 07", "not a letter"), ("04 05 04 50494e47", "PING without ttl"), ("04 19 04 50494e47 0000 0000000000000000000000000000000000 00", "context too long")] {
        assert!(matches!(most(b), Err(Bad::Broken(_))), "{what}: {b}");
    }
}

// ---------------------------------------------------------------- two connections in memory

struct Two {
    a: Conn,
    b: Conn,
}

/// Both sides to the end of their handshake, `step` bytes at a time; what each says at last.
fn meet(a: Conn, b: Conn, step: usize) -> (Two, [Result<Option<Peer>, Bad>; 2]) {
    let mut t = Two { a, b };
    let mut last = [Ok(None), Ok(None)];
    loop {
        let (x, y) = (all(&mut t.a.tx), all(&mut t.b.tx));
        if x.is_empty() && y.is_empty() {
            return (t, last);
        }
        for (i, (c, d)) in [(&mut t.b, x), (&mut t.a, y)].into_iter().enumerate() {
            for p in d.chunks(step) {
                if last[1 - i].is_ok() {
                    give(&mut c.rx, p);
                    last[1 - i] = c.step();
                }
            }
        }
    }
}

fn conns(k: Kind, l: Kind, s: Setup, t: Setup) -> (Conn, Conn) {
    (Conn::new(k, Arc::new(s), false), Conn::new(l, Arc::new(t), true))
}

/// Every pair of kinds with every mechanism: those that suit get through and exchange messages, the others are told why not.
#[test]
fn every_pair() {
    let named = |mut s: Setup| {
        s.identity = b"me".to_vec();
        s.properties = vec![("X-Color".into(), "blue".into())];
        s
    };
    let mechanisms = [(named(quick()), quick()), (named(plain("secret")), plain_server()), (named(plain_server()), plain("secret")), (named(curve(KEYS[0], KEYS[1])), curve_server()), (named(curve_server()), curve(KEYS[0], KEYS[1]))];
    for (s, t) in mechanisms {
        for k in Kind::ALL {
            for l in Kind::ALL {
                for step in [1, 7, 1000] {
                    let (a, b) = conns(k, l, s.clone(), t.clone());
                    let (mut two, r) = meet(a, b, step);
                    if !k.suits(l) {
                        assert!(r.iter().any(|r| matches!(r, Err(Bad::Type(_)))), "{k:?} {l:?}: {r:?}");
                        assert!(r.iter().all(|r| !matches!(r, Ok(Some(_)))) || !matches!(s.auth, Auth::Null), "{k:?} {l:?}: {r:?}");
                        continue;
                    }
                    let [Ok(Some(pa)), Ok(Some(pb))] = r else { panic!("{k:?} {l:?} {step}: {r:?}") };
                    assert_eq!((pa.kind, pb.kind), (l, k));
                    assert_eq!(pb.identity, if matches!(k, Kind::Req | Kind::Dealer | Kind::Router) { "me" } else { "" });
                    assert!(pb.properties.iter().any(|(n, v)| n == "X-Color" && *v == "blue"));
                    assert_eq!(pb.user, match t.auth {
                        Auth::PlainServer(_) => Some("ann".into()),
                        Auth::CurveServer { .. } => Some(public(KEYS[1])[..].into()),
                        _ => None,
                    });
                    let m: Message = ["x", "", "yz"].into();
                    for (from, to) in [(&mut two.a.tx, &mut two.b.rx), (&mut two.b.tx, &mut two.a.rx)] {
                        from.message(&m);
                        from.subscribe(true, b"t");
                        assert_eq!(gots(to, &all(from), step).unwrap(), [Got::Message(m.clone()), Got::Subscribe("t".into())]);
                    }
                }
            }
        }
    }
}

#[test]
fn who_is_refused() {
    let meet = |s, t| {
        let (a, b) = conns(Kind::Req, Kind::Rep, s, t);
        meet(a, b, 5).1
    };
    let [a, b] = meet(plain("wrong"), plain_server());
    assert_eq!((a.unwrap_err(), b.unwrap_err()), (Bad::Refused("400".into()), Bad::Denied));
    let [a, b] = meet(curve(KEYS[0], [9; 32]), curve_server());
    assert_eq!((a.unwrap_err(), b.unwrap_err()), (Bad::Refused("400".into()), Bad::Denied));
    // a wrong server is not even told who we are
    let [a, b] = meet(curve([9; 32], KEYS[1]), curve_server());
    assert!(a.unwrap().is_none() && b.unwrap_err() == Bad::Denied);
    assert_eq!(meet(curve(KEYS[0], KEYS[1]), curve(KEYS[0], KEYS[1])).map(Result::unwrap_err), [Bad::Role, Bad::Role]);
    assert_eq!(meet(curve_server(), curve_server()).map(Result::unwrap_err), [Bad::Role, Bad::Role]);
    let [a, b] = meet(quick(), plain_server());
    assert_eq!((a.unwrap_err(), b.unwrap_err()), (Bad::Mechanism("PLAIN".into()), Bad::Mechanism("NULL".into())));
    assert_eq!(meet(plain("secret"), plain("secret")).map(Result::unwrap_err), [Bad::Role, Bad::Role]);
    assert_eq!(meet(plain_server(), plain_server()).map(Result::unwrap_err), [Bad::Role, Bad::Role]);
}

/// Versions: anything from 3.0 on is good, what is older is refused at the byte that shows it.
#[test]
fn versions() {
    let at = |b: &[u8]| {
        let mut c = Conn::new(Kind::Pull, setup(), true);
        for (i, x) in b.iter().enumerate() {
            give(&mut c.rx, &[*x]);
            if let Err(e) = c.step() {
                return (i, e);
            }
        }
        (b.len(), Bad::Closed)
    };
    // ZMTP 1.0: an anonymous peer, and one with an identity; HTTP; 2.0
    assert_eq!(at(&hex("01 00")), (0, Bad::NotZmtp));
    assert_eq!(at(b"GET / HTTP/1.1"), (0, Bad::NotZmtp));
    assert_eq!(at(&hex("ff 0000000000000001 00 00")), (9, Bad::NotZmtp));
    assert_eq!(at(&hex("ff 0000000000000001 7f 01 08")), (10, Bad::Old(1)));
    assert_eq!(at(&hex("ff 0000000000000001 7f 02")), (10, Bad::Old(2)));
    // the padding means nothing; a later version is taken as ours
    for (major, minor, ours) in [(3, 0, 0), (3, 1, 1), (3, 9, 1), (4, 0, 1)] {
        let mut g = hex(GREET);
        (g[1], g[8], g[10], g[11]) = (9, 9, major, minor);
        let mut c = Conn::new(Kind::Push, setup(), false);
        give(&mut c.rx, &g);
        give(&mut c.rx, &hex("04 1a 05 5245414459 0b 736f636b65742d54595045 00000004 50554c4c"));
        assert_eq!(c.step().unwrap().unwrap().minor, ours, "{major}.{minor}");
    }
    // two of ours, one of them an old one
    for minor in [0, 1] {
        let (a, b) = (Conn::speaking(Kind::Sub, setup(), false, minor), Conn::new(Kind::Pub, setup(), true));
        let (mut t, r) = meet(a, b, 3);
        assert!(r.iter().all(|r| r.as_ref().unwrap().as_ref().unwrap().minor == minor));
        t.a.tx.subscribe(true, b"x");
        let g = gots(&mut t.b.rx, &all(&mut t.a.tx), 1).unwrap();
        assert_eq!(g, [if minor == 0 { Got::Message(b"\x01x".to_vec().into()) } else { Got::Subscribe("x".into()) }]);
    }
}

/// A whole conversation, as one side hears it: cut anywhere, with any byte changed, repeated or left out, nothing panics, what comes
/// before the damage is right, and no more than the limit is held.
#[test]
fn cut_and_damaged() {
    for (mine, theirs) in [(quick(), quick()), (plain_server(), plain("secret")), (plain("secret"), plain_server())] {
        let (mine, theirs) = (Arc::new(Setup { most: 1000, ..mine }), Arc::new(theirs));
        // record what `theirs` says
        let (mut a, mut b) = (Conn::new(Kind::Router, mine.clone(), true), Conn::new(Kind::Dealer, theirs, false));
        let mut said = Vec::new();
        loop {
            let (x, y) = (all(&mut a.tx), all(&mut b.tx));
            if x.is_empty() && y.is_empty() {
                break;
            }
            give(&mut b.rx, &x);
            b.step().unwrap();
            give(&mut a.rx, &y);
            a.step().unwrap();
            said.extend(y);
        }
        b.tx.message(&["one", "two"].into());
        b.tx.ping(5, b"ctx");
        b.tx.message(&vec![9u8; 300].into());
        said.extend(all(&mut b.tx));

        let hear = |said: &[u8], step: usize| {
            let mut c = Conn::new(Kind::Router, mine.clone(), true);
            let (mut up, mut v) = (false, Vec::new());
            for p in said.chunks(step) {
                give(&mut c.rx, p);
                if !up {
                    match c.step() {
                        Ok(p) => up = p.is_some(),
                        Err(_) => return (v, false),
                    }
                }
                while let Some(g) = up.then(|| c.rx.next().transpose()).flatten() {
                    match g {
                        Ok(g) => v.push(g),
                        Err(_) => return (v, false),
                    }
                }
            }
            (v, true)
        };
        let (whole, good) = hear(&said, 1);
        assert!(good && whole.len() == 3 && hear(&said, usize::MAX).0 == whole);
        for i in 0..said.len() {
            let (v, good) = hear(&said[..i], 1);
            assert!(good && v.len() < 3 && whole.starts_with(&v), "cut at {i}");
            hear(&[&said[..i], &said[i + 1..]].concat(), 1000);
            hear(&[&said[..=i], &said[i..]].concat(), 1000);
            for x in 0..=255 {
                let mut d = said.clone();
                d[i] = x;
                hear(&d, 1000);
            }
        }
    }
}

/// CURVE, whose bytes are others each time: any bit changed after the greeting, in either direction, and nothing from there on is
/// taken for good.
#[test]
fn damaged_curve() {
    let (s, t) = (Arc::new(curve_server()), Arc::new(curve(KEYS[0], KEYS[1])));
    // gives how many bytes were said in the direction that is damaged at `at`, and what was heard
    let talk = |from_client: bool, at: usize| {
        let mut two = [Conn::new(Kind::Dealer, s.clone(), true), Conn::new(Kind::Dealer, t.clone(), false)];
        let (mut up, mut said, mut got) = ([false; 2], 0, Vec::new());
        for turn in 0..40 {
            let i = turn % 2;
            let mut b = all(&mut two[i].tx);
            if (i == 1) == from_client {
                if (said..said + b.len()).contains(&at) {
                    b[at - said] ^= 1 << (at % 8);
                }
                said += b.len();
            }
            let to = &mut two[1 - i];
            give(&mut to.rx, &b);
            if !up[1 - i] {
                match to.step() {
                    Err(_) => return (said, got),
                    Ok(p) => up[1 - i] = p.is_some(),
                }
                if up[1 - i] {
                    to.tx.message(&["one", "", "two"].into());
                    to.tx.subscribe(true, b"x");
                    to.tx.message(&vec![5u8; 300].into());
                }
            }
            while let Some(g) = up[1 - i].then(|| to.rx.next().transpose()).flatten() {
                match g {
                    Ok(g) if (i == 1) == from_client => got.push(g),
                    Ok(_) => {}
                    Err(_) => return (said, got),
                }
            }
        }
        (said, got)
    };
    for from_client in [true, false] {
        let (n, whole) = talk(from_client, usize::MAX);
        assert_eq!(whole, [Got::Message(["one", "", "two"].into()), Got::Subscribe("x".into()), Got::Message(vec![5u8; 300].into())]);
        assert!(n > 700);
        let mut same = 0;
        for at in GREETING..n {
            let got = talk(from_client, at).1;
            assert!(whole.starts_with(&got), "byte {at}");
            same += (got.len() == 3) as u32;
        }
        assert!(same <= 1, "only the flag that calls a sealed frame a command means nothing");
    }

    // the same again, or in the other direction
    let (a, b) = conns(Kind::Dealer, Kind::Dealer, curve(KEYS[0], KEYS[1]), curve_server());
    let (mut t, _) = meet(a, b, 1000);
    t.a.tx.message(&"pay".into());
    let m = all(&mut t.a.tx);
    assert!(!m.windows(3).any(|w| w == b"pay"));
    assert_eq!(gots(&mut t.b.rx, &m, 9), Ok(vec![Got::Message("pay".into())]));
    assert!(matches!(gots(&mut t.b.rx, &m, 9), Err(Bad::Broken(_))));
    // as a command, the way it is specified
    t.a.tx.message(&"pay".into());
    let mut c = all(&mut t.a.tx);
    c[0] = 4;
    assert_eq!(gots(&mut t.b.rx, &c, 9), Ok(vec![Got::Message("pay".into())]));
    assert!(matches!(gots(&mut t.a.rx, &m, 9), Err(Bad::Broken(_))));
    assert!(matches!(gots(&mut t.b.rx, b"\x00\x01x", 9), Err(Bad::Broken(_))), "nothing in clear");
}

#[test]
fn keys_as_text() {
    // the pair of ZeroMQ's own documentation
    let (p, s) = ("Yne@$w-vo<fVvi]a<NY6T1ed:M$fCG*[IaLV{hID", "D:)Q[IlAW!ahhC2ac:9*A}h:p?([4%wOTJ%JR%cs");
    let k = |t| text_to_key(t).unwrap();
    assert_eq!((public(k(s)), key_to_text(&k(p)), key_to_text(&k(s))), (k(p), p.into(), s.into()));
    let bad = ["", "x", &p[1..], &p.replace('@', "\""), &"#".repeat(40), &"\u{e4}".repeat(20)];
    assert!(bad.iter().all(|t| text_to_key(t).is_none()));
}

/// The search against looking at every prefix, over all short words of a small alphabet.
#[test]
fn subscriptions_match() {
    let word = |mut n: u32| {
        let mut w = Vec::new();
        while n > 0 {
            w.push([0u8, 1, 255][(n % 3) as usize]);
            n /= 3;
        }
        w
    };
    let mut x = 1u32;
    for round in 0..300 {
        let mut s = Subs::default();
        let mut v = Vec::new();
        for _ in 0..round % 7 {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            v.push(word((x >> 8) % 243));
            s.add(v.last().unwrap());
        }
        for t in 0..729 {
            let t = word(t);
            assert_eq!(s.matches(&t), v.iter().any(|p| t.starts_with(p)), "{t:?} in {v:?}");
        }
        for p in &v {
            assert!(s.remove(p).is_some());
        }
        assert_eq!((s.bytes(), s.matches(b"")), (0, false));
    }
}
