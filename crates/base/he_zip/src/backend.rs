//! The containers around deflate: gzip (RFC 1952) and zlib (RFC 1950), of whole buffers and of streams.
use crate::inflate::{chunk, cut, Inflate, Step, WINDOW};
use crate::sum;
use std::cell::RefCell;
use std::io::{self, BufRead, Read};
use std::mem::MaybeUninit;

pub(crate) use crate::deflate::deflate_part;

pub(crate) fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

/// Whether the processor has AVX2, BMI1 and BMI2: the inner loops are then compiled for them.
#[cfg(target_arch = "x86_64")]
#[inline]
pub(crate) fn wide() -> bool {
    #[cfg(test)]
    if PLAIN.get() {
        return false;
    }
    is_x86_feature_detected!("avx2") && is_x86_feature_detected!("bmi1") && is_x86_feature_detected!("bmi2")
}
#[cfg(test)]
thread_local! {
    /// without them, for tests
    pub(crate) static PLAIN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn crc32(b: &[u8]) -> u32 {
    sum::crc32(0, b)
}
pub(crate) fn adler32(b: &[u8]) -> u32 {
    sum::adler32(1, b)
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Kind {
    /// one member or many
    Gzip,
    Zlib,
    Raw,
}

fn bytes<const N: usize>(r: &mut impl BufRead) -> io::Result<[u8; N]> {
    let mut b = [0; N];
    r.read_exact(&mut b).map_err(|e| if e.kind() == io::ErrorKind::UnexpectedEof { cut() } else { e })?;
    Ok(b)
}

impl Kind {
    fn head(self, r: &mut impl BufRead) -> io::Result<()> {
        match self {
            Kind::Gzip => gzip_head(r),
            Kind::Zlib => {
                let h: [u8; 2] = bytes(r)?;
                if h[0] & 15 != 8 || h[0] >> 4 > 7 || !u16::from_be_bytes(h).is_multiple_of(31) {
                    return Err(bad("zlib: an invalid header"));
                }
                if h[1] & 32 != 0 {
                    return Err(bad("zlib: a preset dictionary is needed"));
                }
                Ok(())
            }
            Kind::Raw => Ok(()),
        }
    }
    /// The checksum, continued by `b`.
    fn sum(self, sum: u32, b: &[u8]) -> u32 {
        match self {
            Kind::Gzip => sum::crc32(sum, b),
            Kind::Zlib => sum::adler32(sum, b),
            Kind::Raw => sum,
        }
    }
    fn sum_start(self) -> u32 {
        (self == Kind::Zlib) as u32
    }
    /// What follows the stream, against the checksum and the length of what it gave.
    fn tail(self, r: &mut impl BufRead, sum: u32, len: u64) -> io::Result<()> {
        let good = match self {
            Kind::Gzip => {
                let t: [u8; 8] = bytes(r)?;
                t[..4] == sum.to_le_bytes() && t[4..] == (len as u32).to_le_bytes()
            }
            Kind::Zlib => bytes::<4>(r)? == sum.to_be_bytes(),
            Kind::Raw => true,
        };
        if good {
            return Ok(());
        }
        Err(bad("deflate: the checksum or the size does not fit"))
    }
}

fn gzip_head(r: &mut impl BufRead) -> io::Result<()> {
    let mut crc = 0;
    let h: [u8; 10] = bytes(r)?;
    if h[..3] != [0x1f, 0x8b, 8] || h[3] & 0xe0 != 0 {
        return Err(bad("gzip: an invalid header"));
    }
    crc = sum::crc32(crc, &h);
    if h[3] & 4 != 0 {
        let n: [u8; 2] = bytes(r)?;
        crc = sum::crc32(crc, &n);
        let mut left = u16::from_le_bytes(n) as usize;
        while left > 0 {
            let c = chunk(r)?;
            if c.is_empty() {
                return Err(cut());
            }
            let n = c.len().min(left);
            crc = sum::crc32(crc, &c[..n]);
            r.consume(n);
            left -= n;
        }
    }
    // the name and the comment, each ended by a zero
    for flag in [8, 16] {
        let mut open = h[3] & flag != 0;
        while open {
            let c = chunk(r)?;
            if c.is_empty() {
                return Err(cut());
            }
            let zero = c.iter().position(|&b| b == 0);
            let n = zero.map_or(c.len(), |i| i + 1);
            crc = sum::crc32(crc, &c[..n]);
            r.consume(n);
            open = zero.is_none();
        }
    }
    if h[3] & 2 != 0 && bytes::<2>(r)? != (crc as u16).to_le_bytes() {
        return Err(bad("gzip: the header's checksum does not fit"));
    }
    Ok(())
}

thread_local! {
    static INFLATE: RefCell<Box<Inflate>> = RefCell::new(Box::new(Inflate::new()));
}

/// The first gzip member of `m` into `out`, which has exactly the size it inflates to; its CRC and size checked.
pub(crate) fn gunzip_member(m: &[u8], out: &mut [u8]) -> io::Result<()> {
    let mut r = m;
    Kind::Gzip.head(&mut r)?;
    let mut pos = 0;
    INFLATE.with_borrow_mut(|z| {
        z.reset(0);
        // SAFETY: bytes are valid as maybe uninitialised ones, and `run` writes none that are not initialised
        let room = unsafe { &mut *(out as *mut [u8] as *mut [MaybeUninit<u8>]) };
        loop {
            match z.run(&mut r, room, &mut pos)? {
                Step::Done => return Ok(()),
                Step::Full => return Err(bad("gzip: a member holds more than it states")),
                Step::Pause => {}
            }
        }
    })?;
    if pos != out.len() {
        return Err(bad(format!("gzip: a member holds {pos} bytes and not {}", out.len())));
    }
    Kind::Gzip.tail(&mut r, crc32(out), pos as u64)
}

/// The deflate stream at the start of `r`, appended to `out`; `r` is left at what follows it.
fn append(z: &mut Inflate, r: &mut &[u8], out: &mut Vec<u8>) -> io::Result<()> {
    z.reset(out.len());
    loop {
        if out.capacity() - out.len() < 1 << 10 {
            out.reserve(1 << 16);
        }
        let mut pos = out.len();
        // SAFETY: the first `pos` bytes stay written, and `run` counts `pos` on by what it writes
        let step = unsafe {
            out.set_len(0);
            let step = z.run(r, out.spare_capacity_mut(), &mut pos);
            out.set_len(pos);
            step
        };
        if step? == Step::Done {
            return Ok(());
        }
    }
}

/// All that `z` holds (gzip: every member), and the bytes it takes of `z` (for gzip all of them).
pub(crate) fn decode(kind: Kind, z: &[u8]) -> io::Result<(Vec<u8>, usize)> {
    let mut out = Vec::with_capacity(z.len().saturating_mul(4).min(z.len() + (1 << 30)));
    let mut r = z;
    INFLATE.with_borrow_mut(|i| loop {
        kind.head(&mut r)?;
        let start = out.len();
        append(i, &mut r, &mut out)?;
        let part = &out[start..];
        kind.tail(&mut r, kind.sum(kind.sum_start(), part), part.len() as u64)?;
        if kind != Kind::Gzip || r.is_empty() {
            return io::Result::Ok(());
        }
    })?;
    Ok((out, z.len() - r.len()))
}

/// room for new output in a stream's buffer, beside the 32 KiB a match may reach back
const ROOM: usize = 256 << 10;

/// Decoder of a stream of unknown layout. It reads no byte past the end of a raw or zlib stream; gzip is read to its end.
pub(crate) struct Stream<R> {
    r: R,
    kind: Kind,
    z: Box<Inflate>,
    /// inflated bytes: given out up to `given`, there up to `end`
    buf: Vec<u8>,
    given: usize,
    end: usize,
    at: At,
    sum: u32,
    len: u64,
}

enum At {
    Head,
    Body,
    End,
    /// an error to come after the bytes before it; then again in short
    Failed(Option<io::Error>),
}

impl<R: BufRead> Stream<R> {
    pub(crate) fn new(kind: Kind, r: R) -> Stream<R> {
        Stream { r, kind, z: Box::new(Inflate::new()), buf: vec![0; WINDOW + ROOM], given: 0, end: 0, at: At::Head, sum: 0, len: 0 }
    }

    /// One step on; what was there is given out.
    fn on(&mut self) -> io::Result<()> {
        match self.at {
            At::Head => {
                self.kind.head(&mut self.r)?;
                self.z.reset(self.end);
                (self.at, self.sum, self.len) = (At::Body, self.kind.sum_start(), 0);
            }
            At::Body => {
                if self.buf.len() - self.end < ROOM / 2 {
                    let keep = self.end - (self.end - self.z.start).min(WINDOW);
                    self.buf.copy_within(keep..self.end, 0);
                    self.end -= keep;
                    self.given = self.end;
                    self.z.start = 0;
                }
                let from = self.end;
                // SAFETY: bytes are valid as maybe uninitialised ones, and `run` writes none that are not initialised
                let room = unsafe { &mut *(self.buf.as_mut_slice() as *mut [u8] as *mut [MaybeUninit<u8>]) };
                let step = self.z.run(&mut self.r, room, &mut self.end);
                self.sum = self.kind.sum(self.sum, &self.buf[from..self.end]);
                self.len += (self.end - from) as u64;
                if step? == Step::Done {
                    self.kind.tail(&mut self.r, self.sum, self.len)?;
                    self.at = if self.kind == Kind::Gzip && !self.r.fill_buf()?.is_empty() { At::Head } else { At::End };
                }
            }
            At::End => {}
            At::Failed(ref mut e) => return Err(e.take().unwrap_or_else(|| bad("deflate: read on after an error"))),
        }
        Ok(())
    }
}

impl<R: BufRead> BufRead for Stream<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        while self.given == self.end && !matches!(self.at, At::End) {
            if let Err(e) = self.on() {
                if self.given == self.end {
                    self.at = At::Failed(None);
                    return Err(e);
                }
                self.at = At::Failed(Some(e));
            }
        }
        Ok(&self.buf[self.given..self.end])
    }
    fn consume(&mut self, n: usize) {
        self.given = (self.given + n).min(self.end);
    }
}

impl<R: BufRead> Read for Stream<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let b = self.fill_buf()?;
        let n = b.len().min(buf.len());
        buf[..n].copy_from_slice(&b[..n]);
        self.consume(n);
        Ok(n)
    }
}

/// gzip of unknown layout, one member or many
pub(crate) fn gz_stream<'a>(r: impl BufRead + Send + 'a) -> Box<dyn BufRead + Send + 'a> {
    Box::new(Stream::new(Kind::Gzip, r))
}
