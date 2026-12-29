//! What can be done with files beyond moving them around: archives, conversions, checksums, and
//! finding out who is using them.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use fileops::bin::Binned;

use super::dialog::Dialog;
use super::jobs::{name_of, things};
use super::menu::Item;
use super::ops::capital;
use super::place::Place;
use super::undo::Change;
use super::App;
use crate::config::{SavedSearch, Workspace};
use crate::helper::{Ask, Outcome};
use crate::sys::drives::Known;
use crate::sys::fmt;
use crate::sys::kind::{self, Kind};
use crate::sys::list::{Entry, CLOUD_ONLY, PINNED, UNPINNED};
use crate::sys::locks::{self, User};
use crate::ui::{glyph, Button};

/// Formats an archive can be made in, as people know them.
const FORMATS: [(&str, &str); 6] = [("ZIP", "zip"), ("7Z", "7z"), ("TAR.GZ", "tar.gz"), ("TAR.XZ", "tar.xz"), ("TAR.ZST", "tar.zst"), ("TAR", "tar")];

/// Longest sides offered for converted pictures.
const SIDES: [(&str, Option<u32>); 6] = [("Original", None), ("3840", Some(3840)), ("2560", Some(2560)), ("1920", Some(1920)), ("1280", Some(1280)), ("640", Some(640))];

/// Whether everything is in the archive, so that the originals may go.
fn packed_all(o: &Outcome) -> bool {
    o.failed.is_empty() && !o.stopped && o.skipped == 0
}

/// What a smaller copy of something with these ways to go would be: the same again, or else what
/// people send each other.
fn smaller(all: &[convert::Target]) -> Option<usize> {
    let find = |f: &dyn Fn(&convert::Target) -> bool| all.iter().position(f);
    find(&|t| t.again).or_else(|| find(&|t| t.ext == "jpg")).or_else(|| find(&|t| t.ext == "mp4"))
}

/// A file, the kind of checksum, and the checksum itself.
type Sum = (PathBuf, String, String);

/// What a checksum that somebody was given says about the ones that were worked out here.
#[derive(Debug, PartialEq)]
enum Verdict {
    Nothing,
    Same(usize),
    /// Only the start is there yet.
    SoFar,
    Other,
}

/// People copy more than they need: the name of the file, the kind of checksum, spaces in between.
fn verdict(said: &str, sums: &[Sum]) -> Verdict {
    let low = said.to_ascii_lowercase();
    let hex = |s: &str| s.len() >= 8 && s.bytes().all(|b| b.is_ascii_hexdigit());
    let all: String = low.chars().filter(char::is_ascii_alphanumeric).collect();
    let mut words: Vec<&str> = low.split(|c: char| !c.is_ascii_alphanumeric()).map(|w| w.strip_prefix("0x").unwrap_or(w)).filter(|w| hex(w)).collect();
    if let Some(i) = sums.iter().position(|(_, _, v)| words.contains(&v.as_str()) || v.len() > 8 && all.contains(v.as_str())) {
        return Verdict::Same(i);
    }
    if hex(&all) {
        words.push(&all);
    }
    match words.iter().max_by_key(|w| w.len()) {
        None => Verdict::Nothing,
        Some(w) if sums.iter().any(|s| s.2.starts_with(w)) => Verdict::SoFar,
        Some(_) => Verdict::Other,
    }
}

/// Never replaces something that got the name in the meantime.
fn save_picture(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    fileops::create_file(path, |f| f.write_all(data))
}

impl App {
    /// Ends a job that created something: says what went wrong, selects what is new and lets it
    /// be undone. Returns what was created.
    pub fn made(&mut self, what: &str, trouble: &str, o: &Outcome) -> Vec<PathBuf> {
        self.say_failures(trouble, o);
        let made: Vec<PathBuf> = o.done.iter().map(|d| d.1.clone()).collect();
        let mut dirs: Vec<PathBuf> = made.iter().filter_map(|p| p.parent().map(Path::to_path_buf)).collect();
        dirs.dedup();
        self.touch(&dirs);
        self.want_paths(&made);
        if let (Some(first), false) = (made.first().cloned(), dirs.iter().any(|d| self.is_open(d))) {
            self.toast_with(glyph::CHECK, format!("{} {}", if what.starts_with("restor") { "Restored" } else { "Created" }, things(&made)), "Show", move |app| app.reveal(&first));
        }
        self.did(what, Change::New(made.clone()));
        self.say_links(o);
        made
    }
    /// Archives have no use for links, which only lead somewhere on the PC they were made on.
    pub fn say_links(&mut self, o: &Outcome) {
        if o.skipped > 0 {
            self.toast(glyph::LINK, format!("{} left out, as links only work where they were made", fmt::plural(o.skipped, "link was", "links were")));
        }
    }

    // Archives

    /// Selected files, and where an archive of them would go: next to them, under the name of the
    /// file, or of the folder when there are several.
    fn to_pack(&self) -> Option<(Vec<PathBuf>, PathBuf, String)> {
        let from = self.chosen_on_disk();
        let dir = from.first()?.parent()?.to_path_buf();
        let p = self.here();
        let stem = match &from[..] {
            [one] if p.chosen().first().is_some_and(|&c| p.entry(c).is_dir()) => name_of(one),
            [one] => one.file_stem()?.to_string_lossy().into_owned(),
            _ => dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Archive".into()),
        };
        Some((from, dir, stem))
    }

    /// A ZIP right here, without any questions.
    pub fn compress(&mut self) {
        if let Some((from, dir, stem)) = self.to_pack() {
            self.pack(from, dir.join(format!("{stem}.zip")), 2, None, false);
        }
    }

    /// Everything on the shelf in one ZIP, in the open folder or else beside the first of them.
    pub fn zip_shelf(&mut self) {
        let from = self.cfg.shelf.clone();
        let here = match &self.here().place {
            Place::Folder(d) => Some(d.clone()),
            _ => None,
        };
        match here.or_else(|| from.first()?.parent().map(PathBuf::from)) {
            Some(dir) if !from.is_empty() => {
                let stem = if let [one] = &from[..] { one.file_stem().map(|s| s.to_string_lossy().into_owned()) } else { None };
                self.pack(from, dir.join(format!("{}.zip", stem.unwrap_or_else(|| "Shelf".into()))), 2, None, false);
            }
            _ => self.toast(glyph::SHELF, "There is nothing on the shelf"),
        }
    }

    fn pack(&mut self, from: Vec<PathBuf>, to: PathBuf, level: u8, password: Option<String>, erase: bool) {
        let what = format!("compressing {}", things(&from));
        let since = fileops::now();
        self.start(capital(&what), glyph::ZIP, Ask::Compress { from: from.clone(), to, level, password }, move |app, o| {
            let fine = packed_all(&o);
            let made = app.made(&what, "That couldn\u{2019}t be compressed", &o);
            if erase && o.skipped > 0 {
                app.warn("The originals were kept because some links were left out");
            }
            if fine && erase && !made.is_empty() {
                app.bin_packed(from, since);
            }
        });
    }

    /// Puts originals in the Recycle Bin after they were packed, except for those that somebody
    /// worked on meanwhile. What is in the archive is out of date then.
    fn bin_packed(&mut self, from: Vec<PathBuf>, since: u64) {
        self.work.run(
            move || from.into_iter().partition(|p| fileops::touched_since(p, since, &Default::default()).is_none()),
            |app, (same, changed): (Vec<PathBuf>, Vec<PathBuf>)| {
                if !changed.is_empty() {
                    app.warn(format!("{} changed while being packed and wasn\u{2019}t deleted", capital(&things(&changed))));
                }
                if !same.is_empty() {
                    app.bin(same);
                }
            },
        );
    }

    pub fn compress_as(&mut self) {
        let Some((from, dir, stem)) = self.to_pack() else { return };
        #[derive(Clone, Copy)]
        struct Say {
            format: usize,
            level: usize,
            erase: bool,
        }
        let say = Rc::new(RefCell::new(Say { format: 0, level: 2, erase: false }));
        let s = say.clone();
        let d = Dialog::new(format!("Compress {}", things(&from)), glyph::ZIP, move |app| {
            let now = *s.borrow();
            app.f_field("Name", "name", "");
            let c = app.ui.t.text2;
            let r = app.form.take(24.0);
            app.ui.small("Format", r, c);
            let t = s.clone();
            app.f_chips(&FORMATS.map(|f| f.0), Some(now.format), move |_, i| t.borrow_mut().format = i);
            app.f_gap(4.0);
            if FORMATS[now.format].1 != "tar" {
                let t = s.clone();
                app.f_choice("Size", "", &["Store", "Fast", "Normal", "Smallest"], now.level, move |_, i| t.borrow_mut().level = i);
            }
            // The other formats Windows can write have no encryption worth the name.
            if now.format == 0 {
                app.f_gap(6.0);
                app.f_field("Password (optional)", "password", "");
            }
            let t = s.clone();
            app.f_check("Move the originals to the Recycle Bin afterwards", now.erase, move |_| {
                let mut t = t.borrow_mut();
                t.erase = !t.erase;
            });
        })
        .field("name", &stem)
        .secret("password")
        .ready(|app| fileops::name_problem(app.said("name").trim()).is_none())
        .ok("Compress", move |app| {
            let now = *say.borrow();
            let password = Some(app.said("password")).filter(|p| now.format == 0 && !p.is_empty());
            let to = dir.join(format!("{}.{}", app.said("name").trim(), FORMATS[now.format].1));
            app.pack(from.clone(), to, now.level as u8, password, now.erase);
        });
        self.open_dialog(d);
    }

    /// Unpacks archives. Without `to`, each goes into a folder of its own next to it.
    pub fn extract(&mut self, archives: Vec<PathBuf>, to: Option<PathBuf>) {
        let Some(first) = archives.first() else { return };
        let what = format!("extracting {}", things(&archives));
        let ask = Ask::Extract { archives: archives.clone(), inner: Vec::new(), to: to.clone(), password: self.passwords.get(first).cloned() };
        self.start(capital(&what), glyph::ZIP, ask, move |app, mut o| {
            let stuck = o.password.map(|wrong| {
                // The ones before it are done. It and the ones after it go on once it is unlocked.
                let at = o.failed.pop().and_then(|f| archives.iter().position(|a| *a == f.path)).unwrap_or(0);
                (wrong && at == 0, archives[at..].to_vec())
            });
            app.made(&what, "Some archives couldn\u{2019}t be extracted", &o);
            if let Some((wrong, rest)) = stuck {
                let first = rest[0].clone();
                app.ask_password(&first, wrong, move |app| app.extract(rest.clone(), to.clone()));
            }
        });
    }

    fn chosen_archives(&mut self) -> Option<Vec<PathBuf>> {
        let p = self.here();
        // Inside an archive, extracting means getting out what is selected, or everything.
        if let Place::Archive { file, .. } = &p.place {
            return Some(vec![file.clone()]);
        }
        let all: Vec<PathBuf> = self.chosen_on_disk().into_iter().filter(|p| archive::is_archive(p)).collect();
        if all.is_empty() {
            self.toast(glyph::ZIP, "Select an archive first");
            return None;
        }
        Some(all)
    }

    pub fn extract_here(&mut self) {
        if let (Some(inner), Some(dir)) = (super::remote::Inner::of(self.here()), self.here().place.parent_folder()) {
            return self.bring_out(inner, dir, false);
        }
        if let Some(all) = self.chosen_archives() {
            self.extract(all, None);
        }
    }

    pub fn extract_to(&mut self) {
        let selected = super::remote::Inner::of(self.here());
        let Some(all) = self.chosen_archives() else { return };
        let Some(dir) = all[0].parent().map(Path::to_path_buf) else { return };
        let start = if all.len() == 1 { dir.join(archive::stem(&all[0])) } else { dir.clone() };
        let mut near: Vec<(&str, PathBuf)> = vec![("Here", dir)];
        let t = &self.tabs[self.tab];
        if let Some(Place::Folder(p)) = t.panes.get(1 - t.active.min(1)).filter(|_| t.panes.len() > 1).map(|p| p.place.clone()) {
            near.push(("Other side", p));
        }
        for (name, k) in [("Desktop", Known::Desktop), ("Downloads", Known::Downloads), ("Documents", Known::Documents)] {
            near.extend(self.world.known(k).map(|p| (name, p.to_path_buf())));
        }
        let d = Dialog::new(format!("Extract {}", things(&all)), glyph::ZIP, move |app| {
            app.f_field("Folder", "to", "C:\\\u{2026}");
            let names: Vec<&str> = near.iter().map(|n| n.0).collect();
            let near = near.clone();
            app.f_chips(&names, None, move |app, i| {
                let text = near[i].1.to_string_lossy().into_owned();
                app.form.set("to", &text);
            });
        })
        .field("to", &start.to_string_lossy())
        .wide(500.0)
        .ready(|app| matches!(Place::typed(&app.said("to"), None), Some(Place::Folder(_))))
        .ok("Extract", move |app| {
            if let Some(Place::Folder(to)) = Place::typed(&app.said("to"), None) {
                if let Some(inner) = selected.clone() {
                    return app.bring_out(inner, to, false);
                }
                app.extract(all.clone(), Some(to));
            }
        });
        self.open_dialog(d);
    }

    // Conversions

    /// Finds out what this PC can convert with, once, and then goes on.
    fn with_tools(&mut self, then: impl FnOnce(&mut App, Arc<convert::Tools>) + Send + 'static) {
        if let Some(t) = self.tools.clone() {
            return then(self, t);
        }
        self.work.run(
            || Arc::new(convert::Tools::find()),
            move |app, t| {
                app.tools = Some(t.clone());
                then(app, t);
            },
        );
    }
    /// Gets that out of the way before it is needed.
    pub fn find_tools(&mut self) {
        if self.tools.is_none() {
            self.with_tools(|_, _| {});
        }
    }

    /// Asks Windows which other new files the programs here have something for, before a menu
    /// needs it. That takes a moment, and only happens once.
    pub fn find_new_kinds(&mut self) {
        if self.new_kinds.is_some() {
            return;
        }
        self.new_kinds = Some(Vec::new());
        self.work.run(
            || {
                let ours = ["txt", "md", "docx", "xlsx", "pptx"];
                let mut all: Vec<(String, String)> = crate::sys::fresh::types().into_iter().filter(|e| !ours.contains(&e.as_str())).map(|e| (kind::type_name(kind::of(e.as_bytes()), e.as_bytes()).to_string(), e)).collect();
                all.sort();
                all
            },
            |app, all| {
                app.new_kinds = Some(all);
                // Whoever is quick has the menu open already.
                let items = app.new_items();
                if let Some(m) = &mut app.menu {
                    m.renew(crate::ui::Wid::Do(crate::cmd::Cmd::NewMenu), items);
                }
            },
        );
    }

    /// What all selected files can become, for menus. Empty until the tools are known.
    pub fn can_become(&self) -> Vec<convert::Target> {
        let (Some(t), files) = (&self.tools, self.chosen_on_disk()) else { return Vec::new() };
        convert::targets(&ends(&files).iter().map(String::as_str).collect::<Vec<_>>(), t)
    }

    /// Whether what is selected can get a smaller copy, which only pictures and videos can.
    pub fn can_shrink(&self, all: &[convert::Target]) -> bool {
        let p = self.here();
        let chosen = p.chosen();
        let is = |kind: Kind| chosen.iter().all(|&c| p.entry(c).kind == kind);
        (is(Kind::Image) || is(Kind::Video)) && smaller(all).is_some()
    }

    /// Asks what the selection should become. With `small` that is a smaller copy at first.
    pub fn convert(&mut self, small: bool) {
        let files = self.chosen_on_disk();
        if files.is_empty() {
            return self.toast(glyph::CONVERT, "Select some files first");
        }
        let p = self.here();
        if p.chosen().iter().any(|&c| p.entry(c).is_dir()) {
            return self.tell("Folders can\u{2019}t be converted", "Open the folder and select the files in it instead. That works for all of them at once.");
        }
        self.with_tools(move |app, t| app.convert_dialog(files, &t, small));
    }

    fn convert_dialog(&mut self, files: Vec<PathBuf>, tools: &convert::Tools, small: bool) {
        let exts = ends(&files);
        let all = convert::targets(&exts.iter().map(String::as_str).collect::<Vec<_>>(), tools);
        if all.is_empty() {
            let kinds: Vec<Kind> = exts.iter().map(|e| kind::of(e.as_bytes())).collect();
            let media = kinds.iter().all(|k| matches!(k, Kind::Audio | Kind::Video)) && tools.ffmpeg.is_none();
            let text = match (exts.len(), media) {
                (_, true) => "Windows can\u{2019}t convert this kind of video or sound by itself. With FFmpeg installed, Sift can. Run \u{201c}winget install Gyan.FFmpeg\u{201d} in a terminal to get it.".into(),
                (1, _) if exts[0].is_empty() => "Without an ending, nobody can say what kind of file this is.".into(),
                (1, _) => format!("There is nothing sensible to turn {} files into.", exts[0].to_uppercase()),
                _ => "These files have nothing in common that all of them could become. Try fewer at once.".to_string(),
            };
            return self.tell("No way to convert this", &text);
        }
        #[derive(Clone)]
        struct Say {
            pick: usize,
            quality: usize,
            side: usize,
            strip: bool,
            more: bool,
        }
        let small = smaller(&all).filter(|_| small);
        let first = all.iter().filter(|t| t.common).count().max(6).min(all.len());
        let pick = small.or_else(|| all.iter().position(|t| !t.again)).unwrap_or(0);
        let side = if small.is_some() { SIDES.iter().position(|s| s.0 == "1920").unwrap_or(0) } else { 0 };
        let say = Rc::new(RefCell::new(Say { pick, quality: 1, side, strip: false, more: all.len() <= first + 2 || pick >= first }));
        // Drawings and the like don't say where they come from.
        let photos = exts.iter().all(|e| kind::of(e.as_bytes()) == Kind::Image) && exts.iter().any(|e| !matches!(&**e, "svg" | "gif" | "bmp" | "ico"));
        let all: Rc<[convert::Target]> = all.into();
        let (s, list) = (say.clone(), all.clone());
        let title = match (small, files.len()) {
            (None, _) => format!("Convert {}", things(&files)),
            (_, 1) => format!("Smaller copy of {}", things(&files)),
            _ => format!("Smaller copies of {}", things(&files)),
        };
        let d = Dialog::new(title, glyph::CONVERT, move |app| {
            let now = s.borrow().clone();
            let shown = if now.more { list.len() } else { first };
            let mut names: Vec<String> = list[..shown].iter().map(|t| t.ext.to_uppercase()).collect();
            if !now.more {
                names.push("More\u{2026}".into());
            }
            let t = s.clone();
            app.f_chips(&names.iter().map(String::as_str).collect::<Vec<_>>(), Some(now.pick), move |_, i| {
                let mut t = t.borrow_mut();
                if i == shown {
                    t.more = true;
                } else {
                    t.pick = i;
                }
            });
            let to = &list[now.pick];
            let c = app.ui.t.text3;
            let about = match to.with {
                _ if to.again => format!("{} again, but smaller", to.label),
                Some(w) => format!("{}, made with {w}", to.label),
                None => to.label.to_string(),
            };
            let r = app.form.take(22.0);
            app.ui.small(&about, r, c);
            app.f_gap(6.0);
            let picture = kind::of(to.ext.as_bytes()) == Kind::Image;
            if to.has_quality {
                let t = s.clone();
                app.f_choice("Quality", "", &["Smaller file", "Balanced", "Best"], now.quality, move |_, i| t.borrow_mut().quality = i);
            }
            if picture && to.ext != "svg" && to.ext != "ico" || kind::of(to.ext.as_bytes()) == Kind::Video {
                let t = s.clone();
                app.f_choice("Longest side", "", &SIDES.map(|s| s.0), now.side, move |_, i| t.borrow_mut().side = i);
            }
            if photos && picture {
                let t = s.clone();
                app.f_check("Leave out the place and the camera", now.strip, move |_| {
                    let mut t = t.borrow_mut();
                    t.strip = !t.strip;
                });
            }
            app.f_gap(4.0);
            let r = app.form.take(20.0);
            app.ui.small("The original stays as it is.", r, c);
        })
        .wide(520.0)
        .start(pick as u16)
        .ok(if small.is_some() { "Create" } else { "Convert" }, move |app| {
            let now = say.borrow().clone();
            app.convert_to(files.clone(), all[now.pick].ext, now.quality as u8, SIDES[now.side].1, now.strip);
        });
        self.open_dialog(d);
    }

    /// With the usual settings, straight from a menu.
    pub fn convert_now(&mut self, ext: &str) {
        let files = self.chosen_on_disk();
        self.convert_to(files, ext, 1, None, false);
    }
    fn convert_to(&mut self, from: Vec<PathBuf>, ext: &str, quality: u8, max_side: Option<u32>, strip: bool) {
        if from.is_empty() {
            return;
        }
        let again = from.iter().all(|f| convert::is_already(f, ext));
        let what = if again { format!("making a smaller copy of {}", things(&from)) } else { format!("converting {} to {}", things(&from), ext.to_uppercase()) };
        self.start(capital(&what), glyph::CONVERT, Ask::Convert { from, ext: ext.into(), to: None, quality, max_side, strip }, move |app, o| {
            app.made(&what, "Some files couldn\u{2019}t be converted", &o);
            if again && !strip && !o.done.is_empty() {
                app.say_smaller(o.done);
            }
        });
    }

    /// Tells how much room copies take up compared to what they are of.
    fn say_smaller(&mut self, made: Vec<(PathBuf, PathBuf)>) {
        let size = |p: &PathBuf| std::fs::metadata(p).map_or(0, |m| m.len());
        self.work.run(
            move || (made.iter().map(|m| size(&m.0)).sum::<u64>(), made.iter().map(|m| size(&m.1)).sum::<u64>()),
            |app, (old, new)| {
                let text = if new < old { format!("{} instead of {}", fmt::size(new), fmt::size(old)) } else { "This is as small as it gets".into() };
                app.toast(glyph::CHECK, text);
            },
        );
    }

    /// One PDF or animation out of several files, in the order they are listed.
    pub fn combine(&mut self, gif: bool) {
        let from = self.chosen_on_disk();
        let Some(dir) = from.first().and_then(|f| f.parent()).map(Path::to_path_buf) else { return };
        if from.len() < 2 {
            return self.toast(glyph::STACK, "Select at least two files first");
        }
        const SPEEDS: [(&str, u32); 4] = [("Slow", 1000), ("Normal", 500), ("Fast", 200), ("Film", 80)];
        let speed = Rc::new(RefCell::new(1usize));
        let s = speed.clone();
        let order = match &from[..] {
            [first, .., last] if from.len() > 4 => format!("All {} in the order they are listed, from \u{201c}{}\u{201d} to \u{201c}{}\u{201d}.", from.len(), name_of(first), name_of(last)),
            few => format!("In the order they are listed: {}", few.iter().map(|p| name_of(p)).collect::<Vec<_>>().join(", ")),
        };
        let d = Dialog::new(if gif { "Make an animated GIF" } else { "Combine into one PDF" }, if gif { glyph::PICTURE } else { glyph::DOCUMENT }, move |app| {
            app.f_field("Name", "name", "");
            if gif {
                let t = s.clone();
                app.f_choice("Speed", "", &SPEEDS.map(|s| s.0), *s.borrow(), move |_, i| *t.borrow_mut() = i);
            }
            app.f_gap(4.0);
            app.f_note(&order);
        })
        .field("name", if gif { "Animation" } else { "Combined" })
        .ready(|app| fileops::name_problem(app.said("name").trim()).is_none())
        .ok(if gif { "Create" } else { "Combine" }, move |app| {
            let to = dir.join(format!("{}.{}", app.said("name").trim(), if gif { "gif" } else { "pdf" }));
            let what = format!("combining {}", things(&from));
            let ask = Ask::Combine { from: from.clone(), to, frame_ms: gif.then(|| SPEEDS[*speed.borrow()].1) };
            app.start(capital(&what), glyph::STACK, ask, move |app, o| {
                app.made(&what, "These couldn\u{2019}t be combined", &o);
            });
        });
        self.open_dialog(d);
    }

    pub fn rotate(&mut self, left: bool) {
        let files: Vec<PathBuf> = {
            let p = self.here();
            if !p.on_disk() { Vec::new() } else { p.chosen().into_iter().filter(|&c| p.entry(c).kind == Kind::Image).map(|c| p.path(c)).collect() }
        };
        if files.is_empty() {
            return self.toast(glyph::ROTATE, "Select some pictures first");
        }
        let turns = if left { 3 } else { 1 };
        self.start(format!("Rotating {}", things(&files)), glyph::ROTATE, Ask::Rotate { files, turns }, move |app, o| {
            app.say_failures("Some pictures couldn\u{2019}t be rotated", &o);
            let files: Vec<PathBuf> = o.done.into_iter().map(|d| d.1).collect();
            if !files.is_empty() {
                let (what, change) = (things(&files), Change::Turned(files, turns));
                app.touch(&change.dirs());
                app.did(format!("rotating {what}"), change);
                app.offer_undo(glyph::ROTATE, format!("Rotated {what}"));
            }
        });
    }

    /// Selected files that a sync program looks after, and whether all of them always stay here.
    pub fn synced_choice(&self) -> (Vec<PathBuf>, bool) {
        let p = self.here();
        if !p.on_disk() || self.world.synced.is_empty() {
            return Default::default();
        }
        let marked = |e: &Entry| e.attrs & (PINNED | UNPINNED | CLOUD_ONLY) != 0;
        let ours = |c: usize| self.world.synced.iter().any(|s| (s.partly || marked(p.entry(c))) && p.path(c).starts_with(&s.path) && p.path(c) != s.path);
        let all: Vec<usize> = p.chosen().into_iter().filter(|&c| !p.entry(c).link && ours(c)).collect();
        let kept = !all.is_empty() && all.iter().all(|&c| p.entry(c).attrs & PINNED != 0);
        (all.into_iter().map(|c| p.path(c)).collect(), kept)
    }

    /// Keeps files of OneDrive and the like on this PC for good, or only in the cloud.
    pub fn keep_synced(&mut self, here: bool) {
        let (files, kept) = self.synced_choice();
        if files.is_empty() {
            return self.toast(glyph::CLOUD, "Select files in OneDrive or another synced folder first");
        }
        let dirs: Vec<PathBuf> = files.iter().filter_map(|p| p.parent().map(Path::to_path_buf)).collect();
        let (names, wish) = (things(&files), if here && kept { None } else { Some(here) });
        let title = if here { format!("Keeping {names} on this PC") } else { format!("Freeing up space from {names}") };
        let said = match wish {
            Some(true) => format!("Always on this PC: {names}"),
            Some(false) => format!("Only in the cloud until opened: {names}"),
            None => format!("Up to the sync program again: {names}"),
        };
        self.start(title, glyph::CLOUD, Ask::Keep { files, here: wish }, move |app, o| {
            app.say_failures("That didn\u{2019}t work for some files", &o);
            if o.files > 0 {
                app.toast(glyph::CLOUD, said);
            }
            app.touch(&dirs);
        });
    }

    pub fn wallpaper(&mut self) {
        let Some(p) = self.chosen_on_disk().into_iter().next() else { return };
        self.shell(Ask::Wallpaper(p), |app, o| {
            app.say_failures("That picture couldn\u{2019}t be used", &o);
            if o.failed.is_empty() {
                app.toast(glyph::DESKTOP, "That is your desktop background now");
            }
        });
    }

    // Checksums

    pub fn checksums(&mut self) {
        let p = self.here();
        let files: Vec<PathBuf> = if p.on_disk() { p.chosen().into_iter().filter(|&c| !p.entry(c).is_dir()).map(|c| p.path(c)).collect() } else { Vec::new() };
        if files.is_empty() {
            return self.toast(glyph::HASH, "Select some files first");
        }
        self.start(format!("Working out checksums of {}", things(&files)), glyph::HASH, Ask::Hash(files), |app, o| {
            app.say_failures("Some files couldn\u{2019}t be read", &o);
            if !o.sums.is_empty() && !o.stopped {
                app.sums_dialog(o.sums);
            }
        });
    }

    fn sums_dialog(&mut self, sums: Vec<Sum>) {
        let mut files: Vec<PathBuf> = sums.iter().map(|s| s.0.clone()).collect();
        files.dedup();
        let many = files.len() > 1;
        // One file shows every kind. For more, SHA-256 is the one people compare.
        let shown: Vec<Sum> = sums.iter().filter(|s| !many || s.1 == "SHA-256").cloned().collect();
        let list = shown.iter().map(|(p, k, v)| if many { format!("{v}  {}", name_of(p)) } else { format!("{k}  {v}") }).collect::<Vec<_>>().join("\r\n");
        let title = if many { format!("Checksums of {} files", files.len()) } else { format!("Checksums of \u{201c}{}\u{201d}", name_of(&files[0])) };
        let d = Dialog::new(title, glyph::HASH, move |app| {
            for (p, k, v) in &shown {
                let label = if many { name_of(p) } else { k.clone() };
                let mut r = app.form.take(46.0);
                let b = r.cut_right(34.0).center(30.0, 30.0);
                let value = v.clone();
                let id = app.on(move |app| app.copy_said(&value, "the checksum"));
                app.ui.icon_button(id, b, glyph::COPY, 13.0, "Copy", true, false);
                let (c1, c3, mono) = (app.ui.t.text, app.ui.t.text3, app.ui.f.mono);
                app.ui.small(&label, gfx::Rect::new(r.x, r.y + 2.0, r.w, 16.0), c3);
                // Long ones are cut in the middle, where nobody compares them by eye anyway.
                app.ui.c.text_keep_end(v, 12, gfx::Rect::new(r.x, r.y + 19.0, r.w - 8.0, 18.0), mono, c1);
            }
            app.f_gap(10.0);
            app.f_field("Paste the one you were given to compare it", "check", "");
            let found = verdict(&app.said("check"), &sums);
            if found != Verdict::Nothing {
                let (ch, tint, text) = match found {
                    Verdict::Same(i) if many => (glyph::CHECK, app.ui.t.good, format!("Matches the {} of {}", sums[i].1, name_of(&sums[i].0))),
                    Verdict::Same(i) => (glyph::CHECK, app.ui.t.good, format!("It matches: same {}", sums[i].1)),
                    Verdict::SoFar => (glyph::MORE, app.ui.t.text2, "The same so far, but this isn\u{2019}t all of it.".to_string()),
                    _ if many => (glyph::WARNING, app.ui.t.bad, "It doesn\u{2019}t match any of these files.".to_string()),
                    _ => (glyph::WARNING, app.ui.t.bad, "It doesn\u{2019}t match. The file was changed or damaged, or is another one.".to_string()),
                };
                let mut r = app.form.take(24.0);
                let icon = r.cut_left(24.0);
                app.ui.c.icon(ch, icon.center(18.0, 18.0), 14.0, tint);
                app.ui.text(&text, r, tint);
            }
        })
        .wide(560.0)
        .field("check", "")
        .ok("Copy all", move |app| app.copy_said(&list, "the checksums"))
        .cancel_says("Close");
        self.open_dialog(d);
    }

    // Locked files

    /// Shows which programs have these open, and offers to close them.
    pub fn who_uses(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        self.work.slow(move |tx| {
            let found = locks::who(&paths);
            tx.send(move |app| app.show_users(paths, found));
        });
    }

    fn show_users(&mut self, paths: Vec<PathBuf>, found: Vec<User>) {
        let what = things(&paths);
        if found.is_empty() {
            return self.toast(glyph::CHECK, format!("No program has {what} open"));
        }
        let title = if found.len() == 1 { "One program is using this".to_string() } else { format!("{} programs are using this", found.len()) };
        let d = Dialog::new(title, glyph::LOCK, move |app| {
            app.f_note(&format!("{} can\u{2019}t be moved, renamed or deleted while a program has it open.", capital(&what)));
            app.f_gap(8.0);
            for u in &found {
                let note = if u.system { "Part of Windows. Restarting the PC frees the file.".to_string() } else { format!("Has \u{201c}{}\u{201d} open", name_of(&u.file)) };
                if u.system {
                    app.f_fact(&u.name, &note, None);
                    continue;
                }
                let (who, paths) = (u.clone(), paths.clone());
                app.f_button(&u.name, &note, "Close it", Button::Plain, move |app| app.close_user(who.clone(), paths.clone(), false));
            }
        })
        .wide(500.0)
        .cancel_says("Done");
        self.open_dialog(d);
    }

    fn close_user(&mut self, who: User, paths: Vec<PathBuf>, force: bool) {
        self.close_dialog();
        let name = who.name.clone();
        self.toast(glyph::LOCK, format!("Closing {name}\u{2026}"));
        self.work.slow(move |tx| {
            let gone = if force { locks::end(&who) } else { locks::close(&who) };
            let left = if gone { locks::who(&paths) } else { Vec::new() };
            tx.send(move |app| {
                if !gone && !force {
                    let text = format!("{name} is still open. It may be asking whether to save something, so look at its window first. Ending it loses whatever isn\u{2019}t saved.");
                    return app.confirm(&format!("{name} didn\u{2019}t close"), &text, "End it", move |app| app.close_user(who.clone(), paths.clone(), true));
                }
                if !gone {
                    return app.warn(format!("{name} can\u{2019}t be ended from here. It may be running as administrator."));
                }
                if left.is_empty() {
                    return app.toast(glyph::CHECK, format!("{} is free now", capital(&things(&paths))));
                }
                app.show_users(paths, left);
            });
        });
    }

    // The Recycle Bin

    fn chosen_binned(&self) -> Vec<Binned> {
        let p = self.here();
        p.chosen().into_iter().filter_map(|c| p.bin.get(p.row(c)).cloned()).collect()
    }

    /// Puts deleted things back where they were.
    pub fn restore(&mut self) {
        let items = self.chosen_binned();
        if items.is_empty() {
            return;
        }
        let what = format!("restoring {}", things(&items.iter().map(|b| b.original.clone()).collect::<Vec<_>>()));
        self.start(capital(&what), glyph::UNDO, Ask::Restore(items), move |app, o| {
            app.touch(&[]);
            app.made(&what, "Some of it couldn\u{2019}t be restored", &o);
        });
    }

    fn purge(&mut self, items: Vec<Binned>, title: &str) {
        self.start(title, glyph::DELETE, Ask::Purge(items), |app, o| {
            app.touch(&[]);
            app.say_failures("Some of it couldn\u{2019}t be deleted", &o);
        });
    }
    pub fn purge_chosen(&mut self) {
        let items = self.chosen_binned();
        if items.is_empty() {
            return;
        }
        let n = things(&items.iter().map(|b| b.original.clone()).collect::<Vec<_>>());
        self.confirm("Delete for good?", &format!("{} can\u{2019}t be brought back afterwards.", capital(&n)), "Delete for good", move |app| app.purge(items.clone(), &format!("Deleting {n}")));
    }
    pub fn empty_bin(&mut self) {
        self.work.run(fileops::bin::list, |app, all| {
            if all.is_empty() {
                return app.toast(glyph::DELETE, "The Recycle Bin is already empty");
            }
            let size: u64 = all.iter().map(|b| b.size).sum();
            let text = format!("{} will be deleted for good, which frees {}.", capital(&fmt::plural(all.len() as u64, "item", "items")), fmt::size(size));
            app.confirm_next("Empty the Recycle Bin?", &text, "Empty it", move |app| app.purge(all.clone(), "Emptying the Recycle Bin"));
        });
    }

    // Small things

    /// Colours for the icons of the selected folders.
    pub fn color_menu(&mut self) {
        if self.folders_or_here().is_empty() {
            return;
        }
        let items = vec![Item::heading("Folder colour"), super::menu::folder_colors()];
        self.menu_by_cursor(items);
    }

    pub fn ask_workspace(&mut self) {
        let name = self.names().title(&self.here().place);
        self.prompt("Save tabs as a workspace", glyph::SAVE, "Name", &name, "Save", |app, name| {
            app.save_workspace(name.clone());
            app.toast(glyph::SAVE, format!("Saved \u{201c}{name}\u{201d}. It is in the sidebar."));
        });
    }

    /// Keeps a search in the sidebar, where it is always up to date.
    pub fn ask_search(&mut self) {
        let p = self.here();
        let (text, within) = match &p.place {
            Place::Search { text, within } => (text.clone(), within.clone()),
            other if !p.filter.text.trim().is_empty() => (p.filter.text.trim().to_string(), other.folder().map(Path::to_path_buf)),
            _ => return self.toast(glyph::SEARCH, "Search for something first"),
        };
        let name = capital(&self.names().title(&Place::Search { text: text.clone(), within: within.clone() }).replace(['\u{201c}', '\u{201d}'], ""));
        self.prompt("Save this search", glyph::SAVE, "Name", &name, "Save", move |app, name| {
            app.cfg.searches.retain(|s| s.name != name);
            app.cfg.searches.push(SavedSearch { name, text: text.clone(), within: within.clone() });
            app.changed();
        });
    }

    pub fn save_workspace(&mut self, name: String) {
        self.remember_tabs();
        self.cfg.workspaces.retain(|w| w.name != name);
        self.cfg.workspaces.push(Workspace { name, tabs: self.cfg.tabs.clone() });
        self.changed();
    }

    /// Saves what the window shows as a picture.
    pub fn picture_of_window(&mut self) {
        let b = gfx::Screen::snapshot(&mut self.ui.c);
        let dir = if self.headless { None } else { self.world.known(Known::Pictures).map(Path::to_path_buf) };
        let Some(dir) = dir else { return };
        self.work.run(
            move || {
                let p = fileops::free_name(&dir.join("Sift.png"));
                crate::sys::png::encode(b.w, b.h, &b.px).and_then(|d| save_picture(&p, &d)).map(|_| p)
            },
            |app, r| match r {
                Ok(p) => app.toast_with(glyph::PICTURE, format!("Saved as {}", name_of(&p)), "Show", move |app| app.reveal(&p)),
                Err(e) => app.warn(fileops::Error::from(e).to_string()),
            },
        );
    }
}

/// The different endings files have, in the way the converter wants them.
fn ends(files: &[PathBuf]) -> Vec<String> {
    let mut v: Vec<String> = files.iter().map(|f| f.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()).collect();
    v.sort();
    v.dedup();
    v
}

impl Place {
    /// The folder an archive is in.
    fn parent_folder(&self) -> Option<PathBuf> {
        match self {
            Place::Archive { file, .. } => file.parent().map(Path::to_path_buf),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::stage::Stage;
    use super::*;
    use crate::cmd::Cmd;
    use crate::sys::drives::Synced;

    #[test]
    fn extract_destination() {
        let mut s = Stage::new("extract-destination", &["a.zip"]);
        s.0.here_mut().pick_all();
        s.0.extract_to();
        s.0.form.set("to", &Place::Home.to_text());
        assert!(!s.0.dialogs.last().unwrap().is_ready(&s.0));
    }

    #[test]
    fn skipped_links() {
        assert!(packed_all(&Outcome::default()));
        assert!(!packed_all(&Outcome { skipped: 1, ..Default::default() }));
    }

    #[test]
    fn picture_race() {
        let s = Stage::new("picture-race", &[]);
        let p = fileops::free_name(&s.1.join("Sift.png"));
        std::fs::write(&p, "mine").unwrap();
        assert!(save_picture(&p, b"picture").is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"mine");
    }

    #[test]
    fn checksums_as_people_copy_them() {
        let sum = |k: &str, v: &str| (PathBuf::from("a.iso"), k.to_string(), v.to_string());
        let (crc, md5, sha) = ("352441c2", "900150983cd24fb0d6963f7d28e17f72", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let sums = [sum("CRC-32", crc), sum("MD5", md5), sum("SHA-256", sha)];
        let v = |s: &str| verdict(s, &sums);
        for s in [sha.to_string(), sha.to_uppercase(), format!("SHA256: {sha}"), format!("sha256:{sha}"), format!("{sha} *a file.iso"), format!("SHA256 (a.iso) = {sha}"), format!("  {}\r\n", sha.as_bytes().chunks(2).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join(" "))] {
            assert_eq!(v(&s), Verdict::Same(2), "{s}");
        }
        assert_eq!((v(md5), v(crc), v("CRC32 352441C2"), v("0x352441c2")), (Verdict::Same(1), Verdict::Same(0), Verdict::Same(0), Verdict::Same(0)));
        assert_eq!((v(""), v("SHA256:"), v("ba7816b")), (Verdict::Nothing, Verdict::Nothing, Verdict::Nothing));
        assert_eq!((v(&sha[..20]), v(&sha[1..]), v(&md5.replace('9', "8"))), (Verdict::SoFar, Verdict::Other, Verdict::Other));
    }

    #[test]
    fn endings_are_counted_once() {
        let f = |s: &str| PathBuf::from(s);
        assert_eq!(ends(&[f("a.JPG"), f("b.jpg"), f("c.png"), f("d")]), ["", "jpg", "png"]);
    }

    /// The names that can be seen, with a star on those that are selected.
    fn shown(s: &Stage) -> Vec<String> {
        let p = s.0.here();
        (0..p.len()).map(|i| format!("{}{}", if p.is_picked(i) { "*" } else { "" }, p.name_at(i).to_string_lossy())).collect()
    }

    #[test]
    fn archives_from_start_to_end() {
        for ext in ["zip", "7z", "tar.gz"] {
            let mut s = Stage::new(&format!("packing-{ext}"), &["Work\\a é.txt", "Work\\deep\\b.txt", "other.txt"]);
            let file = s.1.join(format!("Work.{ext}"));
            s.0.pack(vec![s.1.join("Work")], file.clone(), 2, None, false);
            s.settle();
            assert_eq!(shown(&s), ["Work", "other.txt", &format!("*Work.{ext}")], "{ext}");
            // Something new is shown and selected, even if it isn't what was looked for before.
            s.0.here_mut().filter.set(ext);
            let cfg = s.0.cfg.clone();
            s.0.here_mut().set_filter(&cfg);
            assert_eq!(s.0.here().len(), 1);
            s.0.extract(vec![file.clone()], None);
            s.settle();
            assert_eq!(shown(&s), ["Work", "*Work (2)", "other.txt", &format!("Work.{ext}")], "{ext}");
            assert_eq!(std::fs::read_to_string(s.1.join("Work (2)\\deep\\b.txt")).unwrap(), "Work\\deep\\b.txt");
            // Looking into it, and taking one of the files out.
            s.0.go(Place::Archive { file: file.clone(), inner: "Work".into() });
            s.settle();
            assert_eq!(shown(&s), ["deep", "a é.txt"], "{ext}");
            s.0.here_mut().pick_only(1);
            s.0.extract_here();
            s.settle();
            assert_eq!(std::fs::read_to_string(s.1.join("a é.txt")).unwrap(), "Work\\a é.txt");
            // One that is broken says so.
            std::fs::write(&file, "nothing of that kind").unwrap();
            s.0.go(Place::Folder(s.1.clone()));
            s.settle();
            s.0.go(Place::Archive { file: file.clone(), inner: String::new() });
            s.settle();
            assert!(matches!(&s.0.here().state, super::super::pane::State::Failed { text, .. } if text.contains("damaged")), "{ext}");
        }
    }

    #[test]
    fn concurrent_zip_edits() {
        let mut s = Stage::new("concurrent-zip", &["first", "second"]);
        let zip = s.1.join("work.zip");
        s.0.pack(vec![s.1.join("first")], zip.clone(), 2, None, false);
        s.settle();
        for i in 0..8 {
            s.0.change_zip("Create".into(), zip.clone(), archive::Change::NewFolder(format!("dir{i}")), vec![], |_| {});
        }
        s.0.add_to_zip(zip.clone(), String::new(), vec![s.1.join("second")]);
        s.until(|a| a.jobs.is_empty());
        s.0.go(Place::Archive { file: zip, inner: String::new() });
        s.settle();
        assert_eq!(shown(&s).len(), 10, "{:?}", shown(&s));
    }
    #[test]
    fn undo_zip_folder_with_new_files() {
        let mut s = Stage::new("zip-folder-changed", &["first", "later"]);
        let zip = s.1.join("work.zip");
        s.0.pack(vec![s.1.join("first")], zip.clone(), 2, None, false);
        s.settle();
        s.0.go(Place::Archive { file: zip.clone(), inner: String::new() });
        s.settle();
        s.0.run(Cmd::NewFolder);
        s.0.accept_dialog();
        s.settle();
        assert!(shown(&s).contains(&"*New folder".to_string()));
        // Another window put something in that folder.
        let ctl = archive::Control { cancel: &Default::default(), progress: &|_, _, _| {} };
        archive::add_to_zip(&zip, "New folder", &[s.1.join("later")], archive::Conflict::KeepBoth, &ctl).unwrap();
        s.0.undo();
        s.settle();
        assert!(archive::list(&zip, &ctl).unwrap().iter().any(|e| e.path == "New folder/later"));
        assert!(!s.0.dialogs.is_empty());
    }
    #[test]
    fn undo_two_zip_folders() {
        let mut s = Stage::new("zip-two-folders", &["first"]);
        let zip = s.1.join("work.zip");
        s.0.pack(vec![s.1.join("first")], zip.clone(), 2, None, false);
        s.settle();
        s.0.go(Place::Archive { file: zip.clone(), inner: String::new() });
        s.settle();
        for name in ["One", "Two"] {
            s.0.run(Cmd::NewFolder);
            s.0.form.set("text", name);
            s.0.accept_dialog();
            s.settle();
        }
        assert_eq!(shown(&s), ["One", "*Two", "first"]);
        // What the second one changed is nothing that anybody has to be asked about.
        for left in [vec!["One", "first"], vec!["first"]] {
            s.0.undo();
            s.settle();
            assert!(s.0.dialogs.is_empty());
            assert_eq!(shown(&s), left);
        }
    }
    #[test]
    fn old_rotation_notice() {
        let mut s = Stage::new("old-rotation", &["old"]);
        let file = s.1.join("photo.png");
        std::fs::write(&file, crate::sys::png::encode(3, 2, &[0xff00ff00; 6]).unwrap()).unwrap();
        s.0.reload(s.0.here().id);
        s.settle();
        s.0.here_mut().pick_only(1);
        s.0.run(Cmd::RotateRight);
        s.until(|a| !a.undo.is_empty());
        let notice = s.0.toasts.iter().find(|t| t.is_undo()).unwrap().id;
        let (a, b) = (s.1.join("old"), s.1.join("new"));
        std::fs::rename(&a, &b).unwrap();
        s.0.did("renaming", Change::Renamed(vec![(a, b.clone())]));
        s.0.toast_action(notice);
        s.until(|a| a.undo.len() == 1 && a.redo.len() == 1);
        s.settle();
        // Only the picture was turned back.
        assert!(b.is_file());
        assert_eq!(std::fs::read(&file).unwrap()[16..24], [0, 0, 0, 3, 0, 0, 0, 2]);
        s.0.undo();
        s.settle();
        assert!(s.1.join("old").is_file());
    }
    #[test]
    fn working_inside_a_zip() {
        let mut s = Stage::new("inside-zip", &["Work\\a.txt", "Work\\b.txt", "Work\\deep\\c.txt", "new.txt", "Set\\1.txt", "Set\\2.txt"]);
        let zip = s.1.join("Work.zip");
        s.0.pack(vec![s.1.join("Work")], zip.clone(), 2, None, false);
        s.settle();
        s.0.go(Place::Archive { file: zip.clone(), inner: "Work".into() });
        s.settle();
        assert_eq!(shown(&s), ["deep", "a.txt", "b.txt"]);
        // Another name, typed into the list as in any other folder.
        s.0.here_mut().pick_only(1);
        s.0.run(Cmd::Rename);
        "first".chars().for_each(|c| s.0.typed(c));
        s.0.finish_rename(true);
        assert_eq!(shown(&s)[1], "*first.txt", "it shows at once");
        s.settle();
        assert_eq!(shown(&s), ["deep", "b.txt", "*first.txt"]);
        // Adding selects what is new, and that can be undone. So can the name.
        s.0.add_to_zip(zip.clone(), "Work".into(), vec![s.1.join("new.txt"), s.1.join("Set")]);
        s.settle();
        assert_eq!(shown(&s), ["deep", "*Set", "b.txt", "first.txt", "*new.txt"]);
        s.0.undo();
        s.settle();
        assert_eq!(shown(&s), ["deep", "b.txt", "first.txt"]);
        s.0.undo();
        s.settle();
        assert_eq!(shown(&s), ["deep", "*a.txt", "b.txt"]);
        s.0.redo();
        s.settle();
        assert_eq!(shown(&s), ["deep", "b.txt", "*first.txt"]);
        // Many names at once.
        s.0.here_mut().pick_all();
        s.0.run(Cmd::BulkRename);
        s.settle();
        s.write(super::super::renaming::FIND, "t");
        s.write(super::super::renaming::WITH, "_");
        s.settle();
        s.0.accept_dialog();
        s.settle();
        assert_eq!(shown(&s), ["deep", "b.txt", "*firs_.txt"]);
        // A name that is taken stays as it was.
        s.0.here_mut().pick_only(1);
        s.0.run(Cmd::Rename);
        "firs_".chars().for_each(|c| s.0.typed(c));
        assert!(s.0.rename.as_ref().unwrap().problem.is_some());
        s.0.finish_rename(true);
        s.settle();
        assert_eq!(shown(&s)[1], "*b.txt");
        // A list that shows a folder goes on doing that when it gets another name.
        s.0.go(Place::Archive { file: zip.clone(), inner: "Work/deep".into() });
        s.settle();
        s.0.rename_inside(zip.clone(), "", vec![("Work".into(), "Play".into())]);
        s.settle();
        assert_eq!(shown(&s), ["c.txt"]);
        s.0.go(Place::Archive { file: zip.clone(), inner: "Play".into() });
        s.settle();
        s.0.run(Cmd::NewFolder);
        s.settle();
        s.0.accept_dialog();
        s.settle();
        assert_eq!(shown(&s), ["deep", "*New folder", "b.txt", "firs_.txt"]);
        // Deleting is for good, so it is asked first.
        s.0.here_mut().pick_only(0);
        s.0.run(Cmd::Delete);
        s.settle();
        assert_eq!(shown(&s).len(), 4);
        s.0.accept_dialog();
        s.settle();
        assert_eq!(shown(&s), ["New folder", "b.txt", "firs_.txt"]);
        s.0.extract(vec![zip.clone()], None);
        s.settle();
        assert_eq!(std::fs::read_to_string(s.1.join("Play\\firs_.txt")).unwrap(), "Work\\a.txt");
        // Other archives can only be read.
        s.0.go(Place::Folder(s.1.clone()));
        s.settle();
        s.0.pack(vec![s.1.join("Set")], s.1.join("Set.7z"), 2, None, false);
        s.settle();
        s.0.go(Place::Archive { file: s.1.join("Set.7z"), inner: "Set".into() });
        s.settle();
        s.0.here_mut().pick_all();
        for cmd in [Cmd::Delete, Cmd::Rename, Cmd::NewFolder] {
            s.0.toasts.clear();
            s.0.run(cmd);
            s.settle();
            assert!(s.0.dialogs.is_empty() && s.0.rename.is_none() && shown(&s) == ["*1.txt", "*2.txt"], "{cmd:?}");
            assert_eq!(s.0.toasts.len(), 1, "{cmd:?}");
        }
    }

    #[test]
    fn smaller_copies_and_turning() {
        let mut s = Stage::new("smaller", &["Notes.txt"]);
        let file = s.1.join("a photo.png");
        let px: Vec<u32> = (0..300 * 200).map(|i| if i % 300 < 150 { 0xffff_0000 } else { 0xff00_00ff }).collect();
        std::fs::write(&file, crate::sys::png::encode(300, 200, &px).unwrap()).unwrap();
        s.0.reload(s.0.here().id);
        s.settle();
        assert_eq!(shown(&s), ["a photo.png", "Notes.txt"]);
        s.0.here_mut().pick_only(0);
        s.0.run(Cmd::Shrink);
        s.until(|a| !a.dialogs.is_empty());
        assert!(s.0.dialogs[0].title.starts_with("Smaller copy of"));
        s.0.close_dialog();
        s.0.convert_to(vec![file.clone()], "png", 1, Some(1280), false);
        s.until(|a| a.jobs.is_empty() && a.toasts.iter().any(|t| t.text().contains("as small as it gets")));
        s.until(|a| a.here().len() == 3);
        assert_eq!(shown(&s), ["*a photo - copy.png", "a photo.png", "Notes.txt"]);
        // Together with others, one that is right already is left alone.
        s.0.convert_to(vec![file.clone(), s.1.join("Notes.txt")], "png", 1, None, false);
        s.settle();
        assert_eq!(s.0.here().len(), 3);
        // Turning and back.
        let size = |p: &Path| convert::look(p, 999, 999, 0).map(|l| (l.w, l.h)).unwrap();
        for n in [1, 2] {
            s.0.here_mut().pick_only(1);
            s.0.run(Cmd::RotateRight);
            s.until(|a| a.undo.len() == 1 + n);
            s.settle();
        }
        assert_eq!(size(&file), (300, 200));
        s.0.undo();
        s.until(|a| a.redo.len() == 1);
        s.settle();
        assert_eq!(size(&file), (200, 300));
        s.0.undo();
        s.until(|a| a.redo.len() == 2);
        assert_eq!(size(&file), (300, 200));
        assert!(!s.0.toasts.iter().any(|t| t.text().contains("left alone")));
    }

    #[test]
    fn only_synced_files_can_leave() {
        let mut s = Stage::new("synced", &["OneDrive\\a.txt", "b.txt"]);
        let offered = |s: &Stage| s.0.file_items().iter().any(|i| i.label == "Free up space");
        s.settle();
        s.0.world.synced = vec![Synced { name: "OneDrive".into(), path: s.1.join("OneDrive"), partly: true }];
        s.0.here_mut().pick_all();
        // The folder of the sync program itself stays as it is.
        assert!(!offered(&s) && s.0.synced_choice().0.is_empty());
        s.0.go(Place::Folder(s.1.join("OneDrive")));
        s.settle();
        s.0.here_mut().pick_all();
        assert!(offered(&s));
        // It only looks like one. Windows knows better and says so.
        s.0.run(Cmd::FreeUp);
        s.settle();
        assert!(s.0.toasts.iter().any(|t| t.text().contains("No sync program")), "{:?}", s.0.toasts.iter().map(|t| t.text().to_string()).collect::<Vec<_>>());
    }
}
