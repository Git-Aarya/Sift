//! Where a pane can be: a folder on this PC, or one of the other lists and pages the app offers.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use connect::Service;

use super::network::{server, share};
use crate::config::Config;
use crate::sys::drives::{DriveKind, Known};
use crate::sys::reg;
use crate::ui::glyph;

use super::world::World;

#[derive(Clone, PartialEq, Eq, Debug, Hash)]
pub enum Place {
    Home,
    Folder(PathBuf),
    Search { text: String, within: Option<PathBuf> },
    Tag(u8),
    Recent,
    Bin,
    /// Inside an archive. `inner` uses forward slashes and is empty at the top.
    Archive { file: PathBuf, inner: String },
    /// A connected account. The trail leads from its root to the folder being shown.
    Cloud { account: String, trail: Vec<Step> },
    /// The folders that a computer in the network shares. Without a name, the computers around.
    Net(String),
    /// What takes up space below a folder.
    Space(PathBuf),
    Compare { left: PathBuf, right: PathBuf },
    /// Files with the same contents below a folder.
    Twins(PathBuf),
    Settings(u8),
}

#[derive(Clone, PartialEq, Eq, Debug, Hash)]
pub struct Step {
    pub id: String,
    pub name: String,
}

fn escape(s: &str) -> String {
    s.replace('%', "%25").replace('|', "%7C")
}
fn unescape(s: &str) -> String {
    s.replace("%7C", "|").replace("%25", "%")
}

// A control character cannot occur in a folder name. The query itself can contain slashes.
pub fn archive_parts(inner: &str) -> (&str, Option<&str>) {
    inner.split_once(super::remote::FIND).map_or((inner, None), |(dir, text)| (dir, Some(text)))
}

impl Place {
    pub fn archive_results(&self) -> bool {
        matches!(self, Place::Archive { inner, .. } if archive_parts(inner).1.is_some())
    }

    /// A path is a folder, unless it is only the name of another computer.
    pub fn at(p: PathBuf) -> Place {
        match server(&p) {
            Some(s) => Place::Net(s.into()),
            None => Place::Folder(p),
        }
    }

    /// How a place is written in the settings file. Folders are plain paths.
    pub fn to_text(&self) -> String {
        let join = |head: &str, parts: &[&str]| parts.iter().fold(head.to_string(), |s, p| s + "|" + &escape(p));
        let path = |p: &Path| p.to_string_lossy().into_owned();
        match self {
            Place::Home => "app:home".into(),
            Place::Folder(p) => path(p),
            Place::Search { text, within } => join("app:search", &[&within.as_deref().map(path).unwrap_or_default(), text]),
            Place::Tag(n) => format!("app:tag|{n}"),
            Place::Recent => "app:recent".into(),
            Place::Bin => "app:bin".into(),
            Place::Archive { file, inner } => join("app:archive", &[&path(file), inner]),
            Place::Cloud { account, trail } => {
                let mut parts = vec![account.as_str()];
                trail.iter().for_each(|s| parts.extend([s.id.as_str(), s.name.as_str()]));
                join("app:cloud", &parts)
            }
            Place::Net(host) => join("app:net", &[host]),
            Place::Compare { left, right } => join("app:compare", &[&path(left), &path(right)]),
            Place::Space(p) => join("app:space", &[&path(p)]),
            Place::Twins(p) => join("app:twins", &[&path(p)]),
            Place::Settings(n) => format!("app:settings|{n}"),
        }
    }

    pub fn parse(s: &str) -> Option<Place> {
        let Some(rest) = s.strip_prefix("app:") else { return (!s.is_empty()).then(|| Place::at(s.into())) };
        let mut parts = rest.split('|').map(unescape);
        let kind = parts.next()?;
        let mut rest: Vec<String> = parts.collect();
        let mut take = || if rest.is_empty() { String::new() } else { rest.remove(0) };
        Some(match kind.as_str() {
            "home" => Place::Home,
            "recent" => Place::Recent,
            "bin" => Place::Bin,
            "tag" => Place::Tag(take().parse().ok()?),
            "settings" => Place::Settings(take().parse().unwrap_or(0)),
            "search" => {
                let within = take();
                Place::Search { within: (!within.is_empty()).then(|| within.into()), text: take() }
            }
            "archive" => Place::Archive { file: take().into(), inner: take() },
            "compare" => {
                let (left, right) = (take(), take());
                if left.is_empty() || right.is_empty() { return None }
                Place::Compare { left: left.into(), right: right.into() }
            }
            "net" => Place::Net(take()),
            "space" => Place::Space(take().into()),
            "twins" => Place::Twins(take().into()),
            "cloud" => {
                let account = take();
                let trail = rest.chunks_exact(2).map(|c| Step { id: c[0].clone(), name: c[1].clone() }).collect();
                Place::Cloud { account, trail }
            }
            _ => return None,
        })
    }

    /// Reads what Windows or another program wants to have opened. They mean a folder that is really
    /// called `%TEMP%`.
    pub fn given(text: &str) -> Option<Place> {
        let t = text.trim().trim_matches('"');
        let p = Path::new(t);
        if t.contains('%') && p.is_absolute() { Some(Place::at(tidy(p))) } else { Place::typed(text, None) }
    }

    /// Reads what someone typed in the address bar. Understands `%TEMP%`, `~`, `shell:startup`,
    /// `file:///` links, forward slashes and paths relative to the current folder.
    pub fn typed(text: &str, here: Option<&Path>) -> Option<Place> {
        let t = text.trim().trim_matches('"').trim();
        if t.is_empty() {
            return None;
        }
        if t.starts_with("app:") {
            return Place::parse(t);
        }
        if let Some(repo) = github_repo(t) {
            return Some(repo);
        }
        let low = t.to_ascii_lowercase();
        if let Some(name) = low.strip_prefix("shell:") {
            return shell_folder(name).map(Place::Folder);
        }
        let t = match (low.strip_prefix("file:///"), low.split_once("://")) {
            (Some(_), _) => percent_decode(&t[8..]),
            // How other systems write a shared folder.
            (_, Some(("file" | "smb", rest))) => format!("\\\\{}", percent_decode(&t[t.len() - rest.len()..])),
            _ => t.to_string(),
        };
        let mut t = expand(&t).replace('/', "\\");
        if t.starts_with("\\\\\\\\") && t.len() > 4 {
            // Copied out of a program's source, where each of them is written twice.
            t = t.replace("\\\\", "\\");
        }
        if t == "~" || t.starts_with("~\\") {
            let home = Known::Home.path()?.to_string_lossy().into_owned();
            t.replace_range(..1, &home);
        }
        let b = t.as_bytes();
        if b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            t.push('\\');
        }
        if t.starts_with("\\\\") && t.trim_matches('\\').is_empty() {
            return Some(Place::Net(String::new()));
        }
        let p = PathBuf::from(&t);
        if let net @ Place::Net(_) = Place::at(p.clone()) {
            return Some(net);
        }
        let full = if p.is_absolute() || t.starts_with("\\\\") {
            p
        } else {
            // `here.join("\\x")` keeps the drive, which is what "\x" means.
            here?.join(p)
        };
        Some(Place::Folder(tidy(&full)))
    }

    /// Where a path leads that goes on inside an archive. The archive itself is also a file that can
    /// be selected, so it is only opened to `enter` it.
    pub fn into_archive(p: &Path, enter: bool) -> Option<Place> {
        let file = p.ancestors().find(|a| a.is_file()).filter(|a| archive::is_archive(a) && (enter || *a != p))?;
        let inner = p.strip_prefix(file).ok()?.to_string_lossy().replace('\\', "/");
        Some(Place::Archive { file: file.into(), inner })
    }

    /// The path of something in an archive, as if that were a folder.
    pub fn path_in(archive: &Path, inner: &str) -> PathBuf {
        if inner.is_empty() { archive.into() } else { archive.join(inner.replace('/', "\\")) }
    }

    /// The folder on disk this place stands for, if there is one.
    pub fn folder(&self) -> Option<&Path> {
        match self {
            Place::Folder(p) | Place::Space(p) | Place::Twins(p) => Some(p),
            _ => None,
        }
    }

    /// Whether this is a folder in the archive that this file is.
    pub fn is_in_archive(&self, zip: &Path) -> bool {
        matches!(self, Place::Archive { file, .. } if file == zip)
    }
    /// Drawn by code of its own, not as a list of files.
    pub fn is_page(&self) -> bool {
        matches!(self, Place::Home | Place::Settings(_) | Place::Space(_) | Place::Compare { .. })
    }

    /// Which saved view settings apply.
    pub fn key(&self) -> String {
        match self {
            Place::Folder(p) => p.to_string_lossy().to_lowercase(),
            // Phones have much the same folders, and one of them may show photos and another one music.
            Place::Cloud { trail, .. } if self.on_phone() => match trail.last() {
                Some(s) if s.id.starts_with(super::remote::FIND) => "app:phone-search".into(),
                s => format!("app:phone|{}", s.map_or("", |s| s.id.as_str())),
            },
            // The list of projects or folders at the top has little to do with what is in them.
            Place::Cloud { account, trail } => format!("app:cloud|{account}{}", if trail.is_empty() { "|" } else { "" }),
            Place::Archive { .. } if self.archive_results() => "app:archive-search".into(),
            Place::Archive { .. } => "app:archive".into(),
            Place::Search { .. } => "app:search".into(),
            Place::Tag(_) => "app:tag".into(),
            Place::Twins(_) => "app:twins".into(),
            p => p.to_text(),
        }
    }

    pub fn phone(id: &str) -> Place {
        Place::Cloud { account: format!("{PHONE}{id}"), trail: Vec::new() }
    }
    pub fn on_phone(&self) -> bool {
        matches!(self, Place::Cloud { account, .. } if account.starts_with(PHONE))
    }

    pub fn parent(&self) -> Option<Place> {
        match self {
            Place::Home => None,
            Place::Folder(p) => Some(match p.parent() {
                Some(q) => Place::Folder(q.into()),
                None => share(p).map_or(Place::Home, |s| Place::Net(s.0.into())),
            }),
            Place::Net(host) if !host.is_empty() => Some(Place::Net(String::new())),
            Place::Archive { file, inner } if self.archive_results() => Some(Place::Archive { file: file.clone(), inner: archive_parts(inner).0.into() }),
            Place::Archive { file, inner } if inner.is_empty() => file.parent().map(|p| Place::Folder(p.into())),
            Place::Archive { file, inner } => {
                let up = inner.rsplit_once('/').map(|(a, _)| a).unwrap_or("");
                Some(Place::Archive { file: file.clone(), inner: up.into() })
            }
            Place::Cloud { account, trail } if !trail.is_empty() => Some(Place::Cloud { account: account.clone(), trail: trail[..trail.len() - 1].to_vec() }),
            Place::Compare { left, .. } => left.parent().map(|p| Place::Folder(p.into())).or(Some(Place::Home)),
            Place::Space(p) => Some(p.parent().map(|q| Place::Space(q.into())).unwrap_or(Place::Home)),
            Place::Twins(p) => Some(Place::Folder(p.clone())),
            Place::Search { within: Some(p), .. } => Some(Place::Folder(p.clone())),
            _ => Some(Place::Home),
        }
    }

    /// What it is called in the place it is in.
    pub fn leaf(&self) -> Option<OsString> {
        match self {
            Place::Archive { .. } if self.archive_results() => None,
            Place::Archive { file, inner } => match inner.rsplit('/').next() {
                Some(n) if !n.is_empty() => Some(n.into()),
                _ => file.file_name().map(|n| n.to_os_string()),
            },
            Place::Cloud { trail, .. } => trail.last().map(|s| s.name.clone().into()),
            Place::Net(host) => Some(host.into()),
            Place::Folder(p) if p.parent().is_none() => share(p).map(|s| s.1.into()),
            p => p.folder().and_then(Path::file_name).map(|n| n.to_os_string()),
        }
    }

    /// Each step from the outermost place to this one.
    pub fn trail(&self) -> Vec<Place> {
        match self {
            Place::Folder(p) => {
                let mut v: Vec<Place> = share(p).map(|s| Place::Net(s.0.into()).trail()).unwrap_or_default();
                let up: Vec<Place> = p.ancestors().filter(|a| !a.as_os_str().is_empty()).map(|a| Place::Folder(a.into())).collect();
                v.extend(up.into_iter().rev());
                v
            }
            Place::Net(host) if !host.is_empty() => vec![Place::Net(String::new()), self.clone()],
            Place::Archive { file, inner } => {
                let mut v = Place::Folder(file.parent().map(Into::into).unwrap_or_default()).trail();
                v.push(Place::Archive { file: file.clone(), inner: String::new() });
                let (inner, search) = archive_parts(inner);
                let ends = inner.match_indices('/').map(|(i, _)| i).chain((!inner.is_empty()).then_some(inner.len()));
                v.extend(ends.map(|i| Place::Archive { file: file.clone(), inner: inner[..i].into() }));
                if search.is_some() { v.push(self.clone()); }
                v
            }
            Place::Cloud { account, trail } => (0..=trail.len()).map(|n| Place::Cloud { account: account.clone(), trail: trail[..n].to_vec() }).collect(),
            p => vec![p.clone()],
        }
    }
}

/// Removes `.` and `..` without asking the disk.
fn tidy(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if out.parent().is_some() {
                    out.pop();
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// Fills in `%NAME%` from the environment. Unknown names stay as they are.
fn expand(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(a) = rest.find('%') {
        out.push_str(&rest[..a]);
        let after = &rest[a + 1..];
        match after.find('%').and_then(|b| std::env::var(&after[..b]).ok().filter(|_| b > 0).map(|v| (b, v))) {
            Some((b, v)) => {
                out.push_str(&v);
                rest = &after[b + 1..];
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out + rest
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        match hex {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The special folders Explorer accepts after `shell:`.
fn shell_folder(name: &str) -> Option<PathBuf> {
    let known = match name {
        "desktop" => Some(Known::Desktop),
        "downloads" => Some(Known::Downloads),
        "personal" | "documents" | "my documents" => Some(Known::Documents),
        "my pictures" | "pictures" => Some(Known::Pictures),
        "my music" | "music" => Some(Known::Music),
        "my video" | "videos" => Some(Known::Videos),
        "profile" => Some(Known::Home),
        _ => None,
    };
    if let Some(k) = known {
        return k.path();
    }
    let user = |n| reg::text(reg::HKEY_CURRENT_USER, "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\User Shell Folders", n);
    let shared = |n| reg::text(reg::HKEY_LOCAL_MACHINE, "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\User Shell Folders", n);
    match name {
        "startup" => user("Startup"),
        "sendto" => user("SendTo"),
        "recent" => user("Recent"),
        "templates" => user("Templates"),
        "programs" => user("Programs"),
        "start menu" => user("Start Menu"),
        "appdata" => user("AppData"),
        "local appdata" => user("Local AppData"),
        "common startup" => shared("Common Startup"),
        "common start menu" => shared("Common Start Menu"),
        "common programs" => shared("Common Programs"),
        "common desktop" => shared("Common Desktop"),
        "common appdata" => std::env::var("ProgramData").ok(),
        "fonts" => std::env::var("SystemRoot").ok().map(|w| w + "\\Fonts"),
        "windows" => std::env::var("SystemRoot").ok(),
        "system" => std::env::var("SystemRoot").ok().map(|w| w + "\\System32"),
        _ => None,
    }
    .map(PathBuf::from)
}

/// The account name that stands for public GitHub projects, which need no sign-in.
pub const PUBLIC_GITHUB: &str = "github:";

/// The same for a phone, camera or player on a cable. What Windows calls it follows.
pub const PHONE: &str = "phone:";

/// `github.com/owner/repo` as a place, so any public project can be browsed by pasting its link.
/// Links to a folder or file inside lead right there.
/// The name of the file that a link to GitHub is about. The place is the folder it is in.
pub fn github_file(t: &str) -> Option<String> {
    let t = t.trim();
    github_repo(t)?;
    let path = t.split(['?', '#']).next()?.trim_end_matches('/');
    let mut parts = path.split_once("github.com/")?.1.split('/').skip(2);
    (parts.next()? == "blob" && parts.next().is_some()).then(|| parts.last().map(percent_decode)).flatten()
}

fn github_repo(t: &str) -> Option<Place> {
    let rest = t.trim_start_matches("https://").trim_start_matches("http://").trim_start_matches("www.").strip_prefix("github.com/")?;
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let mut parts = rest.split('/').filter(|p| !p.is_empty());
    let ok = |s: &str| s.len() <= 100 && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c));
    let owner = parts.next().filter(|s| ok(s))?;
    let repo = parts.next().map(|r| r.trim_end_matches(".git")).filter(|s| ok(s));
    let mut trail: Vec<Step> = repo.map(|r| Step { id: format!("{owner}/{r}"), name: r.into() }).into_iter().collect();
    if let (Some(repo), Some(kind @ ("tree" | "blob")), Some(branch)) = (repo, parts.next(), parts.next()) {
        // A branch with a slash in its name can't be told from a folder, so the first part it is.
        let encode = |s: &str| {
            let mut out = String::new();
            for b in percent_decode(s).bytes() {
                if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { out.push(b as char) } else { out += &format!("%{b:02X}") }
            }
            out
        };
        trail[0].id = format!("{owner}/{repo}/{}", encode(branch));
        let mut folders: Vec<&str> = parts.collect();
        if kind == "blob" {
            folders.pop();
        }
        for n in 1..=folders.len() {
            trail.push(Step { id: format!("{owner}/{repo}/{}/{}", encode(branch), encode(&folders[..n].join("/"))), name: percent_decode(folders[n - 1]) });
        }
    }
    Some(Place::Cloud { account: format!("{PUBLIC_GITHUB}{owner}"), trail })
}

/// Names and symbols for places, which depend on settings and on this PC's drives.
#[derive(Clone, Copy)]
pub struct Names<'a> {
    pub cfg: &'a Config,
    pub world: &'a World,
}

impl Names<'_> {
    pub fn title(&self, p: &Place) -> String {
        let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned());
        match p {
            Place::Home => "Home".into(),
            Place::Folder(p) => match name(p) {
                Some(n) => n,
                None => self.root(p),
            },
            Place::Search { text, within } => {
                if let Some(s) = super::side::SMART.iter().find(|s| within.is_none() && s.1 == text) {
                    return s.0.into();
                }
                match self.cfg.searches.iter().find(|s| s.within == *within && s.text == *text) {
                    Some(s) => s.name.clone(),
                    None if text.trim().is_empty() => within.as_ref().map_or("Search".into(), |d| format!("All in {}", self.title(&Place::Folder(d.clone())))),
                    None => super::sieve::title(text),
                }
            }
            Place::Tag(n) => self.tag(*n),
            Place::Recent => "Recent".into(),
            Place::Bin => "Recycle Bin".into(),
            Place::Archive { inner, .. } if p.archive_results() => format!("\u{201c}{}\u{201d}", archive_parts(inner).1.unwrap_or_default()),
            Place::Archive { file, inner } => match inner.rsplit('/').next() {
                Some(n) if !n.is_empty() => n.into(),
                _ => name(file).unwrap_or_default(),
            },
            Place::Cloud { account, trail } => match trail.last() {
                Some(s) => s.name.clone(),
                None => self.account(account),
            },
            Place::Net(host) if host.is_empty() => "Network".into(),
            Place::Net(host) => host.clone(),
            Place::Compare { left, right } => {
                let (mut a, mut b) = (left.as_path(), right.as_path());
                while a.file_name() == b.file_name() && a != b {
                    let (Some(x), Some(y)) = (a.parent(), b.parent()) else { break };
                    (a, b) = (x, y);
                }
                let label = |p: &Path| name(p).unwrap_or_else(|| self.root(p));
                format!("{} and {}", label(a), label(b))
            }
            Place::Space(p) => format!("Space in {}", name(p).unwrap_or_else(|| self.root(p))),
            Place::Twins(p) => format!("Duplicates in {}", name(p).unwrap_or_else(|| self.root(p))),
            Place::Settings(_) => "Settings".into(),
        }
    }

    fn root(&self, p: &Path) -> String {
        if let Some(d) = self.world.drives.iter().find(|d| d.root == *p) {
            return d.title();
        }
        // A share is its own root: "\\server\share\".
        let s = p.to_string_lossy();
        match s.trim_matches('\\').rsplit('\\').next() {
            Some(n) if s.starts_with("\\\\") && !n.is_empty() => n.into(),
            _ => s.trim_end_matches('\\').into(),
        }
    }

    pub fn tag(&self, n: u8) -> String {
        self.cfg.tag_names.get(n as usize).filter(|s| !s.is_empty()).cloned().unwrap_or_else(|| crate::ui::theme::TAGS[n as usize % 8].0.into())
    }

    pub fn account(&self, id: &str) -> String {
        if let Some(owner) = id.strip_prefix(PUBLIC_GITHUB) {
            return owner.into();
        }
        if let Some(p) = id.strip_prefix(PHONE) {
            return self.world.phones.iter().find(|f| f.id == p).map_or_else(|| "Phone or camera".into(), |f| f.name.clone());
        }
        self.cfg.accounts.iter().find(|a| a.id == id).map(|a| a.title().to_string()).unwrap_or_else(|| "Account".into())
    }

    pub fn glyph(&self, p: &Place) -> char {
        match p {
            Place::Home => glyph::HOME,
            Place::Folder(p) => {
                if let Some((k, _)) = self.world.known.iter().find(|(_, q)| q == p) {
                    return known_glyph(*k);
                }
                if let Some(d) = self.world.drives.iter().find(|d| d.root == *p) {
                    return drive_glyph(d.kind);
                }
                if self.world.synced.iter().any(|s| s.path == *p) {
                    return glyph::CLOUD;
                }
                if self.world.linux.iter().any(|s| s.1 == *p) {
                    return glyph::LINUX;
                }
                glyph::FOLDER
            }
            Place::Search { .. } => glyph::SEARCH,
            Place::Tag(_) => glyph::TAG,
            Place::Recent => glyph::RECENT,
            Place::Bin => glyph::DELETE,
            Place::Archive { .. } if p.archive_results() => glyph::SEARCH,
            Place::Archive { .. } => glyph::ZIP,
            Place::Cloud { account, .. } if account.starts_with(PUBLIC_GITHUB) => glyph::CODE,
            Place::Cloud { account, .. } if account.starts_with(PHONE) => phone_glyph(&self.account(account)),
            Place::Cloud { account, .. } => self.cfg.accounts.iter().find(|a| a.id == *account).map(|a| service_glyph(a.service)).unwrap_or(glyph::CLOUD),
            Place::Net(_) => glyph::NETWORK,
            Place::Compare { .. } => glyph::SPLIT,
            Place::Space(_) => glyph::CHART,
            Place::Twins(_) => glyph::STACK,
            Place::Settings(_) => glyph::SETTINGS,
        }
    }
}

pub fn known_glyph(k: Known) -> char {
    match k {
        Known::Home => glyph::PERSON,
        Known::Desktop => glyph::DESKTOP,
        Known::Documents => glyph::DOCUMENT,
        Known::Downloads => glyph::DOWNLOAD,
        Known::Pictures => glyph::PICTURE,
        Known::Music => glyph::MUSIC,
        Known::Videos => glyph::VIDEO,
    }
}
pub fn drive_glyph(k: DriveKind) -> char {
    match k {
        DriveKind::Fixed => glyph::DRIVE,
        DriveKind::Removable => glyph::USB,
        DriveKind::Network => glyph::NETWORK,
        DriveKind::Optical => glyph::DISC,
    }
}
/// Only its name tells a camera from a phone before it has answered, which can take long.
pub fn phone_glyph(name: &str) -> char {
    const CAMERAS: [&str; 9] = ["camera", "canon", "nikon", "eos", "gopro", "lumix", "fujifilm", "olympus", "pentax"];
    let name = name.to_lowercase();
    if name.split(|c: char| !c.is_alphanumeric()).any(|w| CAMERAS.contains(&w)) { glyph::CAMERA } else { glyph::PHONE }
}
pub fn service_glyph(s: Service) -> char {
    match s {
        Service::GitHub => glyph::CODE,
        Service::GoogleDrive | Service::OneDrive | Service::Rclone => glyph::CLOUD,
        Service::Gmail | Service::Outlook | Service::Imap => glyph::MAIL,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_survive_being_saved() {
        let step = |a: &str, b: &str| Step { id: a.into(), name: b.into() };
        for p in [
            Place::Home,
            Place::Folder("C:\\Some Folder\\50% off".into()),
            Place::Search { text: "a|b %7C".into(), within: Some("D:\\x".into()) },
            Place::Search { text: "ext:pdf".into(), within: None },
            Place::Tag(3),
            Place::Archive { file: "C:\\a.zip".into(), inner: "x/y".into() },
            Place::Cloud { account: "q1".into(), trail: vec![step("id|1", "Na%me"), step("", "b")] },
            Place::Compare { left: "C:/old/a.txt".into(), right: "D:/new/a.txt".into() },
            Place::Space("C:\\".into()),
            Place::Settings(4),
        ] {
            assert_eq!(Place::parse(&p.to_text()), Some(p));
        }
        assert_eq!(Place::parse(""), None);
        assert_eq!(Place::parse("app:nonsense"), None);
    }

    #[test]
    fn typed_addresses() {
        let here = Path::new("C:\\Users\\me");
        let go = |t: &str| match Place::typed(t, Some(here)) {
            Some(Place::Folder(p)) => p.to_string_lossy().into_owned(),
            other => format!("{other:?}"),
        };
        assert_eq!(go("d:"), "d:\\");
        assert_eq!(go(" \"C:/Program Files/x\" "), "C:\\Program Files\\x");
        assert_eq!(go("..\\other"), "C:\\Users\\other");
        assert_eq!(go("a\\.\\b"), "C:\\Users\\me\\a\\b");
        assert_eq!(go("\\Windows"), "C:\\Windows");
        assert_eq!(go("..\\..\\..\\.."), "C:\\");
        assert_eq!(go("file:///C:/My%20Docs"), "C:\\My Docs");
        assert_eq!(go("%SystemRoot%\\Fonts").to_lowercase(), "c:\\windows\\fonts");
        assert_eq!(go("100%\\x"), "C:\\Users\\me\\100%\\x");
        assert!(go("\\\\server\\share\\a").starts_with("\\\\server\\share\\a"));
        match Place::typed("https://github.com/rust-lang/rust/tree/master", None) {
            Some(Place::Cloud { account, trail }) => assert_eq!((account.as_str(), trail[0].name.as_str()), ("github:rust-lang", "rust")),
            other => panic!("{other:?}"),
        }
        assert_eq!(Place::typed("relative", None), None);
        let file = |t: &str| github_file(&format!("https://github.com/{t}"));
        assert_eq!(file("a/b/blob/main/docs/Read%20me.md?plain=1#L3").as_deref(), Some("Read me.md"));
        assert_eq!(file("a/b/blob/main/x.rs/").as_deref(), Some("x.rs"));
        for none in ["a/b/tree/main/docs", "a/b/blob/main", "a/b/blob", "a/b", "a", ""] {
            assert_eq!(file(none), None, "{none}");
        }
    }

    #[test]
    fn trails_and_parents() {
        let p = Place::Folder("C:\\a\\b".into());
        assert_eq!(p.trail(), vec![Place::Folder("C:\\".into()), Place::Folder("C:\\a".into()), p.clone()]);
        assert_eq!(p.parent(), Some(Place::Folder("C:\\a".into())));
        assert_eq!(Place::Folder("C:\\".into()).parent(), Some(Place::Home));
        let z = Place::Archive { file: "C:\\a\\x.zip".into(), inner: "d/e".into() };
        assert_eq!(z.trail().len(), 5);
        assert_eq!(z.parent(), Some(Place::Archive { file: "C:\\a\\x.zip".into(), inner: "d".into() }));
    }
}
