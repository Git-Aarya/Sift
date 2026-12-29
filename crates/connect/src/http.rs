//! Synchronous WinHTTP, with bounded buffering between the transport and caller.
use crate::{Cancel, Error, Progress, Result};
use std::{
    ffi::c_void,
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    ptr::null_mut,
    sync::{
        mpsc::{sync_channel, RecvTimeoutError, SyncSender},
        Arc, Mutex,
    },
    thread,
    time::{Duration, SystemTime},
};
use windows::{
    core::{w, HSTRING},
    Win32::Networking::WinHttp::*,
};

pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
pub fn encode(s: &str) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char)
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}
fn invalid() -> Error {
    Error::Other("Invalid web request.".into())
}
pub(crate) fn io(_: std::io::Error) -> Error {
    Error::Other("Could not read or write the file.".into())
}
fn offline(_: windows::core::Error) -> Error {
    Error::Offline("Could not reach the service.".into())
}
fn limit() -> Error {
    Error::Other("The response was too large.".into())
}

struct Handle(*mut c_void);
// Only sessions are shared. WinHTTP supports concurrent WinHttpConnect calls,
// and the Arc keeps the session alive until all its child handles are closed.
struct Session(Handle);
unsafe impl Send for Session {}
unsafe impl Sync for Session {}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}
impl Handle {
    fn new(p: *mut c_void) -> Result<Self> {
        if p.is_null() {
            Err(offline(windows::core::Error::from_thread()))
        } else {
            Ok(Self(p))
        }
    }
    fn set(&self, key: u32, val: u32) -> Result<()> {
        unsafe { WinHttpSetOption(Some(self.0), key, Some(&val.to_ne_bytes())).map_err(offline) }
    }
}
#[derive(Default, Clone)]
pub struct Client(Arc<Mutex<Option<Arc<Session>>>>);
impl Client {
    pub fn new() -> Self {
        Self::default()
    }
    fn session(&self) -> Result<Arc<Session>> {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = slot.as_ref() {
            return Ok(s.clone());
        }
        let h = unsafe {
            Handle::new(WinHttpOpen(
                w!("FileManager/1.0"),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                None,
                None,
                0,
            ))?
        };
        unsafe {
            WinHttpSetTimeouts(h.0, 10000, 10000, 30000, 30000).map_err(offline)?;
        }
        h.set(
            WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL,
            WINHTTP_PROTOCOL_FLAG_HTTP2,
        )?;
        if h.set(
            WINHTTP_OPTION_SECURE_PROTOCOLS,
            WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3,
        )
        .is_err()
        {
            h.set(
                WINHTTP_OPTION_SECURE_PROTOCOLS,
                WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2,
            )?;
        }
        let session = Arc::new(Session(h));
        *slot = Some(session.clone());
        Ok(session)
    }
    pub fn request(&self, method: &str, url: &str) -> Request {
        Request {
            client: self.clone(),
            method: method.into(),
            url: url.into(),
            headers: vec![],
            body: Body::Bytes(vec![]),
        }
    }
}
enum Body {
    Bytes(Vec<u8>),
    File(PathBuf, u64, u32),
}
impl Drop for Body {
    fn drop(&mut self) {
        if let Self::Bytes(b) = self {
            crate::secrets::wipe(b)
        }
    }
}
pub struct Request {
    client: Client,
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: Body,
}
impl Drop for Request {
    fn drop(&mut self) {
        for (_, v) in &mut self.headers {
            crate::secrets::clear(v)
        }
    }
}
#[derive(Default)]
pub struct Response {
    pub status: u16,
    headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}
impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    pub fn json<T: serde::de::DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_slice(&self.body)
            .map_err(|_| Error::Other("The service sent an unexpected response.".into()))
    }
}
struct Url {
    secure: bool,
    host: String,
    port: u16,
    path: String,
}
impl Url {
    fn parse(input: &str) -> Result<Self> {
        if input.bytes().any(|b| b <= 32 || b == 127 || b == b'\\') {
            return Err(invalid());
        }
        let (scheme, rest) = input.split_once("://").ok_or_else(invalid)?;
        let secure = scheme.eq_ignore_ascii_case("https");
        let rest = rest.split('#').next().unwrap_or_default();
        let (authority, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
        let (host, port) = match authority.split_once(':') {
            Some((h, p)) => (h, p.parse().map_err(|_| invalid())?),
            None => (authority, if secure { 443 } else { 80 }),
        };
        let host = host.to_ascii_lowercase();
        if port == 0
            || host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
            || !(secure || scheme == "http" && matches!(host.as_str(), "127.0.0.1" | "localhost"))
        {
            return Err(invalid());
        }
        Ok(Self {
            secure,
            host,
            port,
            path: if path.starts_with('/') {
                path.into()
            } else {
                format!("/{path}")
            },
        })
    }
    fn redirect(&self, target: &str) -> Result<Self> {
        let scheme = if self.secure { "https" } else { "http" };
        let origin = format!("{scheme}://{}:{}", self.host, self.port);
        let next = if target.starts_with("//") {
            format!("{scheme}:{target}")
        } else if target.starts_with('/') {
            origin + target
        } else if target.contains("://") {
            target.into()
        } else {
            let path = self.path.split('?').next().unwrap_or("/");
            if target.starts_with('?') {
                origin + path + target
            } else {
                format!(
                    "{origin}{}/{target}",
                    path.rsplit_once('/').map_or("", |p| p.0)
                )
            }
        };
        let url = Self::parse(&next)?;
        if self.secure && !url.secure {
            return Err(invalid());
        }
        Ok(url)
    }
}
#[derive(Default)]
pub(crate) struct Pages {
    seen: std::collections::HashSet<String>,
    bytes: usize,
}
impl Pages {
    pub fn visit(&mut self, path: &str) -> Result<()> {
        // Bound the history even when every page has a new link.
        self.bytes += path.len() + 64;
        if self.bytes > 16 << 20 || !self.seen.insert(path.to_owned()) {
            return Err(Error::Other("The service returned an invalid page link.".into()));
        }
        Ok(())
    }
}
enum Event {
    Head(Response),
    Data(Vec<u8>),
    Done(Result<()>),
}
impl Request {
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
    pub fn bytes(mut self, data: Vec<u8>) -> Self {
        self.body = Body::Bytes(data);
        self
    }
    pub fn file(mut self, path: &Path, offset: u64, len: u32) -> Self {
        self.body = Body::File(path.into(), offset, len);
        self
    }
    pub fn send(self, c: &Cancel, cap: usize) -> Result<Response> {
        let mut body = Vec::new();
        let mut res = self.run(c, cap, &mut body, &mut |_, _| {})?;
        res.body = body;
        Ok(res)
    }
    pub fn stream(self, c: &Cancel, w: &mut dyn Write, p: Progress) -> Result<Response> {
        let full = self.method == "GET" && !self.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("range"));
        let response = self.run(c, usize::MAX, w, p)?;
        // Part of a file, or nothing yet, would look like all of it.
        if full && !matches!(response.status, 200 | 203) {
            return Err(Error::Other("The download was incomplete.".into()));
        }
        Ok(response)
    }
    fn run(mut self, c: &Cancel, cap: usize, w: &mut dyn Write, p: Progress) -> Result<Response> {
        c.check()?;
        // Never close a synchronous handle underneath WinHTTP. On cancellation the
        // caller drops the receiver immediately. The worker owns all outstanding I/O.
        let (tx, rx) = sync_channel(2);
        let flag = c.clone();
        thread::Builder::new()
            .spawn(move || {
                let result = self.transfer(&flag, cap, &tx);
                let _ = tx.send(Event::Done(result));
            })
            .map_err(io)?;
        let mut response = Response::default();
        let mut count = 0;
        let mut total = None;
        loop {
            c.check()?;
            match rx.recv_timeout(Duration::from_millis(80)) {
                Ok(Event::Head(head)) => {
                    total = head.header("Content-Length").and_then(|s| s.parse().ok());
                    response = head;
                }
                Ok(Event::Data(mut data)) => {
                    let result = w.write_all(&data);
                    crate::secrets::wipe(&mut data);
                    result.map_err(io)?;
                    count += data.len() as u64;
                    p(count, total);
                }
                Ok(Event::Done(result)) => {
                    result?;
                    return Ok(response);
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(_) => return Err(invalid()),
            }
        }
    }
    fn transfer(&mut self, c: &Cancel, cap: usize, tx: &SyncSender<Event>) -> Result<()> {
        let mut url = Url::parse(&self.url)?;
        if !matches!(
            self.method.as_str(),
            "GET" | "POST" | "PUT" | "PATCH" | "DELETE"
        ) {
            return Err(invalid());
        }
        let session = self.client.session()?;
        let mut retries = 0;
        for _ in 0..12 {
            c.check()?;
            let (_conn, request, response) = self.start(&session, &url, c)?;
            let status = response.status;
            if matches!(status, 301 | 302 | 303 | 307 | 308)
                && response.header("Location").is_some()
            {
                let next = url.redirect(response.header("Location").unwrap_or_default())?;
                if status == 303 || matches!(status, 301 | 302) && self.method == "POST" {
                    self.method = "GET".into();
                    self.body = Body::Bytes(vec![]);
                    self.headers
                        .retain(|(k, _)| !k.to_ascii_lowercase().starts_with("content-"));
                }
                if (url.secure, &url.host, url.port) != (next.secure, &next.host, next.port) {
                    if self.method != "GET" || !matches!(&self.body,Body::Bytes(v) if v.is_empty())
                    {
                        return Err(invalid());
                    }
                    self.headers.retain(|(k, _)| {
                        k.eq_ignore_ascii_case("accept") || k.eq_ignore_ascii_case("range")
                    });
                }
                url = next;
                continue;
            }
            if (500..600).contains(&status)
                && matches!(self.method.as_str(), "GET" | "PUT" | "DELETE")
                && retries < 2
            {
                retries += 1;
                thread::sleep(Duration::from_millis(150 * retries));
                continue;
            }
            if !(200..300).contains(&status)
                && status != 304
                && !(status == 308 && self.method == "PUT")
            {
                let mut body = Vec::new();
                if matches!(status, 400 | 403) {
                    while body.len() < 65536 {
                        let data = read(&request, c)?;
                        if data.is_empty() {
                            break;
                        }
                        body.extend(data)
                    }
                }
                return Err(status_error(&response, &body));
            }
            tx.send(Event::Head(response))
                .map_err(|_| Error::Cancelled)?;
            let mut left = cap;
            loop {
                let data = read(&request, c)?;
                if data.is_empty() {
                    return Ok(());
                }
                left = left.checked_sub(data.len()).ok_or_else(limit)?;
                tx.send(Event::Data(data)).map_err(|_| Error::Cancelled)?;
            }
        }
        Err(Error::Other("Too many redirects.".into()))
    }
    fn start(
        &self,
        session: &Session,
        url: &Url,
        c: &Cancel,
    ) -> Result<(Handle, Handle, Response)> {
        let mut headers = String::new();
        for (key, value) in &self.headers {
            if key.is_empty()
                || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                || value.chars().any(char::is_control)
                || matches!(
                    key.to_ascii_lowercase().as_str(),
                    "host" | "content-length" | "transfer-encoding" | "user-agent"
                )
            {
                return Err(invalid());
            }
            headers.push_str(key);
            headers.push_str(": ");
            headers.push_str(value);
            headers.push_str("\r\n");
        }
        let mut wide: Vec<u16> = headers.encode_utf16().collect();
        crate::secrets::clear(&mut headers);
        let mut flags = WINHTTP_FLAG_ESCAPE_DISABLE;
        if url.secure {
            flags |= WINHTTP_FLAG_SECURE
        }
        let (conn, req) = unsafe {
            let conn = Handle::new(WinHttpConnect(
                (session.0).0,
                &HSTRING::from(&url.host),
                url.port,
                0,
            ))?;
            let req = Handle::new(WinHttpOpenRequest(
                conn.0,
                &HSTRING::from(&self.method),
                &HSTRING::from(&url.path),
                None,
                None,
                std::ptr::null(),
                flags,
            ))?;
            (conn, req)
        };
        req.set(
            WINHTTP_OPTION_DISABLE_FEATURE,
            WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION,
        )?;
        req.set(WINHTTP_OPTION_DECOMPRESSION, 3)?;
        let (mut source, mut left): (Box<dyn Read + '_>, u32) = match &self.body {
            Body::Bytes(data) => (
                Box::new(data.as_slice()),
                data.len().try_into().map_err(|_| invalid())?,
            ),
            Body::File(path, start, len) => {
                let mut f = File::open(path).map_err(io)?;
                f.seek(SeekFrom::Start(*start)).map_err(io)?;
                (Box::new(f), *len)
            }
        };
        c.check()?;
        let sent = unsafe {
            WinHttpSendRequest(
                req.0,
                if wide.is_empty() { None } else { Some(&wide) },
                None,
                0,
                left,
                0,
            )
        };
        for unit in &mut wide {
            unsafe { std::ptr::write_volatile(unit, 0) }
        }
        sent.map_err(offline)?;
        let mut buf = vec![0; 65536.min(left as usize)];
        while left > 0 {
            c.check()?;
            let n = buf.len().min(left as usize);
            source.read_exact(&mut buf[..n]).map_err(io)?;
            let mut written = 0;
            while written < n {
                c.check()?;
                let mut size = 0;
                unsafe {
                    WinHttpWriteData(
                        req.0,
                        Some(buf[written..].as_ptr().cast()),
                        (n - written) as u32,
                        &mut size,
                    )
                    .map_err(offline)?;
                }
                if size == 0 {
                    return Err(invalid());
                }
                written += size as usize;
            }
            left -= n as u32;
        }
        crate::secrets::wipe(&mut buf);
        c.check()?;
        unsafe {
            WinHttpReceiveResponse(req.0, null_mut()).map_err(offline)?;
        }
        let mut raw = vec![0u16; 65536];
        let mut len = (raw.len() * 2) as u32;
        unsafe {
            WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_RAW_HEADERS_CRLF,
                None,
                Some(raw.as_mut_ptr().cast()),
                &mut len,
                null_mut(),
            )
            .map_err(offline)?;
        }
        let raw = String::from_utf16_lossy(&raw[..len as usize / 2]);
        let mut lines = raw.lines();
        let status = lines
            .next()
            .and_then(|s| s.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok())
            .ok_or_else(invalid)?;
        let headers = lines
            .filter_map(|s| s.split_once(':'))
            .map(|(k, v)| (k.to_owned(), v.trim().to_owned()))
            .collect();
        Ok((
            conn,
            req,
            Response {
                status,
                headers,
                body: vec![],
            },
        ))
    }
}
fn read(req: &Handle, c: &Cancel) -> Result<Vec<u8>> {
    c.check()?;
    let mut data = vec![0; 65536];
    let mut n = 0;
    unsafe {
        WinHttpReadData(req.0, data.as_mut_ptr().cast(), data.len() as u32, &mut n)
            .map_err(offline)?;
    }
    data.truncate(n as usize);
    Ok(data)
}
fn status_error(r: &Response, b: &[u8]) -> Error {
    let retry = r.header("retry-after");
    let reason = String::from_utf8_lossy(b).to_ascii_lowercase();
    match r.status {
        400 if reason.contains("invalid_grant") || reason.contains("invalid_client") => {
            Error::Auth("Sign in again.".into())
        }
        401 => Error::Auth("Sign in again.".into()),
        404 => Error::NotFound("Item not found.".into()),
        429 | 403
            if r.status == 429
                || retry.is_some()
                || r.header("x-ratelimit-remaining") == Some("0")
                || reason.contains("ratelimitexceeded")
                || reason.contains("rate_limit_exceeded")
                || reason.contains("dailylimitexceeded") =>
        {
            Error::RateLimited {
                retry_after_secs: retry.and_then(|s| s.parse().ok()).or_else(|| {
                    r.header("x-ratelimit-reset")?
                        .parse::<i64>()
                        .ok()
                        .map(|t| t.saturating_sub(now()).max(0) as u64)
                }),
            }
        }
        403 => Error::Denied("Access denied.".into()),
        code => Error::Other(format!("The service returned HTTP {code}.")),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::net::TcpListener;
    pub fn server(replies: Vec<String>) -> (String, thread::JoinHandle<Vec<String>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let origin = base.clone();
        let h = thread::spawn(move || {
            let mut log = vec![];
            for reply in replies {
                let (mut stream, _) = l.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut request = vec![];
                let mut buf = [0; 4096];
                loop {
                    let n = stream.read(&mut buf).unwrap();
                    if n == 0 {
                        break;
                    }
                    request.extend_from_slice(&buf[..n]);
                    let raw = String::from_utf8_lossy(&request);
                    if let Some((head, body)) = raw.split_once("\r\n\r\n") {
                        let len = head
                            .lines()
                            .find_map(|s| {
                                s.to_lowercase()
                                    .strip_prefix("content-length: ")?
                                    .parse::<usize>()
                                    .ok()
                            })
                            .unwrap_or(0);
                        if body.len() >= len {
                            break;
                        }
                    }
                }
                log.push(String::from_utf8(request).unwrap());
                let reply = reply.replace("$base", &origin);
                let (head, body) = reply.split_once("\r\n\r\n").unwrap();
                let data = if body == "gzip-fixture" {
                    vec![
                        31, 139, 8, 0, 0, 0, 0, 0, 0, 3, 203, 72, 205, 201, 201, 7, 0, 134, 166,
                        16, 54, 5, 0, 0, 0,
                    ]
                } else {
                    body.as_bytes().to_vec()
                };
                let len = if body == "stall" { 100 } else { data.len() };
                write!(
                    stream,
                    "HTTP/1.1 {head}\r\nConnection: close\r\nContent-Length: {len}\r\n\r\n"
                )
                .unwrap();
                stream.write_all(&data).unwrap();
                if body == "stall" {
                    thread::sleep(Duration::from_secs(2))
                }
            }
            log
        });
        (base, h)
    }
    pub fn ok(body: &str) -> String {
        format!("200 OK\r\n\r\n{body}")
    }
    #[test]
    fn no_content_is_not_a_file() {
        let (base, _) = server(vec!["204 No Content\r\n\r\n".into()]);
        let r = Client::new().request("GET", &base).stream(&Cancel::new(), &mut Vec::new(), &mut |_, _| {});
        assert!(r.is_err());
    }
    #[test]
    fn incomplete_download() {
        let (base, _) = server(vec!["206 Partial Content\r\nContent-Range: bytes 0-1/4\r\n\r\nab".into()]);
        let r = Client::new().request("GET", &base).stream(&Cancel::new(), &mut Vec::new(), &mut |_, _| {});
        assert!(r.is_err());
    }
    #[test]
    fn redirect() {
        let (target, log) = server(vec![ok("done")]);
        let (base, _) = server(vec![format!(
            "302 Found\r\nLocation: {target}/next\r\n\r\n"
        )]);
        let res = Client::new()
            .request("GET", &base)
            .header("Authorization", "Bearer fixture")
            .send(&Cancel::new(), 10)
            .unwrap();
        assert_eq!(res.body, b"done");
        assert!(!log.join().unwrap()[0]
            .to_ascii_lowercase()
            .contains("authorization"));
    }
    #[test]
    fn retry_and_gzip() {
        let (base, h) = server(vec![
            "500 Failed\r\n\r\n".into(),
            "503 Failed\r\n\r\n".into(),
            "200 OK\r\nContent-Encoding: gzip\r\n\r\ngzip-fixture".into(),
        ]);
        let r = Client::new()
            .request("GET", &base)
            .send(&Cancel::new(), 10)
            .unwrap();
        assert_eq!(r.body, b"hello");
        assert_eq!(h.join().unwrap().len(), 3)
    }
    #[test]
    fn cancel_body() {
        let (base, _) = server(vec![ok("stall")]);
        let c = Cancel::new();
        let flag = c.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(250));
            flag.cancel()
        });
        let start = std::time::Instant::now();
        assert_eq!(
            Client::new().request("GET", &base).send(&c, 200).err(),
            Some(Error::Cancelled)
        );
        assert!(start.elapsed() < Duration::from_secs(1))
    }
    #[test]
    fn cap_status_and_privacy() {
        for (reply, expected) in [
            (ok("body"), limit()),
            (
                "403 Forbidden\r\nRetry-After: 10\r\n\r\n".into(),
                Error::RateLimited {
                    retry_after_secs: Some(10),
                },
            ),
            (
                "403 Forbidden\r\n\r\nuserRateLimitExceeded".into(),
                Error::RateLimited {
                    retry_after_secs: None,
                },
            ),
            (
                "400 Bad\r\n\r\ninvalid_grant".into(),
                Error::Auth("Sign in again.".into()),
            ),
            (
                "500 Failed\r\n\r\nprivate-fixture".into(),
                Error::Other("The service returned HTTP 500.".into()),
            ),
        ] {
            let (base, _) = server(vec![reply]);
            let err = Client::new()
                .request("POST", &base)
                .send(&Cancel::new(), 2)
                .err()
                .unwrap();
            assert_eq!(err, expected);
            assert!(!format!("{err:?} {err}").contains("private-fixture"))
        }
    }
    #[test]
    fn range_upload() {
        let (base, h) = server(vec![ok("")]);
        let path = std::env::temp_dir().join(crate::secrets::id().unwrap());
        std::fs::write(&path, b"abcdef").unwrap();
        Client::new()
            .request("PUT", &base)
            .file(&path, 2, 3)
            .send(&Cancel::new(), 16)
            .unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(h.join().unwrap()[0].ends_with("cde"));
    }
    #[test]
    fn urls() {
        for bad in [
            "http://other",
            "https://bad@host",
            "https://host\\bad",
            "https://bad\r\nheader",
        ] {
            assert!(Url::parse(bad).is_err())
        }
        assert!(Url::parse("https://example.org")
            .unwrap()
            .redirect("http://127.0.0.1")
            .is_err());
        assert_eq!(encode("a #%/é"), "a%20%23%25%2F%C3%A9");
    }
}
