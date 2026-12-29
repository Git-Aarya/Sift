//! What can be set. Values that make no sense fall back to defaults one by one, so a typo in the
//! file never costs anyone the rest of their settings. How the file is kept is in `store.rs`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ui::theme::{presets, Palette};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Details,
    Tiles,
    Grid,
    /// Folders beside each other. Not how one folder looks but a way of getting around, so it isn't
    /// kept for each folder.
    Columns,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Column {
    #[default]
    Name,
    Modified,
    Type,
    Size,
    Created,
    Ext,
    Tags,
    Git,
    /// The folder an item is in. Only used where items come from several folders.
    Folder,
    /// Sender and subject, for mail attachments and shared files.
    From,
    Note,
    /// The order things were found in.
    Rank,
}

impl Column {
    pub const CHOICES: [Column; 7] = [Column::Modified, Column::Type, Column::Size, Column::Created, Column::Ext, Column::Tags, Column::Git];
    pub fn title(self) -> &'static str {
        match self {
            Column::Name => "Name",
            Column::Modified => "Modified",
            Column::Type => "Type",
            Column::Size => "Size",
            Column::Created => "Created",
            Column::Ext => "Extension",
            Column::Tags => "Tags",
            Column::Git => "Git",
            Column::Folder => "Folder",
            Column::From => "From",
            Column::Note => "Details",
            Column::Rank => "Best match",
        }
    }
    pub fn width(self) -> f32 {
        match self {
            Column::Name => 320.0,
            Column::Modified | Column::Created => 150.0,
            Column::Type => 150.0,
            Column::Size => 90.0,
            Column::Ext => 80.0,
            Column::Tags => 110.0,
            Column::Git => 80.0,
            Column::Folder => 260.0,
            Column::From => 180.0,
            Column::Note => 260.0,
            Column::Rank => 0.0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Group {
    #[default]
    None,
    Type,
    Date,
    Size,
    Letter,
}

/// How one folder is shown. Remembered per folder once someone changes it there.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct View {
    pub mode: Mode,
    /// Icon size in the grid.
    pub icon: f32,
    pub sort: Column,
    pub down: bool,
    pub group: Group,
}

impl Default for View {
    fn default() -> Self {
        Self { mode: Mode::Details, icon: 96.0, sort: Column::Name, down: false, group: Group::None }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Density {
    Compact,
    #[default]
    Cozy,
    Roomy,
}

impl Density {
    pub fn row(self) -> f32 {
        match self {
            Density::Compact => 26.0,
            Density::Cozy => 32.0,
            Density::Roomy => 40.0,
        }
    }
    pub fn icon(self) -> f32 {
        match self {
            Density::Compact => 16.0,
            Density::Cozy => 20.0,
            Density::Roomy => 24.0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
    /// Follows the Windows setting.
    Auto,
}

/// What typing letters does while the file list has the keyboard.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Typing {
    /// Narrows the list to matching names.
    #[default]
    Filter,
    /// Moves to the next name that starts with it, like Explorer.
    Jump,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Pin {
    pub path: PathBuf,
    /// Empty uses the folder's own name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Workspace {
    pub name: String,
    /// One entry per tab, as shown in the address bar. Two for a split tab.
    pub tabs: Vec<Vec<String>>,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct SavedSearch {
    pub name: String,
    pub text: String,
    /// Only looks in here, when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub within: Option<PathBuf>,
}

#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowPlace {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub maximized: bool,
}

/// A file that was opened from here, and when.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Opened {
    pub path: PathBuf,
    pub at: i64,
}

#[derive(Clone, Copy, Default, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScriptKind {
    #[default]
    PowerShell,
    Python,
    Cmd,
    Program,
}

/// A program that opens files.
#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Opener {
    pub name: String,
    /// What Windows starts it by: its path, or its name in the Store or the start menu. Empty stands
    /// for whatever Windows takes, and "sift" for looking inside.
    pub id: String,
}

impl Opener {
    /// Whether this is the same program, even when it was found some other way.
    pub fn is(&self, id: &str, name: &str) -> bool {
        self.id == id || !name.is_empty() && self.name == name
    }
}

#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Script {
    pub name: String,
    pub kind: ScriptKind,
    pub text: String,
    pub program: String,
    pub args: String,
    pub types: String,
    /// Once for every file, one after the other.
    pub each: bool,
    /// Shows what it prints while it runs.
    pub show: bool,
    /// Asks first, for scripts that change files.
    pub ask: bool,
}

/// A folder that is tidied up by rules of its own.
#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Tidied {
    pub path: PathBuf,
    /// The first one that fits a file decides.
    pub rules: Vec<tidy::Rule>,
    /// They work by themselves, for as long as Sift runs.
    pub auto: bool,
}

/// A file that such rules put somewhere else by themselves.
#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct PutAway {
    pub from: PathBuf,
    pub to: PathBuf,
    /// What it was like. When the same file is back in its old place, it stays there.
    pub size: u64,
    pub modified: i64,
    pub at: i64,
    /// When the file was made, once somebody has put it back. This stays the same while it is
    /// being worked on, and so does the file.
    pub back: i64,
}

macro_rules! config {
    ($($(#[$doc:meta])* $name:ident: $ty:ty = $default:expr,)*) => {
        #[derive(Clone, PartialEq, Debug, Serialize)]
        pub struct Config { $($(#[$doc])* pub $name: $ty,)* }

        impl Default for Config {
            fn default() -> Self { Self { $($name: $default,)* } }
        }

        impl Config {
            /// Reads each value on its own, keeping the default for any that make no sense. Also
            /// tells which ones that were.
            pub fn decode(v: &Value) -> (Self, Vec<&'static str>) {
                let (mut c, mut odd) = (Self::default(), Vec::new());
                $(take(v, stringify!($name), &mut c.$name, &mut odd);)*
                (c, odd)
            }
        }
    };
}

/// Reads one of the settings, if it is there.
fn take<T: DeserializeOwned>(all: &Value, name: &'static str, to: &mut T, odd: &mut Vec<&'static str>) {
    let Some(v) = all.get(name) else { return };
    let new = read(v).or_else(|| {
        odd.push(name);
        read(&parts(v, &|v| read::<T>(v).is_some())?)
    });
    if let Some(x) = new {
        *to = x;
    }
}

/// On its own, so that the program holds this once for every kind of value and not for every setting.
#[inline(never)]
fn read<T: DeserializeOwned>(v: &Value) -> Option<T> {
    T::deserialize(v).ok()
}

/// As much of a list or a table as can be read.
fn parts(v: &Value, good: &dyn Fn(&Value) -> bool) -> Option<Value> {
    Some(match v {
        Value::Object(m) => Value::Object(m.iter().map(|(k, v)| (k.clone(), v.clone())).filter(|(k, v)| good(&Value::Object([(k.clone(), v.clone())].into_iter().collect()))).collect()),
        Value::Array(a) => Value::Array(a.iter().filter(|v| good(&Value::Array(vec![(*v).clone()]))).cloned().collect()),
        _ => return None,
    })
}

/// Goes up when something in the settings file changes its meaning.
pub const VERSION: u32 = 1;

config! {
    version: u32 = VERSION,
    theme_mode: ThemeMode = ThemeMode::Dark,
    dark_theme: String = "Studio".into(),
    light_theme: String = "Studio Light".into(),
    /// Replaces the theme's accent when set, as "#0047ff".
    accent: String = String::new(),
    custom_themes: Vec<Palette> = Vec::new(),
    font: String = String::new(),
    /// Scales all text and spacing.
    zoom: f32 = 1.0,
    density: Density = Density::Cozy,
    corner: f32 = 10.0,
    animations: bool = true,
    /// Uses the icons Windows would show instead of Sift's own.
    system_icons: bool = false,
    tint_folders: bool = true,

    show_hidden: bool = false,
    show_system: bool = false,
    show_ext: bool = true,
    folders_first: bool = true,
    /// Marks what changed in Git repositories, and shows the branch.
    git: bool = true,
    folder_sizes: bool = true,
    friendly_dates: bool = true,
    checkboxes: bool = false,
    single_click: bool = false,
    typing: Typing = Typing::Filter,
    columns: Vec<Column> = vec![Column::Modified, Column::Type, Column::Size],
    /// Column widths people dragged, by column title.
    widths: BTreeMap<String, f32> = BTreeMap::new(),
    default_view: View = View::default(),
    /// Shows folders full of pictures as a grid, unless they have a view of their own.
    auto_view: bool = true,
    views: BTreeMap<String, View> = BTreeMap::new(),

    /// What is on the start page, in order. Leaving a part out hides it.
    home: Vec<String> = ["pins", "todo", "recent", "often", "drives", "accounts", "workspaces"].map(String::from).to_vec(),
    /// The row above the files: names of commands, "address" and "filter", in order.
    toolbar: Vec<String> = ["Back", "Forward", "Up", "address", "filter", "SortMenu", "ViewMenu", "Split", "TogglePreview", "NewMenu"].map(String::from).to_vec(),

    sidebar: bool = true,
    sidebar_right: bool = false,
    sidebar_width: f32 = 224.0,
    /// Sidebar sections in order. Leaving one out hides it.
    sections: Vec<String> = ["pinned", "drives", "cloud", "mail", "code", "tags", "smart", "workspaces"].map(String::from).to_vec(),
    folded: Vec<String> = Vec::new(),
    /// Open folders beside each other, and how wide each of them is.
    in_columns: bool = false,
    column_width: f32 = 236.0,
    preview: bool = false,
    preview_width: f32 = 300.0,
    /// Below the files, not beside them.
    preview_below: bool = false,
    preview_height: f32 = 260.0,
    status: bool = true,
    action_bar: bool = true,

    pins: Vec<Pin> = Vec::new(),
    pins_ready: bool = false,
    /// Stands for the pins that the taskbar has been told about.
    pins_told: u64 = 0,
    /// Colour tags by path.
    tags: BTreeMap<String, Vec<u8>> = BTreeMap::new(),
    tag_names: Vec<String> = Vec::new(),
    /// Folder icon colours by path.
    folder_colors: BTreeMap<String, u8> = BTreeMap::new(),
    /// What people wrote about a file or folder, by path.
    notes: BTreeMap<String, String> = BTreeMap::new(),
    /// Shows the note on a folder above what is in it.
    show_notes: bool = true,
    searches: Vec<SavedSearch> = Vec::new(),
    /// Computers in the network that were opened, the last one first.
    servers: Vec<String> = Vec::new(),
    workspaces: Vec<Workspace> = Vec::new(),
    scripts: Vec<Script> = Vec::new(),
    commands: Vec<String> = Vec::new(),
    /// How files were renamed lately, the newest first.
    renames: Vec<rename::Recipe> = Vec::new(),
    /// Folders with rules for tidying them up, and how any other one was sorted last.
    tidy: Vec<Tidied> = Vec::new(),
    tidy_by: String = "{kind}".into(),
    /// What the rules put away by themselves, the newest first.
    put_away: Vec<PutAway> = Vec::new(),
    /// How often each folder is opened, for ranking suggestions. Never leaves this PC.
    visits: BTreeMap<String, u32> = BTreeMap::new(),
    /// The same for programs that were started from the search.
    launches: BTreeMap<String, u32> = BTreeMap::new(),
    recent: Vec<Opened> = Vec::new(),
    /// Files that were collected to do something with all of them.
    shelf: Vec<PathBuf> = Vec::new(),
    show_shelf: bool = false,
    /// Offers a place to collect files on while some are dragged.
    shelf_hint: bool = true,
    /// The folders that things were moved or copied to last.
    sent: Vec<PathBuf> = Vec::new(),
    /// Whether to remember what was opened and which folders are used most.
    remember: bool = true,
    keys: BTreeMap<String, String> = BTreeMap::new(),

    accounts: Vec<connect::Account> = Vec::new(),
    google_app: connect::AppId = connect::AppId::default(),
    microsoft_app: connect::AppId = connect::AppId::default(),
    github_app: connect::AppId = connect::AppId::default(),

    /// Where new windows and tabs start, as in the address bar. Empty means the start page.
    start: String = String::new(),
    restore_tabs: bool = true,
    tabs: Vec<Vec<String>> = Vec::new(),
    active_tab: usize = 0,
    window: WindowPlace = WindowPlace::default(),
    open_in_tab: bool = true,
    confirm_delete: bool = false,
    /// Stays in the tray when the last window closes, so the next one opens at once.
    background: bool = false,
    /// Folders the search index leaves out, on top of the built-in list.
    index_skip: Vec<String> = Vec::new(),
    index_drives: Vec<String> = Vec::new(),
    terminal: String = String::new(),
    editor: String = String::new(),
    /// What opens which files: a type such as "image", or a single format such as ".psd". Whatever
    /// isn't in here opens the way Windows says.
    apps: BTreeMap<String, Opener> = BTreeMap::new(),
    welcomed: bool = false,
}

impl Config {
    /// A folder that takes the place of the usual ones: the one in `SIFT_HOME`, for trying things
    /// out and for portable use. Tests always have one of their own, so none of them can touch
    /// anybody's settings, whatever it does.
    pub fn home() -> Option<PathBuf> {
        #[cfg(test)]
        return Some(tests::home());
        #[cfg(not(test))]
        std::env::var_os("SIFT_HOME").map(PathBuf::from)
    }
    /// `%APPDATA%\Sift`, unless there is a home of its own.
    pub fn dir() -> PathBuf {
        if let Some(d) = Self::home() {
            return d;
        }
        std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("Sift")
    }
    /// For what is large and can be made again, and so shouldn't follow anyone to another PC.
    pub fn local_dir() -> PathBuf {
        if let Some(d) = Self::home() {
            return d;
        }
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("Sift")
    }
    pub fn file() -> PathBuf {
        Self::dir().join("settings.json")
    }

    pub fn from_value(v: &Value) -> Self {
        let mut c = Self::decode(v).0;
        // Files from before there were versions.
        let old = v.get("version").and_then(|n| n.as_u64()).unwrap_or(0);
        if old < 1 && !c.home.is_empty() && !c.home.iter().any(|h| h == "todo") {
            c.home.insert(1, "todo".into());
        }
        c.version = VERSION;
        c.sane()
    }

    /// Pulls numbers back into a usable range.
    fn sane(mut self) -> Self {
        let p = &self.window;
        if !(0..=32768).contains(&p.w) || !(0..=32768).contains(&p.h)
            || p.x.checked_add(p.w).is_none() || p.y.checked_add(p.h).is_none() {
            self.window = WindowPlace::default();
        }
        self.commands.truncate(12);
        self.renames.truncate(crate::app::renaming::RECENT);
        crate::app::keeper::forget(&mut self.put_away, 0);
        let fix = |v: &mut f32, lo: f32, hi: f32, or: f32| *v = if v.is_finite() { v.clamp(lo, hi) } else { or };
        fix(&mut self.zoom, 0.75, 2.0, 1.0);
        fix(&mut self.corner, 0.0, 16.0, 10.0);
        fix(&mut self.sidebar_width, 160.0, 480.0, 224.0);
        fix(&mut self.column_width, 140.0, 600.0, 236.0);
        fix(&mut self.preview_width, 220.0, 900.0, 300.0);
        fix(&mut self.preview_height, 120.0, 900.0, 260.0);
        fix(&mut self.default_view.icon, 48.0, 256.0, 96.0);
        self.views.values_mut().for_each(|v| fix(&mut v.icon, 48.0, 256.0, 96.0));
        self.widths.values_mut().for_each(|w| fix(w, 48.0, 1200.0, 150.0));
        // Only what is known, each once, and never without a way to see where you are.
        let mut had = std::collections::HashSet::new();
        self.toolbar.retain(|t| {
            let known = t == "address" || t == "filter" || crate::cmd::Cmd::by_id(t).is_some();
            known && had.insert(t.clone())
        });
        if !self.toolbar.iter().any(|t| t == "address") {
            self.toolbar.push("address".into());
        }
        self
    }

    /// The palette in use, with the chosen accent applied.
    pub fn palette(&self, system_dark: bool) -> Palette {
        let dark = match self.theme_mode {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::Auto => system_dark,
        };
        let name = if dark { &self.dark_theme } else { &self.light_theme };
        let all = presets();
        let mut p = self.custom_themes.iter().chain(&all).find(|p| p.name == *name).cloned().unwrap_or_else(|| all[if dark { 0 } else { 1 }].clone());
        if let Some(a) = gfx::Color::parse(&self.accent) {
            p.accent = a.opaque();
            // Small text needs more contrast than a button does, so nudge it until it has enough.
            let mut link = p.accent;
            let toward = if p.dark { gfx::Color::WHITE } else { gfx::Color::BLACK };
            for _ in 0..12 {
                if link.contrast(p.surface) >= 4.6 && link.contrast(p.raised) >= 4.6 {
                    break;
                }
                link = link.mix(toward, 0.12);
            }
            p.link = link;
            if self.tint_folders {
                p.folder = p.accent.mix(gfx::Color::WHITE, 0.14);
            }
        }
        p
    }

    /// Notes that a file was opened, for the list of recent files.
    pub fn opened(&mut self, path: &Path) {
        if !self.remember {
            return;
        }
        self.recent.retain(|r| r.path != path);
        self.recent.insert(0, Opened { path: path.into(), at: crate::sys::fmt::now() });
        self.recent.truncate(80);
    }

    /// Notes where something was moved or copied to.
    pub fn sent_to(&mut self, dir: &Path) {
        if !self.remember {
            return;
        }
        self.sent.retain(|d| d != dir);
        self.sent.insert(0, dir.into());
        self.sent.truncate(8);
    }

    /// Notes a visit to a folder.
    pub fn visited(&mut self, key: &str) {
        if self.remember {
            count(&mut self.visits, key);
        }
    }
    /// Notes that a program was started.
    pub fn launched(&mut self, name: &str) {
        if self.remember {
            count(&mut self.launches, name);
        }
    }
}

/// Counts one more. The list is halved when it gets long, which slowly forgets old habits.
fn count(all: &mut BTreeMap<String, u32>, key: &str) {
    let n = all.entry(key.to_string()).or_default();
    *n = n.saturating_add(1);
    if all.len() > 400 {
        all.values_mut().for_each(|v| *v /= 2);
        all.retain(|_, v| *v > 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where the settings are in tests. Nothing runs after the last one, so the folder stays until
    /// the tests run again.
    pub fn home() -> PathBuf {
        static ONCE: std::sync::Once = std::sync::Once::new();
        let all = std::env::temp_dir();
        ONCE.call_once(|| {
            let old = |e: &std::fs::DirEntry| e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|d| d.as_secs() > 3600));
            let own = |e: &std::fs::DirEntry| e.file_name().to_string_lossy().strip_prefix("sift-tests-").is_some_and(|n| n.parse::<u32>().is_ok());
            std::fs::read_dir(&all).into_iter().flatten().flatten().filter(|e| own(e) && old(e)).for_each(|e| drop(std::fs::remove_dir_all(e.path())));
        });
        all.join(format!("sift-tests-{}", std::process::id()))
    }

    #[test]
    fn full_counter() {
        let mut c = Config::from_value(&serde_json::json!({"visits":{"folder":u32::MAX}}));
        c.visited("folder");
        assert_eq!(c.visits["folder"], u32::MAX);
    }

    #[test]
    fn unusable_window() {
        let c = Config::from_value(&serde_json::json!({"window":{"x":i32::MAX,"w":800,"h":600}}));
        assert_eq!(c.window, WindowPlace::default());
    }

    #[test]
    fn one_bad_value_does_not_spoil_the_rest() {
        let v: serde_json::Value = serde_json::from_str(r#"{"zoom": "big", "density": "roomy", "columns": ["size", "nope"], "corner": 900, "unknown": 1, "show_hidden": true}"#).unwrap();
        let (c, odd) = Config::decode(&v);
        assert_eq!(odd, ["zoom", "columns"]);
        let c = c.sane();
        assert_eq!(c.zoom, 1.0);
        assert_eq!(c.density, Density::Roomy);
        assert_eq!(c.columns, [Column::Size], "the part that makes sense");
        assert_eq!(c.corner, 16.0);
        assert!(c.show_hidden);
    }

    #[test]
    fn older_files_get_what_is_new() {
        let read = |s: &str| Config::from_value(&serde_json::from_str(s).unwrap());
        assert_eq!(read(r#"{"home": ["pins", "drives"]}"#).home, ["pins", "todo", "drives"]);
        assert!(read(r#"{"home": []}"#).home.is_empty(), "somebody wants it empty");
        assert_eq!(read(r#"{"version": 1, "home": ["pins", "drives"]}"#).home, ["pins", "drives"], "hidden on purpose");
    }

    /// A test once saved over the settings of the person at this PC.
    #[test]
    fn tests_stay_away_from_real_settings() {
        let temp = std::env::temp_dir();
        for d in [Config::dir(), Config::local_dir(), Config::file()] {
            assert!(d.starts_with(&temp), "{}", d.display());
        }
    }

    #[test]
    fn custom_accent_stays_readable() {
        for a in ["#0047ff", "#101010", "#ffff00", "#ff0000"] {
            for mode in [ThemeMode::Dark, ThemeMode::Light] {
                let p = Config { accent: a.into(), theme_mode: mode, ..Default::default() }.palette(true);
                assert!(p.link.contrast(p.surface) >= 4.5, "{a} {mode:?} {}", p.link.contrast(p.surface));
            }
        }
    }
}
