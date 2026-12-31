//! Against libzmq, by way of pyzmq: run with `--ignored` where `python -c "import zmq"` works.
use super::*;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};

struct Python {
    child: Child,
    to: ChildStdin,
    from: Receiver<String>,
}

impl Python {
    fn new() -> Python {
        let mut child = Command::new("python").args(["-c", include_str!("peer.py")]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().expect("python");
        let (to, out) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        let (tx, from) = channel();
        std::thread::spawn(move || BufReader::new(out).lines().map_while(Result::ok).try_for_each(|l| tx.send(l)));
        Python { child, to, from }
    }
    fn say(&mut self, l: &str) {
        writeln!(self.to, "{l}").unwrap();
    }
    fn hear(&self) -> String {
        self.from.recv_timeout(Duration::from_secs(20)).expect("python has something to say")
    }
}

impl Drop for Python {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn messages() -> Vec<Message> {
    let sizes = [0, 1, 255, 256, 8191, 8192, 65535, 65536, 1_000_000usize];
    let body = |n: usize| (0..(n / 251 + 1) * 251).map(|i| (i % 251) as u8).collect::<Vec<u8>>();
    let mut v: Vec<Message> = sizes.iter().map(|n| [Part::from(format!("t{n}")), Part::default(), body(*n).into()].into()).collect();
    v.push("t".into());
    v.push(["t", ""].into());
    v.extend((0..500).map(|i| Message::from(format!("t{i}"))));
    v
}

fn talk(py: &mut Python, theirs: Kind, ours: Kind, setup: Setup, mechanism: &str, they_bind: bool, keys: &str) {
    let lost = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let l = lost.clone();
    let on_event: OnEvent = Arc::new(move |e| {
        println!("  {e:?}");
        if matches!(e, Event::Down { why: Bad::Silent, .. } | Event::Failed { .. } | Event::Refused { .. }) {
            println!("{e:?}");
            l.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    });
    let s = Socket::new(ours, Setup { identity: b"rs".to_vec(), linger: Duration::from_secs(10), beat: ms(30), on_event: Some(on_event), ..setup }).unwrap();
    if ours == Kind::Sub {
        s.subscribe("t").unwrap();
    }
    let case = format!("{} {} {mechanism}", theirs.name(), ours.name());
    println!("{case}, they bind: {they_bind}");
    if they_bind {
        py.say(&format!("{case} bind - {keys}"));
        let l = py.hear();
        s.connect(l.strip_prefix("at ").expect(&case)).unwrap();
    } else {
        py.say(&format!("{case} connect {} {keys}", s.bind("tcp://127.0.0.1:*").unwrap()));
    }
    let silent = || lost.load(std::sync::atomic::Ordering::SeqCst);
    let all = messages();
    let front: Vec<Part> = if theirs == Kind::Rep && ours == Kind::Dealer || theirs == Kind::Router && ours == Kind::Dealer { vec![Part::default()] } else { vec![] };
    let send = || all.iter().for_each(|m| s.send(front.iter().chain(&m.0).cloned().collect::<Message>(), LONG).unwrap());
    let recv = || {
        for (i, m) in all.iter().enumerate() {
            let mut g = s.recv(LONG).unwrap_or_else(|e| panic!("{case} {i}: {e}"));
            while g == "tsync".into() {
                g = s.recv(LONG).unwrap();
            }
            assert!(g[..] == [&front[..], &m[..]].concat()[..], "{case} {i}: {g:?}");
        }
    };
    match ours {
        Kind::Req => all.iter().enumerate().for_each(|(i, m)| {
            s.send(m.clone(), LONG).unwrap();
            assert!(s.recv(LONG).unwrap_or_else(|e| panic!("{case} {i}: {e}")) == *m, "{case} {i}");
        }),
        Kind::Rep => all.iter().for_each(|m| {
            let g = s.recv(LONG).unwrap();
            assert!(g == *m, "{case}");
            s.send(g, LONG).unwrap();
        }),
        Kind::Router => all.iter().for_each(|m| {
            let g = s.recv(LONG).unwrap();
            assert!(g[0] == "py" && g.ends_with(m), "{case}: {g:?}");
            s.send(g, LONG).unwrap();
        }),
        Kind::Pub => {
            while py.from.try_recv().map(|l| assert_eq!(l, "synced")).is_err() {
                s.send("tsync", LONG).unwrap();
                std::thread::sleep(Duration::from_millis(5));
            }
            s.send("unwanted", LONG).unwrap();
            send();
        }
        Kind::XPub => {
            assert_eq!(s.recv(LONG).unwrap(), b"\x01t".to_vec().into());
            s.send("unwanted", LONG).unwrap();
            send();
            assert_eq!(s.recv(LONG).unwrap(), b"\x00t".to_vec().into());
        }
        Kind::Sub => {
            assert_eq!(s.recv(LONG).unwrap(), "tsync".into());
            py.say("go");
            recv();
        }
        Kind::XSub => {
            s.send(b"\x01t".to_vec(), LONG).unwrap();
            recv();
            s.send(b"\x00t".to_vec(), LONG).unwrap();
        }
        Kind::Push => send(),
        Kind::Pull => recv(),
        Kind::Dealer | Kind::Pair => {
            send();
            recv();
        }
    }
    if ours == Kind::Push {
        assert_eq!(s.close(LONG), 0, "{case}");
    }
    py.say("bye");
    assert_eq!(py.hear(), "ok", "{case}");
    assert!(!silent(), "{case}");
}

/// Every kind against every kind it suits, each side binding once, with each mechanism.
#[test]
#[ignore = "needs python with pyzmq"]
fn with_libzmq() {
    let mut py = Python::new();
    let mut n = 0;
    for theirs in Kind::ALL {
        for ours in Kind::ALL.into_iter().filter(|k| k.suits(theirs)) {
            // (two ROUTERs have to know each other's names beforehand; PUB does not tell when XSUB has subscribed)
            if (theirs, ours) == (Kind::Router, Kind::Router) || matches!((theirs, ours), (Kind::Pub, Kind::XSub) | (Kind::XSub, Kind::Pub) | (Kind::XPub, Kind::Sub) | (Kind::Sub, Kind::XPub)) {
                continue;
            }
            for they_bind in [true, false] {
                talk(&mut py, theirs, ours, quick(), "null", they_bind, "");
                n += 1;
                // (a REQ of libzmq 4.3.5 that has let somebody in by name ends the connection at the first answer, also with its own REP)
                if (theirs, they_bind) != (Kind::Req, true) {
                    talk(&mut py, theirs, ours, if they_bind { plain("secret") } else { plain_server() }, "plain", they_bind, "");
                    let c = if they_bind { curve(KEYS[1], KEYS[0]) } else { curve_server() };
                    // (they have the key that `curve_server` lets in, whichever side they are)
                    let text = |k| key_to_text(&k);
                    let keys = format!("{} {} {}", text(public(KEYS[1])), text(KEYS[1]), text(public(KEYS[0])));
                    talk(&mut py, theirs, ours, c, "curve", they_bind, &keys);
                    n += 2;
                }
            }
        }
    }
    assert_eq!(n, 6 * 16 - 4);
}

/// Ours sends and closes at once: everything arrives there.
#[test]
#[ignore = "needs python with pyzmq"]
fn we_close_at_once() {
    let mut py = Python::new();
    for i in 0..60 {
        for (setup, mechanism) in [(quick(), "null"), (plain("secret"), "plain")] {
            talk(&mut py, Kind::Pull, Kind::Push, setup, mechanism, i % 2 == 0 || mechanism == "plain", "");
        }
    }
}
