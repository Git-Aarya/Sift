//! Helper processes.
//!
//! Anything heavy or risky runs outside the window: copying, archives and conversions in one
//! helper, and everything that goes through Windows' shell, which loads other companies'
//! extensions, in another. They are this same program with a different job. They start when there
//! is something to do and leave a while after, so their memory goes back to the system, and a
//! crash in one costs a job and never the window.

use std::io::{self, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

use convert::{How, Sheet};
use fileops::bin::Binned;
use fileops::{Answer, Clash, Progress, Retry};
use gfx::FxMap;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use syntax::markdown::Block;

use crate::app::work::spawn;
use crate::app::App;

mod cloud;
pub mod grep;
pub mod shell;
pub mod work;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    /// Copying, archives, conversions, searching inside files.
    Work,
    /// Icons, previews, opening files, context menus.
    Shell,
    /// The same as `Work` at the lowest priority, for keeping the search index fresh.
    Quiet,
}

impl Role {
    const ALL: [Role; 3] = [Role::Work, Role::Shell, Role::Quiet];
    fn arg(self) -> &'static str {
        match self {
            Role::Work => "work",
            Role::Shell => "shell",
            Role::Quiet => "quiet",
        }
    }
    /// Seconds without anything to do before it leaves.
    fn linger(self) -> f64 {
        match self {
            Role::Work => 12.0,
            Role::Shell => 45.0,
            Role::Quiet => 1.0,
        }
    }
}

/// Something to do in a helper.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub enum Ask {
    // For jobs that are running.
    Answer { answer: Answer, all: bool },
    Retry { retry: Retry, all: bool },
    Pause(bool),
    Stop,

    // Jobs.
    Copy { from: Vec<PathBuf>, to: PathBuf },
    Move { from: Vec<PathBuf>, to: PathBuf },
    CopyPairs(Vec<(PathBuf, PathBuf)>),
    MovePairs(Vec<(PathBuf, PathBuf)>),
    Erase(Vec<PathBuf>),
    Bin(Vec<PathBuf>),
    Restore(Vec<Binned>),
    Purge(Vec<Binned>),
    Compress { from: Vec<PathBuf>, to: PathBuf, level: u8, password: Option<String> },
    /// Answers with the paths that are new in there.
    AddToZip { archive: PathBuf, folder: String, from: Vec<PathBuf> },
    ChangeZip { archive: PathBuf, change: archive::Change },
    /// What is in an archive.
    Inside(PathBuf),
    /// Without `to`, each archive goes into its own folder. `inner` picks parts of one archive.
    Extract { archives: Vec<PathBuf>, inner: Vec<String>, to: Option<PathBuf>, password: Option<String> },
    Convert { from: Vec<PathBuf>, ext: String, to: Option<PathBuf>, quality: u8, max_side: Option<u32>, strip: bool },
    Combine { from: Vec<PathBuf>, to: PathBuf, frame_ms: Option<u32> },
    /// Takes a PDF apart: `every` so many pages, or one file with `only` these. Several files go to
    /// a new folder, `to`.
    Split { from: PathBuf, to: Option<PathBuf>, every: usize, only: Vec<usize> },
    Rotate { files: Vec<PathBuf>, turns: u8 },
    /// Whether synced files stay on this PC, or only in the cloud. Without a wish, the sync
    /// program decides.
    Keep { files: Vec<PathBuf>, here: Option<bool> },
    Hash(Vec<PathBuf>),
    Twins { folder: PathBuf, min: u64 },
    /// Files whose contents contain `text`, below `folders`.
    Grep { folders: Vec<PathBuf>, query: String, text: String, most: usize },
    Index { dir: PathBuf, skip: Vec<PathBuf>, drives: Vec<PathBuf>, fresh: bool },

    // Pictures.
    Icon { path: PathBuf, size: u32, dir: bool },
    Thumb { path: PathBuf, size: u32 },
    /// A page of a document or a whole picture, no larger than the given box.
    Look { path: PathBuf, w: u32, h: u32, page: u32 },
    /// Plays a sound from this second on.
    Play { path: PathBuf, from: f64 },
    /// Properties such as length, dimensions and camera.
    Facts { path: PathBuf },
    /// What new names can be made of, for several files at once.
    Details { paths: Vec<PathBuf>, want: Vec<rename::Detail> },
    /// What a file says: text, formatted text or tables. `name` is what it is called, as the file
    /// itself may be a copy. With `from`, only what comes after that many bytes.
    Read { path: PathBuf, name: String, how: How, from: Option<u64>, end: bool },

    // Things Windows does.
    Open { paths: Vec<PathBuf>, verb: String, args: String, dir: Option<PathBuf> },
    OpenWith(PathBuf),
    /// What Windows opens files with that end like this, and what else offers to. The path of a
    /// program asks for its name.
    Openers(Vec<String>),
    /// Everything the start menu can start.
    Programs,
    OpenBy { paths: Vec<PathBuf>, handler: String },
    Menu { paths: Vec<PathBuf>, x: i32, y: i32, more: bool },
    Properties(Vec<PathBuf>),
    /// Through Windows' own copy window, which can ask for administrator rights.
    Classic { op: Classic, pairs: Vec<(PathBuf, PathBuf)> },
    Link { target: PathBuf, at: PathBuf },
    Resolve(PathBuf),
    Wallpaper(PathBuf),
    Eject(PathBuf),
    /// Computers in the network.
    Nearby,
    /// Lets Windows ask for an account on another computer.
    SignIn(PathBuf),
    /// Gives a shared folder a letter, and takes it back.
    MapDrive(Option<PathBuf>),
    Unmap(PathBuf),
    /// What Windows knows about this program, and what it should know.
    Windows(Wish),
    /// Folders for the menu of the program's button in the taskbar: a name, a place, and the
    /// number of one of Windows' icons.
    Taskbar(Vec<(String, String, i32)>),
}

/// What Windows should do about this program.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wish {
    /// Nothing, only say how things are.
    Look,
    Turn(integrate::Way, bool),
    /// The keys on the shortcut in the Start menu, as a shortcut file has them.
    Keys(u16),
    Install,
    Remove { settings: bool },
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Classic {
    Copy,
    Move,
    Rename,
    Delete,
    NewFolder,
}

/// What stands in the way of a job, for something that people can do about it.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    Denied,
    InUse,
    /// There is no room left.
    Full,
    Other,
}

/// What a helper says back.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub enum Tell {
    Progress { p: Progress, now: String },
    Clash(Clash),
    Trouble { path: PathBuf, text: String, why: Why },
    /// Files with the same contents.
    Same { size: u64, files: Vec<PathBuf> },
    /// Files that matched a search of their contents, with the line it was found on.
    Match { path: PathBuf, line: u32, text: String },
    /// The finished job. Always the last thing said about it.
    Done(Outcome),
    /// Pixels follow as the blob.
    Picture { w: u32, h: u32, pages: u32 },
    /// There is no picture, or with `later` maybe only not yet.
    NoPicture { later: bool },
    /// Which second a sound is at, and how many there are.
    Playing { at: f64, of: f64 },
    Facts(Vec<(String, String)>),
    /// One list for each file, with as many texts as details were asked for. Empty is unknown.
    Details(Vec<Vec<String>>),
    Read(Reading),
    /// The blob has a list of everything in an archive.
    Inside,
    Handlers(Vec<Handler>),
    /// For each ending the program that Windows takes, and all that offer themselves.
    Openers(Vec<(String, String, Vec<Handler>)>),
    /// The command someone chose in Windows' own menu that only this app can do.
    Verb(String),
    /// How things are after a [`Wish`], and what went wrong with it.
    Windows { state: integrate::State, wrong: Option<String> },
    /// The helper is gone, and with it the job.
    Gone,
}

/// What is in a file, for someone who only looks at it.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Reading {
    pub words: Words,
    /// How large the file is, and which part of it this is.
    pub size: u64,
    pub from: u64,
    pub to: u64,
    /// The other way it can be shown.
    pub other: Option<How>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub enum Words {
    /// The blob starts with this many bytes of text. What its parts are comes after them.
    Text { lang: Option<String>, len: usize },
    Page(Vec<Block>),
    Table(Vec<Sheet>),
    /// Nothing anyone could read.
    Nothing,
    /// The file was started over, so what was read before is out of date.
    Over,
    Wrong(String),
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Handler {
    pub id: String,
    pub name: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Outcome {
    /// What each item became, as (source, result).
    pub done: Vec<(PathBuf, PathBuf)>,
    /// Files that went into folders that were already there.
    pub merged: Vec<(PathBuf, PathBuf)>,
    pub binned: Vec<Binned>,
    pub replaced: u64,
    pub skipped: u64,
    pub files: u64,
    pub bytes: u64,
    pub failed: Vec<Failure>,
    pub stopped: bool,
    /// The Recycle Bin can't take these, so the only way is to delete them for good.
    pub no_bin: bool,
    /// An archive wants a password. True when the one given was wrong.
    pub password: Option<bool>,
    /// Checksums: file, algorithm, value.
    pub sums: Vec<(PathBuf, String, String)>,
}

impl Outcome {
    /// What came of something when the helper was gone before it could say anything.
    pub fn unanswered() -> Self {
        let text = "Windows didn\u{2019}t answer. Please try that again.".into();
        Self { failed: vec![Failure { path: PathBuf::new(), text, denied: false }], ..Self::default() }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Failure {
    pub path: PathBuf,
    pub text: String,
    /// Windows refused, so administrator rights may help.
    pub denied: bool,
}

/// One message on the way: the JSON, then whatever bytes belong to it.
pub fn write<T: Serialize>(w: &mut impl Write, id: u32, msg: &T, blob: &[u8]) -> io::Result<()> {
    let json = serde_json::to_vec(msg)?;
    let mut out = Vec::with_capacity(12 + json.len());
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(&(blob.len() as u32).to_le_bytes());
    out.extend_from_slice(&json);
    w.write_all(&out)?;
    w.write_all(blob)?;
    w.flush()
}

const MAX_JSON: u32 = 64 << 20;
const MAX_BLOB: u32 = 512 << 20;

pub fn read<T: DeserializeOwned>(r: &mut impl Read) -> io::Result<(u32, T, Vec<u8>)> {
    let mut head = [0u8; 12];
    r.read_exact(&mut head)?;
    let n = |i: usize| u32::from_le_bytes(head[i..i + 4].try_into().unwrap());
    let (json_len, blob_len) = (n(4), n(8));
    if json_len > MAX_JSON || blob_len > MAX_BLOB {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "helper message too large"));
    }
    let part = |r: &mut dyn Read, len: u32| {
        let mut v = vec![0u8; len as usize];
        r.read_exact(&mut v).map(|_| v)
    };
    let json = part(r, json_len)?;
    let blob = part(r, blob_len)?;
    Ok((n(0), serde_json::from_slice(&json)?, blob))
}

/// Hears what a helper says about one request. Returns whether more will come.
pub type Heard = Box<dyn FnMut(&mut App, Tell, Vec<u8>) -> bool>;

struct Live {
    /// None when it isn't a process, as in tests.
    child: Option<Child>,
    input: Box<dyn Write>,
}

#[derive(Default)]
pub struct Helper {
    live: Option<Live>,
    /// Counts starts, so the last words of an old process aren't mistaken for the new one's.
    run: u32,
    waiting: FxMap<u32, Heard>,
    /// When it last had something to do.
    since: f64,
}

#[derive(Default)]
pub struct Helpers {
    all: [Helper; 3],
    next: u32,
}

impl App {
    /// Gives a helper something to do. `heard` gets everything it says about it. Returns the
    /// number to refer to it by.
    pub fn ask(&mut self, role: Role, ask: Ask, heard: impl FnMut(&mut App, Tell, Vec<u8>) -> bool + 'static) -> u32 {
        self.helpers.next += 1;
        let id = self.helpers.next;
        self.helpers.all[role as usize].waiting.insert(id, Box::new(heard));
        if !self.tell_helper(role, id, &ask) {
            // Told in a moment and not right here, as the caller doesn't expect an answer yet.
            self.work.tx.send(move |app| app.heard(role, None, id, Tell::Gone, Vec::new()));
        }
        id
    }

    /// Says something about a request that is already running.
    pub fn tell_helper(&mut self, role: Role, id: u32, ask: &Ask) -> bool {
        #[cfg(test)]
        if !crate::app::random::may(ask) {
            return false;
        }
        let now = self.ui.now;
        let h = &mut self.helpers.all[role as usize];
        h.since = now;
        let about = matches!(ask, Ask::Stop | Ask::Pause(_) | Ask::Answer { .. } | Ask::Retry { .. });
        if h.live.is_none() && about {
            return false;
        }
        let fail_others = |h: &Helper, tx: &crate::app::work::Tx| {
            // Queue Tell::Gone for older requests whose dead helper will be ignored once `run` advances.
            for old in h.waiting.keys().copied().filter(|&k| k != id) {
                tx.send(move |app| app.heard(role, None, old, Tell::Gone, Vec::new()));
            }
        };
        if h.live.is_none() {
            fail_others(h, &self.work.tx);
            h.run += 1;
            h.live = start(role, h.run, &self.work.tx);
        }
        let Some(live) = &mut h.live else { return false };
        if write(&mut live.input, id, ask, &[]).is_ok() {
            return true;
        }
        // It died since the last time. Try once more with a new one, unless the request had
        // already started there.
        if about {
            return false;
        }
        fail_others(h, &self.work.tx);
        h.run += 1;
        h.live = start(role, h.run, &self.work.tx);
        h.live.as_mut().is_some_and(|l| write(&mut l.input, id, ask, &[]).is_ok())
    }

    /// Takes a request back. Nothing more is heard about it.
    pub fn forget(&mut self, role: Role, id: u32) {
        self.helpers.all[role as usize].waiting.remove(&id);
        self.tell_helper(role, id, &Ask::Stop);
    }

    fn heard(&mut self, role: Role, run: Option<u32>, id: u32, tell: Tell, blob: Vec<u8>) {
        let now = self.ui.now;
        let h = &mut self.helpers.all[role as usize];
        if run.is_some_and(|r| r != h.run) {
            return;
        }
        h.since = now;
        let gone = matches!(tell, Tell::Gone);
        if let Some(mut f) = h.waiting.remove(&id) {
            if f(self, tell, blob) && !gone {
                self.helpers.all[role as usize].waiting.insert(id, f);
            }
        }
    }

    fn helper_ended(&mut self, role: Role, run: u32) {
        let h = &mut self.helpers.all[role as usize];
        if h.run != run {
            return;
        }
        if let Some(mut c) = h.live.take().and_then(|l| l.child) {
            let _ = c.wait();
        }
        let left: Vec<u32> = h.waiting.keys().copied().collect();
        for id in left {
            self.heard(role, None, id, Tell::Gone, Vec::new());
        }
    }

    /// Lets helpers go that have had nothing to do for a while. Returns when to look again.
    pub fn rest_helpers(&mut self, now: f64) -> Option<f64> {
        let mut next: Option<f64> = None;
        for role in Role::ALL {
            let h = &mut self.helpers.all[role as usize];
            if h.live.is_none() || !h.waiting.is_empty() {
                continue;
            }
            let at = h.since + role.linger();
            if now >= at {
                // Closing its input is how a helper learns that it can go.
                h.run += 1;
                if let Some(l) = h.live.take() {
                    drop(l.input);
                }
            } else {
                next = Some(next.map_or(at, |n| n.min(at)));
            }
        }
        next
    }

    /// Lets a helper go now, whatever it is doing.
    pub fn rest_role(&mut self, role: Role) {
        let h = &mut self.helpers.all[role as usize];
        h.run += 1;
        h.waiting.clear();
        if let Some(mut l) = h.live.take() {
            drop(l.input);
            if let Some(c) = &mut l.child {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }

    pub fn helper_pid(&self, role: Role) -> Option<u32> {
        self.helpers.all[role as usize].live.as_ref()?.child.as_ref().map(Child::id)
    }
}

fn start(role: Role, run: u32, tx: &crate::app::work::Tx) -> Option<Live> {
    #[cfg(test)]
    return if role == Role::Shell { None } else { on_a_thread(role, run, tx) };
    #[cfg(not(test))]
    start_process(role, run, tx)
}

#[cfg_attr(test, allow(dead_code))]
fn start_process(role: Role, run: u32, tx: &crate::app::work::Tx) -> Option<Live> {
    const NO_WINDOW: u32 = 0x0800_0000;
    let exe = std::env::current_exe().ok()?;
    let mut child = Command::new(exe).args(["--helper", role.arg()]).stdin(Stdio::piped()).stdout(Stdio::piped()).creation_flags(NO_WINDOW).spawn().ok()?;
    let (input, output) = (child.stdin.take()?, child.stdout.take()?);
    listen(output, role, run, tx);
    Some(Live { child: Some(child), input: Box::new(input) })
}

/// Passes on everything a helper says.
fn listen(mut output: impl Read + Send + 'static, role: Role, run: u32, tx: &crate::app::work::Tx) {
    let tx = tx.clone();
    spawn("helper", move || {
        while let Ok((id, tell, blob)) = read::<Tell>(&mut output) {
            tx.send(move |app| app.heard(role, Some(run), id, tell, blob));
        }
        tx.send(move |app| app.helper_ended(role, run));
    });
}

/// Tests have no program to start, so what works on files does it on a thread of theirs.
#[cfg(test)]
fn on_a_thread(role: Role, run: u32, tx: &crate::app::work::Tx) -> Option<Live> {
    let ((asks, input), (output, tells)) = (io::pipe().ok()?, io::pipe().ok()?);
    let out = Out(std::sync::Mutex::new(std::os::windows::io::OwnedHandle::from(tells).into()));
    spawn("helper", move || work::serve(asks, std::sync::Arc::new(out)));
    listen(output, role, run, tx);
    Some(Live { child: None, input: Box::new(input) })
}

/// The program as a helper. Returns when the window that started it is done with it.
pub fn run(role: &str) {
    match role {
        "work" => work::run(false),
        "quiet" => work::run(true),
        "shell" => shell::run(),
        _ => {}
    }
}

/// Ends this process at once. Leaving the ordinary way gives everything that was loaded, such as
/// drivers and other programs' extensions, a chance to clean up and to get stuck doing it.
fn leave() -> ! {
    unsafe {
        let _ = windows::Win32::System::Threading::TerminateProcess(windows::Win32::System::Threading::GetCurrentProcess(), 0);
    }
    std::process::abort()
}

/// The way back to the window, shared by all threads of a helper.
pub struct Out(std::sync::Mutex<std::fs::File>);

impl Out {
    fn new() -> Self {
        use std::os::windows::io::AsHandle;
        use windows::Win32::Foundation::{CloseHandle, DuplicateHandle, SetHandleInformation, DUPLICATE_SAME_ACCESS, HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT};
        use windows::Win32::System::Threading::GetCurrentProcess;
        use windows::Win32::Storage::FileSystem::{
            CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        };
        use windows::Win32::System::Console::{GetStdHandle, SetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};

        // Not `stdout()` itself, which would look for line breaks in the pixels.
        let h = io::stdout().as_handle().try_clone_to_owned().expect("a helper is started with pipes");
        unsafe {
            // Keep child processes from inheriting our framing pipes, and point stdout at NUL so
            // stray output from loaded shell extensions or codecs can't corrupt frames.
            for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE] {
                if let Ok(orig) = GetStdHandle(which) {
                    if !orig.is_invalid() {
                        let _ = SetHandleInformation(orig, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
                    }
                }
            }
            let old_out = GetStdHandle(STD_OUTPUT_HANDLE).ok();
            if let Ok(nul) = CreateFileW(
                windows::core::w!("NUL"),
                FILE_GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            ) {
                if SetStdHandle(STD_OUTPUT_HANDLE, nul).is_ok() {
                    if let Some(orig) = old_out.filter(|o| !o.is_invalid() && *o != nul) {
                        let _ = CloseHandle(orig);
                        // C libraries remember the number of the handle. The next file to be opened
                        // would get it, so something that leads nowhere has to have it first.
                        let again = || {
                            let (me, mut h) = (GetCurrentProcess(), HANDLE::default());
                            DuplicateHandle(me, nul, me, &mut h, 0, false, DUPLICATE_SAME_ACCESS).ok().map(|()| h)
                        };
                        for _ in 0..64 {
                            if again().is_none_or(|h| h == orig) {
                                break;
                            }
                        }
                    }
                } else {
                    let _ = CloseHandle(nul);
                }
            }
        }
        Self(std::sync::Mutex::new(h.into()))
    }
    pub fn say(&self, id: u32, tell: &Tell) {
        self.say_with(id, tell, &[]);
    }
    pub fn say_with(&self, id: u32, tell: &Tell, blob: &[u8]) {
        let _ = write(&mut *self.0.lock().unwrap(), id, tell, blob);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_the_trip() {
        let mut pipe = Vec::new();
        write(&mut pipe, 7, &Ask::Copy { from: vec!["C:\\a b\\é夏.txt".into()], to: "D:\\".into() }, &[]).unwrap();
        write(&mut pipe, 8, &Tell::Picture { w: 1, h: 2, pages: 0 }, &[1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        let mut r = &pipe[..];
        let (id, ask, _) = read::<Ask>(&mut r).unwrap();
        assert_eq!(id, 7);
        assert!(matches!(ask, Ask::Copy { from, .. } if from[0] == PathBuf::from("C:\\a b\\é夏.txt")));
        let (id, _, blob) = read::<Tell>(&mut r).unwrap();
        assert_eq!((id, blob.len()), (8, 8));
        assert!(read::<Tell>(&mut r).is_err(), "nothing left");
    }

    #[test]
    fn oversized_frames_are_refused() {
        let mut head = Vec::new();
        for n in [1u32, MAX_JSON + 1, 0] {
            head.extend_from_slice(&n.to_le_bytes());
        }
        let err = read::<Tell>(&mut &head[..]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        head.clear();
        for n in [1u32, 2, MAX_BLOB + 1] {
            head.extend_from_slice(&n.to_le_bytes());
        }
        let err = read::<Tell>(&mut &head[..]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
