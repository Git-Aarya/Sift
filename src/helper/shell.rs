//! The helper that talks to Windows' shell. Icons, previews, menus and "open" all run code that
//! other programs installed, so none of it runs inside the window.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::core::{w, Interface, BOOL, HSTRING, PCSTR, PCWSTR, PSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::NetworkManagement::WNet::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Com::StructuredStorage::{PropVariantToDouble, PropVariantToFileTime, PropVariantToStringAlloc, PropVariantToUInt64};
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::*;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::System::Variant::PSTF_UTC;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::PropertiesSystem::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use convert::{Control, How, Said};
use rename::Detail;

use super::{read, Ask, Classic, Failure, Handler, Out, Outcome, Reading, Tell, Wish, Words};
use crate::app::source::pack;
use crate::sys::fmt;
use crate::sys::kind::{self, Kind};
use crate::sys::list::CLOUD_ONLY;

type Res<T> = windows::core::Result<T>;

/// Blue, green, red and alpha from the top left, multiplied by alpha.
struct Pixels {
    w: u32,
    h: u32,
    px: Vec<u8>,
}

/// Pictures wait here. The newest request is served first, since it is what is on screen now.
#[derive(Default)]
struct Queue {
    list: Mutex<VecDeque<(u32, Ask)>>,
    ready: Condvar,
}

/// More would only fight over the disk. Fewer makes one slow video hold everything up.
const PAINTERS: usize = 4;

pub fn run() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        allow_dark_menus();
    }
    let out = Arc::new(Out::new());
    let queue: Arc<Queue> = Arc::default();
    let open = Arc::new(AtomicUsize::new(0));
    // Files that are being read, and the switch that ends each.
    let reading: Arc<Mutex<HashMap<u32, Arc<AtomicBool>>>> = Arc::default();
    let mut painters = 0;
    let mut input = io::stdin().lock();
    while let Ok((id, ask, _)) = read::<Ask>(&mut input) {
        match ask {
            Ask::Stop => {
                queue.list.lock().unwrap().retain(|q| q.0 != id);
                if let Some(s) = reading.lock().unwrap().get(&id) {
                    s.store(true, Ordering::Relaxed);
                }
            }
            Ask::Read { path, name, how, from, end } => {
                let (out, reading, stop) = (out.clone(), reading.clone(), Arc::new(AtomicBool::new(false)));
                reading.lock().unwrap().insert(id, stop.clone());
                std::thread::spawn(move || {
                    let made = std::panic::catch_unwind(|| look_into(&path, &name, how, from, end, &stop));
                    reading.lock().unwrap().remove(&id);
                    if !stop.load(Ordering::Relaxed) {
                        let nothing = || (Reading { words: Words::Nothing, size: 0, from: 0, to: 0, other: None }, Vec::new());
                        let (r, blob) = made.unwrap_or_else(|_| nothing());
                        out.say_with(id, &Tell::Read(r), &blob);
                    }
                });
            }
            Ask::Play { path, from } => {
                let (out, reading, stop) = (out.clone(), reading.clone(), Arc::new(AtomicBool::new(false)));
                reading.lock().unwrap().insert(id, stop.clone());
                std::thread::spawn(move || {
                    let play = || convert::play(&path, from, &stop, |at, of| out.say(id, &Tell::Playing { at, of }));
                    let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(play));
                    reading.lock().unwrap().remove(&id);
                    if !stop.load(Ordering::Relaxed) {
                        let wrong = !matches!(made, Ok(Ok(())));
                        let failed = wrong.then(|| Failure { path: path.clone(), text: "Windows can\u{2019}t play this sound.".into(), denied: false });
                        out.say(id, &Tell::Done(Outcome { failed: failed.into_iter().collect(), ..Default::default() }));
                    }
                });
            }
            // On a thread of its own, so it never waits behind a folder full of thumbnails.
            Ask::Look { path, w, h, page } => {
                let out = out.clone();
                std::thread::spawn(move || {
                    let made = std::panic::catch_unwind(|| convert::look(&path, w, h, page));
                    match made {
                        Ok(Ok(l)) => out.say_with(id, &Tell::Picture { w: l.w, h: l.h, pages: l.pages }, &l.px),
                        // Some other program may know how to show this one.
                        _ => {
                            let _com = Com::new();
                            show(&out, id, &path, picture(&path, w.max(h).min(1024), false));
                        }
                    }
                });
            }
            Ask::Icon { .. } | Ask::Thumb { .. } | Ask::Facts { .. } | Ask::Details { .. } => {
                let mut q = queue.list.lock().unwrap();
                q.push_back((id, ask));
                let waiting = q.len();
                drop(q);
                queue.ready.notify_one();
                if painters < PAINTERS && waiting > painters {
                    painters += 1;
                    let (queue, out) = (queue.clone(), out.clone());
                    std::thread::spawn(move || paint(&queue, &out));
                }
            }
            ask => {
                // Only actions that can show a window need a message loop afterwards.
                let may_open = matches!(
                    ask,
                    Ask::Open { .. } | Ask::OpenWith(_) | Ask::OpenBy { .. } | Ask::Properties(_) | Ask::Classic { .. } | Ask::Menu { .. } | Ask::SignIn(_) | Ask::MapDrive(_)
                );
                let (out, open) = (out.clone(), open.clone());
                open.fetch_add(1, Ordering::SeqCst);
                std::thread::spawn(move || {
                    let _com = Com::new();
                    let tell = act(ask);
                    out.say(id, &tell);
                    if may_open {
                        // A dialog this opened may live on this thread or another shell thread.
                        stay_for_windows();
                    }
                    open.fetch_sub(1, Ordering::SeqCst);
                });
            }
        }
    }
    // The window is done with us. What was started gets a while to finish, and dialogs stay for as
    // long as someone needs them. An extension that hangs doesn't keep us around.
    let since = std::time::Instant::now();
    while open.load(Ordering::SeqCst) > 0 && (has_windows() || since.elapsed() < Duration::from_secs(30)) {
        std::thread::sleep(Duration::from_millis(200));
    }
    super::leave()
}

/// COM for one thread.
struct Com;
impl Com {
    fn new() -> Self {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        }
        Com
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

/// Lets Windows draw its menus dark when apps are dark. Not documented, but stable since 2018, and
/// harmless where it is missing.
unsafe fn allow_dark_menus() {
    let Ok(ux) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else { return };
    if let Some(f) = GetProcAddress(ux, PCSTR(135 as *const u8)) {
        let f: extern "system" fn(i32) -> i32 = std::mem::transmute(f);
        f(1);
    }
}

/// What a file says, ready to be sent to the window.
fn look_into(path: &Path, name: &str, how: How, from: Option<u64>, end: bool, stop: &AtomicBool) -> (Reading, Vec<u8>) {
    let c = Control { cancel: stop, progress: &|_| {} };
    let p = match convert::peek(path, name, how, from, end, &c) {
        Ok(p) => p,
        Err(e) => {
            let words = if matches!(e, convert::Error::Cancelled) { Words::Over } else { Words::Wrong(e.to_string()) };
            return (Reading { words, size: 0, from: 0, to: 0, other: None }, Vec::new());
        }
    };
    let mut blob = Vec::new();
    let words = match p.said {
        Said::Text(t) => {
            let words = Words::Text { lang: t.lang.map(Into::into), len: t.text.len() };
            blob = t.text.into_bytes();
            blob.extend(pack(&t.parts));
            words
        }
        Said::Page(b) => Words::Page(b),
        Said::Table(t) => Words::Table(t),
        Said::Nothing => Words::Nothing,
    };
    (Reading { words, size: p.size, from: p.from, to: p.to, other: p.other }, blob)
}

fn paint(q: &Queue, out: &Out) {
    let _com = Com::new();
    loop {
        let next = {
            let mut l = q.list.lock().unwrap();
            loop {
                if let Some(v) = l.pop_back() {
                    break v;
                }
                l = q.ready.wait(l).unwrap();
            }
        };
        let (id, ask) = next;
        if let Ask::Facts { path } = &ask {
            out.say(id, &Tell::Facts(facts(path)));
            continue;
        }
        if let Ask::Details { paths, want } = &ask {
            out.say(id, &Tell::Details(paths.iter().map(|p| details(p, want)).collect()));
            continue;
        }
        // One broken file must not cost the others their pictures.
        let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match &ask {
            Ask::Icon { path, size, .. } => picture(path, *size, true),
            Ask::Thumb { path, size } => font(path, *size).or_else(|| picture(path, *size, false)).or_else(|| own(path, *size)),
            _ => None,
        }));
        if let Ask::Icon { path, .. } | Ask::Thumb { path, .. } = &ask {
            show(out, id, path, made.unwrap_or(None));
        }
    }
}

fn show(out: &Out, id: u32, path: &Path, p: Option<Pixels>) {
    match p {
        Some(p) => out.say_with(id, &Tell::Picture { w: p.w, h: p.h, pages: 1 }, &p.px),
        None => out.say(id, &Tell::NoPicture { later: unsettled(path) }),
    }
}

/// Whether a file without a picture may have one in a moment: it isn't there yet, or has only just
/// been put there and may still be busy.
fn unsettled(path: &Path) -> bool {
    const A_WHILE: i64 = 120 * 10_000_000;
    let how = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    unsafe {
        // Only asks about the file, so one that is in the cloud stays there.
        let Ok(f) = CreateFileW(&HSTRING::from(path.as_os_str()), 0, how, None, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, None) else { return true };
        let mut i = FILE_BASIC_INFO::default();
        let known = GetFileInformationByHandleEx(f, FileBasicInfo, &mut i as *mut _ as *mut _, std::mem::size_of::<FILE_BASIC_INFO>() as u32);
        let _ = CloseHandle(f);
        known.is_err() || fileops::now() as i64 - i.ChangeTime.max(i.LastWriteTime) < A_WHILE
    }
}

/// Thumbnails Windows doesn't make by itself, or not right now, but could.
fn own(path: &Path, size: u32) -> Option<Pixels> {
    const MOST: u64 = 64 << 20;
    let ext = path.extension()?.to_string_lossy().to_lowercase();
    let image = kind::of(ext.as_bytes()) == Kind::Image && std::fs::metadata(path).is_ok_and(|m| m.len() <= MOST);
    if !image && ext != "pdf" {
        return None;
    }
    let l = convert::look(path, size, size, 0).ok()?;
    Some(Pixels { w: l.w, h: l.h, px: l.px })
}

/// Two letters of a font, on white.
fn font(path: &Path, size: u32) -> Option<Pixels> {
    if kind::of(path.extension()?.to_string_lossy().to_lowercase().as_bytes()) != Kind::Font {
        return None;
    }
    let l = convert::font_sample(path, size).ok()?;
    Some(Pixels { w: l.w, h: l.h, px: l.px })
}

/// An icon or a thumbnail, as Windows would show it.
fn picture(path: &Path, size: u32, icon: bool) -> Option<Pixels> {
    unsafe {
        let f: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).ok()?;
        let flags = if icon { SIIGBF_ICONONLY } else { SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK };
        let h = f.GetImage(SIZE { cx: size as i32, cy: size as i32 }, flags).ok()?;
        let p = pixels(h);
        let _ = DeleteObject(h.into());
        p.map(|p| p.within(size))
    }
}

impl Pixels {
    /// Averages it down to at most `size` pixels on its longer side. Providers can hand back
    /// something far larger than they were asked for.
    fn within(self, size: u32) -> Self {
        let long = self.w.max(self.h);
        if long <= size {
            return self;
        }
        let (w, h) = ((self.w * size / long).max(1), (self.h * size / long).max(1));
        let mut px = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            let (y0, y1) = (y * self.h / h, ((y + 1) * self.h / h).max(y * self.h / h + 1));
            for x in 0..w {
                let (x0, x1) = (x * self.w / w, ((x + 1) * self.w / w).max(x * self.w / w + 1));
                let mut sum = [0u32; 4];
                for sy in y0..y1 {
                    let row = &self.px[((sy * self.w + x0) * 4) as usize..((sy * self.w + x1) * 4) as usize];
                    for p in row.chunks_exact(4) {
                        (0..4).for_each(|i| sum[i] += p[i] as u32);
                    }
                }
                let n = (y1 - y0) * (x1 - x0);
                px.extend(sum.map(|s| ((s + n / 2) / n) as u8));
            }
        }
        Self { w, h, px }
    }
}

/// Reads a bitmap as premultiplied BGRA from top to bottom.
unsafe fn pixels(h: HBITMAP) -> Option<Pixels> {
    let mut b = BITMAP::default();
    if GetObjectW(h.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut b as *mut _ as *mut _)) == 0 || b.bmWidth <= 0 || b.bmHeight == 0 {
        return None;
    }
    let (w, h_px) = (b.bmWidth as u32, b.bmHeight.unsigned_abs());
    let mut info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w as i32, biHeight: -(h_px as i32), biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
    let mut px = vec![0u8; w as usize * h_px as usize * 4];
    let dc = CreateCompatibleDC(None);
    let n = GetDIBits(dc, h, 0, h_px, Some(px.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
    let _ = DeleteDC(dc);
    if n == 0 {
        return None;
    }
    if px.chunks_exact(4).all(|p| p[3] == 0) {
        // No transparency was recorded at all, which means there is none.
        px.chunks_exact_mut(4).for_each(|p| p[3] = 255);
    } else {
        // Some handlers forget to multiply. A colour can't be brighter than its own opacity.
        px.chunks_exact_mut(4).for_each(|p| (0..3).for_each(|i| p[i] = p[i].min(p[3])));
    }
    Some(Pixels { w, h: h_px, px })
}

const FACTS: &[(&str, PROPERTYKEY)] = &[
    ("Title", key(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9, 2)),
    ("Subject", key(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9, 3)),
    ("Author", key(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9, 4)),
    ("Pages", key(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9, 14)),
    ("Artist", key(0x56a3372e_ce9c_11d2_9f0e_006097c686f6, 2)),
    ("Album", key(0x56a3372e_ce9c_11d2_9f0e_006097c686f6, 4)),
    ("Year", key(0x56a3372e_ce9c_11d2_9f0e_006097c686f6, 5)),
    ("Track", key(0x56a3372e_ce9c_11d2_9f0e_006097c686f6, 7)),
    ("Genre", key(0x56a3372e_ce9c_11d2_9f0e_006097c686f6, 11)),
    ("Length", key(0x64440490_4c8b_11d1_8b70_080036b11a03, 3)),
    ("Audio bit rate", key(0x64440490_4c8b_11d1_8b70_080036b11a03, 4)),
    ("Sample rate", key(0x64440490_4c8b_11d1_8b70_080036b11a03, 5)),
    ("Width", key(0x6444048f_4c8b_11d1_8b70_080036b11a03, 3)),
    ("Height", key(0x6444048f_4c8b_11d1_8b70_080036b11a03, 4)),
    ("Frame width", key(0x64440491_4c8b_11d1_8b70_080036b11a03, 3)),
    ("Frame height", key(0x64440491_4c8b_11d1_8b70_080036b11a03, 4)),
    ("Frame rate", key(0x64440491_4c8b_11d1_8b70_080036b11a03, 6)),
    ("Video bit rate", key(0x64440491_4c8b_11d1_8b70_080036b11a03, 8)),
    ("Date taken", key(0x14b81da1_0135_4d31_96d9_6cbfc9671a99, 36867)),
    ("Camera maker", key(0x14b81da1_0135_4d31_96d9_6cbfc9671a99, 271)),
    ("Camera", key(0x14b81da1_0135_4d31_96d9_6cbfc9671a99, 272)),
    ("Aperture", key(0x14b81da1_0135_4d31_96d9_6cbfc9671a99, 33437)),
    ("Exposure", key(0x14b81da1_0135_4d31_96d9_6cbfc9671a99, 33434)),
    ("ISO", key(0x14b81da1_0135_4d31_96d9_6cbfc9671a99, 34855)),
    ("Focal length", key(0x14b81da1_0135_4d31_96d9_6cbfc9671a99, 37386)),
    ("Description", key(0x0cef7d53_fa64_11d1_a203_0000f81fedee, 3)),
    ("Version", key(0x0cef7d53_fa64_11d1_a203_0000f81fedee, 4)),
    ("Company", key(0xd5cdd502_2e9c_101b_9397_08002b2cf9ae, 15)),
];

const fn key(fmt: u128, pid: u32) -> PROPERTYKEY {
    PROPERTYKEY { fmtid: windows::core::GUID::from_u128(fmt), pid }
}

/// What a file says about itself: dimensions, length, camera and so on.
fn facts(path: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    unsafe {
        let Ok(store) = SHGetPropertyStoreFromParsingName::<_, _, IPropertyStore>(&HSTRING::from(path.as_os_str()), None, GPS_DEFAULT) else { return out };
        for (name, k) in FACTS {
            let Ok(v) = store.GetValue(k) else { continue };
            if let Ok(s) = PSFormatForDisplayAlloc(k, &v, PDFF_DEFAULT) {
                let text = s.to_string().unwrap_or_default();
                CoTaskMemFree(Some(s.0 as *const _));
                // Windows puts marks for writing direction around dates.
                let text: String = text.chars().filter(|c| !matches!(c, '\u{200e}' | '\u{200f}')).collect();
                if !text.trim().is_empty() {
                    out.push((name.to_string(), text.trim().to_string()));
                }
            }
        }
        let number = |k: PROPERTYKEY| store.GetValue(&k).ok().and_then(|v| PropVariantToDouble(&v).ok());
        let (north, east) = (number(key(0x0f55cde2_4f49_450d_92c1_dcd16301b1b7, 100)), number(key(0x4679c1b5_844d_4590_baf5_f322231f1b81, 100)));
        out.extend(north.zip(east).and_then(|(n, e)| place(n, e)).map(|p| ("Place".to_string(), p)));
    }
    out
}

/// Where a photo was taken, the way maps write it. Cameras without a signal leave zeros behind.
fn place(north: f64, east: f64) -> Option<String> {
    let real = (-90.0..=90.0).contains(&north) && (-180.0..=180.0).contains(&east) && (north, east) != (0.0, 0.0);
    let one = |n: f64, a: char, b: char| format!("{:.5}\u{b0} {}", n.abs(), if n < 0.0 { b } else { a });
    real.then(|| format!("{}, {}", one(north, 'N', 'S'), one(east, 'E', 'W')))
}

/// Details for new names, as plain as possible. A date is local time: "20240503101112".
fn details(path: &Path, want: &[Detail]) -> Vec<String> {
    use std::os::windows::fs::MetadataExt;
    const PHOTO: u128 = 0x14b81da1_0135_4d31_96d9_6cbfc9671a99;
    const IMAGE: u128 = 0x6444048f_4c8b_11d1_8b70_080036b11a03;
    const VIDEO: u128 = 0x64440491_4c8b_11d1_8b70_080036b11a03;
    const MUSIC: u128 = 0x56a3372e_ce9c_11d2_9f0e_006097c686f6;
    const ABOUT: u128 = 0xf29f85e0_4ff9_1068_ab91_08002b27b3d9;
    const SOUND: u128 = 0x64440490_4c8b_11d1_8b70_080036b11a03;
    const ENCODED: PROPERTYKEY = key(0x2e4b640d_5019_46d8_8881_55414cc5caa0, 100);
    // Reading a file that is only in the cloud would download it.
    let far = std::fs::symlink_metadata(path).is_ok_and(|m| m.file_attributes() & CLOUD_ONLY != 0);
    let flags = if far { GPS_FASTPROPERTIESONLY } else { GPS_DEFAULT };
    unsafe {
        let Ok(store) = SHGetPropertyStoreFromParsingName::<_, _, IPropertyStore>(&HSTRING::from(path.as_os_str()), None, flags) else { return vec![String::new(); want.len()] };
        let number = |k: PROPERTYKEY| store.GetValue(&k).ok().and_then(|v| PropVariantToUInt64(&v).ok()).filter(|&n| n > 0);
        let text = |k: PROPERTYKEY| {
            let v = store.GetValue(&k).ok()?;
            let s = PropVariantToStringAlloc(&v).ok()?;
            let t = s.to_string().unwrap_or_default();
            CoTaskMemFree(Some(s.0 as *const _));
            Some(t.replace("; ", ", ").trim().to_string()).filter(|t| !t.is_empty())
        };
        let moment = |k: PROPERTYKEY| {
            let v = store.GetValue(&k).ok()?;
            let f = PropVariantToFileTime(&v, PSTF_UTC).ok()?;
            let t = fmt::local((f.dwHighDateTime as i64) << 32 | f.dwLowDateTime as i64)?;
            Some(format!("{:04}{:02}{:02}{:02}{:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond))
        };
        let one = |d: &Detail| match d {
            Detail::Taken => moment(key(PHOTO, 36867)).or_else(|| moment(ENCODED)),
            Detail::Camera => text(key(PHOTO, 272)),
            Detail::Width => number(key(IMAGE, 3)).or_else(|| number(key(VIDEO, 3))).map(|n| n.to_string()),
            Detail::Height => number(key(IMAGE, 4)).or_else(|| number(key(VIDEO, 4))).map(|n| n.to_string()),
            Detail::Title => text(key(ABOUT, 2)),
            Detail::Author => text(key(ABOUT, 4)),
            Detail::Artist => text(key(MUSIC, 2)),
            Detail::Album => text(key(MUSIC, 4)),
            Detail::Track => number(key(MUSIC, 7)).map(|n| n.to_string()),
            Detail::Length => number(key(SOUND, 3)).map(|n| {
                let s = n / 10_000_000;
                if s < 3600 { format!("{}.{:02}", s / 60, s % 60) } else { format!("{}.{:02}.{:02}", s / 3600, s / 60 % 60, s % 60) }
            }),
        };
        want.iter().map(|d| one(d).unwrap_or_default()).collect()
    }
}

/// Requests that open something.
fn act(ask: Ask) -> Tell {
    let done = |r: Res<()>, path: PathBuf| {
        let failed = match r {
            // Saying no to the administrator prompt isn't a failure.
            Err(e) if e.code() != ERROR_CANCELLED.to_hresult() => vec![Failure { path, text: plain(&e), denied: e.code() == E_ACCESSDENIED }],
            _ => Vec::new(),
        };
        Tell::Done(Outcome { failed, ..Default::default() })
    };
    unsafe {
        match ask {
            Ask::Open { paths, verb, args, dir } => {
                let mut last = Ok(());
                let mut at = PathBuf::new();
                for p in paths {
                    if let Err(e) = execute(&p, &verb, &args, dir.as_deref()) {
                        last = Err(e);
                        at = p;
                    }
                }
                done(last, at)
            }
            Ask::OpenWith(p) => {
                let f = HSTRING::from(p.as_os_str());
                let info = OPENASINFO { pcszFile: PCWSTR(f.as_ptr()), pcszClass: PCWSTR::null(), oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_REGISTER_EXT | OAIF_EXEC };
                done(SHOpenWithDialog(None, &info), p)
            }
            Ask::Programs => Tell::Handlers(programs().unwrap_or_default()),
            Ask::Openers(list) => Tell::Openers(list.into_iter().map(|e| openers(e)).collect()),
            Ask::OpenBy { paths, handler } => {
                let first = paths.first().cloned().unwrap_or_default();
                done(open_by(&paths, &handler), first)
            }
            Ask::Menu { paths, x, y, more } => match menu(&paths, x, y, more) {
                Ok(v) => Tell::Verb(v),
                Err(e) => Tell::Done(Outcome { failed: vec![Failure { path: paths.into_iter().next().unwrap_or_default(), text: plain(&e), denied: false }], ..Default::default() }),
            },
            Ask::Properties(paths) => {
                let r = if let [one] = &paths[..] {
                    SHObjectProperties(None, SHOP_FILEPATH, &HSTRING::from(one.as_os_str()), None).ok()
                } else {
                    items(&paths).and_then(|a| a.BindToHandler::<_, IDataObject>(None, &BHID_DataObject)).and_then(|d| SHMultiFileProperties(&d, 0))
                };
                done(r, paths.into_iter().next().unwrap_or_default())
            }
            Ask::Classic { op, pairs } => classic(op, pairs),
            Ask::Link { target, at } => done(link(&target, &at), at),
            Ask::Resolve(p) => match resolve(&p) {
                Ok(t) => Tell::Done(Outcome { done: vec![(p, t)], ..Default::default() }),
                Err(e) => done(Err(e), p),
            },
            Ask::Wallpaper(p) => {
                let r = CoCreateInstance::<_, IDesktopWallpaper>(&DesktopWallpaper, None, CLSCTX_ALL).and_then(|d| d.SetWallpaper(None, &HSTRING::from(p.as_os_str())));
                done(r, p)
            }
            Ask::Eject(p) => done(verb(std::slice::from_ref(&p), "eject"), p),
            Ask::Nearby => Tell::Handlers(nearby().unwrap_or_default()),
            Ask::SignIn(p) => done(sign_in(&p), p),
            Ask::MapDrive(p) => match map_drive(p.as_deref()) {
                Ok(root) => Tell::Done(Outcome { done: vec![(p.unwrap_or_default(), root)], ..Default::default() }),
                Err(e) => done(Err(e), p.unwrap_or_default()),
            },
            Ask::Unmap(p) => {
                let name = p.to_string_lossy().trim_end_matches('\\').to_string();
                done(WNetCancelConnection2W(&HSTRING::from(name), CONNECT_UPDATE_PROFILE, false).ok(), p)
            }
            Ask::Windows(w) => windows_side(w),
            Ask::Taskbar(list) => {
                // One with a home of its own isn't the one in the taskbar.
                if crate::config::Config::home().is_none() {
                    taskbar(list);
                }
                Tell::Done(Outcome::default())
            }
            _ => Tell::Done(Outcome::default()),
        }
    }
}

/// Where Windows keeps programs, menus and settings. A home of its own, as tests have, keeps its
/// hands off all of them.
fn places() -> Result<integrate::Places, String> {
    let Some(home) = crate::config::Config::home() else { return integrate::Places::real() };
    Ok(integrate::Places {
        programs: home.join("Programs"),
        start_menu: home.join("Start menu"),
        desktop: home.join("Desktop"),
        settings: home.clone(),
        data: home,
        registry: "Software\\Sift test\\".into(),
    })
}

/// Tells Windows about this program, or takes that back.
fn windows_side(wish: Wish) -> Tell {
    let places = match places() {
        Ok(p) => p,
        Err(e) => return Tell::Windows { state: Default::default(), wrong: Some(e) },
    };
    let me = std::env::current_exe().unwrap_or_default();
    let install = || integrate::install(&places, &me, env!("CARGO_PKG_VERSION"));
    // Windows remembers where the program is, so that has to be a place where it stays.
    let there = || integrate::state(&places).installed.map_or_else(install, Ok);
    let r = match wish {
        Wish::Look => Ok(()),
        Wish::Turn(way, true) => there().and_then(|exe| integrate::turn(&places, way, true, &exe)),
        Wish::Turn(way, false) => integrate::turn(&places, way, false, &me),
        Wish::Keys(k) => there().and_then(|exe| integrate::set_hotkey(&places, k, &exe)),
        Wish::Install => install().map(|_| ()),
        Wish::Remove { settings } => integrate::remove(&places, settings),
    };
    Tell::Windows { state: integrate::state(&places), wrong: r.err() }
}

/// Fills the menu that opens with a right click on the program's button in the taskbar.
fn taskbar(list: Vec<(String, String, i32)>) {
    use integrate::jump::{quoted, set, Entry};
    let me = std::env::current_exe().unwrap_or_default();
    let icons = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into())).join("System32\\imageres.dll");
    let tasks = [
        Entry { title: "New window".into(), args: "--new-window".into(), icon: None, tip: String::new() },
        Entry { title: "Recent files".into(), args: "app:recent".into(), icon: None, tip: String::new() },
    ];
    let pins = list.into_iter().map(|(title, place, icon)| Entry { title, args: quoted(Path::new(&place)), icon: Some((icons.clone(), icon)), tip: place }).collect();
    let _ = set(&me, &tasks, &[("Pinned".into(), pins)]);
}

/// An error without the code Windows adds to it.
pub fn plain(e: &windows::core::Error) -> String {
    let m = e.message();
    let m = m.trim().trim_end_matches('.');
    if m.is_empty() {
        format!("Windows couldn\u{2019}t do this ({:#010x}).", e.code().0)
    } else {
        format!("{m}.")
    }
}

unsafe fn execute(p: &Path, verb: &str, args: &str, dir: Option<&Path>) -> Res<()> {
    let file = HSTRING::from(p.as_os_str());
    let (verb, args) = (HSTRING::from(verb), HSTRING::from(args));
    let dir = HSTRING::from(dir.or(p.parent()).unwrap_or(p).as_os_str());
    let text = |h: &HSTRING| if h.is_empty() { PCWSTR::null() } else { PCWSTR(h.as_ptr()) };
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        // Without this flag Windows may still need this thread after the call returns.
        fMask: SEE_MASK_NOASYNC,
        lpVerb: text(&verb),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: text(&args),
        lpDirectory: text(&dir),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    ShellExecuteExW(&mut info)
}

/// Every program in the start menu, the ones from the Store too, with the address Windows starts
/// it by.
unsafe fn programs() -> Res<Vec<Handler>> {
    let all: IShellItem = SHCreateItemFromParsingName(w!("shell:AppsFolder"), None)?;
    let mut list = children(&all, SIGDN_PARENTRELATIVEPARSING)?;
    list.iter_mut().for_each(|h| h.id.insert_str(0, "shell:AppsFolder\\"));
    Ok(list)
}

/// The computers Windows finds in the network. It takes its time for that.
unsafe fn nearby() -> Res<Vec<Handler>> {
    let all: IShellItem = SHGetKnownFolderItem(&FOLDERID_NetworkFolder, KF_FLAG_DEFAULT, None)?;
    let mut list = children(&all, SIGDN_DESKTOPABSOLUTEPARSING)?;
    // Printers, televisions and routers are in there, too.
    list.retain(|h| crate::app::network::server(Path::new(&h.id)).is_some());
    Ok(list)
}

/// Windows asks for the name and the password, and keeps them when somebody ticks the box for it.
unsafe fn sign_in(p: &Path) -> Res<()> {
    let at = HSTRING::from(p.as_os_str());
    let r = NETRESOURCEW { dwType: RESOURCETYPE_ANY, lpRemoteName: PWSTR(at.as_ptr() as *mut u16), ..Default::default() };
    WNetAddConnection3W(None, &r, PCWSTR::null(), PCWSTR::null(), CONNECT_INTERACTIVE | CONNECT_PROMPT).ok()
}

/// Shows Windows' dialog for network drives. Returns the new drive.
unsafe fn map_drive(p: Option<&Path>) -> Res<PathBuf> {
    let at = p.map(|p| HSTRING::from(p.as_os_str()));
    let name = at.as_ref().map_or(PWSTR::null(), |a| PWSTR(a.as_ptr() as *mut u16));
    let mut r = NETRESOURCEW { dwType: RESOURCETYPE_DISK, lpRemoteName: name, ..Default::default() };
    let mut c = CONNECTDLGSTRUCTW { cbStructure: std::mem::size_of::<CONNECTDLGSTRUCTW>() as u32, lpConnRes: &mut r, dwFlags: if p.is_some() { CONNDLG_RO_PATH } else { CONNDLG_USE_MRU }, ..Default::default() };
    match WNetConnectionDialog1W(&mut c) {
        NO_ERROR if (1..=26).contains(&c.dwDevNum) => Ok(format!("{}:\\", (b'A' + c.dwDevNum as u8 - 1) as char).into()),
        // Somebody thought better of it.
        NO_ERROR | WIN32_ERROR(u32::MAX) => Err(ERROR_CANCELLED.to_hresult().into()),
        e => Err(e.to_hresult().into()),
    }
}

/// What is in a folder of Windows' own, with names of the given kind.
unsafe fn children(all: &IShellItem, what: SIGDN) -> Res<Vec<Handler>> {
    let list: IEnumShellItems = all.BindToHandler(None, &BHID_EnumItems)?;
    let text = |i: &IShellItem, what: SIGDN| i.GetDisplayName(what).map(|s| taken(s));
    let mut out: Vec<Handler> = Vec::new();
    loop {
        let mut some: [Option<IShellItem>; 16] = Default::default();
        let mut n = 0;
        // Says no when fewer than that are left, and still hands them over.
        let _ = list.Next(&mut some, Some(&mut n));
        for i in some.iter().take(n as usize).flatten() {
            if let (Ok(name), Ok(id)) = (text(i, SIGDN_NORMALDISPLAY), text(i, what)) {
                if !name.is_empty() && !id.is_empty() {
                    out.push(Handler { id, name });
                }
            }
        }
        if n == 0 || out.len() > 3000 {
            return Ok(out);
        }
    }
}

/// The program that Windows opens files with that end like this, and all that say they can.
unsafe fn openers(what: String) -> (String, String, Vec<Handler>) {
    let called = |of: &str, how: ASSOCF| {
        let mut buf = [0u16; 260];
        let mut n = buf.len() as u32;
        let r = AssocQueryStringW(how, ASSOCSTR_FRIENDLYAPPNAME, &HSTRING::from(of), None, Some(PWSTR(buf.as_mut_ptr())), &mut n);
        if r.is_ok() { String::from_utf16_lossy(&buf[..buf.iter().position(|c| *c == 0).unwrap_or(0)]) } else { String::new() }
    };
    if what.contains('\\') {
        let name = called(&what, ASSOCF_INIT_BYEXENAME);
        return (what, name, Vec::new());
    }
    let ext = format!(".{what}");
    (what, called(&ext, ASSOCF_INIT_IGNOREUNKNOWN), handlers(&ext))
}

/// Programs that say they can open files with this ending.
unsafe fn handlers(ext: &str) -> Vec<Handler> {
    let mut out: Vec<Handler> = Vec::new();
    for h in all_handlers(ext) {
        if let (Ok(id), Ok(name)) = (id_of(&h), h.GetUIName().map(|s| taken(s))) {
            if !out.iter().any(|o| o.name == name) {
                out.push(Handler { id, name });
            }
        }
    }
    out
}
/// What a program goes by, the same after every update: the name of an app from the Store, or the
/// path of any other.
unsafe fn id_of(h: &IAssocHandler) -> Res<String> {
    let app = h.cast::<IObjectWithAppUserModelID>().and_then(|o| o.GetAppID()).map(|s| taken(s));
    app.ok().filter(|a| a.contains('!')).map_or_else(|| h.GetName().map(|s| taken(s)), Ok)
}
unsafe fn all_handlers(ext: &str) -> Vec<IAssocHandler> {
    let mut out = Vec::new();
    if let Ok(all) = SHAssocEnumHandlers(&HSTRING::from(ext), ASSOC_FILTER_RECOMMENDED) {
        loop {
            let mut one = [None];
            let mut n = 0;
            if all.Next(&mut one, Some(&mut n)).is_err() || n == 0 {
                break;
            }
            out.extend(one[0].take());
            if out.len() > 30 {
                break;
            }
        }
    }
    out
}
/// Opens files with a program: one that offers itself for them, one from the start menu, or any
/// other by its path.
unsafe fn open_by(paths: &[PathBuf], id: &str) -> Res<()> {
    let Some(first) = paths.first() else { return Ok(()) };
    // Apps from the Store have no path, and the start menu knows where the others are.
    let store = id.contains('!') && !id.contains('\\');
    let (program, args) = if id.starts_with("shell:") { started_by(id)? } else { (id.to_string(), String::new()) };
    let ext = format!(".{}", first.extension().map(|e| e.to_string_lossy()).unwrap_or_default());
    for h in all_handlers(&ext).into_iter().filter(|_| args.is_empty()) {
        if id_of(&h).is_ok_and(|i| i.eq_ignore_ascii_case(&program)) {
            return h.Invoke(&items(paths)?.BindToHandler::<_, IDataObject>(None, &BHID_DataObject)?);
        }
    }
    // It doesn't offer itself for these files, which doesn't mean that it can't open them. Players
    // make a playlist of what they get at once, and everything else gets files one by one.
    let player = paths.iter().all(|p| matches!(kind::of(p.extension().unwrap_or_default().as_encoded_bytes()), Kind::Video | Kind::Audio));
    let lines = lines(paths, player);
    if store {
        const HOST: PROPERTYKEY = key(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3, 14);
        const LIKE_ANY_OTHER: u32 = 2;
        let starter: IApplicationActivationManager = CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)?;
        let app = HSTRING::from(&program);
        let Err(no) = starter.ActivateForFile(&app, &items(paths)?, w!("open")) else { return Ok(()) };
        // Windows refuses, but a program that only comes from the Store can be started with a file.
        let entry: IShellItem2 = SHCreateItemFromParsingName(&HSTRING::from(format!("shell:AppsFolder\\{program}")), None)?;
        if entry.GetUInt32(&HOST) != Ok(LIKE_ANY_OTHER) {
            return Err(no);
        }
        return lines.iter().try_for_each(|l| starter.ActivateApplication(&app, &HSTRING::from(l), AO_NONE).map(|_| ()));
    }
    let program = PathBuf::from(program);
    if !program.is_file() {
        return Err(ERROR_FILE_NOT_FOUND.to_hresult().into());
    }
    lines.iter().try_for_each(|l| execute(&program, "", format!("{args} {l}").trim(), first.parent()))
}

/// Files as programs want to be given them: all at once, or one by one. A command can only be so
/// long.
fn lines(paths: &[PathBuf], together: bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in paths {
        let q = integrate::jump::quoted(p);
        match out.last_mut().filter(|l| together && l.len() + q.len() < 20_000) {
            Some(l) => *l += &format!(" {q}"),
            None => out.push(q),
        }
    }
    out
}

/// The program behind an entry of the start menu, and what it is started with.
unsafe fn started_by(entry: &str) -> Res<(String, String)> {
    const TARGET: PROPERTYKEY = key(0xb9b4b3fc_2b51_4a42_b5d8_324146afcf25, 2);
    const ARGUMENTS: PROPERTYKEY = key(0x436f2667_14e2_4feb_b30a_146c53b5b674, 100);
    let i: IShellItem2 = SHCreateItemFromParsingName(&HSTRING::from(entry), None)?;
    let program = taken(i.GetString(&TARGET)?);
    Ok((program, i.GetString(&ARGUMENTS).map(|a| taken(a)).unwrap_or_default()))
}

/// A text that Windows made room for, which goes back to it.
unsafe fn taken(s: PWSTR) -> String {
    let t = s.to_string().unwrap_or_default();
    CoTaskMemFree(Some(s.0 as *const _));
    t
}

/// Files as the shell refers to them.
unsafe fn items(paths: &[PathBuf]) -> Res<IShellItemArray> {
    let mut ids: Vec<*mut ITEMIDLIST> = Vec::with_capacity(paths.len());
    for p in paths {
        let mut id = std::ptr::null_mut();
        if let Err(e) = SHParseDisplayName(&HSTRING::from(p.as_os_str()), None, &mut id, 0, None) {
            ids.into_iter().for_each(|i| ILFree(Some(i)));
            return Err(e);
        }
        ids.push(id);
    }
    let r = SHCreateShellItemArrayFromIDLists(&ids.iter().map(|i| *i as *const _).collect::<Vec<_>>());
    ids.into_iter().for_each(|i| ILFree(Some(i)));
    r
}

/// Runs a command from the menu Windows has for these files, without showing the menu.
unsafe fn verb(paths: &[PathBuf], name: &str) -> Res<()> {
    let cm: IContextMenu = items(paths)?.BindToHandler(None, &BHID_SFUIObject)?;
    let m = CreatePopupMenu()?;
    cm.QueryContextMenu(m, 0, 1, 0x7fff, CMF_NORMAL).ok()?;
    let name = std::ffi::CString::new(name).unwrap_or_default();
    let info = CMINVOKECOMMANDINFO { cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32, lpVerb: PCSTR(name.as_ptr() as *const u8), nShow: SW_SHOWNORMAL.0, ..Default::default() };
    let r = cm.InvokeCommand(&info);
    let _ = DestroyMenu(m);
    r
}

thread_local! {
    /// The menu that is open, which wants to hear about some of our window's messages.
    static OPEN: std::cell::RefCell<Option<IContextMenu>> = const { std::cell::RefCell::new(None) };
}

unsafe extern "system" fn menu_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if matches!(m, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
        let cm = OPEN.with(|c| c.borrow().clone());
        if let Some(cm) = cm {
            if let Ok(c3) = cm.cast::<IContextMenu3>() {
                let mut r = LRESULT(0);
                if c3.HandleMenuMsg2(m, wp, lp, Some(&mut r)).is_ok() {
                    return r;
                }
            } else if let Ok(c2) = cm.cast::<IContextMenu2>() {
                if c2.HandleMenuMsg(m, wp, lp).is_ok() {
                    return LRESULT(if m == WM_INITMENUPOPUP { 0 } else { 1 });
                }
            }
        }
    }
    DefWindowProcW(h, m, wp, lp)
}

/// A window nobody sees, for things that need an owner.
unsafe fn owner(proc: WNDPROC) -> Res<HWND> {
    let module = GetModuleHandleW(None)?;
    let class = WNDCLASSW { lpfnWndProc: proc, hInstance: module.into(), lpszClassName: w!("SiftMenuOwner"), ..Default::default() };
    RegisterClassW(&class);
    CreateWindowExW(WS_EX_TOOLWINDOW, w!("SiftMenuOwner"), None, WS_POPUP, 0, 0, 0, 0, None, None, Some(module.into()), None)
}

/// Shows Windows' own menu for some files. Returns the command when it is one only the window can
/// carry out, such as renaming in place.
unsafe fn menu(paths: &[PathBuf], x: i32, y: i32, more: bool) -> Res<String> {
    let cm: IContextMenu = items(paths)?.BindToHandler(None, &BHID_SFUIObject)?;
    let m = CreatePopupMenu()?;
    cm.QueryContextMenu(m, 0, 1, 0x7fff, CMF_NORMAL | CMF_CANRENAME | CMF_ITEMMENU | if more { CMF_EXTENDEDVERBS } else { 0 }).ok()?;
    let h = owner(Some(menu_proc))?;
    OPEN.with(|c| *c.borrow_mut() = Some(cm.clone()));
    let _ = SetForegroundWindow(h);
    let pick = TrackPopupMenuEx(m, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, x, y, h, None).0;
    let mut said = String::new();
    let mut r = Ok(());
    if pick > 0 {
        let mut name = [0u16; 128];
        let known = cm.GetCommandString(pick as usize - 1, GCS_VERBW, None, PSTR(name.as_mut_ptr() as *mut u8), name.len() as u32).is_ok();
        let name = if known { String::from_utf16_lossy(&name[..name.iter().position(|c| *c == 0).unwrap_or(0)]).to_lowercase() } else { String::new() };
        // These act on the list of files, which is ours.
        if matches!(name.as_str(), "rename" | "cut" | "copy" | "delete" | "paste") {
            said = name;
        } else {
            let info = CMINVOKECOMMANDINFO { cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32, hwnd: h, lpVerb: PCSTR((pick as usize - 1) as *const u8), nShow: SW_SHOWNORMAL.0, ..Default::default() };
            r = cm.InvokeCommand(&info);
        }
    }
    OPEN.with(|c| c.borrow_mut().take());
    let _ = DestroyMenu(m);
    let _ = DestroyWindow(h);
    // Choosing "Cancel" in a command's own dialog comes back as an error too.
    match r {
        Err(e) if e.code() != ERROR_CANCELLED.to_hresult() && e.code() != E_ABORT => Err(e),
        _ => Ok(said),
    }
}

/// Copies, moves or deletes the way Explorer does, with its window and its request for
/// administrator rights.
unsafe fn classic(op: Classic, pairs: Vec<(PathBuf, PathBuf)>) -> Tell {
    let first = pairs.first().map(|p| p.0.clone()).unwrap_or_default();
    let run = || -> Res<bool> {
        let f: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        let mut flags = FOFX_SHOWELEVATIONPROMPT | FOF_NOCONFIRMMKDIR | FOF_ALLOWUNDO;
        if op == Classic::Delete {
            flags |= FOFX_RECYCLEONDELETE;
        }
        f.SetOperationFlags(flags)?;
        let item = |p: &Path| SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(p.as_os_str()), None);
        for (from, to) in &pairs {
            let name = HSTRING::from(to.file_name().unwrap_or_default());
            let folder = || item(to.parent().unwrap_or(to));
            match op {
                Classic::Copy => f.CopyItem(&item(from)?, &folder()?, &name, None)?,
                Classic::Move => f.MoveItem(&item(from)?, &folder()?, &name, None)?,
                Classic::Rename => f.RenameItem(&item(from)?, &name, None)?,
                Classic::Delete => f.DeleteItem(&item(from)?, None)?,
                Classic::NewFolder => f.NewItem(&folder()?, 0x10, &name, None, None)?,
            }
        }
        f.PerformOperations()?;
        Ok(f.GetAnyOperationsAborted()?.as_bool())
    };
    match run() {
        Ok(stopped) => Tell::Done(Outcome { done: if stopped { Vec::new() } else { pairs }, stopped, ..Default::default() }),
        Err(e) if e.code() == ERROR_CANCELLED.to_hresult() || e.code() == COPYENGINE_E_USER_CANCELLED => Tell::Done(Outcome { stopped: true, ..Default::default() }),
        Err(e) => Tell::Done(Outcome { failed: vec![Failure { path: first, text: plain(&e), denied: false }], ..Default::default() }),
    }
}

unsafe fn link(target: &Path, at: &Path) -> Res<()> {
    let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
    l.SetPath(&HSTRING::from(target.as_os_str()))?;
    if let Some(d) = target.parent() {
        l.SetWorkingDirectory(&HSTRING::from(d.as_os_str()))?;
    }
    l.cast::<IPersistFile>()?.Save(&HSTRING::from(at.as_os_str()), true)
}
unsafe fn resolve(p: &Path) -> Res<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
    l.cast::<IPersistFile>()?.Load(&HSTRING::from(p.as_os_str()), STGM_READ)?;
    let mut buf = [0u16; 1024];
    l.GetPath(&mut buf, std::ptr::null_mut(), 0)?;
    let n = buf.iter().position(|c| *c == 0).unwrap_or(0);
    if n == 0 {
        return Err(E_FAIL.into());
    }
    Ok(OsString::from_wide(&buf[..n]).into())
}

/// Whether this process has any window that can be seen.
fn has_windows() -> bool {
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid == GetCurrentProcessId() && IsWindowVisible(h).as_bool() {
            *(l.0 as *mut bool) = true;
            return false.into();
        }
        true.into()
    }
    let mut found = false;
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut found as *mut _ as isize));
    }
    found
}

/// Keeps handling messages while a dialog is open. Gives one a moment to appear first.
fn stay_for_windows() {
    let start = Instant::now();
    let mut seen = Instant::now();
    unsafe {
        let mut m = MSG::default();
        loop {
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
            if has_windows() {
                seen = Instant::now();
            }
            if seen.elapsed() > Duration::from_millis(700) && start.elapsed() > Duration::from_secs(2) {
                return;
            }
            MsgWaitForMultipleObjectsEx(None, 120, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
}

