use crate::call::{control, data, ppp, proof, IP};
use crate::{packet, Door, Link};
use he_tls::{Client, Identity, Server, SigningKey, Stream};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// The client's side as Windows does it, with its wishes that are refused.
#[test]
fn a_call() {
    let identity = Identity::self_signed(SigningKey::new(), &["localhost"], SystemTime::now(), Duration::from_secs(86400)).unwrap();
    let print = identity.fingerprint();
    let door = Door { server: Arc::new(Server { identity, alpn: vec![] }), user: "me".into(), password: "secret".into() };
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = l.local_addr().unwrap();
    let (mine, here) = (Ipv4Addr::new(10, 77, 1, 2), Ipv4Addr::new(10, 77, 0, 1));
    let t = std::thread::spawn(move || {
        assert!(Link::accept(l.accept().unwrap().0, &door, mine, here).is_err());
        let link = Link::accept(l.accept().unwrap().0, &door, mine, here).unwrap();
        let mut b = [0; 2000];
        while let Ok(n) = link.read(&mut b) {
            b[0] ^= 1;
            link.write(&b[..n]).unwrap();
        }
    });
    for password in ["wrong", "secret"] {
        let mut s = Stream::connect(TcpStream::connect(at).unwrap(), &Client { pins: vec![print], ..Client::default() }).unwrap();
        s.write_all(b"SSTP_DUPLEX_POST /sra_{BA195980-CD49-458b-9E23-C84EE0ADCD75}/ HTTP/1.1\r\nHost: localhost\r\nContent-Length: 18446744073709551615\r\n\r\n").unwrap();
        let mut h = Vec::new();
        while !h.ends_with(b"\r\n\r\n") {
            let mut b = [0];
            s.read_exact(&mut b).unwrap();
            h.push(b[0]);
        }
        assert!(h.starts_with(b"HTTP/1.1 200"));
        s.write_all(&control(1, &[(1, &[0, 1])])).unwrap();
        let (is, m) = packet(&mut s).unwrap();
        assert!(is && m[..2] == [0, 2]);
        let nonce = m[12..44].to_vec();
        let hear = |s: &mut Stream| packet(s).map(|(c, b)| {
            assert!(!c);
            b[2..].to_vec()
        });
        // the options of the server, taken; those of the client, one refused
        let q = hear(&mut s).unwrap();
        assert_eq!(q[..3], [0xc0, 0x21, 1]);
        s.write_all(&ppp(0xc021, 2, q[3], &q[6..])).unwrap();
        s.write_all(&ppp(0xc021, 1, 7, &[1, 4, 5, 0x78, 13, 3, 6])).unwrap();
        assert_eq!(hear(&mut s).unwrap(), [0xc0, 0x21, 4, 7, 0, 7, 13, 3, 6]);
        s.write_all(&ppp(0xc021, 1, 8, &[1, 4, 5, 0x78])).unwrap();
        assert_eq!(hear(&mut s).unwrap()[2..4], [2, 8]);
        s.write_all(&ppp(0xc023, 1, 1, &[&[2], &b"me"[..], &[password.len() as u8], password.as_bytes()].concat())).unwrap();
        if password == "wrong" {
            assert!(hear(&mut s).is_err());
            continue;
        }
        assert_eq!(hear(&mut s).unwrap()[..4], [0xc0, 0x23, 2, 1]);
        let q = hear(&mut s).unwrap();
        assert_eq!(q[6..], [3, 6, 10, 77, 0, 1]);
        s.write_all(&ppp(0x8021, 2, q[3], &q[6..])).unwrap();
        let mut m = control(4, &[(3, &[&[0, 0, 0, 2], &nonce[..], &print, &[0; 32]].concat())]);
        let p = proof(&m);
        m[80..].copy_from_slice(&p);
        s.write_all(&m).unwrap();
        s.write_all(&ppp(0x8021, 1, 1, &[3, 6, 0, 0, 0, 0, 129, 6, 0, 0, 0, 0])).unwrap();
        assert_eq!(hear(&mut s).unwrap()[2..], [4, 1, 0, 10, 129, 6, 0, 0, 0, 0]);
        s.write_all(&ppp(0x8021, 1, 2, &[3, 6, 0, 0, 0, 0])).unwrap();
        assert_eq!(hear(&mut s).unwrap()[2..], [3, 2, 0, 10, 3, 6, 10, 77, 1, 2]);
        s.write_all(&ppp(0x8021, 1, 3, &[3, 6, 10, 77, 1, 2])).unwrap();
        assert_eq!(hear(&mut s).unwrap()[2], 2);
        // IPv6 is refused, an echo answered, a packet goes through
        s.write_all(&ppp(0x8057, 1, 1, &[])).unwrap();
        assert_eq!(hear(&mut s).unwrap()[..3], [0xc0, 0x21, 8]);
        s.write_all(&control(8, &[])).unwrap();
        assert_eq!(packet(&mut s).unwrap().1, [0, 9, 0, 0]);
        s.write_all(&data(IP, &[0x44; 1400])).unwrap();
        let p = hear(&mut s).unwrap();
        assert!(p.len() == 1402 && p[..4] == [0, 0x21, 0x45, 0x44]);
    }
    t.join().unwrap();
}
