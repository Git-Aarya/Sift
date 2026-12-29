//! The text inside documents, read through the filters that Windows search uses. They belong to
//! Windows or to other programs, so this is best kept out of the main process.

use std::path::Path;

use windows::core::{Interface, GUID, HSTRING, PWSTR};
use windows::Win32::Storage::IndexServer::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Registry::HKEY_CLASSES_ROOT;
use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithFile, IInitializeWithStream};
use windows::Win32::UI::Shell::SHCreateStreamOnFileEx;

use super::programs::text as value;

/// The words in a document, a paragraph per line, up to about `most` bytes. Nothing if it can't be
/// read, or if `stop` says so.
pub fn words(path: &Path, most: usize, stop: &(dyn Fn() -> bool + Sync)) -> Option<String> {
    // Some old documents are rich text inside, whatever their name says.
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("rtf") || e.eq_ignore_ascii_case("doc")) {
        if let Some(s) = rich(path, most, stop) {
            return Some(s);
        }
    }
    // Some filters only work on threads of the old kind.
    let run = || unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().ok()?;
        let r = open(path).and_then(|f| read(&f, most, stop));
        CoUninitialize();
        r
    };
    std::thread::scope(|s| s.spawn(run).join().ok().flatten())
}

/// The words of rich text, if that is what is in a file.
pub fn rich(path: &Path, most: usize, stop: &dyn Fn() -> bool) -> Option<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut head = Vec::new();
    (&mut file).take(64).read_to_end(&mut head).ok()?;
    if !super::rtf::is_rich(&head) || file.metadata().ok()?.len() > 256 << 20 {
        return None;
    }
    file.read_to_end(&mut head).ok()?;
    super::rtf::text(&head, most, stop)
}

/// The class of the filter for a type of file.
fn class(ext: &str) -> Option<GUID> {
    let find = |key: &str| value(HKEY_CLASSES_ROOT, &format!("{key}\\PersistentHandler"), "");
    let handler = find(&format!(".{ext}")).or_else(|| {
        let kind = value(HKEY_CLASSES_ROOT, &format!(".{ext}"), "")?;
        find(&format!("CLSID\\{}", value(HKEY_CLASSES_ROOT, &format!("{kind}\\CLSID"), "")?))
    })?;
    let id = value(HKEY_CLASSES_ROOT, &format!("CLSID\\{handler}\\PersistentAddinsRegistered\\{{89BCB740-6119-101A-BCB7-00DD010655AF}}"), "")?;
    unsafe { CLSIDFromString(&HSTRING::from(id)).ok() }
}

fn open(path: &Path) -> Option<IFilter> {
    let name = HSTRING::from(path.as_os_str());
    let ext = path.extension()?.to_string_lossy().to_lowercase();
    unsafe {
        // The usual loader only hands over a path, which newer filters don't take.
        let direct = || {
            let any: windows::core::IUnknown = CoCreateInstance(&class(&ext)?, None, CLSCTX_INPROC_SERVER).ok()?;
            if let Ok(i) = any.cast::<IInitializeWithStream>() {
                let data = SHCreateStreamOnFileEx(&name, (STGM_READ | STGM_SHARE_DENY_NONE).0, 0, false, None).ok()?;
                i.Initialize(&data, STGM_READ.0).ok()?;
            } else if let Ok(i) = any.cast::<IInitializeWithFile>() {
                i.Initialize(&name, STGM_READ.0).ok()?;
            } else {
                any.cast::<IPersistFile>().ok()?.Load(&name, STGM_READ).ok()?;
            }
            any.cast::<IFilter>().ok()
        };
        direct().or_else(|| {
            let mut raw = std::ptr::null_mut();
            LoadIFilter(&name, None, &mut raw).ok()?;
            (!raw.is_null()).then(|| IFilter::from_raw(raw))
        })
    }
}

fn read(filter: &IFilter, most: usize, stop: &dyn Fn() -> bool) -> Option<String> {
    let mut flags = 0;
    let how = IFILTER_INIT_CANON_PARAGRAPHS.0 | IFILTER_INIT_CANON_HYPHENS.0 | IFILTER_INIT_CANON_SPACES.0;
    if unsafe { filter.Init(how as u32, &[], &mut flags) } < 0 {
        return None;
    }
    let mut out = String::new();
    let mut buf = [0u16; 4096];
    // Bounded, since a broken filter could otherwise go on forever.
    let mut pieces = 2_000_000;
    for _ in 0..500_000 {
        if stop() {
            return None;
        }
        let mut chunk = STAT_CHUNK::default();
        let code = unsafe { filter.GetChunk(&mut chunk) };
        if code < 0 {
            // Something embedded can be locked or unknown while the rest is fine.
            if matches!(code as u32, 0x8004_1706 | 0x8004_1707) {
                continue;
            }
            break;
        }
        if chunk.flags.0 & CHUNK_TEXT.0 == 0 {
            continue;
        }
        if !out.is_empty() {
            match chunk.breakType {
                CHUNK_NO_BREAK => {}
                CHUNK_EOW => out.push(' '),
                _ => out.push('\n'),
            }
        }
        loop {
            let mut n = buf.len() as u32;
            let code = unsafe { filter.GetText(&mut n, PWSTR(buf.as_mut_ptr())) };
            if code < 0 {
                break;
            }
            out.extend(char::decode_utf16(buf[..(n as usize).min(buf.len())].iter().copied()).map(|c| c.unwrap_or('\u{fffd}')).filter(|c| *c != '\0'));
            if out.len() >= most {
                return Some(out);
            }
            // The last piece of this chunk.
            if code == 0x0004_1709 || n == 0 {
                break;
            }
            pieces -= 1;
            if pieces == 0 {
                return Some(out);
            }
            if stop() {
                return None;
            }
        }
    }
    Some(out)
}
