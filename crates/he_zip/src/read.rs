//! Reading files and streams: gzip or plain, told by the content. Members that state their size (BGZF, he_zip's own) are
//! inflated in parallel; other gzip input streams through the backend.
use crate::backend::gz_stream;
use crate::chunks::{self, Chunk, Chunks};
use crate::member::{self, PART};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

const BUF: usize = 1 << 20;

/// Bytes read from gzip (any number of members) or plain input, buffered.
pub struct Reader<'a>(Box<dyn BufRead + Send + 'a>);

fn at(path: &Path, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{}: {e}", path.display()))
}

/// A file, gzip or plain (told by its first bytes, not its name).
pub fn open(path: impl AsRef<Path>) -> io::Result<Reader<'static>> {
    let p = path.as_ref();
    let mut b = BufReader::with_capacity(BUF, File::open(p).map_err(|e| at(p, e))?);
    if member::stated(b.fill_buf().map_err(|e| at(p, e))?).is_none() {
        return Ok(of(b));
    }
    // a reader keeps a few chunks in flight: many files may be open at once
    let f = File::open(p).map_err(|e| at(p, e))?;
    let c = chunks::pull(f, PART, he_par::global().width().min(6) + 2);
    Ok(Reader(Box::new(Par { c, cur: None, pos: 0, path: p.to_path_buf() })))
}

/// Any input, gzip or plain (told by its first bytes).
pub fn reader<'a, R: Read + Send + 'a>(r: R) -> io::Result<Reader<'a>> {
    let mut b = BufReader::with_capacity(BUF, r);
    b.fill_buf()?;
    Ok(of(b))
}

fn of<'a, R: Read + Send + 'a>(mut b: BufReader<R>) -> Reader<'a> {
    let gz = b.fill_buf().is_ok_and(|h| h.starts_with(&[0x1f, 0x8b]));
    Reader(if gz { Box::new(BufReader::with_capacity(BUF, gz_stream(b))) } else { Box::new(b) })
}

/// Parallel chunks read as one stream.
struct Par {
    c: Chunks<()>,
    cur: Option<Chunk<()>>,
    pos: usize,
    path: std::path::PathBuf,
}

impl Read for Par {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = {
            let b = self.fill_buf()?;
            let n = b.len().min(buf.len());
            buf[..n].copy_from_slice(&b[..n]);
            n
        };
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for Par {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        while self.cur.as_ref().is_none_or(|c| self.pos >= c.len()) {
            self.cur = None;
            self.pos = 0;
            match self.c.next() {
                Some(Ok(c)) => self.cur = Some(c),
                Some(Err(e)) => return Err(at(&self.path, e)),
                None => return Ok(&[]),
            }
        }
        Ok(&self.cur.as_ref().unwrap()[self.pos..])
    }
    fn consume(&mut self, n: usize) {
        self.pos += n;
    }
}

impl Read for Reader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}
impl BufRead for Reader<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.0.fill_buf()
    }
    fn consume(&mut self, n: usize) {
        self.0.consume(n)
    }
}

/// A whole file as one byte slice: plain files memory-mapped, gzip (told by the first bytes) inflated into memory.
pub enum Whole {
    Map(he_block::map::Map),
    Buf(Vec<u8>),
    Empty,
}

impl std::ops::Deref for Whole {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Whole::Map(m) => m,
            Whole::Buf(v) => v,
            Whole::Empty => &[],
        }
    }
}

/// The file `path` whole (see [`Whole`]); the mapping assumes the file is not changed while it is held.
pub fn whole(path: impl AsRef<Path>) -> io::Result<Whole> {
    let p = path.as_ref();
    let mut f = File::open(p).map_err(|e| at(p, e))?;
    let len = f.metadata().map_err(|e| at(p, e))?.len();
    if len == 0 {
        return Ok(Whole::Empty);
    }
    let mut head = [0u8; 2];
    let n = f.read(&mut head).map_err(|e| at(p, e))?;
    if n == 2 && head == [0x1f, 0x8b] {
        let mut v = Vec::with_capacity((len as usize).saturating_mul(4));
        open(p)?.read_to_end(&mut v).map_err(|e| at(p, e))?;
        return Ok(Whole::Buf(v));
    }
    Ok(Whole::Map(he_block::map::Map::new(&f).map_err(|e| at(p, e))?))
}
