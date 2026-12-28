//! Read-only IMAP over TLS. Commands and response parsing also run against
//! scripted streams, without any account or network access.
use crate::*;
use schannel::{
    schannel_cred::{Direction, Protocol, SchannelCred},
    tls_stream::{Builder, TlsStream},
};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpStream, ToSocketAddrs},
    sync::{
        mpsc::{sync_channel, RecvTimeoutError, SyncSender},
        Mutex,
    },
    thread,
    time::{Duration, Instant},
};
fn bad() -> Error {
    Error::Other("The mail server sent an unexpected reply.".into())
}
fn offline(_: std::io::Error) -> Error {
    Error::Offline("Could not reach the mail server.".into())
}
fn auth() -> Error {
    Error::Auth("Mail sign-in failed. Check the address and app password.".into())
}
pub fn guess_host(address: &str) -> Option<&'static str> {
    Some(
        match address.rsplit_once('@')?.1.to_ascii_lowercase().as_str() {
            "gmail.com" | "googlemail.com" => "imap.gmail.com",
            "icloud.com" | "me.com" | "mac.com" => "imap.mail.me.com",
            "yahoo.com" | "yahoo.co.uk" | "ymail.com" | "rocketmail.com" => "imap.mail.yahoo.com",
            "aol.com" => "imap.aol.com",
            "fastmail.com" | "fastmail.fm" => "imap.fastmail.com",
            "zoho.com" => "imap.zoho.com",
            "gmx.com" | "gmx.net" | "gmx.de" => "imap.gmx.net",
            "mail.com" => "imap.mail.com",
            "yandex.com" | "yandex.ru" => "imap.yandex.com",
            "qq.com" => "imap.qq.com",
            _ => return None,
        },
    )
}
fn gmail(host: &str) -> bool {
    matches!(
        host.split(':')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "imap.gmail.com" | "imap.googlemail.com"
    )
}
fn quote(s: &str) -> Result<String> {
    if s.contains(['\r', '\n', '\0']) {
        return Err(bad());
    }
    Ok(format!(
        "\"{}\"",
        s.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}
#[derive(Debug)]
enum Node {
    Nil,
    Atom(Vec<u8>),
    List(Vec<Node>),
}
impl Node {
    fn bytes(&self) -> &[u8] {
        if let Self::Atom(v) = self {
            v
        } else {
            &[]
        }
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(self.bytes()).into_owned()
    }
    fn list(&self) -> &[Node] {
        if let Self::List(v) = self {
            v
        } else {
            &[]
        }
    }
    fn at(&self, i: usize) -> &Node {
        self.list().get(i).unwrap_or(&Self::Nil)
    }
    fn is(&self, s: &str) -> bool {
        self.bytes().eq_ignore_ascii_case(s.as_bytes())
    }
    fn attr(&self, name: &str) -> &Node {
        self.list()
            .chunks_exact(2)
            .find(|p| p[0].is(name))
            .map_or(&Self::Nil, |p| &p[1])
    }
}
// A literal is length-delimited and may itself contain CRLF, quotes or parentheses.
fn response(r: &mut impl BufRead) -> Result<Node> {
    let mut stack = vec![vec![]];
    let mut budget = 16usize << 20;
    loop {
        let mut line = vec![];
        r.take(budget as u64)
            .read_until(b'\n', &mut line)
            .map_err(offline)?;
        if !line.ends_with(b"\r\n") {
            return Err(bad());
        }
        budget -= line.len();
        line.truncate(line.len() - 2);
        let mut i = 0;
        let mut more = false;
        while i < line.len() {
            let b = line[i];
            i += 1;
            let node = match b {
                b' ' | b'\t' => continue,
                b'(' => {
                    if stack.len() >= 64 {
                        return Err(bad());
                    }
                    stack.push(vec![]);
                    continue;
                }
                b')' => Node::List(stack.pop().ok_or_else(bad)?),
                b'"' => {
                    let mut v = vec![];
                    loop {
                        let ch = *line.get(i).ok_or_else(bad)?;
                        i += 1;
                        if ch == b'"' {
                            break;
                        }
                        if ch == b'\\' {
                            v.push(*line.get(i).ok_or_else(bad)?);
                            i += 1
                        } else {
                            v.push(ch)
                        }
                    }
                    Node::Atom(v)
                }
                b'{' => {
                    let len = std::str::from_utf8(&line[i..])
                        .ok()
                        .and_then(|v| v.strip_suffix('}'))
                        .and_then(|v| v.trim_end_matches('+').parse::<usize>().ok())
                        .ok_or_else(bad)?;
                    budget = budget.checked_sub(len).ok_or_else(bad)?;
                    let mut v = vec![0; len];
                    r.read_exact(&mut v).map_err(offline)?;
                    more = true;
                    i = line.len();
                    Node::Atom(v)
                }
                _ => {
                    let start = i - 1;
                    while i < line.len() && !b" \t()".contains(&line[i]) {
                        i += 1
                    }
                    let atom = &line[start..i];
                    if atom.eq_ignore_ascii_case(b"NIL") {
                        Node::Nil
                    } else {
                        Node::Atom(atom.to_vec())
                    }
                }
            };
            budget = budget.checked_sub(16).ok_or_else(bad)?;
            let current = stack.last_mut().ok_or_else(bad)?;
            current.push(node);
            // Status response text is free-form, including unmatched punctuation.
            if stack.len() == 1
                && stack[0].len() == 2
                && ["OK", "NO", "BAD", "BYE", "PREAUTH"]
                    .iter()
                    .any(|k| stack[0][1].is(k))
            {
                stack[0].push(Node::Atom(line[i..].to_owned()));
                break;
            }
        }
        if !more {
            if stack.len() != 1 || stack[0].len() < 2 {
                return Err(bad());
            }
            return Ok(Node::List(stack.pop().ok_or_else(bad)?));
        }
    }
}
struct Session<S> {
    stream: BufReader<S>,
    sequence: u32,
    folder: String,
    validity: String,
}
impl<S: Read + Write> Session<S> {
    fn login(stream: S, user: &str, password: &str, c: &Cancel) -> Result<Self> {
        let mut s = Self {
            stream: BufReader::new(stream),
            sequence: 0,
            folder: String::new(),
            validity: String::new(),
        };
        let greeting = response(&mut s.stream)?;
        if !greeting.at(0).is("*") || !greeting.at(1).is("OK") {
            return Err(auth());
        }
        let mut pass = quote(password)?;
        let mut cmd = format!("LOGIN {} {pass}", quote(user)?);
        secrets::clear(&mut pass);
        let result = s.command(&cmd, c);
        secrets::clear(&mut cmd);
        match result {
            Err(Error::Denied(_)) => Err(auth()),
            Err(e) => Err(e),
            Ok(_) => Ok(s),
        }
    }
    fn command(&mut self, cmd: &str, c: &Cancel) -> Result<Vec<Node>> {
        c.check()?;
        self.sequence = self.sequence.wrapping_add(1);
        let tag = format!("A{}", self.sequence);
        let stream = self.stream.get_mut();
        write!(stream, "{tag} {cmd}\r\n")
            .and_then(|_| stream.flush())
            .map_err(offline)?;
        let mut rows = vec![];
        let mut replies = self.stream.by_ref().take(32 << 20);
        loop {
            c.check()?;
            let row = response(&mut replies)?;
            if row.at(0).is(&tag) {
                return if row.at(1).is("OK") {
                    Ok(rows)
                } else {
                    Err(Error::Denied(
                        "The mail server refused this request.".into(),
                    ))
                };
            }
            if row.at(1).is("BYE") {
                return Err(Error::Offline(
                    "The mail server closed the connection.".into(),
                ));
            }
            if !row.at(0).is("*") || rows.len() >= 10000 {
                return Err(bad());
            }
            rows.push(row)
        }
    }
    fn folders(&mut self, c: &Cancel) -> Result<Vec<(String, bool)>> {
        let rows = self.command("LIST \"\" \"*\"", c)?;
        Ok(rows
            .iter()
            .filter(|r| r.at(1).is("LIST") && !r.at(2).list().iter().any(|v| v.is("\\Noselect")))
            .map(|r| (r.at(4).text(), r.at(2).list().iter().any(|v| v.is("\\All"))))
            .collect())
    }
    fn examine(&mut self, folder: &str, c: &Cancel) -> Result<()> {
        let rows = self.command(&format!("EXAMINE {}", quote(folder)?), c)?;
        self.validity = rows
            .iter()
            .filter(|r| r.at(1).is("OK"))
            .find_map(|r| {
                let text = r.at(2).text().to_ascii_uppercase();
                Some(
                    text.split_once("[UIDVALIDITY ")?
                        .1
                        .split_once(']')?
                        .0
                        .to_owned(),
                )
            })
            .unwrap_or_default();
        self.folder = folder.to_owned();
        Ok(())
    }
}
fn charset(bytes: &[u8], name: &str) -> String {
    use windows::Win32::Globalization::{MultiByteToWideChar, MULTI_BYTE_TO_WIDE_CHAR_FLAGS};
    let name = name.to_ascii_lowercase();
    let code = match name.as_str() {
        "iso-8859-1" | "latin1" => 1252,
        "iso-8859-2" => 28592,
        "iso-8859-15" => 28605,
        "koi8-r" => 20866,
        "gb2312" | "gbk" => 936,
        "gb18030" => 54936,
        "big5" => 950,
        "shift_jis" | "shift-jis" => 932,
        "euc-kr" => 949,
        "euc-jp" => 51932,
        "iso-2022-jp" => 50220,
        _ => name
            .strip_prefix("windows-")
            .or_else(|| name.strip_prefix("cp"))
            .and_then(|v| v.parse().ok())
            .unwrap_or(65001),
    };
    if code != 65001 && !bytes.is_empty() {
        let mut out = vec![0; bytes.len() * 2];
        let n = unsafe {
            MultiByteToWideChar(
                code,
                MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
                bytes,
                Some(&mut out),
            )
        };
        if n > 0 {
            return String::from_utf16_lossy(&out[..n as usize]);
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}
fn hex(b: u8) -> Option<u8> {
    (b as char).to_digit(16).map(|x| x as u8)
}
#[derive(Default)]
struct Decoder {
    carry: Vec<u8>,
    ended: bool,
}
impl Decoder {
    fn chunk(&mut self, encoding: &str, input: &[u8], end: bool) -> Result<Vec<u8>> {
        let mut data = std::mem::take(&mut self.carry);
        data.extend_from_slice(input);
        let mut out = Vec::new();
        match encoding.to_ascii_lowercase().as_str() {
            "base64" => {
                data.retain(|b| !b.is_ascii_whitespace());
                for group in data.chunks(4) {
                    if self.ended {
                        return Err(bad());
                    }
                    if group.len() < 4 && !end {
                        self.carry.extend(group);
                        break;
                    }
                    let n = group.iter().position(|b| *b == b'=').unwrap_or(group.len());
                    if n < 2 || group[n..].iter().any(|b| *b != b'=') {
                        return Err(bad());
                    }
                    self.ended = n < 4;
                    let mut bits = 0u32;
                    for &b in &group[..n] {
                        let v = match b {
                            b'A'..=b'Z' => b - b'A',
                            b'a'..=b'z' => b - b'a' + 26,
                            b'0'..=b'9' => b - b'0' + 52,
                            b'+' => 62,
                            b'/' => 63,
                            _ => return Err(bad()),
                        };
                        bits = (bits << 6) | v as u32
                    }
                    let bytes = (bits << (6 * (4 - n))).to_be_bytes();
                    out.extend_from_slice(&bytes[1..n])
                }
            }
            "quoted-printable" => {
                let mut i = 0;
                while i < data.len() {
                    if data[i] != b'=' {
                        out.push(data[i]);
                        i += 1;
                        continue;
                    }
                    if data.get(i + 1) == Some(&b'\n') {
                        i += 2;
                        continue;
                    }
                    if i + 3 > data.len() {
                        if end {
                            return Err(bad());
                        }
                        self.carry.extend_from_slice(&data[i..]);
                        break;
                    }
                    if data[i + 1..i + 3] != *b"\r\n" {
                        out.push(
                            hex(data[i + 1]).ok_or_else(bad)? * 16
                                + hex(data[i + 2]).ok_or_else(bad)?,
                        )
                    }
                    i += 3;
                }
            }
            _ => return Ok(data),
        }
        Ok(out)
    }
}
fn utf7(s: &str) -> String {
    let mut parts = s.split('&');
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let Some((b, tail)) = part.split_once('-') else {
            out.push('&');
            out.push_str(part);
            continue;
        };
        if b.is_empty() {
            out.push('&')
        } else if let Ok(bytes) =
            Decoder::default().chunk("base64", b.replace(',', "/").as_bytes(), true)
        {
            let words: Vec<_> = bytes
                .chunks_exact(2)
                .map(|a| u16::from_be_bytes([a[0], a[1]]))
                .collect();
            out.push_str(&String::from_utf16_lossy(&words))
        }
        out.push_str(tail)
    }
    out
}
fn words(input: &str) -> String {
    let mut tail = input;
    let mut out = String::new();
    let mut prior = false;
    while let Some((prefix, rest)) = tail.split_once("=?") {
        let Some((cs, rest)) = rest.split_once('?') else {
            break;
        };
        let Some((enc, rest)) = rest.split_once('?') else {
            break;
        };
        let Some((payload, next)) = rest.split_once("?=") else {
            break;
        };
        let decoded = if enc.eq_ignore_ascii_case("B") {
            Decoder::default().chunk("base64", payload.as_bytes(), true)
        } else if enc.eq_ignore_ascii_case("Q") {
            Decoder::default().chunk(
                "quoted-printable",
                payload.replace('_', " ").as_bytes(),
                true,
            )
        } else {
            break;
        };
        let Ok(bytes) = decoded else { break };
        if !prior || !prefix.trim().is_empty() {
            out.push_str(prefix)
        }
        out.push_str(&charset(&bytes, cs));
        prior = true;
        tail = next
    }
    out.push_str(tail);
    out
}
fn parameter(params: &Node, key: &str) -> Option<String> {
    let mut pieces = vec![];
    for pair in params.list().chunks_exact(2) {
        let name = pair[0].text().to_lowercase();
        if let Some(rest) = name.strip_prefix(&format!("{key}*")) {
            let i = if rest.is_empty() {
                0
            } else if let Ok(i) = rest.trim_end_matches('*').parse::<usize>() {
                i
            } else {
                continue;
            };
            pieces.push((i, name.ends_with('*'), pair[1].bytes()))
        }
    }
    if pieces.is_empty() {
        let s = words(&params.attr(key).text());
        return (!s.is_empty()).then_some(s);
    }
    pieces.sort_by_key(|p| p.0);
    let mut data = vec![];
    let mut cs = "utf-8".to_owned();
    for (n, (index, encoded, mut part)) in pieces.into_iter().enumerate() {
        if n != index {
            return None;
        }
        if encoded && n == 0 {
            let mut fields = part.splitn(3, |b| *b == b'\'');
            cs = String::from_utf8_lossy(fields.next()?).into_owned();
            fields.next()?;
            part = fields.next()?
        }
        let mut i = 0;
        while i < part.len() {
            if encoded && part[i] == b'%' {
                data.push(hex(*part.get(i + 1)?)? * 16 + hex(*part.get(i + 2)?)?);
                i += 3
            } else {
                data.push(part[i]);
                i += 1
            }
        }
    }
    Some(charset(&data, &cs))
}

fn date(s: &str) -> i64 {
    fn parse(s: &str) -> Option<i64> {
        let mut fields = s.split_whitespace();
        let mut date = fields.next()?.split('-');
        let day = date.next()?.parse::<u8>().ok()?;
        let m = date.next()?;
        let month = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ]
        .iter()
        .position(|v| v.eq_ignore_ascii_case(m))?
            + 1;
        let year = date.next()?;
        let time = fields.next()?;
        let tz = fields.next()?.parse::<i32>().ok()? as i64;
        Some(
            github::timestamp(&format!("{year}-{month:02}-{day:02}T{time}"))
                - (tz / 100 * 3600 + tz % 100 * 60),
        )
    }
    parse(s).unwrap_or_default()
}
#[derive(Serialize, Deserialize)]
struct Part {
    folder: String,
    validity: String,
    uid: u32,
    section: String,
    encoding: String,
}
fn attachments(part: &mut Part, node: &Node, meta: &Item, out: &mut Vec<Item>) -> Result<()> {
    if matches!(node.at(0), Node::List(_)) {
        let parent = part.section.clone();
        for (i, child) in node
            .list()
            .iter()
            .take_while(|v| matches!(v, Node::List(_)))
            .enumerate()
        {
            part.section = if parent.is_empty() {
                (i + 1).to_string()
            } else {
                format!("{parent}.{}", i + 1)
            };
            attachments(part, child, meta, out)?;
        }
        part.section = parent;
        return Ok(());
    }
    if part.section.is_empty() {
        part.section = "1".into()
    }
    let message = node.at(0).is("message") && node.at(1).is("rfc822");
    let disp = node.at(if message {
        11
    } else if node.at(0).is("text") {
        9
    } else {
        8
    });
    if node.at(0).is("image") && !node.at(3).bytes().is_empty() && !disp.at(0).is("attachment") {
        return Ok(());
    }
    if let Some(name) = parameter(disp.at(1), "filename")
        .or_else(|| parameter(node.at(2), "name"))
        .filter(|v| !v.is_empty())
    {
        part.encoding = node.at(5).text();
        let size = node.at(6).text().parse::<u64>().ok().map(|n| {
            if node.at(5).is("base64") {
                (n - n / 78 * 2) / 4 * 3
            } else {
                n
            }
        });
        out.push(Item {
            id: serde_json::to_string(part).map_err(|_| bad())?,
            name,
            size,
            ..meta.clone()
        })
    }
    if message {
        let nested = node.at(8);
        if !matches!(nested.at(0), Node::List(_)) {
            part.section.push_str(".1")
        }
        attachments(part, nested, meta, out)?
    }
    Ok(())
}
fn mail_items(rows: Vec<Node>, folder: &str, validity: &str) -> Result<Vec<Item>> {
    let mut items = vec![];
    for row in rows.iter().filter(|v| v.at(2).is("FETCH")) {
        let attrs = row.at(3);
        let body = attrs.attr("BODYSTRUCTURE");
        if body.list().is_empty() {
            continue;
        }
        let uid = attrs.attr("UID").text().parse().map_err(|_| bad())?;
        let env = attrs.attr("ENVELOPE");
        let from = env.at(2).at(0);
        let who = if from.at(0).bytes().is_empty() {
            format!("{}@{}", from.at(2).text(), from.at(3).text())
        } else {
            words(&from.at(0).text())
        };
        let meta = Item {
            who,
            note: words(&env.at(1).text()),
            modified: date(&attrs.attr("INTERNALDATE").text()),
            ..Item::default()
        };
        attachments(
            &mut Part {
                folder: folder.into(),
                validity: validity.into(),
                uid,
                section: String::new(),
                encoding: String::new(),
            },
            body,
            &meta,
            &mut items,
        )?
    }
    items.sort_by_key(|v| std::cmp::Reverse(v.modified));
    Ok(items)
}
impl<S: Read + Write> Session<S> {
    fn list(
        &mut self,
        folder: &str,
        is_gmail: bool,
        c: &Cancel,
        mut send: impl FnMut(Vec<Item>) -> Result<()>,
    ) -> Result<()> {
        let folder = if folder.is_empty() {
            if is_gmail {
                self.folders(c)?
                    .into_iter()
                    .find(|v| v.1)
                    .map(|v| v.0)
                    .unwrap_or_else(|| "INBOX".into())
            } else {
                "INBOX".into()
            }
        } else {
            folder.into()
        };
        self.examine(&folder, c)?;
        let search = if is_gmail {
            "UID SEARCH X-GM-RAW \"has:attachment\""
        } else {
            "UID SEARCH ALL"
        };
        let mut ids = vec![];
        for row in self.command(search, c)? {
            if row.at(1).is("SEARCH") {
                for v in &row.list()[2..] {
                    ids.push(v.text().parse::<u32>().map_err(|_| bad())?)
                }
            }
        }
        ids.sort_unstable_by(|a, b| b.cmp(a));
        ids.dedup();
        for chunk in ids.chunks(100) {
            let set = chunk
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let rows = self.command(
                &format!("UID FETCH {set} (UID ENVELOPE INTERNALDATE BODYSTRUCTURE)"),
                c,
            )?;
            send(mail_items(rows, &folder, &self.validity)?)?;
        }
        Ok(())
    }
    fn download(
        &mut self,
        part: &Part,
        c: &Cancel,
        mut send: impl FnMut(Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        if part.uid == 0
            || part
                .section
                .split('.')
                .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err(bad());
        }
        self.examine(&part.folder, c)?;
        if self.validity != part.validity {
            return Err(Error::NotFound("Refresh this mailbox first.".into()));
        }
        let mut offset = 0u64;
        let mut decoder = Decoder::default();
        const BLOCK: usize = 256 * 1024;
        loop {
            let rows = self.command(
                &format!(
                    "UID FETCH {} (BODY.PEEK[{}]<{offset}.{BLOCK}>)",
                    part.uid, part.section
                ),
                c,
            )?;
            let key = format!("BODY[{}]<{offset}>", part.section);
            let value = rows
                .iter()
                .filter(|v| v.at(2).is("FETCH"))
                .map(|v| v.at(3))
                .filter(|v| v.attr("UID").text() == part.uid.to_string())
                .find_map(|v| {
                    if let Node::Atom(data) = v.attr(&key) {
                        Some(data)
                    } else {
                        None
                    }
                })
                .ok_or_else(|| Error::NotFound("Attachment not found.".into()))?;
            if value.len() > BLOCK {
                return Err(bad());
            }
            let end = value.len() < BLOCK;
            send(decoder.chunk(&part.encoding, value, end)?)?;
            if end {
                return Ok(());
            }
            offset += value.len() as u64
        }
    }
}
type Live = Session<TlsStream<TcpStream>>;
struct Mailbox {
    host: String,
    user: String,
    secret: Secret,
    idle: Mutex<Option<(Instant, Live)>>,
}
fn connect(m: &Mailbox, c: &Cancel) -> Result<Live> {
    c.check()?;
    let (host, port) = match m.host.split_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| bad())?),
        None => (m.host.as_str(), 993),
    };
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
    {
        return Err(bad());
    }
    let mut socket = None;
    for addr in (host, port).to_socket_addrs().map_err(offline)? {
        c.check()?;
        if let Ok(s) = TcpStream::connect_timeout(&addr, Duration::from_secs(10)) {
            socket = Some(s);
            break;
        }
    }
    let socket = socket.ok_or_else(|| Error::Offline("Mail server unavailable.".into()))?;
    socket
        .set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(offline)?;
    socket
        .set_write_timeout(Some(Duration::from_secs(30)))
        .map_err(offline)?;
    let cred = SchannelCred::builder()
        .enabled_protocols(&[Protocol::Tls12, Protocol::Tls13])
        .acquire(Direction::Outbound)
        .map_err(offline)?;
    let stream = Builder::new()
        .domain(host)
        .connect(cred, socket)
        .map_err(|_| Error::Offline("Could not establish a secure mail connection.".into()))?;
    Session::login(stream, &m.user, &m.secret.access, c)
}
#[derive(Clone)]
struct Imap(Arc<Mailbox>);
enum Event {
    Batch(Vec<Item>),
    Data(Vec<u8>),
    Folders(Vec<Choice>),
    Done(Result<()>),
}
impl Imap {
    fn new(host: &str, user: &str, secret: Secret) -> Self {
        Self(Arc::new(Mailbox {
            host: host.into(),
            user: user.into(),
            secret,
            idle: Mutex::default(),
        }))
    }
    fn run(
        &self,
        c: &Cancel,
        work: impl FnOnce(&mut Live, &Cancel, &SyncSender<Event>) -> Result<()> + Send + 'static,
        mut receive: impl FnMut(Event) -> Result<()>,
    ) -> Result<()> {
        c.check()?;
        let m = self.0.clone();
        let flag = c.clone();
        let (tx, rx) = sync_channel(2);
        thread::Builder::new()
            .spawn(move || {
                let result = (|| {
                    let cached = m.idle.lock().map_err(|_| bad())?.take();
                    let mut session = match cached {
                        Some((time, mut s)) if time.elapsed() < Duration::from_secs(60) => {
                            if s.command("NOOP", &flag).is_ok() {
                                s
                            } else {
                                connect(&m, &flag)?
                            }
                        }
                        _ => connect(&m, &flag)?,
                    };
                    work(&mut session, &flag, &tx)?;
                    flag.check()?;
                    let time = Instant::now();
                    *m.idle.lock().map_err(|_| bad())? = Some((time, session));
                    let weak = Arc::downgrade(&m);
                    thread::spawn(move || {
                        thread::sleep(Duration::from_secs(60));
                        if let Some(m) = weak.upgrade() {
                            if let Ok(mut guard) = m.idle.lock() {
                                if guard.as_ref().is_some_and(|v| v.0 == time) {
                                    guard.take();
                                }
                            }
                        }
                    });
                    Ok(())
                })();
                let _ = tx.send(Event::Done(result));
            })
            .map_err(offline)?;
        loop {
            c.check()?;
            match rx.recv_timeout(Duration::from_millis(80)) {
                Ok(Event::Done(result)) => return result,
                Ok(e) => receive(e)?,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(_) => return Err(bad()),
            }
        }
    }
}
pub fn sign_in(
    host: &str,
    user: &str,
    password: &str,
    cancel: &Cancel,
) -> Result<(Account, Secret)> {
    let mut secret = Secret::default();
    secret.access = if gmail(host) {
        password.replace(' ', "")
    } else {
        password.to_owned()
    };
    if user.is_empty() || secret.access.is_empty() {
        return Err(auth());
    }
    Imap::new(host, user, secret.clone()).run(cancel, |_, _, _| Ok(()), |_| Ok(()))?;
    Ok((
        Account {
            id: secrets::id()?,
            service: Service::Imap,
            label: user.into(),
            name: String::new(),
            client_id: String::new(),
            host: host.into(),
            write: false,
        },
        secret,
    ))
}
pub fn open(account: &Account, store: &SecretStore) -> Result<Arc<dyn Provider>> {
    Ok(Arc::new(Imap::new(
        &account.host,
        &account.label,
        store.load(&account.id)?,
    )))
}
impl Provider for Imap {
    fn caps(&self) -> Caps {
        Caps::default()
    }
    fn list(&self, folder: &str, c: &Cancel, sink: Sink) -> Result<()> {
        let folder = folder.to_owned();
        let google = gmail(&self.0.host);
        self.run(
            c,
            move |s, c, tx| {
                s.list(&folder, google, c, |v| {
                    tx.send(Event::Batch(v)).map_err(|_| Error::Cancelled)
                })
            },
            |e| {
                if let Event::Batch(v) = e {
                    sink(v)
                }
                Ok(())
            },
        )
    }
    fn choices(&self, folder: &str, c: &Cancel) -> Result<Vec<Choice>> {
        let current = folder.to_owned();
        let google = gmail(&self.0.host);
        let mut result = vec![];
        self.run(
            c,
            move |s, c, tx| {
                let folders = s.folders(c)?;
                let use_all = google && folders.iter().any(|v| v.1);
                let choices = folders
                    .into_iter()
                    .map(|(folder_id, all)| Choice {
                        label: utf7(&folder_id),
                        current: if current.is_empty() {
                            if use_all {
                                all
                            } else {
                                folder_id.eq_ignore_ascii_case("INBOX")
                            }
                        } else {
                            folder_id == current
                        },
                        folder_id,
                    })
                    .collect();
                tx.send(Event::Folders(choices))
                    .map_err(|_| Error::Cancelled)
            },
            |e| {
                if let Event::Folders(v) = e {
                    result = v
                }
                Ok(())
            },
        )?;
        Ok(result)
    }
    fn download(&self, item: &Item, dest: &Path, c: &Cancel, p: Progress) -> Result<()> {
        let part = serde_json::from_str(&item.id).map_err(|_| bad())?;
        secrets::atomic(dest, |f| {
            let mut n = 0;
            self.run(
                c,
                move |s, c, tx| {
                    s.download(&part, c, |v| {
                        tx.send(Event::Data(v)).map_err(|_| Error::Cancelled)
                    })
                },
                |e| {
                    if let Event::Data(v) = e {
                        f.write_all(&v).map_err(http::io)?;
                        n += v.len() as u64;
                        p(n, item.size)
                    }
                    Ok(())
                },
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Script {
        input: std::io::Cursor<Vec<u8>>,
        output: Vec<u8>,
    }
    impl Read for Script {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            let n = b.len().min(2);
            self.input.read(&mut b[..n])
        }
    }
    impl Write for Script {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.output.extend(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    #[test]
    fn command_budget() {
        let row = format!("* OK {}\r\n", "x".repeat(1 << 20));
        let input = std::io::Cursor::new(format!("* OK ready\r\n{}A1 OK done\r\n", row.repeat(33)).into_bytes());
        assert!(Session::login(Script { input, output: vec![] }, "test", "test", &Cancel::new()).is_err());
    }
    #[test]
    fn read_only() {
        let script = r#"* OK ready
A1 OK begin
* LIST (\All) "/" "All"
A2 OK complete
* 1 EXISTS
* OK [UIDVALIDITY 32] ready
A3 OK opened
* SEARCH 42
A4 OK found
* 2 FETCH (BODYSTRUCTURE (("TEXT" "PLAIN" NIL NIL NIL "7BIT" 4 1)("IMAGE" "PNG" ("NAME" "sig") "id" NIL "BASE64" 12 NIL ("INLINE" NIL))("APPLICATION" "PDF" NIL NIL NIL "BASE64" 4 NIL ("ATTACHMENT" ("FILENAME" {7}
doc.pdf))) "MIXED") UID 42 ENVELOPE (NIL "=?UTF-8?Q?caf=C3=A9?=" (("From" NIL NIL NIL))) INTERNALDATE "01-Jan-2020 05:30:00 +0530")
A5 OK metadata
* OK [UIDVALIDITY 32] ready
A6 OK opened
* 2 FETCH (BODY[3]<0> {4}
YWJj UID 42)
A7 OK done
"#;
        let io = Script {
            input: std::io::Cursor::new(script.replace('\n', "\r\n").into_bytes()),
            output: vec![],
        };
        let c = Cancel::new();
        let mut s = Session::login(io, "test", "a\\\"b", &c).unwrap();
        let mut items = vec![];
        s.list("", true, &c, |v| {
            items.extend(v);
            Ok(())
        })
        .unwrap();
        assert_eq!(items.len(), 1);
        let item = &items[0];
        assert_eq!(item.name, "doc.pdf");
        assert_eq!(item.note, "café");
        assert_eq!(item.who, "From");
        assert_eq!(item.modified, 1577836800);
        let part: Part = serde_json::from_str(&item.id).unwrap();
        assert_eq!(part.section, "3");
        let mut bytes = vec![];
        s.download(&part, &c, |b| {
            bytes.extend(b);
            Ok(())
        })
        .unwrap();
        assert_eq!(bytes, b"abc");
        let commands = String::from_utf8(s.stream.into_inner().output).unwrap();
        let verbs: Vec<_> = commands
            .lines()
            .map(|v| v.split_whitespace().nth(1).unwrap())
            .collect();
        assert_eq!(
            verbs,
            ["LOGIN", "LIST", "EXAMINE", "UID", "UID", "EXAMINE", "UID"]
        );
        assert!(commands.contains("UID SEARCH X-GM-RAW \"has:attachment\""));
        assert!(commands.contains("BODY.PEEK[3]<0.262144>"));
        for forbidden in [
            "SELECT ", "STORE ", "COPY ", "EXPUNGE", "APPEND ", "DELETE ", "BODY[",
        ] {
            assert!(!commands.contains(forbidden))
        }
    }
    #[test]
    fn malformed() {
        for raw in [
            "* 2 FETCH (\r\n",
            "* 2 )\r\n",
            "* 2 ({999999999}\r\n",
            "* 2 \"bad\r\n",
            "* 2 {4}\r\na",
            "",
        ] {
            assert!(response(&mut raw.as_bytes()).is_err())
        }
        let mut s = b"* TEST (NIL \"a\\\"b\" {3}\r\nc)d)\r\n".as_slice();
        let row = response(&mut s).unwrap();
        assert!(matches!(row.at(2).at(0), Node::Nil));
        assert_eq!(row.at(2).at(1).bytes(), b"a\"b");
        assert_eq!(row.at(2).at(2).bytes(), b"c)d");
        assert!(quote("a\r\nDELETE").is_err());
        assert!(guess_host("x@live.com").is_none());
        assert!(gmail("imap.gmail.com:993"))
    }
    #[test]
    fn names() {
        assert_eq!(words("=?UTF-8?Q?abc_?=  =?utf-8?B?ZGVm?="), "abc def");
        assert_eq!(utf7("A&-B/&ZeVnLIqe-"), "A&B/日本語");
        let row = response(
            &mut b"* A (filename*1* \"%A9.pdf\" filename*0* \"utf-8''caf%C3\")\r\n".as_slice(),
        )
        .unwrap();
        assert_eq!(parameter(row.at(2), "filename").unwrap(), "café.pdf");
        assert_eq!(charset(b"\xe9", "iso-8859-1"), "é")
    }
    #[test]
    fn chunked() {
        for (encoding, encoded, expected) in [
            ("base64", "YWJj\r\nZA==", "abcd"),
            ("quoted-printable", "a=\r\nb=3Dc", "ab=c"),
        ] {
            for split in 0..=encoded.len() {
                let mut decoder = Decoder::default();
                let mut out = decoder
                    .chunk(encoding, &encoded.as_bytes()[..split], false)
                    .unwrap();
                out.extend(
                    decoder
                        .chunk(encoding, &encoded.as_bytes()[split..], true)
                        .unwrap(),
                );
                assert_eq!(out, expected.as_bytes())
            }
        }
    }
}
