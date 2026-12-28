//! What sort of thing a file is, judged by its extension.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use super::reg;

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Default)]
#[repr(u8)]
pub enum Kind {
    Folder,
    Image,
    Video,
    Audio,
    Pdf,
    Document,
    Sheet,
    Slides,
    Text,
    Code,
    Data,
    Web,
    Archive,
    App,
    Installer,
    Shortcut,
    Font,
    Model,
    DiskImage,
    Ebook,
    Mail,
    Database,
    System,
    #[default]
    Other,
}

impl Kind {
    /// Plural, for group headings and search filters.
    pub fn title(self) -> &'static str {
        match self {
            Kind::Folder => "Folders",
            Kind::Image => "Images",
            Kind::Video => "Videos",
            Kind::Audio => "Audio",
            Kind::Pdf => "PDFs",
            Kind::Document => "Documents",
            Kind::Sheet => "Spreadsheets",
            Kind::Slides => "Presentations",
            Kind::Text => "Text",
            Kind::Code => "Code",
            Kind::Data => "Data",
            Kind::Web => "Web pages",
            Kind::Archive => "Archives",
            Kind::App => "Apps",
            Kind::Installer => "Installers",
            Kind::Shortcut => "Shortcuts",
            Kind::Font => "Fonts",
            Kind::Model => "3D models",
            Kind::DiskImage => "Disk images",
            Kind::Ebook => "Books",
            Kind::Mail => "Mail",
            Kind::Database => "Databases",
            Kind::System => "System files",
            Kind::Other => "Other",
        }
    }

    /// Reads a word typed in a search filter, such as `type:image`.
    pub fn from_word(w: &str) -> Option<&'static [Kind]> {
        Some(match w {
            "folder" | "folders" | "dir" => &[Kind::Folder],
            "image" | "images" | "picture" | "pictures" | "photo" | "photos" | "pic" => &[Kind::Image],
            "video" | "videos" | "movie" | "movies" => &[Kind::Video],
            "audio" | "music" | "sound" | "song" | "songs" => &[Kind::Audio],
            "pdf" | "pdfs" => &[Kind::Pdf],
            "doc" | "docs" | "document" | "documents" => &[Kind::Document, Kind::Pdf, Kind::Text, Kind::Sheet, Kind::Slides, Kind::Ebook],
            "sheet" | "sheets" | "spreadsheet" | "spreadsheets" => &[Kind::Sheet],
            "slides" | "presentation" | "presentations" => &[Kind::Slides],
            "text" => &[Kind::Text],
            "code" | "source" => &[Kind::Code, Kind::Web],
            "archive" | "archives" | "zip" => &[Kind::Archive],
            "app" | "apps" | "exe" | "program" | "programs" => &[Kind::App, Kind::Installer],
            "font" | "fonts" => &[Kind::Font],
            "book" | "books" | "ebook" | "ebooks" => &[Kind::Ebook],
            "data" => &[Kind::Data, Kind::Database],
            "installer" | "installers" | "setup" => &[Kind::Installer],
            "diskimage" | "iso" => &[Kind::DiskImage],
            "system" => &[Kind::System],
            _ => return None,
        })
    }

    /// Kinds Windows can usually make a picture of.
    pub fn has_thumbnail(self) -> bool {
        matches!(self, Kind::Image | Kind::Video | Kind::Pdf | Kind::Document | Kind::Sheet | Kind::Slides | Kind::Audio | Kind::Model | Kind::Ebook | Kind::Font)
    }
    /// Files that carry their own icon.
    pub fn has_own_icon(self) -> bool {
        matches!(self, Kind::App | Kind::Installer | Kind::Shortcut)
    }
    /// Pictures, sound and the like, which hold no words to search for.
    pub fn is_media(self) -> bool {
        matches!(self, Kind::Image | Kind::Video | Kind::Audio | Kind::Archive | Kind::App | Kind::Installer | Kind::Font | Kind::Model | Kind::DiskImage | Kind::System)
    }
    pub fn is_text(self) -> bool {
        matches!(self, Kind::Text | Kind::Code | Kind::Data | Kind::Web)
    }
}

/// The same as [`Kind::from_word`], as plain numbers for the search code.
pub fn numbers(w: &str) -> Option<&'static [u8]> {
    // A `Kind` is one byte, so a slice of them can be read as bytes.
    Kind::from_word(w).map(|k| unsafe { std::slice::from_raw_parts(k.as_ptr() as *const u8, k.len()) })
}

/// The kind for a file extension without its dot, in any case.
pub fn of(ext: &[u8]) -> Kind {
    let mut buf = [0u8; 12];
    if ext.is_empty() || ext.len() > buf.len() {
        return Kind::Other;
    }
    let low = &mut buf[..ext.len()];
    low.copy_from_slice(ext);
    low.make_ascii_lowercase();
    match &*low {
        b"jpg" | b"jpeg" | b"jpe" | b"jfif" | b"png" | b"gif" | b"bmp" | b"webp" | b"tif" | b"tiff" | b"heic" | b"heif" | b"avif" | b"ico" | b"svg" | b"psd" | b"psb" | b"ai" | b"eps" | b"raw" | b"dng" | b"cr2" | b"cr3" | b"nef" | b"arw" | b"orf" | b"rw2" | b"raf" | b"jxl" | b"jxr" | b"wdp" | b"dds" | b"tga" | b"exr" | b"hdr" | b"xcf" | b"kra" | b"cur" | b"icns" | b"emf" | b"wmf" | b"fig" | b"sketch" | b"xd" | b"indd" | b"qoi" => Kind::Image,
        b"mp4" | b"mkv" | b"mov" | b"avi" | b"webm" | b"wmv" | b"m4v" | b"flv" | b"mpg" | b"mpeg" | b"3gp" | b"mts" | b"m2ts" | b"vob" | b"ogv" | b"prproj" | b"aep" | b"srt" | b"vtt" | b"ass" => Kind::Video,
        b"mp3" | b"wav" | b"flac" | b"m4a" | b"aac" | b"ogg" | b"opus" | b"wma" | b"aif" | b"aiff" | b"alac" | b"mid" | b"midi" | b"flp" | b"m3u" | b"m3u8" | b"als" | b"amr" => Kind::Audio,
        b"pdf" => Kind::Pdf,
        b"doc" | b"docx" | b"docm" | b"dot" | b"dotx" | b"odt" | b"rtf" | b"pages" | b"wps" | b"tex" | b"gdoc" | b"xps" | b"oxps" | b"one" => Kind::Document,
        b"xls" | b"xlsx" | b"xlsm" | b"xlsb" | b"ods" | b"numbers" | b"csv" | b"tsv" | b"gsheet" | b"xltx" => Kind::Sheet,
        b"ppt" | b"pptx" | b"pptm" | b"odp" | b"key" | b"pps" | b"ppsx" | b"gslides" | b"potx" => Kind::Slides,
        b"txt" | b"md" | b"markdown" | b"log" | b"nfo" | b"readme" | b"rst" | b"adoc" | b"org" | b"me" => Kind::Text,
        b"rs" | b"c" | b"h" | b"cpp" | b"cc" | b"cxx" | b"hpp" | b"hh" | b"cs" | b"java" | b"kt" | b"kts" | b"py" | b"pyw" | b"ipynb" | b"js" | b"mjs" | b"cjs" | b"ts" | b"tsx" | b"jsx" | b"go" | b"rb" | b"php" | b"swift" | b"m" | b"mm" | b"r" | b"rmd" | b"jl" | b"lua" | b"pl" | b"pm" | b"sh" | b"bash" | b"zsh" | b"fish" | b"ps1" | b"psm1" | b"psd1" | b"bat" | b"cmd" | b"vb" | b"vbs" | b"asm" | b"s" | b"dart" | b"scala" | b"clj" | b"ex" | b"exs" | b"erl" | b"hs" | b"ml" | b"fs" | b"fsx" | b"zig" | b"nim" | b"v" | b"sv" | b"vhd" | b"glsl" | b"hlsl" | b"wgsl" | b"vert" | b"frag" | b"cu" | b"cuh" | b"gd" | b"sol" | b"vue" | b"svelte" | b"astro" | b"sql" | b"gradle" | b"cmake" | b"mk" | b"makefile" | b"dockerfile" | b"sln" | b"csproj" | b"vcxproj" | b"rc" | b"idl" | b"proto" | b"graphql" | b"tf" => Kind::Code,
        b"json" | b"jsonc" | b"json5" | b"jsonl" | b"ndjson" | b"xml" | b"yaml" | b"yml" | b"toml" | b"ini" | b"cfg" | b"conf" | b"config" | b"env" | b"properties" | b"plist" | b"reg" | b"lock" | b"parquet" | b"arrow" | b"npy" | b"npz" | b"mat" | b"h5" | b"hdf5" | b"pkl" | b"geojson" | b"kml" | b"gpx" | b"vcf" | b"ics" | b"editorconfig" | b"gitignore" | b"gitattributes" => Kind::Data,
        b"html" | b"htm" | b"xhtml" | b"mhtml" | b"mht" | b"css" | b"scss" | b"sass" | b"less" | b"url" | b"webmanifest" => Kind::Web,
        b"zip" | b"7z" | b"rar" | b"tar" | b"gz" | b"tgz" | b"bz2" | b"tbz2" | b"xz" | b"txz" | b"zst" | b"tzst" | b"lz" | b"lz4" | b"lzma" | b"br" | b"cab" | b"jar" | b"war" | b"zipx" | b"arj" | b"z" => Kind::Archive,
        b"exe" | b"com" | b"scr" | b"apk" | b"appimage" | b"ipa" => Kind::App,
        b"msi" | b"msix" | b"appx" | b"msixbundle" | b"appxbundle" | b"msp" | b"deb" | b"rpm" | b"pkg" | b"dmg" => Kind::Installer,
        b"lnk" | b"appref-ms" | b"website" => Kind::Shortcut,
        b"ttf" | b"otf" | b"ttc" | b"woff" | b"woff2" | b"fon" | b"eot" => Kind::Font,
        b"obj" | b"stl" | b"fbx" | b"gltf" | b"glb" | b"blend" | b"3ds" | b"dae" | b"ply" | b"usdz" | b"3mf" | b"step" | b"stp" | b"iges" | b"dwg" | b"dxf" | b"skp" | b"sldprt" | b"sldasm" | b"f3d" | b"max" | b"c4d" => Kind::Model,
        b"iso" | b"img" | b"vhdx" | b"vmdk" | b"vdi" | b"qcow2" | b"wim" | b"esd" => Kind::DiskImage,
        b"epub" | b"mobi" | b"azw" | b"azw3" | b"fb2" | b"djvu" | b"cbz" | b"cbr" => Kind::Ebook,
        b"eml" | b"msg" | b"pst" | b"ost" | b"mbox" => Kind::Mail,
        b"db" | b"sqlite" | b"sqlite3" | b"db3" | b"mdb" | b"accdb" | b"mdf" | b"ldf" | b"dbf" => Kind::Database,
        b"dll" | b"sys" | b"drv" | b"ocx" | b"cpl" | b"mui" | b"msc" | b"cat" | b"inf" | b"dat" | b"bin" | b"tmp" | b"bak" | b"old" | b"dmp" | b"etl" | b"evtx" | b"pdb" | b"lib" | b"exp" | b"o" | b"a" | b"so" | b"rlib" | b"rmeta" | b"d" | b"pyc" | b"class" | b"node" | b"wasm" => Kind::System,
        _ => Kind::Other,
    }
}

thread_local! {
    static NAMES: RefCell<HashMap<Box<[u8]>, Rc<str>>> = RefCell::default();
}

/// "PNG image", "Word document". Asks the registry about types this list doesn't cover.
pub fn type_name(kind: Kind, ext: &[u8]) -> Rc<str> {
    if kind == Kind::Folder {
        return "Folder".into();
    }
    if ext.is_empty() {
        return "File".into();
    }
    let low = ext.to_ascii_lowercase().into_boxed_slice();
    NAMES.with_borrow_mut(|m| {
        // Folders full of odd extensions must not grow this without limit.
        if m.len() > 2000 {
            m.clear();
        }
        m.entry(low).or_insert_with_key(|low| describe(kind, &String::from_utf8_lossy(low)).into()).clone()
    })
}

fn describe(kind: Kind, ext: &str) -> String {
    let fixed = match ext {
        "doc" | "docx" | "docm" => "Word document",
        "xls" | "xlsx" | "xlsm" | "xlsb" => "Excel workbook",
        "ppt" | "pptx" | "pptm" => "PowerPoint presentation",
        "pdf" => "PDF document",
        "txt" => "Text document",
        "md" | "markdown" => "Markdown document",
        "log" => "Log file",
        "exe" => "Application",
        "msi" => "Windows installer",
        "lnk" => "Shortcut",
        "url" => "Web link",
        "zip" => "ZIP archive",
        "rar" => "RAR archive",
        "7z" => "7-Zip archive",
        "jpg" | "jpeg" | "jfif" => "JPEG image",
        "svg" => "SVG drawing",
        "html" | "htm" => "Web page",
        "js" | "mjs" | "cjs" => "JavaScript file",
        "ts" => "TypeScript file",
        "tsx" => "TypeScript React file",
        "jsx" => "JavaScript React file",
        "rs" => "Rust source file",
        "py" => "Python file",
        "ipynb" => "Jupyter notebook",
        "c" | "h" => "C source file",
        "cpp" | "hpp" | "cc" | "cxx" => "C++ source file",
        "cs" => "C# source file",
        "java" => "Java source file",
        "go" => "Go source file",
        "css" => "Style sheet",
        "sh" | "bash" => "Shell script",
        "ps1" => "PowerShell script",
        "bat" | "cmd" => "Batch file",
        "json" => "JSON file",
        "yaml" | "yml" => "YAML file",
        "toml" => "TOML file",
        "xml" => "XML file",
        "csv" => "CSV table",
        "ini" | "cfg" | "conf" => "Settings file",
        "dll" => "Library",
        "iso" => "Disk image",
        "psd" => "Photoshop document",
        "ai" => "Illustrator document",
        _ => "",
    };
    if !fixed.is_empty() {
        return fixed.into();
    }
    let up = ext.to_uppercase();
    let word = match kind {
        Kind::Image => "image",
        Kind::Video => "video",
        Kind::Audio => "audio",
        Kind::Archive => "archive",
        Kind::Font => "font",
        Kind::Model => "3D model",
        Kind::Ebook => "book",
        Kind::DiskImage => "disk image",
        _ => "",
    };
    if !word.is_empty() {
        return format!("{up} {word}");
    }
    // A program that registered this type usually named it well.
    let known = reg::text(reg::HKEY_CLASSES_ROOT, &format!(".{ext}"), "").and_then(|id| reg::text(reg::HKEY_CLASSES_ROOT, &id, "")).filter(|s| !s.is_empty() && s.len() < 60 && !s.starts_with('@'));
    known.unwrap_or_else(|| format!("{up} file"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(of(b"PNG"), Kind::Image);
        assert_eq!(of(b"rs"), Kind::Code);
        assert_eq!(of(b""), Kind::Other);
        assert_eq!(of(b"averyverylongextension"), Kind::Other);
        assert_eq!(&*type_name(Kind::Image, b"PNG"), "PNG image");
        assert_eq!(&*type_name(Kind::Document, b"docx"), "Word document");
        assert_eq!(&*type_name(Kind::Other, b"zqx9"), "ZQX9 file");
    }
}
