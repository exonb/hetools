//! The deflate library behind he_zip (zlib-rs through flate2). The only file that names it: a new backend replaces this one.
use std::io::{self, BufRead, Read};

pub(crate) fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

/// `c` as raw deflate appended to `out`: ended by the final block when `last`, else by a sync flush (byte-aligned, so the parts of
/// one input compressed apart join into one stream).
pub(crate) fn deflate_part(c: &[u8], level: u32, last: bool, out: &mut Vec<u8>) {
    use flate2::{Compress, Compression, FlushCompress, Status};
    let mut z = Compress::new(Compression::new(level), false);
    let flush = if last { FlushCompress::Finish } else { FlushCompress::Sync };
    let mut input = c;
    out.reserve(c.len() / 2 + 1024);
    loop {
        out.reserve(64 << 10);
        let before = z.total_in();
        let st = z.compress_vec(input, out, flush).expect("deflate into memory");
        input = &input[(z.total_in() - before) as usize..];
        let done = if last { st == Status::StreamEnd } else { input.is_empty() && out.len() < out.capacity() };
        if done {
            return;
        }
    }
}

/// One whole gzip member `m` into `out`, which has exactly the size it inflates to; its CRC and size checked while inflating.
pub(crate) fn gunzip_member(m: &[u8], out: &mut [u8]) -> io::Result<()> {
    let want = out.len();
    let (o, rc) = zlib_rs::decompress_slice(out, m, zlib_rs::InflateConfig { window_bits: 31 });
    if rc != zlib_rs::ReturnCode::Ok || o.len() != want {
        return Err(bad(format!("gzip member: {rc:?} (inflated {} of {want} bytes)", o.len())));
    }
    Ok(())
}

/// Streaming decoders for input of unknown layout.
pub(crate) fn gz_stream<'a>(r: impl BufRead + Send + 'a) -> Box<dyn Read + Send + 'a> {
    Box::new(flate2::bufread::MultiGzDecoder::new(r))
}
pub(crate) fn zlib_stream<'a>(r: impl BufRead + Send + 'a) -> Box<dyn Read + Send + 'a> {
    Box::new(flate2::bufread::ZlibDecoder::new(r))
}
pub(crate) fn raw_stream<'a>(r: impl BufRead + Send + 'a) -> Box<dyn Read + Send + 'a> {
    Box::new(flate2::bufread::DeflateDecoder::new(r))
}

pub(crate) fn crc32(b: &[u8]) -> u32 {
    zlib_rs::crc32::crc32(0, b)
}
