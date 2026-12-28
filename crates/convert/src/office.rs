//! Word, Excel and PowerPoint, when they are installed. They run invisibly with macros off, open
//! files read-only, and are always closed again. A copy someone is working in is never touched.

use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use windows::core::{BOOL, BSTR, GUID, HRESULT, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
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

/// A password nobody uses. Files without one ignore it, and files with one fail instead of asking.
const NO_PASSWORD: &str = "\u{1}none";

fn word(src: &Path, out: &Path, to: &str, window: &mpsc::Sender<String>) -> Res<()> {
    let app = Obj::start("Word.Application")?;
    let _quit = Quit(app.clone(), true);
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

fn excel(src: &Path, out: &Path, to: &str, window: &mpsc::Sender<String>) -> Res<()> {
    let app = Obj::start("Excel.Application")?;
    let _quit = Quit(app.clone(), true);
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

fn powerpoint(src: &Path, out: &Path, to: &str) -> Res<()> {
    // There is only ever one PowerPoint, so this can be the one someone is working in.
    let app = Obj::start("PowerPoint.Application")?;
    let shows = app.child("Presentations")?;
    let _quit = Quit(app.clone(), shows.number("Count")? == 0);
    let before = app.number("AutomationSecurity").unwrap_or(1);
    app.set("AutomationSecurity", 3)?;
    let show = shows.call("Open", vec![("FileName", text(src)), ("ReadOnly", (-1).into()), ("Untitled", 0.into()), ("WithWindow", 0.into())]).and_then(object);
    let _ = app.set("AutomationSecurity", before);
    let show = show?;
    let format = match to {
        "pdf" => 32,
        "odp" => 35,
        _ => 24,
    };
    let r = show.call("SaveCopyAs", vec![("FileName", text(out)), ("FileFormat", format.into())]);
    let _ = show.call("Close", vec![]);
    r.map(|_| ())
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
    (c.progress)(-1.0);
    let (src, dest, kind) = (std::path::absolute(src)?, out.to_path_buf(), to.to_string());
    let (done, wait) = mpsc::channel();
    let (window, title) = mpsc::channel();
    // On a thread of its own, since a call into Office only returns when Office feels like it.
    std::thread::spawn(move || {
        let r = match engine {
            Engine::Excel => excel(&src, &dest, &kind, &window),
            Engine::PowerPoint => powerpoint(&src, &dest, &kind),
            _ => word(&src, &dest, &kind, &window),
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
            if let Some(t) = title.try_iter().last() {
                stop(&t);
            }
            // It lets go of the files once it is gone.
            let _ = wait.recv_timeout(Duration::from_secs(5));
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
        let data = (!kind.is_empty() && !name.contains("..") && !name.contains(':')).then(|| std::fs::read(dir.join(name.replace("%20", " "))).ok()).flatten();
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
