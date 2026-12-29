//! What programs hand to each other: the clipboard, and the same kinds of data in a drag.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Duration;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Globalization::{MultiByteToWideChar, CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::*;

use super::loose::Loose;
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
    /// Files that exist only inside another program, such as attachments in Outlook.
    Loose(Loose),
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
    unsafe { OleGetClipboard().map(|d| read(&d, false)).unwrap_or_default() }
}

pub(super) fn etc(f: u16, index: i32, tymed: TYMED) -> FORMATETC {
    FORMATETC { cfFormat: f, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: index, tymed: tymed.0 as u32 }
}

/// One format as bytes.
pub(super) unsafe fn fetch(d: &IDataObject, f: u16, index: i32) -> Option<Vec<u8>> {
    let either = TYMED(TYMED_HGLOBAL.0 | TYMED_ISTREAM.0);
    // Some programs only answer when asked for exactly the one way they support.
    let mut m = [either, TYMED_HGLOBAL, TYMED_ISTREAM].into_iter().find_map(|t| d.GetData(&etc(f, index, t)).ok())?;
    let out = match TYMED(m.tymed as i32) {
        TYMED_HGLOBAL => Some(bytes_of(m.u.hGlobal)),
        TYMED_ISTREAM => m.u.pstm.as_ref().and_then(|s| {
            let _ = s.Seek(0, STREAM_SEEK_SET, None);
            let mut out = Vec::new();
            let mut buf = vec![0u8; 256 * 1024];
            loop {
                let mut n = 0;
                // Half of something is worse than nothing.
                s.Read(buf.as_mut_ptr() as *mut _, buf.len() as u32, Some(&mut n)).ok().ok()?;
                out.extend_from_slice(&buf[..(n as usize).min(buf.len())]);
                if n == 0 {
                    break Some(out);
                }
            }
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
    let wide: Vec<u16> = if n(16) != 0 {
        wide_of(names)
    } else if names.is_empty() {
        Vec::new()
    } else {
        // ANSI CF_HDROP uses the active system code page, not Latin-1.
        let need = unsafe { MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), names, None) };
        if need <= 0 {
            return Vec::new();
        }
        let mut out = vec![0u16; need as usize];
        let got = unsafe { MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), names, Some(&mut out)) };
        out.truncate(got.max(0) as usize);
        out
    };
    wide.split(|c| *c == 0).take_while(|s| !s.is_empty()).map(|s| PathBuf::from(<std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(s))).collect()
}

/// Whether a drag carries anything a folder can take.
pub fn usable(d: &IDataObject) -> bool {
    let all = [CF_HDROP.0, format(w!("FileGroupDescriptorW")), format(w!("PNG")), CF_DIB.0, format(w!("UniformResourceLocatorW")), CF_UNICODETEXT.0];
    all.iter().any(|f| unsafe { has(d, *f) })
}

/// What it is, whether it was `dropped` on the window just now or is on the clipboard.
pub fn read(d: &IDataObject, dropped: bool) -> Data {
    unsafe {
        let files = paths(d);
        if !files.is_empty() {
            let effect = fetch(d, effect_format(), -1).filter(|b| b.len() >= 4).map(|b| u32::from_le_bytes(b[..4].try_into().unwrap())).unwrap_or(0);
            return Data::Files { paths: files, cut: effect & DROPEFFECT_MOVE.0 != 0 && effect & DROPEFFECT_COPY.0 == 0 };
        }
        if let Some(loose) = if dropped { Loose::dropped(d) } else { Loose::copied(d) } {
            return Data::Loose(loose);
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
        if let Some(url) = fetch(d, format(w!("UniformResourceLocatorW")), -1).map(|b| until_null(&wide_of(&b))).filter(|u| u.contains("://") && !u.contains(char::is_control)) {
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

/// A Windows bitmap without its file header, as a PNG file.
unsafe fn dib_to_png(b: &[u8]) -> Option<Vec<u8>> {
    if b.len() < 40 {
        return None;
    }
    let u32_at = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    let i32_at = |i: usize| i32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    let (head, w, h) = (u32_at(0) as usize, i32_at(4), i32_at(8));
    let bits = u16::from_le_bytes([b[14], b[15]]) as u32;
    let (packed, used) = (u32_at(16), u32_at(32));
    if w <= 0 || h == 0 || w > 32_000 || h.unsigned_abs() > 32_000 || w as u64 * h.unsigned_abs() as u64 > 150_000_000 || head < 40 {
        return None;
    }
    // Only what isn't packed says how long it has to be. Windows would read beyond the end of the rest.
    if packed != 0 && packed != 3 {
        return None;
    }
    // After a 40-byte BI_BITFIELDS header come three channel masks; indexed formats have a palette.
    let masks: usize = if head == 40 && packed == 3 { 12 } else { 0 };
    let colors: usize = if bits <= 8 {
        if bits == 0 {
            return None;
        }
        let count = if used == 0 { 1usize << bits } else { (used as usize).min(256) };
        count.checked_mul(4)?
    } else {
        // Colours that somebody recommends.
        (used as usize).checked_mul(4)?
    };
    let offset = head.checked_add(masks)?.checked_add(colors)?;
    let data = b.get(offset..)?;
    let rows = h.unsigned_abs();
    // All 4-byte-padded scanlines have to be there.
    if bits == 0 || bits > 32 {
        return None;
    }
    let stride = (w as u64).checked_mul(bits as u64)?.checked_add(31)? / 32 * 4;
    if (data.len() as u64) < stride.checked_mul(rows as u64)? {
        return None;
    }
    let info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: 40, biWidth: w, biHeight: -(rows as i32), biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
    let dc = CreateCompatibleDC(None);
    if dc.is_invalid() {
        return None;
    }
    let mut px: *mut core::ffi::c_void = std::ptr::null_mut();
    let out = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut px, None, 0).ok().and_then(|bmp| {
        let old = SelectObject(dc, bmp.into());
        let done = SetDIBitsToDevice(dc, 0, 0, w as u32, rows, 0, 0, 0, rows, data.as_ptr() as *const _, b.as_ptr() as *const _, DIB_RGB_COLORS);
        let _ = GdiFlush();
        let encoded = (done != 0).then(|| {
            let px: Vec<u32> = std::slice::from_raw_parts(px as *const u32, w as usize * rows as usize).iter().map(|p| p | 0xff00_0000).collect();
            png::encode(w as u32, rows, &px).ok()
        });
        SelectObject(dc, old);
        let _ = DeleteObject(bmp.into());
        encoded.flatten()
    });
    let _ = DeleteDC(dc);
    out
}

/// A name for text that was pasted into a folder, chosen by what it looks like.
pub fn name_for(text: &str) -> (&'static str, String) {
    let t = text.trim();
    let one = !t.contains(char::is_control);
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

/// Writes a new file, with a number behind its name if there is one like that. It never replaces
/// anything, also when something else gets that name at the same moment.
pub fn write_new(at: &Path, b: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let mut tries = 0;
    loop {
        let p = fileops::free_name(at);
        match fileops::create_file(&p, |f| f.write_all(b)) {
            Ok(()) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && tries < 100 => tries += 1,
            Err(e) => return Err(e),
        }
    }
}

/// Saves a picture, a text or a link into a folder. Returns what was made.
pub fn save(d: Data, dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let put = |name: &str, b: &[u8]| write_new(&dir.join(name), b);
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
            // Nothing may get into the file of a link that way.
            ("https://example.com\rIconFile=\\\\server\\share\\a.ico", "txt"),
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
        assert!(unsafe { dib_to_png(&b[..b.len() - 1]) }.is_none());
    }

    #[test]
    fn bitfields_dib_decodes_all_four_pixels_and_rejects_truncated() {
        use std::io::Read;
        // 2x2 bottom-up 32-bit BI_BITFIELDS DIB with 40-byte header and RGB masks.
        let mut b = Vec::new();
        b.extend(40u32.to_le_bytes()); // biSize
        b.extend(2i32.to_le_bytes()); // biWidth
        b.extend(2i32.to_le_bytes()); // biHeight (bottom-up)
        b.extend(1u16.to_le_bytes()); // biPlanes
        b.extend(32u16.to_le_bytes()); // biBitCount
        b.extend(3u32.to_le_bytes()); // biCompression = BI_BITFIELDS
        b.extend([0u8; 20]); // rest of BITMAPINFOHEADER
        for mask in [0x00ff_0000u32, 0x0000_ff00, 0x0000_00ff] {
            b.extend(mask.to_le_bytes());
        }
        // Bottom row (y=1): blue, yellow; top row (y=0): red, green.
        for px in [0x0000_00ffu32, 0x00ff_ff00, 0x00ff_0000, 0x0000_ff00] {
            b.extend(px.to_le_bytes());
        }
        assert!(unsafe { dib_to_png(&b[..b.len() - 1]) }.is_none());
        let png = unsafe { dib_to_png(&b) }.expect("valid BI_BITFIELDS DIB");
        // Extract the IDAT chunk and undo the Up PNG filter to verify all four RGB pixels.
        let mut at = 8;
        let mut idat = Vec::new();
        while at + 12 <= png.len() {
            let len = u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
            if &png[at + 4..at + 8] == b"IDAT" {
                idat.extend_from_slice(&png[at + 8..at + 8 + len]);
            }
            at += 12 + len;
        }
        let mut raw = Vec::new();
        flate2::read::ZlibDecoder::new(&idat[..]).read_to_end(&mut raw).unwrap();
        assert_eq!(raw.len(), 2 * (1 + 2 * 3));
        let mut row0 = raw[1..7].to_vec();
        let mut row1 = raw[8..14].to_vec();
        // png::encode writes filter type 2 (Up).
        assert_eq!((raw[0], raw[7]), (2, 2));
        for i in 0..6 {
            row1[i] = row1[i].wrapping_add(row0[i]);
        }
        row0.extend_from_slice(&row1);
        assert_eq!(row0, [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0]);
    }

    #[test]
    fn ansi_hdrop_parses_paths() {
        let mut b = Vec::new();
        for n in [20u32, 0, 0, 0, 0] {
            b.extend_from_slice(&n.to_le_bytes());
        }
        b.extend_from_slice(b"C:\\one.txt\0C:\\two.txt\0\0");
        assert_eq!(parse_hdrop(&b), vec![PathBuf::from("C:\\one.txt"), PathBuf::from("C:\\two.txt")]);
    }

    #[test]
    fn failed_writes_leave_no_partial_file() {
        use std::io::{self, Write};
        let dir = std::env::temp_dir().join(format!("failed-write-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("picture");
        let fail = |f: &mut std::fs::File| {
            f.write_all(b"part")?;
            Err(io::Error::other("full"))
        };
        assert!(fileops::create_file(&p, fail).is_err());
        assert!(!p.exists());
        let moved = dir.join("partial");
        let swap = |f: &mut std::fs::File| {
            f.write_all(b"part")?;
            std::fs::rename(&p, &moved)?;
            std::fs::write(&p, "mine")?;
            Err(io::Error::other("full"))
        };
        assert!(fileops::create_file(&p, swap).is_err());
        assert!(!moved.exists());
        assert_eq!(fileops::create_file(&p, fail).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&p).unwrap(), b"mine");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_new_file_replaces_nothing() {
        let dir = std::env::temp_dir().join(format!("new-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let at = dir.join("new.txt");
        assert_eq!(write_new(&at, b"one").unwrap(), at);
        let other = write_new(&at, b"two").unwrap();
        assert_eq!((std::fs::read(&at).unwrap(), std::fs::read(&other).unwrap()), (b"one".to_vec(), b"two".to_vec()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn saving_never_leaves_the_folder() {
        let dir = std::env::temp_dir().join(format!("data-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let link = save(Data::Link { url: "https://x.y/".into(), title: "A / B: C".into() }, &dir).unwrap();
        assert_eq!(link[0].file_name().unwrap(), "A B C.url");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
