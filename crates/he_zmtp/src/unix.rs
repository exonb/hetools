//! Sockets of this computer, named by a path. std has them on Unix only; Windows knows them since 10 (1803). Once connected, a
//! socket is a socket: std's `TcpStream` reads, writes and shuts it.
use std::io;
use std::net::TcpStream;

#[cfg(unix)]
mod sys {
    use super::*;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::{UnixListener, UnixStream};

    pub struct Listener(UnixListener, String);

    pub fn connect(p: &str) -> io::Result<TcpStream> {
        Ok(OwnedFd::from(UnixStream::connect(p)?).into())
    }

    impl Listener {
        pub fn bind(p: &str) -> io::Result<Listener> {
            free(p)?;
            let l = UnixListener::bind(p)?;
            std::fs::set_permissions(p, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
            Ok(Listener(l, p.into()))
        }
        pub fn accept(&self) -> io::Result<TcpStream> {
            Ok(OwnedFd::from(self.0.accept()?.0).into())
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.1);
        }
    }
}

#[cfg(windows)]
mod sys {
    use super::*;
    use std::net::UdpSocket;
    use std::os::windows::io::{AsRawSocket, FromRawSocket, OwnedSocket};

    /// sockaddr_un
    #[repr(C)]
    struct Name {
        family: u16,
        path: [u8; 108],
    }

    #[link(name = "ws2_32")]
    extern "system" {
        fn socket(family: i32, kind: i32, protocol: i32) -> usize;
        #[link_name = "connect"]
        fn join(s: usize, a: *const Name, len: i32) -> i32;
        fn bind(s: usize, a: *const Name, len: i32) -> i32;
        fn listen(s: usize, n: i32) -> i32;
        fn accept(s: usize, a: *mut Name, len: *mut i32) -> usize;
        fn WSAGetLastError() -> i32;
    }

    const NAME: i32 = std::mem::size_of::<Name>() as i32;

    fn failed() -> io::Error {
        // SAFETY: takes nothing.
        io::Error::from_raw_os_error(unsafe { WSAGetLastError() })
    }

    fn owned(s: usize) -> io::Result<OwnedSocket> {
        if s == usize::MAX {
            return Err(failed());
        }
        // SAFETY: a socket just made, owned by nobody else.
        Ok(unsafe { OwnedSocket::from_raw_socket(s as u64) })
    }

    fn make(p: &str) -> io::Result<(OwnedSocket, Name)> {
        // (std starts the socket library with its first socket)
        drop(UdpSocket::bind("127.0.0.1:0"));
        let mut n = Name { family: 1, path: [0; 108] };
        if p.len() >= n.path.len() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the path of a socket has at most 107 bytes"));
        }
        n.path[..p.len()].copy_from_slice(p.as_bytes());
        // SAFETY: plain numbers.
        Ok((owned(unsafe { socket(1, 1, 0) })?, n))
    }

    pub fn connect(p: &str) -> io::Result<TcpStream> {
        let (s, n) = make(p)?;
        // SAFETY: a live socket and a name of the size given.
        if unsafe { join(s.as_raw_socket() as usize, &n, NAME) } != 0 {
            return Err(failed());
        }
        Ok(s.into())
    }

    pub struct Listener(OwnedSocket, String);

    impl Listener {
        pub fn bind(p: &str) -> io::Result<Listener> {
            free(p)?;
            let (s, n) = make(p)?;
            let h = s.as_raw_socket() as usize;
            // SAFETY: as above.
            if unsafe { bind(h, &n, NAME) != 0 || listen(h, 64) != 0 } {
                return Err(failed());
            }
            Ok(Listener(s, p.into()))
        }
        pub fn accept(&self) -> io::Result<TcpStream> {
            // SAFETY: a live socket; the caller's name is not asked for.
            Ok(owned(unsafe { accept(self.0.as_raw_socket() as usize, std::ptr::null_mut(), std::ptr::null_mut()) })?.into())
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.1);
        }
    }
}

/// A path left behind by a program that is gone is removed; one that answers is taken.
fn free(p: &str) -> io::Result<()> {
    if connect(p).is_ok() {
        return Err(io::Error::new(io::ErrorKind::AddrInUse, format!("{p} is taken")));
    }
    // (only a socket: anything else at this place stays, and binding fails)
    #[cfg(unix)]
    let ours = std::fs::symlink_metadata(p).is_ok_and(|m| std::os::unix::fs::FileTypeExt::is_socket(&m.file_type()));
    #[cfg(windows)]
    let ours = std::fs::symlink_metadata(p).is_ok_and(|m| m.len() == 0 && !m.is_dir());
    if ours {
        std::fs::remove_file(p)?;
    }
    Ok(())
}

pub use sys::{connect, Listener};
