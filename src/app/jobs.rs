//! Work that takes a while: how far along it is, what it has to ask on the way, and the notices
//! that say how it went.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use connect::Cancel;
use fileops::{Answer, Clash, Progress, Retry};
use gfx::{hash_of, Align, Color, Rect};

use super::dialog::Dialog;
use super::menu::Do;
use super::App;
use crate::helper::{Ask, Classic, Failure, Outcome, Role, Tell, Why};
use crate::sys::{drives, fmt};
use crate::ui::{glyph, Wid};

pub struct Job {
    pub id: u32,
    pub title: String,
    pub glyph: char,
    /// The file it is working on.
    pub now: String,
    pub p: Progress,
    pub paused: bool,
    /// Nobody asked for it, so it doesn't ask anything either.
    pub quiet: bool,
    since: f64,
    /// How much gets done in a second, evened out: bytes, and the work of [`work`].
    speed: f64,
    rate: f64,
    /// When that was last measured, and how much was done by then.
    seen: (f64, u64, u64),
    /// Where the files go, until it is known whether there is enough room for them.
    to: Option<PathBuf>,
    /// How much room is missing there.
    short: Option<u64>,
    /// Something didn't work, and it is tried again when the job goes on.
    held: bool,
    ctl: Ctl,
    /// The same thing as a request to Windows, for when it needs an administrator.
    classic: Option<(Classic, Vec<(PathBuf, PathBuf)>)>,
}

enum Ctl {
    /// Runs in a helper, under this number.
    Helper(u32),
    /// Runs on a thread of this process, as downloads do.
    Own(Cancel),
}

pub struct Toast {
    pub id: u32,
    text: String,
    glyph: char,
    tint: Option<Color>,
    action: Option<(String, Do)>,
    until: f64,
}

/// Quick jobs come and go without a card.
const SHOW_AFTER: f64 = 0.45;

impl Toast {
    pub fn text(&self) -> &str {
        &self.text
    }
    /// Offers to undo something, which makes no sense any more once that has happened.
    pub fn is_undo(&self) -> bool {
        self.action.as_ref().is_some_and(|a| a.0 == "Undo")
    }
}

/// Some jobs only know what part of each file they are done with. They count it as so many bytes.
fn in_parts(p: &Progress) -> bool {
    p.total_bytes == p.total_files * 1000
}
/// How much is done, and how much there is to do. A small file takes about as long as this many
/// bytes of a large one, so with many small ones the number of files says more than their size.
fn work(p: &Progress) -> (u64, u64) {
    const PER_FILE: u64 = 200_000;
    let per = if p.total_files > 0 && !in_parts(p) { PER_FILE } else { 0 };
    (p.bytes + p.files * per, p.total_bytes + p.total_files * per)
}

impl Job {
    /// 0 to 1, or negative when there is no telling.
    pub fn part(&self) -> f32 {
        let p = &self.p;
        let (done, all) = work(p);
        if p.counting || all == 0 || p.total_files <= 1 && p.total_bytes == 0 {
            -1.0
        } else {
            (done as f64 / all as f64).min(1.0) as f32
        }
    }

    fn update(&mut self, p: Progress, now: String, at: f64) {
        let (t, bytes, done) = self.seen;
        if at - t > 0.4 {
            let (now, first) = (work(&p).0, self.rate == 0.0);
            let even = |old: f64, n: u64| if first { n as f64 / (at - t) } else { old * 0.85 + n as f64 / (at - t) * 0.15 };
            self.speed = even(self.speed, p.bytes.saturating_sub(bytes));
            self.rate = even(self.rate, now.saturating_sub(done));
            self.seen = (at, p.bytes, now);
        }
        self.p = p;
        if !now.is_empty() {
            self.now = now;
        }
    }

    /// "1.2 of 4 GB  ·  210 MB/s  ·  12 s left"
    fn about(&self) -> String {
        if self.paused {
            return "Paused".into();
        }
        let p = &self.p;
        if p.counting {
            return if p.files > 0 { format!("{} so far", fmt::plural(p.files, "file", "files")) } else { "Counting".into() };
        }
        let mut parts = Vec::new();
        let sizes = p.total_bytes > 1 << 20 && !in_parts(p);
        // How large they are doesn't matter much when they are all small.
        if p.total_files > 1 && !(sizes && p.total_bytes / p.total_files > 100_000) {
            parts.push(format!("{} of {}", fmt::count(p.files), fmt::plural(p.total_files, "file", "files")));
        } else if sizes {
            let (some, all) = (fmt::size(p.bytes), fmt::size(p.total_bytes));
            parts.push(match (some.split_once(' '), all.split_once(' ')) {
                (Some((n, unit)), Some((_, u))) if unit == u => format!("{n} of {all}"),
                _ => format!("{some} of {all}"),
            });
            if self.speed > 1024.0 {
                parts.push(format!("{}/s", fmt::size(self.speed as u64)));
            }
        }
        let (done, all) = work(p);
        if self.rate > 0.0 && self.seen.0 - self.since > 1.5 {
            let left = (all.saturating_sub(done) as f64 / self.rate).ceil() as u64;
            // Nobody needs to see every second of a minute go by.
            let left = if left > 20 { left.div_ceil(5) * 5 } else { left };
            if left > 0 && left < 360_000 {
                parts.push(format!("{} left", fmt::duration(left)));
            }
        }
        parts.join("  \u{b7}  ")
    }
}

impl App {
    /// Starts something in the work helper and shows how it is getting on. `done` always runs.
    pub fn start(&mut self, title: impl Into<String>, ch: char, ask: Ask, done: impl FnOnce(&mut App, Outcome) + 'static) -> u32 {
        let id = self.id();
        let mut done = Some(done);
        let to = match &ask {
            Ask::Copy { to, .. } | Ask::Move { to, .. } => Some(to.clone()),
            _ => None,
        };
        let helper = self.ask(Role::Work, ask, move |app, tell, _| {
            match tell {
                Tell::Progress { p, now } => {
                    let at = app.ui.now;
                    if let Some(j) = app.job(id) {
                        j.update(p, now, at);
                        if !p.counting && p.total_bytes > p.bytes {
                            if let Some(to) = j.to.take() {
                                app.look_for_room(id, to);
                            }
                        }
                    }
                }
                Tell::Clash(c) => app.ask_clash(id, c),
                Tell::Trouble { path, text, why } => app.ask_trouble(id, path, text, why),
                Tell::Done(o) => {
                    app.finish_job(id, !o.failed.is_empty());
                    if let Some(f) = done.take() {
                        f(app, o);
                    }
                    return false;
                }
                Tell::Gone => {
                    app.finish_job(id, true);
                    let failed = vec![Failure { path: PathBuf::new(), text: "The part of Sift that does this stopped unexpectedly.".into(), denied: false }];
                    if let Some(f) = done.take() {
                        f(app, Outcome { failed, ..Default::default() });
                    }
                    return false;
                }
                _ => {}
            }
            true
        });
        self.push_job(id, title.into(), ch, Ctl::Helper(helper));
        if let Some(j) = self.job(id) {
            j.to = to;
        }
        id
    }

    /// Now that it is known how much there is to copy: says at once when that is too much, not only
    /// when the drive is full. Some files need less room than their size, so it goes on anyway.
    fn look_for_room(&mut self, id: u32, to: PathBuf) {
        self.work.run(move || drives::space(&to), move |app, space| {
            if let (Some((_, free)), Some(j)) = (space, app.job(id)) {
                j.short = j.p.total_bytes.saturating_sub(j.p.bytes).checked_sub(free).filter(|n| *n > 0);
            }
        });
    }

    fn push_job(&mut self, id: u32, title: String, ch: char, ctl: Ctl) {
        let now = self.ui.now;
        self.jobs.push(Job { id, title, glyph: ch, now: String::new(), p: Progress::default(), paused: false, quiet: false, since: now, speed: 0.0, rate: 0.0, seen: (now, 0, 0), to: None, short: None, held: false, ctl, classic: None });
        self.ui.wake_in(SHOW_AFTER + 0.02);
    }

    /// A job that runs in this process, such as a download. The caller reports its progress with
    /// [`App::job_progress`] and ends it with [`App::end_job`].
    pub fn own_job(&mut self, title: impl Into<String>, ch: char, cancel: Cancel) -> u32 {
        let id = self.id();
        self.push_job(id, title.into(), ch, Ctl::Own(cancel));
        id
    }
    pub fn job_progress(&mut self, id: u32, p: Progress, now: String) {
        let at = self.ui.now;
        if let Some(j) = self.job(id) {
            j.update(p, now, at);
        }
    }
    pub fn end_job(&mut self, id: u32) {
        self.finish_job(id, false);
    }

    fn finish_job(&mut self, id: u32, failed: bool) {
        if let Some(s) = &mut self.ui.speech {
            if let Some(job) = self.jobs.iter().find(|j| j.id == id) {
                s.say.push(format!("{} {}", job.title, if failed { "failed" } else { "finished" }));
            }
        }
        self.jobs.retain(|j| j.id != id);
    }

    pub fn job(&mut self, id: u32) -> Option<&mut Job> {
        self.jobs.iter_mut().find(|j| j.id == id)
    }

    /// What Windows should be asked to do when this job isn't allowed to.
    pub fn job_classic(&mut self, id: u32, op: Classic, pairs: Vec<(PathBuf, PathBuf)>) {
        if let Some(j) = self.job(id) {
            j.classic = Some((op, pairs));
        }
    }

    pub fn stop_job(&mut self, id: u32) {
        // That goes for what was to be undone next as well.
        self.steps.clear();
        let Some(j) = self.job(id) else { return };
        match &j.ctl {
            Ctl::Helper(h) => {
                let h = *h;
                self.tell_helper(Role::Work, h, &Ask::Stop);
            }
            Ctl::Own(c) => c.cancel(),
        }
    }
    pub fn pause_job(&mut self, id: u32) {
        let now = self.ui.now;
        let Some(j) = self.job(id) else { return };
        if let Ctl::Helper(h) = j.ctl {
            j.paused = !j.paused;
            j.seen = (now, j.p.bytes, work(&j.p).0);
            j.rate = 0.0;
            let on = j.paused;
            let again = !on && std::mem::take(&mut j.held);
            self.tell_helper(Role::Work, h, &Ask::Pause(on));
            if again {
                self.tell_helper(Role::Work, h, &Ask::Retry { retry: Retry::Again, all: false });
            }
        }
    }
    fn tell_job(&mut self, id: u32, ask: Ask) {
        if let Some(Ctl::Helper(h)) = self.job(id).map(|j| &j.ctl) {
            let h = *h;
            self.tell_helper(Role::Work, h, &ask);
        }
    }

    // Questions

    /// Two files want the same name.
    fn ask_clash(&mut self, id: u32, c: Clash) {
        if self.job(id).is_some_and(|j| j.quiet) {
            return self.tell_job(id, Ask::Answer { answer: Answer::KeepBoth, all: true });
        }
        let all = Rc::new(Cell::new(false));
        let name = c.dest.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let place = c.dest.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| c.dest.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default());
        let many = self.job(id).is_some_and(|j| j.p.counting || j.p.total_files != 1);
        let date = |t: u64| fmt::friendly_date(t as i64, fmt::today());
        let mut word = Vec::new();
        if c.source_modified != c.dest_modified {
            word.push(if c.source_modified > c.dest_modified { "newer" } else { "older" });
        }
        if c.source_size != c.dest_size {
            word.push(if c.source_size > c.dest_size { "larger" } else { "smaller" });
        }
        let same = word.is_empty();
        let new = format!("{}, {}{}", fmt::size(c.source_size), date(c.source_modified), if same { ". Same size and date.".to_string() } else { format!(". It is {}.", word.join(" and ")) });
        let old = format!("{}, {}", fmt::size(c.dest_size), date(c.dest_modified));
        let kept = fileops::free_name(&c.dest).file_name().unwrap_or_default().to_string_lossy().into_owned();
        // A file can't take the place of a folder, nor the other way round.
        let folder = c.source_dir || c.dest_dir;
        let (has, that) = match (c.source_dir, c.dest_dir) {
            (false, false) => ("a file with this name", ""),
            (true, false) => ("a file with this name, and this is a folder", "The new folder"),
            (false, true) => ("a folder with this name, and this is a file", "The new file"),
            (true, true) => ("a folder with this name, and one of the two only leads to another folder", "The new one"),
        };
        let left = if c.dest_dir { "Leave the folder that is there".to_string() } else { format!("Leave the {} that is there: {old}", if folder { "file" } else { "one" }) };
        let tick = all.clone();
        let body = move |app: &mut App| {
            app.f_note(&format!("\u{201c}{place}\u{201d} already has {has}. What should happen?"));
            app.f_gap(14.0);
            let answer = |a: Answer| {
                let all = tick.clone();
                move |app: &mut App| {
                    app.close_dialog();
                    app.tell_job(id, Ask::Answer { answer: a, all: all.get() });
                }
            };
            if !folder {
                app.f_option(glyph::SWAP, "Replace it", &format!("Use the new one: {new}"), false, answer(Answer::Replace));
            }
            app.f_option(glyph::COPY, "Keep both", &format!("{} becomes \u{201c}{kept}\u{201d}", if folder { that } else { "The new one" }), false, answer(Answer::KeepBoth));
            app.f_option(glyph::FORWARD, "Skip it", &left, false, answer(Answer::Skip));
            if many {
                app.f_gap(2.0);
                let t = tick.clone();
                app.f_check("Do the same for everything else in this job", tick.get(), move |_| t.set(!t.get()));
            }
        };
        // Keeping both is what loses nothing, so that is where the keyboard starts.
        let mut d = Dialog::new(name, glyph::WARNING, body).wide(480.0).start(u16::from(!folder)).cancel_says("Stop").dismissed(move |app| app.tell_job(id, Ask::Answer { answer: Answer::Stop, all: true }));
        d.light = false;
        self.queue_dialog(d);
    }

    /// Something went wrong with one file.
    fn ask_trouble(&mut self, id: u32, path: PathBuf, text: String, why: Why) {
        if self.job(id).is_some_and(|j| j.quiet) {
            return self.tell_job(id, Ask::Retry { retry: Retry::Skip, all: true });
        }
        let all = Rc::new(Cell::new(false));
        let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
        let many = self.job(id).is_some_and(|j| j.p.counting || j.p.total_files != 1);
        // Windows can only take over a job that hasn't done anything yet.
        let classic = self.job(id).filter(|j| why == Why::Denied && j.p.files == 0).and_then(|j| j.classic.clone());
        let tick = all.clone();
        let where_ = path.to_string_lossy().into_owned();
        let body = move |app: &mut App| {
            app.f_note(&text);
            let c = app.ui.t.text3;
            let r = app.form.take(24.0);
            app.ui.small(&where_, r, c);
            app.f_gap(10.0);
            let say = |retry: Retry| {
                let all = tick.clone();
                move |app: &mut App| {
                    app.close_dialog();
                    app.tell_job(id, Ask::Retry { retry, all: all.get() });
                }
            };
            let once = match why {
                Why::Denied => "Once you have changed who may use it",
                Why::InUse => "Once whatever is using it is closed",
                Why::Full => "Once there is more room",
                Why::Other => "In case it works now",
            };
            app.f_option(glyph::REFRESH, "Try again", once, false, say(Retry::Again));
            if why == Why::Full {
                app.f_option(glyph::PAUSE, "Pause it and make some room", "The rest follows when you let it go on", false, move |app| {
                    app.close_dialog();
                    if app.job(id).is_some_and(|j| !j.paused) {
                        app.pause_job(id);
                    }
                    if let Some(j) = app.job(id) {
                        j.held = true;
                    }
                });
            }
            if let Some((op, pairs)) = classic.clone() {
                app.f_option(glyph::SHIELD, "Continue as administrator", "Windows will ask for permission", false, move |app| {
                    app.close_dialog();
                    app.tell_job(id, Ask::Retry { retry: Retry::Stop, all: true });
                    app.classic(op, pairs.clone());
                });
            }
            let p = path.clone();
            if why == Why::InUse {
                app.f_option(glyph::LOCK, "See what is using it", "And close it from here", false, move |app| app.who_uses(vec![p.clone()]));
            }
            app.f_option(glyph::FORWARD, "Skip this one", "And go on with the rest", false, say(Retry::Skip));
            if many {
                app.f_gap(2.0);
                let t = tick.clone();
                app.f_check("Skip everything else that doesn\u{2019}t work", tick.get(), move |_| t.set(!t.get()));
            }
        };
        let mut d = Dialog::new(name, glyph::WARNING, body).wide(480.0).start(0).cancel_says("Stop").dismissed(move |app| app.tell_job(id, Ask::Retry { retry: Retry::Stop, all: true }));
        d.light = false;
        self.queue_dialog(d);
    }

    /// Hands something to Windows, which can ask for administrator rights.
    pub fn classic(&mut self, op: Classic, pairs: Vec<(PathBuf, PathBuf)>) {
        self.shell(Ask::Classic { op, pairs }, |app, o| {
            if !o.stopped {
                app.say_failures("That didn\u{2019}t work", &o);
            }
            app.reload_all();
        });
    }

    /// Asks the shell helper for something that ends with a single answer.
    pub fn shell(&mut self, ask: Ask, done: impl FnOnce(&mut App, Outcome) + 'static) {
        // Without a window, nothing may appear on the desktop. Tests look at what was asked for.
        if self.headless && !matches!(ask, Ask::Link { .. }) {
            self.asked.push(format!("{ask:?}"));
            return done(self, Outcome::default());
        }
        let mut done = Some(done);
        self.ask(Role::Shell, ask, move |app, tell, _| {
            // Something that other programs added to Windows can take the helper down.
            let o = match tell {
                Tell::Done(o) => o,
                Tell::Gone => Outcome::unanswered(),
                _ => return false,
            };
            if let Some(f) = done.take() {
                f(app, o);
            }
            false
        });
        // Whatever opens should come to the front.
        if let Some(pid) = self.helper_pid(Role::Shell).filter(|_| !self.headless) {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(pid);
            }
        }
    }

    /// Says what didn't work. One problem fits a notice, more get a list.
    pub fn say_failures(&mut self, title: &str, o: &Outcome) {
        match &o.failed[..] {
            [] => {}
            [f] => {
                let name = f.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.toast_as(glyph::WARNING, if name.is_empty() { f.text.clone() } else { format!("{name}: {}", f.text) }, Some(self.ui.t.warn), None);
            }
            all => {
                let mut text = String::new();
                for f in all.iter().take(12) {
                    text += &format!("{}\n{}\n\n", f.path.to_string_lossy(), f.text);
                }
                if all.len() > 12 {
                    text += &format!("And {} more.", all.len() - 12);
                }
                self.tell(title, text.trim_end());
            }
        }
    }

    // Notices

    pub fn toast(&mut self, ch: char, text: impl Into<String>) {
        self.toast_as(ch, text.into(), None, None);
    }
    pub fn toast_with(&mut self, ch: char, text: impl Into<String>, label: &str, run: impl Fn(&mut App) + 'static) {
        self.toast_as(ch, text.into(), None, Some((label.into(), Rc::new(run))));
    }
    pub fn sticky_warning(&mut self, text: String, label: &str, run: impl Fn(&mut App) + 'static) {
        self.toast_as(glyph::WARNING, text, Some(self.ui.t.warn), Some((label.into(), Rc::new(run))));
        if let Some(t) = self.toasts.last_mut() {
            t.until = f64::INFINITY;
        }
    }
    pub fn warn(&mut self, text: impl Into<String>) {
        let c = self.ui.t.warn;
        self.toast_as(glyph::WARNING, text.into(), Some(c), None);
    }
    fn toast_as(&mut self, ch: char, text: String, tint: Option<Color>, action: Option<(String, Do)>) {
        // Saying the same thing twice helps nobody.
        self.toasts.retain(|t| t.text != text);
        if let Some(s) = &mut self.ui.speech { s.say.push(text.clone()); }
        let id = self.id();
        let secs = 3.6 + text.chars().count() as f64 * 0.03 + if action.is_some() { 2.5 } else { 0.0 };
        self.toasts.push(Toast { id, text, glyph: ch, tint, action, until: self.ui.now + secs });
        if self.toasts.len() > 3 {
            self.toasts.remove(0);
        }
    }
    pub fn close_toast(&mut self, id: u32) {
        self.toasts.retain(|t| t.id != id);
    }
    pub fn toast_action(&mut self, id: u32) {
        let run = self.toasts.iter().find(|t| t.id == id).and_then(|t| t.action.as_ref()).map(|a| a.1.clone());
        self.close_toast(id);
        if let Some(f) = run {
            f(self);
        }
    }

    /// Jobs and notices, stacked up from the bottom right corner.
    pub fn draw_cards(&mut self) {
        let (sw, sh) = self.ui.c.size();
        let now = self.ui.now;
        let w = 344.0f32.min(sw - 24.0);
        let x = sw - w - 18.0;
        let mut y = sh - if self.cfg.status { 40.0 } else { 18.0 };
        // Nothing gets in the way of the buttons for what is selected.
        if let Some(bar) = self.bar.filter(|b| b.right() > x - 8.0) {
            y = y.min(bar.y - 10.0);
        }

        let ui = &mut self.ui;
        let mut hovered = false;
        for t in self.toasts.iter().rev() {
            let body = ui.f.body;
            let act = t.action.as_ref().map(|a| ui.button_width(&a.0, false)).unwrap_or(0.0);
            let room = w - 44.0 - 34.0 - if act > 0.0 { act + 8.0 } else { 0.0 };
            let lines = ui.c.wrap(&t.text, body, room, 3).len().max(1) as f32;
            let h = 24.0 + lines * 18.0;
            let v = ui.ease(hash_of(&("toast", t.id)), 0.0, 1.0, 0.05);
            let at = ui.ease(hash_of(&("toast-y", t.id)), y - h + 14.0, y - h, 0.05);
            y -= h + 8.0;
            let r = Rect::new(x, at, w, h);
            let old = ui.c.set_fade(v);
            ui.panel(r, 11.0);
            ui.hit(Wid::Solid, r);
            ui.spoken_text(r, t.id, &t.text, None);
            hovered |= ui.mouse.is_some_and(|(mx, my)| r.contains(mx, my));
            let (c1, mark) = (ui.t.text, t.tint.unwrap_or(ui.t.link));
            ui.c.icon(t.glyph, Rect::new(r.x + 14.0, r.y, 18.0, h), 15.0, mark);
            ui.para(&t.text, Rect::new(r.x + 42.0, r.cy() - lines * 9.0, room, 0.0), body, 18.0, 3, Align::Left, c1);
            let mut b = r.inset(8.0, 0.0);
            let close = b.cut_right(26.0).center(24.0, 24.0);
            ui.icon_button(Wid::ToastClose(t.id), close, glyph::CLOSE, 8.0, "", true, false);
            if let Some((label, _)) = &t.action {
                let q = b.cut_right(act + 4.0).center(act, 28.0);
                ui.button(Wid::ToastAction(t.id), q, label, None, crate::ui::Button::Plain, true);
            }
            ui.c.set_fade(old);
        }
        // They stay for as long as the mouse is on one.
        if hovered {
            self.toasts.iter_mut().for_each(|t| t.until = t.until.max(now + 1.2));
        }
        self.toasts.retain(|t| t.until > now);
        if let Some(next) = self.toasts.iter().map(|t| t.until).filter(|x| x.is_finite()).min_by(f64::total_cmp) {
            self.ui.wake_in(next - now + 0.01);
        }

        let shown: Vec<usize> = (0..self.jobs.len()).filter(|&i| now - self.jobs[i].since > SHOW_AFTER).collect();
        if shown.len() < self.jobs.len() {
            self.ui.wake_in(SHOW_AFTER);
        }
        for (n, &i) in shown.iter().enumerate() {
            let ui = &mut self.ui;
            let j = &self.jobs[i];
            if n == 3 {
                let r = Rect::new(x, y - 28.0, w, 28.0);
                let (f, c) = (ui.f.small, ui.t.text2);
                ui.panel(r, 9.0);
                ui.c.text(&format!("{} more", shown.len() - 3), r, f, Align::Center, c);
                break;
            }
            let h = 78.0;
            let v = ui.ease(hash_of(&("job", j.id)), 0.0, 1.0, 0.05);
            let at = ui.ease(hash_of(&("job-y", j.id)), y - h + 14.0, y - h, 0.05);
            y -= h + 8.0;
            let r = Rect::new(x, at, w, h);
            let old = ui.c.set_fade(v);
            ui.panel(r, 11.0);
            ui.hit(Wid::Solid, r);
            if ui.speech.is_some() { ui.spoken_text(r, j.id, &j.title, Some(j.part())); }
            let (c1, c3, link) = (ui.t.text, ui.t.text3, ui.t.link);
            ui.c.icon(j.glyph, Rect::new(r.x + 14.0, r.y + 11.0, 18.0, 20.0), 15.0, link);
            let mut top = Rect::new(r.x + 42.0, r.y + 11.0, w - 50.0, 20.0);
            let stop = top.cut_right(26.0).center(24.0, 24.0);
            ui.icon_button(Wid::JobStop(j.id), stop, glyph::CLOSE, 9.0, "Stop", true, false);
            if matches!(j.ctl, Ctl::Helper(_)) {
                let b = top.cut_right(26.0).center(24.0, 24.0);
                let (ch, tip) = if j.paused { (glyph::PLAY, "Go on") } else { (glyph::PAUSE, "Pause") };
                ui.icon_button(Wid::JobPause(j.id), b, ch, 10.0, tip, true, false);
            }
            top.cut_right(6.0);
            ui.text(&j.title, top, c1);
            let bar = Rect::new(r.x + 16.0, r.y + 40.0, w - 32.0, 4.0);
            let v = j.part();
            let smooth = if v < 0.0 { v } else { ui.ease(hash_of(&("job-v", j.id)), v, v, 0.08) };
            let c = if j.paused { c3 } else { link };
            ui.bar(bar, if j.paused { smooth.max(0.0) } else { smooth }, c);
            let (about, tint) = match j.short {
                Some(n) if !j.paused => (format!("{} too little room", fmt::size(n)), ui.t.bad),
                _ => (j.about(), c3),
            };
            let small = ui.f.small;
            let aw = ui.c.measure(&about, small).min(w - 32.0);
            let foot = Rect::new(r.x + 16.0, r.y + 51.0, w - 32.0, 18.0);
            ui.c.text(&about, foot, small, Align::Right, tint);
            if foot.w - aw > 60.0 {
                ui.small(&j.now, Rect::new(foot.x, foot.y, foot.w - aw - 14.0, foot.h), c3);
            }
            ui.c.set_fade(old);
        }
    }

    /// How far along everything is together, for the taskbar.
    pub fn overall(&self) -> Option<f32> {
        let long: Vec<&Job> = self.jobs.iter().filter(|j| self.ui.now - j.since > SHOW_AFTER).collect();
        if long.is_empty() {
            return None;
        }
        let known: Vec<f32> = long.iter().map(|j| j.part()).filter(|v| *v >= 0.0).collect();
        Some(if known.is_empty() { -1.0 } else { known.iter().sum::<f32>() / known.len() as f32 })
    }
}

/// "report.pdf" or "3 items", for titles.
pub fn things(paths: &[PathBuf]) -> String {
    match paths {
        [one] => format!("\u{201c}{}\u{201d}", name_of(one)),
        many => fmt::plural(many.len() as u64, "item", "items"),
    }
}
pub fn name_of(p: &Path) -> String {
    p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(steps: &[(f64, Progress)]) -> Job {
        let ctl = Ctl::Own(Cancel::default());
        let mut j = Job { id: 1, title: String::new(), glyph: ' ', now: String::new(), p: Progress::default(), paused: false, quiet: false, since: 0.0, speed: 0.0, rate: 0.0, seen: (0.0, 0, 0), to: None, short: None, held: false, ctl, classic: None };
        for (at, p) in steps {
            j.update(*p, String::new(), *at);
        }
        j
    }

    #[test]
    fn a_folder_never_takes_the_place_of_a_file() {
        let mut s = crate::app::stage::Stage::new("folder-against-file", &["from/a.txt", "from/one/in.txt", "from/two/in.txt", "to/a.txt", "to/one", "to/two"]);
        let (from, to) = (s.1.join("from"), s.1.join("to"));
        let all = "Do the same for everything else in this job";
        s.0.transfer(["a.txt", "one", "two"].iter().map(|n| from.join(n)).collect(), to.clone(), false);
        assert_eq!(s.dialog("a.txt"), ["Replace it", "Keep both", "Skip it", all]);
        s.press(3);
        s.press(0);
        // That was about files. These are folders that would go where files are.
        assert_eq!(s.dialog("one"), ["Keep both", "Skip it", all]);
        s.press(1);
        assert_eq!(s.dialog("two"), ["Keep both", "Skip it", all]);
        s.press(0);
        s.settle();
        assert_eq!(std::fs::read(to.join("a.txt")).unwrap(), b"from/a.txt");
        assert_eq!(std::fs::read(to.join("one")).unwrap(), b"to/one");
        assert_eq!(std::fs::read(to.join("two")).unwrap(), b"to/two");
        assert_eq!(std::fs::read(to.join("two (2)/in.txt")).unwrap(), b"from/two/in.txt");
        assert!(!to.join("one (2)").exists());
    }

    #[test]
    fn says_how_far_it_is() {
        const GB: u64 = 1 << 30;
        let p = |bytes, total_bytes, files, total_files| Progress { bytes, total_bytes, files, total_files, counting: false };
        // Large files: their size says it all.
        let j = job(&[(1.0, p(GB, 8 * GB, 0, 2)), (2.0, p(2 * GB, 8 * GB, 0, 2))]);
        assert_eq!(j.about(), "2 of 8 GB  \u{b7}  1 GB/s  \u{b7}  7 s left");
        assert!((j.part() - 0.25).abs() < 0.01);
        // Many small ones: here it is their number, and half of them is half of the work.
        let small = |n: u64| p(n * 500, 50_000_000, n, 100_000);
        let j = job(&[(1.0, small(3000)), (2.0, small(6000)), (3.0, small(9000)), (17.0, small(50_000))]);
        assert!(j.about().starts_with("50,000 of 100,000 files  \u{b7}  "), "{}", j.about());
        assert!((j.part() - 0.5).abs() < 0.001);
        // One large file among many small ones that are done: most of the work is still to come.
        assert!(job(&[(1.0, p(1_000_000, 4 * GB, 1000, 1001))]).part() < 0.1);
        // Still counting, no idea yet, only parts of a file, and only a number of files.
        let j = job(&[(1.0, Progress { files: 1200, total_files: 1300, counting: true, ..Default::default() })]);
        assert_eq!((j.about().as_str(), j.part()), ("1,200 files so far", -1.0));
        assert_eq!((job(&[]).about().as_str(), job(&[]).part()), ("", -1.0));
        let j = job(&[(1.0, p(1500, 4000, 1, 4))]);
        assert_eq!((j.about().as_str(), j.part()), ("1 of 4 files", 0.375));
        let j = job(&[(1.0, p(0, 0, 8, 32))]);
        assert_eq!((j.about().as_str(), j.part()), ("8 of 32 files", 0.25));
    }
}
