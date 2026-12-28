//! Starts scripts and programs, collects what they print, and ends them with all they started.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::windows::{ffi::OsStringExt, io::{AsHandle, AsRawHandle}, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use connect::Cancel;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::{
    Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL},
    Storage::FileSystem::SearchPathW,
    System::{Com::CoCreateGuid, IO::CancelIoEx, JobObjects::*, Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE}, Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED}},
    UI::Shell::CommandLineToArgvW,
};

use crate::config::{Script, ScriptKind::*};
use crate::sys::reg;

const LIMIT: usize = 1024 * 1024;
pub const NO_PYTHON: &str = "Python was not found";
const PS: &str = r#"[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$OutputEncoding = [Console]::OutputEncoding
$ErrorActionPreference = 'Stop'
$files = @([IO.File]::ReadAllLines($env:SIFT_FILES))
$file = $files[0]
$folder = $env:SIFT_FOLDER
. "$PSScriptRoot\script.ps1" @files
if (!$? -and !$LASTEXITCODE) { exit 1 }
exit $LASTEXITCODE
"#;
const PY: &str = r#"import os, runpy, sys
with open(os.environ['SIFT_FILES'], encoding='utf-8') as source:
    files = source.read().splitlines()
script = os.path.join(os.path.dirname(__file__), 'script.py')
sys.argv = [script, *files]
runpy.run_path(script, init_globals=dict(files=files, file=files[0], folder=os.environ['SIFT_FOLDER']), run_name='__main__')
"#;

pub struct Temp(pub PathBuf);
impl Temp {
    pub fn new() -> io::Result<Self> {
        let id = unsafe { CoCreateGuid() }.map_err(io::Error::other)?;
        let path = std::env::temp_dir().join(format!("Sift-{id:?}"));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}
impl Drop for Temp {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
}

fn python() -> Option<PathBuf> {
    let usable = |p: &PathBuf| p.is_absolute() && !p.components().any(|part| part.as_os_str().eq_ignore_ascii_case("WindowsApps")) && p.is_file();
    if let Some(path) = std::env::var_os("PATH") {
        if let Some(py) = std::env::split_paths(&path).map(|d| d.join("py.exe")).find(usable) {
            return Some(py);
        }
    }
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let key = r"SOFTWARE\Python\PythonCore";
        for version in reg::subkeys(hive, key).into_iter().rev() {
            let base = format!(r"{key}\{version}\InstallPath");
            let exe = reg::text(hive, &base, "ExecutablePath").map(PathBuf::from)
                .or_else(|| reg::text(hive, &base, "").map(|d| Path::new(&d).join("python.exe")));
            if let Some(p) = exe.filter(usable) { return Some(p); }
        }
    }
    None
}

// Split first. Neither quotes nor placeholder names in the paths get interpreted.
pub fn arguments(text: &str, files: &[PathBuf], folder: &Path) -> io::Result<Vec<String>> {
    let line: Vec<u16> = format!("app {text}\0").encode_utf16().collect();
    let mut n = 0;
    let mut result = Vec::new();
    unsafe {
        let ptr = CommandLineToArgvW(PCWSTR(line.as_ptr()), &mut n);
        if ptr.is_null() { return Err(io::Error::last_os_error()); }
        for raw in std::slice::from_raw_parts(ptr, n as usize).iter().skip(1) {
            let arg = String::from_utf16_lossy(raw.as_wide());
            let many = arg.contains("{files}");
            for path in files.iter().take(if many { files.len() } else { 1 }) {
                let mut expanded = String::new();
                let mut rest = arg.as_str();
                while let Some((before, tail)) = rest.split_once('{') {
                    expanded.push_str(before);
                    let (value, len) = if tail.starts_with("files}") { (path.as_os_str(), 6) }
                        else if tail.starts_with("file}") { (files[0].as_os_str(), 5) }
                        else if tail.starts_with("folder}") { (folder.as_os_str(), 7) }
                        else if tail.starts_with("name}") { (files[0].file_stem().unwrap_or_default(), 5) }
                        else if tail.starts_with("ext}") { (files[0].extension().unwrap_or_default(), 4) }
                        else { expanded.push('{'); rest = tail; continue };
                    expanded.push_str(&value.to_string_lossy());
                    rest = &tail[len..];
                }
                expanded.push_str(rest);
                result.push(expanded);
            }
        }
        let _ = LocalFree(Some(HLOCAL(ptr.cast())));
    }
    Ok(result)
}

pub fn command(s: &Script, temp: &Temp, files: &[PathBuf], folder: &Path) -> io::Result<Command> {
    let d = &temp.0;
    let list = d.join("files.txt");
    let mut paths = String::new();
    for p in files {
        paths.push_str(p.to_str().ok_or_else(|| io::Error::other("The file name is not valid Unicode"))?);
        paths.push('\n');
    }
    fs::write(&list, paths)?;
    let mut cmd = match s.kind {
        PowerShell => {
            fs::write(d.join("script.ps1"), format!("\u{feff}{}", s.text))?;
            fs::write(d.join("wrapper.ps1"), PS)?;
            let root = std::env::var_os("SystemRoot").ok_or_else(|| io::Error::other("Windows folder not found"))?;
            let mut c = Command::new(Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"));
            c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"]).arg(d.join("wrapper.ps1"));
            c
        }
        Python => {
            let mut c = Command::new(python().ok_or_else(|| io::Error::other(NO_PYTHON))?);
            fs::write(d.join("script.py"), &s.text)?;
            fs::write(d.join("wrapper.py"), PY)?;
            c.env("PYTHONUTF8", "1").env("PYTHONUNBUFFERED", "1").arg(d.join("wrapper.py"));
            c
        }
        Cmd => {
            let path = d.join("script.cmd");
            fs::write(&path, format!("@chcp 65001 >nul\r\n{}", s.text))?;
            let mut c = Command::new(path);
            c.args(files);
            c
        }
        Program => {
            let path = Path::new(s.program.trim().trim_matches('"'));
            if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat")) {
                return Err(io::Error::other("Choose an executable program or use the Command Prompt tab"));
            }
            let mut c = Command::new(path);
            c.args(arguments(&s.args, files, folder)?);
            c
        }
    };
    cmd.current_dir(folder).env("SIFT_FILES", list).env("SIFT_FOLDER", folder);
    Ok(cmd)
}

// Absolute line offsets stay valid as old bytes fall off the front.
#[derive(Default)]
pub struct Log {
    bytes: VecDeque<u8>,
    ends: VecDeque<usize>,
    pub written: usize,
}
impl Log {
    pub fn append(&mut self, data: &[u8]) {
        self.ends.extend(memchr::memchr_iter(b'\n', data).map(|i| self.written + i + 1));
        self.written += data.len();
        self.bytes.extend(data);
        self.bytes.drain(..self.bytes.len().saturating_sub(LIMIT));
        while self.ends.front().is_some_and(|&i| i <= self.written.saturating_sub(LIMIT)) { self.ends.pop_front(); }
    }
    pub fn count(&self) -> usize { self.ends.len() + usize::from(self.ends.back() != Some(&self.written)) }
    pub fn lines(&self, start: usize, end: usize) -> String {
        let base = self.written - self.bytes.len();
        let offset = |n| if n == 0 { 0 } else { self.ends.get(n - 1).copied().unwrap_or(self.written) - base };
        let bytes: Vec<_> = self.bytes.range(offset(start)..offset(end)).copied().collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }
    pub fn text(&self) -> String { self.lines(0, self.count()) }
    pub fn last_line(&self) -> String {
        let end = self.bytes.iter().rposition(|b| !b.is_ascii_whitespace()).map_or(0, |i| i + 1);
        let start = self.bytes.range(..end).rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        let bytes: Vec<_> = self.bytes.range(start..end).take(640).copied().collect();
        String::from_utf8_lossy(&bytes).chars().take(160).collect()
    }
}

pub type Output = Arc<Mutex<Log>>;
fn read(mut pipe: impl Read + Send + 'static, log: Output) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut buf = [0; 16384];
        while let Ok(n) = pipe.read(&mut buf) {
            if n == 0 { break; }
            if let Ok(mut l) = log.lock() { l.append(&buf[..n]); }
        }
    })
}

/// Whether a program opens a window of its own, instead of writing what it has to say.
pub fn has_window(program: &Path) -> bool {
    let name = HSTRING::from(program);
    let mut found = [0u16; 1024];
    let n = unsafe { SearchPathW(None, &name, w!(".exe"), Some(&mut found), None) } as usize;
    let path = if n == 0 || n >= found.len() { program.to_path_buf() } else { PathBuf::from(OsString::from_wide(&found[..n])) };
    let kind = || -> io::Result<u16> {
        let mut f = fs::File::open(&path)?;
        let mut at = [0u8; 4];
        f.seek(SeekFrom::Start(0x3c))?;
        f.read_exact(&mut at)?;
        // The subsystem has the same place in programs for 32 and 64 bits.
        f.seek(SeekFrom::Start(u64::from(u32::from_le_bytes(at)) + 92))?;
        let mut kind = [0u8; 2];
        f.read_exact(&mut kind)?;
        Ok(u16::from_le_bytes(kind))
    };
    // Store apps can be started by a name that nobody may read. Nearly all of them have a window.
    path.is_absolute() && kind().map_or(true, |k| k == 2)
}

/// Starts a program that has a window. It belongs to nobody from then on.
pub fn opens(s: &Script, cmd: &mut Command) -> io::Result<bool> {
    if s.kind != Program || !has_window(Path::new(cmd.get_program())) {
        return Ok(false);
    }
    cmd.env_remove("SIFT_FILES").env_remove("SIFT_FOLDER").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    Ok(true)
}

/// Everything a script starts belongs to it, and ends with it: when it is stopped, and when Sift
/// goes away in the middle.
struct Job(HANDLE);
impl Drop for Job {
    fn drop(&mut self) { unsafe { let _ = CloseHandle(self.0); } }
}
impl Job {
    fn new() -> windows::core::Result<Self> {
        let job = Self(unsafe { CreateJobObjectW(None, None)? });
        job.limit(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)?;
        Ok(job)
    }
    fn limit(&self, flags: JOB_OBJECT_LIMIT) -> windows::core::Result<()> {
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = flags;
        unsafe { SetInformationJobObject(self.0, JobObjectExtendedLimitInformation, &info as *const _ as *const _, std::mem::size_of_val(&info) as u32) }
    }
    /// The script is done. What it opened, such as an editor, stays.
    fn release(self) {
        let _ = self.limit(JOB_OBJECT_LIMIT(0));
    }
}

// Command keeps the process handle but drops its primary thread handle.
#[link(name = "ntdll")]
extern "system" { fn NtResumeProcess(process: HANDLE) -> i32; }

pub fn execute(mut cmd: Command, log: &Output, stop: &Cancel, mut tick: impl FnMut()) -> io::Result<i32> {
    let job = Job::new().map_err(io::Error::other)?;
    // Assign before the very first instruction, so even an immediate child belongs to the job.
    let mut child = cmd.creation_flags((CREATE_NO_WINDOW | CREATE_SUSPENDED).0)
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let handle = HANDLE(child.as_raw_handle());
    unsafe {
        if let Err(e) = AssignProcessToJobObject(job.0, handle) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other(e));
        }
        if NtResumeProcess(handle) < 0 { return Err(io::Error::other("Could not start the process")); }
    }
    let out = child.stdout.take().ok_or_else(|| io::Error::other("Missing output pipe"))?;
    let err = child.stderr.take().ok_or_else(|| io::Error::other("Missing error pipe"))?;
    let pipes = [out.as_handle().try_clone_to_owned()?, err.as_handle().try_clone_to_owned()?];
    let readers = [read(out, log.clone()), read(err, log.clone())];
    let code = loop {
        if stop.is_cancelled() {
            drop(job);
            child.wait()?;
            break -1;
        }
        if let Some(status) = child.try_wait()? {
            job.release();
            break status.code().unwrap_or(-1);
        }
        tick();
        std::thread::sleep(Duration::from_millis(25));
    };
    // What it opened may have the same pipes and live for hours. Nobody waits for that.
    let ended = Instant::now();
    for (r, pipe) in readers.iter().zip(&pipes) {
        while !r.is_finished() {
            if ended.elapsed() > Duration::from_millis(400) {
                unsafe { let _ = CancelIoEx(HANDLE(pipe.as_raw_handle()), None); }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    Ok(code)
}
