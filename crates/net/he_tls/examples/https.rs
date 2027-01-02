//! A page over https with a certificate made on the spot, and a client for it.
//!
//! `https serve 4433` prints the hash of the certificate; `https serve 4433 chain.pem key.pem` takes one that is there.
//! `https get localhost:4433 HASH /` asks for a page and accepts only the certificate with this hash.
use he_tls::{Client, Identity, Server, SigningKey, Stream};
use std::io::{self, BufRead, BufReader, Error, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn answer(tcp: TcpStream, server: &Arc<Server>) -> io::Result<()> {
    let mut s = BufReader::new(Stream::accept(tcp, server)?);
    let mut lines = String::new();
    // the head ends with an empty line
    while !lines.ends_with("\r\n\r\n") && lines.len() < 10_000 {
        if s.by_ref().take(10_000).read_line(&mut lines)? == 0 {
            return Ok(());
        }
    }
    let info = format!("{:?}\n", s.get_ref().info());
    println!("{} {info}", lines.lines().next().unwrap_or_default());
    write!(s.get_mut(), "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{info}", info.len())
}

fn serve(port: &str, pem: &[String]) -> io::Result<()> {
    let identity = match pem {
        [chain, key] => Identity::from_pem(&std::fs::read_to_string(chain)?, &std::fs::read_to_string(key)?)?,
        _ => Identity::self_signed(SigningKey::new(), &["localhost", "127.0.0.1"], SystemTime::now(), Duration::from_secs(13 * 86400))?,
    };
    println!("{}", hex(&identity.fingerprint()));
    let server = Arc::new(Server { identity, alpn: vec![b"http/1.1".to_vec()] });
    for tcp in TcpListener::bind(format!("127.0.0.1:{port}"))?.incoming().flatten() {
        let server = server.clone();
        std::thread::spawn(move || answer(tcp, &server).unwrap_or_else(|e| println!("{e}")));
    }
    Ok(())
}

fn get(address: &str, hash: &str, path: &str) -> io::Result<()> {
    let pin: Option<Vec<u8>> = (0..hash.len() / 2).map(|i| u8::from_str_radix(hash.get(2 * i..2 * i + 2)?, 16).ok()).collect();
    let pin = pin.and_then(|p| p.try_into().ok()).ok_or_else(|| Error::other("the hash has 64 hexadecimal digits"))?;
    let host = address.split(':').next().unwrap_or_default();
    let client = Client { pins: vec![pin], any: false, roots: vec![], server_name: Some(host.into()), alpn: vec![b"http/1.1".to_vec()] };
    let mut s = Stream::connect(TcpStream::connect(address)?, &client)?;
    eprintln!("{:?}", s.info());
    write!(s, "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n")?;
    io::copy(&mut s, &mut io::stdout()).map(drop)
}

fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["serve", port, ..] => serve(port, &args[2..]),
        ["get", address, hash, path] => get(address, hash, path),
        _ => Err(Error::other("https serve PORT [CHAIN KEY] | https get HOST:PORT HASH PATH")),
    }
}
