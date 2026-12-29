//! Everything the app can be told to do. Buttons, menus, shortcuts and the search box all go
//! through this one list, so each command has the same name and shortcut everywhere.

use crate::ui::glyph as g;

macro_rules! commands {
    ($($id:ident, $title:literal, $icon:expr, $keys:literal, $words:literal;)*) => {
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        pub enum Cmd { $($id,)* }

        impl Cmd {
            pub const ALL: &'static [Cmd] = &[$(Cmd::$id,)*];

            pub fn by_id(id: &str) -> Option<Cmd> {
                Self::ALL.iter().copied().find(|c| c.id() == id)
            }
            pub fn id(self) -> &'static str {
                match self { $(Cmd::$id => stringify!($id),)* }
            }
            pub fn title(self) -> &'static str {
                match self { $(Cmd::$id => $title,)* }
            }
            pub fn icon(self) -> char {
                match self { $(Cmd::$id => $icon,)* }
            }
            /// Default shortcuts, separated by spaces.
            pub fn keys(self) -> &'static str {
                match self { $(Cmd::$id => $keys,)* }
            }
            /// Other words people might search for.
            pub fn words(self) -> &'static str {
                match self { $(Cmd::$id => $words,)* }
            }
        }
    };
}

commands! {
    // Getting around
    Back, "Back", g::BACK, "Alt+Left Backspace", "previous";
    Forward, "Forward", g::FORWARD, "Alt+Right", "next";
    Up, "Up one folder", g::UP, "Alt+Up", "parent";
    Refresh, "Refresh", g::REFRESH, "F5 Ctrl+R", "reload";
    Home, "Go home", g::HOME, "Alt+Home", "start";
    EditPath, "Edit the address", g::RENAME, "Ctrl+L Alt+D F4", "path location bar";
    Search, "Search everything", g::SEARCH, "Ctrl+K Ctrl+P", "find files commands universal";
    FindHere, "Search in this folder", g::FILTER, "Ctrl+F F3", "find filter subfolders";
    Filters, "Search with filters", g::FILTER, "Ctrl+Shift+F", "advanced narrow refine kind date size type where flat subfolders everything below";
    NewTab, "New tab", g::ADD, "Ctrl+T", "";
    TabList, "All open tabs", g::DOWN, "", "list switch";
    CloseTab, "Close tab", g::CLOSE, "Ctrl+W Ctrl+F4", "";
    ReopenTab, "Reopen closed tab", g::UNDO, "Ctrl+Shift+T", "restore";
    NextTab, "Next tab", g::RIGHT, "Ctrl+Tab Ctrl+PageDown", "";
    PrevTab, "Previous tab", g::BACK, "Ctrl+Shift+Tab Ctrl+PageUp", "";
    DuplicateTab, "Duplicate tab", g::COPY, "", "clone";
    CloseOthers, "Close other tabs", g::CLOSE, "", "";
    NewWindow, "New window", g::NEW_WINDOW, "Ctrl+N", "";
    Split, "Split view", g::SPLIT, "Ctrl+Backslash F6", "dual pane two side by side";
    OtherPane, "Switch to the other side", g::SWAP, "Ctrl+Period", "dual pane focus";
    FocusSide, "Go to the sidebar", g::PANEL_LEFT, "Ctrl+0", "keyboard focus navigation places";
    Letters, "Click with the keyboard", g::KEYBOARD, "", "letters hints alt press";

    // Files
    Open, "Open", g::OPEN, "Enter", "";
    OpenInTab, "Open in new tab", g::NEW_WINDOW, "Ctrl+Enter", "";
    OpenBeside, "Open on the other side", g::SPLIT, "Ctrl+Shift+Enter", "split pane";
    OpenWith, "Open with\u{2026}", g::OPEN_WITH, "", "choose app program";
    OpenAdmin, "Run as administrator", g::SHIELD, "", "elevated uac";
    EditFile, "Open in editor", g::CODE, "F9", "code vscode notepad edit";
    Terminal, "Open terminal here", g::TERMINAL, "Ctrl+Backtick", "console powershell cmd shell";
    Reveal, "Show in its folder", g::FOLDER, "", "open location containing";
    InExplorer, "Open in Windows Explorer", g::APPS, "", "file explorer";
    Cut, "Cut", g::CUT, "Ctrl+X", "move";
    Copy, "Copy", g::COPY, "Ctrl+C Ctrl+Insert", "";
    Paste, "Paste", g::PASTE, "Ctrl+V Shift+Insert", "";
    PasteLink, "Paste as shortcut", g::LINK, "", "link";
    CopyPath, "Copy path", g::LINK, "Ctrl+Shift+C", "location address clipboard";
    CopyName, "Copy name", g::TEXT, "", "filename clipboard";
    CopyOther, "Copy to the other side", g::COPY, "F7", "split pane";
    MoveOther, "Move to the other side", g::MOVE, "F8", "split pane";
    Duplicate, "Duplicate", g::COPY, "Ctrl+D", "copy clone";
    Rename, "Rename", g::RENAME, "F2", "";
    BulkRename, "Rename many\u{2026}", g::TEXT, "Shift+F2", "batch pattern number replace";
    Delete, "Delete", g::DELETE, "Delete", "recycle bin trash remove";
    Erase, "Delete permanently", g::DELETE, "Shift+Delete", "forever remove";
    Undo, "Undo", g::UNDO, "Ctrl+Z", "";
    Redo, "Redo", g::REDO, "Ctrl+Y Ctrl+Shift+Z", "";
    NewFolder, "New folder", g::NEW_FOLDER, "Ctrl+Shift+N", "create directory";
    NewFile, "New file", g::PAGE, "Ctrl+Alt+N", "create text document";
    FolderFrom, "New folder with selection", g::NEW_FOLDER, "Ctrl+G", "group move into";
    SelectAll, "Select all", g::SELECT_ALL, "Ctrl+A", "";
    SelectNone, "Clear selection", g::CLOSE, "Ctrl+Shift+A", "deselect none";
    SelectInvert, "Invert selection", g::SWAP, "Ctrl+I", "opposite";
    SelectSame, "Select same type", g::SELECT_ALL, "", "extension similar";
    Properties, "Properties", g::INFO, "Alt+Enter", "details info attributes";
    WhoUses, "What\u{2019}s using this?", g::LOCK, "", "locked in use process unlock handle";
    KeepHere, "Always keep on this PC", g::PIN, "", "onedrive offline cloud download pin available";
    FreeUp, "Free up space", g::CLOUD, "", "onedrive online only cloud remove download";
    Hash, "Checksums", g::HASH, "", "sha256 md5 verify hash";
    Compare, "Compare\u{2026}", g::SPLIT, "Ctrl+Shift+D", "diff differences two files folders side by side";
    Scripts, "Run a script\u{2026}", g::PLAY, "Ctrl+Shift+R", "powershell python batch custom command program automate";
    QuickShare, "Share over Wi-Fi\u{2026}", g::SHARE, "Ctrl+Shift+L", "send phone qr code link local network quick nearby receive";

    // Archives and conversion
    Compress, "Compress to ZIP", g::ZIP, "Ctrl+Shift+X", "zip archive pack";
    CompressAs, "Compress\u{2026}", g::ZIP, "", "zip 7z tar password archive";
    Extract, "Extract here", g::ZIP, "Ctrl+E", "unzip unpack";
    LookInside, "Look inside", g::ZIP, "", "browse archive disk image";
    ExtractTo, "Extract to\u{2026}", g::ZIP, "", "unzip unpack";
    Convert, "Convert to\u{2026}", g::CONVERT, "Ctrl+Shift+E", "change type format export pdf png mp3 jpg";
    Shrink, "Smaller copy\u{2026}", g::PICTURE, "", "resize shrink compress picture photo video size email remove location camera";
    ToPdf, "Combine into one PDF", g::DOCUMENT, "", "merge join";
    SplitPdf, "Split PDF\u{2026}", g::CUT, "", "pages separate extract take apart";
    ToGif, "Make an animated GIF", g::PICTURE, "", "images frames";
    RotateLeft, "Rotate left", g::UNDO, "", "image turn";
    RotateRight, "Rotate right", g::ROTATE, "", "image turn";
    Wallpaper, "Set as desktop background", g::DESKTOP, "", "wallpaper picture";

    // Organising
    Pin, "Pin to sidebar", g::PIN, "Ctrl+Shift+P", "quick access favourite favorite bookmark";
    Unpin, "Unpin from sidebar", g::UNPIN, "", "quick access favourite favorite";
    TagMenu, "Tag\u{2026}", g::TAG, "Ctrl+J", "label colour color";
    TagNames, "Name the tags\u{2026}", g::TAG, "", "label colour color rename";
    FolderColor, "Folder colour\u{2026}", g::PALETTE, "", "color icon customize";
    Note, "Note\u{2026}", g::NOTE, "Ctrl+Shift+J", "write comment to-do todo list markdown remember";
    Shelve, "Add to shelf", g::SHELF, "Ctrl+B", "collect stash basket";
    ShowShelf, "Shelf", g::SHELF, "Ctrl+Shift+B", "collected basket show open";
    ShelfMove, "Move the shelf here", g::MOVE, "Alt+B", "collected basket everything";
    ShelfCopy, "Copy the shelf here", g::COPY, "Alt+Shift+B", "collected basket everything";
    ShelfZip, "Compress the shelf", g::ZIP, "", "collected basket zip archive";
    ShelfClear, "Empty the shelf", g::BROOM, "", "collected basket clear";
    Tidy, "Tidy up this folder\u{2026}", g::BROOM, "Ctrl+Shift+Y", "organise organize sort clean by type date rules automatic downloads";
    Duplicates, "Find duplicates here", g::STACK, "", "same identical copies";
    Space, "See what\u{2019}s taking up space", g::CHART, "Ctrl+U", "disk usage size treemap analyse storage";
    CopyTo, "Copy to\u{2026}", g::COPY, "Ctrl+Shift+M", "send folder choose destination";
    MoveTo, "Move to\u{2026}", g::MOVE, "Ctrl+M", "send folder choose destination cut paste relocate";
    MapDrive, "Connect a network drive\u{2026}", g::NETWORK, "", "map letter share shared folder smb nas server";
    SaveWorkspace, "Save tabs as a workspace\u{2026}", g::SAVE, "", "session";
    SaveSearch, "Save this search", g::SAVE, "", "smart folder";
    EmptyBin, "Empty the Recycle Bin", g::DELETE, "", "trash clear";
    Restore, "Restore", g::UNDO, "", "recycle bin undelete";

    // How things look
    AsDetails, "Details view", g::LIST, "Ctrl+1", "list columns table";
    AsTiles, "Tiles view", g::TILES, "Ctrl+2", "compact";
    AsGrid, "Grid view", g::GRID, "Ctrl+3", "icons thumbnails gallery large";
    AsColumns, "Columns view", g::BESIDE, "Ctrl+4", "miller finder folders side by side";
    Bigger, "Larger icons", g::ADD, "Ctrl+Equals Ctrl+Plus", "zoom in";
    Smaller, "Smaller icons", g::MINIMIZE, "Ctrl+Minus", "zoom out";
    SortMenu, "Sort and group", g::SORT, "", "order arrange";
    ViewMenu, "View", g::GRID, "", "layout";
    NewMenu, "New", g::ADD, "", "create";
    MoreMenu, "More", g::MORE, "", "";
    ContextMenu, "Show the menu", g::MORE, "Menu Shift+F10", "context right click";
    WindowsMenu, "More from Windows\u{2026}", g::APPS, "", "context menu classic other programs extensions";
    ColumnMenu, "Choose columns", g::COLUMNS, "", "";
    ToggleHidden, "Show hidden files", g::EYE, "Ctrl+H", "dotfiles invisible";
    ToggleExt, "Show file extensions", g::TEXT, "", "suffix";
    TogglePreview, "Preview pane", g::PANEL_RIGHT, "Ctrl+Shift+V Alt+P", "details side";
    ToggleSidebar, "Sidebar", g::PANEL_LEFT, "Ctrl+Shift+S", "navigation";
    QuickLook, "Quick look", g::EYE, "Space", "preview peek";
    FullScreen, "Full screen", g::FULLSCREEN, "F11", "";

    // The app itself
    Settings, "Settings", g::SETTINGS, "Ctrl+Comma", "preferences options";
    Themes, "Change theme", g::PALETTE, "", "colour color dark light appearance";
    NextTheme, "Next theme", g::PALETTE, "Ctrl+Shift+K", "colour color switch";
    Accounts, "Connect an account", g::CLOUD, "", "google drive onedrive gmail outlook github sign in login";
    Keyboard, "Keyboard shortcuts", g::KEYBOARD, "F1", "keys hotkeys help";
    DefaultApps, "Choose default apps", g::OPEN_WITH, "", "open with program association file types photos videos music formats";
    Integrate, "Make Sift the default", g::DESKTOP, "", "win+e replace explorer";
    CopyWindow, "Save a picture of this window", g::PICTURE, "", "screenshot";
    Quit, "Quit", g::CLOSE, "Ctrl+Q", "exit close";
}

/// A key press, with the modifiers that were held.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Key {
    /// A Windows virtual key code.
    pub code: u16,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

const NAMES: &[(&str, u16)] = &[
    ("Backspace", 0x08),
    ("Tab", 0x09),
    ("Enter", 0x0d),
    ("Escape", 0x1b),
    ("Space", 0x20),
    ("PageUp", 0x21),
    ("PageDown", 0x22),
    ("End", 0x23),
    ("Home", 0x24),
    ("Left", 0x25),
    ("Up", 0x26),
    ("Right", 0x27),
    ("Down", 0x28),
    ("Insert", 0x2d),
    ("Delete", 0x2e),
    ("Menu", 0x5d),
    ("Plus", 0x6b),
    ("Equals", 0xbb),
    ("Comma", 0xbc),
    ("Minus", 0xbd),
    ("Period", 0xbe),
    ("Slash", 0xbf),
    ("Backtick", 0xc0),
    ("Backslash", 0xdc),
    ("Semicolon", 0xba),
    ("Quote", 0xde),
    ("OpenBracket", 0xdb),
    ("CloseBracket", 0xdd),
    ("Num0", 0x60),
    ("Num1", 0x61),
    ("Num2", 0x62),
    ("Num3", 0x63),
    ("Num4", 0x64),
    ("Num5", 0x65),
    ("Num6", 0x66),
    ("Num7", 0x67),
    ("Num8", 0x68),
    ("Num9", 0x69),
    ("NumTimes", 0x6a),
    ("NumMinus", 0x6d),
    ("NumPoint", 0x6e),
    ("NumDivide", 0x6f),
];

impl Key {
    pub fn new(code: u16) -> Self {
        Self { code, ctrl: false, shift: false, alt: false }
    }
    /// Reads "Ctrl+Shift+N".
    pub fn parse(s: &str) -> Option<Key> {
        let mut k = Key::new(0);
        for part in s.split('+') {
            match part {
                "Ctrl" => k.ctrl = true,
                "Shift" => k.shift = true,
                "Alt" => k.alt = true,
                p => {
                    let b = p.as_bytes();
                    k.code = if let Some((_, c)) = NAMES.iter().find(|(n, _)| *n == p) {
                        *c
                    } else if b.len() == 1 && b[0].is_ascii_alphanumeric() {
                        b[0].to_ascii_uppercase() as u16
                    } else if let Some(n) = p.strip_prefix('F').and_then(|n| n.parse::<u16>().ok()).filter(|n| (1..=24).contains(n)) {
                        0x6f + n
                    } else {
                        return None;
                    };
                }
            }
        }
        (k.code != 0).then_some(k)
    }
    pub fn text(self) -> String {
        let mut s = String::new();
        for (on, n) in [(self.ctrl, "Ctrl+"), (self.alt, "Alt+"), (self.shift, "Shift+")] {
            if on {
                s.push_str(n);
            }
        }
        match self.code {
            c if (0x70..=0x87).contains(&c) => s.push_str(&format!("F{}", c - 0x6f)),
            c => match NAMES.iter().find(|(_, k)| *k == c) {
                Some((n, _)) => s.push_str(n),
                None => s.push(char::from_u32(c as u32).filter(|c| c.is_ascii_alphanumeric()).unwrap_or('?')),
            },
        }
        s
    }
    /// As shown in menus: symbols in place of words where they are clearer.
    pub fn label(self) -> String {
        let mut s = self.text();
        for (a, b) in [("Backslash", "\\"), ("Backtick", "`"), ("Comma", ","), ("Period", "."), ("Equals", "="), ("Minus", "-"), ("Slash", "/"), ("Delete", "Del"), ("PageUp", "PgUp"), ("PageDown", "PgDn"), ("Semicolon", ";"), ("Quote", "'"), ("OpenBracket", "["), ("CloseBracket", "]")] {
            s = s.replace(a, b);
        }
        s
    }
}

/// Which keys run which command, after the person's own changes.
pub struct Keymap(Vec<(Key, Cmd)>);

impl Keymap {
    pub fn new(custom: &std::collections::BTreeMap<String, String>) -> Self {
        let mut v: Vec<(Key, Cmd)> = Vec::new();
        // Custom keys go first, so they win over a default that uses the same combination.
        for own in [true, false] {
            for &c in Cmd::ALL {
                let mine = custom.get(c.id());
                if mine.is_some() == own {
                    v.extend(mine.map(String::as_str).unwrap_or(c.keys()).split_whitespace().filter_map(Key::parse).map(|k| (k, c)));
                }
            }
        }
        Self(v)
    }
    pub fn find(&self, k: Key) -> Option<Cmd> {
        self.0.iter().find(|(a, _)| *a == k).map(|(_, c)| *c)
    }
    /// The first shortcut for a command, for showing in menus.
    pub fn label(&self, c: Cmd) -> String {
        self.0.iter().find(|(k, d)| *d == c && self.find(*k) == Some(c)).map(|(k, _)| k.label()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_keys_parse_and_do_not_clash() {
        let mut seen = std::collections::HashMap::new();
        for &c in Cmd::ALL {
            for s in c.keys().split_whitespace() {
                let k = Key::parse(s).unwrap_or_else(|| panic!("{c:?}: {s}"));
                assert_eq!(Key::parse(&k.text()), Some(k), "{s}");
                if let Some(other) = seen.insert(k, c) {
                    panic!("{s} is used by both {other:?} and {c:?}");
                }
            }
        }
        assert!(Key::parse("Ctrl+").is_none() && Key::parse("Hyper+X").is_none() && Key::parse("F99").is_none());
    }

    #[test]
    fn custom_keys_win() {
        let custom = [("Copy".to_string(), "Ctrl+T".to_string())].into();
        let m = Keymap::new(&custom);
        assert_eq!(m.find(Key::parse("Ctrl+T").unwrap()), Some(Cmd::Copy));
        assert_eq!(m.find(Key::parse("Ctrl+C").unwrap()), None);
        assert_eq!(m.label(Cmd::NewTab), "", "a shadowed shortcut isn't shown");
        assert_eq!(m.label(Cmd::Copy), "Ctrl+T");
    }
}
