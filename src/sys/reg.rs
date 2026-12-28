//! Small helpers for the registry. Writes only ever go to the current user's own hive.

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::*;

use super::wide::{until_null, Wide};

pub use windows::Win32::System::Registry::{HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

/// A text value. An empty `name` reads the key's default value.
pub fn text(root: HKEY, key: &str, name: &str) -> Option<String> {
    let (k, n) = (Wide::new(key), Wide::new(name));
    let mut buf = [0u16; 1024];
    let mut len = std::mem::size_of_val(&buf) as u32;
    let r = unsafe { RegGetValueW(root, k.ptr(), n.ptr(), RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len)) };
    (r == ERROR_SUCCESS).then(|| until_null(&buf))
}

pub fn number(root: HKEY, key: &str, name: &str) -> Option<u32> {
    let (k, n) = (Wide::new(key), Wide::new(name));
    let (mut v, mut len) = (0u32, 4u32);
    let r = unsafe { RegGetValueW(root, k.ptr(), n.ptr(), RRF_RT_REG_DWORD, None, Some(&mut v as *mut _ as *mut _), Some(&mut len)) };
    (r == ERROR_SUCCESS).then_some(v)
}

pub fn exists(root: HKEY, key: &str) -> bool {
    let mut h = HKEY::default();
    let ok = unsafe { RegOpenKeyExW(root, Wide::new(key).ptr(), None, KEY_READ, &mut h) } == ERROR_SUCCESS;
    if ok {
        let _ = unsafe { RegCloseKey(h) };
    }
    ok
}

/// Names of the keys directly under `key`.
pub fn subkeys(root: HKEY, key: &str) -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let mut h = HKEY::default();
        if RegOpenKeyExW(root, Wide::new(key).ptr(), None, KEY_READ, &mut h) != ERROR_SUCCESS {
            return out;
        }
        for i in 0.. {
            let mut buf = [0u16; 256];
            let mut len = buf.len() as u32;
            if RegEnumKeyExW(h, i, Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None) != ERROR_SUCCESS {
                break;
            }
            out.push(until_null(&buf));
        }
        let _ = RegCloseKey(h);
    }
    out
}

pub fn set_text(key: &str, name: &str, value: &str) -> windows::core::Result<()> {
    let v = Wide::new(value);
    let bytes = (v.as_slice().len() as u32 + 1) * 2;
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, Wide::new(key).ptr(), Wide::new(name).ptr(), REG_SZ.0, Some(v.ptr().0 as *const _), bytes) }.ok()
}

pub fn set_number(key: &str, name: &str, value: u32) -> windows::core::Result<()> {
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, Wide::new(key).ptr(), Wide::new(name).ptr(), REG_DWORD.0, Some(&value as *const _ as *const _), 4) }.ok()
}

pub fn delete_value(key: &str, name: &str) {
    unsafe {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, Wide::new(key).ptr(), Wide::new(name).ptr());
    }
}

/// Deletes a key and everything under it. Refuses short paths, where a typo would do real harm.
pub fn delete_tree(key: &str) {
    if key.matches('\\').count() < 3 {
        return;
    }
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, Wide::new(key).ptr());
    }
}

/// Whether Windows is set to dark mode for apps.
pub fn apps_use_dark() -> bool {
    const KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let (mut v, mut len) = (1u32, 4u32);
    unsafe {
        let _ = RegGetValueW(HKEY_CURRENT_USER, KEY, w!("AppsUseLightTheme"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut _ as *mut _), Some(&mut len));
    }
    v == 0
}
