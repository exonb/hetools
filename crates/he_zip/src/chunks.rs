//! Input of gzip members that state their size (BGZF, he_zip's own), inflated in parallel on the process's pool and handed out in
//! input order. A source task reads raw members (one at a time, when a place among the chunks in flight is free), an inflate task
//! per chunk inflates them into one buffer and runs the caller's `look` after every member (on bytes still in that core's cache),
//! an ordering stage queues the chunks for the reader.
use crate::backend::bad;
use crate::member::{self, Sized};
use he_par::{Budget, Grant, Group, Ordered, LOW, ORDER, SOURCE};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::ops::{Deref, DerefMut};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// room after a chunk's bytes (a caller may append the head of the next chunk: a record that crosses)
const SLACK: usize = 1 << 16;
/// inflated bytes of a chunk when the caller gives none
const DEFAULT_BYTES: usize = 8 << 20;

/// A run of whole members, inflated, numbered in input order (`seq`), with what the caller's `look` found in it. Dropping it frees
/// its place among the chunks in flight (the input reads on) and gives its buffer back.
pub struct Chunk<T> {
    pub seq: u64,
    pub look: T,
    buf: Vec<u8>,
    sh: Arc<Shared>,
    _grants: Vec<Grant>,
}

/// The chunks of one input in order; an iterator (it runs the pool's tasks while it waits).
pub struct Chunks<T> {
    group: Group,
    q: Arc<Mutex<VecDeque<io::Result<Chunk<T>>>>>,
    sh: Arc<Shared>,
}

/// A BGZF file (BAM, bgzip) or a gzip file written by he_zip, in chunks of about 8 MiB inflated.
pub fn chunks(path: impl AsRef<Path>) -> io::Result<Chunks<()>> {
    chunks_with(path, 0, |_: &mut (), _: &[u8], _: bool| ())
}

/// `chunks` with the inflated bytes of a chunk (about; 0 = the default) and a `look` at every chunk while it is inflated: after
/// each member, on the thread that inflated it, with the chunk's bytes so far (the newest still in that core's cache), whether
/// they are all of it, and what the looks before made of them (`T::default()` at first). The chunk hands out the last state.
pub fn chunks_with<T: Default + Send + 'static>(path: impl AsRef<Path>, bytes: usize, look: impl Fn(&mut T, &[u8], bool) + Send + Sync + 'static) -> io::Result<Chunks<T>> {
    let p = path.as_ref();
    let f = File::open(p).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", p.display())))?;
    let pool = he_par::global();
    let (group, q) = (pool.group(), Queue::default());
    let sh = start(f, bytes, 2 * pool.width() + 2, true, Arc::new(look), &group, Sink::Queue(q.clone()));
    Ok(Chunks { group, q, sh })
}

/// `chunks_with` pushed instead of pulled, for pipelines on the pool: `on` gets every chunk in order (as a serial stage of
/// `group`: it must not block), then `Ok(None)` at the end of the input, or an error that ends it. The input is over when
/// `group` is idle.
pub fn chunks_to<T: Default + Send + 'static>(
    path: impl AsRef<Path>,
    bytes: usize,
    look: impl Fn(&mut T, &[u8], bool) + Send + Sync + 'static,
    group: &Group,
    on: impl Fn(io::Result<Option<Chunk<T>>>) + Send + Sync + 'static,
) -> io::Result<()> {
    let p = path.as_ref();
    let f = File::open(p).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", p.display())))?;
    start(f, bytes, 2 * group.pool().width() + 2, true, Arc::new(look), group, Sink::On(Arc::new(on)));
    Ok(())
}

struct Shared {
    stop: AtomicBool,
    spare: Mutex<Vec<Vec<u8>>>,
    keep: usize,
    bytes: usize,
}

type Look<T> = Arc<dyn Fn(&mut T, &[u8], bool) + Send + Sync>;
type Queue<T> = Arc<Mutex<VecDeque<io::Result<Chunk<T>>>>>;
type On<T> = Arc<dyn Fn(io::Result<Option<Chunk<T>>>) + Send + Sync>;

/// where the chunks go: a reader's queue, or a callback
enum Sink<T> {
    Queue(Queue<T>),
    On(On<T>),
}

struct Src<R> {
    r: BufReader<R>,
    idx: u64,
    /// BGZF members seen, the last one the end-of-file marker; whether a BGZF input must end with it (BAM)
    bgzf: bool,
    last_eof: bool,
    need_eof: bool,
}

enum Msg<T> {
    Data(Vec<u8>, T, Vec<Grant>),
    End(Option<io::Error>),
}

struct Order<T> {
    seq: u64,
    done: bool,
    sink: Sink<T>,
    sh: Arc<Shared>,
}

type OrderStage<T> = Ordered<Order<T>, Msg<T>>;

/// The pipeline over `r` on `group`: chunks of about `bytes` inflated (0 = the default), `inflight` at most between reading and
/// their drop; `need_eof`: a BGZF input without its end-of-file marker is an error.
fn start<R: Read + Send + 'static, T: Default + Send + 'static>(r: R, bytes: usize, inflight: usize, need_eof: bool, look: Look<T>, group: &Group, sink: Sink<T>) -> Arc<Shared> {
    let inflight = inflight.max(2);
    let bytes = if bytes == 0 { DEFAULT_BYTES } else { bytes };
    let sh = Arc::new(Shared { stop: AtomicBool::new(false), spare: Mutex::new(Vec::new()), keep: inflight + 2, bytes });
    let order: OrderStage<T> = Ordered::new(group, ORDER, "zip-order", Order { seq: 0, done: false, sink, sh: sh.clone() }, order);
    let src = Arc::new(Mutex::new(Src { r: BufReader::with_capacity(1 << 20, r), idx: 0, bgzf: false, last_eof: false, need_eof }));
    read_next(group, src, order, Budget::new(inflight as u64), sh.clone(), look);
    sh
}

/// `chunks` over any input, with `inflight` chunks at most; gzip's rule for its end: complete members, a BGZF end-of-file
/// marker not required (BGZF FASTQ of some sequencers has none)
pub(crate) fn pull<R: Read + Send + 'static>(r: R, bytes: usize, inflight: usize) -> Chunks<()> {
    let group = he_par::global().group();
    let q = Queue::default();
    let sh = start(r, bytes, inflight, false, Arc::new(|_: &mut (), _: &[u8], _: bool| ()), &group, Sink::Queue(q.clone()));
    Chunks { group, q, sh }
}

/// Queue the reading of the next chunk: once a place among the chunks in flight, then its memory, is free.
fn read_next<R: Read + Send + 'static, T: Default + Send + 'static>(group: &Group, src: Arc<Mutex<Src<R>>>, order: OrderStage<T>, inflight: Budget, sh: Arc<Shared>, look: Look<T>) {
    let g = group.clone();
    let mem = group.pool().mem().clone();
    let need = (sh.bytes + SLACK) as u64;
    group.spawn_with(SOURCE, "zip-read", &inflight.clone(), 1, move |place| {
        let g2 = g.clone();
        g.spawn_with(SOURCE, "zip-read", &mem, need, move |m| read_part(&g2, src, order, inflight, sh, look, vec![place, m]));
    });
}

/// Read whole members until they inflate to the chunk's bytes; queue their inflation and the next read.
fn read_part<R: Read + Send + 'static, T: Default + Send + 'static>(group: &Group, src: Arc<Mutex<Src<R>>>, order: OrderStage<T>, inflight: Budget, sh: Arc<Shared>, look: Look<T>, grants: Vec<Grant>) {
    if sh.stop.load(Ordering::Acquire) {
        return;
    }
    let mut s = src.lock().unwrap();
    let idx = s.idx;
    let mut raw: Vec<u8> = Vec::with_capacity(sh.bytes / 3);
    let mut ms: Vec<Sized> = Vec::new();
    let mut total = 0usize;
    let mut end: Option<Option<io::Error>> = None;
    while total < sh.bytes {
        match member::read(&mut s.r, &mut raw) {
            Ok(Some(m)) => {
                s.bgzf |= m.bgzf;
                s.last_eof = m.is_eof();
                total += m.isize;
                ms.push(m);
            }
            Ok(None) => {
                end = Some((s.need_eof && s.bgzf && !s.last_eof).then(|| bad("BGZF truncated: no end-of-file marker")));
                break;
            }
            Err(e) => {
                end = Some(Some(e));
                break;
            }
        }
    }
    let has = !ms.is_empty() && end.as_ref().is_none_or(|e| e.is_none());
    s.idx += has as u64 + end.is_some() as u64;
    drop(s);
    if has {
        let (o, sh2, lk) = (order.clone(), sh.clone(), look.clone());
        group.spawn(LOW, "zip-inflate", move || {
            let msg = match inflate(&raw, &ms, total, &sh2, &*lk) {
                Ok((d, t)) => Msg::Data(d, t, grants),
                Err(e) => Msg::End(Some(e)),
            };
            o.send(idx, msg);
        });
    }
    match end {
        Some(e) => order.send(idx + has as u64, Msg::End(e)),
        None => read_next(group, src, order, inflight, sh, look),
    }
}

fn inflate<T: Default>(raw: &[u8], ms: &[Sized], total: usize, sh: &Shared, look: &dyn Fn(&mut T, &[u8], bool)) -> io::Result<(Vec<u8>, T)> {
    let mut out = sh.spare.lock().unwrap().pop().unwrap_or_default();
    // a buffer given back is overwritten whole: only the bytes it never had are zeroed
    if out.len() < total {
        out.reserve(total + SLACK - out.len());
        out.resize(total, 0);
    } else {
        out.truncate(total);
    }
    out.reserve(SLACK);
    let (mut p, mut t) = (0, T::default());
    for (i, m) in ms.iter().enumerate() {
        m.inflate(raw, &mut out[p..p + m.isize])?;
        p += m.isize;
        look(&mut t, &out[..p], i + 1 == ms.len());
    }
    Ok((out, t))
}

/// The chunks in input order, to the reader's queue.
fn order<T>(o: &mut Order<T>, m: Msg<T>) {
    if o.done {
        return;
    }
    let item = match m {
        Msg::Data(buf, look, grants) => {
            let c = Chunk { seq: o.seq, look, buf, sh: o.sh.clone(), _grants: grants };
            o.seq += 1;
            Ok(Some(c))
        }
        Msg::End(None) => {
            o.done = true;
            Ok(None)
        }
        Msg::End(Some(e)) => {
            o.done = true;
            o.sh.stop.store(true, Ordering::Release);
            Err(e)
        }
    };
    match &o.sink {
        Sink::On(f) => f(item),
        Sink::Queue(q) => {
            if let Some(x) = item.transpose() {
                q.lock().unwrap().push_back(x);
                he_par::global().wake();
            }
        }
    }
}

impl<T> Iterator for Chunks<T> {
    type Item = io::Result<Chunk<T>>;
    fn next(&mut self) -> Option<Self::Item> {
        let (q, g) = (&self.q, &self.group);
        g.pool().help_until(|| !q.lock().unwrap().is_empty() || g.idle());
        q.lock().unwrap().pop_front()
    }
}

impl<T> Drop for Chunks<T> {
    fn drop(&mut self) {
        self.sh.stop.store(true, Ordering::Release);
        loop {
            // dropped outside the lock: a dropped chunk lets a waiting read run (and end)
            let left = std::mem::take(&mut *self.q.lock().unwrap());
            drop(left);
            if self.group.idle() {
                break;
            }
            let (q, g) = (&self.q, &self.group);
            g.pool().help_until(|| !q.lock().unwrap().is_empty() || g.idle());
        }
    }
}

impl<T> Deref for Chunk<T> {
    type Target = Vec<u8>;
    fn deref(&self) -> &Vec<u8> {
        &self.buf
    }
}
impl<T> DerefMut for Chunk<T> {
    fn deref_mut(&mut self) -> &mut Vec<u8> {
        &mut self.buf
    }
}

impl<T> Drop for Chunk<T> {
    fn drop(&mut self) {
        let mut s = self.sh.spare.lock().unwrap();
        if s.len() < self.sh.keep {
            s.push(std::mem::take(&mut self.buf));
        }
    }
}
