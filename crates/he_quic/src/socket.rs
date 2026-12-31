//! What the standard library does not offer for a UDP socket: its buffers, and that nothing is cut into fragments.
use std::net::UdpSocket;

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

/// Larger buffers, as far as the system allows; whether datagrams will not be cut into fragments.
pub fn prepare(s: &UdpSocket) -> bool {
    let ([level, send, receive], whole) = NAMES;
    set(s, level, send, BUFFER);
    set(s, level, receive, BUFFER);
    let v6 = s.local_addr().is_ok_and(|a| a.is_ipv6());
    let [level, name, value] = whole[v6 as usize];
    let good = set(s, level, name, value);
    // (a socket for both families, where there are such)
    if v6 {
        set(s, whole[0][0], whole[0][1], whole[0][2]);
    }
    good
}
