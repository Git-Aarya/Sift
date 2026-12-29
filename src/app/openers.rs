//! Which program opens which files. Windows has an answer for each of them, and this is for wanting
//! another one: for all pictures, or only for those from Photoshop.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gfx::{FxMap, FxSet, Rect};

use super::menu::Item;
use super::App;
use crate::config::Opener;
use crate::helper::{Ask, Handler, Role, Tell};
use crate::sys::kind::{self, Kind};
use crate::ui::{glyph, Button, Wid};

/// Files that are for the same thing, and the formats they come in.
pub struct Family {
    /// What it goes by in the settings.
    key: &'static str,
    kind: Kind,
    title: &'static str,
    /// The name of a format and its endings, the usual one first. That one stands for all of them.
    formats: &'static [(&'static str, &'static [&'static str])],
}

const fn family(key: &'static str, kind: Kind, title: &'static str, formats: &'static [(&'static str, &'static [&'static str])]) -> Family {
    Family { key, kind, title, formats }
}

/// The ones people open every day, and then the others.
static FAMILIES: [&[Family]; 2] = [
    &[
        family(
            "image",
            Kind::Image,
            "Photos and pictures",
            &[
                ("JPEG", &["jpg", "jpeg", "jpe", "jfif"]),
                ("PNG", &["png"]),
                ("HEIC", &["heic", "heif"]),
                ("WebP", &["webp"]),
                ("AVIF", &["avif"]),
                ("GIF", &["gif"]),
                ("BMP", &["bmp"]),
                ("TIFF", &["tif", "tiff"]),
                ("SVG drawings", &["svg"]),
                ("RAW from cameras", &["dng", "raw", "cr2", "cr3", "nef", "arw", "orf", "rw2", "raf"]),
                ("Icons", &["ico", "cur", "icns"]),
                ("Photoshop", &["psd", "psb"]),
                ("Illustrator", &["ai", "eps"]),
                ("InDesign", &["indd"]),
                ("GIMP", &["xcf"]),
                ("Krita", &["kra"]),
            ],
        ),
        family(
            "video",
            Kind::Video,
            "Videos",
            &[
                ("MP4", &["mp4", "m4v"]),
                ("MOV", &["mov"]),
                ("MKV", &["mkv"]),
                ("WebM", &["webm"]),
                ("AVI", &["avi"]),
                ("WMV", &["wmv"]),
                ("MPEG", &["mpg", "mpeg", "vob"]),
                ("AVCHD", &["mts", "m2ts"]),
                ("Flash video", &["flv"]),
                ("3GP", &["3gp"]),
                ("Premiere", &["prproj"]),
                ("After Effects", &["aep"]),
            ],
        ),
        family(
            "audio",
            Kind::Audio,
            "Music and sound",
            &[
                ("MP3", &["mp3"]),
                ("AAC", &["m4a", "aac"]),
                ("FLAC", &["flac"]),
                ("WAV", &["wav"]),
                ("Ogg and Opus", &["ogg", "opus"]),
                ("WMA", &["wma"]),
                ("AIFF", &["aif", "aiff"]),
                ("MIDI", &["mid", "midi"]),
                ("Playlists", &["m3u", "m3u8"]),
                ("FL Studio", &["flp"]),
                ("Ableton Live", &["als"]),
            ],
        ),
        family("pdf", Kind::Pdf, "PDFs", &[("PDF", &["pdf"])]),
        family(
            "document",
            Kind::Document,
            "Documents",
            &[
                ("Word", &["docx", "doc", "docm", "dotx", "dot"]),
                ("OpenDocument text", &["odt"]),
                ("Rich text", &["rtf"]),
                ("LaTeX", &["tex"]),
                ("XPS", &["xps", "oxps"]),
                ("OneNote", &["one"]),
                ("Pages", &["pages"]),
            ],
        ),
        family(
            "sheet",
            Kind::Sheet,
            "Spreadsheets",
            &[("Excel", &["xlsx", "xls", "xlsm", "xlsb", "xltx"]), ("CSV and TSV", &["csv", "tsv"]), ("OpenDocument table", &["ods"]), ("Numbers", &["numbers"])],
        ),
        family("slides", Kind::Slides, "Presentations", &[("PowerPoint", &["pptx", "ppt", "pptm", "ppsx", "pps", "potx"]), ("OpenDocument slides", &["odp"]), ("Keynote", &["key"])]),
        family("text", Kind::Text, "Text", &[("Plain text", &["txt"]), ("Markdown", &["md", "markdown"]), ("Logs", &["log"]), ("Subtitles", &["srt", "vtt", "ass"])]),
        family("web", Kind::Web, "Web pages", &[("HTML", &["html", "htm", "xhtml"]), ("Saved pages", &["mhtml", "mht"]), ("Links", &["url"])]),
    ],
    &[
        family(
            "code",
            Kind::Code,
            "Code",
            &[
                ("Python", &["py", "pyw"]),
                ("Notebooks", &["ipynb"]),
                ("JavaScript", &["js", "mjs", "cjs", "jsx"]),
                ("TypeScript", &["ts", "tsx"]),
                ("Style sheets", &["css", "scss", "sass", "less"]),
                ("C and C++", &["c", "h", "cpp", "hpp", "cc", "cxx", "hh"]),
                ("C#", &["cs"]),
                ("Java", &["java"]),
                ("Kotlin", &["kt", "kts"]),
                ("Go", &["go"]),
                ("Rust", &["rs"]),
                ("PHP", &["php"]),
                ("Ruby", &["rb"]),
                ("Swift", &["swift"]),
                ("SQL", &["sql"]),
                ("R", &["r", "rmd"]),
                ("Shell scripts", &["sh", "bash", "zsh", "fish"]),
                ("PowerShell", &["ps1", "psm1", "psd1"]),
                ("Batch files", &["bat", "cmd"]),
                ("Visual Studio", &["sln", "csproj", "vcxproj"]),
            ],
        ),
        family(
            "data",
            Kind::Data,
            "Data and configuration",
            &[
                ("JSON", &["json", "jsonc", "json5", "jsonl", "ndjson"]),
                ("XML", &["xml"]),
                ("YAML", &["yaml", "yml"]),
                ("TOML", &["toml"]),
                ("INI", &["ini", "cfg", "conf", "config", "properties", "env"]),
                ("Appointments", &["ics"]),
                ("Contacts", &["vcf"]),
                ("Registry files", &["reg"]),
            ],
        ),
        family(
            "archive",
            Kind::Archive,
            "Archives",
            &[
                ("ZIP", &["zip", "zipx"]),
                ("7-Zip", &["7z"]),
                ("RAR", &["rar"]),
                ("TAR", &["tar", "tgz", "gz", "tbz2", "tbz", "bz2", "txz", "xz", "tzst", "zst", "tlz", "lz", "lzma", "lz4", "z"]),
                ("CAB", &["cab"]),
                ("Java", &["jar", "war"]),
            ],
        ),
        family("ebook", Kind::Ebook, "Books", &[("EPUB", &["epub"]), ("Kindle", &["mobi", "azw", "azw3"]), ("Comics", &["cbz", "cbr"]), ("DjVu", &["djvu"]), ("FictionBook", &["fb2"])]),
        family("mail", Kind::Mail, "Saved mail", &[("Messages", &["eml", "msg"]), ("Mailboxes", &["pst", "ost", "mbox"])]),
        family("font", Kind::Font, "Fonts", &[("TrueType and OpenType", &["ttf", "otf", "ttc"]), ("Web fonts", &["woff", "woff2", "eot"])]),
        family(
            "model",
            Kind::Model,
            "3D models and plans",
            &[
                ("STL", &["stl"]),
                ("OBJ", &["obj"]),
                ("3MF", &["3mf"]),
                ("glTF", &["gltf", "glb"]),
                ("FBX", &["fbx"]),
                ("STEP and IGES", &["step", "stp", "iges"]),
                ("AutoCAD", &["dwg", "dxf"]),
                ("Blender", &["blend"]),
                ("SketchUp", &["skp"]),
                ("SolidWorks", &["sldprt", "sldasm"]),
                ("Fusion", &["f3d"]),
                ("3ds Max", &["max"]),
                ("Cinema 4D", &["c4d"]),
            ],
        ),
        family("diskimage", Kind::DiskImage, "Disk images", &[("ISO", &["iso", "img"]), ("Virtual disks", &["vhdx", "vmdk", "vdi", "qcow2"]), ("Windows images", &["wim", "esd"])]),
        family("database", Kind::Database, "Databases", &[("SQLite", &["db", "sqlite", "sqlite3", "db3"]), ("Access", &["mdb", "accdb"]), ("SQL Server", &["mdf", "ldf"])]),
    ],
];

/// What Windows runs, and the files of one certain program. A choice for a whole family leaves
/// these alone, since no picture viewer has a use for a project of Premiere.
const OWN: &[&str] = &[
    "bat", "cmd", "vbs", "url", "reg", "psd", "psb", "ai", "eps", "indd", "xcf", "kra", "fig", "sketch", "xd", "srt", "vtt", "ass", "prproj", "aep", "flp", "als", "one", "pages", "wps", "gdoc", "numbers", "gsheet", "key", "gslides", "sln",
    "csproj", "vcxproj", "ics", "vcf", "kml", "mat", "pst", "ost", "mbox", "dwg", "dxf", "blend", "skp", "sldprt", "sldasm", "f3d", "max", "c4d", "vhdx", "vmdk", "vdi", "qcow2", "wim", "esd", "mdb", "accdb",
];

/// Programs, and links to them. These open by themselves.
const NEVER: &[&str] = &["exe", "com", "scr", "msi", "lnk"];

/// What Sift itself goes by in the settings.
pub const SIFT: &str = "sift";

/// What opens a file.
#[derive(Clone, PartialEq, Debug)]
pub enum By {
    /// This window, which shows what is inside.
    Sift,
    Windows,
    Program(Opener),
}

/// What Windows says about an ending: the program it takes, and the ones that offer themselves.
#[derive(Clone, Default)]
pub struct Known {
    pub usual: String,
    pub list: Vec<Handler>,
}

#[derive(Default)]
pub struct Openers {
    pub known: FxMap<String, Known>,
    /// Endings that Windows was asked about since the window came to the front. Programs come and
    /// go while it is in the back.
    asked: FxSet<String>,
    /// Families that show their formats.
    open: Vec<&'static str>,
}

impl Openers {
    pub fn ask_again(&mut self) {
        self.asked.clear();
    }
}

fn all() -> impl Iterator<Item = &'static Family> {
    FAMILIES.iter().copied().flatten()
}
/// Where an ending belongs. What no family has a name for goes by its kind.
fn family_of(ext: &str) -> Option<&'static Family> {
    let kind = kind::of(ext.as_bytes());
    all().find(|f| f.formats.iter().any(|g| g.1.contains(&ext))).or_else(|| all().find(|f| f.kind == kind))
}
/// The endings that go by the same name in the settings, the usual one first.
fn ends_of(ext: &str) -> Vec<&str> {
    all().flat_map(|f| f.formats).find(|g| g.1.contains(&ext)).map_or_else(|| vec![ext], |g| g.1.to_vec())
}
/// What a format goes by in the settings. The only one of its family goes by that.
fn key_of(ext: &str) -> String {
    match family_of(ext) {
        Some(f) if f.formats.len() == 1 => f.key.into(),
        _ => format!(".{}", ends_of(ext)[0]),
    }
}
/// The endings that Windows is asked about for something in the settings. A few stand for a family.
fn asks(key: &str) -> Vec<&str> {
    match (key.strip_prefix('.'), all().find(|f| f.key == key)) {
        (Some(ext), _) => vec![ext],
        (_, Some(f)) => f.kind.is_text().then_some("txt").into_iter().chain(f.formats.iter().map(|g| g.1[0]).filter(|e| !OWN.contains(e) && *e != "txt").take(4)).collect(),
        _ => Vec::new(),
    }
}
/// The family that a format follows when nothing else is said about it.
fn above(key: &str) -> Option<&'static Family> {
    key.strip_prefix('.').filter(|e| !OWN.contains(e)).and_then(family_of)
}
pub fn ending(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}
/// Whether Sift can show what is inside.
fn can_look(ext: &str) -> bool {
    super::ops::can_browse(Path::new(&format!("x.{ext}")))
}
/// ".jpg .jpeg"
fn dotted(ends: &[&str]) -> String {
    ends.iter().map(|e| format!(".{e}")).collect::<Vec<_>>().join(" ")
}
/// A title in the middle of a sentence.
fn within(title: &str) -> String {
    let second = title.chars().nth(1).is_some_and(char::is_lowercase);
    let mut c = title.chars();
    match c.next().filter(|_| second) {
        Some(f) => f.to_lowercase().collect::<String>() + c.as_str(),
        None => title.into(),
    }
}
/// "JPEG, PNG, HEIC and 13 more"
fn some_of(names: &[&str], most: usize) -> String {
    match names {
        [] => String::new(),
        [one] => one.to_string(),
        _ if names.len() <= most => format!("{} and {}", names[..names.len() - 1].join(", "), names[names.len() - 1]),
        _ => format!("{} and {} more", names[..most].join(", "), names.len() - most),
    }
}

impl App {
    /// What opens a file.
    pub fn opener(&self, p: &Path) -> By {
        let ext = &*ending(p);
        if ext.is_empty() || NEVER.contains(&ext) {
            return By::Windows;
        }
        let family = family_of(ext);
        let own = self.cfg.apps.get(&key_of(ext));
        match own.or_else(|| family.filter(|_| !OWN.contains(&ext)).and_then(|f| self.cfg.apps.get(f.key))) {
            Some(o) if o.id == SIFT => if can_look(ext) { By::Sift } else { By::Windows },
            Some(o) if o.id.is_empty() => By::Windows,
            Some(o) => By::Program(o.clone()),
            None if family.is_some_and(|f| f.kind == Kind::Archive) && can_look(ext) => By::Sift,
            None => By::Windows,
        }
    }

    /// Opens files with the programs somebody chose for them. Returns the others.
    pub fn open_by_choice(&mut self, paths: Vec<PathBuf>) -> Vec<PathBuf> {
        let mut chosen: Vec<(Opener, Vec<PathBuf>)> = Vec::new();
        let mut rest = Vec::new();
        for p in paths {
            match self.opener(&p) {
                By::Program(o) => match chosen.iter_mut().find(|c| c.0.id == o.id) {
                    Some(c) => c.1.push(p),
                    None => chosen.push((o, vec![p])),
                },
                _ => rest.push(p),
            }
        }
        for (o, paths) in chosen {
            self.shell(Ask::OpenBy { paths: paths.clone(), handler: o.id }, move |app, done| {
                if done.failed.is_empty() {
                    return;
                }
                // The program may be gone, and the files should open all the same.
                app.shell(Ask::Open { paths, verb: String::new(), args: String::new(), dir: None }, |app, o| app.say_failures("Some files couldn\u{2019}t be opened", &o));
                app.toast_with(glyph::WARNING, format!("{} couldn\u{2019}t open this, so Windows chose the program", o.name), "Default apps", |app| app.open_settings(PAGE));
            });
        }
        rest
    }

    fn set_opener(&mut self, key: &str, o: Option<Opener>) {
        self.set(|c| {
            match o {
                Some(o) => c.apps.insert(key.into(), o),
                None => c.apps.remove(key),
            };
        });
    }

    /// Finds out what Windows thinks of some endings, once.
    fn ask_about(&mut self, ends: Vec<String>) {
        let new: Vec<String> = ends.into_iter().filter(|e| self.openers.asked.insert(e.clone())).collect();
        if !new.is_empty() {
            self.ask(Role::Shell, Ask::Openers(new), |app, tell, _| {
                app.heard_openers(tell);
                false
            });
        }
    }
    pub fn heard_openers(&mut self, tell: Tell) {
        if let Tell::Openers(list) = tell {
            self.openers.known.extend(list.into_iter().map(|(ext, usual, list)| (ext, Known { usual, list })));
        }
    }

    /// The program that Windows takes, when it is the same one for all of these.
    fn usual(&self, ends: &[&str]) -> &str {
        let mut all = ends.iter().filter_map(|e| self.openers.known.get(*e)).map(|k| k.usual.as_str());
        let first = all.next().unwrap_or_default();
        if all.all(|n| n == first) { first } else { "" }
    }

    /// Lets somebody choose a program: one from the start menu, or any other.
    fn pick_opener(&mut self, title: String, then: impl Fn(&mut App, Opener) + 'static) {
        let then = Rc::new(then);
        self.pick_program(title, move |app, name, id| {
            if let Some(name) = name {
                // An app from the Store goes by the same name wherever it is chosen.
                let store = id.strip_prefix("shell:AppsFolder\\").filter(|a| a.contains('!'));
                return then(app, Opener { name, id: store.unwrap_or(&id).into() });
            }
            // It knows best what it is called.
            let (then, file) = (then.clone(), PathBuf::from(&id));
            app.ask(Role::Shell, Ask::Openers(vec![id.clone()]), move |app, tell, _| {
                let said = if let Tell::Openers(l) = tell { l.into_iter().next().map(|l| l.1) } else { None };
                let name = said.filter(|s| !s.is_empty()).unwrap_or_else(|| super::ops::capital(&file.file_stem().unwrap_or_default().to_string_lossy()));
                then(app, Opener { name, id: id.clone() });
                false
            });
        });
    }

    /// Everything that can open one format or a whole family.
    fn opener_items(&self, key: &str) -> Vec<Item> {
        let (ends, family, above) = (asks(key), all().find(|f| f.key == key), above(key));
        let now = self.cfg.apps.get(key);
        let set = |o: Option<Opener>| {
            let key = key.to_string();
            move |app: &mut App| app.set_opener(&key, o.clone())
        };
        let (windows, sift) = (Opener::default(), Opener { name: String::new(), id: SIFT.into() });
        let looks = ends.iter().all(|e| can_look(e));
        // What happens without a choice isn't written down.
        let inside = looks && family.is_some_and(|f| f.kind == Kind::Archive);
        let mut out = Vec::new();
        if let Some(f) = above {
            let what = self.cfg.apps.get(f.key).map(|o| o.name.clone()).unwrap_or_default();
            out.push(Item::plain(format!("Same as other {}", within(f.title)), set(None)).on(now.is_none()).keys(what));
        }
        if looks {
            out.push(Item::plain("Sift looks inside", set(Some(sift.clone()).filter(|_| !inside))).on(now == Some(&sift) || inside && now.is_none()));
        }
        let plain = above.is_none() && !inside;
        out.push(Item::plain("As Windows does", set(Some(windows.clone()).filter(|_| !plain))).on(now == Some(&windows) || plain && now.is_none()).keys(self.usual(&ends)));

        let mut list: Vec<Opener> = Vec::new();
        for h in ends.iter().filter_map(|e| self.openers.known.get(*e)).flat_map(|k| &k.list) {
            if !list.iter().any(|o| o.name == h.name) {
                list.push(Opener { name: h.name.clone(), id: h.id.clone() });
            }
        }
        list.truncate(14);
        // One that doesn't offer itself for these files can still be the chosen one.
        if let Some(o) = now.filter(|o| !o.id.is_empty() && o.id != SIFT && !list.iter().any(|l| o.is(&l.id, &l.name))) {
            list.insert(0, o.clone());
        }
        for (i, o) in list.into_iter().enumerate() {
            let on = now.is_some_and(|n| n.is(&o.id, &o.name));
            let item = Item::plain(o.name.clone(), set(Some(o))).on(on);
            out.push(if i == 0 { item.line() } else { item });
        }
        let (key, what) = (key.to_string(), family.map_or_else(|| format!("{key} files"), |f| within(f.title)));
        out.push(
            Item::plain("Another program\u{2026}", move |app| {
                let key = key.clone();
                app.pick_opener(format!("Open {what} with\u{2026}"), move |app, o| app.set_opener(&key, Some(o)));
            })
            .line(),
        );
        out
    }

    /// For the menu "Open with": what opens files like this one from now on.
    pub fn always_items(&self, p: &Path) -> Vec<Item> {
        let ext = &*ending(p);
        if ext.is_empty() || NEVER.contains(&ext) {
            return Vec::new();
        }
        let mut out = self.opener_items(&key_of(ext));
        out.push(Item::plain("All default apps", |app| app.open_settings(PAGE)));
        out
    }
}

/// The number of the page in the settings.
pub const PAGE: u8 = 10;
/// Room for the arrow that unfolds a family, and for its picture.
const ARROW: f32 = 22.0;
const PICTURE: f32 = 43.0;

impl App {
    pub fn settings_openers(&mut self) {
        if self.form.seek.is_empty() {
            self.f_note("What opens the files that you open in Sift. Windows decides where the name is grey, until you choose a program yourself: for all pictures, say, or only for those from Photoshop.");
            // They take a moment, and choosing one comes next.
            self.list_programs();
        }
        let mut want = Vec::new();
        for (title, list) in ["Everyday types", "More types"].into_iter().zip(FAMILIES) {
            self.f_head(title);
            for f in list {
                self.family_row(f, &mut want);
            }
        }

        self.f_head("Other formats");
        let others: Vec<String> = self.cfg.apps.keys().filter(|k| k.strip_prefix('.').is_some_and(|e| ends_of(e).len() == 1 && !all().any(|f| f.formats.iter().any(|g| g.1[0] == e)))).cloned().collect();
        for key in others {
            let ext = key[1..].to_string();
            let what = kind::type_name(kind::of(ext.as_bytes()), ext.as_bytes());
            if !self.f_skip(&[&key, &what, WORDS]) {
                let r = self.f_row(46.0);
                let (left, b) = halves(r, 32.0);
                self.with_picture(left, kind::of(ext.as_bytes()), &what, &key);
                self.opener_box(b, &what, key);
                want.push(ext);
            }
        }
        self.f_button("Another format", "For any file whose name ends the same way", "Choose\u{2026}", Button::Plain, |app| {
            app.prompt("Another format", glyph::OPEN_WITH, "What do the names of these files end with?", ".", "Next", |app, s| app.add_format(&s));
        });

        self.f_head("Everywhere");
        self.f_button("In other programs", "Windows has a list of its own for everything that isn\u{2019}t opened in Sift", "Open it", Button::Plain, |app| {
            app.launch("ms-settings:defaultapps", "", None, |app, o| app.say_failures("Windows\u{2019} settings didn\u{2019}t open", &o));
        });
        if !self.cfg.apps.is_empty() {
            self.f_button("Start over", "Everything opens the way Windows says again", "Reset", Button::Plain, |app| {
                let old = std::mem::take(&mut app.cfg.apps);
                app.changed();
                app.toast_with(glyph::OPEN_WITH, "Windows chooses the programs again.", "Undo", move |app| app.set(|c| c.apps = old.clone()));
            });
        }
        self.ask_about(want);
    }

    /// A type of files with the program for all of them, and its formats below when it is unfolded.
    fn family_row(&mut self, f: &'static Family, want: &mut Vec<String>) {
        let seeking = !self.form.seek.is_empty();
        let names: Vec<&str> = f.formats.iter().map(|g| g.0).collect();
        let ends: Vec<&str> = f.formats.iter().flat_map(|g| g.1).copied().collect();
        let folds = names.len() > 1;
        let open = folds && self.openers.open.contains(&f.key);
        if !self.f_skip(&[f.title, &names.join(" "), &dotted(&ends), WORDS]) {
            want.extend(asks(f.key).into_iter().map(String::from));
            let own: Vec<&str> = f.formats.iter().filter(|g| self.cfg.apps.contains_key(&format!(".{}", g.1[0]))).map(|g| g.0).collect();
            let note = match (folds, own.is_empty()) {
                (false, _) => dotted(&ends),
                (_, true) => some_of(&names, 4),
                _ => format!("Except for {}", some_of(&own, 3)),
            };
            let r = self.f_row(46.0);
            let (mut left, b) = halves(r, 32.0);
            if folds {
                let id = self.on(move |app| {
                    let open = &mut app.openers.open;
                    match open.iter().position(|k| *k == f.key) {
                        Some(i) => drop(open.remove(i)),
                        None => open.push(f.key),
                    }
                });
                let ui = &mut self.ui;
                let area = left.inset(-8.0, 0.0);
                ui.hit(id, area);
                ui.wash(id, area, 8.0);
                ui.focus_ring(id, area, 8.0);
                ui.describe(id, |n| {
                    n.name = f.title.into();
                    n.help = note.clone();
                    n.expanded = Some(open);
                });
                let c = ui.t.text3.mix(ui.t.text, ui.glow(id));
                ui.c.icon(if open { glyph::DOWN } else { glyph::RIGHT }, Rect::new(left.x - 2.0, left.y, 12.0, left.h), 9.0, c);
            }
            left.cut_left(ARROW);
            self.with_picture(left, f.kind, f.title, &note);
            self.opener_box(b, f.title, f.key.into());
        }
        for (name, ends) in f.formats.iter().filter(|_| folds) {
            let ends_said = dotted(ends);
            // Looking for a heading finds the types below it, and not each of their formats.
            let words = crate::sys::fmt::plain(&format!("{name} {ends_said}"));
            if if seeking { !self.form.seek.split_whitespace().all(|w| words.contains(w)) || self.f_skip(&[&words]) } else { !open } {
                continue;
            }
            want.push(ends[0].into());
            let r = self.f_line(38.0);
            self.format_row(r, name, &ends_said, format!(".{}", ends[0]));
        }
    }

    fn with_picture(&mut self, mut r: Rect, kind: Kind, title: &str, note: &str) {
        let icon = r.cut_left(PICTURE);
        let App { ui, icons, .. } = self;
        icons.file(ui, Rect::new(icon.x, icon.y, 30.0, icon.h), 30.0, kind, b"", 1.0);
        self.f_label(title, note, r);
    }

    fn format_row(&mut self, r: Rect, name: &str, ends: &str, key: String) {
        let (mut left, b) = halves(r, 30.0);
        left.cut_left(ARROW + PICTURE);
        let (c1, c3) = (self.ui.t.text, self.ui.t.text3);
        let w = self.ui.text(name, left, c1).min(left.w) + 10.0;
        if left.w > w + 20.0 {
            self.ui.small(ends, Rect::new(left.x + w, left.y, left.w - w, left.h), c3);
        }
        self.opener_box(b, name, key);
    }

    /// Shows what opens something, and lets somebody choose.
    fn opener_box(&mut self, b: Rect, name: &str, key: String) {
        let ends = asks(&key);
        let inside = !key.starts_with('.') && self.opener(Path::new(&format!("x.{}", ends[0]))) == By::Sift;
        let (value, chosen) = match self.cfg.apps.get(&key) {
            Some(o) if o.id == SIFT => ("Sift looks inside", true),
            Some(o) if o.id.is_empty() => ("As Windows does", true),
            Some(o) => (&*o.name, true),
            None if above(&key).is_some() => ("Same as the rest", false),
            None if inside => ("Sift looks inside", false),
            None => (Some(self.usual(&ends)).filter(|n| !n.is_empty()).unwrap_or("As Windows does"), false),
        };
        let value = value.to_string();
        let id = Wid::Act(self.form.next());
        let icon = self.cfg.apps.get(&key).filter(|o| !o.id.is_empty() && o.id != SIFT).map(|o| if o.id.contains('\\') { PathBuf::from(&o.id) } else { PathBuf::from(format!("shell:AppsFolder\\{}", o.id)) });
        self.pick_with(b, &value, icon, !chosen, move |app| app.opener_items(&key));
        self.ui.describe(id, |n| n.name = name.into());
    }

    /// Asks for the program of a format that somebody typed the ending of.
    fn add_format(&mut self, typed: &str) {
        let ext = typed.trim().trim_start_matches(['*', '.']).to_lowercase();
        if ext.is_empty() || ext.len() > 40 || ext.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|', '.', ' ']) {
            return self.warn("That isn\u{2019}t the ending of a file. It is the part after the last dot, such as .log");
        }
        if NEVER.contains(&&*ext) {
            return self.warn("Programs open by themselves, so there is nothing to choose for them.");
        }
        let key = key_of(&ext);
        // Its row should be there to see.
        if let Some(f) = family_of(&ext).filter(|f| !self.openers.open.contains(&f.key)) {
            self.openers.open.push(f.key);
        }
        self.pick_opener(format!("Open .{ext} files with\u{2026}"), move |app, o| app.set_opener(&key, Some(o)));
    }
}

/// What every row here is about, for looking through the settings.
const WORDS: &str = "default apps programs open with file types formats association";

/// The two parts of a row: what it is about, and the box at its end.
fn halves(mut r: Rect, h: f32) -> (Rect, Rect) {
    let w = (r.w * 0.44).clamp(120.0, 270.0);
    let b = r.cut_right(w).center(w, h);
    r.cut_right(16.0);
    (r, b)
}

#[cfg(test)]
mod tests {
    use super::super::place::Place;
    use super::super::stage::Stage;
    use super::*;
    use crate::cmd::{Cmd, Key};

    fn program(name: &str) -> Opener {
        Opener { name: name.into(), id: format!("C:\\{name}\\{name}.exe") }
    }

    #[test]
    fn families_fit_the_kinds() {
        let mut seen = Vec::new();
        for f in all() {
            assert!(f.key.chars().all(|c| c.is_ascii_lowercase()));
            for e in f.formats.iter().flat_map(|g| g.1) {
                assert!(!seen.contains(e), "{e} is there twice");
                seen.push(e);
                // Style sheets count as code here, and as a part of web pages elsewhere.
                assert!(kind::of(e.as_bytes()) == f.kind || matches!(*e, "css" | "scss" | "sass" | "less"), "{e}");
                assert_eq!(family_of(e).unwrap().key, f.key);
            }
        }
        for e in OWN {
            assert!(family_of(e).is_some(), "{e} has no family that it could be left out of");
        }
        for f in all() {
            assert!(!asks(f.key).is_empty(), "{}", f.title);
        }
        assert_eq!((key_of("jpeg"), key_of("pdf"), key_of("xyz")), (".jpg".into(), "pdf".into(), ".xyz".into()));
        assert_eq!((within("Photos and pictures"), within("PDFs"), within("3D models and plans")), ("photos and pictures".into(), "PDFs".into(), "3D models and plans".into()));
        assert_eq!(some_of(&["a", "b", "c"], 3), "a, b and c");
        assert_eq!(some_of(&["a", "b", "c", "d"], 3), "a, b, c and 1 more");
    }

    #[test]
    fn a_format_goes_before_its_family() {
        let mut s = Stage::new("openers-rules", &[]);
        let by = |s: &Stage, name: &str| s.0.opener(Path::new(name));
        for name in ["a.jpg", "a.txt", "a", "a.exe", "a.iso", "a.epub", "a.unknown"] {
            assert_eq!(by(&s, name), By::Windows, "{name}");
        }
        for name in ["a.zip", "a.tar.gz", "A.7Z"] {
            assert_eq!(by(&s, name), By::Sift, "{name}");
        }
        let (view, paint, shop) = (program("View"), program("Paint"), program("Shop"));
        for (key, o) in [("image", &view), (".gif", &paint), (".psd", &shop), (".xyz", &paint), ("pdf", &view)] {
            s.0.cfg.apps.insert(key.into(), o.clone());
        }
        for (name, o) in [("a.JPEG", &view), ("a.qoi", &view), ("a.gif", &paint), ("a.psb", &shop), ("a.xyz", &paint), ("a.pdf", &view)] {
            assert_eq!(by(&s, name), By::Program(o.clone()), "{name}");
        }
        // Nothing somebody chose for all pictures or all code gets these.
        s.0.cfg.apps.insert("code".into(), view.clone());
        for name in ["a.ai", "a.bat", "a.exe", "a.lnk"] {
            assert_eq!(by(&s, name), By::Windows, "{name}");
        }
        assert_eq!(by(&s, "a.css"), By::Program(view.clone()));
        // Leaving one format to Windows, and looking into things that aren't archives by name.
        s.0.cfg.apps.insert(".png".into(), Opener::default());
        s.0.cfg.apps.insert("archive".into(), view.clone());
        s.0.cfg.apps.insert(".zip".into(), Opener { id: SIFT.into(), ..Default::default() });
        s.0.cfg.apps.insert(".iso".into(), Opener { id: SIFT.into(), ..Default::default() });
        s.0.cfg.apps.insert(".mp3".into(), Opener { id: SIFT.into(), ..Default::default() });
        assert_eq!([by(&s, "a.png"), by(&s, "a.zip"), by(&s, "a.iso"), by(&s, "a.mp3")], [By::Windows, By::Sift, By::Sift, By::Windows]);
        assert_eq!(by(&s, "a.rar"), By::Program(view));
    }

    #[test]
    fn files_go_to_the_programs_chosen_for_them() {
        let mut s = Stage::new("openers-open", &["a.jpg", "b.png", "c.psd", "d.txt"]);
        s.0.cfg.apps.insert("image".into(), program("View"));
        s.0.asked.clear();
        s.0.run(Cmd::SelectAll);
        s.0.run(Cmd::Open);
        s.settle();
        let asked = &s.0.asked;
        assert_eq!(asked.len(), 2, "{asked:?}");
        assert!(asked[0].contains("OpenBy") && asked[0].contains("View.exe") && asked[0].contains("a.jpg") && asked[0].contains("b.png") && !asked[0].contains("c.psd"), "{}", asked[0]);
        assert!(asked[1].starts_with("Open {") && asked[1].contains("c.psd") && asked[1].contains("d.txt"), "{}", asked[1]);
    }

    #[test]
    fn archives_open_where_somebody_wants_them() {
        let mut s = Stage::new("openers-zip", &["a.zip", "b.zip"]);
        // Two of them open in tabs of their own.
        s.0.run(Cmd::SelectAll);
        s.0.run(Cmd::Open);
        assert_eq!(s.0.tabs.len(), 3);
        s.0.here_mut().pick_only(0);
        s.0.run(Cmd::Open);
        assert!(matches!(s.0.here().place, Place::Archive { .. }));
        s.0.run(Cmd::Back);
        s.settle();
        s.0.cfg.apps.insert("archive".into(), Opener::default());
        s.0.asked.clear();
        s.0.here_mut().pick_only(0);
        s.0.run(Cmd::Open);
        assert!(matches!(s.0.here().place, Place::Folder(_)));
        assert!(s.0.asked[0].starts_with("Open {") && s.0.asked[0].contains("a.zip"), "{:?}", s.0.asked);
    }

    #[test]
    fn the_page_shows_and_changes_the_choice() {
        let mut s = Stage::new("openers-page", &[]);
        let photos = Handler { id: "Photos_1!App".into(), name: "Photos".into() };
        s.0.openers.known.insert("jpg".into(), Known { usual: "Photos".into(), list: vec![photos.clone(), Handler { id: "C:\\Paint.exe".into(), name: "Paint".into() }] });
        let labels = |items: &[Item]| items.iter().map(|i| format!("{}{}", if i.on { "*" } else { "" }, i.label)).collect::<Vec<_>>();
        let pick = |s: &mut Stage, key: &str, label: &str| {
            let run = s.0.opener_items(key).into_iter().find(|i| i.label == label).and_then(|i| i.run).unwrap();
            run(&mut s.0);
        };
        assert_eq!(labels(&s.0.opener_items("image")), ["*As Windows does", "Photos", "Paint", "Another program\u{2026}"]);
        assert_eq!(labels(&s.0.opener_items(".jpg"))[..2], ["*Same as other photos and pictures", "As Windows does"]);
        assert_eq!(labels(&s.0.opener_items(".psd"))[..1], ["*As Windows does"]);
        assert_eq!(labels(&s.0.opener_items("archive"))[..2], ["*Sift looks inside", "As Windows does"]);
        assert_eq!(labels(&s.0.opener_items(".zip"))[..3], ["*Same as other archives", "Sift looks inside", "As Windows does"]);
        assert_eq!(labels(&s.0.opener_items(".iso"))[..3], ["*Same as other disk images", "Sift looks inside", "As Windows does"]);

        pick(&mut s, "image", "Paint");
        assert_eq!(s.0.cfg.apps["image"], Opener { name: "Paint".into(), id: "C:\\Paint.exe".into() });
        assert_eq!(labels(&s.0.opener_items("image")), ["As Windows does", "Photos", "*Paint", "Another program\u{2026}"]);
        pick(&mut s, ".jpg", "As Windows does");
        assert_eq!(s.0.cfg.apps[".jpg"], Opener::default());
        pick(&mut s, ".jpg", "Same as other photos and pictures");
        pick(&mut s, "image", "As Windows does");
        pick(&mut s, "archive", "As Windows does");
        assert_eq!(s.0.cfg.apps.len(), 1);
        pick(&mut s, "archive", "Sift looks inside");
        assert!(s.0.cfg.apps.is_empty(), "what happens anyway isn't written down");

        // One that doesn't offer itself is in the list for as long as it is chosen.
        s.0.cfg.apps.insert(".jpg".into(), program("Mine"));
        assert_eq!(labels(&s.0.opener_items(".jpg"))[2..4], ["*Mine", "Photos"]);

        // The page unfolds a family, and finds a format that is folded away.
        s.0.go(Place::Settings(PAGE));
        s.frame();
        let folded = s.0.form.next();
        s.0.openers.open.push("image");
        s.frame();
        assert_eq!(s.0.form.next() - folded, 16);
        s.0.openers.open.clear();
        s.0.form.set("find", "photoshop");
        s.frame();
        s.frame();
        assert!(s.0.form.next() < folded);
    }

    #[test]
    fn any_ending_can_have_a_program() {
        let mut s = Stage::new("openers-other", &[]);
        for bad in ["", ".", "a b", "a.b", "exe", ".lnk", "x*"] {
            s.0.add_format(bad);
            assert!(s.0.palette.is_none(), "{bad:?}");
        }
        s.0.add_format("*.JPEG");
        assert!(s.0.palette.is_some());
        assert_eq!(s.0.openers.open, ["image"]);
        s.0.key(Key::parse("Escape").unwrap());
        s.0.add_format(".zzz");
        assert!(s.0.palette.is_some());
        s.0.key(Key::parse("Escape").unwrap());
        s.0.cfg.apps.insert(".zzz".into(), program("Z"));
        s.0.go(Place::Settings(PAGE));
        s.frame();
        let with = s.0.form.next();
        s.0.cfg.apps.clear();
        s.frame();
        assert_eq!(with - s.0.form.next(), 2, "its row, and the button that forgets all choices");
    }
}
