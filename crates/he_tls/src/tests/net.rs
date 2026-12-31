//! On the loopback address.
use super::*;
use crate::stream::Stream;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::thread;

fn tcp() -> (TcpStream, TcpStream) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
    (c, l.accept().unwrap().0)
}

fn streams() -> (Stream, Stream) {
    let (c, s) = tcp();
    let s = thread::spawn(move || Stream::accept(s, &server()).unwrap());
    (Stream::connect(c, &client()).unwrap(), s.join().unwrap())
}

/// Both directions at once, each side with a thread for each, with new keys in between.
#[test]
fn both_ways_at_once() {
    const N: usize = 5_000_000;
    let (c, s) = streams();
    assert_eq!(s.info().alpn.as_deref(), Some(&b"http/1.1"[..]));
    thread::scope(|t| {
        for (side, seed) in [(c, 5), (s, 6)] {
            let (mut r, mut w) = side.split();
            t.spawn(move || {
                let mut d = Vec::new();
                r.read_to_end(&mut d).unwrap();
                assert!(d == Rng(11 - seed).bytes(N));
            });
            t.spawn(move || {
                let d = Rng(seed).bytes(N);
                for (i, d) in d.chunks(70_001).enumerate() {
                    w.write_all(d).unwrap();
                    if i % 10 == 0 {
                        w.update_key(i % 20 == 0).unwrap();
                    }
                }
                w.close();
                assert_eq!(w.write(b"x").unwrap_err().kind(), ErrorKind::BrokenPipe);
            });
        }
    });
}

#[test]
fn ends() {
    // both halves gone: a regular end
    let (mut c, mut s) = streams();
    s.write_all(b"bye").unwrap();
    drop(s);
    let mut d = Vec::new();
    c.read_to_end(&mut d).unwrap();
    assert_eq!(d, b"bye");
    // cut
    let (mut c, s) = streams();
    s.tcp().shutdown(Shutdown::Both).unwrap();
    assert_eq!(c.read(&mut [0]).unwrap_err().kind(), ErrorKind::UnexpectedEof);
    // a timeout, and on
    let (mut c, mut s) = streams();
    c.tcp().set_read_timeout(Some(Duration::from_millis(20))).unwrap();
    assert!(matches!(c.read(&mut [0]).unwrap_err().kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock));
    s.write_all(b"z").unwrap();
    c.tcp().set_read_timeout(None).unwrap();
    let mut one = [0];
    c.read_exact(&mut one).unwrap();
    assert_eq!(one, *b"z");
    // rubbish: told so, and dead
    let (mut c, mut s) = streams();
    c.tcp().write_all(&[23, 3, 3, 0, 20]).unwrap();
    c.tcp().write_all(&[0; 20]).unwrap();
    assert_eq!(s.read(&mut [0]).unwrap_err().kind(), ErrorKind::InvalidData);
    assert_eq!(s.write(&[0]).unwrap_err().kind(), ErrorKind::BrokenPipe);
    let e = c.read(&mut [0]).unwrap_err();
    assert_eq!(e.get_ref().unwrap().downcast_ref(), Some(&Error::There(Alert::BAD_RECORD_MAC)));
}

#[test]
fn refused() {
    let (c, s) = tcp();
    let s = thread::spawn(move || Stream::accept(s, &server()).err().unwrap());
    let e = Stream::connect(c, &Client { pins: vec![[0; 32]], ..client() }).err().unwrap();
    assert_eq!(e.get_ref().unwrap().downcast_ref(), Some(&Error::Here(Alert::CERTIFICATE_UNKNOWN)));
    assert_eq!(s.join().unwrap().get_ref().unwrap().downcast_ref(), Some(&Error::There(Alert::CERTIFICATE_UNKNOWN)));
    // plain HTTP gets an alert
    let (mut c, s) = tcp();
    let s = thread::spawn(move || Stream::accept(s, &server()).is_err());
    c.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    let mut d = [0; 7];
    c.read_exact(&mut d).unwrap();
    assert_eq!(d, [21, 3, 3, 0, 2, 2, 10]);
    assert!(s.join().unwrap());
}
