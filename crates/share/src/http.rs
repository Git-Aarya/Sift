use super::{
    page,
    server::{random, State},
    zip, Event,
};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    net::{Ipv4Addr, TcpStream},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use windows::{core::HSTRING, Win32::Storage::FileSystem::*};

const LIMIT: usize = 16384;
const TIMEOUT: Duration = Duration::from_secs(20);
const STANDARD:&str="Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nCross-Origin-Resource-Policy: same-origin\r\n";
type Input<'a> = BufReader<&'a TcpStream>;

fn headers(
    mut s: &TcpStream,
    status: u16,
    len: Option<u64>,
    extra: &str,
    close: bool,
) -> io::Result<()> {
    let reason = match status {
        200 => "OK",
        201 => "Created",
        206 => "Partial Content",
        403 => "Forbidden",
        404 => "Not Found",
        408 => "Request Timeout",
        411 => "Length Required",
        416 => "Range Not Satisfiable",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        507 => "Insufficient Storage",
        500 => "Internal Server Error",
        _ => "Bad Request",
    };
    let length = len
        .map(|n| format!("Content-Length: {n}\r\n"))
        .unwrap_or_default();
    let end = if close { "Connection: close\r\n" } else { "" };
    s.write_all(
        format!("HTTP/1.1 {status} {reason}\r\n{STANDARD}{length}{extra}{end}\r\n").as_bytes(),
    )
}
pub(super) fn error(s: &TcpStream, status: u16) -> io::Result<()> {
    headers(s, status, Some(0), "", true)
}

fn read_head(r: &mut Input<'_>, buf: &mut Vec<u8>) -> Result<(), u16> {
    buf.clear();
    let mut start = None;
    loop {
        let timeout = if let Some(t) = start {
            Duration::from_secs(10)
                .checked_sub(Instant::elapsed(&t))
                .filter(|v| !v.is_zero())
                .ok_or(408u16)?
        } else {
            TIMEOUT
        };
        r.get_ref()
            .set_read_timeout(Some(timeout))
            .map_err(|_| 0u16)?;
        let available = r
            .fill_buf()
            .map_err(|_| if buf.is_empty() { 0u16 } else { 408 })?;
        if available.is_empty() {
            return Err(0);
        }
        start.get_or_insert_with(Instant::now);
        let mut count = 0;
        for &b in available {
            count += 1;
            buf.push(b);
            if buf.ends_with(b"\r\n\r\n") {
                r.consume(count);
                return Ok(());
            }
            if buf.len() == LIMIT {
                return Err(431);
            }
        }
        r.consume(count);
    }
}

#[derive(Default)]
struct Request<'a> {
    path: &'a str,
    host: Option<&'a str>,
    origin: Option<&'a str>,
    range: Option<&'a str>,
    length: Option<u64>,
    agent: &'a str,
    head: bool,
    put: bool,
    close: bool,
    expect: bool,
}

fn authorized(candidate: &str, secret: &str) -> bool {
    if candidate.len() != secret.len() {
        return false;
    }
    let mut diff = 0;
    for (a, b) in candidate.bytes().zip(secret.bytes()) {
        diff |= std::hint::black_box(a ^ b);
    }
    diff == 0
}

fn parse<'a>(data: &'a [u8], state: &State) -> Result<Request<'a>, u16> {
    let mut lines = std::str::from_utf8(data).map_err(|_| 400u16)?.split("\r\n");
    let mut fields = lines.next().ok_or(400u16)?.split(' ');
    let method = fields.next().ok_or(400u16)?;
    let (token, path) = fields
        .next()
        .and_then(|p| p.strip_prefix('/'))
        .and_then(|p| p.split_once('/'))
        .ok_or(404u16)?;
    if !authorized(token, &state.token) {
        return Err(404);
    }
    let mut req = Request {
        path,
        ..Default::default()
    };
    match method {
        "GET" => (),
        "HEAD" => req.head = true,
        "PUT" => req.put = true,
        _ => return Err(404),
    }
    match fields.next() {
        Some("HTTP/1.1") => (),
        Some("HTTP/1.0") => req.close = true,
        _ => return Err(400),
    }
    if fields.next().is_some() {
        return Err(400);
    }
    for line in lines.take_while(|l| !l.is_empty()) {
        let (name, raw) = line.split_once(':').ok_or(400u16)?;
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            || raw.bytes().any(|b| b.is_ascii_control() && b != 9)
        {
            return Err(400);
        }
        let value = raw.trim_matches([' ', '\t']);
        match name.to_ascii_lowercase().as_str() {
            "host" => {
                if req.host.replace(value).is_some() {
                    return Err(403);
                }
            }
            "origin" => {
                if req.origin.replace(value).is_some() {
                    return Err(403);
                }
            }
            "user-agent" => req.agent = value,
            "range" => {
                if req.range.replace(value).is_some() {
                    return Err(400);
                }
            }
            "connection" => {
                req.close |= value
                    .split(',')
                    .any(|s| s.trim().eq_ignore_ascii_case("close"))
            }
            "transfer-encoding" => return Err(400),
            "content-length" => {
                if req.length.is_some() || !value.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(400);
                }
                req.length = Some(value.parse().map_err(|_| 400u16)?);
            }
            "expect" => {
                if value.eq_ignore_ascii_case("100-continue") {
                    req.expect = true
                } else {
                    return Err(400);
                }
            }
            _ => (),
        }
    }
    if req.host != Some(&state.host)
        || req.put
            && req
                .origin
                .is_some_and(|v| v != format!("http://{}", state.host))
    {
        return Err(403);
    }
    if !req.put && (req.length.unwrap_or(0) != 0 || req.expect) {
        return Err(400);
    }
    Ok(req)
}

pub(super) fn serve(state: &State, mut s: &TcpStream, ip: Ipv4Addr) -> io::Result<()> {
    let mut r = BufReader::new(s);
    let mut buf = Vec::new();
    while !state.stopped() {
        match read_head(&mut r, &mut buf) {
            Ok(()) => (),
            Err(0) => break,
            Err(n) => return error(s, n),
        }
        let req = match parse(&buf, state) {
            Ok(q) => q,
            Err(n) => return error(s, n),
        };
        let Some(_active) = state.begin(ip, req.agent) else {
            break;
        };
        if req.put {
            let Some((dir, name)) = state
                .offer
                .into
                .as_deref()
                .zip(req.path.strip_prefix("upload/"))
            else {
                return error(s, 404);
            };
            let Some(name) = decode(name).map(|n| clean(&n)).filter(|n| safe(n)) else {
                return error(s, 400);
            };
            let Some(len) = req.length else {
                return error(s, 411);
            };
            s.set_read_timeout(Some(TIMEOUT))?;
            match upload(&mut r, state, dir, &name, len, req.expect) {
                Ok(path) => {
                    (state.tell)(Event::Received { path });
                    headers(s, 201, Some(0), "", req.close)?
                }
                Err(e) => {
                    let status = if e.kind() == io::ErrorKind::StorageFull {
                        507
                    } else {
                        500
                    };
                    (state.tell)(Event::Failed {
                        name,
                        why: plainly(&e),
                    });
                    return error(s, status);
                }
            }
        } else if req.path.is_empty() {
            let nonce = random()?;
            let html = page::render(&state.offer, &nonce);
            headers(s,200,Some(html.len() as u64),&format!("Content-Type: text/html; charset=utf-8\r\nContent-Security-Policy: default-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'; img-src 'self'; media-src 'self'; connect-src 'self'; script-src 'nonce-{nonce}'; style-src 'nonce-{nonce}'\r\n"),req.close)?;
            if !req.head {
                s.write_all(html.as_bytes())?;
            }
        } else if download(s, state, &req)? {
            break;
        }
        if req.close {
            break;
        }
    }
    Ok(())
}

pub fn encode(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char)
        } else {
            out.push_str(&format!("%{b:02X}"))
        }
    }
    out
}
fn decode(value: &str) -> Option<String> {
    let mut buf = Vec::new();
    let mut it = value.bytes();
    while let Some(b) = it.next() {
        buf.push(if b == b'%' {
            let hi = (it.next()? as char).to_digit(16)?;
            (hi * 16 + (it.next()? as char).to_digit(16)?) as u8
        } else {
            b
        })
    }
    String::from_utf8(buf).ok()
}
/// Other systems allow a few characters in names that Windows doesn't. Marks that turn the
/// direction of writing around can make a program look like a picture, so they go.
fn clean(name: &str) -> String {
    name.chars()
        .filter(|c| !matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .map(|c| if r#"<>:"|?*"#.contains(c) { '_' } else { c })
        .collect()
}
/// What went wrong, for someone who doesn't know what a socket is.
fn plainly(e: &io::Error) -> String {
    use io::ErrorKind::*;
    match e.kind() {
        ConnectionReset | ConnectionAborted | BrokenPipe | UnexpectedEof | NotConnected => {
            "The other device stopped the transfer.".into()
        }
        TimedOut | WouldBlock => "The other device stopped answering.".into(),
        StorageFull => "There isn't enough space on this drive.".into(),
        PermissionDenied => "Windows doesn't allow it.".into(),
        NotFound => "It isn't there any more.".into(),
        _ => e.to_string(),
    }
}
pub fn safe(name: &str) -> bool {
    if name.is_empty()
        || name.encode_utf16().count() > 255
        || name.ends_with([' ', '.'])
        || name
            .chars()
            .any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c))
    {
        return false;
    }
    let base = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    if matches!(
        &*base,
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) {
        return false;
    }
    !base
        .strip_prefix("COM")
        .or_else(|| base.strip_prefix("LPT"))
        .is_some_and(|d| d.chars().count() == 1 && "0123456789¹²³".contains(d))
}

pub fn unique(name: &str, n: usize, dir: bool) -> String {
    if n == 1 {
        return name.to_owned();
    }
    let (stem, ext) = if dir {
        (name, "")
    } else {
        name.rfind('.')
            .filter(|&i| i > 0)
            .map_or((name, ""), |i| name.split_at(i))
    };
    let suffix = format!(" ({n})");
    let room = 255 - suffix.len();
    let (mut stem, ext) = if ext.encode_utf16().count() >= room {
        (name, "")
    } else {
        (stem, ext)
    };
    let mut length = stem.encode_utf16().count() + ext.encode_utf16().count();
    while length > room {
        let Some(c) = stem.chars().next_back() else { break };
        stem = &stem[..stem.len() - c.len_utf8()];
        length -= c.len_utf16();
    }
    format!("{stem}{suffix}{ext}")
}
pub fn open(path: &Path) -> io::Result<File> {
    // Pin the directory while walking it. A junction in its place could lead outside the offer.
    let get = |flags: FILE_FLAGS_AND_ATTRIBUTES| {
        OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
            .custom_flags(flags.0)
            .open(path)
    };
    let file = get(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)?;
    let meta = file.metadata()?;
    if meta.file_type().is_symlink() {
        return Err(io::Error::other("Links cannot be shared."));
    }
    // What OneDrive looks after has a reparse point as well. Opened like this, Windows fetches it
    // when it isn't on this PC yet.
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return get(FILE_FLAG_BACKUP_SEMANTICS);
    }
    Ok(file)
}
struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn upload(
    r: &mut Input<'_>,
    state: &State,
    dir: &Path,
    name: &str,
    len: u64,
    expect: bool,
) -> io::Result<PathBuf> {
    let _dir = open(dir)?;
    let mut free = 0;
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(dir.as_os_str()), Some(&mut free), None, None)? }
    if len > free {
        return Err(io::ErrorKind::StorageFull.into());
    }
    let path = dir.join(format!(".sift-{}.part", random()?));
    let file = File::create_new(&path)?;
    let temp = Temp(path);
    let mut file = file;
    if expect {
        let mut s = *r.get_ref();
        s.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?
    }
    let mut progress = Progress::new(state, name, len, true);
    progress.copy(r, &mut file, len)?;
    file.flush()?;
    drop(file);
    for n in 1..=10000 {
        progress.check()?;
        let dst = dir.join(unique(name, n, false));
        match unsafe {
            MoveFileW(
                &HSTRING::from(temp.0.as_os_str()),
                &HSTRING::from(dst.as_os_str()),
            )
        } {
            Ok(()) => return Ok(dst),
            Err(e) => {
                let e: io::Error = e.into();
                if e.kind() != io::ErrorKind::AlreadyExists && !dst.exists() {
                    return Err(e);
                }
            }
        }
    }
    Err(io::Error::other("Too many files have this name."))
}

pub struct Progress<'a> {
    state: &'a State,
    name: &'a str,
    total: u64,
    received: bool,
    /// Nothing is said about what a browser fetches only to show the page.
    quiet: bool,
    last: Option<Instant>,
    done: u64,
    buf: Vec<u8>,
}
impl<'a> Progress<'a> {
    fn new(state: &'a State, name: &'a str, total: u64, received: bool) -> Self {
        Self {
            state,
            name,
            total,
            received,
            quiet: false,
            last: None,
            done: 0,
            buf: vec![0; 128 * 1024],
        }
    }
    /// Something in a folder that couldn't be read. The rest is still sent.
    pub fn skipped(&self, name: &str, e: &io::Error) {
        (self.state.tell)(Event::Failed {
            name: name.to_owned(),
            why: plainly(e),
        });
    }
    pub fn check(&self) -> io::Result<()> {
        if self.state.stopped() {
            Err(io::Error::other("Sharing stopped."))
        } else {
            Ok(())
        }
    }
    pub fn copy(&mut self, mut r: impl Read, mut w: impl Write, mut len: u64) -> io::Result<()> {
        while len != 0 {
            self.check()?;
            let n = len.min(self.buf.len() as u64) as usize;
            let n = r.read(&mut self.buf[..n])?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            w.write_all(&self.buf[..n])?;
            len -= n as u64;
            self.done += n as u64;
            if !self.quiet
                && self
                    .last
                    .is_none_or(|t| t.elapsed() >= Duration::from_millis(125))
            {
                let (name, bytes, total) = (self.name.to_owned(), self.done, self.total);
                (self.state.tell)(if self.received {
                    Event::Receiving { name, bytes, total }
                } else {
                    Event::Sending { name, bytes, total }
                });
                self.last = Some(Instant::now())
            }
        }
        Ok(())
    }
}

pub fn mime(name: &str) -> &'static str {
    match name
        .rsplit_once('.')
        .map(|(_, x)| x.to_ascii_lowercase())
        .as_deref()
        .unwrap_or_default()
    {
        "jpeg" | "jpg" | "jpe" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "avif" => "image/avif",
        "tif" | "tiff" => "image/tiff",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "m4a" => "audio/mp4",
        "ogg" => "audio/ogg",
        "txt" | "md" | "log" => "text/plain",
        "csv" => "text/csv",
        "json" => "application/json",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "7z" => "application/x-7z-compressed",
        "gz" => "application/gzip",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "doc" => "application/msword",
        "xls" => "application/vnd.ms-excel",
        "ppt" => "application/vnd.ms-powerpoint",
        _ => "application/octet-stream",
    }
}
fn disposition(name: &str, inline: bool) -> String {
    let kind = mime(name);
    let mode = if inline
        && (kind.starts_with("image/") || kind.starts_with("video/") || kind.starts_with("audio/"))
    {
        "inline"
    } else {
        "attachment"
    };
    let ascii: String = name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || " .-_()".contains(ch) {
                ch
            } else {
                '_'
            }
        })
        .collect();
    format!("Content-Type: {kind}\r\nContent-Disposition: {mode}; filename=\"{ascii}\"; filename*=UTF-8''{}\r\nContent-Security-Policy: default-src 'none'; sandbox\r\n",encode(name))
}

fn range(value: &str, size: u64) -> Option<(u64, u64)> {
    let (unit, spec) = value.split_once('=')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    let number = |v: &str| {
        if v.bytes().all(|b| b.is_ascii_digit()) {
            v.parse::<u64>().ok()
        } else {
            None
        }
    };
    let (start, end) = if a.is_empty() {
        (size.saturating_sub(number(b)?), size)
    } else {
        (
            number(a)?,
            if b.is_empty() {
                size
            } else {
                number(b)?.saturating_add(1).min(size)
            },
        )
    };
    (end > start).then_some((start, end))
}

pub fn filename(p: &Path) -> String {
    p.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}
fn download(s: &TcpStream, state: &State, q: &Request<'_>) -> io::Result<bool> {
    let files = &state.offer.files;
    let (paths, name, inline, zipped) = if q.path == "all.zip" && !files.is_empty() {
        (files.as_slice(), "All files.zip".to_string(), false, true)
    } else {
        let Some((kind, id)) = q.path.split_once('/').and_then(|(kind, rest)| {
            let id = rest.split_once('/')?.0.parse::<usize>().ok()?;
            matches!(kind, "f" | "view").then_some((kind, id))
        }) else {
            error(s, 404)?;
            return Ok(true);
        };
        let Some(path) = files.get(id) else {
            error(s, 404)?;
            return Ok(true);
        };
        let dir = path.is_dir();
        let mut name = filename(path);
        if dir {
            name.push_str(".zip")
        }
        (std::slice::from_ref(path), name, kind == "view", dir)
    };
    let mut extra = disposition(&name, inline);
    let result = if zipped {
        // Close-delimited responses let us stream without scanning the directory twice.
        headers(s, 200, None, &extra, true)?;
        if q.head {
            return Ok(true);
        }
        zip::send(s, paths, &mut Progress::new(state, &name, 0, false))
    } else {
        let mut file = match open(&paths[0]) {
            Ok(f) if f.metadata()?.is_file() => f,
            _ => {
                (state.tell)(Event::Failed {
                    name,
                    why: "The file is unavailable.".into(),
                });
                error(s, 404)?;
                return Ok(true);
            }
        };
        let size = file.metadata()?.len();
        extra.push_str("Accept-Ranges: bytes\r\n");
        let (status, len) = if let Some(value) = q.range.filter(|_| !q.head) {
            let Some((start, end)) = range(value, size) else {
                headers(
                    s,
                    416,
                    Some(0),
                    &format!("Content-Range: bytes */{size}\r\n"),
                    true,
                )?;
                return Ok(true);
            };
            extra.push_str(&format!(
                "Content-Range: bytes {start}-{}/{size}\r\n",
                end - 1
            ));
            file.seek(SeekFrom::Start(start))?;
            (206, end - start)
        } else {
            (200, size)
        };
        headers(s, status, Some(len), &extra, q.close)?;
        if q.head {
            return Ok(q.close);
        }
        let mut progress = Progress::new(state, &name, len, false);
        progress.quiet = inline;
        progress.copy(file, s, len)
    };
    match result {
        _ if inline => result.map(|()| q.close),
        Ok(()) => {
            (state.tell)(Event::Sent { name });
            Ok(zipped)
        }
        Err(e) => {
            (state.tell)(Event::Failed {
                name,
                why: plainly(&e),
            });
            Err(e)
        }
    }
}
