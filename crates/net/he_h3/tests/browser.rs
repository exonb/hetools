//! Browsers that are installed here against the server. Skipped where there is none.
use he_h3::{Ask, Body, Limits, Reply, Server, Session, ALPN};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, UdpSocket};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

const SCRIPT: &str = include_str!("page.js");

fn page(parts: &str, port: u16, hash: &str) -> String {
    format!("<!doctype html><title>h3</title><script>const H3 = \"https://127.0.0.1:{port}\", HASH = \"{hash}\";\n{SCRIPT}</script>").replace("PARTS", parts)
}

fn room(s: Session, told: &Mutex<Sender<String>>) -> io::Result<()> {
    let (mut o, mut i) = s.accept()?;
    io::copy(&mut i, &mut o)?;
    o.finish()?;
    let mut all = Vec::new();
    s.accept_uni()?.read_to_end(&mut all)?;
    let mut o = s.open_uni()?;
    o.write_all(&all)?;
    o.finish()?;
    let (mut o, mut i) = s.open()?;
    o.write_all(b"how is it? ")?;
    io::copy(&mut i, &mut o)?;
    o.finish()?;
    let d = s.recv_datagram()?;
    s.send_datagram(&d).map_err(|e| io::Error::other(format!("{e:?}")))?;
    let (o, mut i) = s.accept()?;
    i.read_exact(&mut [0; 5])?;
    o.reset(42);
    i.stop(43);
    let _ = told.lock().unwrap().send(format!("{:?}", s.ended()));
    Ok(())
}

fn site(a: Ask, mut b: Body, r: Reply, page: &str, told: &Mutex<Sender<String>>) -> io::Result<()> {
    let h = &a.head;
    match h.path.as_str() {
        "/" => r.send(&he_http::Answer { status: 200, mime: "text/html; charset=utf-8", head: String::new(), body: page.as_bytes().into() }),
        "/room" => room(r.webtransport()?, told),
        "/short" => {
            let s = r.webtransport()?;
            s.close(99, "off you go");
            Ok(())
        }
        "/say" => r.send(&he_http::fail(200, &format!("{} {}", h.method, h.query["q"]))),
        "/echo" => {
            let mut o = r.begin(200, "application/octet-stream", None, "")?;
            io::copy(&mut b, &mut o)?;
            o.finish()
        }
        "/events" => {
            let mut o = r.begin(200, "text/event-stream", None, "")?;
            (0..5).try_for_each(|i| write!(o, "data: {i}\n\n"))?;
            let _ = b.read(&mut [0]);
            o.finish()
        }
        "/endless" => {
            let mut o = r.begin(200, "application/octet-stream", None, "")?;
            loop {
                o.write_all(&[0; 30_000])?;
            }
        }
        "/half" => r.begin(200, "text/plain", Some(10), "")?.write_all(b"half"),
        "/result" => {
            let mut all = String::new();
            b.read_to_string(&mut all)?;
            let _ = told.lock().unwrap().send(all);
            r.send(&he_http::fail(200, ""))
        }
        _ => r.send(&he_http::fail(404, "not here")),
    }
}

/// One browser with a folder of its own; both go away with it.
struct Browser(Child, PathBuf);

impl Browser {
    fn start(program: &PathBuf, name: &str, args: impl Fn(&str) -> Vec<String>, files: &[(&str, String)]) -> Browser {
        let dir = std::env::temp_dir().join(format!("he_h3_{name}_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        files.iter().for_each(|(f, text)| std::fs::write(dir.join(f), text).unwrap());
        let child = Command::new(program).args(args(&dir.to_string_lossy())).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        Browser(child, dir)
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        // (its other processes may still have files open)
        for _ in 0..50 {
            if std::fs::remove_dir_all(&self.1).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn find(var: &str, places: &[&str]) -> Option<PathBuf> {
    let given = std::env::var_os(var).map(PathBuf::from);
    given.into_iter().chain(places.iter().map(PathBuf::from)).find(|p| p.is_file())
}

struct Test {
    _server: Server,
    told: std::sync::mpsc::Receiver<String>,
    port: u16,
    page: String,
    /// of the public key, as Chrome wants it
    key: String,
}

fn test(parts: &str) -> Test {
    let since = SystemTime::now() - Duration::from_secs(3600);
    let identity = he_tls::Identity::self_signed(he_tls::SigningKey::new(), &["localhost", "127.0.0.1"], since, Duration::from_secs(13 * 86400)).unwrap();
    let hash: String = identity.fingerprint().iter().map(|b| format!("{b:02x}")).collect();
    // the key of a certificate for P-256 always begins like this
    let head = [0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d];
    let der = &identity.chain[0];
    let at = der.windows(head.len()).position(|w| w == head).unwrap();
    let key = he_hash::b64(&he_hash::sha256(&der[at..at + 91]));
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = udp.local_addr().unwrap().port();
    let (tx, told) = channel();
    let (tx, page) = (Mutex::new(tx), page(parts, port, &hash));
    let tls = Arc::new(he_tls::Server { identity, alpn: vec![ALPN.to_vec()] });
    let shown = page.clone();
    let server = Server::new(udp, tls, None, Limits { sessions: 4, ..Limits::default() }, move |a, b, r| {
        // (a client that goes away in the middle is no error)
        let _ = site(a, b, r, &shown, &tx);
    });
    Test { _server: server.unwrap(), told, port, page, key }
}

fn judge(t: &Test, reports: usize) {
    let all: Vec<String> = (0..reports).map(|_| t.told.recv_timeout(Duration::from_secs(40)).expect("the browser says nothing")).collect();
    let all = all.join("\n");
    println!("{all}");
    assert!(!all.contains("BAD") && all.contains("ok closed by the server") && all.contains("Some((77, \"bye\"))"), "{all}");
}

#[test]
fn chrome() {
    let Some(program) = find("CHROME", &[r"C:\Program Files\Google\Chrome\Application\chrome.exe", "/usr/bin/google-chrome", "/usr/bin/chromium"]) else {
        return eprintln!("no Chrome: skipped");
    };
    let t = test("[http, transport]");
    let args = |dir: &str| {
        let own = [format!("--user-data-dir={dir}"), format!("--origin-to-force-quic-on=127.0.0.1:{}", t.port), format!("--ignore-certificate-errors-spki-list={}", t.key)];
        let rest = ["--headless=new", "--no-first-run", "--no-default-browser-check", "--disable-extensions", "--disable-background-networking", "--disable-gpu"];
        own.into_iter().chain(rest.map(String::from)).chain([format!("https://127.0.0.1:{}/", t.port)]).collect()
    };
    let b = Browser::start(&program, "chrome", args, &[]);
    judge(&t, 2);
    drop(b);
}

/// Firefox takes the page over plain HTTP: it can not be told to trust a certificate, but for WebTransport it takes the hash.
#[test]
fn firefox() {
    let Some(program) = find("FIREFOX", &[r"C:\Program Files\Mozilla Firefox\firefox.exe", "/usr/bin/firefox"]) else {
        return eprintln!("no Firefox: skipped");
    };
    let mut t = test("[transport]");
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let (tx, told) = channel();
    let page = t.page.clone();
    std::thread::spawn(move || {
        for s in l.incoming().map_while(Result::ok) {
            let mut r = BufReader::new(s);
            let Ok(Some(h)) = he_http::read_head(&mut r) else { continue };
            let mut body = vec![0; h.header("content-length").parse().unwrap_or(0)];
            if r.read_exact(&mut body).is_err() {
                continue;
            }
            let say = if h.path == "/result" { String::new() } else { page.clone() };
            let _ = write!(r.get_mut(), "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{say}", say.len());
            if h.path == "/result" {
                let _ = tx.send(String::from_utf8_lossy(&body).into_owned());
            }
            let _ = r.fill_buf();
        }
    });
    let quiet = ["browser.shell.checkDefaultBrowser", "app.update.enabled", "datareporting.policy.dataSubmissionEnabled", "toolkit.telemetry.enabled", "browser.aboutwelcome.enabled"];
    let prefs: String = quiet.iter().map(|p| format!("user_pref(\"{p}\", false);\n")).collect();
    let args = |dir: &str| ["--headless", "--no-remote", "--profile", dir, &format!("http://127.0.0.1:{port}/")].map(String::from).to_vec();
    let b = Browser::start(&program, "firefox", args, &[("user.js", prefs)]);
    let page = told.recv_timeout(Duration::from_secs(40)).expect("the browser says nothing");
    // both reports in one place
    let (tx, all) = channel();
    tx.send(page).unwrap();
    tx.send(t.told.recv_timeout(Duration::from_secs(5)).unwrap_or_default()).unwrap();
    t.told = all;
    judge(&t, 2);
    drop(b);
}
