//! Runs the app without a window and saves pictures of it. This is how the interface is tested:
//! a script presses keys and moves the mouse, and nothing on the real desktop is touched.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use gfx::Screen;

use crate::app::input::{Mods, Mouse};
use crate::app::place::Place;
use crate::app::{Act, App};
use crate::cmd::{Cmd, Key};
use crate::config::Config;
use crate::sys::data::Data;
use crate::sys::drag::Held;
use crate::sys::png;

struct Stage {
    app: App,
    size: (i32, i32),
    scale: f32,
    /// Runs ahead of real time, so animations finish at once.
    now: f64,
}

impl Stage {
    fn frame(&mut self) {
        self.now += 1.0 / 60.0;
        self.app.frame(self.size.0, self.size.1, self.scale, self.now);
    }
    fn settle(&mut self) {
        for _ in 0..240 {
            self.frame();
            if !self.app.ui.moving {
                break;
            }
        }
    }
    /// Lets background work arrive for a while of real time.
    fn wait(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            if let Some(f) = self.app.work.wait(Duration::from_millis(5)) {
                f(&mut self.app);
            }
            self.app.check_watches();
            self.frame();
        }
        self.settle();
    }
    fn save(&mut self, path: &str) {
        self.settle();
        let b = Screen::snapshot(&mut self.app.ui.c);
        let r = png::encode(b.w, b.h, &b.px).and_then(|d| std::fs::write(path, d));
        println!("{path}: {}x{} {}", b.w, b.h, r.map(|_| "saved".to_string()).unwrap_or_else(|e| e.to_string()));
    }
    fn step(&mut self, s: &str) {
        let (word, rest) = s.trim().split_once(' ').unwrap_or((s.trim(), ""));
        let rest = rest.trim();
        let points: Vec<(f32, f32)> = rest.split_whitespace().filter_map(|p| p.split_once(',')).filter_map(|(x, y)| Some((x.parse().ok()?, y.parse().ok()?))).collect();
        let at = points.first().copied().unwrap_or_default();
        let m = Mods { ctrl: word.contains("ctrl-"), shift: word.contains("shift-"), alt: false };
        let app = &mut self.app;
        match word.rsplit('-').next().unwrap_or(word) {
            "key" => {
                for k in rest.split_whitespace() {
                    match Key::parse(k) {
                        Some(k) => {
                            self.app.key(k);
                        }
                        None => println!("unknown key {k}"),
                    }
                    self.settle();
                }
            }
            "type" => rest.chars().for_each(|c| self.app.typed(c)),
            "cmd" => match Cmd::ALL.iter().find(|c| c.id() == rest) {
                Some(&c) => app.run(c),
                None => println!("unknown command {rest}"),
            },
            "move" => app.mouse_move(at.0, at.1),
            "click" | "right" | "middle" | "double" => {
                let b = match word.rsplit('-').next() {
                    Some("right") => Mouse::Right,
                    Some("middle") => Mouse::Middle,
                    _ => Mouse::Left,
                };
                app.mouse_move(at.0, at.1);
                for n in 1..=if word.ends_with("double") { 2 } else { 1 } {
                    self.app.mouse_down(b, at.0, at.1, n, m);
                    self.frame();
                    self.app.mouse_up(b, at.0, at.1, m);
                    self.frame();
                }
            }
            // Keys count once things are on their way, as people press them. "hold-" doesn't let go.
            "drag" => {
                let right = word.contains("right-");
                let b = if right { Mouse::Right } else { Mouse::Left };
                let held = Held { ctrl: m.ctrl, shift: m.shift, alt: word.contains("alt-"), right, may: None };
                app.mouse_move(at.0, at.1);
                self.app.mouse_down(b, at.0, at.1, 1, Mods::default());
                self.frame();
                // Where a window would now hand over to Windows, this carries on by itself.
                let mut files: Option<Vec<PathBuf>> = None;
                for w in points.windows(2) {
                    for i in 1..=8 {
                        let t = i as f32 / 8.0;
                        let (x, y) = (w[0].0 + (w[1].0 - w[0].0) * t, w[0].1 + (w[1].1 - w[0].1) * t);
                        if let Some(f) = &files {
                            self.app.drag_over(f, x, y, held);
                        } else {
                            self.app.mouse_move(x, y);
                        }
                        if let Some(i) = self.app.acts.iter().position(|a| matches!(a, Act::Drag(..))) {
                            if let Act::Drag(f, _) = self.app.acts.remove(i) {
                                files = Some(f);
                                self.app.giving = true;
                            }
                        }
                        self.frame();
                    }
                }
                if !word.contains("hold-") {
                    let (x, y) = *points.last().unwrap_or(&at);
                    match files {
                        Some(paths) => {
                            self.app.drag_dropped(Data::Files { paths, cut: false }, x, y, held);
                            self.app.giving = false;
                        }
                        None => self.app.mouse_up(b, x, y, Mods::default()),
                    }
                }
            }
            // Files from another program: "drop 400,300 C:\\a.txt|C:\\b.txt", and "over-drop" to stay.
            "drop" => {
                let held = Held { ctrl: m.ctrl, shift: m.shift, alt: word.contains("alt-"), right: false, may: None };
                let paths: Vec<PathBuf> = rest.split_once(' ').map(|(_, p)| p.split('|').map(PathBuf::from).collect()).unwrap_or_default();
                app.drag_over(&paths, at.0, at.1, held);
                self.frame();
                if !word.contains("over-") {
                    self.app.drag_dropped(Data::Files { paths, cut: false }, at.0, at.1, held);
                }
            }
            // Puts something on the clipboard of this run, which is not the real one. A PNG file
            // stands for the picture in it.
            "clip" => {
                let picture = rest.ends_with(".png").then(|| std::fs::read(rest).ok()).flatten();
                app.set_clip(picture.map_or_else(|| Data::Text(rest.replace("\\n", "\n")), Data::Picture));
            }
            "wheel" => {
                let n = rest.split_whitespace().nth(1).and_then(|n| n.parse().ok()).unwrap_or(1.0);
                app.wheel(at.0, at.1, n, m);
            }
            "go" => {
                if let Some(p) = Place::typed(rest, None) {
                    app.go(p);
                }
            }
            "wait" => self.wait(rest.parse().unwrap_or(100)),
            "size" => {
                if let Some((w, h)) = rest.split_once('x') {
                    self.size = (w.parse().unwrap_or(800), h.parse().unwrap_or(600));
                }
            }
            "shot" => self.save(rest),
            // Prints what a test wants to check.
            "say" => {
                let p = app.here();
                println!("{} | {} rows, {} picked | tabs {} | focus {:?} | acts {:?}", p.place.to_text(), p.len(), p.picked.count, app.tabs.len(), app.focus, app.acts);
                let toasts: Vec<&str> = app.toasts.iter().map(|t| t.text()).collect();
                println!("  undo {:?} | jobs {} | dialog {:?} | said {toasts:?} | asked {:?}", app.undo_label(), app.jobs.len(), app.dialogs.last().map(|d| &d.title), app.asked);
            }
            "names" => {
                let p = app.here();
                println!("{}", (0..p.len().min(40)).map(|i| p.list.name(p.row(i)).into_owned()).collect::<Vec<_>>().join(", "));
            }
            "" => {}
            w => println!("unknown step {w}"),
        }
        self.settle();
    }
}

/// `--shot [--size 1280x800] [--scale 1.25] [--open place]... [--set key=json]... "step; step"`
pub fn run(args: &[String]) {
    let (mut size, mut scale, mut open, mut set, mut script) = ((1280, 800), 1.0, Vec::new(), Vec::new(), Vec::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut next = || it.next().cloned().unwrap_or_default();
        match a.as_str() {
            "--size" => size = next().split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).unwrap_or(size),
            "--scale" => scale = next().parse().unwrap_or(1.0),
            "--open" => open.push(next()),
            "--set" => set.push(next()),
            s => script.push(s.to_string()),
        }
    }
    // Never touches real settings: without a folder of its own it starts from defaults.
    let home = std::env::var_os("SIFT_HOME").map(PathBuf::from);
    let mut json = home.as_ref().and_then(|h| std::fs::read(h.join("settings.json")).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| serde_json::json!({}));
    for s in set {
        if let Some((k, v)) = s.split_once('=') {
            json[k] = serde_json::from_str(v).unwrap_or_else(|_| v.into());
        }
    }
    let app = App::new(Config::from_value(&json), || {}, true);
    let mut st = Stage { app, size, scale, now: 1.0 };
    if open.is_empty() {
        open.push("app:home".into());
    }
    for o in &open {
        if let Some(p) = Place::typed(o, None) {
            st.app.add_tab(vec![p], true);
        }
    }
    st.wait(120);
    for s in script.iter().flat_map(|s| s.split(';')) {
        st.step(s);
    }
}
