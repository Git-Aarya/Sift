//! Optional remotes backed by a locally installed rclone.
use crate::*;
use serde::de::{SeqAccess, Visitor};
use std::{
    env, fs,
    io::{BufRead, BufReader, Read},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Command, Stdio},
    sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender},
    thread,
    time::Duration,
};
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub name: String,
    pub kind: String,
}
pub fn find() -> Option<PathBuf> {
    if let Some(path) = env::var_os("PATH") {
        for dir in env::split_paths(&path).filter(|p| p.is_absolute()) {
            let exe = dir.join("rclone.exe");
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    let dir = PathBuf::from(env::var_os("LOCALAPPDATA")?).join("Microsoft/WinGet");
    let link = dir.join("Links/rclone.exe");
    if link.is_file() {
        return Some(link);
    }
    for entry in fs::read_dir(dir.join("Packages")).ok()?.flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .to_lowercase()
            .starts_with("rclone.rclone_")
        {
            continue;
        }
        let exe = entry.path().join("rclone.exe");
        if exe.is_file() {
            return Some(exe);
        }
        if let Ok(entries) = fs::read_dir(entry.path()) {
            for sub in entries.flatten() {
                let exe = sub.path().join("rclone.exe");
                if exe.is_file() {
                    return Some(exe);
                }
            }
        }
    }
    None
}
fn failed() -> Error {
    Error::Other("rclone could not complete the operation.".into())
}
fn valid_name(s: &str) -> Result<()> {
    if s.trim().is_empty()
        || s.starts_with('-')
        || s.chars().any(|b| b.is_control() || ":/\\".contains(b))
        || matches!(s, "." | "..")
    {
        Err(Error::Other("Invalid name.".into()))
    } else {
        Ok(())
    }
}
fn valid_path(s: &str) -> Result<()> {
    if !s.is_empty() {
        for part in s.split('/') {
            if part.is_empty() || matches!(part, "." | "..") || part.contains(['\\', '\0']) {
                return Err(failed());
            }
        }
    }
    Ok(())
}
fn join(parent: &str, name: &str) -> Result<String> {
    valid_path(parent)?;
    valid_name(name)?;
    Ok(if parent.is_empty() {
        name.into()
    } else {
        format!("{parent}/{name}")
    })
}
enum Event {
    Row(Row),
    Stats(u64, Option<u64>),
    Text(String),
    Failure(Error),
}
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Row {
    name: String,
    is_dir: bool,
    size: Option<i64>,
    mod_time: Option<String>,
}
struct Rows(SyncSender<Event>);
impl<'de> Visitor<'de> for Rows {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("an array")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<(), A::Error> {
        while let Some(row) = seq.next_element::<Row>()? {
            self.0
                .send(Event::Row(row))
                .map_err(|_| serde::de::Error::custom("cancelled"))?
        }
        Ok(())
    }
}
fn run(
    exe: &Path,
    args: &[&str],
    c: &Cancel,
    mut handle: impl FnMut(Event) -> Result<()>,
) -> Result<()> {
    c.check()?;
    let mut child = Command::new(exe)
        .args(args)
        .creation_flags(0x08000000)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| Error::NotFound("Could not start rclone.".into()))?;
    let (tx, rx) = sync_channel(64);
    let out = child.stdout.take().ok_or_else(failed)?;
    let err = child.stderr.take().ok_or_else(failed)?;
    let json = args[0] == "lsjson";
    let listing = args[0] == "listremotes";
    let sender = tx.clone();
    thread::spawn(move || {
        let out = BufReader::new(out);
        if json {
            use serde::Deserializer;
            let mut de = serde_json::Deserializer::from_reader(out);
            if de
                .deserialize_seq(Rows(sender.clone()))
                .and_then(|_| de.end())
                .is_err()
            {
                let _ = sender.send(Event::Failure(failed()));
            }
        } else if listing {
            for line in out.lines() {
                match line {
                    Ok(line) => {
                        if sender.send(Event::Text(line)).is_err() {
                            break;
                        }
                    }
                    Err(_) => {
                        let _ = sender.send(Event::Failure(failed()));
                        break;
                    }
                }
            }
        } else {
            let _ = std::io::copy(&mut out.take(u64::MAX), &mut std::io::sink());
        }
    });
    thread::spawn(move || {
        for line in BufReader::new(err)
            .lines()
            .map_while(std::result::Result::ok)
        {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                let stats = &v["stats"];
                if let Some(n) = stats["bytes"].as_u64() {
                    let _ = tx.send(Event::Stats(n, stats["totalBytes"].as_u64()));
                }
            }
            let msg = line.to_ascii_lowercase();
            let error = if msg.contains("permission denied") || msg.contains("access denied") {
                Error::Denied("rclone was denied access.".into())
            } else if msg.contains("invalid_grant") || msg.contains("unauthorized") {
                Error::Auth("Reconnect this remote in rclone.".into())
            } else if msg.contains("not found") {
                Error::NotFound("Remote item not found.".into())
            } else {
                continue;
            };
            if tx.send(Event::Failure(error)).is_err() {
                break;
            }
        }
    });
    let result = (|| {
        let mut error = None;
        let mut malformed = false;
        loop {
            c.check()?;
            match rx.recv_timeout(Duration::from_millis(80)) {
                Ok(Event::Failure(e)) => {
                    if matches!(e, Error::Other(_)) {
                        malformed = true
                    } else {
                        error = Some(e)
                    }
                }
                Ok(e) => handle(e)?,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        loop {
            c.check()?;
            if let Some(status) = child.try_wait().map_err(|_| failed())? {
                return if status.success() && !malformed {
                    Ok(())
                } else {
                    Err(error.unwrap_or_else(failed))
                };
            }
            thread::sleep(Duration::from_millis(40))
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}
pub fn remotes(exe: &Path, c: &Cancel) -> Result<Vec<Remote>> {
    let mut result = vec![];
    run(exe, &["listremotes", "--long"], c, |e| {
        if let Event::Text(line) = e {
            if let Some((name, kind)) = line.split_once(':') {
                if valid_name(name).is_ok() {
                    result.push(Remote {
                        name: name.into(),
                        kind: kind.trim().into(),
                    })
                }
            }
        }
        Ok(())
    })?;
    Ok(result)
}
pub fn create(exe: &Path, name: &str, kind: &str, c: &Cancel) -> Result<Remote> {
    valid_name(name)?;
    if !matches!(kind, "drive" | "onedrive" | "dropbox" | "box" | "pcloud") {
        return Err(Error::Unsupported);
    }
    if remotes(exe, c)?
        .iter()
        .any(|r| r.name.eq_ignore_ascii_case(name))
    {
        return Err(conflict());
    }
    run(exe, &["config", "create", name, kind], c, |_| Ok(()))?;
    Ok(Remote {
        name: name.into(),
        kind: kind.into(),
    })
}
pub fn account(remote: &Remote) -> Account {
    Account {
        id: format!(
            "rclone-{}",
            remote
                .name
                .bytes()
                .map(|v| format!("{v:02x}"))
                .collect::<String>()
        ),
        service: Service::Rclone,
        label: remote.name.clone(),
        name: String::new(),
        client_id: String::new(),
        host: remote.name.clone(),
        write: false,
    }
}
pub fn open(account: &Account, _store: &SecretStore) -> Result<Arc<dyn Provider>> {
    valid_name(&account.host)?;
    Ok(Arc::new(Rclone {
        exe: find().ok_or_else(|| Error::NotFound("Install rclone to use this remote.".into()))?,
        remote: account.host.clone(),
        write: account.write,
    }))
}
fn conflict() -> Error {
    Error::Denied("An item with this name already exists.".into())
}
struct Rclone {
    exe: PathBuf,
    remote: String,
    write: bool,
}
impl Rclone {
    fn path(&self, id: &str) -> Result<String> {
        valid_path(id)?;
        Ok(format!("{}:{id}", self.remote))
    }
    fn free(&self, parent: &str, name: &str, c: &Cancel) -> Result<String> {
        if !self.write {
            return Err(Error::Denied("This remote is read-only.".into()));
        }
        let id = join(parent, name)?;
        let mut found = false;
        self.list(parent, c, &mut |v| {
            found |= v.iter().any(|i| i.name.eq_ignore_ascii_case(name))
        })?;
        if found {
            return Err(conflict());
        }
        Ok(id)
    }
    fn transfer(&self, src: &str, dest: &str, c: &Cancel, p: Progress) -> Result<()> {
        run(
            &self.exe,
            &[
                "copyto",
                "--ignore-existing",
                "--stats",
                "500ms",
                "--stats-log-level",
                "NOTICE",
                "--use-json-log",
                "--",
                src,
                dest,
            ],
            c,
            |e| {
                if let Event::Stats(n, t) = e {
                    p(n, t)
                }
                Ok(())
            },
        )
    }
}
impl Provider for Rclone {
    fn caps(&self) -> Caps {
        Caps {
            upload: self.write,
            make_dir: self.write,
            rename: self.write,
            ..Default::default()
        }
    }
    fn list(&self, parent: &str, c: &Cancel, sink: Sink) -> Result<()> {
        let mut batch = Vec::new();
        run(&self.exe, &["lsjson", "--", &self.path(parent)?], c, |e| {
            if let Event::Row(row) = e {
                if row.name.contains(['\\', '/']) || matches!(row.name.as_str(), "" | "." | "..") {
                    return Err(failed());
                }
                let id = if parent.is_empty() {
                    row.name.clone()
                } else {
                    format!("{parent}/{}", row.name)
                };
                batch.push(Item {
                    id,
                    name: row.name,
                    is_dir: row.is_dir,
                    size: row.size.and_then(|v| v.try_into().ok()),
                    modified: row
                        .mod_time
                        .as_deref()
                        .map(crate::github::timestamp)
                        .unwrap_or_default(),
                    ..Default::default()
                });
                if batch.len() == 100 {
                    sink(std::mem::take(&mut batch))
                }
            }
            Ok(())
        })?;
        if !batch.is_empty() {
            sink(batch)
        }
        Ok(())
    }
    fn download(&self, item: &Item, dest: &Path, c: &Cancel, p: Progress) -> Result<()> {
        let tmp = std::path::absolute(dest)
            .map_err(http::io)?
            .with_file_name(format!(".{}.part", secrets::id()?));
        let result = self
            .transfer(
                &self.path(&item.id)?,
                tmp.to_str().ok_or_else(failed)?,
                c,
                p,
            )
            .and_then(|_| c.check())
            .and_then(|_| secrets::finish_download(&tmp, dest));
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
    fn upload(&self, parent: &str, source: &Path, c: &Cancel, p: Progress) -> Result<Item> {
        let name = source
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(failed)?;
        let id = self.free(parent, name, c)?;
        let source = std::path::absolute(source).map_err(http::io)?;
        let size = fs::metadata(&source).map_err(http::io)?.len();
        self.transfer(source.to_str().ok_or_else(failed)?, &self.path(&id)?, c, p)?;
        Ok(Item {
            id,
            name: name.into(),
            size: Some(size),
            ..Default::default()
        })
    }
    fn make_dir(&self, parent: &str, name: &str, c: &Cancel) -> Result<Item> {
        let id = self.free(parent, name, c)?;
        run(&self.exe, &["mkdir", "--", &self.path(&id)?], c, |_| Ok(()))?;
        Ok(Item {
            id,
            name: name.into(),
            is_dir: true,
            ..Default::default()
        })
    }
    fn rename(&self, item: &Item, name: &str, c: &Cancel) -> Result<Item> {
        let parent = item.id.rsplit_once('/').map_or("", |v| v.0);
        let id = self.free(parent, name, c)?;
        run(
            &self.exe,
            &[
                "moveto",
                "--immutable",
                "--",
                &self.path(&item.id)?,
                &self.path(&id)?,
            ],
            c,
            |_| Ok(()),
        )?;
        Ok(Item {
            id,
            name: name.into(),
            ..item.clone()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fake_remote() {
        let dir = env::temp_dir().join(secrets::id().unwrap());
        fs::create_dir(&dir).unwrap();
        let exe = dir.join("fake.exe");
        let source = dir.join("fake.rs");
        fs::write(&source,r##"fn main(){
 let args:Vec<_>=std::env::args().collect();
 match args[1].as_str(){
 "listremotes"=>println!("sample: drive"),
 "lsjson"=>{assert_eq!(args[2],"--");println!("[");for i in 0..102{if i>0{println!(",")}print!(r#"{{"Name":"item{}","Size":3,"IsDir":false}}"#,i)}println!("]");}
 "copyto"=>{let path=args.last().unwrap();std::fs::write(path,b"abc").unwrap();if args[args.len()-2].ends_with("slow"){std::thread::sleep(std::time::Duration::from_secs(5))}}
 _=>panic!()}}"##).unwrap();
        assert!(Command::new("rustc")
            .creation_flags(0x08000000)
            .arg(&source)
            .arg("-o")
            .arg(&exe)
            .status()
            .unwrap()
            .success());
        let c = Cancel::new();
        let list = remotes(&exe, &c).unwrap();
        assert_eq!(list[0].kind, "drive");
        assert!(create(&exe, "-flag", "drive", &c).is_err());
        let r = Rclone {
            exe,
            remote: "sample".into(),
            write: true,
        };
        let mut counts = vec![];
        r.list("", &c, &mut |v| counts.push(v.len())).unwrap();
        assert_eq!(counts, [100, 2]);
        assert_eq!(r.make_dir("", "item1", &c).unwrap_err(), conflict());
        assert!(r.make_dir("", "../unsafe", &c).is_err());
        let dest = dir.join("result");
        let mut item = Item {
            id: "item1".into(),
            ..Default::default()
        };
        r.download(&item, &dest, &c, &mut |_, _| {}).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"abc");
        fs::write(&dest, "mine").unwrap();
        assert!(r.download(&item, &dest, &c, &mut |_, _| {}).is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"mine");
        let count = fs::read_dir(&dir).unwrap().count();
        let cancel = c.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(200));
            cancel.cancel()
        });
        item.id = "slow".into();
        assert_eq!(
            r.download(&item, &dest, &c, &mut |_, _| {}),
            Err(Error::Cancelled)
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), count);
        for f in fs::read_dir(&dir).unwrap() {
            fs::remove_file(f.unwrap().path()).unwrap()
        }
        fs::remove_dir(dir).unwrap()
    }
}
