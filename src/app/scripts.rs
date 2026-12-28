//! People's own scripts, and commands that are typed once.
//!
//! They run without a console window in a thread of their own, with a card that can stop them and
//! a view of what they print. The files come as variables, never pasted into the text, so no name
//! can break a script or do anything by itself.

mod examples;
mod runner;
#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use connect::Cancel;
use fileops::Progress;
use gfx::{Align, Rect};

use super::{dialog::Dialog, jobs::things, menu::Item, palette::ANY, work::Tx, App};
use crate::config::{Script, ScriptKind::{self, *}};
use crate::ui::{area::Writes, glyph, Button};
use runner::{Output, Temp};

const KINDS: [ScriptKind; 4] = [PowerShell, Python, Cmd, Program];
const LABELS: [&str; 4] = ["PowerShell", "Python", "Command Prompt", "Program"];

fn fits(types: &str, files: &[PathBuf]) -> bool {
    types.trim().is_empty() || !files.is_empty() && files.iter().all(|path| {
        path.extension().is_some_and(|e| types.split([',', ';', ' ']).any(|t| e.eq_ignore_ascii_case(t.trim().trim_start_matches('.'))))
    })
}

fn draft(app: &App, state: &RefCell<Script>) -> Script {
    let s = state.borrow();
    Script {
        name: app.said("script_name").trim().into(),
        types: app.said("types"),
        text: app.said("script"),
        program: app.said("program"),
        args: app.said("arguments"),
        kind: s.kind,
        each: s.each,
        show: s.show,
        ask: s.ask,
    }
}

impl App {
    pub fn script_items(&self) -> Vec<Item> {
        let mut items = Vec::new();
        if let Some((_, paths)) = self.script_selection() {
            if self.here().picked.count == 0 {
                items.push(Item::heading("Runs on the open folder"));
            }
            for (i, s) in self.cfg.scripts.iter().enumerate() {
                if fits(&s.types, &paths) {
                    items.push(Item::new(&s.name, glyph::CODE, move |app| app.run_saved_script(i)));
                }
            }
        }
        let mut command = Item::new("Run a command\u{2026}", glyph::TERMINAL, App::one_command);
        command.line = !items.is_empty();
        items.push(command);
        items.push(Item::new("New script\u{2026}", glyph::ADD, |app| app.edit_script(None, Script::default())));
        items.push(Item::new("Edit scripts\u{2026}", glyph::EDIT, |app| app.open_settings(8)));
        items
    }

    fn script_selection(&self) -> Option<(PathBuf, Vec<PathBuf>)> {
        let p = self.here();
        if !p.on_disk() { return None; }
        let mut files = p.chosen_paths();
        let folder = p.place.folder().or_else(|| files.first()?.parent())?.to_owned();
        if files.is_empty() { files.push(folder.clone()); }
        Some((folder, files))
    }

    pub fn run_saved_script(&mut self, i: usize) {
        if let Some(script) = self.cfg.scripts.get(i).cloned() { self.try_script(script); }
    }

    fn try_script(&mut self, s: Script) {
        if let Some((folder, files)) = self.script_selection() {
            if fits(&s.types, &files) {
                return self.launch_script(Request { script: s, files, folder });
            }
            self.warn(format!("Choose files of these types: {}", s.types));
        } else {
            self.choose_input(s);
        }
    }

    fn choose_input(&mut self, s: Script) {
        let d = Dialog::new("Run on\u{2026}", glyph::PLAY, move |app| {
            app.f_note(if s.types.trim().is_empty() { "Choose a file or use a folder as the input." } else { "Choose a file of one of these types." });
            let a = s.clone();
            app.f_option(glyph::CODE, "Choose a file", &s.types, false, move |app| {
                app.close_dialog();
                let s = a.clone();
                app.pick_file("Choose a file", glyph::CODE, ANY, move |app, file| {
                    let Some(folder) = file.parent().map(|p| p.to_owned()) else { return };
                    if !fits(&s.types, std::slice::from_ref(&file)) {
                        return app.warn(format!("Choose a file of these types: {}", s.types));
                    }
                    app.launch_script(Request { script: s.clone(), folder, files: vec![file] });
                });
            });
            if s.types.trim().is_empty() {
                let b = s.clone();
                app.f_option(glyph::FOLDER, "Choose a folder", "", false, move |app| {
                    app.close_dialog();
                    let s = b.clone();
                    app.pick_folder("Choose a folder", glyph::FOLDER, move |app, folder| {
                        app.launch_script(Request { script: s.clone(), files: vec![folder.clone()], folder });
                    });
                });
            }
        });

        self.open_dialog(d);
    }

    fn one_command(&mut self) {
        let d = Dialog::new("Run a command", glyph::TERMINAL, |app| {
            app.f_field("PowerShell", "line", "Get-Item -LiteralPath $file");
            app.f_note("$files are the selected files, $file is the first one and $folder the open folder.");
            if !app.cfg.commands.is_empty() {
                app.f_gap(8.0);
                app.f_head("Recent commands");
                let commands = app.cfg.commands.clone();
                let labels: Vec<_> = commands.iter().map(String::as_str).collect();
                app.f_chips(&labels, None, |app, i| {
                    app.form.set("line", &app.cfg.commands[i]);
                });
            }
        }).wide(660.0).field("line", "").ready(|app| !app.form.text("line").trim().is_empty()).ok("Run", |app| {
            let text = app.said("line");
            app.cfg.commands.retain(|c| c != &text);
            app.cfg.commands.insert(0, text.clone());
            app.cfg.commands.truncate(12);
            app.changed();
            app.try_script(Script { name: "Command".into(), text, show: true, ..Default::default() });
        });
        self.open_dialog(d);
    }

    pub fn settings_scripts(&mut self) {
        self.f_head("Scripts");
        for i in 0..self.cfg.scripts.len() {
            let s = &self.cfg.scripts[i];
            let name = s.name.clone();
            let types = if s.types.is_empty() { "All files" } else { &s.types };
            let note = format!("{}  \u{b7}  {types}", LABELS[s.kind as usize]);
            if self.f_skip(&[&name, &note, "edit duplicate delete run"]) { continue; }
            let mut r = self.f_row(54.0);
            for (ch, tip, action) in [
                (glyph::DELETE, "Delete", 0), (glyph::COPY, "Duplicate", 1), (glyph::EDIT, "Edit", 2),
            ] {
                let id = self.on(move |app| {
                    let Some(mut s) = app.cfg.scripts.get(i).cloned() else { return };
                    match action {
                        0 => {
                            app.cfg.scripts.remove(i);
                            app.changed();
                            app.toast_with(glyph::DELETE, format!("Removed \u{201c}{}\u{201d}", s.name), "Undo", move |app| {
                                app.cfg.scripts.insert(i.min(app.cfg.scripts.len()), s.clone());
                                app.changed();
                            });
                        }
                        1 => { s.name.push_str(" copy"); app.edit_script(None, s); }
                        _ => app.edit_script(Some(i), s),
                    }
                });
                let b = r.cut_right(35.0).center(32.0, 32.0);
                self.ui.icon_button(id, b, ch, 15.0, tip, true, false);
                self.ui.focus_ring(id, b, 6.0);
            }
            let id = self.on(move |app| app.run_saved_script(i));
            self.ui.button(id, r.cut_right(92.0).center(86.0, 32.0), "Run on\u{2026}", None, Button::Plain, true);
            r.cut_right(8.0);
            self.f_label(&name, &note, r);
        }
        self.f_button("Run your own code", "Without a selection, the script gets the open folder", "New script", Button::Plain, |app| app.edit_script(None, Script::default()));
        self.f_head("Add an example");
        for (i, (name, types, ..)) in examples::EXAMPLES.iter().enumerate() {
            self.f_button(name, types, "Review", Button::Plain, move |app| app.edit_script(None, examples::example(i)));
        }
    }

    fn edit_script(&mut self, index: Option<usize>, s: Script) {
        self.script_editor(index, s.clone(), s);
    }

    /// `original` is what the script at `index` was, which may be another one by the time it is saved.
    fn script_editor(&mut self, index: Option<usize>, original: Script, s: Script) {
        let expected = original.clone();
        let state = Rc::new(RefCell::new(s.clone()));
        let (form, save, ready) = (state.clone(), state.clone(), state.clone());
        let mut d = Dialog::new(if index.is_some() { "Edit script" } else { "New script" }, glyph::CODE, move |app| {
            app.f_field("Name", "script_name", "What does the script do?");
            let kind = form.borrow().kind;
            let set = form.clone();
            app.f_chips(&LABELS, Some(kind as usize), move |_, i| set.borrow_mut().kind = KINDS[i]);
            if kind == Program {
                let mut r = app.form.take(34.0);
                let b = r.cut_right(100.0);
                r.cut_right(8.0);
                app.field_in(r, "program", "Program path");
                let id = app.on(|app| app.pick_file("Choose a program", glyph::APPS, &["exe"], |app, p| {
                    app.form.set("program", &p.to_string_lossy());
                    app.focus_field("arguments");
                }));
                app.ui.button(id, b, "Choose\u{2026}", None, Button::Plain, true);
                app.f_gap(8.0);
                app.f_field("Arguments", "arguments", "{files}");
                app.f_note("Use {file}, {files}, {folder}, {name} or {ext} in the arguments.");
            } else {
                let (ext, hint) = match kind {
                    Python => ("py", "files are the selected files, file is the first one and folder the open folder."),
                    Cmd => ("cmd", "%1, %2 and so on are the selected files. %SIFT_FOLDER% is the open folder, and %SIFT_FILES% a text file with all paths."),
                    _ => ("ps1", "$files are the selected files, $file is the first one and $folder the open folder."),
                };
                let h = (app.ui.c.size().1 - 456.0).clamp(110.0, 386.0);
                let r = app.form.take(h);
                app.area_in(r, "script", "", Writes::Code, syntax::lang(ext, "", ""));
                app.f_gap(6.0);
                app.f_note(hint);
            }
            app.f_gap(8.0);
            app.f_field("File types", "types", "All files, or extensions like jpg, png");
            let Script { each, show, ask, .. } = *form.borrow();
            let set = form.clone();
            app.f_check("Run once for each file", each, move |_| set.borrow_mut().each = !each);
            let set = form.clone();
            app.f_check("Show what it prints", show, move |_| set.borrow_mut().show = !show);
            let set = form.clone();
            app.f_check("Ask before it runs", ask, move |_| set.borrow_mut().ask = !ask);
        }).wide(820.0).field("script_name", &s.name).area("script", &s.text, Writes::Code)
            .field("program", &s.program).field("arguments", &s.args).field("types", &s.types)
            .ready(move |app| !app.form.text("script_name").trim().is_empty() &&
                !app.form.text(if ready.borrow().kind == Program { "program" } else { "script" }).trim().is_empty())
            .ok("Save", move |app| {
                let s = draft(app, &save);
                if let Some(old) = index.and_then(|i| app.cfg.scripts.get_mut(i)).filter(|old| **old == expected) { *old = s; }
                else { app.cfg.scripts.push(s); }
                app.changed();
            });
        let test = state.clone();
        d.footer = Some(Rc::new(move |app, mut r| {
            let set = test.clone();
            let id = app.on(move |app| {
                let mut s = draft(app, &set);
                if s.name.is_empty() { s.name = "Test".into(); }
                s.show = true;
                app.try_script(s);
            });
            let enabled = !app.form.text(if test.borrow().kind == Program { "program" } else { "script" }).trim().is_empty();
            app.ui.button(id, r.cut_left(96.0), "Try it", Some(glyph::PLAY), Button::Plain, enabled);
        }));
        self.open_dialog(d.dismissed(move |app| {
            let edited = draft(app, &state);
            if edited != s {
                let original = original.clone();
                app.toast_with(glyph::CODE, "The script wasn\u{2019}t saved", "Open it again", move |app| {
                    let index = index.filter(|&i| app.cfg.scripts.get(i) == Some(&original));
                    app.script_editor(index, original.clone(), edited.clone());
                });
            }
        }));
    }

    fn launch_script(&mut self, request: Request) {
        if !request.script.ask {
            return self.start_script(request);
        }
        let title = format!("Run \u{201c}{}\u{201d}?", request.script.name);
        let note = format!("It gets {}. What a script does to files can\u{2019}t be undone here.", things(&request.files));
        self.open_dialog(Dialog::new(title, glyph::CODE, move |app| app.f_note(&note)).ok("Run", move |app| app.start_script(request.clone())));
    }

    fn start_script(&mut self, request: Request) {
        let stop = Cancel::new();
        let id = self.own_job(format!("Run {}", request.script.name), glyph::CODE, stop.clone());
        let run = Arc::new(Run { request, stop, start: Instant::now(), log: Output::default(), opened: Default::default(), result: Mutex::default() });
        let show = run.request.script.show && run.request.script.kind != Program;
        if show { self.show_output(run.clone()); }
        self.work.slow(move |tx| {
            let code = match run.perform(&tx, id) {
                Ok(code) => code,
                Err(e) => {
                    let line = e.to_string();
                    if line == runner::NO_PYTHON {
                        tx.send(|app| app.open_dialog(Dialog::new(runner::NO_PYTHON, glyph::INFO, |app| {
                            app.f_note("Install Python to run this script.");
                        }).ok("Download Python", |app| app.open_page("https://www.python.org/downloads/"))));
                    }
                    if let Ok(mut log) = run.log.lock() { log.append(format!("{line}\n").as_bytes()); }
                    -1
                }
            };
            if let Ok(mut result) = run.result.lock() { *result = Some((code, run.start.elapsed())); }
            tx.send(move |app| {
                app.end_job(id);
                app.touch(std::slice::from_ref(&run.request.folder));
                let name = &run.request.script.name;
                if run.stop.is_cancelled() {
                    return app.toast(glyph::STOP, format!("Stopped {name}"));
                }
                let last = run.log.lock().ok().filter(|l| l.written > 0).map(|l| l.last_line());
                if code == 0 && run.opened.load(Relaxed) {
                    return;
                }
                if code != 0 {
                    let why = last.unwrap_or_else(|| format!("Exit code {code}"));
                    app.sticky_warning(format!("{name} failed. {why}"), "Show output", move |app| app.show_output(run.clone()));
                } else {
                    let done = format!("{name} is done");
                    if last.is_some() {
                        app.toast_with(glyph::CODE, done, "Show output", move |app| app.show_output(run.clone()));
                    } else { app.toast(glyph::CODE, done); }
                }
            });
        });
    }

    fn show_output(&mut self, run: Arc<Run>) {
        let view = run.clone();
        let previous = Cell::new(0.0);
        let mut dialog = Dialog::new(&run.request.script.name, glyph::TERMINAL, move |app| {
            let Ok(log) = view.log.lock() else { return };
            let count = log.count();
            let h = (count as f32 * 20.0 + 12.0).max((app.ui.c.size().1 - 260.0).clamp(140.0, 500.0));
            let r = app.form.take(h);
            let Some((scroll, area)) = app.dialog_scroll() else { return };
            let max = scroll.max();
            let follow = scroll.to >= previous.replace(max) - 1.0;
            if follow && scroll.to < max {
                scroll.jump(max);
                app.ui.again = true;
            }
            let first = ((area.y - r.y) / 20.0) as usize;
            let text = log.lines(first, first + (area.h / 20.0) as usize + 2);
            drop(log);
            let ui = &mut app.ui;
            ui.c.round(r, 8.0, ui.t.field);
            if text.is_empty() && first == 0 {
                let done = view.result.lock().is_ok_and(|r| r.is_some());
                ui.small(if done { "It printed nothing" } else { "Nothing printed so far" }, r.inset(14.0, 0.0), ui.t.text2);
            }
            for (i, line) in text.lines().enumerate() {
                let b = Rect::new(r.x + 12.0, r.y + 6.0 + (first + i) as f32 * 20.0, r.w - 24.0, 20.0);
                ui.c.text(line, b, ui.f.mono, Align::Left, ui.t.text);
            }
        }).wide(900.0).cancel_says("Close");
        dialog.footer = Some(Rc::new(move |app, mut r| {
            let result = run.result.lock().ok().and_then(|r| *r);
            let output = run.log.clone();
            let copy = app.on(move |app| {
                if let Ok(log) = output.lock() { app.copy_said(&log.text(), "the output"); }
            });
            app.ui.button(copy, r.cut_left(84.0), "Copy", Some(glyph::COPY), Button::Plain, true);
            r.cut_left(12.0);
            let again = run.clone();
            let (message, label, kind, color) = if let Some((code, elapsed)) = result {
                let status = if run.stop.is_cancelled() { "Stopped".into() } else { format!("Exit code {code}") };
                (format!("{status}  \u{b7}  {:.2} s", elapsed.as_secs_f64()), "Run again", Button::Main, if code == 0 { app.ui.t.text2 } else { app.ui.t.bad })
            } else {
                (format!("Running  \u{b7}  {:.1} s", run.start.elapsed().as_secs_f64()), "Stop", Button::Danger, app.ui.t.text2)
            };
            let id = app.on(move |app| {
                if result.is_some() {
                    app.close_dialog();
                    let mut request = again.request.clone();
                    request.script.show = true;
                    app.launch_script(request);
                } else { again.stop.cancel(); }
            });
            app.ui.button(id, r.cut_right(104.0), label, None, kind, true);
            app.ui.small(&message, r, color);
        }));
        self.open_dialog(dialog);
    }
}

#[derive(Clone)]
struct Request {
    script: Script,
    folder: PathBuf,
    files: Vec<PathBuf>,
}

struct Run {
    request: Request,
    stop: Cancel,
    start: Instant,
    log: Output,
    /// It was a program with a window, so there is nothing more to say.
    opened: AtomicBool,
    result: Mutex<Option<(i32, Duration)>>,
}

impl Run {
    fn perform(&self, tx: &Tx, id: u32) -> std::io::Result<i32> {
        let temp = Temp::new()?;
        let Request { script, folder, files } = &self.request;
        let count = if script.each { files.len() } else { 1 };
        let mut failed = 0;
        let mut last = None;
        for i in 0..count {
            if self.stop.is_cancelled() { break; }
            let input = if script.each { &files[i..=i] } else { &files[..] };
            let mut tick = || {
                if last.is_some_and(|t: Instant| t.elapsed() < Duration::from_millis(50)) { return; }
                last = Some(Instant::now());
                let file = input[0].file_name().unwrap_or(input[0].as_os_str()).to_string_lossy();
                let name = file.into_owned();
                let p = Progress { files: (i + 1) as u64, total_files: if script.each { count as u64 } else { 0 }, ..Default::default() };
                tx.send(move |app| app.job_progress(id, p, name));
            };
            tick();
            let mut cmd = runner::command(script, &temp, input, folder)?;
            if runner::opens(script, &mut cmd)? {
                self.opened.store(true, Relaxed);
                continue;
            }
            let code = runner::execute(cmd, &self.log, &self.stop, tick)?;
            if self.stop.is_cancelled() { break; }
            if code != 0 {
                let remaining = count - i - 1;
                if failed == 0 && remaining > 0 {
                    let (answer, rx) = mpsc::channel();
                    let name = input[0].display().to_string();
                    let cancel = self.stop.clone();
                    tx.send(move |app| {
                        if cancel.is_cancelled() { return; }
                        let yes = answer.clone();
                        app.open_dialog(Dialog::new(format!("Go on with the other {remaining}?"), glyph::WARNING, move |app| {
                            app.f_note(&format!("{name} failed with exit code {code}."));
                        }).ok("Go on", move |_| { let _ = yes.send(true); })
                          .cancel_says("Stop").dismissed(move |_| { let _ = answer.send(false); }));
                    });
                    loop {
                        match rx.recv_timeout(Duration::from_millis(100)) {
                            Ok(true) => break,
                            Err(mpsc::RecvTimeoutError::Timeout) if !self.stop.is_cancelled() => continue,
                            _ => return Ok(code),
                        }
                    }
                }
                failed = code;
            }
        }
        Ok(failed)
    }
}
