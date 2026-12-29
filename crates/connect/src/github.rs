//! Live repository listings and a small in-memory cache of Git trees.
use crate::{
    http::{encode, Client, Request, Response},
    oauth::{bearer, decode},
    secrets::{clear, wipe},
    *,
};
use serde_json::Value;
use std::{
    collections::VecDeque,
    io::{Read, Write},
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

const API: &str = "https://api.github.com";
/// How long the list of repositories is good enough for finding one in it.
const FRESH: Duration = Duration::from_secs(300);
fn invalid() -> Error {
    Error::Other("Invalid GitHub item.".into())
}
fn git_error() -> Error {
    Error::Auth("Git could not provide a GitHub sign-in.".into())
}
fn password(out: &[u8]) -> Result<String> {
    std::str::from_utf8(out)
        .ok()
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("password=")))
        .filter(|s| !s.is_empty())
        .map(String::from)
        .ok_or_else(git_error)
}
pub fn token_from_git(cancel: &Cancel) -> Result<String> {
    cancel.check()?;
    let mut child = Command::new("git")
        .args(["credential", "fill"])
        .env("GCM_INTERACTIVE", "never")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS", "")
        .creation_flags(0x08000000)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| git_error())?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let result = (|| {
        child
            .stdin
            .take()
            .ok_or_else(git_error)?
            .write_all(b"protocol=https\nhost=github.com\n\n")
            .map_err(|_| git_error())?;
        let stdout = child.stdout.take().ok_or_else(git_error)?;
        let reader = thread::spawn(move || {
            let mut out = Vec::new();
            let read = stdout.take(65536).read_to_end(&mut out);
            let result = read.map_err(|_| git_error()).and_then(|_| password(&out));
            wipe(&mut out);
            result
        });
        while Instant::now() < deadline {
            cancel.check()?;
            if let Some(status) = child.try_wait().map_err(|_| git_error())? {
                if !status.success() {
                    return Err(git_error());
                }
                if reader.is_finished() {
                    return reader.join().map_err(|_| git_error())?;
                }
            }
            thread::sleep(Duration::from_millis(40));
        }
        Err(git_error())
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}
pub fn sign_in(token: &str, cancel: &Cancel) -> Result<(Account, Secret)> {
    let token = token.trim();
    if token.is_empty() {
        return Err(git_error());
    }
    let github = Github::new("", token.into());
    let user: Value = github.get("/user", cancel)?.json()?;
    let label = field(&user, "login")?.to_owned();
    Ok((
        Account {
            id: secrets::id()?,
            service: Service::GitHub,
            label,
            name: String::new(),
            client_id: String::new(),
            host: String::new(),
            write: false,
        },
        Secret {
            access: token.into(),
            refresh: String::new(),
            client_secret: String::new(),
            expires_at: 0,
        },
    ))
}
pub fn public(owner: &str) -> Arc<dyn Provider> {
    Arc::new(Github::new(owner, String::new()))
}
pub fn open(account: &Account, store: &SecretStore) -> Result<Arc<dyn Provider>> {
    if account.host == "git" {
        let mut g = Github::new("", String::new());
        g.login = account.label.clone();
        g.git = true;
        return Ok(Arc::new(g));
    }
    if !account.client_id.is_empty() {
        let mut g = Github::new("", String::new());
        g.login = account.label.clone();
        g.source = Some(oauth::TokenSource::new(account, store)?);
        return Ok(Arc::new(g));
    }
    let token = std::mem::take(&mut store.load(&account.id)?.access);
    if token.is_empty() {
        return Err(git_error());
    }
    let mut g = Github::new("", token);
    g.login = account.label.clone();
    Ok(Arc::new(g))
}
fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str().ok_or_else(invalid)
}
fn string(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or_default().into()
}
fn segment(s: &str) -> Result<&str> {
    if matches!(s, "" | "." | "..") || s.contains('/') {
        Err(invalid())
    } else {
        Ok(s)
    }
}
fn path_url(s: &str) -> String {
    s.split('/').map(encode).collect::<Vec<_>>().join("/")
}
#[derive(Clone, Default, PartialEq)]
struct Location {
    repo: String,
    branch: String,
    path: String,
    sha: String,
}
impl Location {
    fn parse(id: &str) -> Result<Self> {
        let mut it = id.split('/');
        let mut next = || decode(it.next()?).filter(|s| segment(s).is_ok());
        let owner = next().ok_or_else(invalid)?;
        let repo = next().ok_or_else(invalid)?;
        let mut part = || decode(it.next().unwrap_or_default()).ok_or_else(invalid);
        let loc = Self {
            repo: format!("{owner}/{repo}"),
            branch: part()?,
            path: part()?,
            sha: part()?,
        };
        if it.next().is_some() || loc.path.split('/').any(|p| matches!(p, "." | "..")) {
            return Err(invalid());
        }
        Ok(loc)
    }
    fn id(&self, path: &str, sha: &str) -> String {
        format!(
            "{}/{}/{}/{}",
            path_url(&self.repo),
            encode(&self.branch),
            encode(path),
            encode(sha)
        )
    }
}
fn repository(v: &Value) -> Result<Item> {
    let name = field(v, "full_name")?;
    let badge = if v["private"] == true {
        Badge::Private
    } else if v["archived"] == true {
        Badge::Archived
    } else if v["fork"] == true {
        Badge::Fork
    } else {
        Badge::None
    };
    let loc = Location {
        repo: name.into(),
        branch: string(v, "default_branch"),
        ..Default::default()
    };
    Ok(Item {
        id: loc.id("", ""),
        name: name.into(),
        is_dir: true,
        note: string(v, "description"),
        modified: timestamp(&string(v, "pushed_at")),
        badge,
        size: v["size"].as_u64().and_then(|n| n.checked_mul(1024)),
        web_url: string(v, "html_url"),
        ..Item::default()
    })
}
pub(crate) fn timestamp(s: &str) -> i64 {
    fn parse(s: &str) -> Option<i64> {
        let n = |i, j| s.get(i..j)?.parse::<i64>().ok();
        let mut y = n(0, 4)?;
        let m = n(5, 7)?;
        let d = n(8, 10)?;
        if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
            return None;
        }
        if m <= 2 {
            y -= 1
        }
        let month = (m + 9) % 12;
        let days = 365 * y + y.div_euclid(4) - y.div_euclid(100)
            + y.div_euclid(400)
            + (153 * month + 2) / 5
            + d
            - 719469;
        Some(days * 86400 + n(11, 13)? * 3600 + n(14, 16)? * 60 + n(17, 19)?)
    }
    parse(s).unwrap_or_default()
}
fn natural(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering::Equal;
    let (mut x, mut y) = (a.as_bytes(), b.as_bytes());
    while !x.is_empty() && !y.is_empty() {
        let cmp = if x[0].is_ascii_digit() && y[0].is_ascii_digit() {
            fn number<'a>(s: &mut &'a [u8]) -> &'a [u8] {
                let n = s.iter().take_while(|b| b.is_ascii_digit()).count();
                let (v, rest) = s.split_at(n);
                *s = rest;
                let zeros = v.iter().take_while(|&&b| b == b'0').count();
                &v[zeros..]
            }
            let i = number(&mut x);
            let j = number(&mut y);
            i.len().cmp(&j.len()).then_with(|| i.cmp(j))
        } else {
            let cmp = x[0].to_ascii_lowercase().cmp(&y[0].to_ascii_lowercase());
            x = &x[1..];
            y = &y[1..];
            cmp
        };
        if cmp != Equal {
            return cmp;
        }
    }
    x.len().cmp(&y.len()).then_with(|| a.cmp(b))
}
#[derive(Deserialize)]
struct RawTree {
    tree: Vec<RawEntry>,
    #[serde(default)]
    truncated: bool,
}
#[derive(Deserialize)]
struct RawEntry {
    path: String,
    sha: String,
    #[serde(rename = "type")]
    kind: String,
    size: Option<u64>,
}
struct Entry {
    start: u32,
    mid: u32,
    end: u32,
    kind: u8,
    size: u64,
}
struct Tree {
    loc: Location,
    arena: String,
    entries: Vec<Entry>,
    etag: String,
    shallow: bool,
}
impl Tree {
    fn build(loc: Location, r: Response, shallow: bool, c: &Cancel) -> Result<Option<Self>> {
        let raw: RawTree = r.json()?;
        if raw.truncated && !shallow {
            return Ok(None);
        }
        if raw.truncated {
            return Err(Error::Other(
                "This directory is too large for GitHub to list.".into(),
            ));
        }
        let mut arena =
            String::with_capacity(raw.tree.iter().map(|e| e.path.len() + e.sha.len()).sum());
        let mut entries = Vec::with_capacity(raw.tree.len());
        for e in raw.tree {
            c.check()?;
            let start = arena.len() as u32;
            arena.push_str(&e.path);
            let mid = arena.len() as u32;
            arena.push_str(&e.sha);
            entries.push(Entry {
                start,
                mid,
                end: arena.len() as u32,
                kind: match e.kind.as_str() {
                    "tree" => 1,
                    "commit" => 2,
                    _ => 0,
                },
                size: e.size.unwrap_or(u64::MAX),
            })
        }
        Ok(Some(Self {
            loc,
            arena,
            entries,
            etag: r.header("ETag").unwrap_or_default().into(),
            shallow,
        }))
    }
    fn path(&self, e: &Entry) -> &str {
        &self.arena[e.start as usize..e.mid as usize]
    }
    fn items(&self, path: &str, query: Option<&str>, c: &Cancel) -> Result<Vec<Item>> {
        let mut items = vec![];
        for e in &self.entries {
            c.check()?;
            let raw = self.path(e);
            if let Some(q) = query {
                if !raw.to_lowercase().contains(q) {
                    continue;
                }
            } else if !self.shallow && raw.rsplit_once('/').map_or("", |p| p.0) != path {
                continue;
            }
            let full = if self.shallow && !self.loc.path.is_empty() {
                format!("{}/{raw}", self.loc.path)
            } else {
                raw.to_owned()
            };
            let sha = &self.arena[e.mid as usize..e.end as usize];
            let is_dir = e.kind == 1;
            let kind = if is_dir { "tree" } else { "blob" };
            items.push(Item {
                id: self.loc.id(&full, sha),
                name: raw.rsplit('/').next().unwrap_or_default().into(),
                is_dir,
                size: (e.size != u64::MAX).then_some(e.size),
                note: if e.kind == 2 {
                    "Submodule".into()
                } else {
                    String::new()
                },
                web_url: format!(
                    "https://github.com/{}/{kind}/{}/{}",
                    path_url(&self.loc.repo),
                    path_url(&self.loc.branch),
                    path_url(&full)
                ),
                ..Item::default()
            })
        }
        items.sort_unstable_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| natural(&a.name, &b.name))
        });
        Ok(items)
    }
}
struct Cached {
    tree: Arc<Tree>,
    visited: std::collections::HashSet<String>,
}
struct Github {
    base: String,
    /// Somebody whose public repositories are shown. Empty for the account that is signed in.
    owner: String,
    /// The one whose repositories don't need the name of their owner in front.
    login: String,
    /// All repositories of the account, and when they were listed.
    repos: Mutex<Option<(Instant, Arc<Vec<Item>>)>>,
    token: Mutex<String>,
    source: Option<oauth::TokenSource>,
    git: bool,
    client: Client,
    cache: Mutex<VecDeque<Cached>>,
}
impl Drop for Github {
    fn drop(&mut self) {
        clear(self.token.get_mut().unwrap_or_else(|e| e.into_inner()))
    }
}
impl Github {
    fn new(owner: &str, token: String) -> Self {
        Self {
            base: API.into(),
            owner: owner.into(),
            login: owner.into(),
            repos: Mutex::default(),
            token: Mutex::new(token),
            source: None,
            git: false,
            client: Client::new(),
            cache: Mutex::default(),
        }
    }
    fn request(&self, url: &str, raw: bool, c: &Cancel) -> Result<Request> {
        let req = self
            .client
            .request("GET", url)
            .header(
                "Accept",
                if raw {
                    "application/vnd.github.raw+json"
                } else {
                    "application/vnd.github+json"
                },
            )
            .header("X-GitHub-Api-Version", "2022-11-28");
        let mut token = loop {
            c.check()?;
            match self.token.try_lock() {
                Ok(t) => break t,
                Err(std::sync::TryLockError::WouldBlock) => {
                    thread::sleep(Duration::from_millis(40))
                }
                Err(_) => return Err(git_error()),
            }
        };
        if self.git && token.is_empty() {
            *token = token_from_git(c)?
        }
        Ok(if token.is_empty() {
            req
        } else {
            bearer(req, &token)
        })
    }
    fn call<T>(
        &self,
        url: &str,
        raw: bool,
        c: &Cancel,
        mut f: impl FnMut(Request) -> Result<T>,
    ) -> Result<T> {
        if let Some(source) = &self.source {
            source.call(c, |token| f(bearer(self.request(url, raw, c)?, token)))
        } else {
            f(self.request(url, raw, c)?)
        }
    }
    fn get(&self, path: &str, c: &Cancel) -> Result<Response> {
        self.call(&format!("{}{path}", self.base), false, c, |r| {
            r.send(c, 16 << 20)
        })
    }
    fn pages(
        &self,
        path: String,
        c: &Cancel,
        mut batch: impl FnMut(&[Value]) -> Result<bool>,
    ) -> Result<()> {
        let mut url = format!("{}{path}", self.base);
        let mut pages = http::Pages::default();
        loop {
            c.check()?;
            pages.visit(&url)?;
            let r = self.call(&url, false, c, |r| r.send(c, 16 << 20))?;
            let v: Value = r.json()?;
            if !batch(
                v.as_array()
                    .or_else(|| v["items"].as_array())
                    .ok_or_else(invalid)?,
            )? {
                break;
            }
            let Some(next) = r
                .header("Link")
                .and_then(|s| s.split(',').find(|v| v.contains("rel=\"next\"")))
                .and_then(|s| s.split_once('<')?.1.split_once('>'))
                .map(|p| p.0)
            else {
                break;
            };
            if !next.starts_with(&format!("{}/", self.base)) {
                return Err(invalid());
            }
            url = next.to_owned();
        }
        Ok(())
    }
    fn repository(&self, v: &Value) -> Result<Item> {
        let mut item = repository(v)?;
        let own = item
            .name
            .split_once('/')
            .filter(|n| n.0.eq_ignore_ascii_case(&self.login));
        if let Some(name) = own.map(|n| n.1.to_owned()) {
            item.name = name;
        }
        Ok(item)
    }
    /// Everything the account has a part in, the latest first.
    fn all(&self, c: &Cancel, sink: Sink) -> Result<()> {
        let mut all = Vec::new();
        self.pages(
            "/user/repos?per_page=100&sort=pushed&affiliation=owner,collaborator,organization_member"
                .into(),
            c,
            |page| {
                let items: Vec<Item> = page.iter().map(|v| self.repository(v)).collect::<Result<_>>()?;
                all.extend_from_slice(&items);
                sink(items);
                Ok(true)
            },
        )?;
        *self.repos.lock().map_err(|_| invalid())? = Some((Instant::now(), Arc::new(all)));
        Ok(())
    }
    fn location(&self, id: &str, c: &Cancel) -> Result<Location> {
        let mut loc = Location::parse(id)?;
        if loc.branch.is_empty() {
            let repo: Value = self
                .get(&format!("/repos/{}", path_url(&loc.repo)), c)?
                .json()?;
            loc.branch = field(&repo, "default_branch")?.into();
        }
        Ok(loc)
    }
    fn tree(&self, loc: Location, c: &Cancel) -> Result<Arc<Tree>> {
        let old = {
            let mut cache = self.cache.lock().map_err(|_| invalid())?;
            let hit = cache
                .iter_mut()
                .find(|v| v.tree.loc.repo == loc.repo && v.tree.loc.branch == loc.branch);
            if let Some(v) = hit {
                if !v.tree.shallow && v.visited.insert(loc.path.clone()) {
                    return Ok(v.tree.clone());
                }
                Some(v.tree.clone())
            } else {
                None
            }
        };
        let mut shallow = old.as_ref().is_some_and(|v| v.shallow);
        let tree = loop {
            let reference = if shallow && !loc.path.is_empty() {
                segment(&loc.sha)?
            } else {
                &loc.branch
            };
            let suffix = if shallow { "" } else { "?recursive=1" };
            let url = format!(
                "{}/repos/{}/git/trees/{}{suffix}",
                self.base,
                path_url(&loc.repo),
                encode(reference)
            );

            let prior = old
                .as_ref()
                .filter(|t| t.shallow == shallow && (!shallow || t.loc == loc));
            let r = self.call(&url, false, c, |mut req| {
                if let Some(t) = prior.filter(|v| !v.etag.is_empty()) {
                    req = req.header("If-None-Match", &t.etag)
                }
                req.send(c, 64 << 20)
            })?;
            if r.status == 304 {
                return prior.cloned().ok_or_else(invalid);
            }
            if let Some(tree) = Tree::build(loc.clone(), r, shallow, c)? {
                break Arc::new(tree);
            }
            shallow = true;
        };
        let mut cache = self.cache.lock().map_err(|_| invalid())?;
        cache.retain(|v| v.tree.loc.repo != loc.repo || v.tree.loc.branch != loc.branch);
        cache.push_front(Cached {
            tree: tree.clone(),
            visited: [loc.path].into(),
        });
        cache.truncate(4);
        Ok(tree)
    }
}

impl Provider for Github {
    fn caps(&self) -> Caps {
        Caps {
            search: true,
            ..Default::default()
        }
    }
    fn list(&self, id: &str, c: &Cancel, sink: Sink) -> Result<()> {
        if id.is_empty() && self.owner.is_empty() {
            return self.all(c, sink);
        }
        if id.is_empty() {
            let path = format!(
                "/users/{}/repos?per_page=100&sort=pushed",
                encode(segment(&self.owner)?)
            );
            return self.pages(path, c, |page| {
                sink(
                    page.iter()
                        .map(|v| self.repository(v))
                        .collect::<Result<_>>()?,
                );
                Ok(true)
            });
        }
        let loc = self.location(id, c)?;
        let tree = self.tree(loc.clone(), c)?;
        sink(tree.items(&loc.path, None, c)?);
        Ok(())
    }
    fn search(&self, q: &str, c: &Cancel, sink: Sink) -> Result<()> {
        let trees: Vec<_> = self
            .cache
            .lock()
            .map_err(|_| invalid())?
            .iter()
            .map(|e| e.tree.clone())
            .collect();
        let lower = q.to_lowercase();
        for tree in trees {
            let items = tree.items("", Some(&lower), c)?;
            if !items.is_empty() {
                sink(items)
            }
        }
        // GitHub would look through what everybody has. This is about the account.
        if self.owner.is_empty() {
            let known = |s: &Self| -> Result<_> {
                let repos = s.repos.lock().map_err(|_| invalid())?;
                Ok(repos
                    .as_ref()
                    .filter(|r| r.0.elapsed() < FRESH)
                    .map(|r| r.1.clone()))
            };
            let all = match known(self)? {
                Some(all) => all,
                None => {
                    self.all(c, &mut |_| {})?;
                    known(self)?.unwrap_or_default()
                }
            };
            let fits = |i: &&Item| {
                let text = format!("{} {}", i.name, i.note).to_lowercase();
                lower.split_whitespace().all(|w| text.contains(w))
            };
            let items: Vec<Item> = all.iter().filter(fits).cloned().collect();
            if !items.is_empty() {
                sink(items);
            }
            return Ok(());
        }
        self.pages(
            format!(
                "/search/repositories?q={}&per_page=100",
                encode(&format!("{q} in:name,description user:{}", self.owner))
            ),
            c,
            |page| {
                sink(
                    page.iter()
                        .map(|v| self.repository(v))
                        .collect::<Result<_>>()?,
                );
                Ok(true)
            },
        )
    }
    fn choices(&self, id: &str, c: &Cancel) -> Result<Vec<Choice>> {
        if id.is_empty() {
            return Ok(vec![]);
        }
        let mut loc = self.location(id, c)?;
        let mut choices = vec![Choice {
            label: loc.branch.clone(),
            folder_id: loc.id("", ""),
            current: true,
        }];
        self.pages(
            format!("/repos/{}/branches?per_page=100", path_url(&loc.repo)),
            c,
            |page| {
                for v in page {
                    let label = field(v, "name")?;
                    if label == choices[0].label {
                        continue;
                    }
                    loc.branch = label.into();
                    choices.push(Choice {
                        label: label.into(),
                        folder_id: loc.id("", ""),
                        current: false,
                    });
                    if choices.len() == 300 {
                        return Ok(false);
                    }
                }
                Ok(true)
            },
        )?;
        Ok(choices)
    }
    fn download(&self, item: &Item, dest: &Path, c: &Cancel, progress: Progress) -> Result<()> {
        if item.is_dir || item.note == "Submodule" {
            return Err(Error::Unsupported);
        }
        let loc = Location::parse(&item.id)?;
        let url = format!(
            "{}/repos/{}/git/blobs/{}",
            self.base,
            path_url(&loc.repo),
            encode(segment(&loc.sha)?)
        );
        secrets::atomic(dest, |f| {
            self.call(&url, true, c, |r| r.stream(c, f, progress))?;
            c.check()
        })
    }
}
pub struct DeviceCode {
    pub user_code: String,
    pub verify_url: String,
    pub expires_in_secs: u64,
}
#[derive(Deserialize)]
struct Device {
    user_code: String,
    verification_uri: String,
    device_code: String,
    expires_in: u64,
    interval: u64,
}
fn device_post(client: &Client, path: &str, body: String, c: &Cancel) -> Result<Value> {
    let mut r = client
        .request("POST", &format!("https://github.com/login/{path}"))
        .header("Accept", "application/json")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .bytes(body.into_bytes())
        .send(c, 65536)?;
    let result = r.json();
    wipe(&mut r.body);
    result
}
pub fn sign_in_with_browser(
    client_id: &str,
    private: bool,
    show_code: &dyn Fn(&DeviceCode),
    cancel: &Cancel,
) -> Result<(Account, Secret)> {
    let client = Client::new();
    let app = encode(client_id);
    let mut device: Device = serde_json::from_value(device_post(
        &client,
        "device/code",
        if private {
            format!("client_id={app}&scope=repo")
        } else {
            format!("client_id={app}")
        },
        cancel,
    )?)
    .map_err(|_| git_error())?;
    if device.verification_uri != "https://github.com/login/device" {
        return Err(invalid());
    }
    let start = Instant::now();
    let expires = Duration::from_secs(device.expires_in);
    show_code(&DeviceCode {
        user_code: device.user_code,
        verify_url: device.verification_uri,
        expires_in_secs: device.expires_in,
    });
    let mut interval = device.interval.max(1);
    let mut code = encode(&device.device_code);
    clear(&mut device.device_code);
    let result = (|| {
        while start.elapsed() < expires {
            let last = Instant::now();
            while last.elapsed().as_secs() < interval && start.elapsed() < expires {
                cancel.check()?;
                thread::sleep(Duration::from_millis(80))
            }
            if start.elapsed() >= expires {
                break;
            }
            let mut v=device_post(&client,"oauth/access_token",format!("client_id={app}&device_code={code}&grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code"),cancel)?;
            if let Value::String(token) = &mut v["access_token"] {
                let result = sign_in(token, cancel);
                clear(token);
                let (mut account, mut secret) = result?;
                if let Value::String(refresh) = &mut v["refresh_token"] {
                    secret.refresh = std::mem::take(refresh);
                    secret.expires_at =
                        http::now().saturating_add(v["expires_in"].as_i64().unwrap_or(0));
                    account.client_id = client_id.into();
                } else if private
                    && v["scope"]
                        .as_str()
                        .is_some_and(|scopes| !scopes.split([',', ' ']).any(|s| s == "repo"))
                {
                    return Err(Error::Denied(
                        "Private repository access was not granted.".into(),
                    ));
                }
                return Ok((account, secret));
            }
            match v["error"].as_str() {
                Some("authorization_pending") => {}
                Some("slow_down") => {
                    interval = interval
                        .saturating_add(5)
                        .max(v["interval"].as_u64().unwrap_or_default())
                }
                Some("access_denied") => {
                    return Err(Error::Denied("GitHub sign-in was declined.".into()))
                }
                Some("expired_token") => break,
                _ => return Err(Error::Auth("Could not sign in to GitHub.".into())),
            }
        }
        Err(Error::Auth("The GitHub sign-in code expired.".into()))
    })();
    clear(&mut code);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::tests::{ok, server};
    #[test]
    fn refresh_device() {
        let (base, h) = server(vec![
            "401 Unauthorized\r\n\r\n".into(),
            ok(r#"{"access_token":"fresh","refresh_token":"rotated","expires_in":3600}"#),
            ok("[]"),
        ]);
        let (mut cloud, store, account) =
            crate::gdrive::common::signed_in(Service::GitHub, base.clone(), false);
        cloud.tokens.endpoint(format!("{base}/refresh"));
        let mut github = Github::new("", String::new());
        github.base = base;
        github.source = Some(cloud.tokens);
        github.list("", &Cancel::new(), &mut |_| {}).unwrap();
        let requests = h.join().unwrap();
        assert!(requests[1].contains("grant_type=refresh_token"));
        assert!(!requests[1].contains("client_secret"));
        assert!(requests[2].contains("Bearer fresh"));
        assert_eq!(store.load(&account.id).unwrap().refresh, "rotated");
        store.remove(&account.id).unwrap();
    }
    #[test]
    fn parse_only() {
        assert_eq!(
            password(b"protocol=https\r\npassword=fake=a\r\n").unwrap(),
            "fake=a"
        );
        assert!(password(b"password=\n").is_err());
        assert_eq!(timestamp("1970-01-01T00:00:00Z"), 0);
        assert_eq!(timestamp("2020-01-01T00:00:00Z"), 1577836800);
        assert!(natural("item2", "Item10").is_lt());
        let loc = Location {
            repo: "org/project".into(),
            branch: "topic/test".into(),
            path: "a/b #é%".into(),
            sha: "abc".into(),
        };
        assert!(Location::parse(&loc.id(&loc.path, &loc.sha)).unwrap() == loc)
    }
    #[test]
    fn git_is_lazy_and_read_only() {
        let dir = std::env::temp_dir().join(secrets::id().unwrap());
        let p = open(
            &Account {
                id: "..".into(),
                service: Service::GitHub,
                label: String::new(),
                name: String::new(),
                host: "git".into(),
                client_id: String::new(),
                write: false,
            },
            &SecretStore::new(dir.clone()),
        )
        .unwrap();
        assert!(!dir.exists());
        assert!(!p.caps().upload);
        assert_eq!(p.make_dir("", "", &Cancel::new()), Err(Error::Unsupported));
    }
    #[test]
    fn github_page_cycle() {
        let (base, log) = server(vec![
            "200 OK\r\nLink: <$base/b>; rel=\"next\"\r\n\r\n[]".into(),
            "200 OK\r\nLink: <$base/a>; rel=\"next\"\r\n\r\n[]".into(),
        ]);
        let mut g = Github::new("org", "".into());
        g.base = base;
        assert!(matches!(
            g.pages("/a".into(), &Cancel::new(), |_| Ok(true)),
            Err(Error::Other(_))
        ));
        assert_eq!(log.join().unwrap().len(), 2);
    }
    #[test]
    fn an_account_finds_its_own_repositories() {
        let (base, log) = server(vec![ok(
            r#"[{"full_name":"Me/Garden","description":"Plans for the house","default_branch":"main"},{"full_name":"club/garden-fence","default_branch":"main"},{"full_name":"me/Other","default_branch":"main"}]"#,
        )]);
        let mut g = Github::new("", "token".into());
        g.base = base;
        g.login = "me".into();
        let c = Cancel::new();
        let find = |q: &str| {
            let mut names = vec![];
            g.search(q, &c, &mut |v| names.extend(v.into_iter().map(|i| i.name)))
                .unwrap();
            names
        };
        // Its own ones go by their short name, and one listing is enough for all of it.
        assert_eq!(find("garden"), ["Garden", "club/garden-fence"]);
        assert_eq!(find("house GARDEN"), ["Garden"]);
        assert!(find("nothing").is_empty());
        let requests = log.join().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].contains("/user/repos?"));
    }
    #[test]
    fn paging_tree_and_refresh() {
        let (base,h)=server(vec![
 r#"200 OK
Link: <$base/page2>; rel="next"

[{"full_name":"org/project","description":"test","size":2,"private":true,"default_branch":"topic/test"}]"#.replace('\n',"\r\n"),
 ok("[]"),"200 OK\r\nETag: \"v1\"\r\n\r\n".to_string()+r#"{"tree":[{"path":"f10","type":"blob","sha":"ab"},{"path":"f2","type":"commit","sha":"cd"},{"path":"sub","type":"tree","sha":"ef"},{"path":"sub/a #é%","type":"blob","sha":"ff"}]}"#,
 "304 Not Modified\r\n\r\n".into(),ok(r#"[{"name":"other"},{"name":"topic/test"}]"#),ok("file")]);
        let mut g = Github::new("org", "".into());
        g.base = base;
        let c = Cancel::new();
        let mut batches = vec![];
        g.list("", &c, &mut |v| batches.push(v)).unwrap();
        assert_eq!(batches.len(), 2);
        let repo = &batches[0][0];
        assert_eq!(repo.size, Some(2048));
        assert_eq!(repo.badge, Badge::Private);
        let mut items = vec![];
        g.list(&repo.id, &c, &mut |v| items = v).unwrap();
        assert_eq!(items[0].name, "sub");
        assert_eq!(items[1].note, "Submodule");
        let mut sub = vec![];
        g.list(&items[0].id, &c, &mut |v| sub = v).unwrap();
        assert!(sub[0].web_url.ends_with("/sub/a%20%23%C3%A9%25"));
        g.list(&repo.id, &c, &mut |v| assert_eq!(items, v)).unwrap();
        let choices = g.choices(&repo.id, &c).unwrap();
        assert_eq!(choices[0].label, "topic/test");
        assert_eq!(choices.len(), 2);
        let dest = std::env::temp_dir().join(secrets::id().unwrap());
        g.download(&sub[0], &dest, &c, &mut |_, _| {}).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"file");
        std::fs::remove_file(dest).unwrap();
        let requests = h.join().unwrap();
        assert!(requests[2].contains("topic%2Ftest?recursive=1"));
        assert!(requests[3].to_lowercase().contains("if-none-match: \"v1\""));
        assert!(requests[5].contains("/git/blobs/ff"));
    }
    #[test]
    fn truncated_tree() {
        let (base, h) = server(vec![
            ok(r#"{"default_branch":"main"}"#),
            ok(r#"{"tree":[],"truncated":true}"#),
            ok(r#"{"tree":[{"type":"tree","path":"folder","sha":"123"}]}"#),
            ok(r#"{"tree":[]}"#),
        ]);
        let mut g = Github::new("org", "".into());
        g.base = base;
        let mut dir = String::new();
        let c = Cancel::new();
        g.list("org/project", &c, &mut |v| dir = v[0].id.clone())
            .unwrap();
        g.list(&dir, &c, &mut |v| assert!(v.is_empty())).unwrap();
        let log = h.join().unwrap();
        assert!(log[2].contains("/trees/main "));
        assert!(log[3].contains("/trees/123 "));
    }
}
