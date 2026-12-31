//! The HTTP/2 client of Node against the driver, in the clear with prior knowledge. Skipped where there is no Node.
use he_h2::{serve, Ask, Body, Limits, Reply};
use std::io::{self, Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::time::Duration;

fn site(ask: Ask, mut body: Body, reply: Reply) -> io::Result<()> {
    let head = &ask.head;
    if ask.tunnel {
        let mut o = reply.accept(None)?;
        io::copy(&mut body, &mut o)?;
        return o.finish();
    }
    match head.path.as_str() {
        "/echo" => {
            let mut o = reply.begin(200, "application/octet-stream", None, "X-Method: post\r\n")?;
            io::copy(&mut body, &mut o)?;
            o.finish()
        }
        "/sum" => {
            let mut all = Vec::new();
            body.read_to_end(&mut all)?;
            let a = he_http::fail(200, &format!("{} {}", all.len(), all.iter().map(|&b| b as u64).sum::<u64>()));
            reply.send(&a)
        }
        "/big" => {
            let n = head.query["n"].parse().unwrap_or(0);
            let all: Vec<u8> = (0..n).map(|i: usize| (i % 251) as u8).collect();
            let mut o = reply.begin(200, "application/octet-stream", Some(n as u64), "")?;
            all.chunks(50_000).try_for_each(|p| o.write_all(p))?;
            o.finish()
        }
        "/events" => {
            let mut o = reply.begin(200, "text/event-stream", None, "")?;
            (0..5).try_for_each(|i| write!(o, "data: {i}\n\n"))?;
            o.finish()
        }
        "/cookies" => reply.send(&he_http::fail(200, &format!("{}|{}", head.header("cookie"), head.query["q"]))),
        "/endless" => {
            let mut o = reply.begin(200, "application/octet-stream", None, "")?;
            loop {
                o.write_all(&[0; 30_000])?;
            }
        }
        _ => reply.send(&he_http::fail(404, "not here")),
    }
}

#[test]
fn node_gets_what_it_asks_for() {
    if Command::new("node").arg("-v").output().is_err() {
        return eprintln!("no Node: skipped");
    }
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (s, _) = l.accept()?;
        s.set_nodelay(true)?;
        s.set_read_timeout(Some(Duration::from_secs(20)))?;
        serve(s.try_clone()?, s, Limits::default(), |a, b, r| {
            // (a client that goes away in the middle is no error)
            let _ = site(a, b, r);
        })
    });
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/client.mjs");
    let out = Command::new("node").args([script, &port.to_string()]).output().unwrap();
    let (said, err) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let end = server.join().unwrap();
    assert!(out.status.success() && said.trim_end().ends_with("fine") && end.is_ok(), "{said}{err}{end:?}");
}
