//! The examples of RFC 9000, appendix A, and RFC 9001, appendix A.
use super::*;
use crate::coding::{put, take};
use crate::keys::*;
use crate::packet::*;
use he_tls::Suite;

const ID: &str = "8394c8f03e515708";

#[test]
fn integers() {
    for (bytes, v) in [("c2197c5eff14e88c", 151_288_809_941_952_652), ("9d7f3e7d", 494_878_333), ("7bbd", 15_293), ("25", 37), ("4025", 37)] {
        let b = hex(bytes);
        assert_eq!(take(&mut &b[..]), Some(v));
        assert!((0..b.len()).all(|n| take(&mut &b[..n]).is_none()));
        let mut o = Vec::new();
        put(&mut o, v);
        assert!(o == b || bytes == "4025");
    }
}

#[test]
fn packet_numbers() {
    assert_eq!((number_len(0xac5c02, Some(0xabe8b3)), number_len(0xace8fe, Some(0xabe8b3))), (2, 3));
    assert_eq!(whole_number(0xa82f30ea + 1, 0x9b32, 2), 0xa82f9b32);
    // whatever was seen before within the window tells the number
    let mut d = Dice(5);
    for _ in 0..20_000 {
        let pn = d.next() >> (2 + d.below(60));
        let acked = (d.below(4) > 0).then(|| pn.saturating_sub(1 + d.below(1 << 20) as u64));
        let len = number_len(pn, acked);
        let low = pn & ((1 << (8 * len)) - 1);
        if pn < 1 << 30 || acked.is_some_and(|a| pn - a < 1 << 30) {
            let seen = acked.unwrap_or(0) + d.below((pn - acked.unwrap_or(0)) as usize + 1) as u64;
            assert_eq!(whole_number(seen, low, len), pn);
        }
    }
}

#[test]
fn client_initial() {
    let Some(t) = kept::named("rfc9001.txt") else { return };
    let hello = hex(&t["HELLO_FRAME"]);
    let [keys, _] = Keys::initial(&hex(ID));
    let mut o = Vec::new();
    let draft = put_long(&mut o, Kind::Initial, &hex(ID), &[], &[], 2, 4);
    o.extend(&hello);
    let end = 22 + 1162 + 16;
    o.resize(end, 0);
    draft.seal(&mut o, end, &keys);
    // header and sample, the end with the tag
    assert_eq!(o[..38], hex("c000000001088394c8f03e5157080000449e7b9aec34d1b1c98dd7689fb8ec11d242b123dc9b"));
    assert_eq!(o[1184..], hex("e221af44860018ab0856972e194cd934"));
    let p = long(&o).unwrap();
    assert_eq!((p.kind, &*p.dcid, p.pn, p.end), (Kind::Initial, &hex(ID)[..], 18, end));
    let h = unmask(&mut o, 18, &keys, 0).unwrap();
    assert_eq!((h.pn, h.body, h.first), (2, 22, 0xc3));
    let (head, body) = o.split_at_mut(22);
    assert!(keys.open(2, head, body));
    assert_eq!(body[..245], hello);
}

#[test]
fn server_initial() {
    let [_, keys] = Keys::initial(&hex(ID));
    let Some(t) = kept::named("rfc9001.txt") else { return };
    let payload = hex(&t["SERVER_PAYLOAD"]);
    let mut o = Vec::new();
    let draft = put_long(&mut o, Kind::Initial, &[], &hex("f067a5502a4262b5"), &[], 1, 2);
    o.extend(payload);
    let end = o.len() + 16;
    o.resize(end, 0);
    draft.seal(&mut o, end, &keys);
    assert_eq!(o, hex(&t["SERVER_PACKET"]));
}

#[test]
fn retry_packet() {
    let o = retry(&[], &hex("f067a5502a4262b5"), b"token", &hex(ID));
    assert_eq!(o, hex("ff000000010008f067a5502a4262b5746f6b656e04a265ba2eff4d829058fb3f0f2496ba"));
    let p = long(&o).unwrap();
    assert_eq!((p.kind, p.token), (Kind::Retry, &b"token"[..]));
}

#[test]
fn chacha_short_packet() {
    let secret = hex("9ac312a7f877468ebe69422748ad00a15443f18203a07d6060f688f30f21632b").try_into().unwrap();
    let keys = Keys::new(Suite::ChaCha20Poly1305, secret);
    let mut o = Vec::new();
    let draft = put_short(&mut o, &[], false, 654_360_564, 3);
    o.push(1);
    draft.fill(&mut o);
    o.resize(21, 0);
    draft.seal(&mut o, 21, &keys);
    assert_eq!(o, hex("4cfe4189655e5cd55c41f69080575d7999c25a5bfb"));
    let h = unmask(&mut o, 1, &keys, 654_360_000).unwrap();
    assert_eq!((h.pn, h.body), (654_360_564, 4));
}
