use super::*;
use he_crypt::p256_verify;

const DAY: u64 = 86400;

fn at(s: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(s)
}

fn made(names: &[&str]) -> Identity {
    Identity::self_signed(SigningKey::new(), names, at(1_800_000_000), Duration::from_secs(14 * DAY)).unwrap()
}

#[test]
fn times() {
    for (s, text) in [
        (0, "700101000000Z"),
        (951_782_399, "000228235959Z"),
        (951_782_400, "000229000000Z"),
        (951_868_800, "000301000000Z"),
        (1_709_210_096, "240229123456Z"),
        (1_735_689_599, "241231235959Z"),
        (2_524_607_999, "491231235959Z"),
        (2_524_608_000, "20500101000000Z"),
        (4_107_542_400, "21000301000000Z"),
        (253_402_300_799, "99991231235959Z"),
    ] {
        assert_eq!(time(at(s)).unwrap()[2..], *text.as_bytes(), "{s}");
    }
    assert_eq!(time(at(253_402_300_800)), None);
    // every day has the date after that of the day before
    let mut last = (1970, 1, 1);
    for day in 1..150_000 {
        let t = time(at(day * DAY)).unwrap();
        let n = |a: usize, b: usize| t[t.len() - a..t.len() - b].iter().fold(0, |x, c| 10 * x + (c - b'0') as u64);
        let (y, m, d) = (last.0 + (last.1 == 12 && last.2 == 31) as u64, n(11, 9), n(9, 7));
        let long = [31, 28 + (last.0 % 4 == 0 && (last.0 % 100 != 0 || last.0 % 400 == 0)) as u64, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
        let next = if last.2 < long[last.1 as usize - 1] { (last.1, last.2 + 1) } else { (last.1 % 12 + 1, 1) };
        assert_eq!((m, d), next, "day {day}");
        assert_eq!(n(13, 11), y % 100);
        last = (y, m, d);
    }
}

#[test]
fn self_signed() {
    let id = made(&["example.com", "*.example.com", "127.0.0.1", "::1"]);
    let cert = &id.chain[0];
    assert_eq!(certificate_key(cert), Some(*id.key.public()));
    let mut c = Der::only(cert).unwrap();
    let before = c.0;
    c.expect(SEQUENCE).unwrap();
    let signed = &before[..before.len() - c.0.len()];
    c.expect(SEQUENCE).unwrap();
    let signature = read_signature(&c.expect(BITS).unwrap()[1..]).unwrap();
    assert!(p256_verify(id.key.public(), signed, &signature));
    for part in [&b"*.example.com"[..], &[0x87, 4, 127, 0, 0, 1], b"270115080000Z", b"270129080000Z"] {
        assert!(cert.windows(part.len()).any(|w| w == part));
    }
    for names in [&[][..], &[""], &["a b"], &["a\0"], &["caf\u{e9}"]] {
        assert!(Identity::self_signed(SigningKey::new(), names, at(0), Duration::ZERO).is_err());
    }
    assert!(Identity::self_signed(SigningKey::new(), &["a"], at(0), Duration::MAX).is_err());
    assert_eq!(made(&[&"a".repeat(253)]).chain.len(), 1);
}

#[test]
fn text() {
    let mut id = made(&["localhost"]);
    id.chain.push(vec![1, 2, 3]);
    let (chain, key) = id.to_pem();
    let both = format!("# a comment\r\n{}{}", key.replace('\n', "\r\n"), chain);
    for (c, k) in [(&chain, &key), (&both, &both)] {
        let read = Identity::from_pem(c, k).unwrap();
        assert_eq!((read.chain, read.key.bytes()), (id.chain.clone(), id.key.bytes()));
    }
    let short = item(SEQUENCE, &[&integer(&[1]), &item(OCTETS, &[&id.key.bytes()])]);
    assert!(Identity::from_pem(&chain, &pem("EC PRIVATE KEY", &short)).is_ok());
    let other = made(&["localhost"]).to_pem().1;
    for (c, k) in [
        (&chain[..], &other[..]),
        ("", &key),
        (&chain, ""),
        (&chain, &key[..60]),
        (&chain, &pem("PRIVATE KEY", &short)),
        (&chain, &pem("ENCRYPTED PRIVATE KEY", &short)),
        (&chain, &pem("EC PRIVATE KEY", &short[..20])),
        (&pem("CERTIFICATE", &[0x30, 0]), &key),
    ] {
        assert!(Identity::from_pem(c, k).is_err());
    }
}

/// Every damage to a key or certificate is an error or another value, never a panic.
#[test]
fn damaged() {
    let id = made(&["localhost"]);
    let key = unb64(&id.to_pem().1.lines().filter(|l| !l.starts_with('-')).collect::<String>()).unwrap();
    assert!(pkcs8(&key).is_some());
    for i in 0..key.len() {
        assert!(pkcs8(&key[..i]).is_none());
        for bits in [1, 0x7f, 0x80, 0xff] {
            let mut k = key.clone();
            k[i] ^= bits;
            // the version may be 1 as well
            assert_eq!(pkcs8(&k).is_some(), (i, bits) == (5, 1), "byte {i}");
        }
    }
    let cert = &id.chain[0];
    for i in 0..cert.len() {
        assert_eq!(certificate_key(&cert[..i]), None);
        let mut c = cert.clone();
        c[i] ^= 0x81;
        let _ = certificate_key(&c);
    }
}

/// Signatures: only one form of each number is allowed.
#[test]
fn signatures() {
    let rs = |r: u8, s: u8| std::array::from_fn(|i| [r, 0, s, 0][i / 16] * (i % 16 == 0) as u8);
    for (r, s) in [(0, 1), (1, 0x7f), (0x80, 0xff)] {
        assert_eq!(read_signature(&signature(&rs(r, s))), Some(rs(r, s)));
    }
    let small: [u8; 64] = std::array::from_fn(|i| (i % 32 == 31) as u8 * 5);
    assert_eq!(signature(&small), [0x30, 6, 2, 1, 5, 2, 1, 5]);
    for bad in [
        &[0x30, 7, 2, 2, 0, 5, 2, 1, 5][..],
        &[0x30, 6, 2, 1, 0x85, 2, 1, 5],
        &[0x30, 5, 2, 0, 2, 1, 5],
        &[0x30, 6, 2, 1, 5, 2, 1, 5, 0],
        &[0x30, 8, 2, 1, 5, 2, 1, 5, 5, 0],
        &[0x30, 0x81, 6, 2, 1, 5, 2, 1, 5],
        &[0x30, 0x80, 2, 1, 5, 2, 1, 5, 0, 0],
        &[0x31, 6, 2, 1, 5, 2, 1, 5],
        &[0x30, 3, 2, 1, 5],
        &[],
    ] {
        assert_eq!(read_signature(bad), None, "{bad:x?}");
    }
    let long = item(SEQUENCE, &[&integer(&[1; 33]), &integer(&[1])]);
    assert_eq!(read_signature(&long), None);
}

/// Lengths in all forms, there and back.
#[test]
fn lengths() {
    for n in [0, 1, 127, 128, 255, 256, 65535, 65536] {
        let d = item(OCTETS, &[&vec![7; n]]);
        let mut r = Der(&d);
        assert_eq!(r.item().map(|i| (i.0, i.1.len())), Some((OCTETS, n)));
        assert!(r.0.is_empty());
        assert!(Der(&d[..d.len() - 1]).item().is_none());
    }
    for bad in [&[4, 0x81, 5, 0, 0, 0, 0, 0][..], &[4, 0x82, 0, 200], &[4, 0x85, 0, 0, 0, 0, 1, 7], &[4, 0x84, 255, 255, 255, 255], &[4]] {
        assert!(Der(bad).item().is_none());
    }
}
