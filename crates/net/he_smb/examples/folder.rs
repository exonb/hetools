//! A directory of this computer as a drive: folder DIR PORT USER PASSWORD
use he_smb::{serve, Door, Files, Meta, Open};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

struct Dir(PathBuf);
struct One(Mutex<File>);

fn meta(m: &fs::Metadata) -> Meta {
    let modified = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as u64);
    Meta { dir: m.is_dir(), size: if m.is_dir() { 0 } else { m.len() }, modified, read_only: false }
}

impl One {
    fn lk(&self) -> std::sync::MutexGuard<'_, File> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Open for One {
    fn read(&self, at: u64, b: &mut [u8]) -> io::Result<usize> {
        let mut f = self.lk();
        f.seek(SeekFrom::Start(at))?;
        let mut n = 0;
        while n < b.len() {
            match f.read(&mut b[n..])? {
                0 => break,
                k => n += k,
            }
        }
        Ok(n)
    }
    fn write(&self, at: u64, b: &[u8]) -> io::Result<()> {
        let mut f = self.lk();
        f.seek(SeekFrom::Start(at))?;
        f.write_all(b)
    }
    fn resize(&self, size: u64) -> io::Result<()> {
        self.lk().set_len(size)
    }
    fn sync(&self) -> io::Result<()> {
        Ok(())
    }
}

impl Files for Dir {
    fn meta(&self, p: &str) -> io::Result<Meta> {
        fs::metadata(self.0.join(p)).map(|m| meta(&m))
    }
    fn list(&self, p: &str) -> io::Result<Vec<(String, Meta)>> {
        fs::read_dir(self.0.join(p))?.map(|e| e.and_then(|e| Ok((e.file_name().to_string_lossy().into_owned(), meta(&e.metadata()?))))).collect()
    }
    fn open(&self, p: &str, write: bool) -> io::Result<Arc<dyn Open>> {
        Ok(Arc::new(One(Mutex::new(OpenOptions::new().read(true).write(write).open(self.0.join(p))?))))
    }
    fn create(&self, p: &str, dir: bool) -> io::Result<()> {
        if dir { fs::create_dir(self.0.join(p)) } else { File::create_new(self.0.join(p)).map(drop) }
    }
    fn rename(&self, a: &str, b: &str, replace: bool) -> io::Result<()> {
        if !replace && self.0.join(b).exists() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        fs::rename(self.0.join(a), self.0.join(b))
    }
    fn remove(&self, p: &str, dir: bool) -> io::Result<()> {
        if dir { fs::remove_dir(self.0.join(p)) } else { fs::remove_file(self.0.join(p)) }
    }
    fn touch(&self, p: &str, modified: u64) -> io::Result<()> {
        OpenOptions::new().write(true).open(self.0.join(p))?.set_modified(UNIX_EPOCH + Duration::from_nanos(modified))
    }
    fn room(&self, _: &str) -> io::Result<(u64, u64)> {
        Ok((1 << 40, 1 << 39))
    }
    fn writable(&self, _: &str) -> bool {
        true
    }
}

fn main() -> io::Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [dir, port, user, password] = &a[..] else { return Err(io::Error::other("folder DIR PORT USER PASSWORD")) };
    let l = std::net::TcpListener::bind(format!("127.0.0.1:{port}"))?;
    serve(l, Door { user: user.clone(), password: password.clone(), files: Arc::new(Dir(dir.into())), shares: Box::new(|n| (n == "files").then(String::new)) });
    loop {
        std::thread::park();
    }
}
