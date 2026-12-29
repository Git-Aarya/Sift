//! Which programs are using a file or folder, and asking them to close.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows::core::{BOOL, PWSTR};
use windows::Wdk::Storage::FileSystem::{FileProcessIdsUsingFileInformation, NtQueryInformationFile};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::*;
use windows::Win32::System::IO::IO_STATUS_BLOCK;
use windows::Win32::UI::WindowsAndMessaging::*;

use super::wide::{literal, until_null, Wide};

#[derive(Clone, Debug, PartialEq)]
pub struct User {
    pub pid: u32,
    /// "Microsoft Word", or the name of the program file.
    pub name: String,
    pub exe: String,
    /// Part of Windows or a service, which shouldn't be ended from here.
    pub system: bool,
    /// When it started, so that a number that was given to another program isn't mistaken for it.
    started: u64,
    /// One of the files it has open.
    pub file: PathBuf,
}

/// How much of a folder is looked through.
const MOST_FILES: usize = 20_000;
const MOST_TIME: Duration = Duration::from_secs(4);

/// Programs that have any of these open. Folders count, and so does everything in them.
pub fn who(paths: &[PathBuf]) -> Vec<User> {
    let end = Instant::now() + MOST_TIME;
    let mut found: Vec<(u32, PathBuf)> = Vec::new();
    let mut left = MOST_FILES;
    let mut todo: Vec<PathBuf> = paths.iter().rev().cloned().collect();
    while let Some(p) = todo.pop() {
        if left == 0 || Instant::now() > end {
            break;
        }
        left -= 1;
        for pid in pids(&p) {
            if !found.iter().any(|f| f.0 == pid) {
                found.push((pid, p.clone()));
            }
        }
        let lit = literal(&p);
        let meta = std::fs::symlink_metadata(&lit);
        if meta.is_ok_and(|m| m.is_dir()) {
            todo.extend(std::fs::read_dir(&lit).into_iter().flatten().flatten().map(|e| p.join(e.file_name())));
        }
    }
    let own = std::process::id();
    found.into_iter().filter(|f| f.0 != own && f.0 > 4).filter_map(|(pid, file)| describe(pid, file)).collect()
}

/// Asks the file system itself, which knows about folders as well as files.
fn pids(p: &Path) -> Vec<u32> {
    unsafe {
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let Ok(h) = CreateFileW(Wide::path(p).ptr(), FILE_READ_ATTRIBUTES.0, share, None, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, None) else { return Vec::new() };
        let mut out = Vec::new();
        let mut buf = vec![0usize; 64];
        loop {
            let mut io = IO_STATUS_BLOCK::default();
            let r = NtQueryInformationFile(h, &mut io, buf.as_mut_ptr() as *mut _, std::mem::size_of_val(buf.as_slice()) as u32, FileProcessIdsUsingFileInformation);
            if r == STATUS_INFO_LENGTH_MISMATCH && buf.len() < 1 << 16 {
                buf.resize(buf.len() * 4, 0);
                continue;
            }
            if r.is_ok() {
                // A count, padded to the size of a pointer, and then the numbers.
                let n = (buf[0] as u32 as usize).min(buf.len() - 1);
                out.extend(buf[1..=n].iter().map(|&p| p as u32));
            }
            break;
        }
        let _ = CloseHandle(h);
        out
    }
}

fn started(h: HANDLE) -> u64 {
    let (mut a, mut b, mut c, mut d) = Default::default();
    let ok: Result<(), _> = unsafe { GetProcessTimes(h, &mut a, &mut b, &mut c, &mut d) };
    let _ = ok;
    (a.dwHighDateTime as u64) << 32 | a.dwLowDateTime as u64
}

fn describe(pid: u32, file: PathBuf) -> Option<User> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let exe = if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok() { until_null(&buf) } else { String::new() };
        let started = started(h);
        let _ = CloseHandle(h);
        let mut session = 0;
        let _ = ProcessIdToSessionId(pid, &mut session);
        let short = Path::new(&exe).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| format!("Program {pid}"));
        // Explorer draws the taskbar as well, so ending it isn't something to offer.
        let system = session == 0 || short.eq_ignore_ascii_case("explorer.exe");
        Some(User { pid, name: title_of(&exe).unwrap_or(short), exe, system, started, file })
    }
}

/// The name a program gives itself in its file.
fn title_of(exe: &str) -> Option<String> {
    let w = Wide::new(exe);
    unsafe {
        let n = GetFileVersionInfoSizeW(w.ptr(), None);
        if n == 0 {
            return None;
        }
        let mut info = vec![0u8; n as usize];
        GetFileVersionInfoW(w.ptr(), None, n, info.as_mut_ptr() as *mut _).ok()?;
        let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
        // Which languages it comes in.
        if !VerQueryValueW(info.as_ptr() as *const _, windows::core::w!("\\VarFileInfo\\Translation"), &mut p, &mut len).as_bool() || len < 4 {
            return None;
        }
        let lang = std::slice::from_raw_parts(p as *const u16, 2);
        let key = Wide::new(format!("\\StringFileInfo\\{:04x}{:04x}\\FileDescription", lang[0], lang[1]));
        if !VerQueryValueW(info.as_ptr() as *const _, key.ptr(), &mut p, &mut len).as_bool() || len < 2 {
            return None;
        }
        let s = until_null(std::slice::from_raw_parts(p as *const u16, len as usize));
        Some(s.trim().to_string()).filter(|s| !s.is_empty())
    }
}

/// Closes a program's windows, as its own close button would. It may ask about unsaved work.
/// Returns whether it is gone after a moment.
pub fn close(u: &User) -> bool {
    unsafe extern "system" fn each(h: HWND, pid: LPARAM) -> BOOL {
        let mut p = 0;
        GetWindowThreadProcessId(h, Some(&mut p));
        if p == pid.0 as u32 && IsWindowVisible(h).as_bool() {
            let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        true.into()
    }
    unsafe {
        let h = match open(u, PROCESS_SYNCHRONIZE) {
            OpenState::Live(h) => h,
            OpenState::Gone => return true,
            OpenState::Denied => return false,
        };
        let _ = EnumWindows(Some(each), LPARAM(u.pid as isize));
        let gone = WaitForSingleObject(h, 4000) == WAIT_OBJECT_0;
        let _ = CloseHandle(h);
        gone
    }
}

/// Ends a program at once. Whatever it hadn't saved is lost.
pub fn end(u: &User) -> bool {
    if u.system {
        return false;
    }
    unsafe {
        let OpenState::Live(h) = open(u, PROCESS_SYNCHRONIZE | PROCESS_TERMINATE) else { return false };
        let done = TerminateProcess(h, 1).is_ok() && WaitForSingleObject(h, 3000) == WAIT_OBJECT_0;
        let _ = CloseHandle(h);
        done
    }
}

/// Whether there is a program with this number right now.
pub fn is_running(pid: u32) -> bool {
    unsafe {
        let h = match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(h) => h,
            // What runs as administrator can't be looked at, but it is there.
            Err(e) => return e.code() == ERROR_ACCESS_DENIED.to_hresult(),
        };
        let running = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
        let _ = CloseHandle(h);
        running
    }
}

enum OpenState {
    Live(HANDLE),
    Gone,
    Denied,
}

/// The program, unless it has ended and something else has its number now.
unsafe fn open(u: &User, access: PROCESS_ACCESS_RIGHTS) -> OpenState {
    match OpenProcess(access | PROCESS_QUERY_LIMITED_INFORMATION, false, u.pid) {
        Ok(h) => {
            if started(h) != u.started {
                let _ = CloseHandle(h);
                OpenState::Gone
            } else {
                OpenState::Live(h)
            }
        }
        Err(e) if e.code() == ERROR_INVALID_PARAMETER.to_hresult() => OpenState::Gone,
        Err(_) => OpenState::Denied,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    #[test]
    fn finds_and_ends_the_program_that_holds_a_folder() {
        let dir = std::env::temp_dir().join(format!("locks-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // A command prompt that waits, with this folder as its own.
        let mut child = Command::new("cmd.exe").args(["/c", "pause"]).current_dir(&dir).stdin(Stdio::piped()).stdout(Stdio::null()).creation_flags(0x0800_0000).spawn().unwrap();
        let find = || who(std::slice::from_ref(&dir)).into_iter().find(|u| u.pid == child.id());
        let mut user = None;
        for _ in 0..40 {
            user = find();
            if user.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let user = user.expect("the prompt has the folder open");
        assert!(user.exe.to_lowercase().ends_with("cmd.exe") && !user.name.is_empty(), "{user:?}");
        assert_eq!(user.file, dir);
        let other = User { started: user.started + 1, ..user.clone() };
        assert!(!end(&other), "a program with a different start isn't touched");
        assert!(close(&other), "a replaced pid counts as gone");
        assert!(end(&user));
        let _ = child.wait();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn close_does_not_report_denied_process_as_gone() {
        let sys = User { pid: 4, name: "System".into(), exe: String::new(), system: true, started: 0, file: PathBuf::new() };
        assert!(!close(&sys));
    }
}
