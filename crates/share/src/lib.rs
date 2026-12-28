//! Sending files to a phone on the same Wi-Fi, and getting files back, without any service in
//! between: a small web server that serves exactly the files someone picked, at an address that
//! can't be guessed, for as long as its window is open.

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::time::Duration;

/// What is offered. Nothing else on this PC can be reached through it.
#[derive(Debug, Clone, Default)]
pub struct Offer {
    /// Files and folders to send. A folder is offered as one ZIP, made while it is downloaded.
    pub files: Vec<PathBuf>,
    /// Lets the phone send files, which land in this folder and never replace anything.
    pub into: Option<PathBuf>,
    /// Stops by itself after this long without a request.
    pub expires: Duration,
}

/// Something that happened, for showing in the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A device opened the page.
    Opened { device: String },
    /// (bytes so far, total)
    Sending { name: String, bytes: u64, total: u64 },
    Sent { name: String },
    Receiving { name: String, bytes: u64, total: u64 },
    Received { path: PathBuf },
    Failed { name: String, why: String },
    Expired,
}

/// A running server. Dropping it stops it and breaks off any transfer.
pub struct Server {
    /// `http://192.168.1.20:49231/k7…/`, for the QR code.
    pub url: String,
}

impl Server {
    /// Starts listening on one address of this PC. `tell` is called from the server's threads.
    pub fn start(_offer: Offer, _on: Ipv4Addr, _tell: impl Fn(Event) + Send + Sync + 'static) -> Result<Server, String> {
        Err("Not available.".into())
    }
}

/// Addresses of this PC that a phone could reach, best guess first: Wi-Fi and Ethernet with a
/// default gateway before virtual adapters such as WSL, Hyper-V and VPNs. With the adapter's name.
pub fn addresses() -> Vec<(Ipv4Addr, String)> {
    Vec::new()
}

/// A QR code: `size` modules per side, dark ones true, row by row, without the quiet zone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Qr {
    pub size: usize,
    pub dark: Vec<bool>,
}

/// Encodes text (byte mode, error correction level M, the smallest version that fits).
/// `None` when it is too long.
pub fn qr(_text: &str) -> Option<Qr> {
    None
}
