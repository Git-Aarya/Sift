//! Presses keys and clicks at random, to find what nobody thinks of trying. It only runs where it
//! can do no harm: as a program that Windows doesn't let write anywhere but in its own folder.
//! Even there, helpers only get requests about files in that folder.
//!
//! `SEED`, `RUNS` and `STEPS` say how much to do, and `FROM` names a folder with files to start with.

use std::collections::{BTreeMap, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use super::input::{Mods, Mouse};
use super::place::Place;
use super::stage::Stage;
use super::Act;
use crate::cmd::{Cmd, Key};
use crate::helper::Ask;
use crate::sys::data::Data;
use crate::sys::drag::Held;

/// The folder nothing gets out of, in small letters.
static WALL: OnceLock<String> = OnceLock::new();

/// Whether a helper may get this.
pub fn may(ask: &Ask) -> bool {
    let Some(wall) = WALL.get() else { return true };
    fn inside(v: &serde_json::Value, wall: &str) -> bool {
        match v {
            serde_json::Value::String(s) => !(s.contains(":\\") || s.contains(":/") || s.starts_with("\\\\")) || s.to_lowercase().starts_with(wall),
            serde_json::Value::Array(a) => a.iter().all(|v| inside(v, wall)),
            serde_json::Value::Object(o) => o.values().all(|v| inside(v, wall)),
            _ => true,
        }
    }
    match ask {
        Ask::Answer { .. } | Ask::Retry { .. } | Ask::Pause(_) | Ask::Stop => true,
        Ask::Eject(_) | Ask::Index { .. } | Ask::Nearby | Ask::SignIn(_) | Ask::MapDrive(_) | Ask::Unmap(_) | Ask::Wallpaper(_) | Ask::Windows(_) | Ask::Taskbar(_) => false,
        // Nothing that starts an office program.
        Ask::Convert { ext, .. } if !["csv", "json", "yaml", "html", "md", "txt", "png", "jpg", "zip", "tar"].contains(&ext.as_str()) => false,
        a => serde_json::to_value(a).is_ok_and(|v| inside(&v, wall)),
    }
}

struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
    fn pick<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())]
    }
    fn part(&mut self) -> f32 {
        self.below(10_001) as f32 / 10_000.0
    }
}

#[derive(Clone, Debug)]
enum Deed {
    Move(f32, f32),
    Click(Mouse, f32, f32, u8, Mods),
    /// From, to, and whether Escape is pressed on the way.
    Drag(Mouse, [f32; 4], Held, bool),
    Drop(f32, f32, usize, Held),
    Wheel(f32, f32, f32, Mods),
    Key(Key),
    Type(&'static str),
    Run(Cmd),
    Go(&'static str),
    Clip(u8),
    Disk(u8, usize),
    Size(i32, i32, f32),
    Pass(f64),
    Look,
}

const KEYS: &str = "Up Down Left Right Home End PageUp PageDown Enter Enter Escape Escape Tab Tab Shift+Tab Space Backspace Delete F2 F6 Ctrl+A Ctrl+C Ctrl+V Ctrl+X Ctrl+Z Ctrl+Y Shift+Down Shift+Up Shift+End Ctrl+Down Ctrl+Space Shift+F10 Alt+Up Alt+Left Alt+Right Alt+Enter Ctrl+Enter Shift+Enter Ctrl+Tab Ctrl+Backspace Ctrl+Left Ctrl+Shift+Right";
const WORDS: &[&str] = &[
    "a", "note", "1", "0", "-5", ".", "..", " ", "\\", "/", "*", "?", "ä夏😀", "e\u{301}", "\u{202e}x", "CON", "ext:txt", "size:>1kb", "date:week -a", "kind:image", "text:the", "in:docs a", "\"", "(", "[a-", "$1", "<n>", ">", "#", "2026-02-30",
    "99999999999999999999", "https://", "%TEMP%", "name that is very long and goes on and on and on until it does not fit into any box any more", "\t", "\u{0}", "\u{7f}", "x.y.z", "nul.txt",
];
const PLACES: &[&str] = &["app:home", "app:recent", "app:tag|0", "app:tag|7", "app:search||a", "app:search||", "app:settings|0", "app:settings|1", "app:settings|2", "app:settings|3", "app:settings|4", "app:settings|5", "app:settings|6", "app:settings|7", "app:settings|8", "app:settings|9"];

struct Round {
    s: Stage,
    dice: Dice,
    size: (i32, i32, f32),
    /// Steps since something outside of the folder was open.
    away: usize,
    made: usize,
}

impl Round {
    /// Somewhere in the window: mostly on something that reacts.
    fn spot(&mut self) -> (f32, f32) {
        let ui = &self.s.0.ui;
        if !ui.hits.is_empty() && !self.dice.one_in(6) {
            let r = ui.hits[self.dice.below(ui.hits.len())].r;
            let (a, b) = (self.dice.part(), self.dice.part());
            return (r.x + r.w * a, r.y + r.h * b);
        }
        let (w, h) = (self.size.0 as f32 / self.size.2, self.size.1 as f32 / self.size.2);
        (self.dice.part() * (w + 20.0) - 10.0, self.dice.part() * (h + 20.0) - 10.0)
    }
    fn mods(&mut self) -> Mods {
        let n = self.dice.below(20);
        Mods { ctrl: n == 0 || n == 1, shift: n == 0 || n == 2, alt: n == 3 }
    }
    fn held(&mut self) -> Held {
        let n = self.dice.below(12);
        Held { ctrl: n == 0, shift: n == 1, alt: n == 2, right: false, may: None }
    }
    fn think(&mut self) -> Deed {
        let (x, y) = self.spot();
        match self.dice.below(100) {
            0..=34 => {
                let b = self.dice.pick(&[Mouse::Left, Mouse::Left, Mouse::Left, Mouse::Left, Mouse::Left, Mouse::Left, Mouse::Right, Mouse::Right, Mouse::Middle, Mouse::Back, Mouse::Forward]);
                let times = self.dice.pick(&[1, 1, 1, 2, 2, 3]);
                Deed::Click(b, x, y, times, self.mods())
            }
            35..=38 => Deed::Move(x, y),
            39..=43 => {
                let to = self.spot();
                let b = self.dice.pick(&[Mouse::Left, Mouse::Left, Mouse::Left, Mouse::Right]);
                let held = self.held();
                Deed::Drag(b, [x, y, to.0, to.1], held, self.dice.one_in(8))
            }
            44 => {
                let n = self.dice.below(5);
                Deed::Drop(x, y, n, self.held())
            }
            45..=49 => {
                let n = self.dice.pick(&[-1.0, 1.0, 3.0, -3.0, 0.2, 60.0, -60.0]);
                Deed::Wheel(x, y, n, self.mods())
            }
            50..=69 => {
                let all: Vec<&str> = KEYS.split(' ').collect();
                let k = self.dice.pick(&all);
                Deed::Key(Key::parse(k).unwrap_or_else(|| panic!("{k}")))
            }
            70..=73 => {
                let keys: Vec<Key> = Cmd::ALL.iter().flat_map(|c| c.keys().split_whitespace().filter_map(Key::parse)).collect();
                Deed::Key(self.dice.pick(&keys))
            }
            74..=81 => Deed::Type(self.dice.pick(WORDS)),
            82..=88 => Deed::Run(self.dice.pick(Cmd::ALL)),
            89 => Deed::Go(self.dice.pick(PLACES)),
            90 => Deed::Clip(self.dice.below(6) as u8),
            91..=93 => {
                let n = self.dice.below(6) as u8;
                Deed::Disk(n, self.dice.below(1000))
            }
            94 => {
                let (w, h) = (120 + self.dice.below(2400) as i32, 60 + self.dice.below(1500) as i32);
                Deed::Size(w, h, self.dice.pick(&[1.0, 1.0, 1.25, 1.5, 2.0, 3.0]))
            }
            95..=97 => Deed::Pass(self.dice.pick(&[0.3, 1.0, 3.0, 20.0, 700.0])),
            _ => Deed::Look,
        }
    }
    fn draw(&mut self) {
        let (w, h, scale) = self.size;
        let app = &mut self.s.0;
        // What a window shows anyway, but which must not come up here.
        app.world.drives.retain(|d| d.root.to_string_lossy().to_uppercase().starts_with("C:"));
        app.world.linux.clear();
        app.world.phones.clear();
        app.world.synced.clear();
        let now = app.ui.now + 0.02;
        app.check_watches();
        app.frame(w, h, scale, now);
    }
    /// Lets what is finished in the background arrive.
    fn hear(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        let mut n = 0;
        while let Some(then) = self.s.0.work.wait(end.saturating_duration_since(Instant::now())) {
            then(&mut self.s.0);
            n += 1;
            if n > 200 && Instant::now() > end {
                break;
            }
        }
    }
    fn files(&self, n: usize) -> Vec<PathBuf> {
        let mut all: Vec<PathBuf> = std::fs::read_dir(&self.s.1).into_iter().flatten().flatten().map(|e| e.path()).collect();
        all.sort();
        all.into_iter().take(n).collect()
    }
    fn act(&mut self, d: &Deed) {
        match d {
            Deed::Move(x, y) => self.s.0.mouse_move(*x, *y),
            Deed::Click(b, x, y, times, m) => {
                self.s.0.mouse_move(*x, *y);
                for n in 1..=*times {
                    self.s.0.mouse_down(*b, *x, *y, n, *m);
                    self.draw();
                    self.s.0.mouse_up(*b, *x, *y, *m);
                    self.draw();
                }
            }
            Deed::Drag(b, [x, y, x2, y2], held, stop) => {
                self.s.0.mouse_move(*x, *y);
                self.s.0.mouse_down(*b, *x, *y, 1, Mods::default());
                self.draw();
                let mut files: Option<Vec<PathBuf>> = None;
                for i in 1..=5 {
                    let t = i as f32 / 5.0;
                    let (px, py) = (x + (x2 - x) * t, y + (y2 - y) * t);
                    match &files {
                        Some(f) => drop(self.s.0.drag_over(f, px, py, *held)),
                        None => self.s.0.mouse_move(px, py),
                    }
                    if let Some(i) = self.s.0.acts.iter().position(|a| matches!(a, Act::Drag(..))) {
                        if let Act::Drag(f, _) = self.s.0.acts.remove(i) {
                            files = Some(f);
                            self.s.0.giving = true;
                        }
                    }
                    self.draw();
                    if *stop && i == 3 {
                        if files.is_none() {
                            self.s.0.key(Key::parse("Escape").unwrap());
                        }
                        break;
                    }
                }
                match files {
                    Some(_) if *stop => {
                        self.s.0.drag_left();
                        self.s.0.giving = false;
                    }
                    Some(paths) => {
                        self.s.0.drag_dropped(Data::Files { paths, cut: false }, *x2, *y2, *held);
                        self.s.0.giving = false;
                    }
                    None => self.s.0.mouse_up(*b, *x2, *y2, Mods::default()),
                }
            }
            Deed::Drop(x, y, n, held) => {
                let data = match n {
                    0 => Data::Text("Some words\nfrom elsewhere".into()),
                    1 => Data::Loose(crate::sys::loose::Loose::memory(&[("mail.txt", b"hello"), ("..\\up.txt", b"no"), ("In\\two.txt", b"2")])),
                    2 => Data::Link { url: "https://example.com/a?b".into(), title: "A / page: \"1\"".into() },
                    n => Data::Files { paths: self.files(n - 2), cut: false },
                };
                if let Data::Files { paths, .. } = &data {
                    self.s.0.drag_over(paths, *x, *y, *held);
                    self.draw();
                }
                self.s.0.drag_dropped(data, *x, *y, *held);
            }
            Deed::Wheel(x, y, n, m) => self.s.0.wheel(*x, *y, *n, *m),
            Deed::Key(k) => drop(self.s.0.key(*k)),
            Deed::Type(t) => t.chars().for_each(|c| self.s.0.typed(c)),
            Deed::Run(c) => self.s.0.run(*c),
            Deed::Go(p) => {
                if let Some(p) = Place::parse(p) {
                    self.s.0.go(p);
                }
            }
            Deed::Clip(n) => {
                let d = match n {
                    0 => Data::Nothing,
                    1 => Data::Text("clip text\r\nmore".into()),
                    2 => Data::Files { paths: self.files(2), cut: false },
                    3 => Data::Files { paths: self.files(1), cut: true },
                    4 => Data::Picture(vec![1, 2, 3]),
                    _ => Data::Files { paths: vec!["C:\\this\\is\\not\\there.txt".into()], cut: true },
                };
                self.s.0.set_clip(d);
            }
            // Someone else changes the files.
            Deed::Disk(n, i) => {
                self.made += 1;
                let new = self.s.1.join(format!("made {}.txt", self.made));
                let all = self.files(1000);
                let one = all.get(i % all.len().max(1)).cloned();
                let _ = match (n, one) {
                    (0, _) => std::fs::write(new, "new"),
                    (1, _) => std::fs::create_dir(new.with_extension("d")),
                    (2, Some(p)) if p.is_file() => std::fs::remove_file(p),
                    (3, Some(p)) => std::fs::rename(&p, new.with_extension(p.extension().unwrap_or_default())),
                    (4, Some(p)) if p.is_file() => std::fs::write(p, format!("changed {i}")),
                    (_, Some(p)) if p.is_dir() && *i < 100 => std::fs::remove_dir_all(p),
                    _ => Ok(()),
                };
            }
            Deed::Size(w, h, s) => self.size = (*w, *h, *s),
            Deed::Pass(s) => self.s.0.ui.now += s,
            Deed::Look => self.hear(60),
        }
        self.draw();
        self.hear(2);
        self.draw();
        self.s.0.acts.clear();
    }
    /// Brings it back when it went too far away, or stays too long where there is little to do.
    fn fence(&mut self) {
        let (dir, app) = (self.s.1.clone(), &mut self.s.0);
        let wall = WALL.get().map_or("", String::as_str);
        let inside = |p: &Path| p.to_string_lossy().to_lowercase().starts_with(wall);
        let mut far = false;
        for p in app.tabs.iter().flat_map(|t| &t.panes) {
            match &p.place {
                Place::Folder(d) => far |= !d.to_string_lossy().to_uppercase().starts_with("C:"),
                Place::Space(d) | Place::Twins(d) => far |= !inside(d),
                Place::Search { within: Some(d), .. } => far |= !inside(d),
                Place::Bin | Place::Net(_) | Place::Cloud { .. } => far = true,
                _ => {}
            }
        }
        self.away = if app.here().place.folder().is_some_and(inside) { 0 } else { self.away + 1 };
        if far || self.away > 60 {
            self.away = 0;
            if far {
                app.tabs.clear();
            }
            app.add_tab(vec![Place::Folder(dir)], true);
        }
        if app.tabs.len() > 12 {
            app.tabs.truncate(6);
            app.tab = app.tab.min(5);
        }
        // Nobody can click on what is gone.
        self.draw();
    }
    /// What must be true at any time.
    fn check(&self) {
        let app = &self.s.0;
        assert!(app.tab < app.tabs.len(), "tab {} of {}", app.tab, app.tabs.len());
        for p in app.tabs.iter().flat_map(|t| &t.panes) {
            assert!(p.order.iter().all(|&i| (i as usize) < p.list.len()), "a row that isn't there in {:?}", p.place);
            assert!(p.cursor.is_none_or(|c| c < p.len().max(1)), "cursor {:?} of {} in {:?}", p.cursor, p.len(), p.place);
            assert_eq!((0..p.list.len()).filter(|&i| p.picked.get(i)).count(), p.picked.count, "count of what is selected in {:?}", p.place);
        }
    }
}

fn copy(from: &Path, to: &Path) {
    let _ = std::fs::create_dir_all(to);
    for e in std::fs::read_dir(from).into_iter().flatten().flatten() {
        let (p, q) = (e.path(), to.join(e.file_name()));
        if p.is_dir() {
            copy(&p, &q);
        } else {
            let _ = std::fs::copy(&p, &q);
        }
    }
}

fn round(seed: u64, steps: usize, seen: &mut BTreeMap<String, usize>) -> bool {
    let s = Stage::new(&format!("random-{seed}"), &["a.txt", "b.txt", "docs/one.txt", "docs/two.md", "docs/deep/er/x.json", "photo 1.jpg", "photo 2.jpg", "Report (1).docx", ".hidden", "no ending", "ä夏😀.txt"]);
    if let Some(from) = std::env::var_os("FROM") {
        copy(Path::new(&from), &s.1);
    }
    let mut r = Round { s, dice: Dice(seed), size: (1100, 760, 1.0), away: 0, made: 0 };
    let mut last: VecDeque<String> = VecDeque::new();
    let trace = std::env::var_os("TRACE").is_some_and(|v| !v.is_empty());
    for n in 0..steps {
        let deed = r.think();
        if last.len() > 25 {
            last.pop_front();
        }
        last.push_back(format!("{n}: {deed:?}"));
        if trace {
            println!("{n}: {deed:?} in {}", r.s.0.here().place.key());
        }
        let t = Instant::now();
        let went = catch_unwind(AssertUnwindSafe(|| {
            r.act(&deed);
            r.check();
        }));
        let took = t.elapsed().as_millis();
        let app = &r.s.0;
        if let Some(d) = app.dialogs.last() {
            *seen.entry(format!("box {}", d.title)).or_default() += 1;
        }
        if took > 250 && !matches!(deed, Deed::Look | Deed::Disk(..)) {
            println!("slow: {took} ms for {deed:?} in {} (seed {seed}, step {n})", app.tabs.get(app.tab).and_then(|t| t.panes.first()).map_or(String::new(), |p| p.place.key()));
        }
        if went.is_err() {
            println!("=== seed {seed}, step {n}, {} open", app.dialogs.last().map_or("nothing".to_string(), |d| format!("\u{201c}{}\u{201d}", d.title)));
            last.iter().for_each(|l| println!("    {l}"));
            return false;
        }
        r.fence();
    }
    true
}

#[test]
#[ignore]
fn random_input() {
    let outside = PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(".random-input-test");
    if std::fs::write(&outside, b"").is_ok() {
        let _ = std::fs::remove_file(&outside);
        panic!("this may only run as a program with low integrity");
    }
    let number = |k: &str, or: u64| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(or);
    WALL.set(std::env::temp_dir().to_string_lossy().to_lowercase()).unwrap();
    let (first, runs, steps) = (number("SEED", 1), number("RUNS", 4), number("STEPS", 1500) as usize);
    let mut seen = BTreeMap::new();
    let bad: Vec<u64> = (first..first + runs).filter(|&seed| !round(seed, steps, &mut seen)).collect();
    if std::env::var_os("SEEN").is_some_and(|v| !v.is_empty()) {
        seen.iter().for_each(|(k, n)| println!("{n:6} {k}"));
    }
    println!("{runs} runs of {steps} steps, {} went wrong: {bad:?}", bad.len());
    assert!(bad.is_empty());
}
