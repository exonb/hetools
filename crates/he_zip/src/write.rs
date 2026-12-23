//! Writing files and streams. Gzip goes out as members of `PART` raw bytes, compressed in parallel on the process's pool and
//! written in order by the writer's thread; the bytes do not depend on the threads.
use crate::member::{self, PART};
use crate::Level;
use he_par::{Group, NORMAL};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Bytes written as gzip or plain, buffered. `finish` ends the stream and reports its errors; a writer dropped without it is
/// finished quietly.
pub struct Writer<W: Write>(Option<Out<W>>);

enum Out<W: Write> {
    Plain(BufWriter<W>),
    Gz(Gz<W>),
}

type Slot = Arc<Mutex<Option<Vec<u8>>>>;

struct Gz<W: Write> {
    w: W,
    buf: Vec<u8>,
    level: Level,
    group: Group,
    /// members being compressed, in order
    q: VecDeque<Slot>,
    max: usize,
    written: bool,
}

/// A file: gzip when the path ends in `.gz`, plain otherwise.
pub fn create(path: impl AsRef<Path>) -> io::Result<Writer<File>> {
    create_with(path, Level::Default)
}
pub fn create_with(path: impl AsRef<Path>, l: Level) -> io::Result<Writer<File>> {
    let p = path.as_ref();
    let f = File::create(p).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", p.display())))?;
    Ok(if p.extension().is_some_and(|x| x == "gz") { writer_with(f, l) } else { Writer(Some(Out::Plain(BufWriter::with_capacity(1 << 20, f)))) })
}

/// Gzip into any sink.
pub fn writer<W: Write>(w: W) -> Writer<W> {
    writer_with(w, Level::Default)
}
pub fn writer_with<W: Write>(w: W, l: Level) -> Writer<W> {
    let pool = he_par::global();
    Writer(Some(Out::Gz(Gz { w, buf: Vec::new(), level: l, group: pool.group(), q: VecDeque::new(), max: pool.width().min(16) + 2, written: false })))
}

impl<W: Write> Gz<W> {
    fn write_all(&mut self, mut b: &[u8]) -> io::Result<()> {
        while !b.is_empty() {
            if self.buf.capacity() == 0 {
                self.buf.reserve_exact(PART);
            }
            let n = (PART - self.buf.len()).min(b.len());
            self.buf.extend_from_slice(&b[..n]);
            b = &b[n..];
            if self.buf.len() == PART {
                self.part()?;
            }
        }
        Ok(())
    }
    /// The buffer as the next member: compressed by a task, written once the members before it are.
    fn part(&mut self) -> io::Result<()> {
        let raw = std::mem::take(&mut self.buf);
        let (slot, l) = (Slot::default(), self.level);
        let s = slot.clone();
        self.group.spawn(NORMAL, "zip-deflate", move || {
            let mut o = Vec::with_capacity(raw.len() / 3 + 64);
            member::write(&raw, l, &mut o);
            *s.lock().unwrap() = Some(o);
            he_par::global().wake();
        });
        self.q.push_back(slot);
        self.emit(self.max)
    }
    /// Write the finished members at the front; wait while more than `keep` are in flight.
    fn emit(&mut self, keep: usize) -> io::Result<()> {
        while let Some(front) = self.q.front() {
            let done = front.lock().unwrap().is_some();
            if !done {
                if self.q.len() <= keep {
                    return Ok(());
                }
                let f = front.clone();
                self.group.pool().help_until(|| f.lock().unwrap().is_some());
            }
            let z = self.q.pop_front().unwrap().lock().unwrap().take().unwrap();
            self.w.write_all(&z)?;
            self.written = true;
        }
        Ok(())
    }
    fn finish(&mut self) -> io::Result<()> {
        if !self.buf.is_empty() || (!self.written && self.q.is_empty()) {
            self.part()?;
        }
        self.emit(0)?;
        self.w.flush()
    }
}

impl<W: Write> Writer<W> {
    /// End the stream (the last member), flush it and give the sink back.
    pub fn finish(mut self) -> io::Result<W> {
        self.end()
    }
    fn end(&mut self) -> io::Result<W> {
        match self.0.take().expect("writer finished twice") {
            Out::Plain(b) => b.into_inner().map_err(|e| e.into_error()),
            Out::Gz(mut g) => {
                g.finish()?;
                Ok(g.w)
            }
        }
    }
}

impl<W: Write> Write for Writer<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write_all(buf)?;
        Ok(buf.len())
    }
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        match self.0.as_mut().expect("writer finished") {
            Out::Plain(b) => b.write_all(buf),
            Out::Gz(g) => g.write_all(buf),
        }
    }
    /// writes what is buffered as far as it goes (a gzip stream ends only with `finish`; members already compressed go out)
    fn flush(&mut self) -> io::Result<()> {
        match self.0.as_mut().expect("writer finished") {
            Out::Plain(b) => b.flush(),
            Out::Gz(g) => {
                g.emit(usize::MAX)?;
                g.w.flush()
            }
        }
    }
}

impl<W: Write> Drop for Writer<W> {
    fn drop(&mut self) {
        if self.0.is_some() {
            let _ = self.end();
        }
    }
}
