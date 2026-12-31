//! The published traces.
use super::*;
use kept::named;
use crate::schedule::{app_secrets, expand_label, finished, handshake_secrets, RecordKey};
use he_hash::sha256;

/// The secrets, the Finished messages and every record of both directions.
#[test]
fn rfc8448() {
    let Some(all) = named("rfc8448.txt") else { return };
    let t = |k: &str| all[k].as_str();
    let shared = he_crypt::x25519(&hex32(t("CLIENT_SECRET")), &hex32(t("SERVER_PUBLIC")));
    let mut m = [hex(t("CLIENT_HELLO")), hex(t("SERVER_HELLO"))].concat();
    let ([client, server], master) = handshake_secrets(&shared, &sha256(&m));
    assert_eq!([client, server], [hex32(t("CLIENT_HANDSHAKE")), hex32(t("SERVER_HANDSHAKE"))]);

    let flight = hex(t("SERVER_FLIGHT"));
    let (before, mac) = flight.split_at(flight.len() - 36);
    m.extend(before);
    assert_eq!(mac[4..], finished(&server, &sha256(&m)));
    m.extend(mac);
    assert_eq!(hex(t("CLIENT_FINISHED"))[4..], finished(&client, &sha256(&m)));
    assert_eq!(app_secrets(&master, &sha256(&m)), [hex32(t("CLIENT_APP")), hex32(t("SERVER_APP"))]);

    let suite = Some(Suite::Aes128Gcm);
    let sent = |keys: [&str; 2], messages: [&str; 2], rest: &dyn Fn(&mut Sender, &mut Vec<u8>)| {
        let (mut s, mut wire) = (Sender::new(false), Vec::new());
        for (level, (k, m)) in [Level::Handshake, Level::App].into_iter().zip(keys.into_iter().zip(messages)) {
            s.apply(suite, &Event::WriteKey(level, hex32(k)), &mut wire);
            s.apply(suite, &Event::Send(level, hex(m)), &mut wire);
        }
        rest(&mut s, &mut wire);
        wire
    };
    let end = |s: &mut Sender, wire: &mut Vec<u8>| {
        s.data(&hex(t("DATA")), wire);
        s.alert(Alert::CLOSE_NOTIFY, wire);
    };
    let from_server = sent([t("SERVER_HANDSHAKE"), t("SERVER_APP")], [t("SERVER_FLIGHT"), t("TICKET")], &end);
    assert_eq!(from_server, [t("SERVER_FLIGHT_RECORD"), t("TICKET_RECORD"), t("SERVER_DATA_RECORD"), t("SERVER_CLOSE_RECORD")].map(hex).concat());
    let from_client = sent([t("CLIENT_HANDSHAKE"), t("CLIENT_APP")], [t("CLIENT_FINISHED"), ""], &end);
    assert_eq!(from_client, [t("CLIENT_FINISHED_RECORD"), t("CLIENT_DATA_RECORD"), t("CLIENT_CLOSE_RECORD")].map(hex).concat());

    let mut record = hex(t("CLIENT_FINISHED_RECORD"));
    let (head, body) = record.split_first_chunk_mut::<5>().unwrap();
    let (d, tag) = body.split_last_chunk_mut().unwrap();
    let mut key = RecordKey::new(Suite::Aes128Gcm, client);
    assert!(key.open(head, d, tag));
    assert_eq!(*d, [&hex(t("CLIENT_FINISHED"))[..], &[22]].concat());
}

/// The ClientHello of RFC 8448 is answered.
#[test]
fn hello_of_rfc8448() {
    let Some(all) = named("rfc8448.txt") else { return };
    let t = |k: &str| all[k].as_str();
    let bare = Arc::new(Server { identity: identity(), alpn: vec![] });
    let mut h = Handshake::server(&bare, None);
    assert_eq!(h.read(Level::Initial, &hex(t("CLIENT_HELLO"))), Ok(()));
    assert_eq!(h.info().server_name.as_deref(), Some("server"));
    assert_eq!(h.level(), Level::Handshake);
}

/// RFC 9001, appendices A.1 and A.5
#[test]
fn labels_of_rfc9001() {
    let one = |secret: &str, label: &str, want: &str| {
        let mut o = vec![0; want.len() / 2];
        expand_label(&hex32(secret), label, &[], &mut o);
        assert_eq!(o, hex(want), "{label}");
    };
    let initial = he_crypt::hkdf_extract(&hex("38762cf7f55934b34d179ae6a4c80cadccbb7f0a"), &hex("8394c8f03e515708"));
    let initial: String = initial.iter().map(|b| format!("{b:02x}")).collect();
    let (client, server) =
        ("c00cf151ca5be075ed0ebfb5c80323c42d6b7db67881289af4008f1f6c357aea", "3c199828fd139efd216c155ad844cc81fb82fa8d7446fa7d78be803acdda951b");
    one(&initial, "client in", client);
    one(&initial, "server in", server);
    one(client, "quic key", "1f369613dd76d5467730efcbe3b1a22d");
    one(client, "quic iv", "fa044b2f42a3fd3b46fb255c");
    one(client, "quic hp", "9f50449e04a0e810283a1e9933adedd2");
    let secret = "9ac312a7f877468ebe69422748ad00a15443f18203a07d6060f688f30f21632b";
    one(secret, "quic key", "c6d98ff3441c3fe1b2182094f69caa2ed4b716b65488960a7a984979fb23e1c8");
    one(secret, "quic ku", "1223504755036d556342ee9361d253421a826c9ecdf3c7148684b36b714881f9");
}
