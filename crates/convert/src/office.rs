//! Word, Excel and PowerPoint, when they are installed. They run invisibly with macros off, open
//! files read-only, and are always closed again. A copy someone is working in is never touched.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use windows::core::{w, BOOL, BSTR, GUID, HRESULT, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, E_ABORT, HANDLE, HWND, LPARAM, WAIT_TIMEOUT, WPARAM};
use windows::Win32::System::Com::*;
use windows::Win32::System::Registry::{RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, REG_DWORD, RRF_RT_REG_DWORD, RRF_RT_REG_SZ};
use windows::Win32::System::Threading::{CreateMutexW, OpenProcess, ReleaseMutex, TerminateProcess, WaitForSingleObject, PROCESS_TERMINATE};
use windows::Win32::System::Variant::{VARIANT, VT_DISPATCH};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::routes::Engine;
use super::{markup, Control, Error, Result};

type Res<T> = windows::core::Result<T>;

/// An object inside Office, spoken to by the names its documentation uses.
#[derive(Clone)]
struct Obj(IDispatch);

const LOCALE: u32 = 0x0409;

impl Obj {
    fn start(name: &str) -> Res<Self> {
        unsafe {
            let id = CLSIDFromProgID(&HSTRING::from(name))?;
            CoCreateInstance::<_, IDispatch>(&id, None, CLSCTX_LOCAL_SERVER).map(Obj)
        }
    }

    fn invoke(&self, name: &str, flags: DISPATCH_FLAGS, args: Vec<(&str, VARIANT)>) -> Res<VARIANT> {
        // The names of the arguments are looked up together with the method's own.
        let wide: Vec<HSTRING> = std::iter::once(name).chain(args.iter().map(|a| a.0).filter(|n| !n.is_empty())).map(HSTRING::from).collect();
        let names: Vec<PCWSTR> = wide.iter().map(|h| PCWSTR(h.as_ptr())).collect();
        let mut ids = vec![0i32; names.len()];
        let put = flags == DISPATCH_PROPERTYPUT;
        // Arguments go in backwards, and here named ones come first.
        let mut values: Vec<VARIANT> = args.into_iter().rev().map(|a| a.1).collect();
        let start = Instant::now();
        loop {
            let r = unsafe {
                self.0.GetIDsOfNames(&GUID::zeroed(), names.as_ptr(), names.len() as u32, LOCALE, ids.as_mut_ptr()).and_then(|_| {
                    let mut named: Vec<i32> = if put { vec![-3] } else { ids[1..].iter().rev().copied().collect() };
                    let p = DISPPARAMS { rgvarg: values.as_mut_ptr(), cArgs: values.len() as u32, rgdispidNamedArgs: named.as_mut_ptr(), cNamedArgs: named.len() as u32 };
                    let mut out = VARIANT::default();
                    self.0.Invoke(ids[0], &GUID::zeroed(), LOCALE, flags, &p, Some(&mut out), None, None).map(|_| out)
                })
            };
            match r {
                // "Busy, try again", which it says a lot while it starts.
                Err(e) if matches!(e.code().0 as u32, 0x8001_0001 | 0x8001_010a) && start.elapsed() < Duration::from_secs(30) => std::thread::sleep(Duration::from_millis(100)),
                r => return r,
            }
        }
    }
    fn child(&self, name: &str) -> Res<Obj> {
        object(self.invoke(name, DISPATCH_PROPERTYGET, vec![])?)
    }
    fn number(&self, name: &str) -> Res<i32> {
        i32::try_from(&self.invoke(name, DISPATCH_PROPERTYGET, vec![])?)
    }
    fn set(&self, name: &str, v: impl Into<VARIANT>) -> Res<()> {
        self.invoke(name, DISPATCH_PROPERTYPUT, vec![("", v.into())]).map(|_| ())
    }
    fn call(&self, name: &str, args: Vec<(&str, VARIANT)>) -> Res<VARIANT> {
        self.invoke(name, DISPATCH_METHOD, args)
    }
}

fn object(v: VARIANT) -> Res<Obj> {
    unsafe {
        let v = &v.Anonymous.Anonymous;
        let d = if v.vt == VT_DISPATCH { (*v.Anonymous.pdispVal).clone() } else { None };
        d.map(Obj).ok_or_else(|| windows::Win32::Foundation::E_NOINTERFACE.into())
    }
}
fn text(p: &Path) -> VARIANT {
    VARIANT::from(BSTR::from(p.to_string_lossy().as_ref()))
}

/// Closes the program whatever happens in between.
struct Quit(Obj, bool);
impl Drop for Quit {
    fn drop(&mut self) {
        if self.1 {
            let _ = self.0.call("Quit", vec![]);
        }
    }
}

/// Before Word turns a PDF into a document it says so and waits for an answer, in a window of a
/// helper of its own that knows nothing about being used invisibly. This is the tick "Don't show
/// this message again" in that window. It is only there while Word opens the file, as it's not up
/// to us what Word says to people who open a PDF with it.
struct Hush {
    key: HSTRING,
    old: Option<u32>,
    turn: HANDLE,
}
const WARNING: PCWSTR = w!("DisableConvertPdfWarning");

impl Hush {
    fn new(given_up: &AtomicBool) -> Res<Hush> {
        unsafe {
            // One after another, or the first to be done would bring the message back for the rest.
            let turn = CreateMutexW(None, false, w!("Local\\Sift opens a PDF with Word"))?;
            while WaitForSingleObject(turn, 100) == WAIT_TIMEOUT {
                if given_up.load(Ordering::Relaxed) {
                    let _ = CloseHandle(turn);
                    return Err(E_ABORT.into());
                }
            }
            let key = HSTRING::from(format!("Software\\Microsoft\\Office\\{}.0\\Word\\Options", version()));
            let (mut old, mut len) = (0u32, 4u32);
            let known = RegGetValueW(HKEY_CURRENT_USER, &key, WARNING, RRF_RT_REG_DWORD, None, Some(&mut old as *mut _ as _), Some(&mut len)).is_ok();
            let hush = Hush { key, old: known.then_some(old), turn };
            hush.set(1);
            Ok(hush)
        }
    }
    fn set(&self, to: u32) {
        let _ = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &self.key, WARNING, REG_DWORD.0, Some(&to as *const _ as _), 4) };
    }
}
impl Drop for Hush {
    fn drop(&mut self) {
        match self.old {
            Some(old) => self.set(old),
            None => {
                let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &self.key, WARNING) };
            }
        }
        unsafe {
            let _ = ReleaseMutex(self.turn);
            let _ = CloseHandle(self.turn);
        }
    }
}

/// Which Word is installed, such as 16.
fn version() -> u32 {
    let (mut buf, mut len) = ([0u16; 64], 128u32);
    let r = unsafe { RegGetValueW(HKEY_CLASSES_ROOT, w!("Word.Application\\CurVer"), None, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut len)) };
    let text = String::from_utf16_lossy(&buf[..(len as usize / 2).min(buf.len())]);
    let number = text.trim_end_matches('\0').rsplit('.').next().and_then(|n| n.parse().ok());
    number.filter(|_| r.is_ok()).unwrap_or(16)
}

/// A password nobody uses. Files without one ignore it, and files with one fail instead of asking.
const NO_PASSWORD: &str = "\u{1}none";

fn word(src: &Path, out: &Path, to: &str, window: &mpsc::Sender<String>, given_up: &AtomicBool) -> Res<()> {
    let hush = if src.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")) { Some(Hush::new(given_up)?) } else { None };
    let app = Obj::start("Word.Application")?;
    let _quit = Quit(app.clone(), true);
    still_wanted(given_up)?;
    // The title is how its window is found again if it has to be stopped.
    let title = format!("sift-{}-{:p}", std::process::id(), out);
    app.set("Caption", title.as_str())?;
    let _ = window.send(title);
    app.set("Visible", false)?;
    app.set("DisplayAlerts", 0)?;
    app.set("AutomationSecurity", 3)?;
    let doc = object(app.child("Documents")?.call(
        "Open",
        vec![("FileName", text(src)), ("ConfirmConversions", false.into()), ("ReadOnly", true.into()), ("AddToRecentFiles", false.into()), ("PasswordDocument", NO_PASSWORD.into()), ("Visible", false.into())],
    )?)?;
    drop(hush);
    let r = if to == "pdf" {
        // With links and bookmarks from the headings.
        doc.call("ExportAsFixedFormat", vec![("OutputFileName", text(out)), ("ExportFormat", 17.into()), ("OpenAfterExport", false.into()), ("CreateBookmarks", 1.into())])
    } else {
        let format = match to {
            "docx" => 16,
            "odt" => 23,
            "rtf" => 6,
            "html" => 10,
            _ => 2,
        };
        let mut args = vec![("FileName", text(out)), ("FileFormat", format.into()), ("AddToRecentFiles", false.into())];
        if matches!(to, "txt" | "html") {
            args.push(("Encoding", 65001.into()));
        }
        doc.call("SaveAs2", args)
    };
    let _ = doc.call("Close", vec![("SaveChanges", 0.into())]);
    r.map(|_| ())
}

/// Office takes a while to start, and a click on Cancel doesn't.
fn still_wanted(given_up: &AtomicBool) -> Res<()> {
    if given_up.load(Ordering::Relaxed) { Err(E_ABORT.into()) } else { Ok(()) }
}

fn excel(src: &Path, out: &Path, to: &str, window: &mpsc::Sender<String>, given_up: &AtomicBool) -> Res<()> {
    let app = Obj::start("Excel.Application")?;
    let _quit = Quit(app.clone(), true);
    still_wanted(given_up)?;
    if let Ok(h) = app.number("Hwnd") {
        let _ = window.send(format!("#{h}"));
    }
    app.set("Visible", false)?;
    app.set("DisplayAlerts", false)?;
    app.set("AutomationSecurity", 3)?;
    app.set("EnableEvents", false)?;
    let book = object(app.child("Workbooks")?.call("Open", vec![("Filename", text(src)), ("UpdateLinks", 0.into()), ("ReadOnly", true.into()), ("Password", NO_PASSWORD.into()), ("AddToMru", false.into())])?)?;
    let r = if to == "pdf" {
        book.call("ExportAsFixedFormat", vec![("Type", 0.into()), ("Filename", text(out)), ("OpenAfterPublish", false.into())])
    } else {
        book.call("SaveAs", vec![("Filename", text(out)), ("FileFormat", if to == "ods" { 60 } else { 51 }.into())])
    };
    let _ = book.call("Close", vec![("SaveChanges", false.into())]);
    r.map(|_| ())
}

/// Whether a presentation has a password. PowerPoint can't be told to give up in that case. It asks
/// for the password in a window that nobody sees.
fn is_locked(src: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(src) else { return false };
    let mut b = vec![0; 8];
    // New ones are a ZIP, unless they are locked. Then they are in the same container as old ones.
    if f.read_exact(&mut b).is_err() || b[..4] != [0xd0, 0xcf, 0x11, 0xe0] || f.read_to_end(&mut b).is_err() {
        return false;
    }
    let name: Vec<u8> = "EncryptedPackage".encode_utf16().flat_map(u16::to_le_bytes).collect();
    // What an old one says about who worked on it last begins with one of two numbers.
    let user = |w: &[u8]| w[..4] == [0, 0, 0xf6, 0x0f] && w[8..] == [0x14, 0, 0, 0, 0xdf, 0xc4, 0xd1, 0xf3];
    b.windows(name.len()).any(|w| w == name) || b.windows(16).any(user)
}

#[cfg(test)]
mod tests {
    #[test]
    fn locked_presentations() {
        let p = std::env::temp_dir().join(format!("locked-show-{}", std::process::id()));
        let is_locked = |parts: &[&[u8]]| {
            std::fs::write(&p, parts.concat()).unwrap();
            super::is_locked(&p)
        };
        let (old, name) = (b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1".as_slice(), "EncryptedPackage".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>());
        let user = b"\0\0\xf6\x0f\x20\0\0\0\x14\0\0\0";
        assert!(is_locked(&[old, b"abc", &name, b"abc"]) && is_locked(&[old, b"abc", user, b"\xdf\xc4\xd1\xf3"]));
        assert!(!is_locked(&[old, b"abc", user, b"\x5f\xc0\x91\xe3"]) && !is_locked(&[b"PK\x03\x04 1234", &name]) && !is_locked(&[b""]));
        std::fs::remove_file(&p).unwrap();
    }
}

fn powerpoint(src: &Path, out: &Path, to: &str, given_up: &AtomicBool) -> Res<()> {
    // There is only ever one PowerPoint, so this can be the one someone is working in.
    let app = Obj::start("PowerPoint.Application")?;
    let shows = app.child("Presentations")?;
    let _quit = Quit(app.clone(), shows.number("Count")? == 0);
    still_wanted(given_up)?;
    let before = app.number("AutomationSecurity").unwrap_or(1);
    app.set("AutomationSecurity", 3)?;
    let show = shows.call("Open", vec![("FileName", text(src)), ("ReadOnly", (-1).into()), ("Untitled", 0.into()), ("WithWindow", 0.into())]).and_then(object);
    let _ = app.set("AutomationSecurity", before);
    let show = show?;
    if let Err(e) = still_wanted(given_up) {
        let _ = show.call("Close", vec![]);
        return Err(e);
    }
    let format = match to {
        "pdf" => 32,
        "odp" => 35,
        _ => 24,
    };
    let r = show.call("SaveCopyAs", vec![("FileName", text(out)), ("FileFormat", format.into())]);
    let _ = show.call("Close", vec![]);
    r.map(|_| ())
}

/// Office gets a copy to work with. Word remembers a file it was stopped with and asks about it the
/// next time, and PowerPoint would hand over the very presentation that someone has open.
fn own_copy(src: &Path, out: &Path) -> Result<PathBuf> {
    let src = std::path::absolute(src)?;
    // The pictures of a web page are next to it.
    if src.extension().is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm")) {
        return Ok(src);
    }
    let dir = super::parent(out).join("from");
    std::fs::create_dir_all(&dir)?;
    // With its own name, which documents can mention.
    let to = dir.join(src.file_name().ok_or_else(super::bad)?);
    std::fs::copy(&src, &to)?;
    let mut rights = std::fs::metadata(&to)?.permissions();
    if rights.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        rights.set_readonly(false);
        std::fs::set_permissions(&to, rights)?;
    }
    Ok(to)
}

fn explain(e: windows::core::Error, app: &str) -> Error {
    match e.code() {
        // Whatever Office itself had to say was lost with the details, so guess the usual reason.
        HRESULT(c) if c as u32 == 0x8002_0009 || c as u32 >> 16 == 0x800a => Error::Unreadable(format!("{app} couldn't open or save this file. It may be damaged or have a password.")),
        HRESULT(c) if c as u32 == 0x8004_0154 => Error::Missing(format!("{app} isn't installed correctly.")),
        c => Error::Other(format!("{app} stopped working on this file ({:#010x}).", c.0)),
    }
}

pub fn convert(engine: Engine, src: &Path, out: &Path, to: &str, c: &Control) -> Result<()> {
    let app = match engine {
        Engine::Excel => "Excel",
        Engine::PowerPoint => "PowerPoint",
        _ => "Word",
    };
    if engine == Engine::PowerPoint && is_locked(src) {
        return Err(Error::Unreadable("This presentation has a password. Take that off in PowerPoint first.".into()));
    }
    (c.progress)(-1.0);
    let (src, dest, kind) = (own_copy(src, out)?, out.to_path_buf(), to.to_string());
    let (done, wait) = mpsc::channel();
    let (window, title) = mpsc::channel();
    let given_up = Arc::new(AtomicBool::new(false));
    let stopped = given_up.clone();
    // On a thread of its own, since a call into Office only returns when Office feels like it.
    std::thread::spawn(move || {
        let r = match engine {
            Engine::Excel => excel(&src, &dest, &kind, &window, &stopped),
            Engine::PowerPoint => powerpoint(&src, &dest, &kind, &stopped),
            _ => word(&src, &dest, &kind, &window, &stopped),
        };
        let _ = done.send(r);
    });
    let start = Instant::now();
    let r = loop {
        match wait.recv_timeout(Duration::from_millis(50)) {
            Ok(r) => break r.map_err(|e| explain(e, app)),
            Err(mpsc::RecvTimeoutError::Disconnected) => break Err(Error::Other(format!("{app} stopped working on this file."))),
            Err(_) => {}
        }
        let late = start.elapsed() > Duration::from_secs(600);
        if late || c.check().is_err() {
            given_up.store(true, Ordering::Relaxed);
            // It lets go of the files once it is gone. When it is only just starting, it can't be
            // found before it has a window.
            for _ in 0..50 {
                if let Some(t) = title.try_iter().last() {
                    stop(&t);
                }
                if !matches!(wait.recv_timeout(Duration::from_millis(100)), Err(mpsc::RecvTimeoutError::Timeout)) {
                    break;
                }
            }
            break Err(if late { Error::Other(format!("{app} took too long, so it was stopped.")) } else { Error::Cancelled });
        }
    };
    r?;
    if to == "html" && out.is_file() {
        gather(out)?;
    }
    Ok(())
}

/// Ends the copy of Word or Excel that belongs to this conversion, and no other.
fn stop(which: &str) {
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        let (want, found) = &mut *(l.0 as *mut (&str, HWND));
        let mut buf = [0u16; 256];
        let n = GetWindowTextW(h, &mut buf);
        if String::from_utf16_lossy(&buf[..n.max(0) as usize]).contains(*want) {
            *found = h;
            return false.into();
        }
        true.into()
    }
    unsafe {
        let h = match which.strip_prefix('#') {
            Some(n) => HWND(n.parse::<isize>().unwrap_or(0) as *mut _),
            None => {
                let mut find = (which, HWND::default());
                let _ = EnumWindows(Some(each), LPARAM(&mut find as *mut _ as isize));
                find.1
            }
        };
        let mut pid = 0;
        if h.is_invalid() || GetWindowThreadProcessId(h, Some(&mut pid)) == 0 || pid == 0 || IsWindowVisible(h).as_bool() {
            return;
        }
        let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
        if let Ok(p) = OpenProcess(PROCESS_TERMINATE, false, pid) {
            let _ = TerminateProcess(p, 1);
            let _ = CloseHandle(p);
        }
    }
}

/// Word puts pictures into a folder next to a web page. This puts them into the page.
fn gather(page: &Path) -> Result<()> {
    let html = super::data::decode_text(&std::fs::read(page)?);
    let dir = super::parent(page);
    let mut out = String::with_capacity(html.len());
    let mut rest = html.as_str();
    while let Some(i) = rest.find("src=\"") {
        let (a, b) = rest.split_at(i + 5);
        out.push_str(a);
        let end = b.find('"').unwrap_or(b.len());
        let name = &b[..end];
        let kind = match name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
            "png" => "png",
            "jpg" | "jpeg" => "jpeg",
            "gif" => "gif",
            _ => "",
        };
        let data = (!kind.is_empty() && !name.contains("..") && !name.contains(':') && !name.starts_with(['/', '\\'])).then(|| std::fs::read(dir.join(name.replace("%20", " "))).ok()).flatten();
        match data {
            Some(d) => out.push_str(&format!("data:image/{kind};base64,{}", markup::base64(&d))),
            None => out.push_str(name),
        }
        rest = &b[end..];
    }
    out.push_str(rest);
    std::fs::write(page, out)?;
    Ok(())
}
