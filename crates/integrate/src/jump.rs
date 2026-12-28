//! Taskbar and Start menu jump list for Sift.

use std::path::{Path, PathBuf};

use windows::core::{GUID, Interface, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, PROPERTYKEY};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::Common::{IObjectArray, IObjectCollection};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    DestinationList, EnumerableObjectCollection, ICustomDestinationList, IShellLinkW, ShellLink,
};

use crate::{str_to_wide, to_wide, ComGuard};

// System.Title (PKEY_Title) tells Windows what label to display for a ShellLink entry.
const PKEY_TITLE: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xf29f_85e0_4ff9_1068_ab91_0800_2b27_b3d9),
    pid: 2,
};

/// One line of the list: what it is called and what Sift is started with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub title: String,
    pub args: String,
    /// Icon file and index; None uses Sift's own executable icon.
    pub icon: Option<(PathBuf, i32)>,
    pub tip: String,
}

/// Quotes a path for a Windows command line, doubling trailing backslashes (such as `C:\`)
/// so they do not escape the closing quote.
pub fn quoted(path: &Path) -> String {
    let s = path.to_string_lossy();
    let mut out = String::with_capacity(s.len() + 4);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in s.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..backslashes * 2 + 1 {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..backslashes * 2 {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Replaces the list. `tasks` is the fixed part at the bottom, every group in `groups` has a title.
/// Empty groups are left out.
pub fn set(exe: &Path, tasks: &[Entry], groups: &[(String, Vec<Entry>)]) -> Result<(), String> {
    let _com = ComGuard::init()?;
    let list: ICustomDestinationList =
        unsafe { CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER) }
            .map_err(|_| "Could not open the Windows jump list helper.".to_string())?;

    let mut min_slots = 0u32;
    let removed: IObjectArray = unsafe { list.BeginList(&mut min_slots) }
        .map_err(|_| "Could not begin updating the Windows jump list.".to_string())?;

    let res = (|| -> Result<(), String> {
        let skipped = removed_args(&removed);

        for (title, entries) in groups {
            if title.is_empty() {
                continue;
            }
            // Re-adding an item the user removed makes AppendCategory fail with E_ACCESSDENIED.
            let kept: Vec<&Entry> = entries
                .iter()
                .filter(|e| !skipped.iter().any(|r| r.eq_ignore_ascii_case(&e.args)))
                .collect();
            if kept.is_empty() {
                continue;
            }
            let coll = build_collection(exe, &kept)?;
            let arr: IObjectArray = coll
                .cast()
                .map_err(|_| "Could not prepare a jump list group.".to_string())?;
            let wide_title = str_to_wide(title);
            // If Windows refuses one category, leave it out and still commit the rest.
            let _ = unsafe { list.AppendCategory(PCWSTR(wide_title.as_ptr()), &arr) };
        }

        if !tasks.is_empty() {
            let refs: Vec<&Entry> = tasks.iter().collect();
            let coll = build_collection(exe, &refs)?;
            let arr: IObjectArray = coll
                .cast()
                .map_err(|_| "Could not prepare jump list tasks.".to_string())?;
            unsafe { list.AddUserTasks(&arr) }
                .map_err(|_| "Could not add tasks to the Windows jump list.".to_string())?;
        }

        unsafe { list.CommitList() }
            .map_err(|_| "Could not save the Windows jump list.".to_string())?;
        Ok(())
    })();

    if res.is_err() {
        unsafe {
            let _ = list.AbortList();
        }
    }
    res
}

/// Takes the list away again.
pub fn clear() -> Result<(), String> {
    let _com = ComGuard::init()?;
    let list: ICustomDestinationList =
        unsafe { CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER) }
            .map_err(|_| "Could not open the Windows jump list helper.".to_string())?;
    match unsafe { list.DeleteList(PCWSTR::null()) } {
        Ok(()) => Ok(()),
        Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => Ok(()),
        Err(_) => Err("Could not clear the Windows jump list.".to_string()),
    }
}

fn removed_args(removed: &IObjectArray) -> Vec<String> {
    let count = unsafe { removed.GetCount() }.unwrap_or(0);
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        let Ok(link) = (unsafe { removed.GetAt::<IShellLinkW>(i) }) else {
            continue;
        };
        let mut buf = [0u16; 2048];
        if unsafe { link.GetArguments(&mut buf) }.is_ok() {
            let end = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
            out.push(String::from_utf16_lossy(&buf[..end]));
        }
    }
    out
}

fn build_collection(exe: &Path, entries: &[&Entry]) -> Result<IObjectCollection, String> {
    let coll: IObjectCollection =
        unsafe { CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER) }
            .map_err(|_| "Could not create a jump list item collection.".to_string())?;
    for entry in entries {
        let link = make_link(exe, entry)?;
        unsafe { coll.AddObject(&link) }
            .map_err(|_| "Could not add an item to the jump list.".to_string())?;
    }
    Ok(coll)
}

fn make_link(exe: &Path, entry: &Entry) -> Result<IShellLinkW, String> {
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
        .map_err(|_| "Could not create a jump list shortcut item.".to_string())?;
    let wide_exe = to_wide(exe.as_os_str());
    unsafe { link.SetPath(PCWSTR(wide_exe.as_ptr())) }
        .map_err(|_| "Could not set the target path on a jump list item.".to_string())?;

    if !entry.args.is_empty() {
        let wide_args = str_to_wide(&entry.args);
        unsafe { link.SetArguments(PCWSTR(wide_args.as_ptr())) }
            .map_err(|_| "Could not set the arguments on a jump list item.".to_string())?;
    }

    match &entry.icon {
        Some((icon_path, idx)) => {
            let wide_icon = to_wide(icon_path.as_os_str());
            unsafe { link.SetIconLocation(PCWSTR(wide_icon.as_ptr()), *idx) }
                .map_err(|_| "Could not set the icon on a jump list item.".to_string())?;
        }
        None => {
            unsafe { link.SetIconLocation(PCWSTR(wide_exe.as_ptr()), 0) }
                .map_err(|_| "Could not set the default icon on a jump list item.".to_string())?;
        }
    }

    if !entry.tip.is_empty() {
        let wide_tip = str_to_wide(&entry.tip);
        unsafe { link.SetDescription(PCWSTR(wide_tip.as_ptr())) }
            .map_err(|_| "Could not set the tooltip on a jump list item.".to_string())?;
    }

    let store: IPropertyStore = link
        .cast()
        .map_err(|_| "Could not open the property store on a jump list item.".to_string())?;
    let title = PROPVARIANT::from(entry.title.as_str());
    unsafe { store.SetValue(&PKEY_TITLE, &title) }
        .map_err(|_| "Could not set the title on a jump list item.".to_string())?;
    unsafe { store.Commit() }
        .map_err(|_| "Could not commit properties on a jump list item.".to_string())?;

    Ok(link)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoted_handles_drive_roots_spaces_and_special_chars() {
        assert_eq!(quoted(Path::new(r"C:\")), r#""C:\\""#);
        assert_eq!(quoted(Path::new(r"D:\Program Files\My Folder")), r#""D:\Program Files\My Folder""#);
        assert_eq!(quoted(Path::new(r"\\server\share\")), r#""\\server\share\\""#);
        assert_eq!(quoted(Path::new(r"C:\A & B\sub\")), r#""C:\A & B\sub\\""#);
    }

    #[test]
    fn set_and_clear_jump_list_round_trip() {
        let exe = std::env::current_exe().expect("current test exe");
        let tasks = vec![Entry {
            title: "New window".into(),
            args: "--new".into(),
            icon: None,
            tip: "Open a new Sift window".into(),
        }];
        let groups = vec![
            ("Empty".into(), Vec::new()),
            (
                "Pinned".into(),
                vec![
                    Entry {
                        title: "Root & Drive (C:)".into(),
                        args: quoted(Path::new(r"C:\")),
                        icon: Some((exe.clone(), 0)),
                        tip: "Open C drive".into(),
                    },
                    Entry {
                        title: "Program Files".into(),
                        args: quoted(Path::new(r"C:\Program Files")),
                        icon: None,
                        tip: String::new(),
                    },
                ],
            ),
        ];

        // Always clear afterwards so the test executable leaves no jump list behind.
        let set_res = set(&exe, &tasks, &groups);
        let clear_res = clear();
        set_res.expect("set jump list");
        clear_res.expect("clear jump list");
        // Clearing a second time is safe.
        clear().expect("clear already empty jump list");
    }
}
