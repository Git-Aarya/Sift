//! Keeps Win+E once it was given to Sift.
//!
//! Newer versions of Windows 11 don't ask who wants Win+E while File Explorer is ready for it:
//! Explorer keeps a window waiting, enters it in the registry, and Win+E goes straight there.
//! Without that entry everything is as before. Explorer makes it each time it starts, so somebody
//! has to be there to take it out again. File Explorer still opens without it, the way it did on
//! older versions.

use std::cell::Cell;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Registry::{
    RegCreateKeyExW, RegNotifyChangeKeyValue, HKEY, HKEY_CURRENT_USER, KEY_READ,
    REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_THREAD_AGNOSTIC, REG_OPTION_VOLATILE,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcessId, ResetEvent, WaitForSingleObject,
};

use super::{
    full_key, is_wine_ours, parent_rel_key, reg_delete_value, reg_key_exists, reg_value_exists,
    str_to_wide, Places, RegKeyGuard,
};

/// The entry of File Explorer.
const ENTRY: &str = "Microsoft.Windows.Explorer";
/// Whoever makes the entry again this often in a minute means it.
const MOST: u32 = 20;

/// Where the programs are that Windows starts the short way. Each sign-in has its own.
fn key() -> String {
    let mut session = 0;
    let _ = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) };
    format!(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\SessionInfo\{session}\DirectLaunchHandlers"
    )
}

/// Whether this Windows knows the short way.
pub fn known(p: &Places) -> bool {
    reg_key_exists(p, &key())
}

/// Takes the entry out if Win+E is ours, and says whether there was one.
pub(super) fn clear(p: &Places) -> bool {
    let key = key();
    is_wine_ours(p) && reg_value_exists(p, &key, ENTRY) && reg_delete_value(p, &key, ENTRY).is_ok()
}

/// Sees to it that Win+E stays with us, for as long as this is there.
pub struct Guard {
    places: Places,
    key: RegKeyGuard,
    event: HANDLE,
    /// How often the entry was taken out since then.
    times: Cell<(Instant, u32)>,
}

// A key and an event, which don't belong to a thread.
unsafe impl Send for Guard {}

impl Guard {
    /// Nothing when Win+E isn't ours.
    pub fn new() -> Option<Self> {
        let none = Default::default;
        Self::at(Places {
            programs: none(),
            start_menu: none(),
            desktop: none(),
            settings: none(),
            data: none(),
            registry: String::new(),
        })
    }

    fn at(places: Places) -> Option<Self> {
        let key = key();
        if !is_wine_ours(&places) || !reg_key_exists(&places, parent_rel_key(&key)?) {
            return None;
        }
        // A portable copy may start after the registered copy was deleted.
        let command = super::reg_get_string(&places, super::WINE_CMD_KEY, "").ok()??;
        if !std::path::Path::new(command.trim_matches('"')).is_file() {
            return None;
        }
        let wide = str_to_wide(&full_key(&places, &key));
        let mut handle = HKEY::default();
        // Should we be here before Explorer, it is made the way Explorer makes it: only until the
        // next time someone signs in.
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(wide.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_VOLATILE,
                KEY_READ,
                None,
                &mut handle,
                None,
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let guard = Self {
            places,
            key: RegKeyGuard(handle),
            event: unsafe { CreateEventW(None, true, true, None) }.ok()?,
            times: Cell::new((Instant::now(), 0)),
        };
        guard.look();
        Some(guard)
    }

    /// Set when something changed and it is time to [`look`](Self::look).
    pub fn event(&self) -> HANDLE {
        self.event
    }

    /// Takes the entry out if someone made it again. Costs next to nothing when nothing changed.
    pub fn look(&self) {
        unsafe {
            if WaitForSingleObject(self.event, 0) != WAIT_OBJECT_0 {
                return;
            }
            let _ = ResetEvent(self.event);
        }
        let (since, n) = self.times.get();
        if since.elapsed() > Duration::from_secs(60) {
            self.times.set((Instant::now(), 0));
        } else if n > MOST {
            return;
        }
        unsafe {
            // Watching starts before looking, so nothing gets lost in between.
            let how = REG_NOTIFY_CHANGE_LAST_SET | REG_NOTIFY_THREAD_AGNOSTIC;
            let _ = RegNotifyChangeKeyValue(self.key.0, false, how, Some(self.event), true);
        }
        if clear(&self.places) {
            let (since, n) = self.times.get();
            self.times.set((since, n + 1));
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::TestEnv;
    use super::super::{reg_set_dword, state, turn, Way};
    use super::*;

    #[test]
    fn missing_target_leaves_explorer_ready() {
        let env = TestEnv::new("");
        let p = &env.places;
        let exe = env.make_dummy_exe("Sift.exe");
        turn(p, Way::WinE, true, &exe).unwrap();
        std::fs::remove_file(exe).unwrap();
        reg_set_dword(p, &key(), ENTRY, 17).unwrap();
        let _guard = Guard::at(p.clone());
        assert!(reg_value_exists(p, &key(), ENTRY));
    }

    #[test]
    fn explorer_does_not_get_it_back() {
        let env = TestEnv::new("");
        let (p, exe, key) = (&env.places, env.make_dummy_exe("Sift.exe"), key());
        let enter = || reg_set_dword(p, &key, ENTRY, 66088).unwrap();
        let there = || reg_value_exists(p, &key, ENTRY);

        assert!(!state(p).direct);
        enter();
        assert!(state(p).direct && Guard::at(p.clone()).is_none() && there(), "not ours yet");

        turn(p, Way::WinE, true, &exe).unwrap();
        assert!(!there(), "gone at once");
        reg_set_dword(p, &key, "http", 7).unwrap();
        enter();
        let guard = Guard::at(p.clone()).unwrap();
        assert!(!there(), "gone when Sift starts");

        for _ in 0..3 {
            // What it took out itself is a change as well.
            unsafe { WaitForSingleObject(guard.event(), 200) };
            guard.look();
            enter();
            assert_eq!(unsafe { WaitForSingleObject(guard.event(), 5000) }, WAIT_OBJECT_0);
            guard.look();
            assert!(!there(), "gone when Explorer starts again");
        }
        assert!(reg_value_exists(p, &key, "http"), "others keep theirs");

        turn(p, Way::WinE, false, &exe).unwrap();
        enter();
        unsafe { WaitForSingleObject(guard.event(), 5000) };
        guard.look();
        assert!(there(), "Explorer has it again");
    }
}
