//! Lists shared folders exposed by a PC on the network.

use std::ffi::c_void;

use windows::core::PWSTR;
use windows::Win32::Foundation::{
    ERROR_INVALID_PARAMETER, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, HANDLE, NO_ERROR,
};
use windows::Win32::NetworkManagement::WNet::{
    WNetCloseEnum, WNetEnumResourceW, WNetOpenEnumW, NETRESOURCEW, RESOURCETYPE_DISK,
    RESOURCEUSAGE_CONTAINER, RESOURCEUSAGE_NONE, RESOURCE_GLOBALNET,
};

use crate::str_to_wide;

const INITIAL_BUF_U64S: usize = 2048;
const MAX_BUF_BYTES: usize = 16 << 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Share {
    pub name: String,
    pub note: String,
}

struct EnumGuard(HANDLE);

impl Drop for EnumGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = WNetCloseEnum(self.0);
            }
        }
    }
}

/// The folders a PC on the network shares, sorted by name, without printers, IPC$ and hidden ones
/// (ending in $). `server` with or without leading backslashes. May take many seconds when the PC
/// doesn't answer: the caller runs it on a thread of its own.
pub fn list(server: &str) -> Result<Vec<Share>, u32> {
    let host = server.trim().trim_matches('\\');
    if host.is_empty() {
        return Err(ERROR_INVALID_PARAMETER.0);
    }
    let remote = format!("\\\\{host}");
    let mut remote_wide = str_to_wide(&remote);

    let root = NETRESOURCEW {
        dwScope: RESOURCE_GLOBALNET,
        dwType: RESOURCETYPE_DISK,
        dwUsage: RESOURCEUSAGE_CONTAINER.0,
        lpRemoteName: PWSTR(remote_wide.as_mut_ptr()),
        ..Default::default()
    };

    let mut handle = HANDLE::default();
    let open_err = unsafe {
        WNetOpenEnumW(
            RESOURCE_GLOBALNET,
            RESOURCETYPE_DISK,
            RESOURCEUSAGE_NONE,
            Some(&root),
            &mut handle,
        )
    };
    if open_err != NO_ERROR {
        return Err(open_err.0);
    }
    let guard = EnumGuard(handle);

    // u64 backing keeps NETRESOURCEW pointer alignment across reallocations.
    let mut buf = vec![0u64; INITIAL_BUF_U64S];
    let mut shares = Vec::new();

    loop {
        let mut count = u32::MAX;
        let mut byte_len = (buf.len() * std::mem::size_of::<u64>()) as u32;
        let err = unsafe {
            WNetEnumResourceW(
                guard.0,
                &mut count,
                buf.as_mut_ptr() as *mut c_void,
                &mut byte_len,
            )
        };

        match err {
            NO_ERROR => {
                let cap = (buf.len() * std::mem::size_of::<u64>()) / std::mem::size_of::<NETRESOURCEW>();
                let items = unsafe {
                    std::slice::from_raw_parts(
                        buf.as_ptr() as *const NETRESOURCEW,
                        (count as usize).min(cap),
                    )
                };
                for item in items {
                    if item.dwType != RESOURCETYPE_DISK {
                        continue;
                    }
                    // Copy strings out before the buffer is reused or dropped.
                    let remote_name = unsafe { read_pwstr(item.lpRemoteName) };
                    let note = unsafe { read_pwstr(item.lpComment) };
                    if let Some(name) = visible_share_name(&remote_name) {
                        shares.push(Share { name, note });
                    }
                }
            }
            ERROR_MORE_DATA => {
                let want_bytes = (byte_len as usize).max(buf.len() * std::mem::size_of::<u64>() * 2);
                if want_bytes > MAX_BUF_BYTES {
                    return Err(ERROR_MORE_DATA.0);
                }
                buf.resize(want_bytes.div_ceil(std::mem::size_of::<u64>()), 0);
            }
            ERROR_NO_MORE_ITEMS => break,
            other => return Err(other.0),
        }
    }

    sort_shares(&mut shares);
    Ok(shares)
}

unsafe fn read_pwstr(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    let wide = unsafe { p.as_wide() };
    String::from_utf16_lossy(wide)
}

fn visible_share_name(remote_name: &str) -> Option<String> {
    let trimmed = remote_name.trim_end_matches('\\');
    let name = trimmed.rsplit('\\').next()?.trim();
    if name.is_empty() || name.ends_with('$') {
        return None;
    }
    Some(name.to_string())
}

fn sort_shares(shares: &mut [Share]) {
    shares.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn filters_hidden_shares_and_sorts_by_name() {
        assert_eq!(visible_share_name(r"\\srv\IPC$"), None);
        assert_eq!(visible_share_name(r"\\srv\ADMIN$"), None);
        assert_eq!(visible_share_name(r"\\srv\C$"), None);
        assert_eq!(visible_share_name(r"\\srv\Hidden$"), None);
        assert_eq!(visible_share_name(r"\\srv\Public"), Some("Public".into()));
        assert_eq!(visible_share_name(r"\\srv\Media\"), Some("Media".into()));

        let mut list = vec![
            Share { name: "zebra".into(), note: String::new() },
            Share { name: "Alpha".into(), note: "first".into() },
            Share { name: "beta".into(), note: String::new() },
        ];
        sort_shares(&mut list);
        let names: Vec<&str> = list.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Alpha", "beta", "zebra"]);
    }

    #[test]
    fn localhost_and_invented_server() {
        let start = Instant::now();
        let res = list("localhost");
        assert!(start.elapsed() < Duration::from_secs(20), "localhost took too long");
        match res {
            Ok(shares) => {
                // Never print share names; only check invariants.
                for s in &shares {
                    assert!(!s.name.is_empty());
                    assert!(!s.name.ends_with('$'));
                }
                let mut sorted = shares.clone();
                sort_shares(&mut sorted);
                assert_eq!(shares, sorted);
            }
            Err(code) => assert_ne!(code, 0),
        }

        // Leading backslashes are accepted too.
        let res_unc = list(r"\\localhost");
        if let Err(code) = res_unc {
            assert_ne!(code, 0);
        }

        // Empty and invented server names return non-zero Windows error codes.
        assert_eq!(list(""), Err(ERROR_INVALID_PARAMETER.0));
        assert_eq!(list(r"\\"), Err(ERROR_INVALID_PARAMETER.0));
        let bad = list("sift-no-such-pc-99999.invalid");
        assert!(matches!(bad, Err(code) if code != 0), "expected error for invented server");
    }
}
