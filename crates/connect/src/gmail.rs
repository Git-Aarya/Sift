//! Gmail attachments. A part ID remains stable across attachment ID changes.
use crate::{gdrive::common::*, *};
use std::io::Write;
struct Gmail(Cloud);
pub fn open(a: &Account, s: &SecretStore) -> Result<Arc<dyn Provider>> {
    Ok(Arc::new(Gmail(Cloud::new(
        a,
        s,
        "https://gmail.googleapis.com/gmail/v1/users/me",
    )?)))
}
fn header<'a>(node: &'a Value, key: &str) -> &'a str {
    node["headers"]
        .as_array()
        .and_then(|v| {
            v.iter().find(|h| {
                h["name"]
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case(key))
            })
        })
        .and_then(|h| h["value"].as_str())
        .unwrap_or_default()
}
fn parts<'a>(node: &'a Value, out: &mut Vec<&'a Value>) {
    if node["filename"].as_str().is_some_and(|s| !s.is_empty())
        && (header(node, "Content-ID").is_empty()
            || !header(node, "Content-Disposition")
                .to_ascii_lowercase()
                .starts_with("inline"))
    {
        out.push(node)
    }
    if let Some(v) = node["parts"].as_array() {
        for part in v {
            parts(part, out)
        }
    }
}
fn items(msg: &Value) -> Result<Vec<Item>> {
    let payload = &msg["payload"];
    let m = required(msg, "id")?;
    let from = header(payload, "From");
    let who = from
        .split_once('<')
        .map(|(s, _)| s.trim().trim_matches('"'))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| from.trim_matches(['<', '>']));
    let mut nodes = vec![];
    parts(payload, &mut nodes);
    nodes
        .into_iter()
        .map(|v| {
            let part = v["partId"].as_str().ok_or_else(unexpected)?;
            Ok(Item {
                id: serde_json::to_string(&(m, part)).map_err(|_| unexpected())?,
                name: text(v, "filename"),
                size: size(&v["body"]["size"]),
                modified: (size(&msg["internalDate"]).unwrap_or_default() / 1000) as i64,
                who: who.into(),
                note: header(payload, "Subject").into(),
                web_url: format!("https://mail.google.com/mail/u/0/#all/{}", key(m)?),
                ..Default::default()
            })
        })
        .collect()
}
impl Gmail {
    fn message(&self, id: &str, data: bool, c: &Cancel) -> Result<Value> {
        let fields = if data {
            "partId,filename,headers(name,value),body(attachmentId,size,data)"
        } else {
            "partId,filename,headers(name,value),body(attachmentId,size)"
        };
        let mut mask = fields.to_owned();
        for _ in 0..12 {
            mask = format!("{fields},parts({mask})")
        }
        self.0.get(
            &format!(
                "/messages/{}?format=full&fields=id,internalDate,payload({mask})",
                key(id)?
            ),
            c,
        )
    }
    fn query(&self, label: &str, q: &str, c: &Cancel, sink: Sink) -> Result<()> {
        let mut path = format!(
            "/messages?maxResults=50&fields=nextPageToken,messages(id)&q={}",
            encode(&format!("has:attachment {q}"))
        );
        if !label.is_empty() {
            path.push_str("&labelIds=");
            path.push_str(&key(label)?)
        }
        self.0.pages(path, true, c, |v| {
            let mut batch = vec![];
            for group in rows(v, "messages")?.chunks(8) {
                c.check()?;
                std::thread::scope(|scope| -> Result<()> {
                    let mut jobs = vec![];
                    for entry in group {
                        let id = required(entry, "id")?;
                        jobs.push(scope.spawn(move || items(&self.message(id, false, c)?)))
                    }
                    for job in jobs {
                        batch.extend(job.join().map_err(|_| unexpected())??)
                    }
                    Ok(())
                })?;
            }
            batch.sort_by_key(|v| std::cmp::Reverse(v.modified));
            sink(batch);
            Ok(())
        })
    }
}
impl Provider for Gmail {
    fn caps(&self) -> Caps {
        Caps {
            search: true,
            ..Default::default()
        }
    }
    fn list(&self, id: &str, c: &Cancel, sink: Sink) -> Result<()> {
        self.query(id, "", c, sink)
    }
    fn search(&self, q: &str, c: &Cancel, sink: Sink) -> Result<()> {
        self.query("", q, c, sink)
    }
    fn choices(&self, id: &str, c: &Cancel) -> Result<Vec<Choice>> {
        let mut labels = vec![
            choice("All mail", "", id),
            choice("Inbox", "INBOX", id),
            choice("Sent", "SENT", id),
        ];
        let v = self.0.get("/labels?fields=labels(id,name,type)", c)?;
        for label in rows(&v, "labels")?.iter().filter(|v| v["type"] == "user") {
            labels.push(choice(required(label, "name")?, required(label, "id")?, id))
        }
        Ok(labels)
    }
    fn download(&self, item: &Item, dest: &Path, c: &Cancel, p: Progress) -> Result<()> {
        let (m, part): (String, String) =
            serde_json::from_str(&item.id).map_err(|_| unexpected())?;
        let msg = self.message(&m, false, c)?;
        let mut nodes = vec![];
        parts(&msg["payload"], &mut nodes);
        let body = &nodes
            .iter()
            .find(|v| v["partId"] == part)
            .ok_or_else(|| Error::NotFound("Attachment not found.".into()))?["body"];
        let total = size(&body["size"]);
        secrets::atomic(dest, |f| {
            let mut decoder = DataWriter {
                file: f,
                total,
                progress: p,
                state: 0,
                bits: 0,
                count: 0,
                buffer: 0,
            };
            if let Some(id) = body["attachmentId"].as_str() {
                let path = format!(
                    "/messages/{}/attachments/{}?fields=data",
                    key(&m)?,
                    key(id)?
                );
                self.0.call("GET", &path, c, |r| {
                    r.stream(c, &mut decoder, &mut |_, _| {})
                })?;
            } else {
                let full = self.message(&m, true, c)?;
                let mut nodes = vec![];
                parts(&full["payload"], &mut nodes);
                let data = nodes
                    .iter()
                    .find(|v| v["partId"] == part)
                    .and_then(|v| v["body"]["data"].as_str())
                    .ok_or_else(unexpected)?;
                decoder.state = 3;
                decoder.write_all(data.as_bytes()).map_err(http::io)?;
                decoder.write_all(b"\"").map_err(http::io)?;
            }
            if decoder.state != 4 || decoder.bits == 6 || total.is_some_and(|n| decoder.count != n)
            {
                return Err(unexpected());
            }
            c.check()
        })
    }
}
// The fields mask restricts this response to {"data":"..."}.
// Decode directly to disk without collecting the base64 JSON string.
struct DataWriter<'a> {
    file: &'a mut dyn Write,
    total: Option<u64>,
    progress: Progress<'a>,
    state: u8,
    bits: u8,
    count: u64,
    buffer: u32,
}
impl Write for DataWriter<'_> {
    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let mut out = Vec::with_capacity(data.len());
        for &b in data {
            match self.state {
                0 => {
                    if b == b'"' {
                        self.state = 1
                    }
                }
                1 => {
                    if b == b'"' {
                        self.state = 2
                    }
                }
                2 => {
                    if b == b'"' {
                        self.state = 3
                    }
                }
                3 => {
                    let v = match b {
                        b'A'..=b'Z' => b - b'A',
                        b'a'..=b'z' => b - b'a' + 26,
                        b'0'..=b'9' => b - b'0' + 52,
                        b'-' | b'+' => 62,
                        b'_' | b'/' => 63,
                        b'=' => continue,
                        b'"' => {
                            self.state = 4;
                            continue;
                        }
                        _ => return Err(std::io::ErrorKind::InvalidData.into()),
                    };
                    self.buffer = (self.buffer << 6) | v as u32;
                    self.bits += 6;
                    if self.bits >= 8 {
                        self.bits -= 8;
                        out.push((self.buffer >> self.bits) as u8)
                    }
                }
                _ => {}
            }
        }
        self.file.write_all(&out)?;
        self.count += out.len() as u64;
        (self.progress)(self.count, self.total);
        Ok(data.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::tests::{ok, server};
    #[test]
    fn nested_parts() {
        let msg = r#"{"id":"m","internalDate":"12000","payload":{"headers":[{"name":"From","value":"Sender <fixture>"},{"name":"Subject","value":"夏"}],"parts":[{"filename":"sig","headers":[{"name":"Content-Id","value":"i"},{"name":"Content-Disposition","value":"inline"}]},{"parts":[{"filename":"é.txt","partId":"1.2","body":{"size":4,"attachmentId":"old"}}]}]}}"#;
        let (base, h) = server(vec![
            ok(r#"{"messages":[{"id":"m"}]}"#),
            ok(msg),
            ok(&msg.replace("old", "fresh")),
            ok(r#"{"data":"YWJjZA=="}"#),
        ]);
        let gmail = Gmail(fixture(Service::Gmail, base, false).0);
        let mut items = vec![];
        let c = Cancel::new();
        gmail.list("", &c, &mut |v| items = v).unwrap();
        assert_eq!(items.len(), 1);
        let i = &items[0];
        assert_eq!(i.name, "é.txt");
        assert_eq!(i.note, "夏");
        assert_eq!(i.who, "Sender");
        assert_eq!(i.modified, 12);
        let path = std::env::temp_dir().join(secrets::id().unwrap());
        gmail.download(i, &path, &c, &mut |_, _| {}).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"abcd");
        std::fs::remove_file(path).unwrap();
        let log = h.join().unwrap();
        assert!(log[3].contains("/attachments/fresh?"));
        assert!(!log[1].contains(",data"))
    }
    #[test]
    fn streamed() {
        let mut out = vec![];
        let mut p = |_, _| {};
        let mut w = DataWriter {
            file: &mut out,
            total: None,
            progress: &mut p,
            state: 0,
            bits: 0,
            count: 0,
            buffer: 0,
        };
        for b in br#"{"data":"-_8="}"# {
            w.write_all(&[*b]).unwrap()
        }
        assert_eq!(out, [251, 255])
    }
}
