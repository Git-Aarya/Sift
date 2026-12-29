//! The settings file. Every window has all settings in memory but writes only what was changed in
//! it. So windows never undo each other's changes, and whatever this version can't read or doesn't
//! know stays in the file the way it is.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::{Config, ThemeMode, VERSION};
use crate::sys::fmt;
use crate::sys::turn::Turn;

/// Far more than anybody's notes and tags take up.
const MOST: u64 = 16 << 20;
/// What one window looks like. The last one to save has the say.
const OWN: [&str; 3] = ["active_tab", "tabs", "window"];
/// How far the spare copy may fall behind.
const SPARE: Duration = Duration::from_secs(20 * 3600);
/// Virus scanners and backups hold on to a file for a moment. This is how often to try again.
const TRIES: u32 = 8;
const PAUSE: Duration = Duration::from_millis(25);

pub struct Store {
    path: PathBuf,
    /// What was in the file the last time, the way this version understands it.
    base: Vec<u8>,
    /// Which save was the last one.
    last: u64,
    /// The last save that brought news from other windows, and what this window had then. Until it
    /// has `heard` of them, that is what its settings have to be compared with.
    told: u64,
    sent: Vec<u8>,
}

/// What came out of saving.
#[derive(Default)]
pub struct Saved {
    /// There is something new in the file, which other windows want to know.
    pub wrote: bool,
    /// All settings, if some of them were changed elsewhere in the meantime.
    pub news: Option<Config>,
}

enum Found {
    Good(Value),
    Damaged,
    Missing,
    /// It is there, but can't be opened at the moment.
    Locked(io::Error),
}

fn read(path: &Path) -> Found {
    let mut tries = 0;
    loop {
        let mut text = Vec::new();
        match std::fs::File::open(path).and_then(|f| f.take(MOST + 1).read_to_end(&mut text)) {
            Ok(_) => {
                // Some editors put this mark at the start.
                let plain = text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&text);
                let v = if text.len() as u64 > MOST { None } else { serde_json::from_slice::<Value>(plain).ok() };
                return v.filter(Value::is_object).map_or(Found::Damaged, Found::Good);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Found::Missing,
            Err(e) if tries == TRIES => return Found::Locked(e),
            Err(_) => (tries, _) = (tries + 1, std::thread::sleep(PAUSE)),
        }
    }
}

/// Writes to a second file first, so that a crash or a full disk can't leave half of one.
pub fn write(path: &Path, v: &impl Serialize) -> io::Result<()> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let text = serde_json::to_vec_pretty(v)?;
    if text.len() as u64 > MOST {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "The settings are too large to save."));
    }
    // Nobody else may write to the same one. A crash can have left some of them.
    let (new, mut f) = loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let new = path.with_extension(format!("{}-{n}.tmp", std::process::id()));
        match std::fs::File::create_new(&new) {
            Ok(f) => break (new, f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && n % 100 != 99 => {}
            Err(e) => return Err(e),
        }
    };
    // Otherwise a power cut could leave a file full of zeros under the right name.
    let written = f.write_all(&text).and_then(|()| f.sync_all());
    drop(f);
    if let Err(e) = written {
        let _ = std::fs::remove_file(&new);
        return Err(e);
    }
    let mut done = std::fs::rename(&new, path);
    for _ in 0..TRIES {
        if done.is_ok() || !new.exists() {
            break;
        }
        std::thread::sleep(PAUSE);
        done = std::fs::rename(&new, path);
    }
    if done.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    done
}

/// Keeps a file that can't be read, in case someone was changing it by hand.
fn keep(path: &Path) {
    let Ok(text) = std::fs::read(path) else { return };
    if text.iter().all(|b| matches!(b, 0 | b' ' | b'\r' | b'\n')) {
        return;
    }
    for n in 1..100 {
        let to = path.with_extension(if n == 1 { "damaged.json".into() } else { format!("damaged-{n}.json") });
        match std::fs::read(&to) {
            Ok(t) if t == text => return,
            Ok(_) => {}
            Err(_) => {
                let _ = std::fs::write(&to, &text);
                return;
            }
        }
    }
}

/// Where a second, older copy of the settings is.
fn spare(path: &Path) -> PathBuf {
    path.with_extension("backup.json")
}

/// Settings from a file that someone chose. Fails with the reason, in words for people.
pub fn import(path: &Path) -> Result<Config, String> {
    let v = match read(path) {
        Found::Good(v) => v,
        Found::Damaged => return Err("That file doesn\u{2019}t hold settings of Sift, or it is damaged.".into()),
        Found::Missing => return Err("That file isn\u{2019}t there any more.".into()),
        Found::Locked(e) => return Err(fileops::Error::from(e).to_string()),
    };
    let known = v.get("theme_mode").is_some_and(|m| ThemeMode::deserialize(m).is_ok()) && v.get("toolbar").is_some_and(Value::is_array);
    if !known {
        return Err("That file doesn\u{2019}t hold settings of Sift.".into());
    }
    if v.get("version").and_then(Value::as_u64).unwrap_or(0) > VERSION as u64 {
        return Err("That file comes from a newer version of Sift.".into());
    }
    Ok(Config::from_value(&v))
}

/// What `mine` changed since `base`, on top of `theirs`.
pub fn rebase(base: &Config, mine: &Config, theirs: &Config) -> Config {
    Config::from_value(&together(&value(base), &value(mine), &value(theirs)))
}

fn value(c: &Config) -> Value {
    serde_json::to_value(c).unwrap_or_default()
}

/// The part of a file that this version understands, and what it takes for the rest.
fn normal(raw: &Value) -> Value {
    value(&Config::decode(raw).0)
}

/// Puts what a window changed, which is how `mine` differs from `base`, on top of a file.
fn together(base: &Value, mine: &Value, raw: &Value) -> Value {
    let theirs = normal(raw);
    let mut all = raw.as_object().cloned().unwrap_or_default();
    for (k, v) in mine.as_object().into_iter().flatten() {
        let new = match k.as_str() {
            k if OWN.contains(&k) => Some(v.clone()),
            // An older version leaves the mark of a newer one alone.
            "version" => Some(raw.get(k).and_then(Value::as_u64).unwrap_or(0).max(VERSION as u64).into()),
            "tag_names" if base.get(k) != Some(v) => Some(tag_names(&base[k], v, &theirs[k])),
            "accounts" if base.get(k) != Some(v) => Some(accounts(&base[k], v, &theirs[k], &raw[k])),
            _ => merge(base.get(k), Some(v), theirs.get(k), raw.get(k)),
        };
        match new {
            Some(v) => all.insert(k.clone(), v),
            None => all.remove(k),
        };
    }
    Value::Object(all)
}

/// Each position is a colour. A missing name means the usual one.
fn tag_names(base: &Value, mine: &Value, theirs: &Value) -> Value {
    let name = |v: &Value, i: usize| v[i].as_str().unwrap_or_default().to_string();
    let len = |v: &Value| v.as_array().map_or(0, Vec::len);
    let mut names = Vec::new();
    for i in 0..len(mine).max(len(theirs)) {
        let m = name(mine, i);
        names.push(if m == name(base, i) { name(theirs, i) } else { m });
    }
    if names.iter().all(String::is_empty) {
        names.clear();
    }
    json!(names)
}

/// A new name and new permissions can belong to the same account.
fn accounts(base: &Value, mine: &Value, theirs: &Value, raw: &Value) -> Value {
    fn rows(v: &Value) -> &[Value] {
        v.as_array().map_or(&[], Vec::as_slice)
    }
    fn find<'a>(v: &'a Value, id: &Value) -> Option<&'a Value> {
        rows(v).iter().find(|a| a.get("id") == Some(id))
    }
    let same_order = rows(mine).iter().map(|a| &a["id"]).eq(rows(base).iter().map(|a| &a["id"]));
    let (first, second) = if same_order { (theirs, mine) } else { (mine, theirs) };
    let mut all = Vec::new();
    for a in rows(first).iter().chain(rows(second).iter().filter(|a| find(first, &a["id"]).is_none())) {
        let id = &a["id"];
        let (b, m, t) = (find(base, id), find(mine, id), find(theirs, id));
        if b.is_some() && (m.is_none() || t.is_none()) {
            continue;
        }
        all.extend(merge(b, m, t, find(raw, id)));
    }
    // A newer version may know more services.
    all.extend(rows(raw).iter().filter(|a| find(theirs, &a["id"]).is_none()).cloned());
    Value::Array(all)
}

/// One value: `theirs` is the part of `raw` that this version understands.
fn merge(base: Option<&Value>, mine: Option<&Value>, theirs: Option<&Value>, raw: Option<&Value>) -> Option<Value> {
    if mine == base {
        return raw.cloned();
    }
    match (mine, raw) {
        (Some(Value::Object(m)), Some(Value::Object(r))) => {
            let of = |v: Option<&Value>, k: &str| v.and_then(|v| v.get(k)).cloned();
            let new = r.keys().filter(|k| !m.contains_key(*k));
            Some(Value::Object(m.keys().chain(new).filter_map(|k| Some((k.clone(), merge(of(base, k).as_ref(), m.get(k), of(theirs, k).as_ref(), r.get(k))?))).collect()))
        }
        (Some(Value::Array(m)), _) => {
            let (Some(Value::Array(b)), Some(Value::Array(t))) = (base, theirs) else { return mine.cloned() };
            if b == t {
                return mine.cloned();
            }
            // Both changed the list: without what the others took out, and with what they added.
            let mut all: Vec<Value> = m.iter().filter(|v| t.contains(v) || !b.contains(v)).cloned().collect();
            all.extend(t.iter().filter(|v| !b.contains(v) && !m.contains(v)).cloned());
            Some(Value::Array(all))
        }
        _ => mine.cloned(),
    }
}

impl Store {
    /// For settings that didn't come from the file.
    pub fn new(path: PathBuf, cfg: &Config) -> Self {
        Self { path, base: serde_json::to_vec(&value(cfg)).unwrap_or_default(), last: 0, told: 0, sent: Vec::new() }
    }

    /// Reads the settings. The text is something their owner should know about them.
    pub fn open(path: PathBuf) -> (Self, Config, Option<String>) {
        let (found, problem) = match read(&path) {
            Found::Good(v) => {
                let odd = Config::decode(&v).1;
                let problem = (!odd.is_empty()).then(|| {
                    keep(&path);
                    format!("Something in the settings file can\u{2019}t be read: {}. The rest is in use.", odd.join(", "))
                });
                (v, problem)
            }
            Found::Missing => (json!({}), None),
            Found::Locked(e) => (json!({}), Some(format!("Your settings can\u{2019}t be read at the moment, so these are the usual ones. {}", fileops::Error::from(e)))),
            Found::Damaged => {
                keep(&path);
                match read(&spare(&path)) {
                    Found::Good(v) => {
                        let day = crate::sys::list::stat(&spare(&path)).map(|m| fmt::long_day(m.modified)).unwrap_or_default();
                        (v, Some(format!("The settings file was damaged. These are your settings from {day}.")))
                    }
                    _ => (json!({}), Some("The settings file was damaged, so these are the usual ones. The old file is still there.".into())),
                }
            }
        };
        let cfg = Config::from_value(&found);
        (Self { base: serde_json::to_vec(&normal(&found)).unwrap_or_default(), ..Self::new(path, &Config::default()) }, cfg, problem)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn known(&self) -> Value {
        serde_json::from_slice(&self.base).unwrap_or_default()
    }
    /// What the settings of this window were like before its latest changes, when it has `heard` of
    /// everything up to one save.
    fn before(&self, heard: u64) -> Value {
        if self.told > heard {
            return serde_json::from_slice(&self.sent).unwrap_or_default();
        }
        self.known()
    }

    /// Adds what was changed in this window to the file. `n` goes up with every save, so one that
    /// was held up can't undo a newer one.
    pub fn save(&mut self, mine: &Config, n: u64, heard: u64) -> io::Result<Saved> {
        if n < self.last {
            return Ok(Saved::default());
        }
        self.last = n;
        // If another window takes forever, two at once are still better than none.
        let _turn = Turn::take("writes settings", &self.path, 3000);
        let (raw, there) = match read(&self.path) {
            Found::Good(v) => (v, true),
            Found::Locked(e) => return Err(e),
            Found::Missing => (self.known(), false),
            Found::Damaged => {
                keep(&self.path);
                (self.known(), false)
            }
        };
        let all = together(&self.before(heard), &value(mine), &raw);
        let wrote = !there || all != raw;
        if wrote {
            write(&self.path, &all)?;
        }
        self.base = serde_json::to_vec(&normal(&all))?;
        let all = Config::from_value(&all);
        let news = (all != *mine).then_some(all);
        (self.told, self.sent) = if news.is_some() { (n, serde_json::to_vec(mine)?) } else { (0, Vec::new()) };
        Ok(Saved { wrote, news })
    }

    /// All settings after another window changed some, together with what was only changed here.
    /// `n` and `heard` mean the same as when saving.
    pub fn again(&mut self, mine: &Config, n: u64, heard: u64) -> Option<Config> {
        // A later save has read them as well.
        if n < self.last {
            return None;
        }
        let Found::Good(raw) = read(&self.path) else { return None };
        // Reading doesn't put this window's changes on disk. A save already on its way still needs them.
        let before = self.before(heard);
        let all = Config::from_value(&together(&before, &value(mine), &raw));
        self.base = serde_json::to_vec(&normal(&raw)).unwrap_or_default();
        let news = (all != *mine).then_some(all);
        (self.told, self.sent) = if news.is_some() { (n, serde_json::to_vec(&before).unwrap_or_default()) } else { (0, Vec::new()) };
        news
    }
}

/// Makes a second copy of good settings now and then, for the day the file is damaged.
pub fn back_up(path: &Path) {
    let Found::Good(v) = read(path) else { return };
    let when = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let old = when(&spare(path)).zip(when(path)).is_none_or(|(s, p)| p.duration_since(s).is_ok_and(|d| d > SPARE));
    if old && Config::decode(&v).1.is_empty() {
        // The copy keeps the date, so it says which day it is from.
        let _ = std::fs::copy(path, spare(path));
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::fs::OpenOptionsExt;

    use super::*;
    use crate::config::{Mode, Pin, View};

    /// A folder for one test, with this in its settings file.
    fn home(name: &str, text: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        if !text.is_empty() {
            std::fs::write(dir.join("settings.json"), text).unwrap();
        }
        dir.join("settings.json")
    }
    fn json(path: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }
    fn note(c: &mut Config, on: &str, text: &str) {
        c.notes.insert(on.into(), text.into());
    }
    fn end(path: &Path) {
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn keep_an_unfamiliar_account() {
        let file = home("unknown-account", r#"{"accounts":[{"id":"a","service":"gmail","label":"me"},{"id":"b","service":"newer","label":"work"}]}"#);
        let (mut s, mut c, _) = Store::open(file.clone());
        c.accounts[0].name = "Home".into();
        s.save(&c, 1, 0).unwrap();
        assert_eq!(json(&file)["accounts"][1]["label"], "work");
        end(&file);
    }

    #[test]
    fn one_account_in_two_windows() {
        let base = Config::from_value(&json!({"accounts":[{"id":"a","service":"googledrive","label":"me","client_id":"client","host":"","write":false}]}));
        let (mut a, mut b) = (base.clone(), base.clone());
        a.accounts[0].name = "Work".into();
        b.accounts[0].write = true;
        let c = rebase(&base, &a, &b);
        assert_eq!(c.accounts.len(), 1);
        assert!(c.accounts[0].write);
        assert_eq!(c.accounts[0].name, "Work");
    }
    #[test]
    fn changes_before_the_news_arrive() {
        let file = home("news", "");
        let ((mut a, mut ca, _), (mut b, mut cb, _)) = (Store::open(file.clone()), Store::open(file.clone()));
        cb.zoom = 1.5;
        cb.pins.push(Pin { name: "b".into(), path: "C:\\b".into() });
        b.save(&cb, 1, 0).unwrap();
        ca.show_hidden = true;
        let first = a.save(&ca, 1, 0).unwrap().news.unwrap();
        // The disk was slow, so this was changed before the window heard of it.
        let sent = ca.clone();
        ca.show_ext = !ca.show_ext;
        let second = a.save(&ca, 2, 0).unwrap().news.unwrap();
        let mut now = rebase(&sent, &ca, &first);
        now = rebase(&ca, &now, &second);
        assert!(a.save(&now, 3, 2).unwrap().news.is_none());
        let c = Store::open(file.clone()).1;
        assert_eq!((c.zoom, c.show_hidden, c.show_ext, c.pins.len()), (1.5, true, ca.show_ext, 1));
        assert!(c == now);
        end(&file);
    }
    #[test]
    fn independent_tag_names() {
        let file = home("tags", "");
        let ((mut a, mut ca, _), (mut b, mut cb, _)) = (Store::open(file.clone()), Store::open(file.clone()));
        ca.tag_names = vec!["Work".into(), String::new()];
        cb.tag_names = vec![String::new(), "Home".into()];
        a.save(&ca, 1, 0).unwrap();
        b.save(&cb, 1, 0).unwrap();
        assert_eq!(Store::open(file.clone()).1.tag_names, ["Work", "Home"]);
        end(&file);
    }
    #[test]
    fn settings_never_publish_a_failed_write() {
        let file = home("failed-write", "{}");
        // A leftover file that can be renamed but not written.
        let mut held = Vec::new();
        for i in 0..128 {
            let tmp = file.with_extension(format!("{}-{i}.tmp", std::process::id()));
            std::fs::write(&tmp, "unfinished").unwrap();
            held.push(std::fs::File::options().read(true).share_mode(5).open(tmp).unwrap());
        }
        let _ = write(&file, &json!({"zoom":1.5}));
        drop(held);
        let text = std::fs::read_to_string(&file).unwrap();
        assert_ne!(text, "unfinished");
        end(&file);
    }
    #[test]
    fn oversized_save_keeps_last_good_file() {
        let file = home("large", "{}");
        let (mut s, mut c, _) = Store::open(file.clone());
        note(&mut c, "big", &"a".repeat(MOST as usize));
        assert!(s.save(&c, 1, 0).is_err());
        assert_eq!(json(&file), json!({}));
        end(&file);
    }
    #[test]
    fn saves_and_loads() {
        let file = home("whole", "");
        let (mut s, mut c, problem) = Store::open(file.clone());
        assert_eq!((&c, problem), (&Config::default(), None));
        c.pins.push(Pin { path: "C:\\Temp".into(), name: String::new() });
        c.views.insert("c:\\temp".into(), View { mode: Mode::Grid, ..Default::default() });
        c.accent = "#ff0000".into();
        let done = s.save(&c, 1, 0).unwrap();
        assert!(done.wrote && done.news.is_none());
        assert!(!s.save(&c, 2, 0).unwrap().wrote, "nothing changed");
        assert_eq!(Store::open(file.clone()).1, c);
        // Nothing else is left behind.
        assert_eq!(std::fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
        end(&file);
    }

    #[test]
    fn windows_keep_what_others_changed() {
        let file = home("windows", r#"{"version": 1, "notes": {"old": "x", "gone": "y"}, "zoom": 1.25}"#);
        let ((mut a, mut ca, _), (mut b, mut cb, _)) = (Store::open(file.clone()), Store::open(file.clone()));
        note(&mut ca, "a", "from the first");
        ca.notes.remove("gone");
        note(&mut cb, "b", "from the second");
        cb.zoom = 1.5;
        cb.tabs = vec![vec!["C:\\".into()]];
        assert!(a.save(&ca, 1, 0).unwrap().news.is_none());
        cb = b.save(&cb, 1, 0).unwrap().news.expect("the first one changed something");
        assert_eq!(cb.notes.keys().collect::<Vec<_>>(), ["a", "b", "old"]);
        // The first one hears about it while something new isn't written yet.
        ca.accent = "#ff0000".into();
        ca = a.again(&ca, 2, 1).unwrap();
        assert_eq!((ca.notes.len(), ca.zoom, &*ca.accent, ca.tabs.len()), (3, 1.5, "#ff0000", 0));
        assert!(a.save(&ca, 3, 2).unwrap().news.is_none());
        let all = Store::open(file.clone()).1;
        assert_eq!((all.notes.len(), all.zoom, &*all.accent), (3, 1.5, "#ff0000"));
        end(&file);
    }

    #[test]
    fn lists_changed_in_two_places() {
        let shelf = |names: &[&str]| Config { shelf: names.iter().map(PathBuf::from).collect(), tag_names: names.iter().map(|s| s.to_string()).collect(), ..Default::default() };
        let new = rebase(&shelf(&["1", "2", "3"]), &shelf(&["3", "1", "4"]), &shelf(&["2", "3", "5"]));
        assert_eq!(new.shelf, ["3", "4", "5"].map(PathBuf::from));
        assert_eq!(new.tag_names, ["3", "1", "4"], "their places count");
        let new = rebase(&shelf(&["1", "2"]), &shelf(&["1", "2"]), &shelf(&["2"]));
        assert_eq!(new.shelf, [PathBuf::from("2")]);
    }

    #[test]
    fn what_cannot_be_read_stays_in_the_file() {
        let text = r#"{"version": 9, "later": {"a": [1]}, "zoom": "big", "notes": {"first": "keep", "second": 1}, "pins": [{"path": "C:\\", "shape": "round"}]}"#;
        let file = home("odd", text);
        let (mut s, mut c, problem) = Store::open(file.clone());
        assert!(problem.unwrap().contains("zoom, notes"));
        assert_eq!((c.notes.len(), c.zoom, c.pins.len()), (1, 1.0, 1), "the rest is in use");
        note(&mut c, "third", "new");
        c.show_hidden = true;
        assert!(s.save(&c, 1, 0).unwrap().news.is_none());
        let v = json(&file);
        assert_eq!((&v["version"], &v["later"], &v["zoom"], &v["show_hidden"]), (&json!(9), &json!({"a": [1]}), &json!("big"), &json!(true)));
        assert_eq!(v["notes"], json!({"first": "keep", "second": 1, "third": "new"}));
        assert_eq!(v["pins"][0]["shape"], "round");
        assert_eq!(std::fs::read(file.with_extension("damaged.json")).unwrap(), text.as_bytes(), "in case it has to be looked up");
        end(&file);
    }

    #[test]
    fn damaged_files_are_kept() {
        let file = home("damaged", "{} broken");
        let (_, c, problem) = Store::open(file.clone());
        assert!(problem.is_some() && c == Config::default());
        for text in ["{} broken", "[1]", "", "\0\0\0"] {
            std::fs::write(&file, text).unwrap();
            assert!(Store::open(file.clone()).2.is_some(), "{text:?}");
        }
        let kept = |ext: &str| std::fs::read(file.with_extension(ext)).ok();
        assert_eq!((kept("damaged.json"), kept("damaged-2.json"), kept("damaged-3.json")), (Some(b"{} broken".to_vec()), Some(b"[1]".to_vec()), None));
        // The next save makes a whole file again.
        let (mut s, mut c, _) = Store::open(file.clone());
        note(&mut c, "a", "b");
        s.save(&c, 1, 0).unwrap();
        assert_eq!(Store::open(file.clone()).1, c);
        std::fs::write(&file, "\u{feff}{\"zoom\": 1.5}").unwrap();
        let (_, c, problem) = Store::open(file.clone());
        assert_eq!((c.zoom, problem), (1.5, None), "Notepad may put a mark at the start");
        end(&file);
    }

    #[test]
    fn spare_copy_helps_out() {
        let file = home("spare", r#"{"notes": {"a": "b"}}"#);
        back_up(&file);
        std::fs::write(&file, "\0\0").unwrap();
        let (mut s, c, problem) = Store::open(file.clone());
        assert!(problem.unwrap().contains("These are your settings from"));
        assert_eq!(c.notes["a"], "b");
        // A damaged file never takes the place of the copy, and a new one only after a while.
        back_up(&file);
        s.save(&Config { zoom: 1.5, ..c }, 1, 0).unwrap();
        back_up(&file);
        assert_eq!(json(&spare(&file)), json!({"notes": {"a": "b"}}));
        let day = std::time::SystemTime::now() - Duration::from_secs(30 * 3600);
        std::fs::File::options().write(true).open(spare(&file)).unwrap().set_modified(day).unwrap();
        back_up(&file);
        assert_eq!(json(&spare(&file))["zoom"], 1.5);
        end(&file);
    }

    #[test]
    fn locked_file_loses_nothing() {
        let file = home("locked", r#"{"version": 1, "notes": {"a": "b"}, "zoom": 1.25}"#);
        let hold = std::fs::File::options().read(true).share_mode(0).open(&file).unwrap();
        let (mut s, mut c, problem) = Store::open(file.clone());
        assert!(problem.is_some() && c.notes.is_empty());
        note(&mut c, "c", "d");
        assert!(s.save(&c, 1, 0).is_err());
        drop(hold);
        let c = s.save(&c, 2, 0).unwrap().news.unwrap();
        assert_eq!((c.notes.len(), c.zoom), (2, 1.25), "what was there is back");
        end(&file);
    }

    #[test]
    fn save_while_reading_settings() {
        let file = home("while-reading", "{}");
        let (mut s, mut c, _) = Store::open(file.clone());
        note(&mut c, "a", "mine");
        write(&file, &json!({"zoom": 1.5})).unwrap();
        assert_eq!(s.again(&c, 1, 0).unwrap().zoom, 1.5);
        // The window closes before it hears back.
        s.save(&c, 2, 0).unwrap();
        let saved = Store::open(file.clone()).1;
        assert_eq!((saved.zoom, saved.notes), (1.5, c.notes));
        end(&file);
    }

    #[test]
    fn late_save_changes_nothing() {
        let file = home("late", "");
        let (mut s, c, _) = Store::open(file.clone());
        s.save(&Config { zoom: 1.5, ..c.clone() }, 2, 0).unwrap();
        assert!(!s.save(&c, 1, 0).unwrap().wrote);
        assert_eq!(Store::open(file.clone()).1.zoom, 1.5);
        end(&file);
    }

    #[test]
    fn older_files_are_brought_up_to_date_once() {
        let file = home("older", r#"{"home": ["pins", "drives"]}"#);
        let (mut s, c, _) = Store::open(file.clone());
        assert_eq!(c.home, ["pins", "todo", "drives"]);
        s.save(&c, 1, 0).unwrap();
        // Hidden on purpose.
        s.save(&Config { home: vec!["pins".into()], ..c }, 2, 0).unwrap();
        assert_eq!(Store::open(file.clone()).1.home, ["pins"]);
        end(&file);
    }

    #[test]
    fn copies_from_elsewhere() {
        let file = home("import", "{ not json");
        assert!(import(&file).unwrap_err().contains("damaged"));
        for (text, why) in [(r#"{"zoom": 1.5}"#, "settings of Sift"), (r#"{"theme_mode": "blue", "toolbar": []}"#, "settings of Sift"), (r#"{"version": 99, "theme_mode": "light", "toolbar": []}"#, "newer")] {
            std::fs::write(&file, text).unwrap();
            assert!(import(&file).unwrap_err().contains(why), "{text}");
        }
        write(&file, &Config { zoom: 1.5, ..Default::default() }).unwrap();
        assert_eq!(import(&file).unwrap().zoom, 1.5);
        end(&file);
        assert!(import(&file).unwrap_err().contains("any more"));
    }
}
