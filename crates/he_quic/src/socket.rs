//! What the standard library does not offer for a UDP socket: its buffers, that nothing is cut into fragments, and many datagrams in
//! one call of the system (USO and URO of Windows, GSO and GRO of Linux) where there is that.
use std::io::Result;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};

const BUFFER: i32 = 4 << 20;

#[cfg(windows)]
fn set(s: &UdpSocket, level: i32, name: i32, value: i32) -> bool {
    use std::os::windows::io::AsRawSocket;
    #[link(name = "ws2_32")]
    extern "system" {
        fn setsockopt(s: usize, level: i32, name: i32, value: *const i32, len: i32) -> i32;
    }
    // SAFETY: the socket lives, and the value is one i32
    unsafe { setsockopt(s.as_raw_socket() as usize, level, name, &value, 4) == 0 }
}

#[cfg(unix)]
fn set(s: &UdpSocket, level: i32, name: i32, value: i32) -> bool {
    use std::os::fd::AsRawFd;
    extern "C" {
        fn setsockopt(s: i32, level: i32, name: i32, value: *const i32, len: u32) -> i32;
    }
    // SAFETY: the socket lives, and the value is one i32
    unsafe { setsockopt(s.as_raw_fd(), level, name, &value, 4) == 0 }
}

/// Level and names of the two buffers; then what forbids fragments, for IPv4 and IPv6: level, name, value.
#[cfg(windows)]
const NAMES: ([i32; 3], [[i32; 3]; 2]) = ([0xffff, 0x1001, 0x1002], [[0, 14, 1], [41, 14, 1]]);
#[cfg(any(target_os = "linux", target_os = "android"))]
const NAMES: ([i32; 3], [[i32; 3]; 2]) = ([1, 7, 8], [[0, 10, 3], [41, 23, 3]]);
#[cfg(not(any(windows, target_os = "linux", target_os = "android")))]
const NAMES: ([i32; 3], [[i32; 3]; 2]) = ([0xffff, 0x1001, 0x1002], [[0, 28, 1], [41, 62, 1]]);

/// Datagrams that are sent at once: so many, and so many bytes.
pub const MANY: usize = 64;
pub const MOST: usize = 60_000;

pub struct Udp {
    pub socket: UdpSocket,
    /// nothing is cut into fragments
    pub whole: bool,
    /// the system takes many datagrams at once
    many: AtomicBool,
    msg: Option<msg::Receive>,
}

impl Udp {
    /// Larger buffers, as far as the system allows, and the rest of the above.
    pub fn new(s: UdpSocket) -> Udp {
        let ([level, send, receive], whole) = NAMES;
        set(&s, level, send, BUFFER);
        set(&s, level, receive, BUFFER);
        let v6 = s.local_addr().is_ok_and(|a| a.is_ipv6());
        let [level, name, value] = whole[v6 as usize];
        let good = set(&s, level, name, value);
        // (a socket for both families, where there are such)
        if v6 {
            set(&s, whole[0][0], whole[0][1], whole[0][2]);
        }
        Udp { whole: good, many: AtomicBool::new(msg::can_send(&s)), msg: msg::receive(&s), socket: s }
    }

    /// Datagrams of `size` bytes each, the last one may be shorter. What can not be sent counts as lost on the way.
    pub fn send(&self, d: &[u8], size: usize, to: SocketAddr) {
        let many = d.len() > size && self.many.load(Ordering::Relaxed);
        if many && msg::send(&self.socket, d, size as u16, to) {
            return;
        }
        let good = d.chunks(size.max(1)).fold(true, |good, d| self.socket.send_to(d, to).is_ok() && good);
        if many && good {
            // what went one by one did not go at once: there is no such thing here
            self.many.store(false, Ordering::Relaxed);
        }
    }

    /// Whether something waits to be received.
    pub fn more(&self) -> bool {
        msg::more(&self.socket)
    }

    /// Bytes, the size of the datagrams in them (the last one may be shorter), and where they came from.
    pub fn receive(&self, d: &mut [u8]) -> Result<(usize, usize, SocketAddr)> {
        match &self.msg {
            Some(m) => m.receive(&self.socket, d),
            None => self.socket.recv_from(d).map(|(n, from)| (n, n, from)),
        }
    }
}

/// Addresses and control data as the system lays them out.
#[cfg(all(any(windows, target_os = "linux"), target_pointer_width = "64"))]
mod raw {
    use std::io::{Error, ErrorKind, Result};
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};

    const V4: u16 = 2;
    const V6: u16 = if cfg!(windows) { 23 } else { 10 };
    pub const UDP: i32 = 17;

    #[repr(C, align(8))]
    pub struct Address(pub [u8; 28]);

    pub fn address(a: SocketAddr) -> (Address, u32) {
        let mut b = [0; 28];
        b[2..4].copy_from_slice(&a.port().to_be_bytes());
        let (family, len) = match a {
            SocketAddr::V4(a) => {
                b[4..8].copy_from_slice(&a.ip().octets());
                (V4, 16)
            }
            SocketAddr::V6(a) => {
                b[4..8].copy_from_slice(&a.flowinfo().to_be_bytes());
                b[8..24].copy_from_slice(&a.ip().octets());
                b[24..].copy_from_slice(&a.scope_id().to_ne_bytes());
                (V6, 28)
            }
        };
        b[..2].copy_from_slice(&family.to_ne_bytes());
        (Address(b), len)
    }

    pub fn from_address(Address(b): &Address) -> Result<SocketAddr> {
        let four = |i: usize| [b[i], b[i + 1], b[i + 2], b[i + 3]];
        let port = u16::from_be_bytes([b[2], b[3]]);
        match u16::from_ne_bytes([b[0], b[1]]) {
            V4 => Ok((Ipv4Addr::from(four(4)), port).into()),
            V6 => {
                let ip = Ipv6Addr::from(std::array::from_fn::<u8, 16, _>(|i| b[8 + i]));
                Ok(SocketAddrV6::new(ip, port, u32::from_be_bytes(four(4)), u32::from_ne_bytes(four(24))).into())
            }
            _ => Err(Error::from(ErrorKind::InvalidData)),
        }
    }

    /// One piece of control data: length of all, level, kind, value. 16 bytes of head on both systems.
    #[repr(C, align(8))]
    pub struct Control {
        pub len: usize,
        pub level: i32,
        pub kind: i32,
        pub value: [u8; 8],
    }

    impl Control {
        pub fn new(kind: i32, value: &[u8]) -> Control {
            let mut v = [0; 8];
            v[..value.len()].copy_from_slice(value);
            Control { len: 16 + value.len(), level: UDP, kind, value: v }
        }

        /// The size of the datagrams that were put together, if it is about that.
        pub fn size(&self, kind: i32) -> Option<usize> {
            let v = [self.value[0], self.value[1], self.value[2], self.value[3]];
            (self.len >= 20 && self.level == UDP && self.kind == kind).then(|| u32::from_ne_bytes(v) as usize).filter(|n| *n > 0)
        }
    }
}

#[cfg(all(windows, target_pointer_width = "64"))]
mod msg {
    use super::raw::*;
    use super::set;
    use std::ffi::c_void;
    use std::io::{Error, Result};
    use std::net::{SocketAddr, UdpSocket};
    use std::os::windows::io::AsRawSocket;
    use std::ptr::null_mut;

    const SEND_SIZE: i32 = 2;
    const RECEIVE_SIZE: i32 = 3;
    const WAITING: i32 = 0x4004_667f;
    const EXTENSION: u32 = 0xc800_0006;
    /// WSARecvMsg, which has to be asked for
    const RECVMSG: [u8; 16] = [0xc8, 0xd7, 0x89, 0xf6, 0x1f, 0x6f, 0x6b, 0x43, 0x8a, 0x53, 0xe5, 0x4f, 0xe3, 0x51, 0xc3, 0x22];

    #[repr(C)]
    struct Buf {
        len: u32,
        at: *mut c_void,
    }

    #[repr(C)]
    struct Msg {
        name: *mut Address,
        name_len: i32,
        bufs: *mut Buf,
        count: u32,
        control: Buf,
        flags: u32,
    }

    type Recv = unsafe extern "system" fn(usize, *mut Msg, *mut u32, *mut c_void, *mut c_void) -> i32;

    #[link(name = "ws2_32")]
    extern "system" {
        fn getsockopt(s: usize, level: i32, name: i32, value: *mut u32, len: *mut i32) -> i32;
        fn ioctlsocket(s: usize, code: i32, value: *mut u32) -> i32;
        fn WSASendMsg(s: usize, msg: *const Msg, flags: u32, sent: *mut u32, overlapped: *mut c_void, done: *mut c_void) -> i32;
        fn WSAIoctl(s: usize, code: u32, i: *const c_void, i_len: u32, o: *mut c_void, o_len: u32, n: *mut u32, overlapped: *mut c_void, done: *mut c_void) -> i32;
    }

    pub fn can_send(s: &UdpSocket) -> bool {
        let (mut v, mut len) = (0, 4);
        // SAFETY: the socket lives; one u32 and its length are written
        unsafe { getsockopt(s.as_raw_socket() as usize, UDP, SEND_SIZE, &mut v, &mut len) == 0 }
    }

    pub fn send(s: &UdpSocket, d: &[u8], size: u16, to: SocketAddr) -> bool {
        let ((mut name, len), mut c, mut n) = (address(to), Control::new(SEND_SIZE, &(size as u32).to_ne_bytes()), 0);
        let mut b = Buf { len: d.len() as u32, at: d.as_ptr() as *mut c_void };
        let control = Buf { len: size_of::<Control>() as u32, at: (&raw mut c).cast() };
        let m = Msg { name: &mut name, name_len: len as i32, bufs: &mut b, count: 1, control, flags: 0 };
        // SAFETY: all that the message points to lives until the call returns, and is only read
        unsafe { WSASendMsg(s.as_raw_socket() as usize, &m, 0, &mut n, null_mut(), null_mut()) == 0 }
    }

    pub fn more(s: &UdpSocket) -> bool {
        let mut n = 0;
        // SAFETY: the socket lives; one u32 is written
        unsafe { ioctlsocket(s.as_raw_socket() as usize, WAITING, &mut n) == 0 && n > 0 }
    }

    pub struct Receive(Recv);

    pub fn receive(s: &UdpSocket) -> Option<Receive> {
        let (mut f, mut n): (Option<Recv>, _) = (None, 0);
        // SAFETY: the id is read, a function pointer is written, which is None as long as it is null
        let r = unsafe { WSAIoctl(s.as_raw_socket() as usize, EXTENSION, RECVMSG.as_ptr().cast(), 16, (&raw mut f).cast(), size_of::<Recv>() as u32, &mut n, null_mut(), null_mut()) };
        // (only once the sizes can be told)
        f.filter(|_| r == 0 && set(s, UDP, RECEIVE_SIZE, 0xffff)).map(Receive)
    }

    impl Receive {
        pub fn receive(&self, s: &UdpSocket, d: &mut [u8]) -> Result<(usize, usize, SocketAddr)> {
            let (mut name, mut c, mut n) = (Address([0; 28]), Control { len: 0, level: 0, kind: 0, value: [0; 8] }, 0);
            let mut b = Buf { len: d.len() as u32, at: d.as_mut_ptr().cast() };
            let control = Buf { len: size_of::<Control>() as u32, at: (&raw mut c).cast() };
            let mut m = Msg { name: &mut name, name_len: 28, bufs: &mut b, count: 1, control, flags: 0 };
            // SAFETY: the function is that of this system; it writes into what the message points to, within the lengths given
            if unsafe { (self.0)(s.as_raw_socket() as usize, &mut m, &mut n, null_mut(), null_mut()) } != 0 {
                return Err(Error::last_os_error());
            }
            let n = n as usize;
            let size = (m.control.len >= 20).then(|| c.size(RECEIVE_SIZE)).flatten().unwrap_or(n);
            Ok((n, size, from_address(&name)?))
        }
    }
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
mod msg {
    use super::raw::*;
    use super::set;
    use std::ffi::c_void;
    use std::io::{Error, Result};
    use std::net::{SocketAddr, UdpSocket};
    use std::os::fd::AsRawFd;

    const SEGMENT: i32 = 103;
    const GRO: i32 = 104;
    const WAITING: std::ffi::c_ulong = 0x541b;

    #[repr(C)]
    struct Buf {
        at: *mut c_void,
        len: usize,
    }

    #[repr(C)]
    struct Msg {
        name: *mut Address,
        name_len: u32,
        bufs: *mut Buf,
        count: usize,
        control: *mut Control,
        control_len: usize,
        flags: i32,
    }

    extern "C" {
        fn getsockopt(s: i32, level: i32, name: i32, value: *mut i32, len: *mut u32) -> i32;
        fn ioctl(s: i32, code: std::ffi::c_ulong, value: *mut i32) -> i32;
        fn sendmsg(s: i32, m: *const Msg, flags: i32) -> isize;
        fn recvmsg(s: i32, m: *mut Msg, flags: i32) -> isize;
    }

    pub fn can_send(s: &UdpSocket) -> bool {
        let (mut v, mut len) = (0, 4);
        // SAFETY: the socket lives; one i32 and its length are written
        unsafe { getsockopt(s.as_raw_fd(), UDP, SEGMENT, &mut v, &mut len) == 0 }
    }

    pub fn send(s: &UdpSocket, d: &[u8], size: u16, to: SocketAddr) -> bool {
        let ((mut name, name_len), mut c) = (address(to), Control::new(SEGMENT, &size.to_ne_bytes()));
        let mut b = Buf { at: d.as_ptr() as *mut c_void, len: d.len() };
        let m = Msg { name: &mut name, name_len, bufs: &mut b, count: 1, control: &mut c, control_len: size_of::<Control>(), flags: 0 };
        // SAFETY: all that the message points to lives until the call returns, and is only read
        unsafe { sendmsg(s.as_raw_fd(), &m, 0) >= 0 }
    }

    pub fn more(s: &UdpSocket) -> bool {
        let mut n = 0;
        // SAFETY: the socket lives; one i32 is written
        unsafe { ioctl(s.as_raw_fd(), WAITING, &raw mut n) == 0 && n > 0 }
    }

    pub struct Receive;

    pub fn receive(s: &UdpSocket) -> Option<Receive> {
        set(s, UDP, GRO, 1).then_some(Receive)
    }

    impl Receive {
        pub fn receive(&self, s: &UdpSocket, d: &mut [u8]) -> Result<(usize, usize, SocketAddr)> {
            let (mut name, mut c) = (Address([0; 28]), Control { len: 0, level: 0, kind: 0, value: [0; 8] });
            let mut b = Buf { at: d.as_mut_ptr().cast(), len: d.len() };
            let mut m = Msg { name: &mut name, name_len: 28, bufs: &mut b, count: 1, control: &mut c, control_len: size_of::<Control>(), flags: 0 };
            // SAFETY: the call writes into what the message points to, within the lengths given
            let n = unsafe { recvmsg(s.as_raw_fd(), &mut m, 0) };
            let n = usize::try_from(n).map_err(|_| Error::last_os_error())?;
            let size = (m.control_len >= 20).then(|| c.size(GRO)).flatten().unwrap_or(n);
            Ok((n, size, from_address(&name)?))
        }
    }
}

#[cfg(not(all(any(windows, target_os = "linux"), target_pointer_width = "64")))]
mod msg {
    use std::io::Result;
    use std::net::{SocketAddr, UdpSocket};

    pub enum Receive {}

    pub fn can_send(_: &UdpSocket) -> bool {
        false
    }

    pub fn more(_: &UdpSocket) -> bool {
        false
    }

    pub fn send(_: &UdpSocket, _: &[u8], _: u16, _: SocketAddr) -> bool {
        false
    }

    pub fn receive(_: &UdpSocket) -> Option<Receive> {
        None
    }

    impl Receive {
        pub fn receive(&self, _: &UdpSocket, _: &mut [u8]) -> Result<(usize, usize, SocketAddr)> {
            match *self {}
        }
    }
}
