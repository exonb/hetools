//! The beginning of a connection, from the first byte until both sides may send messages. No sockets, threads or clock.
use crate::curve::Hand;
use crate::types::{Auth, Bad, Kind, Part, Peer, Setup};
use crate::wire::{reason, split, Rx, Tx, COMMAND};
use std::sync::Arc;

pub const GREETING: usize = 64;

/// The step whose bytes are awaited.
#[derive(Clone, Copy, PartialEq)]
enum Step {
    Greeting,
    /// NULL, and the last of the others for a client
    Ready,
    Hello,
    Welcome,
    Initiate,
    Up,
}

/// A connection. Feed `rx`, call [`Conn::step`], write what `tx` has (also after an error: it may say why); once it is up, `rx` and
/// `tx` are all that is needed and can go separate ways.
pub struct Conn {
    pub rx: Rx,
    pub tx: Tx,
    kind: Kind,
    setup: Arc<Setup>,
    /// we were called: with NULL, the caller speaks first
    called: bool,
    step: Step,
    peer: Option<Peer>,
    user: Option<Part>,
    curve: Option<Box<Hand>>,
}

fn is(b: &[u8], name: &str) -> bool {
    b == name.as_bytes()
}

impl Conn {
    pub fn new(kind: Kind, setup: Arc<Setup>, called: bool) -> Conn {
        Conn::speaking(kind, setup, called, 1)
    }

    pub(crate) fn speaking(kind: Kind, setup: Arc<Setup>, called: bool, minor: u8) -> Conn {
        let mut g = [0u8; GREETING];
        (g[0], g[9], g[10], g[11]) = (0xff, 0x7f, 3, minor);
        let name = setup.auth.name().as_bytes();
        g[12..12 + name.len()].copy_from_slice(name);
        g[32] = setup.auth.serves() as u8;
        let mut tx = Tx::new();
        tx.raw(&g);
        tx.minor = minor;
        let curve = match &setup.auth {
            Auth::Curve { server, secret } => Some(Box::new(Hand::new(*secret, Some(*server)))),
            Auth::CurveServer { secret, .. } => Some(Box::new(Hand::new(*secret, None))),
            _ => None,
        };
        // (no message is taken before the connection is up)
        Conn { rx: Rx::new(0), tx, kind, setup, called, step: Step::Greeting, peer: None, user: None, curve }
    }

    /// Go on with what has come. The peer: the connection is up. None: more bytes are needed.
    pub fn step(&mut self) -> Result<Option<Peer>, Bad> {
        if self.step == Step::Greeting && !self.greeting()? {
            return Ok(None);
        }
        while self.step != Step::Up {
            let Some((flags, body)) = self.rx.frame()? else { return Ok(None) };
            if flags & COMMAND == 0 {
                return Err(Bad::Broken("a message before the connection is ready"));
            }
            let (name, data) = split(&body)?;
            if is(name, "ERROR") {
                return Err(Bad::Refused(reason(data)));
            }
            self.command(name, data)?;
        }
        self.rx.most = self.setup.most;
        Ok(self.peer.clone())
    }

    /// False: not whole yet. What can not become one is refused as early as it can be seen.
    fn greeting(&mut self) -> Result<bool, Bad> {
        let b = self.rx.peek();
        if b.first().is_some_and(|x| *x != 0xff) || b.get(9).is_some_and(|x| *x != 0x7f) {
            return Err(Bad::NotZmtp);
        }
        if let Some(&v) = b.get(10).filter(|v| **v < 3) {
            return Err(Bad::Old(v));
        }
        let Some(g) = b.first_chunk::<GREETING>().copied() else { return Ok(false) };
        self.rx.skip(GREETING);
        let auth = self.setup.auth.clone();
        let mut name = [0u8; 20];
        name[..auth.name().len()].copy_from_slice(auth.name().as_bytes());
        if g[12..32] != name {
            return Err(Bad::Mechanism(String::from_utf8_lossy(&g[12..32]).trim_end_matches('\0').into()));
        }
        // (whatever comes after 3 knows what we know)
        self.tx.minor = self.tx.minor.min(if g[10] == 3 { g[11] } else { 1 });
        // (libzmq never says that it is the server: two clients show by their first command)
        if g[32] == 1 && auth.serves() {
            return Err(Bad::Role);
        }
        self.step = match auth {
            Auth::Null => {
                if !self.called {
                    self.tx.command("READY", &[&self.properties()]);
                }
                Step::Ready
            }
            Auth::Plain { user, password } => {
                let (u, p) = (user.as_bytes(), password.as_bytes());
                self.tx.command("HELLO", &[&[u.len() as u8], u, &[p.len() as u8], p]);
                Step::Welcome
            }
            Auth::Curve { .. } => {
                let d = self.hand()?.hello()?;
                self.tx.command("HELLO", &[&d]);
                Step::Welcome
            }
            Auth::PlainServer(_) | Auth::CurveServer { .. } => Step::Hello,
        };
        Ok(true)
    }

    fn hand(&mut self) -> Result<&mut Hand, Bad> {
        self.curve.as_deref_mut().ok_or(Bad::Role)
    }

    /// CURVE: from now on everything is sealed.
    fn sealed(&mut self) -> Result<Step, Bad> {
        if let Some(h) = self.curve.take() {
            let (inn, out) = h.flows(self.setup.auth.serves())?;
            (self.rx.flow, self.tx.flow) = (Some(inn), Some(out));
        }
        Ok(Step::Up)
    }

    fn command(&mut self, name: &[u8], data: &[u8]) -> Result<(), Bad> {
        let sealed = self.curve.is_some();
        self.step = match self.step {
            Step::Ready if is(name, "READY") => {
                match &mut self.curve {
                    Some(h) => {
                        let d = h.readied(data)?;
                        self.hear(&d)?;
                    }
                    None => self.hear(data)?,
                }
                if self.called && matches!(self.setup.auth, Auth::Null) {
                    self.tx.command("READY", &[&self.properties()]);
                }
                self.sealed()?
            }
            Step::Hello if is(name, "HELLO") && sealed => {
                let d = self.hand()?.greeted(data)?;
                self.tx.command("WELCOME", &[&d]);
                Step::Initiate
            }
            Step::Welcome if is(name, "WELCOME") && sealed => {
                let p = self.properties();
                let d = self.hand()?.welcomed(data, &p)?;
                self.tx.command("INITIATE", &[&d]);
                Step::Ready
            }
            Step::Initiate if is(name, "INITIATE") && sealed => {
                let (key, d) = self.hand()?.initiated(data)?;
                if !matches!(&self.setup.auth, Auth::CurveServer { check, .. } if check(&key)) {
                    return Err(self.refuse("400", Bad::Denied));
                }
                self.user = Some(key[..].into());
                self.hear(&d)?;
                let p = self.properties();
                let d = self.hand()?.ready(&p)?;
                self.tx.command("READY", &[&d]);
                self.sealed()?
            }
            Step::Hello if is(name, "HELLO") => {
                let (user, rest) = text(data)?;
                let (password, rest) = text(rest)?;
                if !rest.is_empty() {
                    return Err(Bad::Broken("HELLO"));
                }
                if !matches!(&self.setup.auth, Auth::PlainServer(f) if f(user, password)) {
                    // (as the authenticators of ZeroMQ say it)
                    return Err(self.refuse("400", Bad::Denied));
                }
                self.user = Some(user.into());
                self.tx.command("WELCOME", &[]);
                Step::Initiate
            }
            Step::Welcome if is(name, "WELCOME") && data.is_empty() => {
                self.tx.command("INITIATE", &[&self.properties()]);
                Step::Ready
            }
            Step::Welcome if is(name, "HELLO") => return Err(Bad::Role),
            Step::Initiate if is(name, "INITIATE") => {
                self.hear(data)?;
                self.tx.command("READY", &[&self.properties()]);
                Step::Up
            }
            _ => return Err(Bad::Broken("another command was expected")),
        };
        Ok(())
    }

    fn refuse(&mut self, why: &str, bad: Bad) -> Bad {
        // (a client of CURVE is not to say it)
        if matches!(self.setup.auth, Auth::Curve { .. }) {
            return bad;
        }
        self.tx.command("ERROR", &[&[why.len() as u8], why.as_bytes()]);
        bad
    }

    fn properties(&self) -> Vec<u8> {
        let mut b = Vec::new();
        let mut put = |k: &str, v: &[u8]| {
            b.push(k.len() as u8);
            b.extend_from_slice(k.as_bytes());
            b.extend((v.len() as u32).to_be_bytes());
            b.extend_from_slice(v);
        };
        put("Socket-Type", self.kind.name().as_bytes());
        if matches!(self.kind, Kind::Req | Kind::Dealer | Kind::Router) {
            put("Identity", &self.setup.identity);
        }
        self.setup.properties.iter().for_each(|(k, v)| put(k, v));
        b
    }

    /// The other side's properties.
    fn hear(&mut self, mut d: &[u8]) -> Result<(), Bad> {
        let bad = Bad::Broken("properties");
        let mut properties: Vec<(String, Part)> = Vec::new();
        while !d.is_empty() {
            let (name, rest) = text(d)?;
            let (n, rest) = rest.split_first_chunk::<4>().ok_or(bad.clone())?;
            let (value, rest) = rest.split_at_checked(u32::from_be_bytes(*n) as usize).ok_or(bad.clone())?;
            if name.is_empty() || !name.iter().all(|c| c.is_ascii_alphanumeric() || b"-_.+".contains(c)) {
                return Err(bad);
            }
            properties.push((String::from_utf8_lossy(name).into(), value.into()));
            d = rest;
        }
        let find = |k: &str| properties.iter().find(|p| p.0.eq_ignore_ascii_case(k)).map(|p| p.1.clone()).unwrap_or_default();
        let (kind, identity) = (find("Socket-Type"), find("Identity"));
        let Some(kind) = Kind::of(&kind).filter(|k| self.kind.suits(*k)) else {
            let t = String::from_utf8_lossy(&kind[..kind.len().min(20)]).into();
            return Err(self.refuse("Invalid socket type", Bad::Type(t)));
        };
        if self.kind == Kind::Router && (identity.len() > 255 || identity.first() == Some(&0)) {
            return Err(self.refuse("Invalid identity", Bad::Broken("identity")));
        }
        self.peer = Some(Peer { kind, identity, minor: self.tx.minor, user: self.user.take(), properties });
        Ok(())
    }
}

/// Bytes with their length (one byte) before them, and the rest.
fn text(d: &[u8]) -> Result<(&[u8], &[u8]), Bad> {
    d.split_first().and_then(|(n, d)| d.split_at_checked(*n as usize)).ok_or(Bad::Broken("a text is cut"))
}
