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
    Opened {
        device: String,
    },
    /// (bytes so far, total)
    Sending {
        name: String,
        bytes: u64,
        total: u64,
    },
    Sent {
        name: String,
    },
    Receiving {
        name: String,
        bytes: u64,
        total: u64,
    },
    Received {
        path: PathBuf,
    },
    Failed {
        name: String,
        why: String,
    },
    Expired,
}

/// A running server. Dropping it stops it and breaks off any transfer.
pub struct Server {
    /// `http://192.168.1.20:49231/k7…/`, for the QR code.
    pub url: String,
    state: std::sync::Arc<server::State>,
}

/// A QR code: `size` modules per side, dark ones true, row by row, without the quiet zone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Qr {
    pub size: usize,
    pub dark: Vec<bool>,
}

mod http;
mod net;
mod page;
mod qr;
mod server;
mod zip;
pub use net::addresses;
pub use qr::qr;
#[cfg(test)]
mod tests;
