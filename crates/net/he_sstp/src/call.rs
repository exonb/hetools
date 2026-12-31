//! The talk between client and server, without I/O: SSTP's own messages, and PPP within.
use he_crypt::random;
use he_crypt::same;
use he_hash::hmac_sha256;
use std::net::Ipv4Addr;

pub const IP: u16 = 0x0021;
const LCP: u16 = 0xc021;
const PAP: u16 = 0xc023;
const IPCP: u16 = 0x8021;

/// SSTP: kinds of messages
const REQUEST: u16 = 1;
const ACK: u16 = 2;
const CONNECTED: u16 = 4;
const ABORT: u16 = 5;
const DISCONNECT: u16 = 6;
const DISCONNECT_ACK: u16 = 7;
const ECHO: u16 = 8;
const ECHO_REPLY: u16 = 9;
/// SSTP: what is in them
const BINDING: u8 = 3;
const BINDING_WANTED: u8 = 4;

/// PPP: codes
const CONF_REQ: u8 = 1;
const CONF_ACK: u8 = 2;
const CONF_NAK: u8 = 3;
const CONF_REJ: u8 = 4;
const TERM_REQ: u8 = 5;
const TERM_ACK: u8 = 6;
const PROTO_REJ: u8 = 8;
const PPP_ECHO: u8 = 9;
const PPP_ECHO_REPLY: u8 = 10;

pub enum Step {
    /// whole packets to be sent
    Say(Vec<Vec<u8>>),
    /// an IPv4 packet, from this place on
    Packet(usize),
}

pub fn control(kind: u16, attributes: &[(u8, &[u8])]) -> Vec<u8> {
    let n = 8 + attributes.iter().map(|a| 4 + a.1.len()).sum::<usize>();
    let mut o = vec![0x10, 1, (n >> 8) as u8, n as u8];
    o.extend(kind.to_be_bytes());
    o.extend((attributes.len() as u16).to_be_bytes());
    for (id, v) in attributes {
        o.extend([0, *id]);
        o.extend((4 + v.len() as u16).to_be_bytes());
        o.extend(*v);
    }
    o
}

/// A PPP frame in a packet of data.
pub fn data(proto: u16, body: &[u8]) -> Vec<u8> {
    let n = 8 + body.len();
    let mut o = Vec::with_capacity(n);
    o.extend([0x10, 0, (n >> 8) as u8, n as u8, 0xff, 0x03]);
    o.extend(proto.to_be_bytes());
    o.extend(body);
    o
}

pub fn ppp(proto: u16, code: u8, id: u8, body: &[u8]) -> Vec<u8> {
    data(proto, &[&[code, id], &(4 + body.len() as u16).to_be_bytes()[..], body].concat())
}

/// Options: kind, length with these two bytes, value
fn options(mut b: &[u8]) -> Result<Vec<(u8, &[u8])>, String> {
    let mut all = Vec::new();
    while let [k, n, ..] = *b {
        let v = b.get(2..n as usize).ok_or("an option without an end")?;
        all.push((k, v));
        b = &b[n as usize..];
    }
    Ok(all)
}

fn join(all: &[(u8, &[u8])]) -> Vec<u8> {
    all.iter().flat_map(|(k, v)| [&[*k, 2 + v.len() as u8], *v].concat()).collect()
}

/// The proof that this TLS connection and the login belong together. PAP makes no key of its own: it is all zero then.
pub fn proof(message: &[u8]) -> [u8; 32] {
    let key = hmac_sha256(&[0; 32], b"SSTP inner method derived CMK\x20\x00\x01");
    hmac_sha256(&key, message)
}

/// Settling the options of one layer: ours have been accepted, theirs have.
#[derive(Default)]
struct Settled {
    ours: bool,
    theirs: bool,
}

pub struct Call {
    user: String,
    password: String,
    certificate: [u8; 32],
    client: Ipv4Addr,
    here: Ipv4Addr,
    nonce: [u8; 32],
    magic: [u8; 4],
    begun: bool,
    lcp: Settled,
    ipcp: Settled,
    /// the password was right
    known: bool,
    bound: bool,
    id: u8,
}

impl Call {
    pub fn new(user: &str, password: &str, certificate: [u8; 32], client: Ipv4Addr, here: Ipv4Addr) -> Call {
        Call { user: user.into(), password: password.into(), certificate, client, here, nonce: random(), magic: random(), begun: false, lcp: Settled::default(), ipcp: Settled::default(), known: false, bound: false, id: 0 }
    }

    pub fn is_up(&self) -> bool {
        self.known && self.bound && self.ipcp.ours && self.ipcp.theirs
    }

    pub fn take(&mut self, is_control: bool, b: &[u8]) -> Result<Step, String> {
        if is_control {
            return self.word(b).map(Step::Say);
        }
        if !self.begun {
            return Err("data before the call".into());
        }
        let at = if b.starts_with(&[0xff, 0x03]) { 2 } else { 0 };
        // (a protocol may be written in one byte)
        let (proto, at) = match b.get(at..) {
            Some([x, ..]) if x & 1 == 1 => (*x as u16, at + 1),
            Some([x, y, ..]) => (u16::from_be_bytes([*x, *y]), at + 2),
            _ => return Err("a frame without a protocol".into()),
        };
        if proto == IP {
            return Ok(if self.is_up() { Step::Packet(at) } else { Step::Say(vec![]) });
        }
        self.frame(proto, &b[at..]).map(Step::Say)
    }

    fn word(&mut self, b: &[u8]) -> Result<Vec<Vec<u8>>, String> {
        let kind = b.get(..2).map(|k| u16::from_be_bytes([k[0], k[1]])).ok_or("a message without a kind")?;
        match kind {
            REQUEST if !self.begun => {
                self.begun = true;
                // SHA-256 only
                Ok(vec![control(ACK, &[(BINDING_WANTED, &[&[0, 0, 0, 2], &self.nonce[..]].concat())]), self.ask_lcp()])
            }
            CONNECTED => {
                // kind, count | 0, id, length | 0 0 0, hash | nonce | certificate | proof
                let ok = b.len() == 108 && b[5] == BINDING && b[11] == 2 && same(&b[12..44], &self.nonce) && same(&b[44..76], &self.certificate);
                let mut whole = [&[0x10, 1, 0, 112], &b[..b.len().min(76)], &[0; 32][..]].concat();
                whole.truncate(112);
                if !ok || !self.known || !same(&b[76..], &proof(&whole)) {
                    return Err("the client is connected to somebody else".into());
                }
                self.bound = true;
                Ok(vec![])
            }
            ECHO => Ok(vec![control(ECHO_REPLY, &[])]),
            ECHO_REPLY => Ok(vec![]),
            ABORT | DISCONNECT | DISCONNECT_ACK => Err("the client has hung up".into()),
            _ => Err(format!("message {kind} is not expected")),
        }
    }

    fn next(&mut self) -> u8 {
        self.id = self.id.wrapping_add(1);
        self.id
    }

    fn ask_lcp(&mut self) -> Vec<u8> {
        let o = join(&[(3, &PAP.to_be_bytes()), (5, &self.magic)]);
        ppp(LCP, CONF_REQ, self.next(), &o)
    }

    fn ask_ipcp(&mut self) -> Vec<u8> {
        let o = join(&[(3, &self.here.octets())]);
        ppp(IPCP, CONF_REQ, self.next(), &o)
    }

    fn frame(&mut self, proto: u16, b: &[u8]) -> Result<Vec<Vec<u8>>, String> {
        if ![LCP, PAP, IPCP].contains(&proto) {
            return Ok(vec![ppp(LCP, PROTO_REJ, self.next(), &[&proto.to_be_bytes(), &b[..b.len().min(1000)]].concat())]);
        }
        let n = b.get(2..4).map_or(0, |n| u16::from_be_bytes([n[0], n[1]]) as usize);
        let (code, id, body) = (*b.first().ok_or("an empty frame")?, *b.get(1).ok_or("an empty frame")?, b.get(4..n).ok_or("a frame without an end")?);
        match (proto, code) {
            (PAP, 1) if self.lcp.ours && self.lcp.theirs => {
                let text = |b: &[u8]| b.split_first().and_then(|(n, r)| Some((r.get(..*n as usize)?.to_vec(), r[*n as usize..].to_vec())));
                let (user, rest) = text(body).ok_or("no name")?;
                let (password, _) = text(rest.as_slice()).ok_or("no password")?;
                if !(same(&user, self.user.as_bytes()) & same(&password, self.password.as_bytes())) {
                    return Err("the password is wrong".into());
                }
                self.known = true;
                Ok(vec![ppp(PAP, 2, id, &[0]), self.ask_ipcp()])
            }
            (IPCP, _) if !self.known => Ok(vec![]),
            (LCP | IPCP, CONF_REQ) => {
                let all = options(body)?;
                // LCP: size, magic, short protocols, short heads; IPCP: the address
                let strange: Vec<_> = all.iter().filter(|o| if proto == LCP { ![(1, 2), (5, 4), (7, 0), (8, 0)].contains(&(o.0, o.1.len())) } else { (o.0, o.1.len()) != (3, 4) }).copied().collect();
                let wrong = proto == IPCP && all.iter().any(|o| o.0 == 3 && o.1 != self.client.octets()) || proto == IPCP && all.is_empty();
                let (code, body) = match () {
                    _ if !strange.is_empty() => (CONF_REJ, join(&strange)),
                    _ if wrong => (CONF_NAK, join(&[(3, &self.client.octets())])),
                    _ => (CONF_ACK, body.to_vec()),
                };
                if code == CONF_ACK {
                    if proto == LCP { self.lcp.theirs = true } else { self.ipcp.theirs = true }
                }
                Ok(vec![ppp(proto, code, id, &body)])
            }
            (LCP, CONF_ACK) => {
                self.lcp.ours = true;
                Ok(vec![])
            }
            (IPCP, CONF_ACK) => {
                self.ipcp.ours = true;
                Ok(vec![])
            }
            (LCP | IPCP, CONF_NAK | CONF_REJ) => Err("the client does not accept what it has to".into()),
            (LCP, TERM_REQ) => Err("the client has hung up".into()),
            (IPCP, TERM_REQ) => Ok(vec![ppp(IPCP, TERM_ACK, id, &[])]),
            (LCP, PPP_ECHO) => Ok(vec![ppp(LCP, PPP_ECHO_REPLY, id, &[&self.magic, body.get(4..).unwrap_or_default()].concat())]),
            // (who it is, how long it stays, and the like)
            _ => Ok(vec![]),
        }
    }
}
