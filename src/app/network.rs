//! Other computers in the network and the folders they share, and drives that come and go.
//!
//! Names and passwords for other computers are Windows' business: it asks for them in a window of
//! its own and keeps them if somebody wants that. Sift never sees them.

use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::Win32::Foundation::WIN32_ERROR;

use super::load::{Fault, Run};
use super::menu::Item;
use super::pane::{Fix, Loaded};
use super::place::Place;
use super::App;
use crate::cmd::Cmd;
use crate::helper::{Ask, Role, Tell};
use crate::sys::drives::{self, Drive, DriveKind};
use crate::sys::list::{Listing, Meta, Trouble, DIRECTORY};
use crate::ui::glyph;

/// Computers that are remembered, the last one first.
const KNOWN: usize = 12;

/// The name of the computer when a path is only that, as in `\\nas`.
pub fn server(p: &Path) -> Option<&str> {
    let name = p.to_str()?.strip_prefix("\\\\")?.trim_end_matches('\\');
    (!name.is_empty() && !name.contains(['\\', '/', '?', '*', ':']) && name != ".").then_some(name)
}

/// Linux on this PC looks like another computer.
fn is_linux(host: &str) -> bool {
    host.eq_ignore_ascii_case("wsl.localhost") || host.eq_ignore_ascii_case("wsl$")
}

/// The computer and the shared folder that a path starts with, when that is in the network.
pub fn share(p: &Path) -> Option<(&str, &str)> {
    let mut parts = p.to_str()?.strip_prefix("\\\\")?.split('\\');
    let (host, share) = (parts.next()?, parts.next()?);
    (!matches!(host, "?" | ".") && !is_linux(host) && !host.is_empty() && !share.is_empty()).then_some((host, share))
}

fn rows(dir: &str, names: impl IntoIterator<Item = String>) -> Listing {
    let mut l = Listing::of(dir.into());
    let m = Meta { attrs: DIRECTORY, ..Default::default() };
    names.into_iter().for_each(|n| l.push(&n, m));
    l
}

/// Says what is wrong, and offers to sign in where that may help.
pub fn fault(t: Trouble, p: &Path) -> Fault {
    if t == Trouble::Denied && (server(p).is_some() || share(p).is_some()) {
        return Fault::new("You need to sign in to this computer", "Windows asks for the name and password of an account over there.", Fix::SignIn);
    }
    t.into()
}

impl App {
    /// Shows the computers around, or the shared folders of one.
    pub fn load_network(&mut self, run: Run, host: String) {
        if is_linux(&host) {
            let names: Vec<String> = self.world.linux.iter().map(|l| l.0.clone()).collect();
            return self.loaded(run, Ok(Loaded { list: rows(&format!("\\\\{host}"), names), ..Default::default() }));
        }
        if !host.is_empty() {
            return self.work.slow(move |tx| {
                let got = integrate::shares::list(&host);
                tx.send(move |app| match got {
                    Ok(all) => {
                        app.know_server(&host);
                        app.loaded(run, Ok(Loaded { list: rows(&format!("\\\\{host}"), all.into_iter().map(|s| s.name)), ..Default::default() }));
                    }
                    Err(code) => app.loaded(run, Err(fault(Trouble::from_code(WIN32_ERROR(code)), Path::new(&format!("\\\\{host}"))))),
                });
            });
        }
        let known = self.cfg.servers.clone();
        let list = rows("\\\\", known.clone());
        if self.headless {
            // A test has no business in the network.
            return self.loaded(run, Ok(Loaded { list, ..Default::default() }));
        }
        // Looking around takes a while. The ones from before are there at once.
        self.loaded(run, Ok(Loaded { list, partial: true, ..Default::default() }));
        self.ask(Role::Shell, Ask::Nearby, move |app, tell, _| {
            let found = if let Tell::Handlers(v) = tell { v } else { Vec::new() };
            let mut names = known.clone();
            for h in found {
                if let Some(n) = server(Path::new(&h.id)).filter(|n| !names.iter().any(|k| k.eq_ignore_ascii_case(n))) {
                    names.push(n.into());
                }
            }
            app.loaded(run, Ok(Loaded { list: rows("\\\\", names), ..Default::default() }));
            false
        });
    }

    fn know_server(&mut self, host: &str) {
        let v = &mut self.cfg.servers;
        if v.first().is_some_and(|s| s.eq_ignore_ascii_case(host)) {
            return;
        }
        v.retain(|s| !s.eq_ignore_ascii_case(host));
        v.insert(0, host.into());
        v.truncate(KNOWN);
        self.changed();
    }

    /// Lets Windows ask for an account on the computer that the open place is on.
    pub fn network_sign_in(&mut self) {
        let (id, place) = (self.here().id, self.here().place.clone());
        let at = match &place {
            Place::Net(host) if !host.is_empty() => PathBuf::from(format!("\\\\{host}\\IPC$")),
            Place::Folder(p) => match share(p) {
                Some((host, share)) => format!("\\\\{host}\\{share}").into(),
                None => return,
            },
            _ => return,
        };
        self.shell(Ask::SignIn(at), move |app, o| {
            app.say_failures("Signing in didn\u{2019}t work", &o);
            if o.failed.is_empty() && app.pane_by_id(id).is_some_and(|p| p.place == place) {
                app.reload(id);
            }
        });
    }

    /// Puts what everybody types first into the address bar.
    pub fn type_server(&mut self) {
        self.run(Cmd::EditPath);
        self.path.field.set("\\\\");
    }

    /// Windows' own dialog for giving a shared folder a letter.
    pub fn map_drive(&mut self, share: Option<PathBuf>) {
        self.shell(Ask::MapDrive(share), |app, o| {
            app.say_failures("That didn\u{2019}t become a drive", &o);
            if let Some((_, root)) = o.done.into_iter().next() {
                app.look_around();
                app.toast_with(glyph::NETWORK, format!("Connected as {}", root.to_string_lossy().trim_end_matches('\\')), "Open", move |app| app.go(Place::Folder(root.clone())));
            }
        });
    }

    /// What can be done with a computer or a shared folder in the list.
    pub fn net_items(&self) -> Vec<Item> {
        let p = self.here();
        let Some(&first) = p.chosen().first() else { return Vec::new() };
        let (one, at) = (p.picked.count == 1, p.path(first));
        let mut out = vec![self.item(Cmd::Open)];
        if one {
            out.push(self.item(Cmd::OpenInTab));
            out.push(self.item(Cmd::OpenBeside));
        }
        out.push(self.item(Cmd::CopyPath).line());
        if one {
            out.push(self.item(if self.is_pinned(&at) { Cmd::Unpin } else { Cmd::Pin }));
        }
        match (server(&at).map(str::to_string), one) {
            (None, true) => out.push(Item::new("Connect as a drive\u{2026}", glyph::DRIVE, move |app| app.map_drive(Some(at.clone())))),
            (Some(host), true) if self.cfg.servers.iter().any(|s| s.eq_ignore_ascii_case(&host)) => out.push(Item::new("Forget this computer", glyph::CLOSE, move |app| {
                app.cfg.servers.retain(|s| !s.eq_ignore_ascii_case(&host));
                app.changed();
                app.run(Cmd::Refresh);
            })),
            _ => {}
        }
        out
    }

    /// What can be done with a whole drive.
    pub fn drive_items(&self, p: &Place) -> Vec<Item> {
        let Some(d) = p.folder().and_then(|f| self.world.drives.iter().find(|d| d.root == *f)) else { return Vec::new() };
        let (a, b, c) = (d.clone(), d.root.clone(), d.root.clone());
        let mut out = match d.kind {
            DriveKind::Network => vec![Item::new("Disconnect this drive", glyph::CLOSE, move |app| app.unmap(&a))],
            DriveKind::Fixed if !d.outside => Vec::new(),
            _ => vec![Item::new("Eject", glyph::EJECT, move |app| app.eject(&a))],
        };
        out.push(Item::new("Properties", glyph::INFO, move |app| app.shell(Ask::Properties(vec![b.clone()]), |app, o| app.say_failures("Windows couldn\u{2019}t show the properties", &o))));
        out.push(Item::new("More from Windows\u{2026}", glyph::APPS, move |app| {
            let at = app.ui.mouse.unwrap_or((60.0, 60.0));
            app.acts.push(super::Act::WindowsMenu { paths: vec![c.clone()], at });
        }));
        out[0].line = true;
        out
    }

    fn eject(&mut self, d: &Drive) {
        let (root, name) = (d.root.clone(), d.title());
        self.leave_drive(&root);
        let what = root.clone();
        self.shell(Ask::Eject(root), move |app, o| {
            app.say_failures(&format!("\u{201c}{name}\u{201d} couldn\u{2019}t be ejected"), &o);
            // Windows says itself what still uses the drive. When it is gone, that is worth saying, too.
            app.work.slow(move |tx| {
                for _ in 0..40 {
                    std::thread::sleep(Duration::from_millis(250));
                    if !drives::is_there(&what) {
                        return tx.send(move |app| {
                            app.look_around();
                            app.toast(glyph::EJECT, format!("\u{201c}{name}\u{201d} can be taken out now"));
                        });
                    }
                }
            });
        });
    }

    fn unmap(&mut self, d: &Drive) {
        let (root, name) = (d.root.clone(), d.title());
        self.leave_drive(&root);
        self.shell(Ask::Unmap(root), move |app, o| {
            app.say_failures(&format!("\u{201c}{name}\u{201d} is still in use"), &o);
            if o.failed.is_empty() {
                app.look_around();
                app.toast(glyph::NETWORK, format!("\u{201c}{name}\u{201d} is disconnected"));
            }
        });
    }

    /// Nothing here may hold on to a drive that somebody wants to take away.
    fn leave_drive(&mut self, root: &Path) {
        let on_it = |p: &Place| p.folder().is_some_and(|f| f.starts_with(root)) || matches!(p, Place::Archive { file, .. } if file.starts_with(root));
        let ids: Vec<u32> = self.tabs.iter().flat_map(|t| &t.panes).filter(|p| on_it(&p.place)).map(|p| p.id).collect();
        ids.into_iter().for_each(|id| self.go_in(id, Place::Home));
    }
}

#[cfg(test)]
mod tests {
    use super::super::stage::Stage;
    use super::*;

    #[test]
    fn computers_and_shares() {
        let s = |p: &str| server(Path::new(p)).map(str::to_string);
        assert_eq!((s("\\\\nas"), s("\\\\nas\\"), s("\\\\10.0.0.7")), (Some("nas".into()), Some("nas".into()), Some("10.0.0.7".into())));
        assert_eq!([s("\\\\nas\\a"), s("C:\\"), s("\\\\"), s("\\\\?\\C:"), s("\\\\?"), s("\\\\."), s("\\nas")], [const { None }; 7]);
        let s = |p: &'static str| share(Path::new(p));
        assert_eq!((s("\\\\nas\\a"), s("\\\\nas\\a\\b\\c")), (Some(("nas", "a")), Some(("nas", "a"))));
        assert_eq!([s("\\\\nas"), s("C:\\a"), s("\\\\wsl.localhost\\Ubuntu"), s("\\\\?\\C:\\a")], [None; 4]);
    }

    #[test]
    fn up_and_down_the_network() {
        let nas = Place::typed("\\\\nas\\", None).unwrap();
        assert_eq!(nas, Place::Net("nas".into()));
        assert_eq!(Place::typed("//nas", None), Some(nas.clone()));
        assert_eq!(Place::typed("\\\\", None), Some(Place::Net(String::new())));
        assert_eq!(Place::typed("smb://nas/photos/a%20b", None), Place::typed("\\\\nas\\photos\\a b", None));
        assert_eq!(Place::typed("\\\\\\\\nas\\\\photos", None), Place::typed("file://nas/photos", None));
        let photos = Place::typed("\\\\nas\\photos", None).unwrap();
        let deep = Place::typed("\\\\nas\\photos\\2026", None).unwrap();
        assert_eq!(deep.parent(), Some(photos.clone()));
        assert_eq!((photos.leaf(), photos.parent()), (Some("photos".into()), Some(nas.clone())));
        assert_eq!((nas.leaf(), nas.parent()), (Some("nas".into()), Some(Place::Net(String::new()))));
        assert_eq!(Place::Net(String::new()).parent(), Some(Place::Home));
        assert_eq!(deep.trail(), [Place::Net(String::new()), nas.clone(), photos, deep.clone()]);
        assert_eq!((Place::parse(&nas.to_text()), Place::parse("\\\\nas")), (Some(nas.clone()), Some(nas)));
        // Linux on this PC stays what it was.
        assert_eq!(Place::typed("\\\\wsl.localhost\\Ubuntu", None).unwrap().parent(), Some(Place::Home));
    }

    #[test]
    fn known_computers_are_listed() {
        let mut s = Stage::new("network", &["a.txt"]);
        s.0.cfg.servers = vec!["NAS".into(), "OFFICE".into()];
        s.0.go(Place::Net(String::new()));
        s.settle();
        assert_eq!((s.0.here().len(), s.0.here().inside(0)), (2, Some(Place::Net("NAS".into()))));
        assert_eq!(s.0.here().path(1), PathBuf::from("\\\\OFFICE"));
        // Nothing that works on files may touch a computer.
        s.0.here_mut().pick_only(0);
        assert!(s.0.chosen_on_disk().is_empty());
        let items: Vec<String> = s.0.file_items().into_iter().map(|i| i.label).collect();
        assert_eq!(items, ["Open", "Open in new tab", "Open on the other side", "Copy path", "Pin to sidebar", "Forget this computer"]);
        s.0.know_server("office");
        assert_eq!(s.0.cfg.servers, ["office", "NAS"]);
    }
}
