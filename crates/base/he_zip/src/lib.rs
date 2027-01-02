//! Compression for every project. Callers see this interface only: the codec (our own) and any parallel work stay
//! inside, so either can change without touching a caller.
//!
//! Defaults first: every function has a plain form with the default level; the `_with` forms take a [`Level`].
//!
//! - memory: [`gzip`] / [`gunzip`], [`bgzf`], [`zlib`] / [`unzlib`], [`deflate`] / [`inflate`] / [`inflate_at`] (raw), [`crc32`]
//! - files and streams: [`open`] / [`reader`] read gzip (one member or many; a stream of complete members is complete, a BGZF
//!   end-of-file marker is not required) or plain bytes, found by the content;
//!   [`whole`] gives a whole file as one slice (plain: memory-mapped; gzip: inflated);
//!   [`create`] writes gzip when the path ends in `.gz`, plain bytes otherwise; [`writer`] writes gzip into any sink.
//!   Readers and writers are buffered: no `BufReader` / `BufWriter` around them.
//!
//! - chunks: [`chunks`] / [`chunks_with`] hand out a BGZF file (BAM, bgzip) or a gzip file of he_zip in order, as runs of whole
//!   members inflated in parallel, for callers that parse the bytes themselves (BAM records).
//!
//! - other formats, each a module with `compress`, `compress_with`, `decompress`, `decompress_max` (for untrusted input) and
//!   `decompress_to` (into a buffer used again) for buffers in memory: [`lz4`], [`zstd`], [`xz`], [`bzip2`],
//!   [`lzma`] (with the bare LZMA and LZMA2 streams for containers).
//!
//! - [`mod@zip`]: zip files, written stored, read stored or deflated.
//!
//! Gzip output is standard (any gunzip reads it): members of 4 MiB raw bytes, compressed in parallel, each stating its size in its
//! header (FEXTRA subfield `HZ`), so he_zip reads its own files in parallel too. Large buffers are split the same way. The bytes
//! never depend on the number of threads. All parallel work runs on the process's pool (`he_par`; inline on wasm).

mod backend;
pub mod bzip2;
mod chunks;
#[cfg(test)]
mod codec_tests;
mod copy;
mod deflate;
mod huffman;
mod inflate;
pub mod lz4;
pub mod lzma;
mod mem;
mod member;
mod parse;
mod read;
#[cfg(test)]
mod samples;
mod stats;
mod sum;
mod tree;
mod write;
mod xxh;
pub mod xz;
pub mod zip;
pub mod zstd;

pub use chunks::{chunks, chunks_to, chunks_with, Chunk, Chunks};
pub use mem::{bgzf, bgzf_block, crc32, deflate, deflate_with, gunzip, gzip, gzip_with, inflate, inflate_at, inflate_max, unzlib, zlib, zlib_with, BGZF_BLOCK, BGZF_END};
pub use read::{open, reader, whole, Reader, Whole};
pub use write::{create, create_with, writer, writer_with, Writer};

/// Compression level. `Fastest` (deflate 1) for output written at the speed of its producer (an aligner's BAM), `Fast` for scratch
/// and large intermediate files, `Best` for files stored long and read often.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Level {
    Fastest,
    Fast,
    #[default]
    Default,
    Best,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Read, Write};

    #[test]
    fn round_trips() {
        let raw: Vec<u8> = (0..200_000u32).flat_map(|i| (i % 251).to_le_bytes()).collect();
        assert_eq!(gunzip(&gzip(&raw)).unwrap(), raw);
        assert_eq!(unzlib(&zlib_with(&raw, Level::Fast)).unwrap(), raw);
        assert_eq!(inflate(&deflate_with(&raw, Level::Best)).unwrap(), raw);
        // two members read as one stream; plain bytes pass through
        let two = [gzip(b"a\nb\n"), gzip(b"c\n")].concat();
        assert_eq!(reader(&two[..]).unwrap().lines().map(|l| l.unwrap()).collect::<Vec<_>>(), ["a", "b", "c"]);
        let mut s = String::new();
        reader(&b"plain"[..]).unwrap().read_to_string(&mut s).unwrap();
        assert_eq!(s, "plain");
        // files: gzip by the name on writing, by the content on reading
        let d = std::env::temp_dir().join(format!("he_zip_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        for name in ["x.gz", "x.txt"] {
            let p = d.join(name);
            let mut w = create(&p).unwrap();
            w.write_all(&raw).unwrap();
            w.finish().unwrap();
            let mut back = Vec::new();
            open(&p).unwrap().read_to_end(&mut back).unwrap();
            assert_eq!(back, raw);
            assert_eq!(std::fs::read(&p).unwrap().starts_with(&[0x1f, 0x8b]), name.ends_with(".gz"));
        }
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(crc32(b"123456789"), 0xcbf43926);
    }

    /// Above one part: parallel members and parts, read back in parallel (own files) and by a plain streaming decoder; chunks in
    /// order; the same bytes whatever the writes' sizes.
    #[test]
    fn parallel_parts() {
        let raw: Vec<u8> = (0..11_000_000u64).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8 & 0x3f).collect();
        let z = gzip(&raw);
        assert_eq!(gunzip(&z).unwrap(), raw);
        assert_eq!(gunzip(&bgzf(&raw)).unwrap(), raw);
        let mut s = Vec::new();
        crate::backend::gz_stream(&z[..]).read_to_end(&mut s).unwrap();
        assert_eq!(s, raw);
        assert_eq!(unzlib(&zlib(&raw)).unwrap(), raw);
        assert_eq!(inflate(&deflate_with(&raw, Level::Fast)).unwrap(), raw);

        let d = std::env::temp_dir().join(format!("he_zip_par_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("big.gz");
        let mut w = create(&p).unwrap();
        for c in raw.chunks(777_777) {
            w.write_all(c).unwrap();
        }
        w.finish().unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), z);
        let mut back = Vec::new();
        open(&p).unwrap().read_to_end(&mut back).unwrap();
        assert_eq!(back, raw);
        let cs: Vec<Chunk<usize>> = chunks_with(&p, 1, |n: &mut usize, b: &[u8], _: bool| *n = b.len()).unwrap().map(|c| c.unwrap()).collect();
        assert!(cs.iter().enumerate().all(|(i, c)| c.seq == i as u64 && c.look == c.len()));
        assert_eq!(cs.iter().flat_map(|c| c.iter().copied()).collect::<Vec<u8>>(), raw);
        // BGZF: chunks of whole blocks; without its end-of-file marker an error
        let b = d.join("x.bgz");
        let bz = bgzf(&raw);
        std::fs::write(&b, &bz).unwrap();
        assert_eq!(chunks(&b).unwrap().flat_map(|c| c.unwrap().to_vec()).collect::<Vec<u8>>(), raw);
        std::fs::write(&b, &bz[..bz.len() - 28]).unwrap();
        assert!(chunks(&b).unwrap().any(|c| c.is_err()));
        // ... while a gzip reader takes it (BGZF FASTQ without the marker)
        let mut back = Vec::new();
        open(&b).unwrap().read_to_end(&mut back).unwrap();
        assert_eq!(back, raw);
        // a cut file: an error, not a short read
        std::fs::write(&p, &z[..z.len() - 100]).unwrap();
        assert!(open(&p).unwrap().read_to_end(&mut Vec::new()).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
