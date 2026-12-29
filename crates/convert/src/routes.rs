//! Which types can become which, and how to get there.

use super::{Target, Tools};

/// What does the work of one step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    Data,
    Image,
    /// Pages of a PDF as images.
    Pages,
    /// The text inside a document.
    Text,
    Svg,
    Font,
    Archive,
    Media,
    Web,
    Ffmpeg,
    Word,
    Excel,
    PowerPoint,
    Libre,
}

#[derive(Clone, Copy, Debug)]
pub struct Step {
    pub to: &'static str,
    pub engine: Engine,
    cost: u8,
}

const LABELS: &[(&str, &str)] = &[
    ("png", "PNG image"),
    ("jpg", "JPEG image"),
    ("bmp", "Bitmap image"),
    ("gif", "GIF animation"),
    ("tiff", "TIFF image"),
    ("ico", "Windows icon"),
    ("webp", "WebP image"),
    ("pdf", "PDF document"),
    ("docx", "Word document"),
    ("odt", "OpenDocument text"),
    ("rtf", "Rich text"),
    ("html", "Web page"),
    ("txt", "Plain text"),
    ("md", "Markdown"),
    ("py", "Python script"),
    ("pptx", "PowerPoint slides"),
    ("odp", "OpenDocument slides"),
    ("xlsx", "Excel workbook"),
    ("ods", "OpenDocument sheet"),
    ("csv", "CSV table"),
    ("tsv", "TSV table"),
    ("json", "JSON"),
    ("jsonl", "JSON lines"),
    ("yaml", "YAML"),
    ("vtt", "WebVTT subtitles"),
    ("srt", "SubRip subtitles"),
    ("woff", "Web font"),
    ("otf", "OpenType font"),
    ("ttf", "TrueType font"),
    ("zip", "ZIP archive"),
    ("7z", "7-Zip archive"),
    ("tar", "TAR archive"),
    ("tar.gz", "Gzip archive"),
    ("tar.xz", "XZ archive"),
    ("tar.zst", "Zstandard archive"),
    ("mp3", "MP3 audio"),
    ("m4a", "AAC audio"),
    ("wav", "WAV audio"),
    ("flac", "FLAC audio"),
    ("wma", "Windows Media audio"),
    ("ogg", "Ogg audio"),
    ("opus", "Opus audio"),
    ("mp4", "MP4 video"),
    ("wmv", "Windows Media video"),
    ("webm", "WebM video"),
    ("mkv", "Matroska video"),
];

const IMAGES: &[&str] = &["jpg", "png", "bmp", "gif", "tiff", "ico", "jxr", "dds"];
const RAW: &[&str] = &["cr2", "cr3", "dng", "nef", "arw", "orf", "rw2", "raf", "pef", "srw"];
const VIDEO: &[&str] = &["mp4", "m4v", "mov", "avi", "wmv", "mkv", "webm", "mpg", "3gp", "ts", "flv"];
const AUDIO: &[&str] = &["mp3", "m4a", "wav", "flac", "wma", "aac", "ogg", "opus", "aiff"];
/// What Media Foundation reads without extra codecs.
const WINDOWS_MEDIA: &[&str] = &["mp4", "m4v", "mov", "avi", "wmv", "mkv", "mpg", "3gp", "ts", "mp3", "m4a", "wav", "flac", "wma", "aac", "webm"];
const DOCS: &[&str] = &["docx", "doc", "docm", "dotx", "odt", "rtf"];
const SHEETS: &[&str] = &["xlsx", "xls", "xlsm", "xlsb", "ods"];
const SLIDES: &[&str] = &["pptx", "ppt", "pptm", "ppsx", "pps", "odp"];
const PACKED: &[&str] = &["zip", "7z", "tar", "tar.gz", "tar.xz", "tar.zst", "tar.bz2", "rar", "iso", "cab"];
const CODE: &[&str] = &[
    "txt", "log", "ini", "cfg", "conf", "xml", "yaml", "toml", "sql", "css", "scss", "js", "mjs", "ts", "tsx", "jsx", "py", "rs", "c", "h", "cpp", "hpp", "cs", "java", "kt", "go", "rb", "php", "swift",
    "lua", "sh", "ps1", "bat", "cmd", "r", "dart", "vue", "svelte",
];

/// One spelling per type.
pub fn normal(ext: &str) -> String {
    let e = ext.trim_start_matches('.').to_ascii_lowercase();
    let same = match e.as_str() {
        "jpeg" | "jpe" | "jfif" => "jpg",
        "tif" => "tiff",
        "htm" | "xhtml" => "html",
        "heif" | "hif" => "heic",
        "wdp" | "hdp" => "jxr",
        "markdown" | "mdown" | "mkd" => "md",
        "yml" => "yaml",
        "ndjson" => "jsonl",
        "tab" => "tsv",
        "mpeg" | "m2v" => "mpg",
        "m2ts" | "mts" => "ts-video",
        "oga" => "ogg",
        "aif" => "aiff",
        "tgz" => "tar.gz",
        "txz" => "tar.xz",
        "tzst" => "tar.zst",
        "tbz2" => "tar.bz2",
        _ => return e,
    };
    same.into()
}

/// Pictures that Windows only reads with an extension from its store.
pub fn needs_codec(ext: &str) -> bool {
    matches!(ext, "webp" | "heic" | "avif" | "jxl") || RAW.contains(&ext)
}

fn is_image(a: &str, t: &Tools) -> bool {
    IMAGES.contains(&a) || a == "webp" && t.webp || a == "heic" && t.heic || a == "avif" && t.avif || RAW.contains(&a) && t.raw
}

/// What a type can sensibly become, the most wanted first. What isn't possible here is left out
/// later.
fn wanted(a: &str, t: &Tools) -> &'static [&'static str] {
    match a {
        "svg" => &["png", "pdf", "jpg", "ico", "webp"],
        "pdf" => &["docx", "jpg", "png", "txt"],
        "md" => &["pdf", "docx", "html", "txt"],
        "html" => &["pdf", "docx", "md", "txt"],
        "ipynb" => &["py", "pdf", "html", "md"],
        "csv" | "tsv" => &["xlsx", "json", "csv", "tsv", "md", "html", "pdf", "ods", "jsonl"],
        "json" => &["csv", "xlsx", "yaml", "jsonl", "md", "html"],
        "jsonl" => &["json", "csv", "xlsx", "md"],
        "vcf" | "ics" => &["csv", "xlsx", "json"],
        "srt" => &["vtt", "txt"],
        "vtt" => &["srt", "txt"],
        "ttf" | "otf" => &["woff"],
        "woff" => &["ttf", "otf"],
        _ if is_image(a, t) => &["jpg", "png", "pdf", "webp", "ico", "gif", "bmp", "tiff"],
        _ if DOCS.contains(&a) => &["pdf", "docx", "txt", "html", "md", "odt", "rtf"],
        _ if SHEETS.contains(&a) => &["csv", "pdf", "xlsx", "json", "ods", "tsv", "html", "md"],
        _ if SLIDES.contains(&a) => &["pdf", "pptx", "jpg", "png", "odp"],
        _ if a == "ts-video" || a != "ts" && VIDEO.contains(&a) => &["mp4", "gif", "mp3", "webm", "mkv", "wmv", "m4a", "wav", "flac"],
        _ if AUDIO.contains(&a) => &["mp3", "wav", "m4a", "flac", "ogg", "opus", "wma"],
        _ if PACKED.contains(&a) => &["zip", "7z", "tar.gz", "tar.xz", "tar.zst", "tar"],
        "txt" => &["pdf", "docx", "html"],
        _ if CODE.contains(&a) => &["pdf", "html"],
        _ => &[],
    }
}

/// Every single step that starts at a type.
fn steps(a: &str, t: &Tools) -> Vec<Step> {
    let mut out = Vec::new();
    let mut add = |engine: Engine, cost: u8, to: &[&'static str]| {
        out.extend(to.iter().filter(|b| **b != a).map(|&to| Step { to, engine, cost }));
    };
    let video = a == "ts-video" || a != "ts" && VIDEO.contains(&a);
    match a {
        "csv" | "tsv" | "xlsx" | "json" | "jsonl" => add(Engine::Data, 1, &["csv", "tsv", "xlsx", "json", "jsonl", "md", "html"]),
        "ipynb" => add(Engine::Data, 1, &["py", "md", "html"]),
        "vcf" | "ics" => add(Engine::Data, 1, &["csv", "xlsx", "json"]),
        "srt" => add(Engine::Data, 1, &["vtt", "txt"]),
        "vtt" => add(Engine::Data, 1, &["srt", "txt"]),
        "md" => add(Engine::Data, 1, &["html"]),
        // Good enough for the words and their structure, and it needs no Word.
        "docx" | "docm" | "dotx" => add(Engine::Data, 3, &["md", "html", "txt"]),
        "rtf" => add(Engine::Data, 3, &["txt"]),
        "html" => add(Engine::Data, 1, &["md", "txt"]),
        "svg" => add(Engine::Svg, 2, &["png"]),
        "ttf" | "otf" => add(Engine::Font, 1, &["woff"]),
        "woff" => add(Engine::Font, 1, &["ttf", "otf"]),
        "pdf" => {
            add(Engine::Pages, 2, &["png", "jpg"]);
            add(Engine::Text, 2, &["txt"]);
        }
        _ => {}
    }
    if a == "json" {
        add(Engine::Data, 1, &["yaml"]);
    }
    if CODE.contains(&a) {
        add(Engine::Data, 1, &["html"]);
    }
    if is_image(a, t) {
        add(Engine::Image, 2, &["png", "jpg", "bmp", "gif", "tiff", "ico", "pdf"]);
        if t.ffmpeg.is_some() && matches!(a, "png" | "jpg" | "bmp" | "tiff") {
            add(Engine::Ffmpeg, 2, &["webp"]);
        }
    }
    if a == "html" && t.edge.is_some() {
        add(Engine::Web, 3, &["pdf"]);
    }
    if PACKED.contains(&a) {
        add(Engine::Archive, 1, &["zip", "7z", "tar", "tar.gz", "tar.xz", "tar.zst"]);
    }
    if WINDOWS_MEDIA.contains(&a) && a != "ts" || a == "ts-video" {
        add(Engine::Media, 4, &["mp3", "m4a", "wav", "flac", "wma"]);
        if video {
            add(Engine::Media, 4, &["mp4", "wmv", "gif"]);
        }
    }
    if t.ffmpeg.is_some() && (video || AUDIO.contains(&a)) {
        add(Engine::Ffmpeg, 3, &["mp3", "m4a", "wav", "flac", "ogg", "opus"]);
        if video {
            add(Engine::Ffmpeg, 3, &["mp4", "gif", "webm", "mkv"]);
        }
    }
    let written = DOCS.contains(&a) || matches!(a, "html" | "txt");
    if written {
        if t.word {
            add(Engine::Word, 5, &["pdf", "docx", "odt", "rtf", "html", "txt"]);
        }
        if t.libreoffice.is_some() {
            add(Engine::Libre, 6, &["pdf", "docx", "odt", "rtf", "html", "txt"]);
        }
    }
    if a == "pdf" && t.word {
        add(Engine::Word, 5, &["docx"]);
    }
    if SHEETS.contains(&a) || a == "csv" {
        if t.excel {
            add(Engine::Excel, 5, &["pdf", "xlsx", "ods"]);
        }
        if t.libreoffice.is_some() {
            add(Engine::Libre, 6, &["pdf", "xlsx", "ods"]);
        }
    }
    if SLIDES.contains(&a) {
        if t.powerpoint {
            add(Engine::PowerPoint, 5, &["pdf", "pptx", "odp"]);
        }
        if t.libreoffice.is_some() {
            add(Engine::Libre, 6, &["pdf", "pptx", "odp"]);
        }
    }
    out
}

/// What writes a file of the same type once more, only smaller.
fn again(a: &str) -> Option<Engine> {
    match a {
        "jpg" | "png" => Some(Engine::Image),
        "mp4" => Some(Engine::Media),
        _ => None,
    }
}

/// The cheapest way from one type to another, in at most three steps.
pub fn route(from: &str, to: &str, t: &Tools) -> Option<Vec<Step>> {
    let to = *wanted(from, t).iter().find(|w| **w == to)?;
    if from == to {
        return again(to).map(|engine| vec![Step { to, engine, cost: 1 }]);
    }
    let mut best: Option<(u32, Vec<Step>)> = None;
    search(from, to, t, 0, &mut Vec::new(), &mut best);
    best.map(|b| b.1)
}

fn search(a: &str, to: &str, t: &Tools, cost: u32, path: &mut Vec<Step>, best: &mut Option<(u32, Vec<Step>)>) {
    for s in steps(a, t) {
        let cost = cost + s.cost as u32;
        if best.as_ref().is_some_and(|b| b.0 <= cost) || path.iter().any(|p| p.to == s.to) {
            continue;
        }
        path.push(s);
        if s.to == to {
            *best = Some((cost, path.clone()));
        } else if path.len() < 3 && matches!(s.to, "html" | "pdf" | "png" | "xlsx" | "csv" | "docx") {
            // Turning a page into a picture and back again helps nobody.
            search(s.to, to, t, cost, path, best);
        }
        path.pop();
    }
}

pub fn targets(exts: &[&str], t: &Tools) -> Vec<Target> {
    let mut from: Vec<String> = exts.iter().map(|e| normal(e)).collect();
    from.sort();
    from.dedup();
    let Some(first) = from.first() else { return Vec::new() };
    let mut out = Vec::new();
    for &to in wanted(first, t) {
        // A type that is already the right one doesn't stop the others.
        let same = from.iter().all(|f| f == to);
        let routes: Vec<_> = from.iter().filter(|f| same || f.as_str() != to).map(|f| route(f, to, t)).collect();
        if routes.iter().any(Option::is_none) {
            continue;
        }
        let with = routes.iter().flatten().flatten().find_map(|s| match s.engine {
            Engine::Word => Some("Microsoft Word"),
            Engine::Excel => Some("Microsoft Excel"),
            Engine::PowerPoint => Some("PowerPoint"),
            Engine::Libre => Some("LibreOffice"),
            Engine::Web => Some("Microsoft Edge"),
            Engine::Ffmpeg => Some("FFmpeg"),
            _ => None,
        });
        out.push(Target {
            ext: to,
            label: LABELS.iter().find(|l| l.0 == to).map_or(to, |l| l.1),
            with,
            common: !same && out.iter().filter(|t: &&Target| t.common).count() < 3,
            again: same,
            has_quality: matches!(to, "jpg" | "webp" | "mp3" | "m4a" | "ogg" | "opus" | "mp4" | "wmv" | "webm" | "mkv"),
        });
    }
    out
}
