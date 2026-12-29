//! How Windows gets to know Sift: Win+E, folders opened by other programs, the right-click
//! menu, starting with Windows, shortcuts, and installing and removing the program.
//!
//! Everything is written for the current user only (`HKEY_CURRENT_USER`), nothing needs an
//! administrator. What a switch replaces is remembered first and put back when it is turned off,
//! and what another program changed since then is left alone.

use std::ffi::{c_void, OsStr, OsString};
use std::fs;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use windows::core::{Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, RPC_E_CHANGED_MODE, S_FALSE, S_OK, WIN32_ERROR,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW,
    RegQueryInfoKeyW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
    KEY_SET_VALUE, KEY_WRITE, REG_DWORD, REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE,
    REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_LocalAppData, FOLDERID_Programs, FOLDERID_RoamingAppData,
    FOLDERID_UserProgramFiles, IShellLinkW, SHChangeNotify, SHGetKnownFolderPath, ShellLink,
    KF_FLAG_CREATE, KNOWN_FOLDER_FLAG, SHCNE_ASSOCCHANGED, SHCNF_IDLIST,
};

pub mod jump;
pub mod shares;
pub mod winkey;

pub type Result<T> = std::result::Result<T, String>;

const WINE_CMD_KEY: &str =
    r"Software\Classes\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow\command";
const DIR_SHELL_KEY: &str = r"Software\Classes\Directory\shell";
const DIR_VERB_KEY: &str = r"Software\Classes\Directory\shell\Sift";
const DIR_VERB_CMD_KEY: &str = r"Software\Classes\Directory\shell\Sift\command";
const DRIVE_SHELL_KEY: &str = r"Software\Classes\Drive\shell";
const DRIVE_VERB_KEY: &str = r"Software\Classes\Drive\shell\Sift";
const DRIVE_VERB_CMD_KEY: &str = r"Software\Classes\Drive\shell\Sift\command";
const BG_VERB_KEY: &str = r"Software\Classes\Directory\Background\shell\Sift";
const BG_VERB_CMD_KEY: &str = r"Software\Classes\Directory\Background\shell\Sift\command";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const STARTUP_APPROVED_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const APP_PATHS_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\App Paths\sift.exe";
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Sift";
const SIFT_KEY: &str = r"Software\Sift";
const BEFORE_KEY: &str = r"Software\Sift\Before";

const SHORTCUT_FILE: &str = "Sift.lnk";
const SHORTCUT_DESCRIPTION: &str = "Files, clouds and archives in one place";
const VERB_LABEL: &str = "Open in Sift";

// System keys under real HKCU that we must never remove even if they appear empty.
const PROTECTED_REAL_KEYS: &[&str] = &[
    r"Software",
    r"Software\Classes",
    r"Software\Microsoft",
    r"Software\Microsoft\Windows",
    r"Software\Microsoft\Windows\CurrentVersion",
    r"Software\Microsoft\Windows\CurrentVersion\Run",
    r"Software\Microsoft\Windows\CurrentVersion\App Paths",
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
    r"Software\Microsoft\Windows\CurrentVersion\Explorer",
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved",
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run",
];

/// Where things go. Tests use folders and a registry key of their own.
#[derive(Clone, Debug)]
pub struct Places {
    pub programs: PathBuf,
    pub start_menu: PathBuf,
    pub desktop: PathBuf,
    pub settings: PathBuf,
    pub data: PathBuf,
    /// Put before every key below HKEY_CURRENT_USER. Empty for real, "Software\\Sift test 1234\\" in tests.
    pub registry: String,
}

impl Places {
    pub fn real() -> Result<Places> {
        let programs = known_folder(
            &FOLDERID_UserProgramFiles,
            KF_FLAG_CREATE,
            "your user Programs folder",
        )?;
        let start_menu = known_folder(
            &FOLDERID_Programs,
            KNOWN_FOLDER_FLAG(0),
            "your Start menu Programs folder",
        )?;
        let desktop = known_folder(
            &FOLDERID_Desktop,
            KNOWN_FOLDER_FLAG(0),
            "your Desktop folder",
        )?;
        let settings = known_folder(
            &FOLDERID_RoamingAppData,
            KNOWN_FOLDER_FLAG(0),
            "your roaming AppData folder",
        )?
        .join("Sift");
        let data = known_folder(
            &FOLDERID_LocalAppData,
            KNOWN_FOLDER_FLAG(0),
            "your local AppData folder",
        )?
        .join("Sift");

        Ok(Places {
            programs,
            start_menu,
            desktop,
            settings,
            data,
            registry: String::new(),
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Way {
    WinE,
    Folders,
    Menu,
    Startup,
    StartMenu,
    Desktop,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct State {
    pub win_e: bool,
    pub folders: bool,
    pub menu: bool,
    pub startup: bool,
    pub start_menu: bool,
    pub desktop: bool,
    /// Keys on the Start menu shortcut as IShellLink has them (low byte key, high byte HOTKEYF_*), 0 for none.
    pub hotkey: u16,
    /// The installed copy, if it is there: programs\Sift\Sift.exe
    pub installed: Option<PathBuf>,
    /// Win+E only gets here while Sift is running, because Windows knows a shorter way to File
    /// Explorer. See [`winkey`].
    #[serde(default)]
    pub direct: bool,
}

pub fn state(p: &Places) -> State {
    let dir_verb_ok = our_verb(p, DIR_VERB_KEY, DIR_VERB_CMD_KEY).unwrap_or(false);
    let drive_verb_ok = our_verb(p, DRIVE_VERB_KEY, DRIVE_VERB_CMD_KEY).unwrap_or(false);
    let bg_verb_ok = our_verb(p, BG_VERB_KEY, BG_VERB_CMD_KEY).unwrap_or(false);
    let dir_hidden = reg_value_exists(p, DIR_VERB_KEY, "ProgrammaticAccessOnly");
    let drive_hidden = reg_value_exists(p, DRIVE_VERB_KEY, "ProgrammaticAccessOnly");
    let dir_default_ours = is_sift_shell_default(p, DIR_SHELL_KEY);
    let drive_default_ours = is_sift_shell_default(p, DRIVE_SHELL_KEY);

    let start_menu_lnk = p.start_menu.join(SHORTCUT_FILE);
    let desktop_lnk = p.desktop.join(SHORTCUT_FILE);
    let keys = read_shortcut_hotkey(&start_menu_lnk).ok();
    let start_menu = keys.is_some();
    let desktop = read_shortcut_hotkey(&desktop_lnk).is_ok();
    let hotkey = keys.unwrap_or(0);

    let installed_exe = installed_exe_path(p);
    let installed = if installed_exe.is_file() {
        Some(installed_exe)
    } else {
        None
    };

    State {
        win_e: is_wine_ours(p),
        folders: dir_verb_ok && drive_verb_ok && dir_default_ours && drive_default_ours,
        menu: dir_verb_ok && drive_verb_ok && bg_verb_ok && !dir_hidden && !drive_hidden,
        startup: is_startup_active(p),
        start_menu,
        desktop,
        hotkey,
        installed,
        direct: winkey::known(p),
    }
}

pub fn turn(p: &Places, way: Way, on: bool, exe: &Path) -> Result<()> {
    match way {
        Way::WinE => {
            set_wine(p, on, exe)?;
            winkey::clear(p);
            notify_shell_assoc(p);
        }
        Way::Folders => {
            set_folders(p, on, exe)?;
            notify_shell_assoc(p);
        }
        Way::Menu => {
            set_menu(p, on, exe)?;
            notify_shell_assoc(p);
        }
        Way::Startup => set_startup(p, on, exe)?,
        Way::StartMenu => set_shortcut(p, &p.start_menu, on, exe)?,
        Way::Desktop => set_shortcut(p, &p.desktop, on, exe)?,
    }
    Ok(())
}

pub fn set_hotkey(p: &Places, keys: u16, exe: &Path) -> Result<()> {
    let lnk_path = p.start_menu.join(SHORTCUT_FILE);
    if lnk_path.is_file() {
        read_shortcut_hotkey(&lnk_path)?;
        update_shortcut_hotkey(&lnk_path, keys)
    } else {
        write_shortcut(&lnk_path, exe, Some(keys))
    }
}

pub fn install(p: &Places, from: &Path, version: &str) -> Result<PathBuf> {
    let install_dir = installed_dir_path(p);
    let target_exe = installed_exe_path(p);

    fs::create_dir_all(&install_dir)
        .map_err(|e| format!("Could not create the Sift install folder: {e}."))?;

    clean_old_update_files(&install_dir);

    if !same_path(from, &target_exe) {
        replace_installed_exe(from, &install_dir, &target_exe)?;
    }

    // Somebody else's shortcut with this name stays. Sift works without its own.
    let shortcut = p.start_menu.join(SHORTCUT_FILE);
    if !shortcut.exists() || read_shortcut_hotkey(&shortcut).is_ok() {
        turn(p, Way::StartMenu, true, &target_exe)?;
    }
    write_install_registry(p, &install_dir, &target_exe, version)?;
    repair(p, &target_exe)?;

    Ok(target_exe)
}

/// Points everything that is switched on at `exe` (after the program was moved or updated).
pub fn repair(p: &Places, exe: &Path) -> Result<()> {
    let st = state(p);
    let mut assoc_changed = false;

    if st.win_e {
        set_wine(p, true, exe)?;
        assoc_changed = true;
    }
    if st.folders {
        set_folders(p, true, exe)?;
        assoc_changed = true;
    }
    if st.menu {
        set_menu(p, true, exe)?;
        assoc_changed = true;
    }
    if st.startup {
        set_startup(p, true, exe)?;
    }
    if st.start_menu {
        set_shortcut(p, &p.start_menu, true, exe)?;
    }
    if st.desktop {
        set_shortcut(p, &p.desktop, true, exe)?;
    }

    if reg_key_exists(p, APP_PATHS_KEY) {
        reg_set_string(p, APP_PATHS_KEY, "", &path_string(exe))?;
    }
    if reg_key_exists(p, UNINSTALL_KEY) {
        update_uninstall_paths(p, exe)?;
    }

    if assoc_changed {
        notify_shell_assoc(p);
    }

    Ok(())
}

/// Takes everything back. With `settings` also deletes `settings` and `data`.
/// The exe itself is deleted a moment after this process has ended.
pub fn remove(p: &Places, settings: bool) -> Result<()> {
    let empty = Path::new("");
    // Turn off Menu and Folders before deleting Software\Sift so backups are restored first.
    set_wine(p, false, empty)?;
    set_menu(p, false, empty)?;
    set_folders(p, false, empty)?;
    set_startup(p, false, empty)?;
    set_shortcut(p, &p.start_menu, false, empty)?;
    set_shortcut(p, &p.desktop, false, empty)?;

    reg_delete_tree_and_prune(p, APP_PATHS_KEY)?;
    reg_delete_tree_and_prune(p, UNINSTALL_KEY)?;
    reg_delete_tree_and_prune(p, SIFT_KEY)?;

    notify_shell_assoc(p);
    let _ = jump::clear();

    if settings {
        remove_sift_user_dir(&p.settings, "settings")?;
        remove_sift_user_dir(&p.data, "data")?;
    }

    let install_dir = installed_dir_path(p);
    if install_dir.exists() {
        spawn_deferred_cleanup(&install_dir)?;
    }

    Ok(())
}

fn installed_dir_path(p: &Places) -> PathBuf {
    p.programs.join("Sift")
}

fn installed_exe_path(p: &Places) -> PathBuf {
    installed_dir_path(p).join("Sift.exe")
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn quoted_exe(exe: &Path) -> String {
    format!("\"{}\"", path_string(exe))
}

fn icon_spec(exe: &Path) -> String {
    format!("\"{}\",0", path_string(exe))
}

fn same_path(a: &Path, b: &Path) -> bool {
    if let (Ok(ca), Ok(cb)) = (fs::canonicalize(a), fs::canonicalize(b)) {
        return os_eq_ignore_ascii_case(ca.as_os_str(), cb.as_os_str());
    }
    let na = normalize_path_for_cmp(a);
    let nb = normalize_path_for_cmp(b);
    na.eq_ignore_ascii_case(&nb)
}

fn normalize_path_for_cmp(path: &Path) -> String {
    path.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_string()
}

fn os_eq_ignore_ascii_case(a: &OsStr, b: &OsStr) -> bool {
    let aw: Vec<u16> = a
        .encode_wide()
        .map(|u| {
            if u < 128 {
                (u as u8).to_ascii_lowercase() as u16
            } else {
                u
            }
        })
        .collect();
    let bw: Vec<u16> = b
        .encode_wide()
        .map(|u| {
            if u < 128 {
                (u as u8).to_ascii_lowercase() as u16
            } else {
                u
            }
        })
        .collect();
    aw == bw
}

pub(crate) fn to_wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

pub(crate) fn str_to_wide(s: &str) -> Vec<u16> {
    to_wide(OsStr::new(s))
}

// --- Known folders & Shell notifications ---

struct CoTaskMemGuard(*mut c_void);

impl Drop for CoTaskMemGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CoTaskMemFree(Some(self.0)) };
        }
    }
}

fn known_folder(
    id: &windows::core::GUID,
    flags: KNOWN_FOLDER_FLAG,
    label: &str,
) -> Result<PathBuf> {
    let raw: PWSTR = unsafe { SHGetKnownFolderPath(id, flags, None) }
        .map_err(|_| format!("Could not look up {label} in Windows."))?;
    let _guard = CoTaskMemGuard(raw.0 as *mut c_void);
    let wide = unsafe { raw.as_wide() };
    Ok(PathBuf::from(OsString::from_wide(wide)))
}

fn notify_shell_assoc(p: &Places) {
    if p.registry.is_empty() {
        unsafe {
            SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
        }
    }
}

// --- Win+E ---

fn is_wine_ours(p: &Places) -> bool {
    let cmd = match reg_get_string(p, WINE_CMD_KEY, "") {
        Ok(Some(v)) if !v.is_empty() => v,
        _ => return false,
    };
    let delegate = match reg_get_string(p, WINE_CMD_KEY, "DelegateExecute") {
        Ok(Some(v)) => v,
        _ => return false,
    };
    if !delegate.is_empty() {
        return false;
    }
    is_our_wine_command(p, &cmd)
}

fn is_our_wine_command(p: &Places, cmd: &str) -> bool {
    if let Ok(Some(recorded)) = reg_get_string(p, BEFORE_KEY, "WinE_Ours") {
        return cmd.eq_ignore_ascii_case(&recorded);
    }
    let trimmed = cmd.trim().trim_matches('"');
    Path::new(trimmed)
        .file_name()
        .is_some_and(|name| os_eq_ignore_ascii_case(name, OsStr::new("Sift.exe")))
}

fn set_wine(p: &Places, on: bool, exe: &Path) -> Result<()> {
    let prev_cmd = reg_get_raw(p, WINE_CMD_KEY, "")?;
    let prev_ours = reg_get_string(p, BEFORE_KEY, "WinE_Ours")?;
    let empty = reg_get_string(p, WINE_CMD_KEY, "DelegateExecute")?.as_deref() == Some("");
    let ours = (empty || prev_ours.is_some()) && reg_get_string(p, WINE_CMD_KEY, "")?.is_some_and(|s| is_our_wine_command(p, &s));
    // The command may already be back after an interrupted restore.
    let restoring = prev_ours.is_some() && prev_cmd == reg_get_raw(p, BEFORE_KEY, "WinE_Command_Value")?;
    if on {
        let cmd_val = quoted_exe(exe);
        let prev_del = reg_get_raw(p, WINE_CMD_KEY, "DelegateExecute")?;

        if !ours {
            save_backup(p, "WinE_Command", prev_cmd.as_ref())?;
        }
        if !(empty && (ours || restoring)) {
            save_backup(p, "WinE_Delegate", prev_del.as_ref())?;
        }

        let write_res = (|| -> Result<()> {
            reg_set_string(p, BEFORE_KEY, "WinE_Ours", &cmd_val)?;
            reg_set_string(p, WINE_CMD_KEY, "", &cmd_val)?;
            // An empty DelegateExecute value overrides the system CLSID handler for Win+E.
            reg_set_string(p, WINE_CMD_KEY, "DelegateExecute", "")?;
            Ok(())
        })();

        if let Err(err) = write_res {
            let _ = restore_raw_value(p, WINE_CMD_KEY, "", prev_cmd.as_ref());
            let _ = restore_raw_value(p, WINE_CMD_KEY, "DelegateExecute", prev_del.as_ref());
            if let Some(old_ours) = prev_ours {
                let _ = reg_set_string(p, BEFORE_KEY, "WinE_Ours", &old_ours);
            } else {
                let _ = clear_backup(p, "WinE_Command");
                let _ = clear_backup(p, "WinE_Delegate");
                let _ = reg_delete_value_and_prune(p, BEFORE_KEY, "WinE_Ours");
            }
            prune_empty_keys(p, WINE_CMD_KEY);
            return Err(err);
        }
        Ok(())
    } else {
        if ours {
            restore_backup_to(p, "WinE_Command", WINE_CMD_KEY, "")?;
        }
        if empty && (ours || restoring) {
            restore_backup_to(p, "WinE_Delegate", WINE_CMD_KEY, "DelegateExecute")?;
        }
        prune_empty_keys(p, WINE_CMD_KEY);
        clear_backup(p, "WinE_Command")?;
        clear_backup(p, "WinE_Delegate")?;
        reg_delete_value_and_prune(p, BEFORE_KEY, "WinE_Ours")?;
        Ok(())
    }
}

// --- Folders & Right-click Menu ---

fn is_sift_shell_default(p: &Places, shell_key: &str) -> bool {
    matches!(
        reg_get_string(p, shell_key, ""),
        Ok(Some(v)) if v.eq_ignore_ascii_case("Sift")
    )
}

/// Whether an entry is ours, and complete.
fn our_verb(p: &Places, key: &str, command: &str) -> Result<bool> {
    Ok(verb_exes(p, key, command)?.is_some_and(|(icon, run)| icon.is_some() && icon == run))
}

/// The programs that an entry of ours names for its icon and to be started. They differ, or one is
/// missing, when the computer was turned off while it was written. Nothing if the entry isn't ours.
#[allow(clippy::type_complexity)]
fn verb_exes(p: &Places, key: &str, command: &str) -> Result<Option<(Option<String>, Option<String>)>> {
    if reg_get_string(p, key, "")?.as_deref() != Some(VERB_LABEL) {
        return Ok(None);
    }
    let end = if key == BG_VERB_KEY { " \"%V\"" } else { " \"%1\"" };
    let mut found = [None, None];
    for (found, (key, name, end)) in found.iter_mut().zip([(key, "Icon", ",0"), (command, "", end)]) {
        if reg_get_raw(p, key, name)?.is_some() {
            let text = reg_get_string(p, key, name)?.unwrap_or_default();
            let Some(exe) = text.strip_suffix(end).filter(|s| s.len() > 2 && s.starts_with('"') && s.ends_with('"')) else { return Ok(None) };
            *found = Some(exe.to_string());
        }
    }
    let [icon, run] = found;
    Ok(Some((icon, run)))
}

fn remove_verb(p: &Places, key: &str, command: &str) -> Result<()> {
    if verb_exes(p, key, command)?.is_some() {
        reg_delete_value_and_prune(p, command, "")?;
        reg_delete_value(p, key, "Icon")?;
        reg_delete_value(p, key, "")?;
        if reg_get_string(p, key, "ProgrammaticAccessOnly")?.as_deref() == Some("") {
            reg_delete_value(p, key, "ProgrammaticAccessOnly")?;
        }
        prune_empty_keys(p, key);
    }
    Ok(())
}

fn check_verbs(p: &Places, background: bool) -> Result<()> {
    for (key, command) in [(DIR_VERB_KEY, DIR_VERB_CMD_KEY), (DRIVE_VERB_KEY, DRIVE_VERB_CMD_KEY), (BG_VERB_KEY, BG_VERB_CMD_KEY)] {
        if !background && key == BG_VERB_KEY {
            continue;
        }
        if verb_exes(p, key, command)?.is_none() && (reg_get_raw(p, command, "")?.is_some()
            || reg_get_raw(p, key, "")?.is_some() || reg_get_raw(p, key, "Icon")?.is_some()
            || reg_get_raw(p, key, "ProgrammaticAccessOnly")?.is_some())
        {
            return Err("Another program is using the Sift menu entry.".into());
        }
    }
    Ok(())
}

fn write_verb(p: &Places, verb_key: &str, cmd_key: &str, exe: &Path, arg: &str, hidden: bool) -> Result<()> {
    let cmd = format!("{} \"{}\"", quoted_exe(exe), arg);
    reg_set_string(p, verb_key, "", VERB_LABEL)?;
    reg_set_string(p, verb_key, "Icon", &icon_spec(exe))?;
    if hidden {
        // ProgrammaticAccessOnly keeps the verb callable as default while hiding it from the menu.
        reg_set_string(p, verb_key, "ProgrammaticAccessOnly", "")?;
    } else {
        reg_delete_value(p, verb_key, "ProgrammaticAccessOnly")?;
    }
    reg_set_string(p, cmd_key, "", &cmd)?;
    Ok(())
}

fn set_folders(p: &Places, on: bool, exe: &Path) -> Result<()> {
    if on {
        check_verbs(p, false)?;
        let menu_on = state(p).menu;
        let hidden = !menu_on;

        let dir_already_ours = is_sift_shell_default(p, DIR_SHELL_KEY);
        let drive_already_ours = is_sift_shell_default(p, DRIVE_SHELL_KEY);
        let prev_dir_def = reg_get_raw(p, DIR_SHELL_KEY, "")?;
        let prev_drive_def = reg_get_raw(p, DRIVE_SHELL_KEY, "")?;
        let had_dir_verb = reg_key_exists(p, DIR_VERB_KEY);
        let had_drive_verb = reg_key_exists(p, DRIVE_VERB_KEY);

        if !dir_already_ours {
            save_backup(p, "DirShell", prev_dir_def.as_ref())?;
        }
        if !drive_already_ours {
            save_backup(p, "DriveShell", prev_drive_def.as_ref())?;
        }

        let write_res = (|| -> Result<()> {
            write_verb(p, DIR_VERB_KEY, DIR_VERB_CMD_KEY, exe, "%1", hidden)?;
            write_verb(p, DRIVE_VERB_KEY, DRIVE_VERB_CMD_KEY, exe, "%1", hidden)?;
            reg_set_string(p, DIR_SHELL_KEY, "", "Sift")?;
            reg_set_string(p, DRIVE_SHELL_KEY, "", "Sift")?;
            Ok(())
        })();

        if let Err(err) = write_res {
            let _ = restore_raw_value(p, DIR_SHELL_KEY, "", prev_dir_def.as_ref());
            let _ = restore_raw_value(p, DRIVE_SHELL_KEY, "", prev_drive_def.as_ref());
            if !had_dir_verb {
                let _ = reg_delete_tree_and_prune(p, DIR_VERB_KEY);
            }
            if !had_drive_verb {
                let _ = reg_delete_tree_and_prune(p, DRIVE_VERB_KEY);
            }
            if !dir_already_ours {
                let _ = clear_backup(p, "DirShell");
            }
            if !drive_already_ours {
                let _ = clear_backup(p, "DriveShell");
            }
            prune_empty_keys(p, DIR_SHELL_KEY);
            prune_empty_keys(p, DRIVE_SHELL_KEY);
            return Err(err);
        }
        Ok(())
    } else {
        let menu_on = state(p).menu;

        if is_sift_shell_default(p, DIR_SHELL_KEY) {
            restore_backup_to(p, "DirShell", DIR_SHELL_KEY, "")?;
        }
        if is_sift_shell_default(p, DRIVE_SHELL_KEY) {
            restore_backup_to(p, "DriveShell", DRIVE_SHELL_KEY, "")?;
        }
        clear_backup(p, "DirShell")?;
        clear_backup(p, "DriveShell")?;

        if !menu_on {
            remove_verb(p, DIR_VERB_KEY, DIR_VERB_CMD_KEY)?;
            remove_verb(p, DRIVE_VERB_KEY, DRIVE_VERB_CMD_KEY)?;
        }
        prune_empty_keys(p, DIR_SHELL_KEY);
        prune_empty_keys(p, DRIVE_SHELL_KEY);
        Ok(())
    }
}

fn set_menu(p: &Places, on: bool, exe: &Path) -> Result<()> {
    if on {
        check_verbs(p, true)?;
        let had_dir_verb = reg_key_exists(p, DIR_VERB_KEY);
        let had_drive_verb = reg_key_exists(p, DRIVE_VERB_KEY);
        let had_bg_verb = reg_key_exists(p, BG_VERB_KEY);
        let dir_was_hidden = reg_value_exists(p, DIR_VERB_KEY, "ProgrammaticAccessOnly");
        let drive_was_hidden = reg_value_exists(p, DRIVE_VERB_KEY, "ProgrammaticAccessOnly");

        let write_res = (|| -> Result<()> {
            write_verb(p, DIR_VERB_KEY, DIR_VERB_CMD_KEY, exe, "%1", false)?;
            write_verb(p, DRIVE_VERB_KEY, DRIVE_VERB_CMD_KEY, exe, "%1", false)?;
            write_verb(p, BG_VERB_KEY, BG_VERB_CMD_KEY, exe, "%V", false)?;
            Ok(())
        })();

        if let Err(err) = write_res {
            if !had_dir_verb {
                let _ = reg_delete_tree_and_prune(p, DIR_VERB_KEY);
            } else if dir_was_hidden {
                let _ = reg_set_string(p, DIR_VERB_KEY, "ProgrammaticAccessOnly", "");
            }
            if !had_drive_verb {
                let _ = reg_delete_tree_and_prune(p, DRIVE_VERB_KEY);
            } else if drive_was_hidden {
                let _ = reg_set_string(p, DRIVE_VERB_KEY, "ProgrammaticAccessOnly", "");
            }
            if !had_bg_verb {
                let _ = reg_delete_tree_and_prune(p, BG_VERB_KEY);
            }
            return Err(err);
        }
        Ok(())
    } else {
        remove_verb(p, BG_VERB_KEY, BG_VERB_CMD_KEY)?;

        if is_sift_shell_default(p, DIR_SHELL_KEY) {
            if our_verb(p, DIR_VERB_KEY, DIR_VERB_CMD_KEY)? {
                reg_set_string(p, DIR_VERB_KEY, "ProgrammaticAccessOnly", "")?;
            }
        } else {
            remove_verb(p, DIR_VERB_KEY, DIR_VERB_CMD_KEY)?;
        }

        if is_sift_shell_default(p, DRIVE_SHELL_KEY) {
            if our_verb(p, DRIVE_VERB_KEY, DRIVE_VERB_CMD_KEY)? {
                reg_set_string(p, DRIVE_VERB_KEY, "ProgrammaticAccessOnly", "")?;
            }
        } else {
            remove_verb(p, DRIVE_VERB_KEY, DRIVE_VERB_CMD_KEY)?;
        }
        Ok(())
    }
}

// --- Startup ---

fn startup_ours(p: &Places) -> Result<bool> {
    let Some(cmd) = reg_get_string(p, RUN_KEY, "Sift")? else { return Ok(false) };
    if let Some(ours) = reg_get_string(p, BEFORE_KEY, "Startup_Ours")? {
        return Ok(cmd.eq_ignore_ascii_case(&ours));
    }
    // Older versions did not record their command.
    Ok(cmd.strip_prefix('"').and_then(|s| s.strip_suffix("\" --background"))
        .and_then(|s| Path::new(s).file_name())
        .is_some_and(|name| os_eq_ignore_ascii_case(name, OsStr::new("Sift.exe"))))
}

fn is_startup_active(p: &Places) -> bool {
    if !startup_ours(p).unwrap_or(false) {
        return false;
    }
    if let Ok(Some(raw)) = reg_get_raw(p, STARTUP_APPROVED_KEY, "Sift") {
        // Windows stores an odd first byte (such as 0x03) when the user disables the entry.
        if raw.bytes.first().is_some_and(|b| b & 1 == 1) {
            return false;
        }
    }
    true
}

fn set_startup(p: &Places, on: bool, exe: &Path) -> Result<()> {
    let ours = startup_ours(p)?;
    if !on {
        if ours {
            restore_backup_to(p, "StartupApproval", STARTUP_APPROVED_KEY, "Sift")?;
            prune_empty_keys(p, STARTUP_APPROVED_KEY);
            restore_backup_to(p, "StartupRun", RUN_KEY, "Sift")?;
            prune_empty_keys(p, RUN_KEY);
        }
        clear_backup(p, "StartupRun")?;
        clear_backup(p, "StartupApproval")?;
        return reg_delete_value_and_prune(p, BEFORE_KEY, "Startup_Ours");
    }

    let prev_run = reg_get_raw(p, RUN_KEY, "Sift")?;
    let prev_ours = reg_get_raw(p, BEFORE_KEY, "Startup_Ours")?;
    let val = format!("{} --background", quoted_exe(exe));
    let write = (|| {
        if !ours {
            let approval = reg_get_raw(p, STARTUP_APPROVED_KEY, "Sift")?;
            save_backup(p, "StartupRun", prev_run.as_ref())?;
            save_backup(p, "StartupApproval", approval.as_ref())?;
        }
        reg_set_string(p, BEFORE_KEY, "Startup_Ours", &val)?;
        reg_set_string(p, RUN_KEY, "Sift", &val)?;
        reg_delete_value_and_prune(p, STARTUP_APPROVED_KEY, "Sift")
    })();
    if write.is_err() {
        let _ = restore_raw_value(p, RUN_KEY, "Sift", prev_run.as_ref());
        prune_empty_keys(p, RUN_KEY);
        let _ = restore_raw_value(p, BEFORE_KEY, "Startup_Ours", prev_ours.as_ref());
        if !ours {
            let _ = clear_backup(p, "StartupRun");
            let _ = clear_backup(p, "StartupApproval");
        }
        prune_empty_keys(p, BEFORE_KEY);
    }
    write
}

// --- Shortcuts (COM IShellLinkW + IPersistFile) ---

pub(crate) struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    pub(crate) fn init() -> Result<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr == S_OK || hr == S_FALSE {
            // Both S_OK and S_FALSE increment the thread COM count and must be balanced.
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            // Thread already initialized COM in another apartment; ShellLink still works without uninit.
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err("Could not initialize Windows COM to manage shortcuts.".to_string())
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

fn set_shortcut(p: &Places, folder: &Path, on: bool, exe: &Path) -> Result<()> {
    let _ = p;
    let lnk_path = folder.join(SHORTCUT_FILE);
    if on {
        let existing_hotkey = if lnk_path.is_file() {
            Some(read_shortcut_hotkey(&lnk_path)?)
        } else {
            None
        };
        write_shortcut(&lnk_path, exe, existing_hotkey)
    } else if read_shortcut_hotkey(&lnk_path).is_err() {
        Ok(())
    } else {
        match fs::remove_file(&lnk_path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("Could not remove shortcut {}: {e}.", lnk_path.display())),
        }
    }
}

fn read_shortcut_hotkey(lnk_path: &Path) -> Result<u16> {
    if !lnk_path.is_file() {
        return Err("The shortcut is missing.".into());
    }
    let _com = ComGuard::init()?;
    let link: IShellLinkW =
        unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
            .map_err(|_| "Could not open the Windows shortcut helper.".to_string())?;
    let persist: IPersistFile = link
        .cast()
        .map_err(|_| "Could not access the shortcut file interface.".to_string())?;
    let wide_lnk = to_wide(lnk_path.as_os_str());
    unsafe { persist.Load(PCWSTR(wide_lnk.as_ptr()), STGM_READ) }
        .map_err(|_| format!("Could not read shortcut {}.", lnk_path.display()))?;
    let mut description = [0u16; 256];
    if unsafe { link.GetDescription(&mut description) }.is_err()
        || !description.starts_with(&str_to_wide(SHORTCUT_DESCRIPTION))
    {
        return Err(format!("Another shortcut already exists at {}.", lnk_path.display()));
    }
    unsafe { link.GetHotkey() }
        .map_err(|_| format!("Could not read the hotkey from {}.", lnk_path.display()))
}

fn write_shortcut(lnk_path: &Path, exe: &Path, hotkey: Option<u16>) -> Result<()> {
    if let Some(parent) = lnk_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create shortcut folder {}: {e}.", parent.display()))?;
    }

    let _com = ComGuard::init()?;
    let link: IShellLinkW =
        unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
            .map_err(|_| "Could not open the Windows shortcut helper.".to_string())?;
    let wide_exe = to_wide(exe.as_os_str());
    let wide_desc = str_to_wide(SHORTCUT_DESCRIPTION);
    let wide_lnk = to_wide(lnk_path.as_os_str());

    unsafe { link.SetPath(PCWSTR(wide_exe.as_ptr())) }
        .map_err(|_| "Could not set the target path on the Sift shortcut.".to_string())?;
    unsafe { link.SetIconLocation(PCWSTR(wide_exe.as_ptr()), 0) }
        .map_err(|_| "Could not set the icon on the Sift shortcut.".to_string())?;
    unsafe { link.SetDescription(PCWSTR(wide_desc.as_ptr())) }
        .map_err(|_| "Could not set the description on the Sift shortcut.".to_string())?;
    if let Some(keys) = hotkey {
        unsafe { link.SetHotkey(keys) }
            .map_err(|_| "Could not set the hotkey on the Sift shortcut.".to_string())?;
    }

    let persist: IPersistFile = link
        .cast()
        .map_err(|_| "Could not access the shortcut file interface.".to_string())?;
    unsafe { persist.Save(PCWSTR(wide_lnk.as_ptr()), true) }
        .map_err(|_| format!("Could not save shortcut {}.", lnk_path.display()))?;
    Ok(())
}

fn update_shortcut_hotkey(lnk_path: &Path, keys: u16) -> Result<()> {
    let _com = ComGuard::init()?;
    let link: IShellLinkW =
        unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
            .map_err(|_| "Could not open the Windows shortcut helper.".to_string())?;
    let persist: IPersistFile = link
        .cast()
        .map_err(|_| "Could not access the shortcut file interface.".to_string())?;
    let wide_lnk = to_wide(lnk_path.as_os_str());

    // Loading the existing shortcut preserves its target, icon, working directory and description.
    unsafe { persist.Load(PCWSTR(wide_lnk.as_ptr()), STGM_READ) }
        .map_err(|_| format!("Could not load shortcut {}.", lnk_path.display()))?;
    unsafe { link.SetHotkey(keys) }
        .map_err(|_| "Could not set the hotkey on the Sift shortcut.".to_string())?;
    unsafe { persist.Save(PCWSTR(wide_lnk.as_ptr()), true) }
        .map_err(|_| format!("Could not save shortcut {}.", lnk_path.display()))?;
    Ok(())
}

// --- Install & Remove helpers ---

fn clean_old_update_files(install_dir: &Path) -> String {
    let mut busy = String::new();
    let entries = match fs::read_dir(install_dir) {
        Ok(it) => it,
        Err(_) => return busy,
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let Some(digits) = name.strip_prefix("sift.old").and_then(|s| s.strip_suffix(".exe")) else { continue };
        let Ok(n @ 1..=10_000) = digits.parse::<u32>() else { continue };
        if digits == n.to_string() && entry.file_type().is_ok_and(|t| t.is_file()) && fs::remove_file(entry.path()).is_err() {
            // Only names made by next_old_exe_path can go into the cleanup command.
            busy.push_str(&format!(" Sift.old{n}.exe"));
        }
    }
    busy
}

fn replace_installed_exe(from: &Path, install_dir: &Path, target_exe: &Path) -> Result<()> {
    let temp_exe = install_dir.join(format!("Sift.new.{}.tmp", std::process::id()));
    let _ = fs::remove_file(&temp_exe);
    fs::copy(from, &temp_exe)
        .map_err(|e| format!("Could not copy Sift into the install folder: {e}."))?;

    if !target_exe.exists() {
        if let Err(e) = fs::rename(&temp_exe, target_exe) {
            let _ = fs::remove_file(&temp_exe);
            return Err(format!("Could not move Sift into place: {e}."));
        }
        return Ok(());
    }

    // A running executable cannot be overwritten on Windows, but it can be renamed aside.
    let backup_exe = next_old_exe_path(install_dir)?;
    if let Err(e) = fs::rename(target_exe, &backup_exe) {
        let _ = fs::remove_file(&temp_exe);
        return Err(format!("Could not move the previous Sift executable aside: {e}."));
    }

    if let Err(e) = fs::rename(&temp_exe, target_exe) {
        let _ = fs::rename(&backup_exe, target_exe);
        let _ = fs::remove_file(&temp_exe);
        return Err(format!("Could not replace the Sift executable: {e}."));
    }

    // Delete immediately if not running; if it is still running, the next update or remove cleans it up.
    let _ = fs::remove_file(&backup_exe);
    Ok(())
}

fn next_old_exe_path(install_dir: &Path) -> Result<PathBuf> {
    for n in 1u32..=10_000 {
        let candidate = install_dir.join(format!("Sift.old{n}.exe"));
        if !candidate.exists() || fs::remove_file(&candidate).is_ok() {
            return Ok(candidate);
        }
    }
    Err("Too many old Sift executable copies are still running in the install folder.".to_string())
}

fn write_install_registry(
    p: &Places,
    install_dir: &Path,
    target_exe: &Path,
    version: &str,
) -> Result<()> {
    reg_set_string(p, APP_PATHS_KEY, "", &path_string(target_exe))?;
    reg_set_string(p, UNINSTALL_KEY, "DisplayName", "Sift")?;
    reg_set_string(p, UNINSTALL_KEY, "DisplayVersion", version)?;
    reg_set_string(p, UNINSTALL_KEY, "DisplayIcon", &icon_spec(target_exe))?;
    reg_set_string(p, UNINSTALL_KEY, "InstallLocation", &path_string(install_dir))?;
    reg_set_string(
        p,
        UNINSTALL_KEY,
        "UninstallString",
        &format!("{} --uninstall", quoted_exe(target_exe)),
    )?;
    reg_set_dword(p, UNINSTALL_KEY, "NoModify", 1)?;
    reg_set_dword(p, UNINSTALL_KEY, "NoRepair", 1)?;
    reg_set_dword(p, UNINSTALL_KEY, "EstimatedSize", estimated_size_kb(target_exe))?;
    Ok(())
}

fn update_uninstall_paths(p: &Places, exe: &Path) -> Result<()> {
    reg_set_string(p, UNINSTALL_KEY, "DisplayIcon", &icon_spec(exe))?;
    if let Some(dir) = exe.parent() {
        reg_set_string(p, UNINSTALL_KEY, "InstallLocation", &path_string(dir))?;
    }
    reg_set_string(
        p,
        UNINSTALL_KEY,
        "UninstallString",
        &format!("{} --uninstall", quoted_exe(exe)),
    )?;
    if exe.is_file() {
        reg_set_dword(p, UNINSTALL_KEY, "EstimatedSize", estimated_size_kb(exe))?;
    }
    Ok(())
}

fn estimated_size_kb(exe: &Path) -> u32 {
    let bytes = fs::metadata(exe).map(|m| m.len()).unwrap_or(0);
    bytes.div_ceil(1024).max(1).min(u32::MAX as u64) as u32
}

fn safe_sift_dir(path: &Path) -> bool {
    let mut count = 0usize;
    let mut last_normal: Option<&OsStr> = None;
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return false;
        }
        count += 1;
        last_normal = match comp {
            Component::Normal(name) => Some(name),
            _ => None,
        };
    }
    count >= 4 && last_normal == Some(OsStr::new("Sift"))
}

fn remove_sift_user_dir(path: &Path, label: &str) -> Result<()> {
    if !safe_sift_dir(path) {
        return Ok(());
    }
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Could not remove the Sift {label} folder: {e}.")),
    }
}

fn spawn_deferred_cleanup(install_dir: &Path) -> Result<()> {
    // Pass the folder through an environment variable with delayed expansion so characters
    // like &, %, ^ and spaces in the path can never be interpreted as shell syntax.
    // raw_arg avoids Rust's C-runtime \" escaping, which cmd.exe /c does not unescape.
    // The wait comes first in each round: everything after an `if` on the same line belongs to
    // that `if`, so a wait at the end would be skipped as long as the program still runs.
    const SCRIPT: &str = concat!(
        r#""for /l %i in (1,1,60) do ("#,
        r#""!SystemRoot!\System32\ping.exe" -n 2 127.0.0.1 >nul & "#,
        r#"set "busy=" & for %j in (Sift.exe{old}) do ("#,
        r#"if not exist "!SIFT_REMOVE_DIR!\%j\" ("#,
        r#"del /f /q "!SIFT_REMOVE_DIR!\%j" >nul 2>&1 & "#,
        r#"if exist "!SIFT_REMOVE_DIR!\%j" set "busy=1")) & "#,
        r#"if not defined busy (rd "!SIFT_REMOVE_DIR!" >nul 2>&1 & exit))""#,
    );

    let comspec = std::env::var_os("COMSPEC").unwrap_or_else(|| OsString::from("cmd.exe"));
    // Run from temp so cmd.exe itself never holds a handle on install_dir when rd executes.
    Command::new(comspec)
        .args(["/d", "/v:on", "/c"])
        .raw_arg(SCRIPT.replace("{old}", &clean_old_update_files(install_dir)))
        .env("SIFT_REMOVE_DIR", install_dir)
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags((CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP).0)
        .spawn()
        .map_err(|e| format!("Could not start the cleanup process for the Sift folder: {e}."))?;
    Ok(())
}

// --- Backup helpers under Software\Sift\Before ---

fn save_backup(p: &Places, tag: &str, existing: Option<&RawRegValue>) -> Result<()> {
    let existed_name = format!("{tag}_Existed");
    let value_name = format!("{tag}_Value");
    match existing {
        Some(raw) => {
            reg_set_dword(p, BEFORE_KEY, &existed_name, 1)?;
            reg_set_raw(p, BEFORE_KEY, &value_name, raw)?;
        }
        None => {
            reg_set_dword(p, BEFORE_KEY, &existed_name, 0)?;
            reg_delete_value(p, BEFORE_KEY, &value_name)?;
        }
    }
    Ok(())
}

fn restore_backup_to(p: &Places, tag: &str, dest_key: &str, dest_value: &str) -> Result<()> {
    let existed_name = format!("{tag}_Existed");
    let value_name = format!("{tag}_Value");
    let existed = reg_get_dword(p, BEFORE_KEY, &existed_name)?;
    if existed == Some(1) {
        if let Some(raw) = reg_get_raw(p, BEFORE_KEY, &value_name)? {
            return reg_set_raw(p, dest_key, dest_value, &raw);
        }
    }
    reg_delete_value(p, dest_key, dest_value)
}

fn clear_backup(p: &Places, tag: &str) -> Result<()> {
    reg_delete_value_and_prune(p, BEFORE_KEY, &format!("{tag}_Existed"))?;
    reg_delete_value_and_prune(p, BEFORE_KEY, &format!("{tag}_Value"))?;
    Ok(())
}

fn restore_raw_value(p: &Places, rel_key: &str, name: &str, raw: Option<&RawRegValue>) -> Result<()> {
    match raw {
        Some(v) => reg_set_raw(p, rel_key, name, v),
        None => reg_delete_value(p, rel_key, name),
    }
}

// --- Registry primitives (HKCU only) ---

#[derive(Clone, Debug, PartialEq, Eq)]
struct RawRegValue {
    kind: u32,
    bytes: Vec<u8>,
}

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

fn full_key(p: &Places, rel: &str) -> String {
    let prefix = p.registry.trim_end_matches('\\');
    let rel = rel.trim_start_matches('\\');
    if prefix.is_empty() {
        rel.to_string()
    } else if rel.is_empty() {
        prefix.to_string()
    } else {
        format!("{prefix}\\{rel}")
    }
}

fn is_protected_key(p: &Places, rel: &str) -> bool {
    let rel = rel.trim_matches('\\');
    if rel.is_empty() {
        return true;
    }
    if p.registry.is_empty() {
        PROTECTED_REAL_KEYS
            .iter()
            .any(|k| k.eq_ignore_ascii_case(rel))
    } else {
        false
    }
}

fn reg_open(full: &str, access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> Result<Option<RegKeyGuard>> {
    let wide = str_to_wide(full);
    let mut handle = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(wide.as_ptr()),
            None,
            access,
            &mut handle,
        )
    };
    if status == ERROR_SUCCESS {
        Ok(Some(RegKeyGuard(handle)))
    } else if status == ERROR_FILE_NOT_FOUND {
        Ok(None)
    } else {
        Err(reg_error_message("open", full, status))
    }
}

fn reg_create(full: &str) -> Result<RegKeyGuard> {
    let wide = str_to_wide(full);
    let mut handle = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(wide.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut handle,
            None,
        )
    };
    if status == ERROR_SUCCESS {
        Ok(RegKeyGuard(handle))
    } else {
        Err(reg_error_message("create", full, status))
    }
}

fn reg_key_exists(p: &Places, rel: &str) -> bool {
    matches!(reg_open(&full_key(p, rel), KEY_READ), Ok(Some(_)))
}

fn reg_value_exists(p: &Places, rel: &str, name: &str) -> bool {
    matches!(reg_get_raw(p, rel, name), Ok(Some(_)))
}

fn reg_get_raw(p: &Places, rel: &str, name: &str) -> Result<Option<RawRegValue>> {
    let full = full_key(p, rel);
    let Some(key) = reg_open(&full, KEY_READ)? else {
        return Ok(None);
    };
    let wide_name = str_to_wide(name);
    let mut kind = REG_VALUE_TYPE(0);
    let mut len = 0u32;
    let status = unsafe {
        RegQueryValueExW(
            key.0,
            PCWSTR(wide_name.as_ptr()),
            None,
            Some(&mut kind),
            None,
            Some(&mut len),
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if status != ERROR_SUCCESS {
        return Err(reg_error_message("read", &full, status));
    }

    let mut bytes = vec![0u8; len as usize];
    if len > 0 {
        let status = unsafe {
            RegQueryValueExW(
                key.0,
                PCWSTR(wide_name.as_ptr()),
                None,
                Some(&mut kind),
                Some(bytes.as_mut_ptr()),
                Some(&mut len),
            )
        };
        if status != ERROR_SUCCESS {
            return Err(reg_error_message("read", &full, status));
        }
        bytes.truncate(len as usize);
    }
    Ok(Some(RawRegValue {
        kind: kind.0,
        bytes,
    }))
}

fn reg_get_string(p: &Places, rel: &str, name: &str) -> Result<Option<String>> {
    let Some(raw) = reg_get_raw(p, rel, name)? else {
        return Ok(None);
    };
    if raw.kind != REG_SZ.0 && raw.kind != REG_EXPAND_SZ.0 {
        return Ok(None);
    }
    let mut units: Vec<u16> = raw
        .bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    while units.last() == Some(&0) {
        units.pop();
    }
    Ok(Some(String::from_utf16_lossy(&units)))
}

fn reg_get_dword(p: &Places, rel: &str, name: &str) -> Result<Option<u32>> {
    let Some(raw) = reg_get_raw(p, rel, name)? else {
        return Ok(None);
    };
    if raw.kind != REG_DWORD.0 || raw.bytes.len() != 4 {
        return Ok(None);
    }
    Ok(Some(u32::from_le_bytes([
        raw.bytes[0],
        raw.bytes[1],
        raw.bytes[2],
        raw.bytes[3],
    ])))
}

fn reg_set_raw(p: &Places, rel: &str, name: &str, raw: &RawRegValue) -> Result<()> {
    let full = full_key(p, rel);
    let key = reg_create(&full)?;
    let wide_name = str_to_wide(name);
    let status = unsafe {
        RegSetValueExW(
            key.0,
            PCWSTR(wide_name.as_ptr()),
            None,
            REG_VALUE_TYPE(raw.kind),
            Some(&raw.bytes),
        )
    };
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(reg_error_message("write", &full, status))
    }
}

fn reg_set_string(p: &Places, rel: &str, name: &str, value: &str) -> Result<()> {
    let wide = str_to_wide(value);
    let mut bytes = Vec::with_capacity(wide.len() * 2);
    for unit in wide {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    reg_set_raw(
        p,
        rel,
        name,
        &RawRegValue {
            kind: REG_SZ.0,
            bytes,
        },
    )
}

fn reg_set_dword(p: &Places, rel: &str, name: &str, value: u32) -> Result<()> {
    reg_set_raw(
        p,
        rel,
        name,
        &RawRegValue {
            kind: REG_DWORD.0,
            bytes: value.to_le_bytes().to_vec(),
        },
    )
}

fn reg_delete_value(p: &Places, rel: &str, name: &str) -> Result<()> {
    let full = full_key(p, rel);
    let Some(key) = reg_open(&full, KEY_SET_VALUE)? else {
        return Ok(());
    };
    let wide_name = str_to_wide(name);
    let status = unsafe { RegDeleteValueW(key.0, PCWSTR(wide_name.as_ptr())) };
    if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(reg_error_message("delete a value from", &full, status))
    }
}

fn reg_delete_value_and_prune(p: &Places, rel: &str, name: &str) -> Result<()> {
    reg_delete_value(p, rel, name)?;
    prune_empty_keys(p, rel);
    Ok(())
}

fn reg_delete_tree_and_prune(p: &Places, rel: &str) -> Result<()> {
    let full = full_key(p, rel);
    let wide = str_to_wide(&full);
    let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(wide.as_ptr())) };
    if status != ERROR_SUCCESS && status != ERROR_FILE_NOT_FOUND {
        return Err(reg_error_message("remove", &full, status));
    }
    if let Some(parent) = parent_rel_key(rel) {
        prune_empty_keys(p, parent);
    }
    Ok(())
}

fn parent_rel_key(rel: &str) -> Option<&str> {
    let trimmed = rel.trim_matches('\\');
    trimmed.rsplit_once('\\').map(|(parent, _)| parent)
}

fn prune_empty_keys(p: &Places, start_rel: &str) {
    let mut current = start_rel.trim_matches('\\');
    while !current.is_empty() && !is_protected_key(p, current) {
        let full = full_key(p, current);
        let is_empty = match reg_open(&full, KEY_READ) {
            Ok(Some(key)) => {
                let mut subkeys = 0u32;
                let mut values = 0u32;
                let status = unsafe {
                    RegQueryInfoKeyW(
                        key.0,
                        None,
                        None,
                        None,
                        Some(&mut subkeys),
                        None,
                        None,
                        Some(&mut values),
                        None,
                        None,
                        None,
                        None,
                    )
                };
                status == ERROR_SUCCESS && subkeys == 0 && values == 0
            }
            _ => false,
        };
        if !is_empty {
            break;
        }
        let wide = str_to_wide(&full);
        let status = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(wide.as_ptr())) };
        if status != ERROR_SUCCESS && status != ERROR_FILE_NOT_FOUND {
            break;
        }
        match parent_rel_key(current) {
            Some(parent) => current = parent,
            None => break,
        }
    }
}

fn reg_error_message(verb: &str, key: &str, err: WIN32_ERROR) -> String {
    let io_err = std::io::Error::from_raw_os_error(err.0 as i32);
    format!("Could not {verb} Windows registry key {key}: {io_err}.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};
    use windows::Win32::System::Registry::REG_BINARY;

    static TEST_COUNTER: AtomicU32 = AtomicU32::new(1);

    pub(crate) struct TestEnv {
        pub(crate) places: Places,
        root_dir: PathBuf,
        reg_root: String,
    }

    impl TestEnv {
        pub(crate) fn new(suffix: &str) -> Self {
            let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let pid = std::process::id();
            let reg_root = format!(r"Software\Sift test {pid} {n}");
            let root_dir = std::env::temp_dir().join(format!("sift-int-{pid}-{n}{suffix}"));
            let _ = fs::remove_dir_all(&root_dir);
            fs::create_dir_all(&root_dir).expect("create test root dir");

            let places = Places {
                programs: root_dir.join("Programs"),
                start_menu: root_dir.join("StartMenu"),
                desktop: root_dir.join("Desktop"),
                settings: root_dir.join("Roaming").join("Sift"),
                data: root_dir.join("Local").join("Sift"),
                registry: format!("{reg_root}\\"),
            };
            fs::create_dir_all(&places.programs).expect("create programs dir");
            fs::create_dir_all(&places.start_menu).expect("create start_menu dir");
            fs::create_dir_all(&places.desktop).expect("create desktop dir");

            // Create the isolated test registry root so we can assert it ends up empty.
            let _ = reg_create(&reg_root).expect("create test reg root");

            Self {
                places,
                root_dir,
                reg_root,
            }
        }

        fn reg_is_empty(&self) -> bool {
            let Some(key) = reg_open(&self.reg_root, KEY_READ).expect("open test reg root") else {
                return true;
            };
            let mut subkeys = 0u32;
            let mut values = 0u32;
            let status = unsafe {
                RegQueryInfoKeyW(
                    key.0,
                    None,
                    None,
                    None,
                    Some(&mut subkeys),
                    None,
                    None,
                    Some(&mut values),
                    None,
                    None,
                    None,
                    None,
                )
            };
            assert_eq!(status, ERROR_SUCCESS);
            subkeys == 0 && values == 0
        }

        pub(crate) fn make_dummy_exe(&self, name: &str) -> PathBuf {
            let path = self.root_dir.join(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).expect("create dummy exe parent");
            }
            fs::write(&path, b"MZ-test-binary").expect("write dummy exe");
            path
        }
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            let wide = str_to_wide(&self.reg_root);
            unsafe {
                let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(wide.as_ptr()));
            }
            // Retry briefly in case a deferred cmd.exe cleanup is finishing up.
            for _ in 0..20 {
                if !self.root_dir.exists() || fs::remove_dir_all(&self.root_dir).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    struct ChildGuard(Option<std::process::Child>);

    impl ChildGuard {
        fn stop(&mut self) {
            if let Some(mut child) = self.0.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            self.stop();
        }
    }

    fn read_shortcut_info(lnk_path: &Path) -> (String, String, i32, String, u16) {
        let _com = ComGuard::init().expect("init COM");
        let link: IShellLinkW =
            unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
                .expect("create ShellLink");
        let persist: IPersistFile = link.cast().expect("cast IPersistFile");
        let wide_lnk = to_wide(lnk_path.as_os_str());
        unsafe { persist.Load(PCWSTR(wide_lnk.as_ptr()), STGM_READ) }.expect("load lnk");

        let mut path_buf = [0u16; 1024];
        unsafe { link.GetPath(&mut path_buf, std::ptr::null_mut(), 0) }.expect("GetPath");
        let path = decode_z(&path_buf);

        let mut icon_buf = [0u16; 1024];
        let mut icon_idx = -1i32;
        unsafe { link.GetIconLocation(&mut icon_buf, &mut icon_idx) }.expect("GetIconLocation");
        let icon = decode_z(&icon_buf);

        let mut desc_buf = [0u16; 1024];
        unsafe { link.GetDescription(&mut desc_buf) }.expect("GetDescription");
        let desc = decode_z(&desc_buf);

        let hotkey = unsafe { link.GetHotkey() }.expect("GetHotkey");
        (path, icon, icon_idx, desc, hotkey)
    }

    fn decode_z(buf: &[u16]) -> String {
        let end = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }

    fn system_ping_exe() -> PathBuf {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| OsString::from(r"C:\Windows"));
        PathBuf::from(root).join("System32").join("PING.EXE")
    }

    #[test]
    fn only_numbered_backups() {
        let env = TestEnv::new("");
        let keep = env.make_dummy_exe("Sift.old-personal.exe");
        let old = env.make_dummy_exe("Sift.old12.exe");
        clean_old_update_files(&env.root_dir);
        assert!(keep.is_file());
        assert!(!old.exists());
    }

    #[test]
    fn unrelated_shortcut_survives() {
        let env = TestEnv::new("");
        let p = &env.places;
        let exe = env.make_dummy_exe("Sift.exe");
        let file = p.desktop.join(SHORTCUT_FILE);
        fs::write(&file, b"another shortcut").unwrap();
        repair(p, &exe).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"another shortcut");
        set_shortcut(p, &p.desktop, false, &exe).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"another shortcut");
        assert!(set_shortcut(p, &p.desktop, true, &exe).is_err());
    }

    #[test]
    fn half_written_entry_is_ours() {
        let env = TestEnv::new("");
        let p = &env.places;
        let exe = env.make_dummy_exe("Sift.exe");
        // The computer was turned off after the first two values.
        reg_set_string(p, DIR_VERB_KEY, "", VERB_LABEL).unwrap();
        reg_set_string(p, DIR_VERB_KEY, "Icon", &icon_spec(&exe)).unwrap();
        assert!(!state(p).menu);
        set_menu(p, true, &exe).unwrap();
        assert!(state(p).menu);
        // The same while it was pointed at another place.
        reg_set_string(p, DIR_VERB_KEY, "Icon", &icon_spec(&env.make_dummy_exe("new/Sift.exe"))).unwrap();
        assert!(!state(p).menu);
        set_menu(p, false, &exe).unwrap();
        assert!(!reg_key_exists(p, DIR_VERB_KEY) && !reg_key_exists(p, BG_VERB_KEY));
    }

    #[test]
    fn installs_next_to_another_shortcut() {
        let env = TestEnv::new("");
        let p = &env.places;
        let file = p.start_menu.join(SHORTCUT_FILE);
        fs::create_dir_all(&p.start_menu).unwrap();
        fs::write(&file, b"another shortcut").unwrap();
        let installed = install(p, &env.make_dummy_exe("Sift.exe"), "1.0").unwrap();
        assert!(installed.is_file() && reg_key_exists(p, UNINSTALL_KEY));
        assert_eq!(fs::read(&file).unwrap(), b"another shortcut");
    }

    #[test]
    fn existing_menu_command_is_reserved() {
        let env = TestEnv::new("");
        let p = &env.places;
        let exe = env.make_dummy_exe("Sift.exe");
        reg_set_string(p, BG_VERB_CMD_KEY, "", "Other.exe").unwrap();
        set_folders(p, true, &exe).unwrap();
        let moved = env.make_dummy_exe("new/Sift.exe");
        assert!(set_menu(p, true, &moved).is_err());
        assert_eq!(reg_get_string(p, DIR_VERB_KEY, "Icon").unwrap(), Some(icon_spec(&exe)));
        assert_eq!(reg_get_string(p, BG_VERB_CMD_KEY, "").unwrap().as_deref(), Some("Other.exe"));
    }

    #[test]
    fn changed_delegate_keeps_original_command_backup() {
        for again in [false, true] {
            let env = TestEnv::new("");
            let p = &env.places;
            let exe = env.make_dummy_exe("Sift.exe");
            reg_set_string(p, WINE_CMD_KEY, "", "Previous.exe").unwrap();
            set_wine(p, true, &exe).unwrap();
            reg_set_string(p, WINE_CMD_KEY, "DelegateExecute", "New").unwrap();
            if again {
                set_wine(p, true, &exe).unwrap();
            }
            set_wine(p, false, &exe).unwrap();
            assert_eq!(reg_get_string(p, WINE_CMD_KEY, "").unwrap().as_deref(), Some("Previous.exe"));
            assert_eq!(reg_get_string(p, WINE_CMD_KEY, "DelegateExecute").unwrap().as_deref(), Some("New"));
        }
    }

    #[test]
    fn retry_win_e_restore() {
        let env = TestEnv::new("");
        let p = &env.places;
        reg_set_string(p, WINE_CMD_KEY, "DelegateExecute", "Previous").unwrap();
        set_wine(p, true, &env.make_dummy_exe("Sift.exe")).unwrap();
        restore_backup_to(p, "WinE_Command", WINE_CMD_KEY, "").unwrap();
        set_wine(p, false, Path::new("")).unwrap();
        assert_eq!(reg_get_string(p, WINE_CMD_KEY, "DelegateExecute").unwrap().as_deref(), Some("Previous"));
    }

    #[test]
    fn changed_folder_verb_survives() {
        let env = TestEnv::new("");
        let p = &env.places;
        set_folders(p, true, &env.make_dummy_exe("Sift.exe")).unwrap();
        reg_set_string(p, DIR_VERB_CMD_KEY, "", "Other.exe").unwrap();
        reg_set_string(p, DRIVE_VERB_KEY, "Extra", "Keep").unwrap();
        repair(p, &env.make_dummy_exe(r"Moved\Sift.exe")).unwrap();
        assert_eq!(reg_get_string(p, DIR_VERB_CMD_KEY, "").unwrap().as_deref(), Some("Other.exe"));
        set_folders(p, false, Path::new("")).unwrap();
        assert_eq!(reg_get_string(p, DIR_VERB_CMD_KEY, "").unwrap().as_deref(), Some("Other.exe"));
        assert_eq!(reg_get_string(p, DRIVE_VERB_KEY, "Extra").unwrap().as_deref(), Some("Keep"));
    }

    #[test]
    fn startup_takeover_survives_repair_and_removal() {
        let env = TestEnv::new("");
        let p = &env.places;
        let exe = env.make_dummy_exe("Sift.exe");
        turn(p, Way::Startup, true, &exe).unwrap();
        reg_set_string(p, RUN_KEY, "Sift", "Another.exe").unwrap();
        repair(p, &exe).unwrap();
        turn(p, Way::Startup, false, &exe).unwrap();
        assert_eq!(reg_get_string(p, RUN_KEY, "Sift").unwrap().as_deref(), Some("Another.exe"));
    }

    #[test]
    fn previous_startup_is_restored() {
        let env = TestEnv::new("");
        let p = &env.places;
        let exe = env.make_dummy_exe("Sift.exe");
        reg_set_string(p, RUN_KEY, "Sift", "Previous.exe").unwrap();
        turn(p, Way::Startup, true, &exe).unwrap();
        turn(p, Way::Startup, false, &exe).unwrap();
        assert_eq!(reg_get_string(p, RUN_KEY, "Sift").unwrap().as_deref(), Some("Previous.exe"));
    }

    #[test]
    fn startup_of_an_older_version_is_known() {
        let env = TestEnv::new("");
        let p = &env.places;
        let exe = env.make_dummy_exe("Sift.exe");
        let val = format!("{} --background", quoted_exe(&exe));
        reg_set_string(p, RUN_KEY, "Sift", &val).unwrap();
        assert!(is_startup_active(p));
        turn(p, Way::Startup, false, &exe).unwrap();
        assert_eq!(reg_get_string(p, RUN_KEY, "Sift").unwrap(), None);
    }

    #[test]
    fn places_real_returns_expected_locations() {
        let real = Places::real().expect("Places::real");
        assert!(real.registry.is_empty());
        assert!(real.programs.is_absolute());
        assert!(real.programs.exists());
        assert!(real.start_menu.is_absolute());
        assert!(real.desktop.is_absolute());
        assert_eq!(real.settings.file_name(), Some(OsStr::new("Sift")));
        assert_eq!(real.data.file_name(), Some(OsStr::new("Sift")));
        assert!(safe_sift_dir(&real.settings));
        assert!(safe_sift_dir(&real.data));
    }

    #[test]
    fn every_switch_on_and_off_leaves_nothing_behind() {
        let env = TestEnv::new("");
        let exe = env.make_dummy_exe("Sift.exe");

        assert_eq!(state(&env.places), State::default());

        let ways = [
            Way::WinE,
            Way::Folders,
            Way::Menu,
            Way::Startup,
            Way::StartMenu,
            Way::Desktop,
        ];
        for way in ways {
            turn(&env.places, way, true, &exe).expect("turn on");
            let st = state(&env.places);
            assert_eq!(st.win_e, way == Way::WinE);
            assert_eq!(st.folders, way == Way::Folders);
            assert_eq!(st.menu, way == Way::Menu);
            assert_eq!(st.startup, way == Way::Startup);
            assert_eq!(st.start_menu, way == Way::StartMenu);
            assert_eq!(st.desktop, way == Way::Desktop);

            turn(&env.places, way, false, &exe).expect("turn off");
            assert_eq!(state(&env.places), State::default());
            assert!(
                env.reg_is_empty(),
                "registry not empty after toggling {way:?} off"
            );
            assert!(!env.places.start_menu.join(SHORTCUT_FILE).exists());
            assert!(!env.places.desktop.join(SHORTCUT_FILE).exists());
        }
    }

    #[test]
    fn third_party_values_are_remembered_and_restored() {
        let env = TestEnv::new("");
        let exe = env.make_dummy_exe("Sift.exe");

        // Pre-existing third-party values (including an EXPAND_SZ command and sibling verb).
        let other_wine_cmd = RawRegValue {
            kind: REG_EXPAND_SZ.0,
            bytes: str_to_wide(r#""%ProgramFiles%\Other\explorer.exe""#)
                .into_iter()
                .flat_map(u16::to_le_bytes)
                .collect(),
        };
        reg_set_raw(&env.places, WINE_CMD_KEY, "", &other_wine_cmd).expect("seed wine cmd");
        reg_set_string(
            &env.places,
            WINE_CMD_KEY,
            "DelegateExecute",
            "{11111111-2222-3333-4444-555555555555}",
        )
        .expect("seed wine delegate");
        reg_set_string(&env.places, DIR_SHELL_KEY, "", "OtherDir").expect("seed dir default");
        reg_set_string(
            &env.places,
            r"Software\Classes\Directory\shell\OtherDir\command",
            "",
            r#""C:\Other\dir.exe" "%1""#,
        )
        .expect("seed other verb");
        reg_set_string(&env.places, DRIVE_SHELL_KEY, "", "OtherDrive").expect("seed drive default");

        turn(&env.places, Way::WinE, true, &exe).expect("win_e on");
        turn(&env.places, Way::Folders, true, &exe).expect("folders on");
        assert!(state(&env.places).win_e);
        assert!(state(&env.places).folders);

        // Calling repair/on again must not overwrite the saved third-party backup with Sift's values.
        let moved = env.make_dummy_exe(r"Moved\Sift.exe");
        repair(&env.places, &moved).expect("repair");

        turn(&env.places, Way::WinE, false, &moved).expect("win_e off");
        turn(&env.places, Way::Folders, false, &moved).expect("folders off");

        assert_eq!(
            reg_get_raw(&env.places, WINE_CMD_KEY, "").expect("read wine cmd"),
            Some(other_wine_cmd)
        );
        assert_eq!(
            reg_get_string(&env.places, WINE_CMD_KEY, "DelegateExecute")
                .expect("read wine delegate"),
            Some("{11111111-2222-3333-4444-555555555555}".to_string())
        );
        assert_eq!(
            reg_get_string(&env.places, DIR_SHELL_KEY, "").expect("read dir default"),
            Some("OtherDir".to_string())
        );
        assert_eq!(
            reg_get_string(&env.places, DRIVE_SHELL_KEY, "").expect("read drive default"),
            Some("OtherDrive".to_string())
        );
        assert!(reg_key_exists(
            &env.places,
            r"Software\Classes\Directory\shell\OtherDir\command"
        ));
        assert!(!reg_key_exists(&env.places, SIFT_KEY));
    }

    #[test]
    fn third_party_takeover_after_enabling_is_left_alone() {
        let env = TestEnv::new("");
        let exe = env.make_dummy_exe("Sift.exe");

        // Pre-seed old program A, enable Sift, then simulate program B taking over.
        reg_set_string(&env.places, DIR_SHELL_KEY, "", "ProgramA").expect("seed dir A");
        turn(&env.places, Way::WinE, true, &exe).expect("win_e on");
        turn(&env.places, Way::Folders, true, &exe).expect("folders on");

        reg_set_string(&env.places, WINE_CMD_KEY, "", r#""C:\ProgramB\b.exe""#)
            .expect("program B takes WinE");
        reg_set_string(&env.places, DIR_SHELL_KEY, "", "ProgramB")
            .expect("program B takes Directory");
        reg_set_string(&env.places, DRIVE_SHELL_KEY, "", "ProgramB")
            .expect("program B takes Drive");

        let st = state(&env.places);
        assert!(!st.win_e);
        assert!(!st.folders);

        turn(&env.places, Way::WinE, false, &exe).expect("win_e off");
        turn(&env.places, Way::Folders, false, &exe).expect("folders off");

        assert_eq!(
            reg_get_string(&env.places, WINE_CMD_KEY, "").expect("read wine"),
            Some(r#""C:\ProgramB\b.exe""#.to_string())
        );
        assert_eq!(
            reg_get_string(&env.places, DIR_SHELL_KEY, "").expect("read dir"),
            Some("ProgramB".to_string())
        );
        assert_eq!(
            reg_get_string(&env.places, DRIVE_SHELL_KEY, "").expect("read drive"),
            Some("ProgramB".to_string())
        );
        assert!(!reg_key_exists(&env.places, DIR_VERB_KEY));
        assert!(!reg_key_exists(&env.places, DRIVE_VERB_KEY));
        assert!(!reg_key_exists(&env.places, SIFT_KEY));
    }

    #[test]
    fn menu_and_folders_all_combinations() {
        let env = TestEnv::new("");
        let exe = env.make_dummy_exe("Sift.exe");

        // (0,0) -> Folders ON -> (1,0): verbs hidden from menu.
        turn(&env.places, Way::Folders, true, &exe).expect("folders on");
        let st = state(&env.places);
        assert!(st.folders && !st.menu);
        assert!(reg_value_exists(&env.places, DIR_VERB_KEY, "ProgrammaticAccessOnly"));
        assert!(reg_value_exists(&env.places, DRIVE_VERB_KEY, "ProgrammaticAccessOnly"));
        assert!(!reg_key_exists(&env.places, BG_VERB_KEY));

        // (1,0) -> Menu ON -> (1,1): verbs visible + Background present.
        turn(&env.places, Way::Menu, true, &exe).expect("menu on");
        let st = state(&env.places);
        assert!(st.folders && st.menu);
        assert!(!reg_value_exists(&env.places, DIR_VERB_KEY, "ProgrammaticAccessOnly"));
        assert!(!reg_value_exists(&env.places, DRIVE_VERB_KEY, "ProgrammaticAccessOnly"));
        assert!(reg_key_exists(&env.places, BG_VERB_CMD_KEY));

        // (1,1) -> Menu OFF -> (1,0): Folders stays intact, verbs hidden again.
        turn(&env.places, Way::Menu, false, &exe).expect("menu off");
        let st = state(&env.places);
        assert!(st.folders && !st.menu);
        assert!(reg_value_exists(&env.places, DIR_VERB_KEY, "ProgrammaticAccessOnly"));
        assert!(reg_value_exists(&env.places, DRIVE_VERB_KEY, "ProgrammaticAccessOnly"));
        assert!(!reg_key_exists(&env.places, BG_VERB_KEY));

        // (1,0) -> Folders OFF -> (0,0): completely clean.
        turn(&env.places, Way::Folders, false, &exe).expect("folders off");
        assert_eq!(state(&env.places), State::default());
        assert!(env.reg_is_empty());

        // (0,0) -> Menu ON -> (0,1).
        turn(&env.places, Way::Menu, true, &exe).expect("menu on");
        let st = state(&env.places);
        assert!(!st.folders && st.menu);
        assert!(!is_sift_shell_default(&env.places, DIR_SHELL_KEY));

        // (0,1) -> Folders ON -> (1,1).
        turn(&env.places, Way::Folders, true, &exe).expect("folders on");
        let st = state(&env.places);
        assert!(st.folders && st.menu);
        assert!(!reg_value_exists(&env.places, DIR_VERB_KEY, "ProgrammaticAccessOnly"));

        // (1,1) -> Folders OFF -> (0,1): Menu stays intact and visible.
        turn(&env.places, Way::Folders, false, &exe).expect("folders off");
        let st = state(&env.places);
        assert!(!st.folders && st.menu);
        assert!(!reg_value_exists(&env.places, DIR_VERB_KEY, "ProgrammaticAccessOnly"));
        assert!(reg_key_exists(&env.places, BG_VERB_CMD_KEY));

        // (0,1) -> Menu OFF -> (0,0): completely clean.
        turn(&env.places, Way::Menu, false, &exe).expect("menu off");
        assert_eq!(state(&env.places), State::default());
        assert!(env.reg_is_empty());
    }

    #[test]
    fn startup_disabled_by_windows_is_detected_and_cleared_on_enable() {
        let env = TestEnv::new("");
        let exe = env.make_dummy_exe("Sift.exe");

        turn(&env.places, Way::Startup, true, &exe).expect("startup on");
        assert!(state(&env.places).startup);

        // First byte odd (0x03) means disabled in Task Manager.
        reg_set_raw(
            &env.places,
            STARTUP_APPROVED_KEY,
            "Sift",
            &RawRegValue {
                kind: REG_BINARY.0,
                bytes: vec![0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            },
        )
        .expect("seed disabled approval");
        assert!(!state(&env.places).startup);

        // First byte even (0x02) means enabled.
        reg_set_raw(
            &env.places,
            STARTUP_APPROVED_KEY,
            "Sift",
            &RawRegValue {
                kind: REG_BINARY.0,
                bytes: vec![0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            },
        )
        .expect("seed enabled approval");
        assert!(state(&env.places).startup);

        // Set disabled again, then turning Startup on deletes the StartupApproved value.
        reg_set_raw(
            &env.places,
            STARTUP_APPROVED_KEY,
            "Sift",
            &RawRegValue {
                kind: REG_BINARY.0,
                bytes: vec![0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            },
        )
        .expect("seed disabled approval again");
        turn(&env.places, Way::Startup, true, &exe).expect("startup on clears approval");
        assert!(state(&env.places).startup);
        assert!(!reg_value_exists(&env.places, STARTUP_APPROVED_KEY, "Sift"));

        turn(&env.places, Way::Startup, false, &exe).expect("startup off");
        assert!(env.reg_is_empty());
    }

    #[test]
    fn install_twice_and_over_running_copy() {
        let env = TestEnv::new("");
        let ping = system_ping_exe();
        assert!(ping.is_file(), "expected PING.EXE in System32");

        // First install.
        let installed = install(&env.places, &ping, "1.0.0").expect("first install");
        assert_eq!(installed, env.places.programs.join("Sift").join("Sift.exe"));
        assert!(installed.is_file());
        let st = state(&env.places);
        assert!(st.start_menu);
        assert_eq!(st.installed.as_ref(), Some(&installed));
        assert_eq!(
            reg_get_string(&env.places, UNINSTALL_KEY, "DisplayVersion").expect("ver"),
            Some("1.0.0".to_string())
        );
        assert_eq!(
            reg_get_dword(&env.places, UNINSTALL_KEY, "NoModify").expect("NoModify"),
            Some(1)
        );
        assert_eq!(
            reg_get_dword(&env.places, UNINSTALL_KEY, "NoRepair").expect("NoRepair"),
            Some(1)
        );
        assert!(
            reg_get_dword(&env.places, UNINSTALL_KEY, "EstimatedSize")
                .expect("EstimatedSize")
                .unwrap_or(0)
                >= 1
        );

        // Installing from the installed path itself succeeds without copying over itself.
        let same = install(&env.places, &installed, "1.0.1").expect("self install");
        assert_eq!(same, installed);
        assert_eq!(
            reg_get_string(&env.places, UNINSTALL_KEY, "DisplayVersion").expect("ver 1.0.1"),
            Some("1.0.1".to_string())
        );

        // Keep the installed copy running while updating over it.
        let child = Command::new(&installed)
            .args(["-n", "30", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()
            .expect("spawn running installed copy");
        let mut guard = ChildGuard(Some(child));

        let updated = install(&env.places, &ping, "2.0.0").expect("install over running copy");
        assert_eq!(updated, installed);
        assert!(installed.is_file());
        let old1 = env.places.programs.join("Sift").join("Sift.old1.exe");
        assert!(old1.is_file(), "running copy should be moved to Sift.old1.exe");
        assert_eq!(
            reg_get_string(&env.places, UNINSTALL_KEY, "DisplayVersion").expect("ver 2.0.0"),
            Some("2.0.0".to_string())
        );

        // Once the old process exits, a subsequent install cleans up Sift.old1.exe.
        guard.stop();
        install(&env.places, &ping, "2.0.1").expect("third install cleans old");
        assert!(!old1.exists(), "leftover Sift.old1.exe should be cleaned up");
    }

    #[test]
    fn paths_with_spaces_ampersand_repair_hotkey_and_remove_preserves_unknown_file() {
        let env = TestEnv::new(" A & B %1 ^2");
        let exe_a = env.make_dummy_exe(r"Dir One & Two\Sift.exe");
        let exe_b = env.make_dummy_exe(r"Dir Three & Four\Sift.exe");

        for way in [
            Way::WinE,
            Way::Folders,
            Way::Menu,
            Way::Startup,
            Way::Desktop,
        ] {
            turn(&env.places, way, true, &exe_a).expect("enable way");
        }
        // set_hotkey creates the Start menu shortcut if missing.
        let hotkey: u16 = (0x06 << 8) | (b'E' as u16); // Ctrl+Alt+E
        set_hotkey(&env.places, hotkey, &exe_a).expect("set_hotkey creates shortcut");
        let st = state(&env.places);
        assert!(st.start_menu);
        assert_eq!(st.hotkey, hotkey);

        // Changing hotkey preserves target, icon and description.
        let hotkey2: u16 = (0x03 << 8) | (b'F' as u16); // Shift+Ctrl+F
        set_hotkey(&env.places, hotkey2, &exe_b).expect("update hotkey");
        let (lnk_path, lnk_icon, lnk_idx, lnk_desc, lnk_key) =
            read_shortcut_info(&env.places.start_menu.join(SHORTCUT_FILE));
        assert!(same_path(Path::new(&lnk_path), &exe_a));
        assert!(same_path(Path::new(&lnk_icon), &exe_a));
        assert_eq!(lnk_idx, 0);
        assert_eq!(lnk_desc, SHORTCUT_DESCRIPTION);
        assert_eq!(lnk_key, hotkey2);

        // Repair moves all enabled registrations to exe_b while keeping the hotkey.
        repair(&env.places, &exe_b).expect("repair to exe_b");
        assert_eq!(
            reg_get_string(&env.places, WINE_CMD_KEY, "").expect("wine"),
            Some(quoted_exe(&exe_b))
        );
        assert_eq!(
            reg_get_string(&env.places, DIR_VERB_CMD_KEY, "").expect("dir verb"),
            Some(format!("{} \"%1\"", quoted_exe(&exe_b)))
        );
        assert_eq!(
            reg_get_string(&env.places, BG_VERB_CMD_KEY, "").expect("bg verb"),
            Some(format!("{} \"%V\"", quoted_exe(&exe_b)))
        );
        assert_eq!(
            reg_get_string(&env.places, RUN_KEY, "Sift").expect("run"),
            Some(format!("{} --background", quoted_exe(&exe_b)))
        );
        let (repaired_path, repaired_icon, _, _, repaired_key) =
            read_shortcut_info(&env.places.start_menu.join(SHORTCUT_FILE));
        assert!(same_path(Path::new(&repaired_path), &exe_b));
        assert!(same_path(Path::new(&repaired_icon), &exe_b));
        assert_eq!(repaired_key, hotkey2);

        // Install into the path containing spaces, &, %, ^, plus an old copy and an unknown file.
        let installed = install(&env.places, &exe_b, "1.0.0").expect("install with special chars");
        let install_dir = installed.parent().expect("install dir").to_path_buf();
        let old_leftover = install_dir.join("Sift.old1.exe");
        fs::write(&old_leftover, b"old").expect("seed old1");
        let extra_file = install_dir.join("notes.txt");
        fs::write(&extra_file, b"keep me").expect("seed extra file");
        let personal = install_dir.join("Sift.old-personal.exe");
        fs::write(&personal, b"keep me too").unwrap();

        fs::create_dir_all(&env.places.settings).expect("create settings");
        fs::write(env.places.settings.join("prefs.json"), b"{}").expect("seed settings");
        fs::create_dir_all(&env.places.data).expect("create data");
        fs::write(env.places.data.join("cache.bin"), b"123").expect("seed data");

        remove(&env.places, true).expect("remove everything");

        assert!(!state(&env.places).win_e);
        assert!(!env.places.start_menu.join(SHORTCUT_FILE).exists());
        assert!(!env.places.desktop.join(SHORTCUT_FILE).exists());
        assert!(!env.places.settings.exists());
        assert!(!env.places.data.exists());
        assert!(env.reg_is_empty());

        // Wait for the detached cmd.exe to remove Sift.exe and Sift.old1.exe.
        let deadline = Instant::now() + Duration::from_secs(10);
        while (installed.exists() || old_leftover.exists()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(!installed.exists(), "Sift.exe should be deleted");
        assert!(!old_leftover.exists(), "Sift.old1.exe should be deleted");
        assert!(extra_file.is_file(), "unknown file in Sift folder must survive");
        assert!(personal.is_file());
    }

    #[test]
    fn remove_deletes_empty_install_dir_and_respects_settings_flag_and_guard() {
        let env = TestEnv::new("");
        let ping = system_ping_exe();
        let installed = install(&env.places, &ping, "1.0.0").expect("install");
        let install_dir = installed.parent().expect("install dir").to_path_buf();

        fs::create_dir_all(&env.places.settings).expect("create settings");
        fs::create_dir_all(&env.places.data).expect("create data");

        // Keep Sift.exe running when remove starts so the detached retry loop is exercised.
        let child = Command::new(&installed)
            .args(["-n", "30", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()
            .expect("spawn installed copy");
        let mut guard = ChildGuard(Some(child));

        // With settings=false, settings and data survive, while the empty install dir is removed.
        remove(&env.places, false).expect("remove keep settings");
        assert!(env.places.settings.exists());
        assert!(env.places.data.exists());

        std::thread::sleep(Duration::from_millis(1500));
        guard.stop();

        let deadline = Instant::now() + Duration::from_secs(10);
        while install_dir.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(!install_dir.exists(), "empty Sift install folder should be removed");

        // Safety guard refuses paths whose final component isn't "Sift" or with < 4 components.
        let unsafe_dir = env.root_dir.join("NotSift");
        fs::create_dir_all(&unsafe_dir).expect("create unsafe dir");
        assert!(!safe_sift_dir(&unsafe_dir));
        assert!(!safe_sift_dir(Path::new(r"C:\Sift")));
        remove_sift_user_dir(&unsafe_dir, "settings").expect("skip unsafe");
        assert!(unsafe_dir.exists());
    }
}
