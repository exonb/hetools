//! What a socket does with messages: queues, turns, subscriptions, names. Everything here happens under the lock of the socket and
//! never waits; None means "not yet".
use crate::subs::Subs;
use crate::types::{Bad, Fail, Kind, Kind::*, Message, Part, Peer, Setup};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Condvar};

/// What the writer of a connection sends beside messages.
pub(crate) enum Order {
    Subscribe(bool, Part),
    Pong(Part),
}

/// PONGs that wait; more PINGs than that have no answer.
const PONGS: usize = 16;
/// A connection with more orders waiting is stuck: it is cut, and a new one gets the state as it is then.
const ORDERS: usize = 100_000;

#[derive(Default)]
pub(crate) struct Queue {
    pub q: VecDeque<Arc<Message>>,
    pub bytes: usize,
}

impl Queue {
    fn full(&self, high: usize, bytes: usize) -> bool {
        self.q.len() >= high || self.bytes >= bytes && !self.q.is_empty()
    }
    fn push(&mut self, m: Arc<Message>) {
        self.bytes += m.weight();
        self.q.push_back(m);
    }
    pub fn pop(&mut self) -> Option<Arc<Message>> {
        let m = self.q.pop_front()?;
        self.bytes -= m.weight();
        Some(m)
    }
    fn clear(&mut self) {
        *self = Queue::default();
    }
}

/// A living connection of a pipe.
pub(crate) struct Link {
    pub number: u64,
    pub wake: Arc<Condvar>,
    pub orders: VecDeque<Order>,
    pub pongs: usize,
    /// the writer has taken messages that are not written yet
    pub busy: bool,
}

/// The two queues for one peer. One we call keeps them while there is no connection; one that called has what it sent read to the end.
pub(crate) struct Pipe {
    pub name: Part,
    pub out: Queue,
    inn: Queue,
    subs: Subs,
    pub link: Option<Link>,
    calls: bool,
}

/// REQ: what has become of the question.
#[derive(Clone, Copy, PartialEq)]
enum Asked {
    No,
    Of(u64),
    Lost,
}

pub(crate) struct State {
    kind: Kind,
    setup: Arc<Setup>,
    pub pipes: HashMap<u64, Pipe>,
    /// those that can be sent to, and whose turn it is
    ring: Vec<u64>,
    turn: usize,
    /// those with something to read, in turn
    ready: VecDeque<u64>,
    names: HashMap<Vec<u8>, u64>,
    count: u64,
    /// SUB, XSUB: ours. XPUB: those of all peers together
    subs: Subs,
    /// XPUB: what the user has been told, and prefixes for which that is not true any more
    told: BTreeSet<Vec<u8>>,
    news: BTreeSet<Vec<u8>>,
    asked: Asked,
    /// REP: where the answer goes, over which connection, behind what
    owed: Option<(u64, u64, Vec<Part>)>,
    pub dropped: u64,
    /// no more from the user / no more at all
    pub closing: bool,
    pub closed: bool,
}

impl State {
    pub fn new(kind: Kind, setup: Arc<Setup>) -> State {
        // (names given here are not the same after a restart)
        let count = std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), 0) & 0xffff_ffff;
        State {
            kind,
            setup,
            pipes: HashMap::new(),
            ring: Vec::new(),
            turn: 0,
            ready: VecDeque::new(),
            names: HashMap::new(),
            count,
            subs: Subs::default(),
            told: BTreeSet::new(),
            news: BTreeSet::new(),
            asked: Asked::No,
            owed: None,
            dropped: 0,
            closing: false,
            closed: false,
        }
    }

    pub fn number(&mut self) -> u64 {
        self.count += 1;
        self.count
    }

    /// Peers that are gone and have left something to read.
    pub fn left(&self) -> usize {
        self.pipes.values().filter(|p| p.link.is_none() && !p.calls).count()
    }

    // ------------------------------------------------------------ peers come and go

    /// A pipe for a peer we call.
    pub fn call(&mut self) -> Result<u64, Bad> {
        self.pipe(true)
    }

    fn pipe(&mut self, calls: bool) -> Result<u64, Bad> {
        if self.kind == Pair && !self.ring.is_empty() {
            return Err(Bad::Full);
        }
        let n = self.number();
        let name = Part::from([&[0][..], &(n as u32).to_be_bytes()].concat());
        self.names.insert(name.to_vec(), n);
        self.pipes.insert(n, Pipe { name, out: Queue::default(), inn: Queue::default(), subs: Subs::default(), link: None, calls });
        self.ring.push(n);
        Ok(n)
    }

    /// Connection `number` is up; `pipe`: we called. Gives the pipe, and the connection that lost its name to this one.
    pub fn up(&mut self, number: u64, pipe: Option<u64>, peer: &Peer) -> Result<(u64, Option<u64>), Bad> {
        if self.closing && pipe.is_none() || self.closed || pipe.is_some_and(|p| !self.pipes.contains_key(&p)) {
            return Err(Bad::Closed);
        }
        let named = self.kind == Router && !peer.identity.is_empty();
        let other = self.names.get(&peer.identity[..]).copied().filter(|o| named && Some(*o) != pipe);
        let old = match other {
            // (one we call is not given up)
            Some(o) if !self.setup.handover || self.pipes.get(&o).is_some_and(|p| p.calls) => return Err(Bad::Taken),
            Some(o) => {
                let link = self.pipes.get(&o).and_then(|p| p.link.as_ref()).map(|l| l.number);
                self.remove(o);
                link
            }
            None => None,
        };
        let id = pipe.map_or_else(|| self.pipe(false), Ok)?;
        let orders = match self.kind {
            Sub | XSub => self.subs.iter().map(|s| Order::Subscribe(true, s.into())).collect(),
            _ => VecDeque::new(),
        };
        if let Some(p) = self.pipes.get_mut(&id) {
            if named && p.name != peer.identity {
                self.names.remove(&p.name[..]);
                self.names.insert(peer.identity.to_vec(), id);
                p.name = peer.identity.clone();
                p.out.clear();
            }
            p.link = Some(Link { number, wake: Default::default(), orders, pongs: 0, busy: false });
        }
        Ok((id, old))
    }

    /// The pipe, as long as this is its connection.
    pub fn at(&mut self, id: u64, number: u64) -> Option<&mut Pipe> {
        self.pipes.get_mut(&id).filter(|p| p.link.as_ref().is_some_and(|l| l.number == number))
    }

    pub fn down(&mut self, id: u64, number: u64) {
        let kind = self.kind;
        let Some(p) = self.at(id, number) else { return };
        p.link = None;
        let subs = std::mem::take(&mut p.subs);
        let (calls, unread) = (p.calls, !p.inn.q.is_empty());
        if matches!(kind, Req | Rep) {
            p.out.clear();
        }
        if kind == XPub {
            subs.iter().for_each(|s| self.heard(s, false));
        }
        if self.asked == Asked::Of(id) && !unread {
            self.asked = Asked::Lost;
        }
        if !calls {
            self.leave(id);
            if !unread {
                self.pipes.remove(&id);
            }
        }
    }

    /// Nothing can be sent to it any more.
    fn leave(&mut self, id: u64) {
        if let Some(p) = self.pipes.get_mut(&id) {
            p.out.clear();
            if self.names.get(&p.name[..]) == Some(&id) {
                self.names.remove(&p.name[..]);
            }
        }
        if let Some(i) = self.ring.iter().position(|r| *r == id) {
            self.ring.remove(i);
            self.turn -= (self.turn > i) as usize;
        }
    }

    /// Forget a pipe with all that is in it.
    pub fn remove(&mut self, id: u64) {
        if let Some(n) = self.pipes.get(&id).and_then(|p| p.link.as_ref()).map(|l| (l.number, l.wake.clone())) {
            self.down(id, n.0);
            n.1.notify_all();
        }
        self.leave(id);
        self.pipes.remove(&id);
        self.ready.retain(|r| *r != id);
        if self.asked == Asked::Of(id) {
            self.asked = Asked::Lost;
        }
    }

    // ------------------------------------------------------------ from the network

    /// A message has come. Given back: no room yet.
    pub fn arrived(&mut self, id: u64, number: u64, m: Message) -> Result<Option<Message>, Bad> {
        let (kind, closing) = (self.kind, self.closing);
        let (high, bytes) = (self.setup.high_in, self.setup.bytes_in);
        if matches!(kind, Pub | XPub) && m.len() == 1 && matches!(m[0].first(), Some(0 | 1)) {
            let (on, p) = (m[0][0] == 1, m[0].slice(1..m[0].len()));
            return self.subscribed(id, number, on, &p).map(|_| None);
        }
        let wanted = match kind {
            _ if closing => false,
            Pub | Push => false,
            Sub | XSub => self.subs.matches(&m[0]),
            Req => self.asked == Asked::Of(id) && m.len() > 1 && m[0].is_empty(),
            // (an address, a delimiter, and something after it)
            Rep => m.iter().position(|p| p.is_empty()).is_some_and(|i| i + 1 < m.len()),
            _ => true,
        };
        let Some(p) = self.at(id, number) else { return Err(Bad::Closed) };
        if !wanted || kind == Req && !p.inn.q.is_empty() {
            return Ok(None);
        }
        if p.inn.full(high, bytes) {
            if matches!(kind, Sub | XSub) {
                self.dropped += 1;
                return Ok(None);
            }
            return Ok(Some(m));
        }
        if p.inn.q.is_empty() {
            self.ready.push_back(id);
        }
        // (`at` again: `ready` was borrowed in between)
        if let Some(p) = self.pipes.get_mut(&id) {
            p.inn.push(Arc::new(m));
        }
        Ok(None)
    }

    pub fn subscribed(&mut self, id: u64, number: u64, on: bool, prefix: &[u8]) -> Result<(), Bad> {
        if !matches!(self.kind, Pub | XPub) {
            return Ok(());
        }
        let most = self.setup.subscriptions;
        let Some(p) = self.at(id, number) else { return Err(Bad::Closed) };
        let changed = if on { p.subs.add(prefix) } else { p.subs.remove(prefix) == Some(true) };
        if p.subs.bytes() > most {
            return Err(Bad::Large);
        }
        if changed && self.kind == XPub {
            self.heard(prefix, on);
        }
        Ok(())
    }

    /// XPUB: one more, or one less, peer wants this.
    fn heard(&mut self, prefix: &[u8], on: bool) {
        if on {
            self.subs.add(prefix);
        } else {
            self.subs.remove(prefix);
        }
        if self.subs.has(prefix) != self.told.contains(prefix) {
            self.news.insert(prefix.to_vec());
        } else {
            self.news.remove(prefix);
        }
    }

    pub fn pinged(&mut self, id: u64, number: u64, context: Part) {
        if let Some(l) = self.at(id, number).and_then(|p| p.link.as_mut()).filter(|l| l.pongs < PONGS) {
            l.pongs += 1;
            l.orders.push_back(Order::Pong(context));
            l.wake.notify_all();
        }
    }

    // ------------------------------------------------------------ to the user

    pub fn take(&mut self) -> Option<Result<Message, Fail>> {
        match self.kind {
            Pub | Push => return Some(Err(Fail::Kind)),
            _ if self.closing => return Some(Err(Fail::Closed)),
            Rep if self.owed.is_some() => return Some(Err(Fail::Turn)),
            Req if self.asked == Asked::No => return Some(Err(Fail::Turn)),
            Req if self.asked == Asked::Lost => {
                self.asked = Asked::No;
                return Some(Err(Fail::Lost));
            }
            XPub => {
                if let Some(p) = self.news.pop_first() {
                    let on = !self.told.remove(&p);
                    let m = [&[on as u8][..], &p].concat();
                    if on {
                        self.told.insert(p);
                    }
                    return Some(Ok(m.into()));
                }
            }
            _ => {}
        }
        let id = self.ready.pop_front()?;
        let p = self.pipes.get_mut(&id)?;
        let m = p.inn.pop()?;
        let (name, link) = (p.name.clone(), p.link.as_ref().map(|l| l.number));
        if !p.inn.q.is_empty() {
            self.ready.push_back(id);
        } else if link.is_none() && !p.calls {
            self.pipes.remove(&id);
        }
        let mut m = Arc::unwrap_or_clone(m);
        match self.kind {
            Router => m.insert(0, name),
            Req => {
                m.remove(0);
                self.asked = Asked::No;
            }
            Rep => {
                let n = m.iter().position(|p| p.is_empty())?;
                let body = m.split_off(n + 1);
                self.owed = Some((id, link.unwrap_or(0), std::mem::replace(&mut m.0, body)));
            }
            _ => {}
        }
        Some(Ok(m))
    }

    // ------------------------------------------------------------ from the user

    /// `m` is taken out when it goes.
    pub fn send(&mut self, m: &mut Message) -> Option<Result<(), Fail>> {
        if self.closing {
            return Some(Err(Fail::Closed));
        }
        if m.len() < 1 + (self.kind == Router) as usize {
            return Some(Err(Fail::Empty));
        }
        match self.kind {
            Sub | Pull => Some(Err(Fail::Kind)),
            Push | Dealer | Pair => self.next(m).map(|_| Ok(())),
            Req => {
                if matches!(self.asked, Asked::Of(_)) {
                    return Some(Err(Fail::Turn));
                }
                // (so that it is in front only when it goes)
                self.free()?;
                m.insert(0, Part::default());
                let id = self.next(m)?;
                self.asked = Asked::Of(id);
                Some(Ok(()))
            }
            Rep => {
                let Some((id, number, mut all)) = self.owed.take() else { return Some(Err(Fail::Turn)) };
                all.append(m);
                let gone = self.at(id, number).is_none() || !self.queue(id, &Arc::new(Message(all)));
                self.dropped += gone as u64;
                Some(Ok(()))
            }
            Router => {
                let to = self.names.get(&m[0][..]).copied();
                let to = to.filter(|t| !self.setup.immediate || self.pipes.get(t).is_some_and(|p| p.link.is_some()));
                let m = Arc::new(Message(m.split_off(1)));
                let why = match to {
                    None => Fail::Nobody,
                    Some(id) if self.queue(id, &m) => return Some(Ok(())),
                    _ => Fail::Full,
                };
                self.dropped += !self.setup.mandatory as u64;
                Some(if self.setup.mandatory { Err(why) } else { Ok(()) })
            }
            XSub if m.len() == 1 && matches!(m[0].first(), Some(0 | 1)) => {
                self.subscribe(m[0][0] == 1, &m[0].slice(1..m[0].len()));
                Some(Ok(()))
            }
            Pub | XPub | XSub => {
                let m = Arc::new(std::mem::take(m));
                for i in 0..self.ring.len() {
                    let id = self.ring[i];
                    let wants = self.kind == XSub || self.pipes.get(&id).is_some_and(|p| p.subs.matches(&m[0]));
                    if wants && !self.queue(id, &m) {
                        self.dropped += 1;
                    }
                }
                Some(Ok(()))
            }
        }
    }

    /// The place in the ring of the next peer with room.
    fn free(&self) -> Option<usize> {
        let up = self.setup.immediate || self.kind == Req;
        (0..self.ring.len()).map(|i| (self.turn + i) % self.ring.len()).find(|i| {
            self.pipes.get(&self.ring[*i]).is_some_and(|p| (p.link.is_some() || !up) && !p.out.full(self.setup.high_out, self.setup.bytes_out))
        })
    }

    fn next(&mut self, m: &mut Message) -> Option<u64> {
        let i = self.free()?;
        self.turn = (i + 1) % self.ring.len();
        let id = self.ring[i];
        self.queue(id, &Arc::new(std::mem::take(m)));
        Some(id)
    }

    fn queue(&mut self, id: u64, m: &Arc<Message>) -> bool {
        let Some(p) = self.pipes.get_mut(&id).filter(|p| !p.out.full(self.setup.high_out, self.setup.bytes_out)) else { return false };
        p.out.push(m.clone());
        if let Some(l) = &p.link {
            l.wake.notify_all();
        }
        true
    }

    /// SUB, XSUB. False: this one was not there.
    pub fn subscribe(&mut self, on: bool, prefix: &[u8]) -> bool {
        // (peers may keep only one of each)
        let tell = if on { Some(self.subs.add(prefix)) } else { self.subs.remove(prefix) };
        if tell == Some(true) {
            for p in self.pipes.values_mut() {
                if let Some(l) = &mut p.link {
                    l.orders.push_back(Order::Subscribe(on, prefix.into()));
                    l.wake.notify_all();
                }
                if !on {
                    p.inn.q.retain(|m| self.subs.matches(&m[0]));
                    p.inn.bytes = p.inn.q.iter().map(|m| m.weight()).sum();
                }
            }
            if !on {
                self.ready.retain(|r| self.pipes.get(r).is_some_and(|p| !p.inn.q.is_empty()));
                self.pipes.retain(|_, p| p.calls || p.link.is_some() || !p.inn.q.is_empty());
            }
        }
        tell.is_some()
    }

    /// REQ: forget the question; gives the pipe whose connection has to end, so that a late answer is not taken for another's.
    pub fn abandon(&mut self) -> Option<u64> {
        let Asked::Of(id) = std::mem::replace(&mut self.asked, Asked::No) else { return None };
        self.ready.retain(|r| *r != id);
        let p = self.pipes.get_mut(&id)?;
        p.inn.clear();
        let number = p.link.as_ref()?.number;
        // (at once: the next question must not take this way)
        self.down(id, number);
        Some(number)
    }

    pub fn unread(&self) -> usize {
        self.pipes.values().map(|p| p.inn.q.len()).sum::<usize>() + self.news.len()
    }

    /// Messages that have not been written yet; `stuck`: also those just being written, and orders.
    pub fn waiting(&self) -> usize {
        self.pipes.values().map(|p| p.out.q.len() + p.link.as_ref().map_or(0, |l| l.busy as usize + l.orders.len())).sum()
    }

    pub fn stuck(l: &Link) -> bool {
        l.orders.len() > ORDERS
    }
}
