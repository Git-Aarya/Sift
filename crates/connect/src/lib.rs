//! Cloud drives, mailboxes, GitHub and phones on a cable, all behind one small trait.
//!
//! Nothing in this crate touches the UI. Every call blocks, so the app runs it on a worker
//! thread and shows partial results as they arrive. Nothing is cached on disk: lists live in
//! memory, and the only thing written is the encrypted sign-in (see [`secrets`]).

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

pub mod gdrive;
pub use gdrive::{folder_of, safe_file_name};
pub mod github;
pub mod gmail;
pub mod http;
pub mod imap;
pub mod oauth;
pub mod onedrive;
pub mod outlook;
pub mod phone;
pub mod rclone;
pub mod secrets;

pub use secrets::{Secret, SecretStore};

pub type Result<T> = std::result::Result<T, Error>;

/// What went wrong, in terms the UI can act on. The text is shown to people, so keep it plain
/// and never put a token, password or full request URL in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The sign-in is missing, expired or revoked. The UI offers "Reconnect".
    Auth(String),
    /// No network, DNS failure, timeout or TLS failure. The UI offers "Try again".
    Offline(String),
    NotFound(String),
    /// Signed in, but this account may not do that.
    Denied(String),
    RateLimited { retry_after_secs: Option<u64> },
    /// This service cannot do that at all.
    Unsupported,
    /// The [`Cancel`] flag was set.
    Cancelled,
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Auth(m) | Error::Offline(m) | Error::NotFound(m) | Error::Denied(m) | Error::Other(m) => f.write_str(m),
            Error::RateLimited { retry_after_secs: Some(s) } => write!(f, "Too many requests. Try again in {s} seconds."),
            Error::RateLimited { retry_after_secs: None } => f.write_str("Too many requests. Try again in a few minutes."),
            Error::Unsupported => f.write_str("This service doesn\u{2019}t support that."),
            Error::Cancelled => f.write_str("Cancelled."),
        }
    }
}

impl std::error::Error for Error {}

/// A flag shared between the UI and a running call. Check it between network reads.
#[derive(Clone, Default, Debug)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
    /// The flag itself, for work that takes one of its own kind.
    pub fn flag(&self) -> &AtomicBool {
        &self.0
    }
    /// `cancel.check()?` between steps.
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// One file or folder that lives somewhere else.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Item {
    /// Meaningful only to the provider that made it. The UI passes it back unchanged.
    pub id: String,
    /// Name to show and to save as, including an extension.
    pub name: String,
    pub is_dir: bool,
    /// `None` when the service does not say.
    pub size: Option<u64>,
    /// Unix seconds, or 0 when unknown.
    pub modified: i64,
    /// Mail: the sender, as "Name" or the address. Drives: the owner, when it isn't you.
    pub who: String,
    /// Mail: the subject. GitHub repository: its description. Otherwise usually empty.
    pub note: String,
    /// Page that shows this item in a browser, or empty.
    pub web_url: String,
    pub badge: Badge,
}

/// A small mark next to an item's name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Badge {
    #[default]
    None,
    Private,
    Fork,
    Archived,
    Shared,
    Starred,
}

/// What the UI may offer for a provider.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Caps {
    pub search: bool,
    pub upload: bool,
    pub make_dir: bool,
    pub rename: bool,
    pub delete: bool,
    /// There is no trash: what is deleted is gone.
    pub for_good: bool,
    /// [`Provider::picture`] works.
    pub pictures: bool,
}

/// An alternative view of the same folder: a branch on GitHub, a folder or label in a mailbox.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub label: String,
    /// Pass to [`Provider::list`].
    pub folder_id: String,
    pub current: bool,
}

/// Receives results in batches, in the order they should first appear.
pub type Sink<'a> = &'a mut dyn FnMut(Vec<Item>);
/// Called with (bytes so far, total if known).
pub type Progress<'a> = &'a mut dyn FnMut(u64, Option<u64>);

/// A connected account. Methods block, may be called from several threads at once, and must
/// return promptly (within about a second) once `cancel` is set.
pub trait Provider: Send + Sync {
    fn caps(&self) -> Caps;

    /// Lists a folder. The root is `""`. Sends a batch per page so the first rows show quickly.
    /// Mail providers list attachments, newest first, not messages.
    fn list(&self, folder_id: &str, cancel: &Cancel, sink: Sink) -> Result<()>;

    /// Asks the service to search everything it holds, not only what has been listed.
    fn search(&self, _query: &str, _cancel: &Cancel, _sink: Sink) -> Result<()> {
        Err(Error::Unsupported)
    }

    /// Branches, mail folders and the like for this folder. Empty when there is nothing to pick.
    fn choices(&self, _folder_id: &str, _cancel: &Cancel) -> Result<Vec<Choice>> {
        Ok(Vec::new())
    }

    /// Writes the file to `dest`. A failed or cancelled download leaves nothing behind.
    fn download(&self, item: &Item, dest: &Path, cancel: &Cancel, progress: Progress) -> Result<()>;

    /// Adds a local file to a folder. Must never replace an existing item silently.
    fn upload(&self, _folder_id: &str, _source: &Path, _cancel: &Cancel, _progress: Progress) -> Result<Item> {
        Err(Error::Unsupported)
    }
    fn make_dir(&self, _folder_id: &str, _name: &str, _cancel: &Cancel) -> Result<Item> {
        Err(Error::Unsupported)
    }
    fn rename(&self, _item: &Item, _new_name: &str, _cancel: &Cancel) -> Result<Item> {
        Err(Error::Unsupported)
    }
    /// Moves an item to the service's own trash. Only deletes for good where [`Caps::for_good`]
    /// says so.
    fn delete(&self, _item: &Item, _cancel: &Cancel) -> Result<()> {
        Err(Error::Unsupported)
    }
    /// The small picture that a phone or camera keeps of a photo or video, usually a JPEG. It takes
    /// a fraction of the time that the file does.
    fn picture(&self, _item: &Item, _cancel: &Cancel) -> Result<Vec<u8>> {
        Err(Error::Unsupported)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    GitHub,
    GoogleDrive,
    Gmail,
    OneDrive,
    Outlook,
    Imap,
    Rclone,
}

impl Service {
    /// Lists attachments and not files that someone put there.
    pub fn is_mail(self) -> bool {
        matches!(self, Service::Gmail | Service::Outlook | Service::Imap)
    }
}

/// A saved connection. This is stored in the settings file, so it never holds a secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    /// Random, and safe to use as a file name. Names the entry in [`SecretStore`].
    pub id: String,
    pub service: Service,
    /// Who it is at the service: an address, a login or a remote's name.
    pub label: String,
    /// What its owner calls it, such as "Work". Empty as long as the label is good enough.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// The OAuth app this account signed in with (Google and Microsoft).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub client_id: String,
    /// IMAP: `host` or `host:port`. Rclone: the remote's name, without the colon.
    /// GitHub: `git` means "ask Git for its sign-in each time", so no copy is stored here.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub host: String,
    /// The person allowed changes (upload, rename, delete). Accounts start out read-only, and
    /// turning this on asks the service for the wider permission in the browser.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub write: bool,
}

impl Account {
    /// What to show for it.
    pub fn title(&self) -> &str {
        if self.name.is_empty() {
            &self.label
        } else {
            &self.name
        }
    }
}

/// Identifies this app to a service. Neither value is a password: they are public in every
/// desktop app. Google issues a "secret" for desktop apps that its own docs call non-secret.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppId {
    pub client_id: String,
    pub client_secret: String,
}

/// Signs an account out. Asks the service to revoke the sign-in where it can, then erases the
/// local copy even if that request failed.
pub fn sign_out(account: &Account, store: &SecretStore, cancel: &Cancel) -> Result<()> {
    let revoked = oauth::revoke(account, store, cancel);
    store.remove(&account.id)?;
    revoked
}

/// The service's own page for reviewing and removing app access.
pub fn manage_access_url(service: Service) -> Option<&'static str> {
    match service {
        Service::GitHub => Some("https://github.com/settings/applications"),
        Service::GoogleDrive | Service::Gmail => Some("https://myaccount.google.com/connections"),
        Service::OneDrive | Service::Outlook => Some("https://account.live.com/consent/Manage"),
        Service::Imap | Service::Rclone => None,
    }
}

/// Opens a saved account. Does no network work itself: errors surface on the first call.
pub fn open(account: &Account, store: &SecretStore) -> Result<Arc<dyn Provider>> {
    match account.service {
        Service::GitHub => github::open(account, store),
        Service::GoogleDrive => gdrive::open(account, store),
        Service::Gmail => gmail::open(account, store),
        Service::OneDrive => onedrive::open(account, store),
        Service::Outlook => outlook::open(account, store),
        Service::Imap => imap::open(account, store),
        Service::Rclone => rclone::open(account, store),
    }
}
