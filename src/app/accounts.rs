//! Connecting accounts: choosing a service, signing in on its own page in the browser, and
//! disconnecting again. Passwords for Google and Microsoft never pass through here.

use std::rc::Rc;

use connect::{Account, AppId, Cancel, Error, Secret, Service};
use gfx::{Align, Rect};

use super::dialog::Dialog;
use super::home::service_name;
use super::menu::{Do, Item};
use super::place::{service_glyph, Place, PUBLIC_GITHUB};
use super::remote::secrets;
use super::work::Tx;
use super::App;
use crate::cmd::Cmd;
use crate::helper::Ask;
use crate::ui::{glyph, Button};

/// Someone is signing in somewhere else right now.
pub struct SignIn {
    id: u32,
    cancel: Cancel,
    /// The page to do it on, in case the browser didn't open by itself.
    page: String,
    /// What to type there, for GitHub.
    code: String,
    /// The account that has to sign in again, if it isn't about a new one.
    who: Option<String>,
}

/// Who a program has to be registered with before people can sign in through it.
#[derive(Clone, Copy, PartialEq)]
enum Maker {
    Google,
    Microsoft,
    GitHub,
}

impl Maker {
    fn of(s: Service) -> Option<Maker> {
        match s {
            Service::GoogleDrive | Service::Gmail => Some(Maker::Google),
            Service::OneDrive | Service::Outlook => Some(Maker::Microsoft),
            Service::GitHub => Some(Maker::GitHub),
            Service::Imap | Service::Rclone => None,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Maker::Google => "Google",
            Maker::Microsoft => "Microsoft",
            Maker::GitHub => "GitHub",
        }
    }
    /// What has to be done, each step with the page it is done on.
    fn steps(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Maker::Google => &[
                ("Turn on Google Drive and Gmail for a project of your own. Google makes one on the way.", "https://console.cloud.google.com/flows/enableapi?apiid=drive.googleapis.com,gmail.googleapis.com"),
                ("Press \u{201c}Get started\u{201d}, name it as you like and choose \u{201c}External\u{201d}. Then press \u{201c}Publish app\u{201d} under \u{201c}Audience\u{201d}, or Google asks you to sign in again every week.", "https://console.cloud.google.com/auth/overview"),
                ("Create a client of the type \u{201c}Desktop app\u{201d} and copy what it shows into the two fields.", "https://console.cloud.google.com/auth/clients/create"),
            ],
            Maker::Microsoft => &[
                ("Register a new app. Allow personal Microsoft accounts, and add the redirect address http://localhost as \u{201c}Public client/native\u{201d}. This needs a free Azure account.", "https://entra.microsoft.com/#view/Microsoft_AAD_RegisteredApps/ApplicationsListBlade"),
                ("Copy the \u{201c}Application (client) ID\u{201d} from its overview into the field.", ""),
            ],
            Maker::GitHub => &[
                ("Create an app with a name you like and https://github.com as its homepage. Switch \u{201c}Webhook\u{201d} off, tick \u{201c}Enable Device Flow\u{201d}, and under Repository permissions set Contents to \u{201c}Read-only\u{201d}.", "https://github.com/settings/apps/new"),
                ("Press \u{201c}Install App\u{201d} there and choose the repositories Sift may show.", ""),
                ("Copy its Client ID into the field.", ""),
            ],
        }
    }
}

/// Where someone sees what they allowed, and can take it back.
fn access_page(a: &Account) -> Option<&'static str> {
    match a.service {
        Service::GitHub if a.host == "git" => None,
        Service::GitHub if a.client_id.is_empty() => Some("https://github.com/settings/personal-access-tokens"),
        s => connect::manage_access_url(s),
    }
}

/// Where to get a password that is only for one program.
fn app_password_page(host: &str) -> Option<&'static str> {
    let at = |s: &str| host.contains(s);
    if at("gmail") {
        Some("https://myaccount.google.com/apppasswords")
    } else if at("me.com") {
        Some("https://account.apple.com/account/manage")
    } else if at("yahoo") {
        Some("https://login.yahoo.com/account/security")
    } else if at("aol") {
        Some("https://login.aol.com/account/security")
    } else if at("fastmail") {
        Some("https://app.fastmail.com/settings/security/integrations")
    } else {
        None
    }
}

impl App {
    /// Opens a page in the browser.
    pub fn open_page(&mut self, url: &str) {
        self.shell(Ask::Open { paths: vec![url.into()], verb: String::new(), args: String::new(), dir: None }, |app, o| app.say_failures("The browser didn\u{2019}t open", &o));
    }

    pub fn settings_accounts(&mut self) {
        let list = self.cfg.accounts.clone();
        if !list.is_empty() {
            self.f_head("Connected");
            for a in &list {
                self.account_row(a);
            }
        }
        self.f_head(if list.is_empty() { "Connect" } else { "Connect more" });
        self.f_note("As many of each as you like, for example one for work and one of your own.");
        const KINDS: [(Service, &str, &str, &str); 7] = [
            (Service::GoogleDrive, "Google Drive", "Browse, search and copy files both ways", "cloud"),
            (Service::OneDrive, "OneDrive", "Also what isn\u{2019}t synced to this PC", "cloud microsoft"),
            (Service::Gmail, "Gmail", "Attachments as a list of files. Nothing is saved.", "mail google"),
            (Service::Outlook, "Outlook", "Attachments as a list of files. Nothing is saved.", "mail microsoft hotmail"),
            (Service::GitHub, "GitHub", "All repositories and their code, live", "code git"),
            (Service::Imap, "Another mailbox", "iCloud, Yahoo, Fastmail and others, with an app password", "imap mail"),
            (Service::Rclone, "Dropbox, Box and many others", "With rclone, a free program that speaks to all of them", "cloud rclone pcloud s3"),
        ];
        for (s, name, note, words) in KINDS {
            let n = list.iter().filter(|a| a.service == s).count();
            let (note, label) = if n == 0 { (note.to_string(), "Connect") } else { (format!("{n} connected. {note}"), "Add another") };
            self.service_row(service_glyph(s), name, &note, words, vec![(label, Button::Plain, Rc::new(move |app: &mut App| app.connect(s)))]);
        }
        self.f_head("Registration");
        if self.form.seek.is_empty() {
            self.f_note("Google, Microsoft and GitHub only let registered programs sign people in. Your own registration is free, and only this PC uses it.");
        }
        for m in [Maker::Google, Maker::Microsoft, Maker::GitHub] {
            let done = !self.app_id(m).client_id.is_empty();
            let note = if done { "Ready to sign in with" } else { "Not set up yet" };
            self.f_button(m.name(), note, if done { "Change\u{2026}" } else { "Set up\u{2026}" }, Button::Plain, move |app| app.register(m, None));
        }
    }

    fn app_id(&self, m: Maker) -> &AppId {
        match m {
            Maker::Google => &self.cfg.google_app,
            Maker::Microsoft => &self.cfg.microsoft_app,
            Maker::GitHub => &self.cfg.github_app,
        }
    }

    fn service_row(&mut self, ch: char, title: &str, note: &str, words: &str, buttons: Vec<(&str, Button, Do)>) {
        if self.f_skip(&[title, note, words]) {
            return;
        }
        let mut r = self.f_row(46.0);
        for (label, kind, run) in buttons.into_iter().rev() {
            let w = self.ui.button_width(label, false);
            let b = r.cut_right(w).center(w, 32.0);
            r.cut_right(8.0);
            let id = self.on_do(run);
            self.ui.button(id, b, label, None, kind, true);
        }
        let link = self.ui.t.link;
        let icon = r.cut_left(34.0);
        self.badge(ch, icon, link);
        r.cut_left(13.0);
        self.f_label(title, note, r);
    }

    fn account_row(&mut self, a: &Account) {
        let (b, c, d) = (a.clone(), a.clone(), a.clone());
        let how = match (a.service, a.host.as_str()) {
            // Its address has to be somewhere too.
            _ if !a.name.is_empty() => format!("{}, {}", service_name(a.service), a.label),
            (Service::GitHub, "git") => "GitHub, with the sign-in Git has".to_string(),
            (Service::Imap, host) => format!("Mail, over {}", host.split(':').next().unwrap_or(host)),
            (s, _) if s.is_mail() || s == Service::GitHub => format!("{}, only looking", service_name(s)),
            (s, _) => format!("{}, {}", service_name(s), if a.write { "changes allowed" } else { "only looking" }),
        };
        self.service_row(
            service_glyph(a.service),
            a.title(),
            &how,
            "account",
            vec![
                ("Open", Button::Plain, Rc::new(move |app: &mut App| app.go(Place::Cloud { account: b.id.clone(), trail: Vec::new() }))),
                ("Rename", Button::Quiet, Rc::new(move |app: &mut App| app.name_account(&d))),
                ("Disconnect", Button::Quiet, Rc::new(move |app: &mut App| app.disconnect(&c))),
            ],
        );
        if can_change(a) {
            let d = a.clone();
            self.f_switch("Allow changes", "Uploading, renaming and deleting there", a.write, move |app| app.allow_changes(&d));
        }
    }

    /// Asks for a name for an account, which helps when there are several of one service.
    fn name_account(&mut self, a: &Account) {
        let id = a.id.clone();
        self.prompt("Rename the account", service_glyph(a.service), "Name", a.title(), "Rename", move |app, s| {
            app.cfg.accounts.iter_mut().filter(|a| a.id == id).for_each(|a| a.name = if s == a.label { String::new() } else { s.clone() });
            app.changed();
        });
    }

    /// Whether files can be put there and changed. The service has to agree to more, and to less it
    /// doesn't have to be asked.
    fn allow_changes(&mut self, a: &Account) {
        if a.write || a.service == Service::Rclone {
            let id = a.id.clone();
            if let Some(b) = self.cfg.accounts.iter_mut().find(|b| b.id == id) {
                b.write = !a.write;
            }
            self.clouds.remove(&id);
            self.changed();
        } else {
            self.browser_sign_in(a.service, true, Some(&a.label));
        }
    }

    /// Another account that would lose its connection too if the service was told to end this one:
    /// Google ends everything at once that an address allowed.
    fn tied_to(&self, a: &Account) -> Option<Service> {
        let google = |a: &Account| Maker::of(a.service) == Some(Maker::Google);
        self.cfg.accounts.iter().find(|b| google(a) && google(b) && b.id != a.id && b.client_id == a.client_id && b.label.eq_ignore_ascii_case(&a.label)).map(|b| b.service)
    }

    fn disconnect(&mut self, a: &Account) {
        let a = a.clone();
        let tied = self.tied_to(&a);
        let text = match (Maker::of(a.service), tied) {
            _ if a.host == "git" || a.service == Service::Rclone => "It goes from the sidebar. Nothing in the account changes.".to_string(),
            (Some(Maker::Google), None) => "Sift forgets this sign-in and tells Google to end it. Nothing in the account changes.".into(),
            (_, Some(other)) => format!("Sift forgets this sign-in. {} of the same address stays connected. Nothing in the account changes.", service_name(other)),
            _ => "Sift forgets this sign-in. Nothing in the account changes.".into(),
        };
        self.confirm(&format!("Disconnect {}?", a.title()), &text, "Disconnect", move |app| {
            app.cfg.accounts.retain(|b| b.id != a.id);
            app.clouds.remove(&a.id);
            app.seen.clear();
            app.changed();
            let gone: Vec<u32> = app.tabs.iter().flat_map(|t| &t.panes).filter(|p| matches!(&p.place, Place::Cloud { account, .. } if *account == a.id)).map(|p| p.id).collect();
            gone.into_iter().for_each(|id| app.go_in(id, Place::Home));
            if a.host == "git" || a.service == Service::Rclone {
                return;
            }
            let b = a.clone();
            app.work.slow(move |tx| {
                let google = Maker::of(b.service) == Some(Maker::Google);
                let told = if tied.is_some() { secrets().remove(&b.id) } else { connect::sign_out(&b, &secrets(), &Cancel::new()) };
                tx.send(move |app| match access_page(&b) {
                    // Only Google can be told from here.
                    Some(url) if !google => app.toast_with(glyph::CLOUD, format!("Disconnected {}. What you allowed can be taken back at {} as well.", b.title(), Maker::of(b.service).map_or("", Maker::name)), "Open that page", move |app| app.open_page(url)),
                    Some(url) if told.is_err() => app.toast_with(glyph::CLOUD, "Disconnected here. Google couldn\u{2019}t be told, so please remove Sift there as well.", "Open that page", move |app| app.open_page(url)),
                    _ => app.toast(glyph::CLOUD, format!("Disconnected {}", b.title())),
                });
            });
        });
    }

    /// Connects an account of a service, in whichever way works right now.
    pub fn connect(&mut self, s: Service) {
        match s {
            Service::GitHub => self.connect_github(),
            Service::Imap => self.connect_mailbox(""),
            Service::Rclone => self.connect_rclone(),
            _ if Maker::of(s).is_some_and(|m| !self.app_id(m).client_id.is_empty()) => self.browser_sign_in(s, false, None),
            _ => self.first_time(s),
        }
    }

    /// The ways to connect an account while Sift isn't registered with whoever it belongs to.
    fn first_time(&mut self, s: Service) {
        let Some(m) = Maker::of(s) else { return };
        let (name, maker) = (service_name(s), m.name());
        let synced = self.world.synced.iter().find(|_| s == Service::OneDrive).map(|f| f.path.clone());
        let d = Dialog::new(format!("Connect {name}"), service_glyph(s), move |app| {
            let ways = if s == Service::Outlook { "" } else { " There is more than one way to do that." };
            app.f_note(&format!("{maker} only lets registered programs sign people in.{ways}"));
            app.f_gap(12.0);
            if let Some(p) = synced.clone() {
                app.f_option(glyph::FOLDER, "Use the folder on this PC", "OneDrive already keeps your files here", false, move |app| {
                    app.close_dialog();
                    app.go(Place::Folder(p.clone()));
                });
            }
            app.f_option(glyph::PERSON, &format!("Register with {maker}"), "Free and done once. Every step is explained.", false, move |app| {
                app.close_dialog();
                app.register(m, Some(s));
            });
            if s == Service::Gmail {
                app.f_option(glyph::LOCK, "Use an app password", "A password only for this, which you can take back at any time", false, |app| {
                    app.close_dialog();
                    app.connect_mailbox("imap.gmail.com");
                });
            }
            if matches!(s, Service::GoogleDrive | Service::OneDrive) {
                app.f_option(glyph::PUZZLE, "Use rclone", "A free program that is registered already", false, |app| {
                    app.close_dialog();
                    app.connect_rclone();
                });
            }
        })
        .start(0);
        self.open_dialog(d);
    }

    /// Explains how to register Sift, and keeps what comes out of it.
    fn register(&mut self, m: Maker, then: Option<Service>) {
        let old = self.app_id(m).clone();
        let had = !old.client_id.is_empty();
        let d = Dialog::new(format!("Register with {}", m.name()), glyph::PERSON, move |app| {
            for (i, (text, url)) in m.steps().iter().enumerate() {
                let at = app.form.at;
                let badge = Rect::new(at.x, at.y, 22.0, 22.0);
                let (fill, ink, c, tiny, body) = (app.ui.t.select, app.ui.t.text, app.ui.t.text2, app.ui.f.tiny, app.ui.f.body);
                app.ui.c.round(badge, 11.0, fill);
                app.ui.c.text(&(i + 1).to_string(), badge, tiny, Align::Center, ink);
                let used = app.ui.para(text, Rect::new(at.x + 34.0, at.y + 1.0, at.w - 34.0, 0.0), body, 19.0, 6, Align::Left, c);
                app.form.at = Rect::new(at.x + 34.0, at.y + used + 1.0, at.w - 34.0, 0.0);
                if !url.is_empty() {
                    let url = *url;
                    app.f_link("Open the page", move |app| app.open_page(url));
                }
                app.form.at = Rect::new(at.x, app.form.at.y + 10.0, at.w, 0.0);
            }
            app.f_gap(4.0);
            app.f_field("Client ID", "id", "");
            if m == Maker::Google {
                app.f_field("Client secret", "secret", "");
                app.f_note("Google calls it a secret, but for programs on a PC it isn\u{2019}t one. It only says which program is asking.");
                app.f_gap(4.0);
            }
        })
        .wide(520.0)
        .field("id", &old.client_id)
        .field("secret", &old.client_secret)
        // Leaving everything empty takes away what was there.
        .ready(move |app| {
            let there = |field: &str| !app.said(field).trim().is_empty();
            if there("id") { m != Maker::Google || there("secret") } else { had && !there("secret") }
        })
        .ok(if then.is_some() { "Save and sign in" } else { "Save" }, move |app| {
            let id = AppId { client_id: app.said("id").trim().into(), client_secret: app.said("secret").trim().into() };
            let empty = id.client_id.is_empty();
            match m {
                Maker::Google => app.cfg.google_app = id,
                Maker::Microsoft => app.cfg.microsoft_app = id,
                Maker::GitHub => app.cfg.github_app = id,
            }
            app.changed();
            match then {
                Some(Service::GitHub) if !empty => app.github_browser(),
                Some(s) if !empty => app.browser_sign_in(s, false, None),
                _ => {}
            }
        });
        self.open_dialog(d);
    }

    // Signing in

    /// Runs a sign-in on another thread, with a dialog that waits for it.
    fn sign_in(&mut self, title: String, ch: char, wait: &'static str, run: impl FnOnce(&Cancel, &Tx, u32) -> connect::Result<(Account, Secret)> + Send + 'static) {
        let (id, cancel) = (self.id(), Cancel::new());
        self.signing = Some(SignIn { id, cancel: cancel.clone(), page: String::new(), code: String::new(), who: None });
        let d = Dialog::new(title, ch, move |app| app.draw_waiting(wait)).dismissed(|app| {
            if let Some(s) = app.signing.take() {
                s.cancel.cancel();
            }
        });
        self.open_dialog(d);
        self.work.slow(move |tx| {
            let got = run(&cancel, &tx, id);
            tx.send(move |app| app.signed_in(id, got));
        });
    }

    fn draw_waiting(&mut self, wait: &str) {
        let Some((page, code)) = self.signing.as_ref().map(|s| (s.page.clone(), s.code.clone())) else { return };
        self.f_note(wait);
        self.f_gap(14.0);
        if !code.is_empty() {
            let r = self.form.take(62.0);
            let (fill, edge, c1, huge) = (self.ui.t.field, self.ui.t.border, self.ui.t.text, self.ui.f.huge);
            self.ui.c.round(r, 9.0, fill);
            self.ui.c.stroke(r, 9.0, edge);
            self.ui.c.text(&code, r, huge, Align::Center, c1);
            let b = Rect::new(r.right() - 42.0, r.cy() - 16.0, 32.0, 32.0);
            let id = self.on(move |app| app.copy_said(&code, "the code"));
            self.ui.icon_button(id, b, glyph::COPY, 14.0, "Copy", true, false);
            self.ui.focus_ring(id, b, 7.0);
            self.f_gap(12.0);
        }
        let r = self.form.take(4.0);
        let link = self.ui.t.link;
        self.ui.bar(r, -1.0, link);
        self.f_gap(10.0);
        if !page.is_empty() {
            self.f_link("Open the page again", move |app| app.open_page(&page));
        }
        self.f_gap(2.0);
    }

    /// Shows the page someone has to sign in on. Called from the thread that waits for them.
    fn show_page(tx: &Tx, id: u32, url: &str, code: &str) {
        let (url, code) = (url.to_string(), code.to_string());
        tx.send(move |app| {
            if let Some(s) = app.signing.as_mut().filter(|s| s.id == id) {
                (s.page, s.code) = (url.clone(), code.clone());
                app.open_page(&url);
            }
        });
    }

    fn signed_in(&mut self, id: u32, got: connect::Result<(Account, Secret)>) {
        if self.signing.as_ref().is_none_or(|s| s.id != id) {
            // Whoever started this has changed their mind.
            return;
        }
        let who = self.signing.take().and_then(|s| s.who);
        self.close_dialog();
        let (mut a, secret) = match got {
            Ok(v) => v,
            Err(Error::Cancelled) => return,
            Err(e) => return self.tell("That didn\u{2019}t work", &e.to_string()),
        };
        // The same account again takes the place of the old one, so tabs and workspaces that show
        // it still do.
        let old = self.cfg.accounts.iter().position(|b| b.service == a.service && b.label.eq_ignore_ascii_case(&a.label) && (a.service == Service::GitHub || b.host == a.host));
        let mut said = format!("Connected {}", a.label);
        if let Some(b) = old.map(|i| &self.cfg.accounts[i]) {
            (a.id, a.name) = (b.id.clone(), b.name.clone());
            said = if who.is_some() {
                format!("{} is signed in again", a.title())
            } else {
                format!("{} was connected already. For another account, choose that one on the page.", a.title())
            };
        }
        if let Some(who) = who.filter(|w| !w.eq_ignore_ascii_case(&a.label)) {
            said = format!("That was {}, which is connected now too. {who} still has to sign in.", a.label);
        }
        if a.host != "git" && a.service != Service::Rclone {
            if let Err(e) = secrets().save(&a.id, &secret) {
                return self.tell("The sign-in couldn\u{2019}t be kept", &e.to_string());
            }
        }
        self.clouds.remove(&a.id);
        self.seen.clear();
        let place = Place::Cloud { account: a.id.clone(), trail: Vec::new() };
        match old {
            Some(i) => self.cfg.accounts[i] = a,
            None => self.cfg.accounts.push(a),
        }
        self.changed();
        self.toast(glyph::CHECK, said);
        if self.here().place != place {
            self.go(place);
        } else {
            let id = self.here().id;
            self.reload(id);
        }
    }

    /// Signs in on the service's own page: with one certain account, or with any.
    fn browser_sign_in(&mut self, s: Service, write: bool, who: Option<&str>) {
        let Some(app_id) = Maker::of(s).map(|m| self.app_id(m).clone()) else { return };
        let wait = match Maker::of(s) {
            Some(Maker::Google) => "Choose the account on the page that opened in your browser and sign in, then come back. Sift never sees your password.\nGoogle warns about programs it hasn\u{2019}t checked. This one is registered by you, so choose \u{201c}Advanced\u{201d} there and go on.",
            _ => "Choose the account on the page that opened in your browser and sign in, then come back. Sift never sees your password.",
        };
        let hint = who.unwrap_or_default().to_string();
        self.sign_in(format!("Connect {}", service_name(s)), service_glyph(s), wait, move |cancel, tx, id| {
            connect::oauth::sign_in(s, &app_id, write, &hint, &|url| App::show_page(tx, id, url, ""), cancel)
        });
        if let Some(s) = &mut self.signing {
            s.who = who.map(String::from);
        }
    }

    fn connect_github(&mut self) {
        let ready = !self.cfg.github_app.client_id.is_empty();
        let d = Dialog::new("Connect GitHub", glyph::CODE, move |app| {
            app.f_note("Sift only looks. It never changes anything there, and no code is saved on this PC.");
            app.f_gap(12.0);
            app.f_option(glyph::BRANCH, "Use the sign-in Git has", "For when you already push from this PC. Nothing is saved.", false, |app| {
                app.close_dialog();
                app.sign_in("Connect GitHub".into(), glyph::CODE, "Asking Git for its sign-in\u{2026}", |cancel, _, _| {
                    let token = connect::github::token_from_git(cancel)?;
                    let (a, _) = connect::github::sign_in(&token, cancel)?;
                    Ok((Account { host: "git".into(), ..a }, Secret::default()))
                });
            });
            app.f_option(glyph::GLOBE, "Sign in with the browser", if ready { "With a code that GitHub asks for" } else { "Needs a registration of your own first, which is free" }, false, move |app| {
                app.close_dialog();
                if ready {
                    app.github_browser();
                } else {
                    app.register(Maker::GitHub, Some(Service::GitHub));
                }
            });
            app.f_option(glyph::LOCK, "Paste an access token", "Made on GitHub in a minute, for reading only", false, |app| {
                app.close_dialog();
                app.github_token();
            });
            app.f_option(glyph::PERSON, "Look at someone\u{2019}s public code", "No account needed", false, |app| {
                app.close_dialog();
                app.prompt("Public code on GitHub", glyph::PERSON, "Name of a person or organisation", "", "Look", |app, s| {
                    let owner = s.trim().trim_end_matches('/').rsplit('/').next().unwrap_or_default().trim_start_matches('@').to_string();
                    if owner.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') && !owner.is_empty() {
                        app.go(Place::Cloud { account: format!("{PUBLIC_GITHUB}{owner}"), trail: Vec::new() });
                    } else {
                        app.warn("Names on GitHub only have letters, digits and dashes.");
                    }
                });
            });
        })
        .wide(460.0)
        .start(0);
        self.open_dialog(d);
    }

    fn github_browser(&mut self) {
        let client = self.cfg.github_app.client_id.clone();
        self.sign_in("Connect GitHub".into(), glyph::CODE, "Type this code on the page that opened in your browser. The account you are signed in with there is the one that gets connected.", move |cancel, tx, id| {
            connect::github::sign_in_with_browser(&client, true, &|c| App::show_page(tx, id, &c.verify_url, &c.user_code), cancel)
        });
    }

    fn github_token(&mut self) {
        let d = Dialog::new("GitHub access token", glyph::LOCK, |app| {
            app.f_note("Create a token that may read \u{201c}Contents\u{201d}, choose the repositories, and paste it here. It is kept encrypted for your Windows account.");
            app.f_gap(4.0);
            app.f_link("Create one on GitHub", |app| app.open_page("https://github.com/settings/personal-access-tokens/new?name=Sift&description=Browse+my+repositories&contents=read"));
            app.f_gap(8.0);
            app.f_field("Token", "token", "github_pat_\u{2026}");
        })
        .secret("token")
        .ready(|app| app.said("token").trim().len() > 20)
        .ok("Connect", |app| {
            let token = app.said("token");
            app.sign_in("Connect GitHub".into(), glyph::CODE, "Asking GitHub who this token belongs to\u{2026}", move |cancel, _, _| connect::github::sign_in(&token, cancel));
        });
        self.open_dialog(d);
    }

    /// A mailbox with an app password, for services that offer nothing better.
    fn connect_mailbox(&mut self, host: &str) {
        let title = if host.contains("gmail") { "Connect Gmail" } else { "Connect a mailbox" };
        let d = Dialog::new(title, glyph::MAIL, |app| {
            app.f_note("Sift lists the attachments in your mail, with who sent them and when. It changes nothing and saves nothing.");
            app.f_gap(12.0);
            app.f_field("Address", "address", "name@example.com");
            app.on_edit("address", |app| {
                if let Some(h) = connect::imap::guess_host(app.form.text("address").trim()) {
                    app.form.set("host", h);
                }
            });
            app.f_field("App password", "password", "Not your usual password");
            let page = app_password_page(app.form.text("host"));
            match page {
                Some(url) => app.f_link("Get an app password", move |app| app.open_page(url)),
                None => app.f_note("Look for \u{201c}app password\u{201d} in the security settings of your mail account."),
            }
            app.f_gap(10.0);
            app.f_field("Server", "host", "imap.example.com");
        })
        .field("address", "")
        .secret("password")
        .field("host", host)
        .ready(|app| app.said("address").contains('@') && !app.said("password").is_empty() && app.said("host").contains('.'))
        .ok("Connect", |app| {
            let (user, password, host) = (app.said("address").trim().to_string(), app.said("password"), app.said("host").trim().to_string());
            app.sign_in("Connecting".into(), glyph::MAIL, "Signing in to the mail server\u{2026}", move |cancel, _, _| connect::imap::sign_in(&host, &user, &password, cancel));
        });
        self.open_dialog(d);
    }

    /// Connections that rclone has, and new ones it can make.
    fn connect_rclone(&mut self) {
        self.work.run(
            || connect::rclone::find().map(|exe| (connect::rclone::remotes(&exe, &Cancel::new()).unwrap_or_default(), exe)),
            |app, got| {
                let Some((remotes, exe)) = got else { return app.get_rclone() };
                let known: Vec<String> = app.cfg.accounts.iter().filter(|a| a.service == Service::Rclone).map(|a| a.host.clone()).collect();
                let left: Vec<connect::rclone::Remote> = remotes.into_iter().filter(|r| !known.contains(&r.name)).collect();
                let d = Dialog::new("Connect with rclone", glyph::PUZZLE, move |app| {
                    if !left.is_empty() {
                        app.f_note("Connections rclone has already:");
                        app.f_gap(8.0);
                        for r in &left {
                            let a = connect::rclone::account(r);
                            app.f_option(glyph::CLOUD, &r.name, &r.kind, false, move |app| {
                                app.close_dialog();
                                let (id, a) = (app.id(), a.clone());
                                app.signing = Some(SignIn { id, cancel: Cancel::new(), page: String::new(), code: String::new(), who: None });
                                app.open_dialog(Dialog::new("", ' ', |_| {}));
                                app.signed_in(id, Ok((a, Secret::default())));
                            });
                        }
                        app.f_gap(6.0);
                    }
                    app.f_note("Connect something new. Your browser opens so that you can sign in.");
                    app.f_gap(8.0);
                    for (kind, name) in [("dropbox", "Dropbox"), ("drive", "Google Drive"), ("onedrive", "OneDrive"), ("box", "Box"), ("pcloud", "pCloud")] {
                        let exe = exe.clone();
                        app.f_option(glyph::CLOUD, name, "", false, move |app| {
                            app.close_dialog();
                            let exe = exe.clone();
                            app.sign_in(format!("Connect {name}"), glyph::CLOUD, "Sign in on the page that opened in your browser, then come back.", move |cancel, _, _| {
                                let taken = connect::rclone::remotes(&exe, cancel)?;
                                // rclone finds connections by name, so each one needs its own.
                                let own = (1..).map(|n| if n == 1 { name.to_string() } else { format!("{name} {n}") }).find(|n| !taken.iter().any(|r| r.name.eq_ignore_ascii_case(n))).unwrap_or_default();
                                let r = connect::rclone::create(&exe, &own, kind, cancel)?;
                                Ok((connect::rclone::account(&r), Secret::default()))
                            });
                        });
                    }
                });
                app.open_dialog(d);
            },
        );
    }

    fn get_rclone(&mut self) {
        let d = Dialog::new("rclone isn\u{2019}t installed", glyph::PUZZLE, |app| {
            app.f_note("It is a free program that connects to Dropbox, Google Drive, OneDrive, Box, pCloud, S3 and many others. Sift uses it in the background once it is there.");
            app.f_gap(12.0);
            app.f_option(glyph::DOWNLOAD, "Install it", "With winget, the package manager of Windows", false, |app| {
                app.close_dialog();
                app.launch("cmd.exe", "/k winget install --id Rclone.Rclone -e", None, |app, o| app.say_failures("That didn\u{2019}t start", &o));
                app.toast(glyph::PUZZLE, "Come back here once it is installed.");
            });
            app.f_option(glyph::GLOBE, "Look at its website", "rclone.org", false, |app| app.open_page("https://rclone.org/downloads/"));
        })
        .start(0);
        self.open_dialog(d);
    }

    /// Signs in again where that is needed, from the page that couldn't be shown.
    pub fn reconnect(&mut self) {
        let Place::Cloud { account, .. } = &self.here().place else { return self.run(Cmd::Accounts) };
        match self.cfg.accounts.iter().find(|a| a.id == *account).cloned() {
            Some(a) => self.sign_in_again(&a),
            None => self.run(Cmd::Accounts),
        }
    }

    fn sign_in_again(&mut self, a: &Account) {
        match a.service {
            Service::Imap => {
                self.connect_mailbox(&a.host);
                self.form.set("address", &a.label);
            }
            s if s != Service::GitHub && Maker::of(s).is_some_and(|m| !self.app_id(m).client_id.is_empty()) => self.browser_sign_in(s, a.write, Some(&a.label)),
            s => self.connect(s),
        }
    }

    /// The menu of an account in the sidebar.
    pub fn account_items(&self, id: &str) -> Vec<Item> {
        let Some(a) = self.cfg.accounts.iter().find(|a| a.id == id).cloned() else { return Vec::new() };
        let (b, c, s) = (a.clone(), a.clone(), a.service);
        let mut out = Vec::new();
        if can_change(&a) {
            out.push(Item::new("Allow changes", glyph::RENAME, move |app| app.allow_changes(&b)).on(a.write));
        }
        if let Some(url) = access_page(&a) {
            out.push(Item::new("See what Sift may do there", glyph::SHIELD, move |app| app.open_page(url)));
        }
        out.push(Item::new("Sign in again\u{2026}", glyph::REFRESH, move |app| app.sign_in_again(&c)));
        out.push(Item::new("Connect another account\u{2026}", glyph::ADD, move |app| app.connect(s)));
        out.push(Item { danger: true, ..Item::new("Disconnect\u{2026}", glyph::SIGN_OUT, move |app| app.disconnect(&a)) }.line());
        out
    }
}

/// Whether files there can be changed from here, if that is allowed.
fn can_change(a: &Account) -> bool {
    matches!(a.service, Service::GoogleDrive | Service::OneDrive | Service::Rclone)
}

#[cfg(test)]
mod tests {
    use super::super::stage::Stage;
    use super::*;

    fn account(id: &str, service: Service, label: &str) -> Account {
        let host = if service == Service::Imap { "127.0.0.1:9" } else { "" };
        Account { id: id.into(), service, label: label.into(), name: String::new(), client_id: "app".into(), host: host.into(), write: false }
    }

    #[test]
    fn a_service_can_have_several_accounts() {
        let mut s = Stage::new("accounts", &[]);
        // As if someone had just signed in, and what the notice says then.
        let arrive = |s: &mut Stage, who: Option<&str>, label: &str| {
            let id = s.0.id();
            s.0.signing = Some(SignIn { id, cancel: Cancel::new(), page: String::new(), code: String::new(), who: who.map(String::from) });
            s.0.signed_in(id, Ok((account(&format!("test-{id}"), Service::Imap, label), Secret::default())));
            s.0.toasts.last().unwrap().text().to_string()
        };
        let all = |s: &Stage| s.0.cfg.accounts.iter().map(|a| (a.id.clone(), a.title().to_string())).collect::<Vec<_>>();
        assert_eq!(arrive(&mut s, None, "work@example.com"), "Connected work@example.com");
        assert_eq!(arrive(&mut s, None, "me@example.com"), "Connected me@example.com");
        let two = all(&s);
        assert_eq!(two.iter().map(|a| a.1.as_str()).collect::<Vec<_>>(), ["work@example.com", "me@example.com"]);

        // The same one again stays what it is, with the name it was given.
        let work = s.0.cfg.accounts[0].clone();
        s.0.name_account(&work);
        s.0.form.set("text", "Work");
        s.0.accept_dialog();
        assert!(arrive(&mut s, None, "Work@example.com").starts_with("Work was connected already"));
        assert_eq!(arrive(&mut s, Some("work@example.com"), "work@example.com"), "Work is signed in again");
        assert_eq!(all(&s), [(two[0].0.clone(), "Work".to_string()), two[1].clone()]);

        // Someone who chose another account than the one that had to sign in has one more now.
        assert!(arrive(&mut s, Some("me@example.com"), "third@example.com").contains("me@example.com still has to sign in"));
        assert_eq!(all(&s).len(), 3);
        assert_eq!(s.0.names().account(&two[0].0), "Work");
    }

    #[test]
    fn disconnecting_leaves_the_others_alone() {
        let mut s = Stage::new("tied-accounts", &[]);
        let list = [account("a", Service::Gmail, "me@example.com"), account("b", Service::GoogleDrive, "Me@example.com"), account("c", Service::Gmail, "work@example.com"), account("d", Service::Outlook, "me@example.com")];
        s.0.cfg.accounts = list.to_vec();
        // Google would end both sign-ins of one address.
        assert_eq!(list.each_ref().map(|a| s.0.tied_to(a)), [Some(Service::GoogleDrive), Some(Service::Gmail), None, None]);
        s.0.cfg.accounts[1].client_id = "another app".into();
        assert_eq!(s.0.tied_to(&list[0]), None);
    }

    #[test]
    fn every_step_leads_somewhere_safe() {
        for m in [Maker::Google, Maker::Microsoft, Maker::GitHub] {
            assert!(m.steps().iter().any(|s| !s.1.is_empty()));
            assert!(m.steps().iter().all(|s| s.1.is_empty() || s.1.starts_with("https://")));
        }
    }

    #[test]
    fn known_mail_services_have_a_page_for_app_passwords() {
        for a in ["a@gmail.com", "a@icloud.com", "a@yahoo.com", "a@aol.com", "a@fastmail.com"] {
            let host = connect::imap::guess_host(a).unwrap();
            assert!(app_password_page(host).is_some(), "{host}");
        }
        assert!(app_password_page("mail.example.com").is_none());
    }
}
