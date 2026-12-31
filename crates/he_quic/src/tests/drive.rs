//! Both sides on sockets of the loopback address.
use super::*;
use crate::{Plain, Session, Socket};
use std::io::{Read, Write};
use std::net::UdpSocket;
use std::sync::mpsc;

fn listen(lim: Config) -> (Socket<Plain>, mpsc::Receiver<Session>, SocketAddr) {
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let s = Socket::new(UdpSocket::bind("127.0.0.1:0").unwrap(), lim, Some(tls()), None, move || Plain::telling(tx.lock().unwrap().clone())).unwrap();
    let at = s.local_addr().unwrap();
    (s, rx, at)
}

fn caller() -> Socket<Plain> {
    Socket::new(UdpSocket::bind("127.0.0.1:0").unwrap(), Config::default(), None, None, Plain::default).unwrap()
}

#[test]
fn many_streams_and_connections() {
    let (server, news, at) = listen(Config::default());
    let echo = std::thread::spawn(move || {
        for s in news {
            std::thread::spawn(move || {
                while let Ok((out, mut inc)) = s.accept() {
                    let s = s.clone();
                    std::thread::spawn(move || {
                        let mut all = Vec::new();
                        inc.read_to_end(&mut all).unwrap();
                        let mut out = out.map_or_else(|| s.open_uni(), Ok).unwrap();
                        out.write_all(&all).unwrap();
                        out.finish().unwrap();
                    });
                }
            });
        }
    });
    let here = caller();
    std::thread::scope(|scope| {
        for i in 0..4u64 {
            let s = Session(here.connect(&client(), at, Vec::new()));
            scope.spawn(move || {
                s.connected().unwrap();
                std::thread::scope(|scope| {
                    for k in 0..8 {
                        let s = s.clone();
                        scope.spawn(move || {
                            let data = Dice(i * 100 + k + 1).bytes([10, 100_000, 3_000_000, 0][k as usize % 4]);
                            let (mut out, mut inc) = s.open().unwrap();
                            let sent = data.clone();
                            scope.spawn(move || {
                                out.write_all(&sent).unwrap();
                                out.finish().unwrap();
                            });
                            let mut back = Vec::new();
                            inc.read_to_end(&mut back).unwrap();
                            assert!(back == data, "{i} {k}");
                        });
                    }
                });
                let mut out = s.open_uni().unwrap();
                out.write_all(b"one way").unwrap();
                out.finish().unwrap();
                let (none, mut inc) = s.accept().unwrap();
                let mut back = String::new();
                inc.read_to_string(&mut back).unwrap();
                assert!(none.is_none() && back == "one way");
                s.close(7, "done");
            });
        }
    });
    drop(server);
    echo.join().unwrap();
}

#[test]
fn ends_and_datagrams() {
    let (server, news, at) = listen(Config::default());
    let here = caller();
    let c = Session(here.connect(&client(), at, Vec::new()));
    c.connected().unwrap();
    let s = news.recv().unwrap();
    s.send_datagram(b"to the client".to_vec()).unwrap();
    assert_eq!(c.recv_datagram().unwrap(), b"to the client");
    // who waits is woken by the end, on both sides
    let (waits, c2) = (c.clone(), c.clone());
    let t = std::thread::spawn(move || (waits.accept().is_err(), c2.recv_datagram().is_err()));
    let (mut out, mut inc) = c.open().unwrap();
    out.write_all(b"x").unwrap();
    let (_o, mut i) = s.accept().unwrap();
    i.read_exact(&mut [0]).unwrap();
    let r = std::thread::spawn(move || inc.read(&mut [0; 9]).is_err());
    s.close(42, "that is all");
    assert_eq!(c.ended(Duration::from_secs(5)), Some(End::There { app: true, code: 42, reason: "that is all".into() }));
    assert_eq!((t.join().unwrap(), r.join().unwrap()), ((true, true), true));
    assert!(out.write(b"more").is_err());
    // a server that goes away says so
    let c = Session(here.connect(&client(), at, Vec::new()));
    c.connected().unwrap();
    drop(server);
    assert!(matches!(c.ended(Duration::from_secs(5)), Some(End::There { .. })));
}

/// MB/s of one stream that is full in both directions, each way. Run with `--ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn speed() {
    let lim = Config { stream_window: 16 << 20, conn_window: 32 << 20, send_buffer: 8 << 20, mtu: std::env::var("MTU").map_or(1452, |s| s.parse().unwrap()), ..Config::default() };
    let (_server, news, at) = listen(lim);
    let here = Socket::new(UdpSocket::bind("127.0.0.1:0").unwrap(), lim, None, None, Plain::default).unwrap();
    let c = Session(here.connect(&client(), at, Vec::new()));
    c.connected().unwrap();
    let s = news.recv().unwrap();
    let time = Duration::from_secs(3);
    for both in [false, true] {
        let (mut co, mut ci) = c.open().unwrap();
        co.write_all(b"x").unwrap();
        let (so, mut si) = s.accept().unwrap();
        let fill = |mut o: crate::Sender| {
            let (d, t) = (vec![7; 1 << 16], Instant::now());
            while t.elapsed() < time {
                o.write_all(&d).unwrap();
            }
            o.finish().unwrap();
        };
        let drain = |i: &mut crate::Receiver| {
            let (mut d, mut n) = (vec![0; 1 << 18], 0);
            loop {
                match i.read(&mut d).unwrap() {
                    0 => break n,
                    k => n += k,
                }
            }
        };
        let rates: Vec<f64> = std::thread::scope(|scope| {
            scope.spawn(move || fill(co));
            if both {
                scope.spawn(move || fill(so.unwrap()));
            } else {
                so.unwrap().finish().unwrap();
            }
            let t = Instant::now();
            let all = [scope.spawn(|| drain(&mut si)), scope.spawn(|| drain(&mut ci))].map(|h| h.join().unwrap());
            all.iter().map(|n| *n as f64 / 1e6 / t.elapsed().as_secs_f64()).collect()
        });
        let g = c.0.lock();
        println!("both ways {both}: {rates:.0?} MB/s, window {}, rtt {:?}, mtu {}", g.conn.window.size, g.conn.rtt(), g.conn.mtu());
    }
}

/// Many at once and one by one, for both families: the same datagrams come out.
#[test]
fn batches() {
    use crate::socket::Udp;
    for any in ["127.0.0.1:0", "[::1]:0"] {
        let Ok(b) = UdpSocket::bind(any) else { continue };
        b.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (a, b) = (Udp::new(UdpSocket::bind(any).unwrap()), Udp::new(b));
        let (from, to) = (a.socket.local_addr().unwrap(), b.socket.local_addr().unwrap());
        for (n, size) in [(1, 1200), (1200, 1200), (40 * 1452, 1452), (10 * 1000 + 1, 1000), (7 * 1200 + 1199, 1200)] {
            for round in 0..2 {
                let d = Dice(n as u64 + round).bytes(n);
                if round == 0 {
                    a.send(&d, size, to);
                } else {
                    d.chunks(size).for_each(|d| a.send(d, size, to));
                }
                let (mut got, mut buf) = (Vec::new(), vec![0; 1 << 16]);
                while got.len() < n {
                    let (n, one, f) = b.receive(&mut buf).unwrap();
                    assert!(f == from && buf[..n].chunks(one).all(|x| x.len() == size || x.len() == d.len() % size), "{n} by {one}");
                    got.extend_from_slice(&buf[..n]);
                }
                assert!(got == d && !b.more(), "{n} {size}");
            }
        }
    }
}
