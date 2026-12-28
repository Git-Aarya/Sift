//! Each change of network or permissions gets a fresh private link.
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::ThreadId;
use std::time::Duration;

use gfx::{Align, Color, Rect};
use share::{Event, Offer, Qr, Server};

use super::{App, Dialog, Known};
use super::menu::Item;
use crate::sys::fmt;
use crate::ui::{glyph, Button, Ui};

#[derive(Default)]
pub(super) struct Sharing {
    files: Vec<PathBuf>,
    folder: Option<PathBuf>,
    receive: bool,
    minutes: u64,
    summary: String,
    networks: Vec<(Ipv4Addr, String)>,
    index: usize,
    session: Arc<()>,
    link: Arc<()>,
    live: Option<(Server, Qr)>,
    stopped: Option<String>,
    device: Option<String>,
    rows: Vec<Transfer>,
}

struct Transfer {
    thread: ThreadId,
    name: String,
    status: String,
    progress: Option<f32>,
    path: Option<PathBuf>,
}

fn name(p: &Path) -> String {
    p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned()
}

impl Sharing {
    fn busy(&self) -> Option<&Transfer> {
        self.rows.iter().find(|r| r.progress.is_some())
    }

    fn event(&mut self, thread: ThreadId, event: Event) {
        // Each connection has its own thread. Duplicate uploads may get renamed on disk.
        let mut row = Transfer { thread, name: String::new(), status: String::new(), progress: None, path: None };
        let incoming = matches!(event, Event::Receiving { .. });
        match event {
            Event::Opened { device } => return self.device = Some(device),
            Event::Expired => {
                self.live = None;
                self.stopped = Some("Sharing stopped after a period of inactivity".into());
                return;
            }
            Event::Sending { name, bytes, total } | Event::Receiving { name, bytes, total } => {
                row.name = name;
                let verb = if incoming { "Receiving" } else { "Sending" };
                row.status = format!("{verb} {}", fmt::size(bytes));
                row.progress = Some(if total == 0 { 0.0 } else { bytes as f32 / total as f32 });
            }
            Event::Sent { name } => {
                row.name = name;
                row.status = "Sent".into();
            }
            Event::Received { path } => {
                row.name = name(&path);
                row.status = "Received".into();
                row.path = Some(path);
            }
            Event::Failed { name, why } => {
                row.name = name;
                row.status = why;
            }
        }
        if let Some(old) = self.rows.iter_mut().rev().find(|r| r.thread == thread && r.progress.is_some()) {
            *old = row;
        } else {
            self.rows.push(row);
        }
    }
}

fn summary(mut paths: Vec<PathBuf>, alive: std::sync::Weak<()>) -> Option<String> {
    let count = paths.len();
    let mut total = 0u64;
    let mut folders = false;
    while let Some(p) = paths.pop() {
        if alive.strong_count() == 0 { return None }
        let meta = p.symlink_metadata().ok()?;
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 { continue } // Never follow junctions.
        if meta.is_dir() {
            folders = true;
            for item in p.read_dir().ok()? {
                if alive.strong_count() == 0 { return None }
                paths.push(item.ok()?.path());
            }
        } else {
            total = total.saturating_add(meta.len());
        }
    }
    Some(format!("{count} {}, {}", if folders { "items" } else { "files" }, fmt::size(total)))
}

impl App {
    pub fn quick_share(&mut self, receive_only: bool) {
        let p = self.here();
        let files = if !receive_only && p.on_disk() { p.chosen_paths() } else { Vec::new() };
        let folder = p.place.folder().or_else(|| self.world.known(Known::Downloads)).map(Path::to_owned);
        if folder.is_none() && files.is_empty() {
            return self.warn("Open a folder to receive files");
        }
        let label = match files.as_slice() {
            [] => "Receive files".into(),
            [one] => name(one),
            _ => format!("{} items", files.len()),
        };
        let state = Sharing { receive: files.is_empty(), files, folder, minutes: 15, summary: label, ..Sharing::default() };
        if state.files.len() > 1 {
            let paths = state.files.clone();
            let alive = Arc::downgrade(&state.session);
            let check = alive.clone();
            self.work.maybe(move || summary(paths, alive), move |app, label| {
                if let Some(s) = app.sharing.as_mut().filter(|_| check.strong_count() > 0) { s.summary = label; }
            });
        }
        self.sharing = Some(state);
        self.share_dialog();
        self.start_share();
    }

    fn share_dialog(&mut self) {
        self.open_dialog(Dialog::new("Share over Wi-Fi", glyph::SHARE, App::draw_share)
            .wide(704.0).cancel_says("Close").dismissed(|app| app.stop_share(None)));
    }

    fn stop_share(&mut self, show: Option<PathBuf>) {
        let finish = move |app: &mut App| {
            app.sharing = None;
            if let Some(path) = &show { app.reveal(path); }
        };
        if let Some(row) = self.sharing.as_ref().and_then(Sharing::busy) {
            let verb = if row.status.starts_with("Receiving") { "received" } else { "sent" };
            let text = format!("{} is still being {verb}", row.name);
            self.open_dialog(Dialog::new("Stop sharing?", glyph::WARNING, move |app| app.f_note(&text))
                .ok("Stop sharing", finish).danger().cancel_says("Keep sharing").dismissed(App::share_dialog));
        } else {
            finish(self);
        }
    }

    fn change_share(&mut self, edit: impl Fn(&mut Sharing)) {
        let Some(s) = &mut self.sharing else { return };
        if s.busy().is_some() { return self.warn("Wait for transfers to finish before changing the link") }
        edit(s);
        self.start_share();
    }

    fn start_share(&mut self) {
        let Some(s) = &mut self.sharing else { return };
        s.live = None;
        s.device = None;
        s.stopped = None;
        s.link = Arc::new(());
        if s.files.is_empty() && !s.receive {
            s.stopped = Some("Turn on receiving to share this folder".into());
            return;
        }
        let check = Arc::downgrade(&s.link);
        let active = check.clone();
        let headless = self.headless;
        let ip = s.networks.get(s.index).map(|n| n.0);
        let offer = Offer {
            files: s.files.clone(),
            into: s.folder.clone().filter(|_| s.receive),
            expires: Duration::from_secs(s.minutes * 60),
        };
        let tx = self.work.tx.clone();
        self.work.run(move || {
            let networks = if headless { vec![(Ipv4Addr::LOCALHOST, "Local".into())] } else { share::addresses() };
            let index = networks.iter().position(|n| Some(n.0) == ip).unwrap_or(0);
            let result = (|| {
                let on = networks.get(index).ok_or("Connect to a network and try again")?.0;
                if active.strong_count() == 0 { return Err("Sharing stopped") }
                let server = Server::start(offer, on, move |event| {
                    let thread = std::thread::current().id();
                    let valid = active.clone();
                    tx.send(move |app| {
                        if let Event::Received { path } = &event {
                            if let Some(dir) = path.parent() { app.touch(&[dir.into()]); }
                        }
                        if let Some(s) = app.sharing.as_mut().filter(|_| valid.strong_count() > 0) {
                            s.event(thread, event);
                        }
                    });
                }).map_err(|_| "Couldn\u{2019}t start sharing on this network")?;
                let qr = share::qr(&server.url).ok_or("Couldn\u{2019}t make the code")?;
                Ok((server, qr))
            })();
            (networks, index, result)
        }, move |app, (networks, index, result)| {
            let Some(s) = app.sharing.as_mut().filter(|_| check.strong_count() > 0) else { return };
            s.networks = networks;
            s.index = index;
            match result {
                Ok(live) => s.live = Some(live),
                Err(why) => s.stopped = Some(why.into()),
            }
        });
    }

    fn draw_share(&mut self) {
        let Some(s) = self.sharing.take() else { return };
        let area = self.form.at;
        let wide = area.w >= 580.0;
        let ui = &mut self.ui;
        let (text, quiet, link) = (ui.t.text, ui.t.text2, ui.t.link);
        if let Some((server, qr)) = &s.live {
            let side = draw_code(ui, area, qr, wide);
            if wide {
                self.form.at.x += side + 22.0;
                self.form.at.w -= side + 22.0;
                if s.networks.len() <= 1 { self.f_gap(22.0); }
            } else {
                self.f_gap(side + 10.0);
            }
            let r = self.form.take(26.0);
            self.ui.text(&s.summary, r, text);
            self.f_note("Scan the code with a phone that is on the same network");
            if !s.files.is_empty() { self.f_note("Folders are sent as ZIP files"); }
            self.f_gap(8.0);
            let mut r = self.form.take(44.0);
            let b = r.cut_right(72.0).inset(0.0, 6.0);
            r.cut_right(10.0);
            let id = self.on(|app| {
                if let Some((server, _)) = app.sharing.as_ref().and_then(|s| s.live.as_ref()) {
                    app.copy_said(&server.url.clone(), "the address");
                }
            });
            self.ui.button(id, b, "Copy", None, Button::Plain, true);
            if self.ui.c.wrap(&server.url, self.ui.f.small, r.w, 2).len() == 1 {
                self.ui.small(&server.url, r, link);
            } else {
                self.ui.para(&server.url, r, self.ui.f.small, 18.0, 3, Align::Left, link);
                self.f_gap(10.0);
            }
            if s.networks.len() > 1 {
                let nets = s.networks.clone();
                let index = s.index;
                let (ip, label) = &nets[index];
                self.f_pick("Network", "", &format!("{label} ({ip})"), move |_| {
                    nets.iter().enumerate().map(|(i, (ip, label))| {
                        Item::plain(format!("{label} ({ip})"), move |app| app.change_share(|s| s.index = i)).on(index == i)
                    }).collect()
                });
            }
            let status = s.device.as_ref().map(|d| format!("Connected to {d}")).unwrap_or_else(|| "Waiting for a device".into());
            let r = self.form.take(30.0);
            self.ui.text(&status, r, link);
            self.form.at = Rect::new(area.x, self.form.at.y.max(area.y + side), area.w, 0.0);
        } else if s.files.is_empty() && !s.receive {
            self.f_note("Turn on receiving to get a new link");
        } else if let Some(why) = &s.stopped {
            self.f_button(why, "", "Start again", Button::Plain, App::start_share);
        } else {
            self.f_note("Starting sharing\u{2026}");
        }
        self.f_gap(10.0);
        if let Some(dir) = &s.folder {
            let note = format!("Save to {}", dir.display());
            let label = if s.files.is_empty() { "Let the other device send files here" } else { "Also let the other device send files here" };
            self.f_switch(label, &note, s.receive, |app| app.change_share(|s| s.receive = !s.receive));
        }
        self.f_pick("Stops after", "Without use", &format!("{} minutes", s.minutes), move |_| {
            [5, 15, 60].into_iter().map(|n| Item::plain(format!("{n} minutes"), move |app| app.change_share(|s| s.minutes = n))).collect()
        });
        for row in s.rows.iter().rev() {
            let mut r = self.form.take(46.0);
            if !self.ui.c.visible(r) { continue }
            if let Some(path) = row.path.clone() {
                let id = self.on(move |app| { app.close_dialog(); app.stop_share(Some(path.clone())); });
                self.ui.button(id, r.cut_right(74.0).inset(0.0, 7.0), "Show", None, Button::Plain, true);
            }
            self.f_label(&row.name, &row.status, r);
            if let Some(f) = row.progress {
                let bar = Rect::new(r.x, r.bottom() - 3.0, r.w, 3.0);
                self.ui.c.fill(bar, self.ui.t.border);
                self.ui.c.fill(Rect { w: r.w * f, ..bar }, link);
            }
        }
        self.f_gap(6.0);
        for note in ["Changing these settings creates a new link", "If Windows asks, allow Sift on private networks only", "This connection isn\u{2019}t encrypted. Use a network you trust"] {
            self.form.at.y += self.ui.para(note, self.form.at, self.ui.f.small, 18.0, 3, Align::Left, quiet);
        }
        self.sharing = Some(s);
    }
}

fn draw_code(ui: &mut Ui, r: Rect, qr: &Qr, wide: bool) -> f32 {
    let k = ui.c.scale;
    let modules = (qr.size + 8) as f32;
    let unit = (200.0_f32.min(r.w) * k / modules).round().max(1.0);
    let side = modules * unit / k;
    let x = (if wide { r.x } else { r.cx() - side / 2.0 } * k).round();
    let y = (r.y * k).round();
    ui.c.round(Rect::new(x / k, y / k, side, side), 8.0, Color::WHITE);
    for (i, dark) in qr.dark.iter().enumerate() {
        if *dark {
            let left = x + (4 + i % qr.size) as f32 * unit;
            let top = y + (4 + i / qr.size) as f32 * unit;
            ui.c.fill(Rect::new(left / k, top / k, unit / k, unit / k), Color::BLACK);
        }
    }
    side
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;

    fn request(url: &str, method: &str, path: &str, body: &str) -> String {
        let (host, token) = url.strip_prefix("http://").unwrap().split_once('/').unwrap();
        assert!(host.starts_with("127.0.0.1:"));
        let mut stream = TcpStream::connect(host).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(stream, "{method} /{token}{path} HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{host}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    #[test]
    fn loopback_dialog() {
        let dir = std::env::temp_dir().join(format!("sift-share-dialog-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("original.txt");
        std::fs::write(&file, "example").unwrap();
        let mut app = App::new(Default::default(), || {}, true);
        app.add_tab(vec![super::super::Place::Folder(dir.clone())], true);
        app.sharing = Some(Sharing { files: vec![file.clone()], receive: true, folder: Some(dir.clone()), minutes: 15, ..Sharing::default() });
        app.share_dialog();
        app.start_share();
        let pump = |app: &mut App| app.work.wait(Duration::from_secs(5)).unwrap()(app);
        while app.sharing.as_ref().unwrap().live.is_none() { pump(&mut app); }
        let url = app.sharing.as_ref().unwrap().live.as_ref().unwrap().0.url.clone();
        assert!(request(&url, "GET", "f/0/original.txt", "").ends_with("example"));
        assert!(request(&url, "PUT", "upload/original.txt", "second").starts_with("HTTP/1.1 201"));
        while app.sharing.as_ref().unwrap().rows.iter().filter(|r| r.progress.is_none()).count() < 2 { pump(&mut app); }
        let state = app.sharing.as_ref().unwrap();
        assert_eq!(state.rows[0].status, "Sent");
        assert_eq!(state.rows[1].status, "Received");
        assert_eq!(std::fs::read_to_string(state.rows[1].path.as_ref().unwrap()).unwrap(), "second");
        assert_eq!(std::fs::read_to_string(file).unwrap(), "example");
        app.dismiss_dialog();
        assert!(app.sharing.is_none());
        drop(app);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
