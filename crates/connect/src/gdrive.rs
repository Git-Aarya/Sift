//! Google Drive v3.
use crate::*;
use common::*;

/// Make one Windows file name, preserving the extension when shortening it.
pub fn safe_file_name(input: &str) -> String {
    let mut s: String = input
        .chars()
        .filter(|ch| !ch.is_control() && !"<>:\"/\\|?*".contains(*ch))
        .filter(|ch| !matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .collect();
    s.truncate(s.trim_end_matches([' ', '.']).len());
    if s.is_empty() {
        return "_".into();
    }
    let stem = s
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix)
            .is_some_and(|v| v.chars().count() == 1 && "123456789¹²³".contains(v))
    }) {
        s.insert(0, '_')
    }
    if s.encode_utf16().count() > 240 {
        let ext = s
            .rfind('.')
            .filter(|&i| s[i..].encode_utf16().count() <= 64)
            .map(|i| s[i..].to_owned())
            .unwrap_or_default();
        let mut left = 240 - ext.encode_utf16().count();
        let mut short = String::new();
        for ch in s.chars() {
            if left < ch.len_utf16() {
                break;
            }
            left -= ch.len_utf16();
            short.push(ch)
        }
        // Shortening can expose a reserved stem.
        return safe_file_name(&(short.trim_end_matches([' ', '.']).to_string() + &ext));
    }
    if s.is_empty() {
        "_".into()
    } else {
        s
    }
}

pub(crate) mod common {
    pub use crate::http::encode;
    use crate::{
        http::{Client, Request, Response},
        oauth::{bearer, TokenSource},
        *,
    };
    pub use serde_json::{json, Value};
    pub const GRAPH: &str = "https://graph.microsoft.com/v1.0";
    pub fn unexpected() -> Error {
        Error::Other("The service returned an unexpected reply.".into())
    }
    pub fn conflict() -> Error {
        Error::Denied("An item with this name already exists.".into())
    }
    pub fn text(v: &Value, k: &str) -> String {
        v[k].as_str().unwrap_or_default().into()
    }
    pub fn required<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
        v[k].as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(unexpected)
    }
    pub fn key(s: &str) -> Result<String> {
        if matches!(s, "" | "." | "..") {
            Err(unexpected())
        } else {
            Ok(encode(s))
        }
    }
    pub fn rows<'a>(v: &'a Value, k: &str) -> Result<&'a [Value]> {
        match &v[k] {
            Value::Null => Ok(&[]),
            Value::Array(a) => Ok(a),
            _ => Err(unexpected()),
        }
    }
    pub fn choice(label: &str, id: &str, current: &str) -> Choice {
        Choice {
            label: label.into(),
            folder_id: id.into(),
            current: current == id,
        }
    }
    pub fn file_name(path: &Path) -> Result<&str> {
        path.file_name()
            .and_then(|v| v.to_str())
            .ok_or_else(unexpected)
    }
    pub fn size(v: &Value) -> Option<u64> {
        v.as_u64().or_else(|| v.as_str()?.parse().ok())
    }
    pub struct Cloud {
        pub base: String,
        pub client: Client,
        pub tokens: TokenSource,
        pub write: bool,
    }
    impl Cloud {
        pub fn new(a: &Account, s: &SecretStore, base: &str) -> Result<Self> {
            Ok(Self {
                base: base.into(),
                client: Client::new(),
                tokens: TokenSource::new(a, s)?,
                write: a.write,
            })
        }
        pub fn writable(&self) -> Result<()> {
            if self.write {
                Ok(())
            } else {
                Err(Error::Denied("This account is read-only.".into()))
            }
        }
        pub fn caps(&self) -> Caps {
            Caps {
                search: true,
                upload: self.write,
                make_dir: self.write,
                rename: self.write,
                delete: self.write,
                ..Default::default()
            }
        }
        pub fn call<T>(
            &self,
            method: &str,
            path: &str,
            c: &Cancel,
            mut f: impl FnMut(Request) -> Result<T>,
        ) -> Result<T> {
            if !path.starts_with('/') {
                return Err(unexpected());
            }
            let url = format!("{}{path}", self.base);
            self.tokens.call(c, |token| {
                f(bearer(self.client.request(method, &url), token))
            })
        }
        pub fn send(
            &self,
            method: &str,
            path: &str,
            body: Option<&Value>,
            c: &Cancel,
        ) -> Result<Response> {
            self.call(method, path, c, |mut r| {
                if let Some(body) = body {
                    r = r
                        .header("Content-Type", "application/json")
                        .bytes(body.to_string().into_bytes())
                }
                r.send(c, 32 << 20)
            })
        }
        pub fn get(&self, path: &str, c: &Cancel) -> Result<Value> {
            self.send("GET", path, None, c)?.json()
        }
        pub fn download(&self, path: &str, dest: &Path, c: &Cancel, p: Progress) -> Result<()> {
            secrets::atomic(dest, |f| {
                self.call("GET", path, c, |r| r.stream(c, f, p))?;
                c.check()
            })
        }
        pub fn pages(
            &self,
            mut path: String,
            google: bool,
            c: &Cancel,
            mut batch: impl FnMut(&Value) -> Result<()>,
        ) -> Result<()> {
            let first = path.clone();
            let mut pages = http::Pages::default();
            loop {
                c.check()?;
                pages.visit(&path)?;
                let v = self.get(&path, c)?;
                batch(&v)?;
                c.check()?;
                let next = if google {
                    let Some(token) = v["nextPageToken"].as_str().filter(|s| !s.is_empty()) else {
                        break;
                    };
                    let sep = if first.contains('?') { '&' } else { '?' };
                    format!("{first}{sep}pageToken={}", encode(token))
                } else {
                    let Some(url) = v["@odata.nextLink"].as_str() else {
                        break;
                    };
                    url.strip_prefix(&self.base)
                        .filter(|s| s.starts_with('/'))
                        .ok_or_else(unexpected)?
                        .to_owned()
                };
                path = next;
            }
            Ok(())
        }
    }
    #[cfg(test)]
    pub fn fixture(service: Service, base: String, write: bool) -> (Cloud, SecretStore, Account) {
        let (cloud, store, account) = signed_in(service, base, write);
        store.remove(&account.id).unwrap();
        (cloud, store, account)
    }
    #[cfg(test)]
    pub fn signed_in(service: Service, base: String, write: bool) -> (Cloud, SecretStore, Account) {
        let store = SecretStore::new(std::env::temp_dir());
        let account = Account {
            id: secrets::id().unwrap(),
            label: String::new(),
            name: String::new(),
            host: String::new(),
            client_id: "fixture".into(),
            write,
            service,
        };
        let mut secret = Secret::default();
        secret.access = "fixture".into();
        secret.refresh = "test".into();
        store.save(&account.id, &secret).unwrap();
        let cloud = Cloud::new(&account, &store, &base).unwrap();
        (cloud, store, account)
    }
}
const GOOGLE: &str = "https://www.googleapis.com";
const FIELDS:&str="id,name,mimeType,size,modifiedTime,webViewLink,starred,shared,ownedByMe,owners(displayName),shortcutDetails(targetId,targetMimeType)";
const FOLDER: &str = "application/vnd.google-apps.folder";
struct Drive(Cloud);
pub fn open(a: &Account, s: &SecretStore) -> Result<Arc<dyn Provider>> {
    Ok(Arc::new(Drive(Cloud::new(a, s, GOOGLE)?)))
}
fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\'', "\\'")
}
fn export(mime: &str) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match mime.strip_prefix("application/vnd.google-apps.")? {
        "document" => (
            "docx",
            "Google Doc",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ),
        "spreadsheet" => (
            "xlsx",
            "Google Sheet",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        ),
        "presentation" => (
            "pptx",
            "Google Slides",
            "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        ),
        "drawing" => ("png", "Google Drawing", "image/png"),
        _ => return None,
    })
}
fn item(v: &Value) -> Result<Item> {
    let original = required(v, "id")?;
    let mut id = original;
    let mut mime = required(v, "mimeType")?;
    if mime == "application/vnd.google-apps.shortcut" {
        let target = &v["shortcutDetails"];
        id = required(target, "targetId")?;
        mime = required(target, "targetMimeType")?
    }
    let mut name = required(v, "name")?.to_owned();
    let mut note = String::new();
    let is_dir = mime == FOLDER;
    if let Some((ext, kind, _)) = export(mime) {
        if !name.to_ascii_lowercase().ends_with(&format!(".{ext}")) {
            name.push('.');
            name.push_str(ext)
        }
        note = kind.into()
    }
    let id = if !is_dir && mime.starts_with("application/vnd.google-apps.") {
        format!("native:{id}:{mime}")
    } else {
        id.into()
    };
    let id = if v["mimeType"] == "application/vnd.google-apps.shortcut" {
        format!("shortcut:{original}:{id}")
    } else {
        id
    };
    Ok(Item {
        id,
        name,
        is_dir,
        size: size(&v["size"]),
        modified: github::timestamp(&text(v, "modifiedTime")),
        note,
        who: if v["ownedByMe"] == false {
            text(&v["owners"][0], "displayName")
        } else {
            String::new()
        },
        web_url: text(v, "webViewLink"),
        badge: if v["starred"] == true {
            Badge::Starred
        } else if v["shared"] == true {
            Badge::Shared
        } else {
            Badge::None
        },
    })
}
/// The id of a folder, whether it was listed itself or a shortcut to it.
pub fn folder_of(id: &str) -> &str {
    id.strip_prefix("shortcut:")
        .and_then(|s| s.split_once(':'))
        .map_or(id, |v| v.1)
}
fn real(id: &str) -> &str {
    if let Some((shortcut, _)) = id.strip_prefix("shortcut:").and_then(|s| s.split_once(':')) {
        return shortcut;
    }
    id.strip_prefix("native:")
        .and_then(|s| s.split_once(':'))
        .map_or(id, |p| p.0)
}
fn parent(id: &str) -> Result<&str> {
    match id {
        "" => Ok("root"),
        ":shared" | ":starred" => Err(Error::Unsupported),
        _ => Ok(folder_of(id)),
    }
}
impl Drive {
    fn query(&self, q: &str, c: &Cancel, sink: Sink) -> Result<()> {
        let path=format!("/drive/v3/files?q={}&pageSize=1000&orderBy=folder,name_natural&supportsAllDrives=true&includeItemsFromAllDrives=true&fields=nextPageToken,files({FIELDS})",encode(&format!("({q}) and trashed=false")));
        self.0.pages(path, true, c, |v| {
            sink(rows(v, "files")?.iter().map(item).collect::<Result<_>>()?);
            Ok(())
        })
    }
    fn free(&self, parent: &str, name: &str, c: &Cancel) -> Result<()> {
        let q = encode(&format!(
            "'{}' in parents and name = '{}' and trashed=false",
            escape(parent),
            escape(name)
        ));
        let v=self.0.get(&format!("/drive/v3/files?q={q}&pageSize=1&supportsAllDrives=true&includeItemsFromAllDrives=true&fields=files(id)"),c)?;
        if !rows(&v, "files")?.is_empty() {
            return Err(conflict());
        }
        Ok(())
    }
    fn patch(&self, id: &str, body: &Value, c: &Cancel) -> Result<Value> {
        self.0.writable()?;
        self.0
            .send(
                "PATCH",
                &format!(
                    "/drive/v3/files/{}?supportsAllDrives=true&fields={FIELDS}",
                    key(real(id))?
                ),
                Some(body),
                c,
            )?
            .json()
    }
}
impl Provider for Drive {
    fn caps(&self) -> Caps {
        self.0.caps()
    }
    fn list(&self, id: &str, c: &Cancel, sink: Sink) -> Result<()> {
        let q = match id {
            ":shared" => "sharedWithMe".into(),
            ":starred" => "starred=true".into(),
            _ => format!("'{}' in parents", escape(parent(id)?)),
        };
        self.query(&q, c, sink)
    }
    fn search(&self, q: &str, c: &Cancel, sink: Sink) -> Result<()> {
        let q = escape(q);
        self.query(
            &format!("name contains '{q}' or fullText contains '{q}'"),
            c,
            sink,
        )
    }
    fn choices(&self, id: &str, c: &Cancel) -> Result<Vec<Choice>> {
        if !matches!(id, "" | ":shared" | ":starred") {
            return Ok(vec![]);
        }
        let mut choices = vec![
            choice("My Drive", "", id),
            choice("Shared with me", ":shared", id),
            choice("Starred", ":starred", id),
        ];
        self.0.pages(
            "/drive/v3/drives?pageSize=100&fields=nextPageToken,drives(id,name)".into(),
            true,
            c,
            |v| {
                for drive in rows(v, "drives")? {
                    choices.push(choice(required(drive, "name")?, required(drive, "id")?, id))
                }
                Ok(())
            },
        )?;
        Ok(choices)
    }
    fn download(&self, i: &Item, dest: &Path, c: &Cancel, p: Progress) -> Result<()> {
        let path = if let Some((id, mime)) = folder_of(&i.id)
            .strip_prefix("native:")
            .and_then(|v| v.split_once(':'))
        {
            let (_, _, target) = export(mime).ok_or(Error::Unsupported)?;
            format!(
                "/drive/v3/files/{}/export?mimeType={}",
                key(id)?,
                encode(target)
            )
        } else {
            format!(
                "/drive/v3/files/{}?alt=media&supportsAllDrives=true",
                key(folder_of(&i.id))?
            )
        };
        self.0.download(&path, dest, c, p)
    }
    fn make_dir(&self, id: &str, name: &str, c: &Cancel) -> Result<Item> {
        self.0.writable()?;
        let parent = parent(id)?;
        self.free(parent, name, c)?;
        item(
            &self
                .0
                .send(
                    "POST",
                    &format!("/drive/v3/files?supportsAllDrives=true&fields={FIELDS}"),
                    Some(&json!({"name":name,"parents":[parent],"mimeType":FOLDER})),
                    c,
                )?
                .json()?,
        )
    }
    fn rename(&self, i: &Item, name: &str, c: &Cancel) -> Result<Item> {
        item(&self.patch(&i.id, &json!({"name":name}), c)?)
    }
    fn delete(&self, i: &Item, c: &Cancel) -> Result<()> {
        self.patch(&i.id, &json!({"trashed":true}), c)?;
        Ok(())
    }
    fn upload(&self, id: &str, path: &Path, c: &Cancel, p: Progress) -> Result<Item> {
        self.0.writable()?;
        let name = file_name(path)?;
        let parent = parent(id)?;
        self.free(parent, name, c)?;
        let len = path.metadata().map_err(http::io)?.len();
        let r=self.0.call("POST",&format!("/upload/drive/v3/files?uploadType=resumable&supportsAllDrives=true&fields={FIELDS}"),c,|r|r.header("X-Upload-Content-Length",&len.to_string()).header("Content-Type","application/json").bytes(json!({"name":name,"parents":[parent]}).to_string().into_bytes()).send(c,65536))?;
        let url = r.header("Location").ok_or_else(unexpected)?;
        let path_url = url
            .strip_prefix(&self.0.base)
            .filter(|s| s.starts_with('/'))
            .ok_or_else(unexpected)?;
        let mut offset = 0;
        loop {
            let n = (len - offset).min(8 << 20) as u32;
            let r = self.0.call("PUT", path_url, c, |mut r| {
                if n > 0 {
                    r = r.header(
                        "Content-Range",
                        &format!("bytes {offset}-{}/{len}", offset + n as u64 - 1),
                    )
                }
                r.file(path, offset, n).send(c, 1 << 20)
            })?;
            if r.status != 308 {
                let uploaded = item(&r.json()?)?;
                p(len, Some(len));
                return Ok(uploaded);
            }
            let next = r
                .header("Range")
                .and_then(|v| v.strip_prefix("bytes=0-"))
                .and_then(|v| v.parse::<u64>().ok())
                .and_then(|v| v.checked_add(1))
                .ok_or_else(unexpected)?;
            if next <= offset || next >= len || next > offset + n as u64 {
                return Err(unexpected());
            }
            offset = next;
            p(offset, Some(len))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::tests::{ok, server};
    #[test]
    fn download_loses_the_race_for_a_name() {
        let (base, _) = server(vec![ok("download")]);
        let cloud = fixture(Service::GoogleDrive, base, false).0;
        let path = std::env::temp_dir().join(secrets::id().unwrap());
        let result = cloud.download("/file", &path, &Cancel::new(), &mut |_, _| {
            std::fs::write(&path, "mine").unwrap();
        });
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!((result.is_err(), bytes), (true, b"mine".to_vec()));
    }

    #[test]
    fn shortened_device_name() {
        let name = format!("CON{}x.txt", " ".repeat(240));
        assert_eq!(safe_file_name(&name), "_CON.txt");
    }
    #[test]
    fn directional_controls() {
        assert_eq!(safe_file_name("a\u{202e}txt.exe"), "atxt.exe");
    }
    #[test]
    fn graph_page_cycle() {
        let (base, log) = server(vec![
            ok(r#"{"@odata.nextLink":"$base/b"}"#),
            ok(r#"{"@odata.nextLink":"$base/a"}"#),
        ]);
        let cloud = fixture(Service::OneDrive, base, false).0;
        assert!(matches!(cloud.pages("/a".into(), false, &Cancel::new(), |_| Ok(())), Err(Error::Other(_))));
        assert_eq!(log.join().unwrap().len(), 2);
    }
    #[test]
    fn names() {
        assert_eq!(safe_file_name("CON.txt. "), "_CON.txt");
        assert_eq!(safe_file_name("a:/\\b?*.jpg"), "ab.jpg");
        assert_eq!(safe_file_name("..."), "_");
        assert_eq!(safe_file_name("com1"), "_com1");
        let name = safe_file_name(&format!("{}.pdf", "🌱".repeat(300)));
        assert!(name.ends_with(".pdf") && name.encode_utf16().count() <= 240);
        assert_eq!(escape("a'b\\c"), "a\\'b\\\\c")
    }
    #[test]
    fn refresh_mid_list() {
        let (base, h) = server(vec![
            ok(
                r#"{"nextPageToken":"a/b","files":[{"id":"one","mimeType":"application/vnd.google-apps.shortcut","shortcutDetails":{"targetId":"two","targetMimeType":"application/vnd.google-apps.document"},"name":"Résumé"}]}"#,
            ),
            "401 Unauthorized\r\n\r\n".into(),
            ok(r#"{"access_token":"renewed","expires_in":3600}"#),
            ok(r#"{"files":[]}"#),
        ]);
        let (mut cloud, store, a) = common::signed_in(Service::GoogleDrive, base.clone(), false);
        cloud.tokens.endpoint(format!("{base}/refresh"));
        let drive = Drive(cloud);
        let mut batches = vec![];
        let c = Cancel::new();
        drive.list("", &c, &mut |v| batches.push(v)).unwrap();
        assert_eq!(batches.len(), 2);
        let i = &batches[0][0];
        assert_eq!(i.name, "Résumé.docx");
        assert_eq!(real(&i.id), "one");
        assert_eq!(real(folder_of(&i.id)), "two");
        assert_eq!(i.size, None);
        assert!(!drive.caps().delete);
        assert!(drive.delete(i, &c).is_err());
        assert!(drive.rename(i, "name", &c).is_err());
        assert!(drive.make_dir("", "dir", &c).is_err());
        assert!(drive
            .upload("", Path::new("missing"), &c, &mut |_, _| {})
            .is_err());
        let log = h.join().unwrap();
        assert!(log[1].contains("pageToken=a%2Fb"));
        assert!(log[3].contains("Bearer renewed"));
        assert_eq!(store.load(&a.id).unwrap().access, "renewed");
        store.remove(&a.id).unwrap()
    }
    #[test]
    fn shortcut_trash() {
        let (base, h) = server(vec![ok("{}")]);
        let d = Drive(fixture(Service::GoogleDrive, base, true).0);
        let i=item(&json!({"id":"link","name":"folder","mimeType":"application/vnd.google-apps.shortcut","shortcutDetails":{"targetId":"original","targetMimeType":FOLDER}})).unwrap();
        assert_eq!(parent(&i.id).unwrap(), "original");
        d.delete(&i, &Cancel::new()).unwrap();
        let log = h.join().unwrap();
        assert!(log[0].contains("PATCH /drive/v3/files/link?"));
        assert!(log[0].ends_with(r#"{"trashed":true}"#));
    }
    #[test]
    fn duplicate_and_resume() {
        let (base, h) = server(vec![
            ok(r#"{"files":[{"id":"one"}]}"#),
            ok(r#"{"files":[]}"#),
            "200 OK\r\nLocation: $base/session\r\n\r\n".into(),
            "308 Resume Incomplete\r\nRange: bytes=0-1\r\n\r\n".into(),
            ok(r#"{"id":"two","mimeType":"text/plain","name":"sample"}"#),
        ]);
        let drive = Drive(fixture(Service::GoogleDrive, base, true).0);
        let c = Cancel::new();
        let path = std::env::temp_dir().join(secrets::id().unwrap());
        std::fs::write(&path, b"abc").unwrap();
        assert_eq!(drive.upload("", &path, &c, &mut |_, _| {}), Err(conflict()));
        assert_eq!(
            drive.upload("", &path, &c, &mut |_, _| {}).unwrap().id,
            "two"
        );
        std::fs::remove_file(path).unwrap();
        let log = h.join().unwrap();
        assert!(log[4].ends_with("c"));
        assert!(log[4].contains("bytes 2-2/3"))
    }
}
