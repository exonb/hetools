//! The HTTP/2 of Node against the driver, its client and its server, in the clear with prior knowledge. Skipped where there is no Node.
use he_h2::{serve, Ask, Body, Call, Client, Limits, Reply};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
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

#[test]
fn node_answers() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/server.mjs");
    let Ok(mut node) = Command::new("node").arg(script).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn() else { return eprintln!("no Node: skipped") };
    let mut port = String::new();
    BufReader::new(node.stdout.take().unwrap()).read_line(&mut port).unwrap();
    let s = TcpStream::connect(format!("127.0.0.1:{}", port.trim())).unwrap();
    s.set_nodelay(true).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let client = &Client::new(s.try_clone().unwrap(), s, Limits::fast()).unwrap();
    let call = |method, path| Call { method, scheme: "http", authority: "x.org", path, headers: &[("x-a", "b")] };
    let text = |method, path| {
        let mut a = client.ask(call(method, path))?.wait()?;
        let mut s = String::new();
        a.body.read_to_string(&mut s).map(|_| (a.status, s))
    };
    assert_eq!(text("GET", "/x?y=z").unwrap(), (404, "x.org b".into()));
    assert_eq!(text("GET", "/reset").unwrap_err().kind(), ErrorKind::ConnectionRefused);
    // more than Node takes at a time, some of them large, both ways at once
    let up: &[u8] = &(0..5_000_000).map(|i| (i % 251) as u8).collect::<Vec<_>>();
    std::thread::scope(|t| {
        for i in 0..80 {
            t.spawn(move || {
                let up = if i % 20 == 0 { up } else { &up[..i * 100] };
                let (mut o, answer) = client.request(call("POST", "/echo")).unwrap();
                std::thread::scope(|t| {
                    t.spawn(move || o.write_all(up).and_then(|()| o.finish()).unwrap());
                    let mut a = answer.wait().unwrap();
                    let mut back = Vec::new();
                    a.body.read_to_end(&mut back).unwrap();
                    assert!(back == up && a.header("x-method") == "POST" && a.headers.iter().filter(|h| h.0 == "set-cookie").count() == 2);
                });
                assert_eq!(client.ask(call("GET", "/x")).unwrap().wait().unwrap().status, 404);
            });
        }
    });
    let (mut o, sum) = client.request(call("POST", "/sum")).unwrap();
    o.write_all(up).and_then(|()| o.finish()).unwrap();
    let mut n = String::new();
    sum.wait().unwrap().body.read_to_string(&mut n).unwrap();
    assert_eq!(n, "5000000");
    // it takes leave, and the next one is told so
    assert_eq!(text("GET", "/leave").unwrap(), (200, "bye".into()));
    let said = std::iter::repeat_with(|| text("GET", "/x")).find_map(Result::err).unwrap();
    assert!(matches!(said.kind(), ErrorKind::ConnectionAborted | ErrorKind::ConnectionRefused), "{said}");
    drop(node.stdin.take());
    assert!(node.wait().unwrap().success());
}
