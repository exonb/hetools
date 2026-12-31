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
