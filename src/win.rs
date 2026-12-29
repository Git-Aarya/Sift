//! The window: turns Windows' messages into calls on [`App`], and puts its frames on screen.
//!
//! The loop sleeps until there is input, a finished job, a changed folder or something due by the
//! clock. While something moves it draws once per screen refresh. Otherwise it does nothing.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gfx::Screen;
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Devices::PortableDevices::GUID_DEVINTERFACE_WPD;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::DataExchange::{AddClipboardFormatListener, COPYDATASTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemServices::{MK_LBUTTON, MK_MBUTTON, MK_RBUTTON, MK_XBUTTON1, MK_XBUTTON2};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{ITaskbarList3, TaskbarList, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_NORMAL};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::input::{Mods, Mouse};
use crate::app::place::Place;
use crate::app::{copies, Act, App};
use crate::cmd::{Cmd, Key};
use crate::config::Config;
use crate::store::Store;
use crate::sys::data::{self, Data};
use crate::sys::drag::{self, Effect, Held, Taker};
use crate::sys::errors::{self, careful};
use crate::sys::reg;
use crate::ui::{Cursor, Wid};

/// A job finished on another thread.
const WM_WAKE: u32 = WM_APP + 1;
/// The whole program should end, and not only one window.
const WM_LEAVE: u32 = WM_APP + 2;
/// Another window wrote the settings.
const WM_SETTINGS: u32 = WM_APP + 3;
/// The name of a window that waits unseen until someone wants it.
const WAITING: PCWSTR = w!("Sift is waiting");
/// Marks our own WM_COPYDATA messages.
const OPEN_TAG: usize = 0x5349_4654;
/// Without focus for this long, the app gives back memory it can rebuild.
const TRIM_AFTER: f64 = 20.0;
/// Paint while Windows runs a loop of its own: moving the window, and dragging files.
const MOVE_TIMER: usize = 1;
const DRAG_TIMER: usize = 2;

struct Win {
    access: std::cell::OnceCell<access::Access>,
    hwnd: Cell<HWND>,
    app: RefCell<App>,
    screen: RefCell<Screen>,
    start: Instant,
    dirty: Cell<bool>,
    /// The window's own pixels were lost and have to be painted in full.
    all: Cell<bool>,
    /// Click counting, since Windows stops at two.
    last_click: Cell<(u32, i32, i32, u8, u32)>,
    /// A button went down in here, so this window hears about the mouse wherever it goes.
    holds_mouse: Cell<bool>,
    /// The next character belongs to a key press that was already used.
    swallow: Cell<bool>,
    /// Alt was pressed, and nothing else since.
    alt: Cell<bool>,
    tracking: Cell<bool>,
    /// Inside Windows' own loop for moving or resizing.
    modal: Cell<bool>,
    left_at: Cell<Option<f64>>,
    before_full: Cell<Option<(WINDOWPLACEMENT, isize)>>,
    /// The button on the taskbar, and the progress it shows in thousandths. Negative ones have a
    /// meaning: nothing at all, or no telling how much.
    taskbar: RefCell<Option<ITaskbarList3>>,
    progress: Cell<i32>,
    /// What the taskbar calls this window.
    title: RefCell<String>,
    /// Nobody has seen this window yet. It is there to open faster.
    waiting: Cell<bool>,
    /// The program ends with this window, even when it should stay ready otherwise.
    leaving: Cell<bool>,
    /// Somebody asked to close it while the app was in the middle of something.
    pending_close: Cell<bool>,
    /// In the middle of something that the window has to outlive.
    held: Cell<bool>,
    quit: Cell<bool>,
    /// Mistakes in the program that came to light: when the first one was, and how many since then.
    mistakes: Cell<(f64, u32)>,
    /// It has been started because of one.
    again: bool,
}

const NO_PROGRESS: i32 = -2;

thread_local! {
    static WIN: RefCell<Option<std::rc::Rc<Win>>> = const { RefCell::new(None) };
}

fn win() -> Option<std::rc::Rc<Win>> {
    WIN.with(|w| w.try_borrow().ok().and_then(|w| w.clone()))
}

/// What to open, and how.
#[derive(Default)]
pub struct Start {
    pub places: Vec<String>,
    /// Keeps it from becoming a tab in a window that is already open.
    pub new_window: bool,
    /// Stay unseen until somebody wants a window.
    pub wait: bool,
    /// Ask whether Sift should be removed from this PC.
    pub remove: bool,
    /// The last window had to give up.
    pub again: bool,
}

/// What Windows knows these windows by. With settings of their own they also keep to themselves, so
/// a test never talks to the window somebody is working in.
fn class() -> PCWSTR {
    static NAME: std::sync::OnceLock<Vec<u16>> = std::sync::OnceLock::new();
    let name = NAME.get_or_init(|| {
        let own = Config::home().map(|h| h.to_string_lossy().bytes().fold(5381u32, |a, b| a.wrapping_mul(33) ^ b as u32));
        let text = own.map_or("SiftWindow".into(), |n| format!("SiftWindow {n:x}"));
        text.encode_utf16().chain([0]).collect()
    });
    PCWSTR(name.as_ptr())
}

/// Every window of Sift, the one on top first.
fn windows() -> Vec<HWND> {
    let mut all: Vec<HWND> = Vec::new();
    while let Ok(h) = unsafe { FindWindowExW(None, all.last().copied(), class(), PCWSTR::null()) } {
        if all.len() >= 200 || all.contains(&h) {
            break;
        }
        all.push(h);
    }
    all
}

/// The windows of other processes, without the one that waits.
fn others() -> Vec<HWND> {
    let me = std::process::id();
    let waiting = unsafe { FindWindowW(class(), WAITING) }.unwrap_or_default();
    windows().into_iter().filter(|&h| h != waiting && pid(h) != me).collect()
}

fn pid(h: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}

/// Says something to every window of other processes.
fn tell(list: &[HWND], m: u32) {
    for &h in list {
        unsafe {
            let _ = PostMessageW(Some(h), m, WPARAM(0), LPARAM(0));
        }
    }
}

/// Ends all other windows, and says whether that worked. Takes a moment.
pub fn close_others() -> bool {
    let me = std::process::id();
    let left = || windows().into_iter().filter(|&h| pid(h) != me).collect::<Vec<_>>();
    tell(&left(), WM_LEAVE);
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if left().is_empty() {
            // Their processes need a little longer than their windows.
            std::thread::sleep(Duration::from_millis(300));
            return true;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    false
}

/// Hands a request to a window that is there already. Returns whether it took it.
fn hand_over(h: HWND, s: &Start) -> bool {
    unsafe {
        let body = serde_json::json!({ "places": s.places, "remove": s.remove }).to_string();
        let data = COPYDATASTRUCT { dwData: OPEN_TAG, cbData: body.len() as u32, lpData: body.as_ptr() as *mut _ };
        let _ = AllowSetForegroundWindow(pid(h));
        let mut took = 0usize;
        let sent = SendMessageTimeoutW(h, WM_COPYDATA, WPARAM(0), LPARAM(&data as *const _ as isize), SMTO_ABORTIFHUNG, 3000, Some(&mut took));
        sent.0 != 0 && took == 1
    }
}

/// Opens the window and runs until it closes.
pub fn run(s: Start) {
    let (store, cfg, problem) = Store::open(Config::file());
    if s.wait {
        // One that waits is enough, and one that is open does the same.
        if !windows().is_empty() {
            return;
        }
    } else {
        // The one that waits becomes the new window at once.
        if unsafe { FindWindowW(class(), WAITING) }.is_ok_and(|h| hand_over(h, &s)) {
            return;
        }
        if !s.new_window && cfg.open_in_tab && windows().first().is_some_and(|&h| hand_over(h, &s)) {
            return;
        }
    }
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let target = Arc::new(AtomicIsize::new(0));
        let t = target.clone();
        let place = cfg.window.clone();
        let mut app = App::new(
            cfg,
            move || {
                let h = t.load(Ordering::Relaxed);
                if h != 0 {
                    let _ = PostMessageW(Some(HWND(h as *mut _)), WM_WAKE, WPARAM(0), LPARAM(0));
                }
            },
            false,
        );
        app.use_store(store, problem);
        if !s.wait {
            open_first(&mut app, &s);
        }
        if s.again {
            app.tell_mistake();
        }
        let Some(w) = create(app, placement(&place), &s) else { return };
        target.store(w.hwnd.get().0 as isize, Ordering::Relaxed);
        w.with(|a| a.guard_keys());
        if s.wait {
            w.give_back();
        } else {
            w.appear();
        }
        w.pump();
        copies::clean_up(true);
        let stay = !w.leaving.get() && w.app.try_borrow().is_ok_and(|a| a.cfg.background);
        WIN.with(|c| c.borrow_mut().take());
        drop(w);
        // A new process and not this one, which may have grown.
        if stay && windows().is_empty() {
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::process::Command::new(exe).arg("--background").spawn();
            }
        }
    }
}

/// Makes the window around an app, without showing it yet.
unsafe fn create(app: App, (x, y, cx, cy): (i32, i32, i32, i32), s: &Start) -> Option<std::rc::Rc<Win>> {
    let module = GetModuleHandleW(None).unwrap_or_default();
    let info = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(proc),
        hInstance: module.into(),
        hIcon: LoadIconW(Some(module.into()), PCWSTR(1 as *const u16)).unwrap_or_default(),
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        lpszClassName: class(),
        ..Default::default()
    };
    RegisterClassExW(&info);
    let w = std::rc::Rc::new(Win {
        access: Default::default(),
        hwnd: Cell::new(HWND::default()),
        app: RefCell::new(app),
        screen: RefCell::new(Screen::new()),
        start: Instant::now(),
        dirty: Cell::new(true),
        all: Cell::new(true),
        last_click: Cell::new((0, 0, 0, 0, 0)),
        holds_mouse: Cell::new(false),
        swallow: Cell::new(false),
        alt: Cell::new(false),
        tracking: Cell::new(false),
        modal: Cell::new(false),
        left_at: Cell::new(None),
        before_full: Cell::new(None),
        taskbar: RefCell::new(None),
        progress: Cell::new(NO_PROGRESS),
        title: RefCell::default(),
        waiting: Cell::new(s.wait),
        leaving: Cell::new(false),
        pending_close: Cell::new(false),
        held: Cell::new(false),
        quit: Cell::new(false),
        mistakes: Cell::new((0.0, 0)),
        again: s.again,
    });
    WIN.with(|c| *c.borrow_mut() = Some(w.clone()));
    let hwnd = CreateWindowExW(WS_EX_APPWINDOW, class(), if s.wait { WAITING } else { w!("Sift") }, WS_OVERLAPPEDWINDOW, x, y, cx, cy, None, None, Some(module.into()), None).ok()?;
    w.hwnd.set(hwnd);
    // Creation came before the app could answer, so ask again for the frame without a title bar.
    let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
    Some(w)
}

/// Passes on what is dragged over the window.
struct Drops;

impl Drops {
    fn to<R: Default>(x: i32, y: i32, f: impl FnOnce(&mut App, f32, f32) -> R) -> R {
        let Some(w) = win() else { return R::default() };
        let mut p = POINT { x, y };
        unsafe {
            let _ = ScreenToClient(w.hwnd.get(), &mut p);
        }
        let (x, y) = w.units(p.x, p.y);
        w.with(|a| f(a, x, y)).unwrap_or_default()
    }
}

impl Taker for Drops {
    fn over(&self, paths: &[PathBuf], x: i32, y: i32, held: Held) -> Effect {
        Self::to(x, y, |a, x, y| a.drag_over(paths, x, y, held))
    }
    fn left(&self) {
        Self::to(0, 0, |a, _, _| a.drag_left())
    }
    fn dropped(&self, d: Data, x: i32, y: i32, held: Held) -> Effect {
        let e = Self::to(x, y, |a, x, y| a.drag_dropped(d, x, y, held));
        if let Some(w) = win() {
            unsafe {
                let _ = SetForegroundWindow(w.hwnd.get());
            }
        }
        e
    }
}

/// The tabs a new window starts with.
fn open_first(app: &mut App, s: &Start) {
    let asked: Vec<Place> = s.places.iter().filter_map(|p| Place::given(p)).collect();
    if asked.is_empty() && app.cfg.restore_tabs {
        let (tabs, active) = (app.cfg.tabs.clone(), app.cfg.active_tab);
        for t in tabs.iter().take(30) {
            let v: Vec<Place> = t.iter().filter_map(|s| Place::parse(s)).collect();
            if !v.is_empty() {
                app.add_tab(v, true);
            }
        }
        if !app.tabs.is_empty() {
            app.show_tab(active);
        }
    }
    open_all(app, asked);
    if app.tabs.is_empty() {
        let p = app.start_place();
        app.add_tab(vec![p], true);
    }
    if s.remove {
        app.open_settings(7);
        app.ask_to_remove();
    }
}

fn open_all(app: &mut App, places: Vec<Place>) {
    for p in places {
        match &p {
            // A file, as when another program asks to show one. Drives that take their time are
            // asked while the folder is read.
            Place::Folder(f) if !app.world.is_slow(f) && f.is_file() => {
                let dir = Place::Folder(f.parent().map(PathBuf::from).unwrap_or_default());
                app.add_tab(vec![dir], true);
                app.here_mut().want = f.file_name().map(|n| n.to_os_string()).into_iter().collect();
            }
            _ => app.add_tab(vec![p], true),
        }
    }
}

unsafe fn cloak(hwnd: HWND, on: bool) {
    let v = BOOL::from(on);
    let _ = DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, &v as *const _ as *const _, 4);
}

/// The last position when it is still on a screen, otherwise a comfortable size in the middle.
unsafe fn placement(p: &crate::config::WindowPlace) -> (i32, i32, i32, i32) {
    let r = RECT { left: p.x, top: p.y, right: p.x + p.w, bottom: p.y + p.h };
    let known = p.w >= 400 && p.h >= 300;
    let m = if known { MonitorFromRect(&r, MONITOR_DEFAULTTONULL) } else { HMONITOR::default() };
    if !m.is_invalid() {
        return (p.x, p.y, p.w, p.h);
    }
    let mut at = POINT::default();
    let _ = GetCursorPos(&mut at);
    let m = MonitorFromPoint(at, MONITOR_DEFAULTTOPRIMARY);
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = GetMonitorInfoW(m, &mut info);
    let (mut dx, mut dy) = (96, 96);
    let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
    let (rw, rh) = (info.rcWork.right - info.rcWork.left, info.rcWork.bottom - info.rcWork.top);
    let k = dx as f32 / 96.0;
    let (w, h) = (((1220.0 * k) as i32).min(rw * 9 / 10), ((780.0 * k) as i32).min(rh * 9 / 10));
    (info.rcWork.left + (rw - w) / 2, info.rcWork.top + (rh - h) / 2, w, h)
}

fn mods() -> Mods {
    let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
    Mods { ctrl: down(VK_CONTROL), shift: down(VK_SHIFT), alt: down(VK_MENU) }
}

impl Win {
    fn now(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }
    fn dpi(&self) -> f32 {
        unsafe { GetDpiForWindow(self.hwnd.get()) as f32 / 96.0 }
    }

    /// Runs something on the app, unless this is a message that arrived while it was busy.
    fn with<R>(&self, f: impl FnOnce(&mut App) -> R) -> Option<R> {
        let mut app = self.app.try_borrow_mut().ok()?;
        let r = careful(|| f(&mut app));
        drop(app);
        self.dirty.set(true);
        if r.is_none() {
            self.stumble();
        }
        r
    }

    /// Goes on after a mistake in the program. When that doesn't help, it starts again.
    fn stumble(&self) {
        let (now, last) = (self.now(), self.mistakes.get());
        let (since, times) = if now - last.0 > 10.0 { (now, 1) } else { (last.0, last.1 + 1) };
        self.mistakes.set((since, times));
        self.dirty.set(true);
        if times > 3 || careful(|| self.app.try_borrow_mut().map(|mut a| a.get_up(times))).is_none() {
            self.start_again();
        }
    }

    fn start_again(&self) {
        // The message below lets others in, and what went wrong may go on doing that.
        if self.quit.replace(true) || cfg!(test) {
            return;
        }
        // Once is worth a try. After that it would only go on like this.
        if self.again && self.now() < 60.0 {
            let text = format!("Sift can\u{2019}t go on. What went wrong is written down in\n\n{}", errors::file().display());
            unsafe { MessageBoxW(None, &windows::core::HSTRING::from(text), w!("Sift"), MB_OK | MB_ICONERROR) };
        } else if let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new(exe).args(["--new-window", "--again", "app:home"]).spawn();
        }
        // Nothing here can be relied on any more, so it doesn't clean up either.
        unsafe {
            use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
            let _ = TerminateProcess(GetCurrentProcess(), 1);
        }
    }

    /// Colours of the parts Windows draws.
    fn style(&self) {
        let Ok(app) = self.app.try_borrow() else { return };
        let (h, t) = (self.hwnd.get(), &app.ui.t);
        let bgr = |c: gfx::Color| c.r() | c.g() << 8 | c.b() << 16;
        let (dark, edge, round) = (BOOL::from(t.dark), bgr(t.border), DWMWCP_ROUND);
        unsafe {
            let _ = DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const _, 4);
            let _ = DwmSetWindowAttribute(h, DWMWA_BORDER_COLOR, &edge as *const _ as *const _, 4);
            let _ = DwmSetWindowAttribute(h, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as *const _, 4);
        }
    }

    /// Puts the window on screen for the first time.
    unsafe fn appear(&self) {
        let h = self.hwnd.get();
        let max = self.app.borrow().cfg.window.maximized;
        self.style();
        // Paint while the window is composed but not yet visible, so it never flashes white.
        cloak(h, true);
        let _ = ShowWindow(h, if max { SW_SHOWMAXIMIZED } else { SW_SHOWNORMAL });
        self.paint();
        cloak(h, false);
        let _ = SetForegroundWindow(h);
        // The window is there. What follows isn't needed in the first moment.
        data::OWNER.store(h.0 as isize, Ordering::Relaxed);
        let _ = AddClipboardFormatListener(h);
        let _ = drag::accept(h, Drops);
        // Windows tells every window about drives, but about phones only those that ask.
        let phones = DEV_BROADCAST_DEVICEINTERFACE_W {
            dbcc_size: std::mem::size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
            dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE.0,
            dbcc_classguid: GUID_DEVINTERFACE_WPD,
            ..Default::default()
        };
        let _ = RegisterDeviceNotificationW(h.into(), &phones as *const _ as *const _, DEVICE_NOTIFY_WINDOW_HANDLE);
    }

    /// The end of waiting: somebody wants a window.
    unsafe fn wake(&self, s: &Start) -> bool {
        let now = self.now();
        let Some((x, y, w, h)) = self.with(|a| {
            a.wake(now);
            open_first(a, s);
            placement(&a.cfg.window)
        }) else { return false };
        self.waiting.set(false);
        let _ = SetWindowPos(self.hwnd.get(), None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        self.all.set(true);
        self.appear();
        true
    }

    fn paint(&self) {
        if careful(|| self.paint_now()).is_none() {
            self.stumble();
        }
    }
    fn paint_now(&self) {
        let (Ok(mut app), Ok(mut screen)) = (self.app.try_borrow_mut(), self.screen.try_borrow_mut()) else { return };
        let h = self.hwnd.get();
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(h, &mut r);
            if r.right <= 0 || r.bottom <= 0 || IsIconic(h).as_bool() {
                // What is due still gets done. Drawing starts anew when it can be seen again.
                self.dirty.set(false);
                app.unseen(self.now());
                return;
            }
            self.dirty.set(false);
            let name = app.ui.t.name.clone();
            let reader = self.access.get().filter(|a| a.wanted());
            if reader.is_some() {
                app.ui.speech.get_or_insert_with(Default::default);
            } else {
                app.ui.speech = None;
            }
            app.frame(r.right, r.bottom, self.dpi(), self.now());
            let restyled = name != app.ui.t.name;
            let dc = GetDC(Some(h));
            screen.present(&mut app.ui.c, dc, self.all.replace(false));
            ReleaseDC(Some(h), dc);
            let (part, title) = (app.overall(), app.title());
            let spoken = reader.and_then(|_| app.speak_frame());
            drop(app);
            if let (Some(a), Some((snapshot, say))) = (reader, spoken) {
                a.update(snapshot);
                for text in say { a.say(&text); }
            }
            self.show_progress(part);
            if *self.title.borrow() != title {
                let _ = SetWindowTextW(h, &windows::core::HSTRING::from(&title));
                *self.title.borrow_mut() = title;
            }
            if restyled {
                self.style();
            }
        }
    }

    /// How far along things are, on the taskbar.
    unsafe fn show_progress(&self, part: Option<f32>) {
        let v = match part {
            None => NO_PROGRESS,
            Some(v) if v < 0.0 => -1,
            Some(v) => (v * 1000.0) as i32,
        };
        if self.progress.replace(v) == v {
            return;
        }
        // Talking to the taskbar lets other messages in, and one of them may be the last.
        self.held.set(true);
        let mut bar = self.taskbar.borrow_mut();
        if bar.is_none() {
            *bar = CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER).ok();
        }
        if let Some(b) = &*bar {
            let h = self.hwnd.get();
            let _ = b.SetProgressState(h, if v == NO_PROGRESS { TBPF_NOPROGRESS } else if v < 0 { TBPF_INDETERMINATE } else { TBPF_NORMAL });
            if v >= 0 {
                let _ = b.SetProgressValue(h, v as u64, 1000);
            }
        }
        self.held.set(false);
    }

    fn pump(&self) {
        let mut msg = MSG::default();
        while !self.quit.get() {
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        return;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                if self.waiting.get() {
                    let now = self.now();
                    let (events, due) = self.with(|a| (a.wait_unseen(now), a.desktop.event().into_iter().chain(a.keeper.events()).take(60).collect())).map_or((Vec::new(), None), |(due, events)| (events, due));
                    if self.sleep(&events, due) == Some(true) {
                        self.with(|a| a.check_watches());
                    }
                    continue;
                }
                self.act();
                let moving = self.app.borrow().ui.moving;
                if self.dirty.get() || moving {
                    self.paint();
                    if self.app.borrow().ui.moving {
                        // Wait for the next refresh of the screen, and not for a fixed time.
                        let _ = DwmFlush();
                    }
                    continue;
                }
                let (events, due) = {
                    let app = self.app.borrow();
                    let folders = app.tabs.iter().flat_map(|t| &t.panes).filter_map(|p| p.watch.as_ref()?.event());
                    let events: Vec<HANDLE> = app.desktop.event().into_iter().chain(folders).chain(app.keeper.events()).take(60).collect();
                    let trim = self.left_at.get().map(|t| t + TRIM_AFTER);
                    (events, app.next_due().into_iter().chain(trim).min_by(f64::total_cmp))
                };
                let Some(event) = self.sleep(&events, due) else {
                    if self.left_at.get().is_some_and(|t| t + TRIM_AFTER <= self.now()) {
                        self.left_at.set(None);
                        self.trim();
                    }
                    self.dirty.set(true);
                    continue;
                };
                if event {
                    self.with(|a| a.check_watches());
                }
            }
        }
    }

    /// Waits until something happens or it is time. Says whether a folder changed, or nothing when
    /// it was only the time.
    unsafe fn sleep(&self, events: &[HANDLE], due: Option<f64>) -> Option<bool> {
        let ms = due.map_or(u32::MAX, |d| (((d - self.now()) * 1000.0).ceil().max(0.0) as u32).min(3_600_000));
        let r = MsgWaitForMultipleObjectsEx(if events.is_empty() { None } else { Some(events) }, ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        (r != WAIT_TIMEOUT).then_some((r.0 as usize) < events.len())
    }

    /// Gives back what can be rebuilt while nobody is looking.
    fn trim(&self) {
        if let (Ok(mut app), Ok(mut screen)) = (self.app.try_borrow_mut(), self.screen.try_borrow_mut()) {
            app.trim();
            screen.trim();
            self.all.set(true);
            self.give_back();
        }
    }
    /// Lets Windows use the memory for something else until it is needed again.
    fn give_back(&self) {
        use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
        unsafe {
            let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
        }
    }

    /// Does what only the window can do.
    fn act(&self) {
        let acts = match self.app.try_borrow_mut() {
            Ok(mut a) => {
                if self.pending_close.replace(false) {
                    a.acts.push(Act::Close);
                }
                std::mem::take(&mut a.acts)
            }
            _ => return,
        };
        let h = self.hwnd.get();
        for a in acts {
            unsafe {
                match a {
                    Act::Minimize => {
                        let _ = ShowWindow(h, SW_MINIMIZE);
                    }
                    Act::Maximize => {
                        let _ = ShowWindow(h, if IsZoomed(h).as_bool() { SW_RESTORE } else { SW_MAXIMIZE });
                    }
                    Act::Close => {
                        let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                    Act::Quit => {
                        self.leaving.set(true);
                        tell(&windows().into_iter().filter(|&w| w != h).collect::<Vec<_>>(), WM_LEAVE);
                        let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                    Act::Saved => tell(&others(), WM_SETTINGS),
                    Act::FullScreen => self.full_screen(),
                    Act::NewWindow(places) => {
                        if let Ok(exe) = std::env::current_exe() {
                            let _ = std::process::Command::new(exe).arg("--new-window").args(places).spawn();
                        }
                    }
                    Act::Drag(files, right) => {
                        // This doesn't return before the button is up, so a timer keeps painting.
                        self.with(|a| a.giving = true);
                        SetTimer(Some(h), DRAG_TIMER, 16, None);
                        drag::give(&files, right, None);
                        let _ = KillTimer(Some(h), DRAG_TIMER);
                        self.with(|a| {
                            a.giving = false;
                            a.over = None;
                            a.drop_grab();
                        });
                    }
                    Act::Carry(files) => {
                        self.with(|a| (a.giving, a.grab) = (true, Default::default()));
                        SetTimer(Some(h), DRAG_TIMER, 16, None);
                        drag::give_later(&files, || win().and_then(|w| w.fetch_carried()));
                        let _ = KillTimer(Some(h), DRAG_TIMER);
                        self.with(|a| {
                            (a.giving, a.over, a.outside) = (false, None, None);
                            a.drop_grab();
                        });
                    }
                    Act::WindowsMenu { paths, at } => {
                        let k = self.dpi() * self.app.try_borrow().map(|a| a.cfg.zoom).unwrap_or(1.0);
                        let mut p = POINT { x: (at.0 * k) as i32, y: (at.1 * k) as i32 };
                        let _ = ClientToScreen(h, &mut p);
                        self.with(|a| a.windows_menu_at(paths, p.x, p.y, mods().shift));
                    }
                    Act::Hide => {
                        let _ = ShowWindow(h, SW_HIDE);
                    }
                    Act::Show => {
                        let _ = ShowWindow(h, SW_SHOW);
                        let _ = SetForegroundWindow(h);
                    }
                }
            }
        }
    }

    /// Makes what is dragged out of an archive or account, now that it was let go. The window goes
    /// on in the meantime, and Escape stops it.
    unsafe fn fetch_carried(&self) -> Option<Vec<PathBuf>> {
        // In this window they aren't needed.
        if self.with(|a| a.over.is_some())? {
            return Some(Vec::new());
        }
        let _ = ReleaseCapture();
        self.with(|a| a.fetch_carried())?;
        loop {
            if let Some(end) = self.with(|a| a.carried_so_far())? {
                return end;
            }
            let mut m = MSG::default();
            if !GetMessageW(&mut m, None, 0, 0).as_bool() {
                PostQuitMessage(m.wParam.0 as i32);
                return None;
            }
            if m.message == WM_KEYDOWN && m.wParam.0 == 0x1b {
                self.with(|a| a.stop_carried());
                return None;
            }
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }

    unsafe fn full_screen(&self) {
        let h = self.hwnd.get();
        let full = match self.before_full.take() {
            Some((place, style)) => {
                SetWindowLongPtrW(h, GWL_STYLE, style);
                let _ = SetWindowPlacement(h, &place);
                let _ = SetWindowPos(h, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED);
                false
            }
            None => {
                let mut place = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                let _ = GetWindowPlacement(h, &mut place);
                let style = GetWindowLongPtrW(h, GWL_STYLE);
                let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
                let _ = GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut info);
                self.before_full.set(Some((place, style)));
                SetWindowLongPtrW(h, GWL_STYLE, style & !(WS_OVERLAPPEDWINDOW.0 as isize));
                let m = info.rcMonitor;
                let _ = SetWindowPos(h, Some(HWND_TOP), m.left, m.top, m.right - m.left, m.bottom - m.top, SWP_FRAMECHANGED);
                true
            }
        };
        self.with(|a| a.full = full);
    }

    /// Client pixels as the app's own units.
    fn units(&self, x: i32, y: i32) -> (f32, f32) {
        let k = self.dpi() * self.app.try_borrow().map(|a| a.cfg.zoom).unwrap_or(1.0);
        (x as f32 / k, y as f32 / k)
    }

    fn at(&self, x: i32, y: i32) -> Wid {
        let (x, y) = self.units(x, y);
        self.app.try_borrow().map(|a| a.ui.at(x, y)).unwrap_or_default()
    }

    /// `more` says that another button is still down.
    unsafe fn button(&self, b: Mouse, down: bool, x: i32, y: i32, more: bool) {
        let (ux, uy) = self.units(x, y);
        if down {
            let (time, last) = (GetMessageTime() as u32, self.last_click.get());
            let near = (x - last.1).abs() <= GetSystemMetrics(SM_CXDOUBLECLK) && (y - last.2).abs() <= GetSystemMetrics(SM_CYDOUBLECLK);
            let quick = time.wrapping_sub(last.0) <= GetDoubleClickTime() && near && last.4 == b as u32;
            let n = if quick && last.3 < 3 { last.3 + 1 } else { 1 };
            self.last_click.set((time, x, y, n, b as u32));
            SetCapture(self.hwnd.get());
            self.holds_mouse.set(true);
            self.with(|a| a.mouse_down(b, ux, uy, n, mods()));
        } else {
            self.with(|a| a.mouse_up(b, ux, uy, mods()));
            if !more {
                // Windows reports this the same way as losing the mouse to another window.
                self.holds_mouse.set(false);
                let _ = ReleaseCapture();
            }
        }
        self.act();
    }

    fn remember_place(&self) {
        let h = self.hwnd.get();
        let mut p = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        if self.before_full.get().is_some() || unsafe { GetWindowPlacement(h, &mut p) }.is_err() {
            return;
        }
        let r = p.rcNormalPosition;
        let maximized = p.showCmd == SW_SHOWMAXIMIZED.0 as u32;
        self.with(|a| a.cfg.window = crate::config::WindowPlace { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top, maximized });
    }

    unsafe fn message(&self, h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let (x, y) = ((lp.0 & 0xffff) as i16 as i32, (lp.0 >> 16 & 0xffff) as i16 as i32);
        let done = Some(LRESULT(0));
        if self.waiting.get() && !matches!(m, WM_COPYDATA | WM_LEAVE | WM_DESTROY | WM_NCCALCSIZE) {
            return None;
        }
        match m {
            WM_GETOBJECT if lp.0 as i32 == windows::Win32::UI::Accessibility::UiaRootObjectId => {
                if self.access.get().is_none() {
                    let tx = self.app.try_borrow().ok()?.work.tx.clone();
                    let _ = self.access.set(access::Access::new(h, move |id, action| {
                        tx.send(move |app| app.spoken_action(id, action));
                    }));
                }
                self.dirty.set(true);
                self.access.get()?.answer(wp, lp)
            }
            WM_SETTINGS => {
                self.with(|a| a.read_settings());
                done
            }
            WM_LEAVE => {
                self.leaving.set(true);
                if self.waiting.get() {
                    let _ = DestroyWindow(h);
                } else {
                    let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                done
            }
            WM_WAKE => {
                self.dirty.set(true);
                done
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(h, &mut ps);
                let _ = EndPaint(h, &ps);
                self.all.set(true);
                self.paint();
                done
            }
            WM_ERASEBKGND => Some(LRESULT(1)),
            WM_SIZE => {
                let max = IsZoomed(h).as_bool();
                self.with(|a| a.maximized = max);
                if wp.0 as u32 != SIZE_MINIMIZED {
                    self.all.set(true);
                    self.paint();
                }
                done
            }
            WM_GETMINMAXINFO => {
                let info = &mut *(lp.0 as *mut MINMAXINFO);
                let k = GetDpiForWindow(h) as f32 / 96.0;
                info.ptMinTrackSize = POINT { x: (420.0 * k) as i32, y: (300.0 * k) as i32 };
                done
            }
            WM_ENTERSIZEMOVE => {
                // The loop above doesn't run while the window is being moved, so a timer does.
                self.modal.set(true);
                SetTimer(Some(h), MOVE_TIMER, 16, None);
                done
            }
            WM_EXITSIZEMOVE => {
                self.modal.set(false);
                let _ = KillTimer(Some(h), MOVE_TIMER);
                self.remember_place();
                done
            }
            WM_TIMER => {
                let now = self.now();
                if self.dirty.get() || self.app.try_borrow().is_ok_and(|a| a.ui.moving || a.next_due().is_some_and(|d| d <= now)) {
                    self.paint();
                }
                done
            }
            WM_CLIPBOARDUPDATE => {
                self.with(|a| a.clipboard_changed());
                done
            }
            WM_NCCALCSIZE if wp.0 != 0 => {
                // The app draws its own title bar. The other edges stay Windows' business, so
                // resizing and snapping work as everywhere else.
                if self.before_full.get().is_some() {
                    return done;
                }
                let p = &mut *(lp.0 as *mut NCCALCSIZE_PARAMS);
                let top = p.rgrc[0].top;
                DefWindowProcW(h, m, wp, lp);
                p.rgrc[0].top = top;
                if IsZoomed(h).as_bool() {
                    let dpi = GetDpiForWindow(h);
                    p.rgrc[0].top += GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                }
                done
            }
            WM_NCHITTEST => {
                let r = DefWindowProcW(h, m, wp, lp);
                if r.0 != HTCLIENT as isize {
                    return Some(r);
                }
                let mut p = POINT { x, y };
                let _ = ScreenToClient(h, &mut p);
                let id = self.at(p.x, p.y);
                let k = self.dpi();
                let edge = !IsZoomed(h).as_bool() && self.before_full.get().is_none() && p.y < (5.0 * k) as i32;
                Some(LRESULT(match id {
                    Wid::Maximize => HTMAXBUTTON,
                    _ if edge => HTTOP,
                    Wid::Drag => HTCAPTION,
                    _ => HTCLIENT,
                } as isize))
            }
            // Over the maximise button Windows shows its snap layouts, and sends these in place
            // of the usual mouse messages.
            WM_NCMOUSEMOVE | WM_NCLBUTTONDOWN | WM_NCLBUTTONUP | WM_NCLBUTTONDBLCLK if wp.0 == HTMAXBUTTON as usize => {
                let mut p = POINT { x, y };
                let _ = ScreenToClient(h, &mut p);
                let (ux, uy) = self.units(p.x, p.y);
                match m {
                    WM_NCMOUSEMOVE => {
                        self.track(true);
                        self.with(|a| a.mouse_move(ux, uy));
                    }
                    WM_NCLBUTTONUP => {
                        self.with(|a| a.mouse_up(Mouse::Left, ux, uy, Mods::default()));
                        self.act();
                    }
                    _ => {
                        self.with(|a| a.mouse_down(Mouse::Left, ux, uy, 1, Mods::default()));
                    }
                }
                done
            }
            WM_NCRBUTTONUP if wp.0 == HTCAPTION as usize => {
                let menu = GetSystemMenu(h, false);
                let max = IsZoomed(h).as_bool();
                for (id, on) in [(SC_RESTORE, max), (SC_MOVE, !max), (SC_SIZE, !max), (SC_MAXIMIZE, !max), (SC_MINIMIZE, true), (SC_CLOSE, true)] {
                    let _ = EnableMenuItem(menu, id, MF_BYCOMMAND | if on { MF_ENABLED } else { MF_GRAYED });
                }
                let pick = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, x, y, None, h, None);
                if pick.0 != 0 {
                    let _ = PostMessageW(Some(h), WM_SYSCOMMAND, WPARAM(pick.0 as usize), LPARAM(0));
                }
                done
            }
            WM_MOUSEMOVE => {
                self.track(false);
                let (ux, uy) = self.units(x, y);
                self.with(|a| a.mouse_move(ux, uy));
                self.act();
                done
            }
            WM_MOUSELEAVE | WM_NCMOUSELEAVE => {
                self.tracking.set(false);
                self.with(|a| a.mouse_leave());
                done
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP => {
                let b = match m {
                    WM_LBUTTONDOWN | WM_LBUTTONUP => Mouse::Left,
                    WM_RBUTTONDOWN | WM_RBUTTONUP => Mouse::Right,
                    WM_MBUTTONDOWN | WM_MBUTTONUP => Mouse::Middle,
                    _ if wp.0 >> 16 & 0xffff == 1 => Mouse::Back,
                    _ => Mouse::Forward,
                };
                self.alt.set(false);
                let any = (MK_LBUTTON | MK_RBUTTON | MK_MBUTTON | MK_XBUTTON1 | MK_XBUTTON2).0 as usize;
                self.button(b, matches!(m, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN), x, y, wp.0 & any != 0);
                done
            }
            WM_CAPTURECHANGED => {
                // Another window took the mouse: whatever was being dragged is over.
                if HWND(lp.0 as *mut _) != h && self.holds_mouse.replace(false) {
                    self.with(|a| a.drop_grab());
                }
                done
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let mut p = POINT { x, y };
                let _ = ScreenToClient(h, &mut p);
                let (ux, uy) = self.units(p.x, p.y);
                let turn = ((wp.0 >> 16 & 0xffff) as i16 as f32) / 120.0;
                // Sideways, positive is to the right. It means the same as turning it with Shift.
                let k = mods();
                let (turn, k) = if m == WM_MOUSEHWHEEL { (turn, super::app::input::Mods { shift: true, ..k }) } else { (-turn, k) };
                self.with(|a| a.wheel(ux, uy, turn, k));
                done
            }
            WM_KEYUP | WM_SYSKEYUP if matches!(wp.0, 0x12 | 0x79) => {
                // Pressed and let go on its own, Alt shows letters on everything. Windows would
                // open a menu that isn't there, and wait for a key in it.
                if wp.0 == 0x12 && self.alt.replace(false) {
                    self.with(|a| a.run(Cmd::Letters));
                }
                done
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                self.swallow.set(false);
                let k = mods();
                let (again, right) = (lp.0 >> 30 & 1 == 1, lp.0 >> 24 & 1 == 1);
                let win = [VK_LWIN, VK_RWIN].iter().any(|v| GetKeyState(v.0 as i32) < 0);
                self.alt.set(wp.0 == 0x12 && !right && !k.ctrl && !k.shift && !win && (!again || self.alt.get()));
                // AltGr arrives as Ctrl+Alt but is there for typing characters.
                let alt_gr = k.ctrl && GetKeyState(VK_RMENU.0 as i32) < 0;
                let key = Key { code: wp.0 as u16, ctrl: k.ctrl, shift: k.shift, alt: k.alt };
                if matches!(key.code, 0x10..=0x12 | 0x5b | 0x5c) || alt_gr {
                    return None;
                }
                let used = self.with(|a| a.key(key)).unwrap_or(false);
                self.act();
                if used {
                    self.swallow.set(true);
                    done
                } else {
                    None
                }
            }
            WM_CHAR => {
                if !self.swallow.replace(false) {
                    if let Some(c) = char::from_u32(wp.0 as u32) {
                        self.with(|a| a.typed(c));
                    } else {
                        self.half_char(wp.0 as u16);
                    }
                }
                done
            }
            WM_SYSCHAR if self.swallow.replace(false) => done,
            WM_SETCURSOR if (lp.0 & 0xffff) as u32 == HTCLIENT => {
                let c = self.app.try_borrow().map(|a| a.ui.cursor()).unwrap_or_default();
                let id = match c {
                    Cursor::Arrow => IDC_ARROW,
                    Cursor::Text => IDC_IBEAM,
                    Cursor::SizeH => IDC_SIZEWE,
                    Cursor::SizeV => IDC_SIZENS,
                    Cursor::Hand => IDC_HAND,
                };
                SetCursor(LoadCursorW(None, id).ok());
                Some(LRESULT(1))
            }
            WM_ACTIVATE => {
                let on = wp.0 & 0xffff != 0;
                self.alt.set(false);
                let now = self.now();
                self.left_at.set((!on).then_some(now));
                self.with(|a| a.focus_changed(on));
                None
            }
            WM_DPICHANGED => {
                let r = *(lp.0 as *const RECT);
                let _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                self.all.set(true);
                self.dirty.set(true);
                done
            }
            WM_SETTINGCHANGE => {
                let dark = reg::apps_use_dark();
                self.with(|a| {
                    if a.system_dark != dark {
                        a.system_dark = dark;
                        a.restyle();
                    }
                });
                None
            }
            WM_DEVICECHANGE => {
                self.with(|a| a.look_around());
                None
            }
            WM_COPYDATA => {
                let d = &*(lp.0 as *const COPYDATASTRUCT);
                if d.dwData != OPEN_TAG || d.cbData > 1 << 20 || d.lpData.is_null() {
                    return done;
                }
                let body = std::slice::from_raw_parts(d.lpData as *const u8, d.cbData as usize);
                let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) else { return done };
                let places: Vec<String> = v["places"].as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect()).unwrap_or_default();
                let s = Start { places, remove: v["remove"] == true, ..Default::default() };
                if self.waiting.get() {
                    return if self.wake(&s) { Some(LRESULT(1)) } else { done };
                }
                let took = self.with(|a| {
                    if s.remove {
                        a.open_settings(7);
                        return a.ask_to_remove();
                    }
                    let asked = s.places.iter().filter_map(|p| Place::given(p)).collect::<Vec<_>>();
                    let asked = if asked.is_empty() { vec![a.start_place()] } else { asked };
                    open_all(a, asked);
                });
                // Too busy to listen: then the other side opens a window of its own.
                if took.is_none() {
                    return done;
                }
                self.come_back();
                Some(LRESULT(1))
            }
            WM_QUERYENDSESSION => {
                self.remember_place();
                self.with(|a| a.save_now());
                Some(LRESULT(1))
            }
            WM_CLOSE => {
                // A nested message loop can ask to close while a dialog still uses the app, or while
                // Windows is dragging something out of the window.
                if self.held.get() || self.app.try_borrow_mut().map_or(true, |a| a.giving) {
                    self.pending_close.set(true);
                    return done;
                }
                if self.with(|a| a.may_close()) == Some(false) {
                    self.leaving.set(false);
                    self.come_back();
                    return done;
                }
                self.remember_place();
                self.with(|a| a.save_now());
                tell(&others(), WM_SETTINGS);
                let _ = DestroyWindow(h);
                done
            }
            WM_DESTROY => {
                if let Some(a) = self.access.get() { a.close(); }
                // This belongs to a part of Windows that is gone after the next line.
                let bar = self.taskbar.try_borrow_mut().ok().and_then(|mut b| b.take());
                drop(bar);
                drag::release(h);
                self.quit.set(true);
                PostQuitMessage(0);
                done
            }
            _ => None,
        }
    }

    /// Characters outside the basic plane, such as emoji, arrive in two halves.
    fn half_char(&self, u: u16) {
        thread_local!(static HIGH: Cell<u16> = const { Cell::new(0) });
        if (0xd800..0xdc00).contains(&u) {
            HIGH.set(u);
        } else if let Some(Ok(c)) = char::decode_utf16([HIGH.replace(0), u]).next() {
            self.with(|a| a.typed(c));
        }
    }

    /// Brings the window to the front, wherever it was.
    unsafe fn come_back(&self) {
        let h = self.hwnd.get();
        // Someone wants to use it again, so it no longer closes by itself.
        self.with(|a| a.close_when_done = false);
        if !IsWindowVisible(h).as_bool() {
            let _ = ShowWindow(h, SW_SHOW);
        }
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let _ = SetForegroundWindow(h);
    }

    /// Asks Windows to say when the mouse leaves.
    unsafe fn track(&self, frame: bool) {
        if !self.tracking.replace(true) {
            let flags = if frame { TME_LEAVE | TME_NONCLIENT } else { TME_LEAVE };
            let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: flags, hwndTrack: self.hwnd.get(), dwHoverTime: 0 });
        }
    }
}

unsafe extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if let Some(w) = win() {
        // Once it gives up, nothing of its own runs any more.
        if w.hwnd.get() == h && !w.quit.get() {
            match careful(|| w.message(h, m, wp, lp)) {
                Some(Some(r)) => return r,
                Some(None) => {}
                None => {
                    w.stumble();
                    // Whoever wants to close it can, whatever is wrong with it.
                    if m == WM_CLOSE {
                        let _ = DestroyWindow(h);
                    }
                    return LRESULT(0);
                }
            }
        }
    }
    DefWindowProcW(h, m, wp, lp)
}

/// How long the app has been running, for measuring startup.
#[allow(dead_code)]
pub fn uptime() -> Option<Duration> {
    win().map(|w| w.start.elapsed())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::Cmd;
    use crate::config::WindowPlace;

    #[test]
    fn literal_launch_path() {
        let mut app = App::new(Config::default(), || {}, true);
        let dir = std::env::temp_dir().join("%TEMP%");
        open_first(&mut app, &Start { places: vec![format!("{}\\", dir.display())], ..Default::default() });
        assert_eq!(app.here().place, Place::Folder(dir));
    }

    /// A real window that nobody gets to see, driven by the messages Windows sends to one.
    struct Hidden {
        w: std::rc::Rc<Win>,
        dir: PathBuf,
    }

    impl Hidden {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("window-test-{name}-{}", std::process::id()));
            std::fs::create_dir_all(dir.join("Inner")).unwrap();
            std::fs::write(dir.join("a.txt"), "a").unwrap();
            std::fs::write(dir.join("b.txt"), "b").unwrap();
            let mut app = App::new(Config::default(), || {}, true);
            app.add_tab(vec![Place::Folder(dir.clone())], true);
            let place = WindowPlace { x: 40, y: 40, w: 1200, h: 800, maximized: false };
            let w = unsafe { create(app, (place.x, place.y, place.w, place.h), &Start::default()) }.expect("a window");
            let me = Self { w, dir };
            me.until(|a| a.here().len() == 3);
            me
        }
        /// Paints until something is so.
        fn until(&self, f: impl Fn(&App) -> bool) {
            for _ in 0..600 {
                self.w.paint();
                if f(&self.w.app.borrow()) {
                    // Once more, so that what is drawn is up to date.
                    return self.w.paint();
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("this didn't happen in time");
        }
        /// The middle of something on screen, in pixels.
        fn spot(&self, id: Wid) -> (i32, i32) {
            let a = self.w.app.borrow();
            let r = a.ui.rect_of(id).unwrap_or_else(|| panic!("{id:?} isn't there"));
            let k = self.w.dpi() * a.cfg.zoom;
            (((r.x + r.w / 2.0) * k) as i32, ((r.y + r.h / 2.0) * k) as i32)
        }
        fn send(&self, m: u32, keys: usize, (x, y): (i32, i32)) -> isize {
            unsafe { SendMessageW(self.w.hwnd.get(), m, Some(WPARAM(keys)), Some(LPARAM(((y & 0xffff) << 16 | x & 0xffff) as isize))).0 }
        }
        fn click(&self, id: Wid) {
            let at = self.spot(id);
            self.send(WM_MOUSEMOVE, 0, at);
            self.send(WM_LBUTTONDOWN, 1, at);
            self.send(WM_LBUTTONUP, 0, at);
            self.w.paint();
        }
        /// What Windows is told is at a place in the window.
        fn part(&self, (x, y): (i32, i32)) -> u32 {
            let mut p = POINT { x, y };
            unsafe {
                let _ = ClientToScreen(self.w.hwnd.get(), &mut p);
            }
            self.send(WM_NCHITTEST, 0, (p.x, p.y)) as u32
        }
        fn side(&self, title: &str) -> Wid {
            let a = self.w.app.borrow();
            Wid::Side(a.side.rows.iter().position(|r| r.title == title).unwrap_or_else(|| panic!("no {title}")) as u16)
        }
    }

    impl Drop for Hidden {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.w.hwnd.get());
            }
            WIN.with(|c| c.borrow_mut().take());
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn nested_close_waits_for_the_app() {
        let h = Hidden::new("nested-close");
        let busy = h.w.app.borrow_mut();
        h.send(WM_CLOSE, 0, (0, 0));
        assert!(!h.w.quit.get());
        drop(busy);
        h.w.act();
        let mut msg = MSG::default();
        assert!(unsafe { PeekMessageW(&mut msg, Some(h.w.hwnd.get()), WM_CLOSE, WM_CLOSE, PM_REMOVE) }.as_bool());
    }

    #[test]
    fn files_are_made_while_another_program_waits() {
        let h = Hidden::new("take-out");
        let zip = h.dir.join("c.zip");
        let ctl = archive::Control { cancel: &Default::default(), progress: &|_, _, _| {} };
        archive::create(&zip, &[h.dir.join("a.txt"), h.dir.join("b.txt")], archive::Format::Zip, archive::Level::Normal, None, &ctl).unwrap();
        h.w.with(|a| a.go(Place::Archive { file: zip, inner: String::new() }));
        h.until(|a| a.here().len() == 2 && !a.here().on_disk());
        let soon = h.w.with(|a| {
            a.here_mut().pick_only(1);
            let inner = crate::app::remote::Inner::of(a.here()).unwrap();
            a.carry(inner);
            match a.acts.pop() {
                Some(Act::Carry(files)) => files,
                other => panic!("{other:?}"),
            }
        });
        let soon = soon.unwrap();
        // Windows takes the mouse for what it carries. That ends nothing, and closing has to wait.
        h.w.with(|a| a.giving = true);
        h.w.holds_mouse.set(true);
        h.send(WM_CAPTURECHANGED, 0, (1, 0));
        assert_eq!(h.w.with(|a| a.carried.is_some()), Some(true));
        h.send(WM_CLOSE, 0, (0, 0));
        assert!(!h.w.quit.get() && h.w.pending_close.replace(false));
        unsafe {
            // Over its own window nothing has to be made.
            h.w.with(|a| a.drag_over(&soon, 500.0, 300.0, Held::default()));
            assert_eq!(h.w.fetch_carried(), Some(Vec::new()));
            h.w.with(|a| a.drag_left());
            SetTimer(Some(h.w.hwnd.get()), DRAG_TIMER, 16, None);
            let made = h.w.fetch_carried();
            let _ = KillTimer(Some(h.w.hwnd.get()), DRAG_TIMER);
            assert_eq!(made.as_ref(), Some(&soon));
        }
        assert_eq!(std::fs::read_to_string(&soon[0]).unwrap(), "b");
        copies::remove(soon[0].parent().unwrap());
    }

    #[test]
    fn reader_selects_in_hidden_window() {
        use windows::Win32::System::Com::*;
        use windows::Win32::UI::Accessibility::*;
        struct Apartment;
        impl Drop for Apartment {
            fn drop(&mut self) { unsafe { CoUninitialize() } }
        }
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap(); }
        let _apt = Apartment;
        let h = Hidden::new("reader");
        let hwnd = h.w.hwnd.get().0 as isize;
        let client = std::thread::spawn(move || unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            let _apt = Apartment;
            let automation: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).unwrap();
            let root = automation.ElementFromHandle(HWND(hwnd as _)).unwrap();
            let walker = automation.RawViewWalker().unwrap();
            let start = Instant::now();
            loop {
                let mut next = walker.GetFirstChildElement(&root);
                while let Ok(node) = next {
                    if node.CurrentName().unwrap().to_string() == "Files" {
                        let mut item = walker.GetFirstChildElement(&node).unwrap();
                        while item.CurrentName().unwrap().to_string() != "Inner" {
                            item = walker.GetNextSiblingElement(&item).unwrap();
                        }
                        item.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId).unwrap().Select().unwrap();
                        return;
                    }
                    next = walker.GetNextSiblingElement(&node);
                }
                assert!(start.elapsed() < Duration::from_secs(4));
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let start = Instant::now();
        while !client.is_finished() {
            assert!(start.elapsed() < Duration::from_secs(8));
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
            }
            h.w.paint();
            std::thread::sleep(Duration::from_millis(5));
        }
        client.join().unwrap();
        h.until(|a| a.here().is_picked(0));
    }

    #[test]
    fn clicks_arrive() {
        let h = Hidden::new("clicks");
        let place = || h.w.app.borrow().here().place.clone();
        // The first row is the folder.
        h.click(Wid::Row(0, 1));
        assert_eq!(h.w.app.borrow().here().chosen_paths(), [h.dir.join("a.txt")]);
        h.click(h.side("Home"));
        assert_eq!(place(), Place::Home);
        h.click(Wid::Do(Cmd::Back));
        assert_eq!(place(), Place::Folder(h.dir.clone()));
        h.until(|a| a.here().len() == 3);
        h.click(Wid::SearchBox);
        assert_eq!(h.w.app.borrow().focus, crate::app::Focus::Filter);
        h.click(Wid::Do(Cmd::NewTab));
        assert_eq!(h.w.app.borrow().tabs.len(), 2);
        h.click(Wid::TabClose(1));
        assert_eq!(h.w.app.borrow().tabs.len(), 1);
        h.until(|a| a.here().len() == 3);
        let at = h.spot(Wid::Row(0, 0));
        for m in [WM_LBUTTONDOWN, WM_LBUTTONUP, WM_LBUTTONDOWN, WM_LBUTTONUP] {
            h.send(m, (m == WM_LBUTTONDOWN) as usize, at);
        }
        assert_eq!(place(), Place::Folder(h.dir.join("Inner")));
    }

    /// The button on the taskbar outlived the library it comes from, which crashed every program
    /// that had copied something as it closed.
    #[test]
    fn closing_after_a_copy_is_safe() {
        let h = Hidden::new("taskbar");
        let hwnd = h.w.hwnd.get();
        unsafe {
            drag::accept(hwnd, Drops).unwrap();
            h.w.show_progress(Some(0.4));
            assert!(h.w.taskbar.borrow().is_some());
            let _ = DestroyWindow(hwnd);
        }
        assert!(h.w.taskbar.borrow().is_none());
    }

    /// The first time only what is open for a moment goes away, then more and more.
    #[test]
    fn mistakes_dont_close_the_window() {
        let h = Hidden::new("mistakes");
        let fall = || h.w.with(|_| -> u8 { panic!("on purpose") });
        h.w.with(|a| a.tell("Title", "Text"));
        assert_eq!(fall(), None);
        h.w.paint();
        let a = || h.w.app.borrow();
        assert!(!h.w.quit.get() && a().dialogs.len() == 1 && a().toasts.iter().any(|t| t.text().contains("went wrong")));
        fall();
        assert!(a().dialogs.is_empty() && a().here().place == Place::Folder(h.dir.clone()));
        fall();
        assert_eq!((a().here().place.clone(), a().toasts.len(), h.w.quit.get()), (Place::Home, 1, false));
        h.w.paint();
        // The same for work on other threads.
        h.w.with(|a| {
            a.toasts.clear();
            a.work.run(|| -> u8 { panic!("on purpose") }, |_, _| {});
            a.work.slow(|_| panic!("on purpose"));
        });
        h.until(|a| a.toasts.len() == 1);
        fall();
        assert!(h.w.quit.get(), "then it starts again");
    }

    #[test]
    fn losing_the_mouse_ends_a_drag() {
        let h = Hidden::new("capture");
        let at = h.spot(Wid::SideEdge);
        let before = h.w.app.borrow().cfg.sidebar_width;
        h.send(WM_LBUTTONDOWN, 1, at);
        h.send(WM_MOUSEMOVE, 1, (at.0 + 50, at.1));
        let wide = h.w.app.borrow().cfg.sidebar_width;
        assert!(wide > before, "{wide} {before}");
        // Another window takes the mouse, as when a message box opens.
        unsafe {
            let _ = ReleaseCapture();
        }
        h.send(WM_MOUSEMOVE, 1, (at.0 + 90, at.1));
        assert_eq!(h.w.app.borrow().cfg.sidebar_width, wide);
    }

    #[test]
    fn windows_knows_the_parts() {
        let h = Hidden::new("parts");
        for id in [h.side("Home"), Wid::Row(0, 0), Wid::SearchBox, Wid::Do(Cmd::NewTab), Wid::Minimize, Wid::CloseWindow] {
            assert_eq!(h.part(h.spot(id)), HTCLIENT, "{id:?}");
        }
        assert_eq!(h.part(h.spot(Wid::Maximize)), HTMAXBUTTON);
        let (x, y) = h.spot(Wid::Minimize);
        assert_eq!(h.part((x, 1)), HTTOP);
        // The empty part of the title bar moves the window.
        assert_eq!(h.part((x - 80, y)), HTCAPTION);
    }
}
