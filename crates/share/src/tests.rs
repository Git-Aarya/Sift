use super::*;
use std::{
    fs,
    io::{Read, Write},
    net::{Shutdown, TcpStream},
    sync::mpsc::{self, Receiver},
    thread,
    time::Instant,
};
struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(server::random().unwrap());
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn start(&self, ttl: u64) -> (Server, Receiver<Event>) {
        let file = self.0.join("été & 夏.jpg");
        fs::write(&file, b"0123456789").unwrap();
        let dir = self.0.join("Folder");
        fs::create_dir_all(dir.join("child")).unwrap();
        fs::write(dir.join("child/例.txt"), b"data").unwrap();
        let (tx, rx) = mpsc::channel();
        let offer = Offer {
            files: vec![file, dir],
            into: Some(self.0.clone()),
            expires: Duration::from_millis(ttl),
        };
        let server = Server::start(offer, Ipv4Addr::LOCALHOST, move |e| {
            let _ = tx.send(e);
        })
        .unwrap();
        (server, rx)
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Server {
    fn connect(&self) -> TcpStream {
        let s = TcpStream::connect(&self.state.host).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        s
    }
    fn raw(&self, req: &str) -> Vec<u8> {
        let mut stream = self.connect();
        stream.write_all(req.as_bytes()).unwrap();
        let mut response = Vec::new();
        let _ = stream.read_to_end(&mut response);
        response
    }
    fn req(&self, method: &str, path: &str, tail: &str) -> String {
        format!(
            "{method} /{}/{path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n{tail}",
            self.state.token, self.state.host
        )
    }
    fn get(&self, path: &str, tail: &str) -> String {
        String::from_utf8_lossy(&self.raw(&self.req("GET", path, tail))).into_owned()
    }
}
#[test]
fn gates_and_page() {
    let dir = Folder::new();
    let (srv, rx) = dir.start(10000);
    for path in ["/", "/bad/", "/wrong/f/1/name"] {
        assert!(srv
            .raw(&format!("GET {path} HTTP/1.1\r\n\r\n"))
            .starts_with(b"HTTP/1.1 404"))
    }
    assert!(srv
        .raw(&srv.req("GET", "", "\r\n").replace(&srv.state.host, "other"))
        .starts_with(b"HTTP/1.1 403"));
    assert!(srv
        .get("", "Host: example\r\n\r\n")
        .starts_with("HTTP/1.1 403"));
    assert!(srv
        .get("", &format!("X-Long: {}\r\n\r\n", "x".repeat(16500)))
        .starts_with("HTTP/1.1 431"));
    let text = srv.get("", "User-Agent: iPhone\r\n\r\n");
    for marker in [
        "HTTP/1.1 200",
        "Content-Security-Policy: default-src 'none'",
        "Cache-Control: no-store",
        "nosniff",
        "no-referrer",
        "été &amp; 夏",
        "Download all",
        "upload/",
    ] {
        assert!(text.contains(marker), "{marker}")
    }
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        Event::Opened {
            device: "iPhone".into()
        }
    );
    assert!(srv.get("f/999/abc", "\r\n").starts_with("HTTP/1.1 404"));
    assert!(rx.try_recv().is_err());
}
#[test]
fn ranges_and_keep_alive() {
    let dir = Folder::new();
    let (srv, _) = dir.start(10000);
    for (r, body) in [
        ("0-2", "012"),
        ("8-", "89"),
        ("-1", "9"),
        ("5-100", "56789"),
    ] {
        let response = srv.get("view/0/not-a-path", &format!("Range: bytes={r}\r\n\r\n"));
        assert!(response.starts_with("HTTP/1.1 206"));
        assert!(response.ends_with(&format!("\r\n\r\n{body}")));
        assert!(
            response.contains("inline;")
                && response.contains("filename*=UTF-8''%C3%A9t%C3%A9%20%26%20%E5%A4%8F.jpg")
        );
    }
    for range in ["10-", "0-1,4-8", "-0", "4-3"] {
        assert!(srv
            .get("f/0/a", &format!("Range: bytes={range}\r\n\r\n"))
            .starts_with("HTTP/1.1 416"))
    }
    let req = srv
        .req("HEAD", "f/0/a", "\r\n")
        .replace("Connection: close\r\n", "")
        + &srv.req("GET", "f/0/b", "\r\n");
    let response = String::from_utf8(srv.raw(&req)).unwrap();
    assert!(response.contains("\r\n\r\nHTTP/1.1 200") && response.ends_with("0123456789"));
}
#[test]
fn previews_are_not_announced() {
    let dir = Folder::new();
    let (srv, rx) = dir.start(10000);
    assert!(srv.get("view/0/a", "\r\n").ends_with("0123456789"));
    assert!(matches!(rx.recv_timeout(Duration::from_secs(1)), Ok(Event::Opened { .. })));
    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    assert!(srv.get("f/0/a", "\r\n").ends_with("0123456789"));
    assert!(matches!(rx.recv_timeout(Duration::from_secs(1)), Ok(Event::Sending { .. })));
    assert!(matches!(rx.recv_timeout(Duration::from_secs(1)), Ok(Event::Sent { .. })));
}
#[test]
fn a_locked_file_is_left_out_of_the_zip() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = Folder::new();
    let (srv, rx) = dir.start(10000);
    let path = dir.0.join("Folder/locked.txt");
    fs::write(&path, "x").unwrap();
    let _lock = fs::OpenOptions::new().read(true).write(true).share_mode(0).open(&path).unwrap();
    let bytes = srv.raw(&srv.req("GET", "f/1/a", "\r\n"));
    let head = bytes.windows(4).position(|w| w == b"PK\x03\x04").unwrap();
    assert!(u16::from_le_bytes([bytes[head + 12], bytes[head + 13]]) > (2020 - 1980) << 9, "today's date");
    assert_eq!(bytes[bytes.len() - 22..][..4], 0x06054b50u32.to_le_bytes(), "the ZIP is complete");
    let events: Vec<Event> = std::iter::from_fn(|| rx.recv_timeout(Duration::from_millis(300)).ok()).collect();
    assert!(events.iter().any(|e| matches!(e, Event::Failed { name, .. } if name == "Folder/locked.txt")), "{events:?}");
    assert!(events.iter().any(|e| matches!(e, Event::Sent { name } if name == "Folder.zip")), "{events:?}");
}
#[test]
fn streaming_zip() {
    let dir = Folder::new();
    let (srv, _) = dir.start(10000);
    for path in ["f/1/folder.zip", "all.zip"] {
        let bytes = srv.raw(&srv.req("GET", path, "\r\n"));
        let mut zip = &bytes[bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4..];
        let long =
            |s: &[u8], i: usize| u32::from_le_bytes(s[i..i + 4].try_into().unwrap()) as usize;
        let word =
            |s: &[u8], i: usize| u16::from_le_bytes(s[i..i + 2].try_into().unwrap()) as usize;
        let mut files = Vec::new();
        let end = &zip[zip.len() - 22..];
        assert_eq!(long(end, 0), 0x06054b50);
        let central = &zip[long(end, 16)..];
        while long(zip, 0) == 0x04034b50 {
            let n = word(zip, 26);
            let name = std::str::from_utf8(&zip[30..30 + n]).unwrap();
            let start = 30 + n + word(zip, 28);
            let data = &zip[start..start + long(zip, 18)];
            if !name.ends_with('/') {
                assert_eq!(data, fs::read(dir.0.join(name)).unwrap());
                files.push(name)
            }
            zip = &zip[start + data.len()..];
            let mut crc = flate2::Crc::new();
            crc.update(data);
            assert_eq!(long(zip, 4), crc.sum() as usize);
            zip = &zip[16..];
        }
        assert_eq!(central, zip);
        assert!(files.contains(&"Folder/child/例.txt"));
        assert_eq!(files.len(), if path == "all.zip" { 2 } else { 1 });
    }
}
#[test]
fn upload() {
    let dir = Folder::new();
    let (srv, rx) = dir.start(10000);
    for name in [
        "a%2fb",
        "%5Cbad",
        "..",
        "x.",
        "com1.txt",
        "CON",
        "NUL%20.txt",
        "a%00",
        "a%20",
        "%ff",
        "aux",
    ] {
        assert!(
            srv.raw(&srv.req(
                "PUT",
                &format!("upload/{name}"),
                "Content-Length: 0\r\n\r\n"
            ))
            .starts_with(b"HTTP/1.1 400"),
            "{name}"
        )
    }
    let upload = "upload/%E5%A4%8F.txt";
    assert!(srv
        .raw(&srv.req(
            "PUT",
            upload,
            "Origin: http://other\r\nContent-Length: 0\r\n\r\n"
        ))
        .starts_with(b"HTTP/1.1 403"));
    assert!(srv
        .raw(&srv.req(
            "PUT",
            upload,
            "Content-Length: 18446744073709551615\r\n\r\n"
        ))
        .starts_with(b"HTTP/1.1 507"));
    for (name, data) in [("夏.txt", "one"), ("夏 (2).txt", "two"), ("9_41_ok_.txt", "odd"), ("atxt.exe", "rtl")] {
        let upload = match data {
            "odd" => "upload/9:41%3Fok%2A.txt",
            // It would be shown as "aexe.txt".
            "rtl" => "upload/a%E2%80%AEtxt.exe",
            _ => upload,
        };
        let req = srv.req(
            "PUT",
            upload,
            &format!(
                "Origin: http://{}\r\nContent-Length: 3\r\n\r\n{data}",
                srv.state.host
            ),
        );
        assert!(srv.raw(&req).starts_with(b"HTTP/1.1 201"));
        assert_eq!(fs::read_to_string(dir.0.join(name)).unwrap(), data)
    }
    let mut s = srv.connect();
    s.write_all(
        srv.req("PUT", "upload/broken", "Content-Length: 12\r\n\r\nbad")
            .as_bytes(),
    )
    .unwrap();
    s.shutdown(Shutdown::Write).unwrap();
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    assert!(rx
        .try_iter()
        .any(|e| matches!(e,Event::Failed{name,why} if name=="broken" && why.starts_with("The other device"))));
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 6);
}
#[test]
fn expiry() {
    let dir = Folder::new();
    let (srv, rx) = dir.start(500);
    let mut s = srv.connect();
    s.write_all(
        srv.req("PUT", "upload/up", "Content-Length: 2\r\n\r\na")
            .as_bytes(),
    )
    .unwrap();
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(2)),
        Ok(Event::Opened { .. })
    ));
    thread::sleep(Duration::from_millis(600));
    assert!(srv.get("", "\r\n").starts_with("HTTP/1.1 200"));
    s.write_all(b"b").unwrap();
    while rx.recv_timeout(Duration::from_secs(2)).unwrap() != Event::Expired {}
    assert!(TcpStream::connect_timeout(
        &srv.state.host.parse().unwrap(),
        Duration::from_millis(50)
    )
    .is_err());
}
#[test]
fn drop_slow() {
    let dir = Folder::new();
    let (srv, rx) = dir.start(10000);
    let mut s = srv.connect();
    s.write_all(
        srv.req("PUT", "upload/up", "Content-Length: 20\r\n\r\na")
            .as_bytes(),
    )
    .unwrap();
    while !matches!(
        rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        Event::Receiving { .. }
    ) {}
    assert!(srv.get("", "\r\n").starts_with("HTTP/1.1 200"));
    let t = Instant::now();
    drop(srv);
    assert!(t.elapsed() < Duration::from_millis(250));
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(2)),
        Ok(Event::Failed { .. })
    ));
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2);
}

#[test]
fn connection_limit() {
    let folder = Folder::new();
    let (server, _) = folder.start(10000);
    let mut clients = Vec::new();
    for _ in 0..16 {
        let mut client = server.connect();
        client.write_all(b"GET /").unwrap();
        clients.push(client);
    }
    let mut last = server.connect();
    let mut buf = [0; 12];
    last.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"HTTP/1.1 503");
}

#[test]
fn duplicate_long_name() {
    let name = format!("a{}.txt", "\u{1f331}".repeat(125));
    assert!(http::safe(&name));
    let next = http::unique(&name, 2, false);
    assert!(next.ends_with(" (2).txt") && http::safe(&next));
}

#[test]
fn head_reports_whole_file() {
    let dir = Folder::new();
    let (srv, _) = dir.start(10000);
    let reply = srv.raw(&srv.req("HEAD", "f/0/a", "Range: bytes=0-1\r\n\r\n"));
    let text = String::from_utf8(reply).unwrap();
    assert!(text.starts_with("HTTP/1.1 200") && text.contains("Content-Length: 10\r\n"));
    assert!(text.ends_with("\r\n\r\n"));
}

#[test]
fn range_unit_case() {
    let dir = Folder::new();
    let (srv, _) = dir.start(10000);
    let text = srv.get("f/0/a", "Range: Bytes=3-5\r\n\r\n");
    assert!(text.starts_with("HTTP/1.1 206") && text.ends_with("\r\n\r\n345"));
}
