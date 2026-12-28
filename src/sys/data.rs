//! What programs hand to each other: the clipboard, and the same kinds of data in a drag.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Duration;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::*;
use windows::Win32::UI::Shell::*;

use super::png;
use super::wide::{until_null, Wide};

/// Something that was copied, or is being dragged.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum Data {
    #[default]
    Nothing,
    Files {
        paths: Vec<PathBuf>,
        /// Cut rather than copied, so pasting moves them.
        cut: bool,
    },
    /// Files that exist only inside another program, such as attachments in Outlook: names, and
    /// what is in them.
    Loose(Vec<(String, Vec<u8>)>),
    /// A picture, as the bytes of a PNG file.
    Picture(Vec<u8>),
    Link { url: String, title: String },
    Text(String),
}

/// The window clipboard contents belong to.
pub static OWNER: AtomicIsize = AtomicIsize::new(0);

pub fn format(name: PCWSTR) -> u16 {
    unsafe { RegisterClipboardFormatW(name) as u16 }
}
pub fn effect_format() -> u16 {
    format(w!("Preferred DropEffect"))
}

/// The list of paths behind `CF_HDROP`.
pub fn hdrop(paths: &[PathBuf]) -> Vec<u8> {
    // DROPFILES: offset of the names, a point, a flag nobody uses, and "names are UTF-16".
    let mut out: Vec<u8> = Vec::new();
    for n in [20u32, 0, 0, 0, 1] {
        out.extend_from_slice(&n.to_le_bytes());
    }
    for p in paths {
        let w = Wide::new(p.as_os_str());
        out.extend(w.as_slice().iter().chain([&0]).flat_map(|c| c.to_le_bytes()));
    }
    out.extend([0, 0]);
    out
}

fn text_bytes(s: &str) -> Vec<u8> {
    s.encode_utf16().chain([0]).flat_map(|c| c.to_le_bytes()).collect()
}
fn wide_of(b: &[u8]) -> Vec<u16> {
    b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()
}

/// Bytes in memory that Windows can pass on.
pub unsafe fn global(b: &[u8]) -> windows::core::Result<HGLOBAL> {
    let h = GlobalAlloc(GMEM_MOVEABLE, b.len().max(1))?;
    let p = GlobalLock(h) as *mut u8;
    if p.is_null() {
        let _ = GlobalFree(Some(h));
        return Err(E_OUTOFMEMORY.into());
    }
    std::ptr::copy_nonoverlapping(b.as_ptr(), p, b.len());
    let _ = GlobalUnlock(h);
    Ok(h)
}
pub unsafe fn bytes_of(h: HGLOBAL) -> Vec<u8> {
    let (n, p) = (GlobalSize(h), GlobalLock(h) as *const u8);
    if p.is_null() {
        return Vec::new();
    }
    let v = std::slice::from_raw_parts(p, n).to_vec();
    let _ = GlobalUnlock(h);
    v
}

struct Open;
impl Open {
    /// Another program may have it open for a moment.
    fn new() -> Option<Open> {
        let h = OWNER.load(Ordering::Relaxed);
        for i in 0..12 {
            if unsafe { OpenClipboard((h != 0).then_some(HWND(h as *mut _))) }.is_ok() {
                return Some(Open);
            }
            std::thread::sleep(Duration::from_millis(4 + i * 3));
        }
        None
    }
}
impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

fn put(items: &[(u16, Vec<u8>)]) -> bool {
    let Some(_open) = Open::new() else { return false };
    unsafe {
        if EmptyClipboard().is_err() {
            return false;
        }
        for (f, b) in items {
            let Ok(h) = global(b) else { return false };
            // On success the memory belongs to Windows.
            if SetClipboardData(*f as u32, Some(HANDLE(h.0))).is_err() {
                let _ = GlobalFree(Some(h));
                return false;
            }
        }
    }
    true
}

/// Puts something on the clipboard. Returns whether that worked.
pub fn set(d: &Data) -> bool {
    match d {
        Data::Nothing => put(&[]),
        Data::Files { paths, cut } => {
            let effect = if *cut { DROPEFFECT_MOVE.0 } else { DROPEFFECT_COPY.0 | DROPEFFECT_LINK.0 };
            put(&[(CF_HDROP.0, hdrop(paths)), (effect_format(), effect.to_le_bytes().to_vec())])
        }
        Data::Text(s) => put(&[(CF_UNICODETEXT.0, text_bytes(s))]),
        Data::Picture(p) => put(&[(format(w!("PNG")), p.clone())]),
        Data::Link { url, .. } => put(&[(CF_UNICODETEXT.0, text_bytes(url))]),
        Data::Loose(_) => false,
    }
}

/// Whether there is anything that could be pasted into a folder. Quick enough for every menu.
pub fn has_something() -> bool {
    let all = [CF_HDROP.0, CF_UNICODETEXT.0, CF_DIB.0, format(w!("PNG")), format(w!("FileGroupDescriptorW"))];
    all.iter().any(|f| unsafe { IsClipboardFormatAvailable(*f as u32) }.is_ok())
}
/// Counts changes to the clipboard, by any program.
pub fn sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

pub fn text() -> Option<String> {
    let _open = Open::new()?;
    unsafe {
        let h = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
        Some(until_null(&wide_of(&bytes_of(HGLOBAL(h.0)))))
    }
}

/// What is on the clipboard. Needs OLE on this thread.
pub fn get() -> Data {
    unsafe { OleGetClipboard().map(|d| read(&d)).unwrap_or_default() }
}

fn etc(f: u16, index: i32, tymed: TYMED) -> FORMATETC {
    FORMATETC { cfFormat: f, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: index, tymed: tymed.0 as u32 }
}

/// One format as bytes.
unsafe fn fetch(d: &IDataObject, f: u16, index: i32) -> Option<Vec<u8>> {
    let either = TYMED(TYMED_HGLOBAL.0 | TYMED_ISTREAM.0);
    // Some programs only answer when asked for exactly the one way they support.
    let mut m = [either, TYMED_HGLOBAL, TYMED_ISTREAM].into_iter().find_map(|t| d.GetData(&etc(f, index, t)).ok())?;
    let out = match TYMED(m.tymed as i32) {
        TYMED_HGLOBAL => Some(bytes_of(m.u.hGlobal)),
        TYMED_ISTREAM => m.u.pstm.as_ref().map(|s| {
            let _ = s.Seek(0, STREAM_SEEK_SET, None);
            let mut out = Vec::new();
            let mut buf = vec![0u8; 256 * 1024];
            loop {
                let mut n = 0;
                let r = s.Read(buf.as_mut_ptr() as *mut _, buf.len() as u32, Some(&mut n));
                out.extend_from_slice(&buf[..n as usize]);
                if n == 0 || r.is_err() {
                    break;
                }
            }
            out
        }),
        _ => None,
    };
    ReleaseStgMedium(&mut m);
    out
}
unsafe fn has(d: &IDataObject, f: u16) -> bool {
    [TYMED_HGLOBAL, TYMED_ISTREAM].iter().any(|t| d.QueryGetData(&etc(f, -1, *t)).is_ok())
}

/// Only the paths, which is all that is needed while something is still being dragged.
pub fn paths(d: &IDataObject) -> Vec<PathBuf> {
    unsafe { fetch(d, CF_HDROP.0, -1).map(|b| parse_hdrop(&b)).unwrap_or_default() }
}

fn parse_hdrop(b: &[u8]) -> Vec<PathBuf> {
    if b.len() < 20 {
        return Vec::new();
    }
    let n = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as usize;
    let names = b.get(n(0)..).unwrap_or_default();
    let wide: Vec<u16> = if n(16) != 0 { wide_of(names) } else { names.iter().map(|c| *c as u16).collect() };
    wide.split(|c| *c == 0).take_while(|s| !s.is_empty()).map(|s| PathBuf::from(<std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(s))).collect()
}

/// Whether a drag carries anything a folder can take.
pub fn usable(d: &IDataObject) -> bool {
    let all = [CF_HDROP.0, format(w!("FileGroupDescriptorW")), format(w!("PNG")), CF_DIB.0, format(w!("UniformResourceLocatorW")), CF_UNICODETEXT.0];
    all.iter().any(|f| unsafe { has(d, *f) })
}

pub fn read(d: &IDataObject) -> Data {
    unsafe {
        let files = paths(d);
        if !files.is_empty() {
            let effect = fetch(d, effect_format(), -1).filter(|b| b.len() >= 4).map(|b| u32::from_le_bytes(b[..4].try_into().unwrap())).unwrap_or(0);
            return Data::Files { paths: files, cut: effect & DROPEFFECT_MOVE.0 != 0 && effect & DROPEFFECT_COPY.0 == 0 };
        }
        if let Some(b) = fetch(d, format(w!("FileGroupDescriptorW")), -1) {
            let loose = loose(d, &b);
            if !loose.is_empty() {
                return Data::Loose(loose);
            }
        }
        if let Some(png) = fetch(d, format(w!("PNG")), -1).filter(|b| b.starts_with(b"\x89PNG")) {
            return Data::Picture(png);
        }
        let text = fetch(d, CF_UNICODETEXT.0, -1).map(|b| until_null(&wide_of(&b)));
        // A cell range in Excel is both text and picture. The text is what people mean.
        if text.as_ref().is_none_or(|t| t.trim().is_empty()) {
            if let Some(png) = fetch(d, CF_DIB.0, -1).and_then(|b| dib_to_png(&b)) {
                return Data::Picture(png);
            }
        }
        if let Some(url) = fetch(d, format(w!("UniformResourceLocatorW")), -1).map(|b| until_null(&wide_of(&b))).filter(|u| u.contains("://")) {
            // Browsers put the title after the address.
            let title = text.and_then(|t| t.lines().map(str::trim).find(|l| !l.is_empty() && !l.contains("://")).map(String::from)).unwrap_or_default();
            return Data::Link { url, title };
        }
        match text {
            Some(t) if !t.is_empty() => Data::Text(t),
            _ => Data::Nothing,
        }
    }
}

/// Files out of another program's memory.
unsafe fn loose(d: &IDataObject, list: &[u8]) -> Vec<(String, Vec<u8>)> {
    const ONE: usize = std::mem::size_of::<FILEDESCRIPTORW>();
    let contents = format(w!("FileContents"));
    let n = list.get(..4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap())) as usize;
    let mut out = Vec::new();
    for i in 0..n.min(2000) {
        let Some(b) = list.get(4 + i * ONE..4 + (i + 1) * ONE) else { break };
        let f: FILEDESCRIPTORW = std::ptr::read_unaligned(b.as_ptr() as *const _);
        let (attrs, raw) = (f.dwFileAttributes, f.cFileName);
        // Never outside the folder it is dropped on, whatever the other program says.
        let name = until_null(&raw).rsplit(['\\', '/']).next().unwrap_or_default().trim().to_string();
        if name.is_empty() || attrs & 0x10 != 0 {
            continue;
        }
        if let Some(b) = fetch(d, contents, i as i32) {
            out.push((name, b));
        }
    }
    out
}

/// A Windows bitmap without its file header, as a PNG file.
unsafe fn dib_to_png(b: &[u8]) -> Option<Vec<u8>> {
    if b.len() < 40 {
        return None;
    }
    let n = |i: usize| i32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    let (head, w, h) = (n(0) as usize, n(4), n(8));
    let (bits, packed, used) = (n(14) >> 16 & 0xffff, n(16), n(32) as usize);
    let bits = if bits == 0 { u16::from_le_bytes([b[14], b[15]]) as i32 } else { bits };
    if w <= 0 || h == 0 || w > 32_000 || h.abs() > 32_000 || head < 40 {
        return None;
    }
    // After the header come masks for the channels, or a table of colours.
    let masks = if head == 40 && packed == 3 { 12 } else { 0 };
    let colors = if bits <= 8 { (if used == 0 { 1 << bits } else { used }) * 4 } else { 0 };
    let data = b.get(head + masks + colors..)?;
    let rows = h.unsigned_abs();
    let info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: 40, biWidth: w, biHeight: -(rows as i32), biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
    let dc = CreateCompatibleDC(None);
    let mut px: *mut core::ffi::c_void = std::ptr::null_mut();
    let bmp = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut px, None, 0).ok()?;
    let old = SelectObject(dc, bmp.into());
    let done = SetDIBitsToDevice(dc, 0, 0, w as u32, rows, 0, 0, 0, rows, data.as_ptr() as *const _, b.as_ptr() as *const _, DIB_RGB_COLORS);
    let _ = GdiFlush();
    let out = (done != 0).then(|| {
        let px: Vec<u32> = std::slice::from_raw_parts(px as *const u32, w as usize * rows as usize).iter().map(|p| p | 0xff00_0000).collect();
        png::encode(w as u32, rows, &px).ok()
    });
    SelectObject(dc, old);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(dc);
    out.flatten()
}

/// A name for text that was pasted into a folder, chosen by what it looks like.
pub fn name_for(text: &str) -> (&'static str, String) {
    let t = text.trim();
    let one = !t.contains('\n');
    if one && (t.starts_with("http://") || t.starts_with("https://")) && !t.contains(' ') {
        return ("url", format!("[InternetShortcut]\r\nURL={t}\r\n"));
    }
    if (t.starts_with('{') || t.starts_with('[')) && serde_json::from_str::<serde_json::Value>(t).is_ok() {
        return ("json", t.into());
    }
    let low = t.get(..t.len().min(400)).unwrap_or("").to_ascii_lowercase();
    if low.starts_with("<!doctype html") || low.starts_with("<html") {
        return ("html", text.into());
    }
    if low.starts_with("<svg") {
        return ("svg", text.into());
    }
    if low.starts_with("<?xml") {
        return ("xml", text.into());
    }
    let marks = t.lines().filter(|l| l.starts_with("# ") || l.starts_with("## ") || l.starts_with("- ") || l.starts_with("* ") || l.starts_with("```") || l.starts_with("> ") || l.starts_with("| ")).count();
    if marks >= 2 && t.lines().any(|l| l.starts_with('#') || l.starts_with("```") || l.starts_with("| ")) {
        return ("md", text.into());
    }
    ("txt", text.into())
}

/// Saves data that isn't files yet into a folder. Returns what was made.
pub fn save(d: Data, dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let put = |name: &str, b: &[u8]| {
        let p = fileops::free_name(&dir.join(name));
        std::fs::write(&p, b).map(|_| p)
    };
    Ok(match d {
        Data::Picture(png) => vec![put("Pasted picture.png", &png)?],
        Data::Text(t) => {
            let (ext, text) = name_for(&t);
            vec![put(&format!("Pasted text.{ext}"), text.as_bytes())?]
        }
        Data::Link { url, title } => {
            let mut name: String = title.chars().map(|c| if "\\/:*?\"<>|".contains(c) || c.is_control() { ' ' } else { c }).take(100).collect();
            name = name.split_whitespace().collect::<Vec<_>>().join(" ");
            if name.is_empty() {
                name = "Link".into();
            }
            vec![put(&format!("{name}.url"), format!("[InternetShortcut]\r\nURL={url}\r\n").as_bytes())?]
        }
        Data::Loose(files) => {
            let mut out = Vec::new();
            for (name, b) in files {
                let clean: String = name.chars().map(|c| if "\\/:*?\"<>|".contains(c) || c.is_control() { '_' } else { c }).collect();
                out.push(put(&clean, &b)?);
            }
            out
        }
        _ => Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_survive_the_clipboard_format() {
        let p: Vec<PathBuf> = vec!["C:\\a b\\é夏.txt".into(), "\\\\srv\\share\\x".into()];
        assert_eq!(parse_hdrop(&hdrop(&p)), p);
        assert!(parse_hdrop(&hdrop(&[])).is_empty());
        assert!(parse_hdrop(b"short").is_empty());
    }

    #[test]
    fn pasted_text_gets_a_fitting_type() {
        for (t, ext) in [
            ("https://example.com/x?y=1", "url"),
            ("see https://example.com", "txt"),
            ("{\"a\": 1}", "json"),
            ("{ not json }", "txt"),
            ("# Title\n\n- one\n- two", "md"),
            ("- milk\n- eggs", "txt"),
            ("<!DOCTYPE html><html></html>", "html"),
            ("hello", "txt"),
        ] {
            assert_eq!(name_for(t).0, ext, "{t}");
        }
    }

    #[test]
    fn bitmaps_become_pictures() {
        // 2 by 1, 24 bits: one red and one blue pixel, padded to four bytes per row.
        let mut b: Vec<u8> = Vec::new();
        for n in [40u32, 2, 1] {
            b.extend(n.to_le_bytes());
        }
        b.extend([1, 0, 24, 0]);
        b.extend([0u8; 24]);
        b.extend([0, 0, 255, 255, 0, 0, 0, 0]);
        let png = unsafe { dib_to_png(&b) }.expect("a picture");
        assert!(png.starts_with(b"\x89PNG"));
        assert!(unsafe { dib_to_png(&b[..30]) }.is_none());
    }

    #[test]
    fn saving_never_leaves_the_folder() {
        let dir = std::env::temp_dir().join(format!("data-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let made = save(Data::Loose(vec![("a:b?.txt".into(), b"1".to_vec()), ("a_b_.txt".into(), b"2".to_vec())]), &dir).unwrap();
        assert!(made.iter().all(|p| p.parent() == Some(dir.as_path()) && p.exists()));
        assert_eq!(made.len(), 2);
        assert_ne!(made[0], made[1]);
        let link = save(Data::Link { url: "https://x.y/".into(), title: "A / B: C".into() }, &dir).unwrap();
        assert_eq!(link[0].file_name().unwrap(), "A B C.url");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
