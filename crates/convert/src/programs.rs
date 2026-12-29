//! Finding programs that can convert things, and running them so that they can always be stopped.

use std::ffi::{OsStr, OsString};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use std::{fs, io};

use windows::core::{HSTRING, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::Registry::*;

use super::{bad, Control, Error, Options, Quality, Result, Tools};

/// A text from the registry. An empty name is the key's own value.
pub fn text(root: HKEY, key: &str, name: &str) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
    let r = unsafe { RegGetValueW(root, &HSTRING::from(key), &HSTRING::from(name), flags, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len)) };
    let s = String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1).min(buf.len())]);
    (r.is_ok() && !s.is_empty()).then_some(s)
}

/// Where a program said it was installed.
fn installed(exe: &str) -> Option<PathBuf> {
    let key = format!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\App Paths\\{exe}");
    let p = text(HKEY_LOCAL_MACHINE, &key, "").or_else(|| text(HKEY_CURRENT_USER, &key, ""))?;
    let p = PathBuf::from(p.trim_matches('"'));
    (p.is_absolute() && p.is_file()).then_some(p)
}

/// Store packages of this user whose names start with one of these.
fn packages(names: &[&str]) -> Vec<bool> {
    let mut found = vec![false; names.len()];
    let key = "Software\\Classes\\Local Settings\\Software\\Microsoft\\Windows\\CurrentVersion\\AppModel\\Repository\\Packages";
    let mut h = HKEY::default();
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(key), None, KEY_READ, &mut h).is_err() {
            return found;
        }
        let mut buf = [0u16; 256];
        for i in 0.. {
            let mut len = buf.len() as u32;
            if RegEnumKeyExW(h, i, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None).is_err() {
                break;
            }
            let name = String::from_utf16_lossy(&buf[..len as usize]);
            for (f, n) in found.iter_mut().zip(names) {
                *f |= name.starts_with(n);
            }
        }
        let _ = RegCloseKey(h);
    }
    found
}

pub fn find() -> Tools {
    let libreoffice = ["SOFTWARE\\LibreOffice\\UNO\\InstallPath", "SOFTWARE\\WOW6432Node\\LibreOffice\\UNO\\InstallPath"].iter().find_map(|k| {
        let p = PathBuf::from(text(HKEY_LOCAL_MACHINE, k, "")?).join("soffice.exe");
        (p.is_absolute() && p.is_file()).then_some(p)
    });
    // Only full paths count, so a program that happens to lie in the current folder never runs.
    let ffmpeg = std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).filter(|d| d.is_absolute()).map(|d| d.join("ffmpeg.exe")).find(|p| p.is_file()));
    let p = packages(&["Microsoft.WebpImageExtension", "Microsoft.HEIFImageExtension", "Microsoft.HEVCVideoExtension", "Microsoft.AV1VideoExtension", "Microsoft.RawImageExtension"]);
    Tools {
        word: installed("Winword.exe").is_some(),
        excel: installed("excel.exe").is_some(),
        powerpoint: installed("powerpnt.exe").is_some(),
        libreoffice,
        edge: installed("msedge.exe"),
        ffmpeg,
        webp: p[0],
        heic: p[1] && p[2],
        avif: p[1] && p[3],
        raw: p[4],
    }
}

/// Everything started inside ends when this does.
struct Job(HANDLE);
impl Job {
    fn new() -> Result<Self> {
        unsafe {
            let j = Self(CreateJobObjectW(None, None)?);
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(j.0, JobObjectExtendedLimitInformation, &info as *const _ as *const _, std::mem::size_of_val(&info) as u32)?;
            Ok(j)
        }
    }
}
impl Job {
    /// Whether anything in it is still running.
    fn is_busy(&self) -> bool {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        let size = std::mem::size_of_val(&info) as u32;
        unsafe { QueryInformationJobObject(Some(self.0), JobObjectBasicAccountingInformation, &mut info as *mut _ as *mut _, size, None) }.is_ok() && info.ActiveProcesses > 0
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// How long helpers that a program leaves behind get. Edge leaves some behind on purpose.
const LINGER: Duration = Duration::from_secs(60);

/// Whether there is no more waiting for a program that ended a while ago.
fn over(busy: bool, ended: Duration, linger: Duration) -> bool {
    !busy || ended > linger
}

/// Runs a program to its end. `line` gets each line it prints. Stops it on cancel, or when it
/// takes longer than `most`. What it started gets `linger` to finish after it.
fn run(exe: &Path, args: &[OsString], dir: &Path, most: Duration, linger: Duration, c: &Control, mut line: impl FnMut(&str)) -> Result<bool> {
    const NO_WINDOW: u32 = 0x0800_0000;
    let job = Job::new()?;
    let mut child = Command::new(exe).args(args).current_dir(dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(NO_WINDOW).spawn()?;
    if let Err(e) = unsafe { AssignProcessToJobObject(job.0, HANDLE(child.as_raw_handle())) } {
        let _ = child.kill();
        return Err(e.into());
    }
    let out = child.stdout.take().ok_or_else(bad)?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use io::BufRead;
        for l in io::BufReader::new(out).lines().map_while(io::Result::ok) {
            if tx.send(l).is_err() {
                break;
            }
        }
    });
    let start = Instant::now();
    let mut ended = None;
    loop {
        while let Ok(l) = rx.try_recv() {
            line(&l);
        }
        if ended.is_none() {
            ended = child.try_wait()?.map(|s| (s.success(), Instant::now()));
        }
        // It can leave the work to another one that it started, which ends together with the job.
        if let Some((well, _)) = ended.filter(|e| over(job.is_busy(), e.1.elapsed(), linger)) {
            return Ok(well);
        }
        c.check()?;
        if start.elapsed() > most {
            return Err(Error::Other("This took too long, so it was stopped.".into()));
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

fn arg(name: &str, value: &OsStr) -> OsString {
    let mut s = OsString::from(name);
    s.push(value);
    s
}

/// A path the way web addresses spell it.
fn url(p: &Path) -> String {
    let mut out = String::from("file:///");
    for b in p.to_string_lossy().replace('\\', "/").bytes() {
        if b.is_ascii_alphanumeric() || b"/:-_.~()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A copy of a web page that can't run scripts, since it can come from anywhere. Its pictures are
/// still found where they were.
fn harmless(src: &Path, dir: &Path) -> Result<PathBuf> {
    let html = super::decode_text(&fs::read(src)?);
    let at = beginning(&html);
    let rules = format!("<base href=\"{}/\"><meta http-equiv=\"Content-Security-Policy\" content=\"script-src 'none'; object-src 'none'; frame-src 'none'; form-action 'none'\">", url(super::parent(src)));
    let copy = dir.join("page.html");
    fs::write(&copy, format!("\u{feff}{}{rules}{}", &html[..at], &html[at..]))?;
    Ok(copy)
}

/// Where a page begins: behind the line that says what kind of page it is, and comments before that.
/// Rules only count when nothing at all comes before them, and never inside of a comment.
fn beginning(html: &str) -> usize {
    let mut at = 0;
    loop {
        let rest = html[at..].trim_start_matches([' ', '\t', '\n', '\r', '\x0c']);
        let i = html.len() - rest.len();
        if let Some(b) = rest.strip_prefix("<!--") {
            // The way browsers read them, which is not how they are meant to be written.
            let end = match b {
                b if b.starts_with('>') => Some(1),
                b if b.starts_with("->") => Some(2),
                b => ["-->", "--!>"].iter().filter_map(|e| Some(b.find(e)? + e.len())).min(),
            };
            let Some(end) = end else { return at };
            at = i + 4 + end;
        } else if rest.get(..9).is_some_and(|d| d.eq_ignore_ascii_case("<!doctype")) {
            return rest.find('>').map_or(at, |e| i + e + 1);
        } else {
            return at;
        }
    }
}

/// Prints a web page to a PDF. Scripts are off and there is no network.
pub fn edge(src: &Path, dir: &Path, out: &Path, t: &Tools, c: &Control) -> Result<()> {
    let exe = t.edge.as_ref().ok_or_else(|| Error::Missing("This needs Microsoft Edge.".into()))?;
    (c.progress)(-1.0);
    let page = harmless(&std::path::absolute(src)?, dir)?;
    let args = [
        "--headless=new".into(),
        "--disable-gpu".into(),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        "--disable-extensions".into(),
        "--disable-sync".into(),
        "--disable-background-networking".into(),
        "--disable-component-update".into(),
        "--host-resolver-rules=MAP * ~NOTFOUND".into(),
        "--no-pdf-header-footer".into(),
        arg("--user-data-dir=", dir.join("profile").as_os_str()),
        arg("--print-to-pdf=", out.as_os_str()),
        url(&page).into(),
    ];
    run(exe, &args, dir, Duration::from_secs(120), LINGER, c, |_| {})?;
    if ends_pdf(&fs::read(out).unwrap_or_default()) {
        return Ok(());
    }
    Err(Error::Other("Microsoft Edge couldn\u{2019}t print this page.".into()))
}

/// A PDF says where it ends.
fn ends_pdf(b: &[u8]) -> bool {
    b[b.len().saturating_sub(64)..].windows(5).any(|w| w == b"%%EOF")
}

/// Whether LibreOffice made all of a file. `ok` is how it ended.
fn complete(ok: bool, made: &[u8], to: &str) -> bool {
    ok && !made.is_empty() && (to != "pdf" || ends_pdf(made))
}

#[cfg(test)]
mod tests {
    use super::{beginning, complete, over, Duration, LINGER};

    #[test]
    fn only_whole_results_count() {
        assert!(complete(true, b"%PDF-1.7 ... %%EOF\n", "pdf") && complete(true, b"text", "txt"));
        assert!(!complete(false, b"%PDF-1.7 ... %%EOF\n", "pdf"), "it failed");
        assert!(!complete(true, b"", "txt"), "nothing in it");
        assert!(!complete(true, b"%PDF-1.7 and half of", "pdf"), "cut off");
        let late = Duration::from_secs(61);
        assert!(over(false, Duration::ZERO, LINGER) && over(true, late, LINGER));
        assert!(!over(true, late, Duration::MAX), "a helper that still works is waited for");
    }

    #[test]
    fn rules_come_first() {
        let at = |s: &'static str| &s[beginning(s)..];
        assert_eq!(at("<!DOCTYPE html>\n<html><head>"), "\n<html><head>");
        assert_eq!(at("\r\n <!-- saved -->\n<!doctype html PUBLIC \"x\"><p>"), "<p>");
        // Nothing that looks like the beginning of a page counts inside of a comment, and none of
        // them is longer than a browser thinks.
        assert_eq!(at("<!-- <head> --><script>x</script>"), "<script>x</script>");
        for odd in ["<!--><script>-->", "<!---><script>-->", "<!-- --!><script>-->"] {
            assert_eq!(at(odd), "<script>-->", "{odd}");
        }
        for all in ["<!-- <head>", "<p><!DOCTYPE html>", "\u{a0}<!DOCTYPE html>", "<!doctype html", ""] {
            assert_eq!(at(all), all);
        }
    }
}

pub fn libreoffice(src: &Path, dir: &Path, out: &Path, to: &str, t: &Tools, c: &Control) -> Result<()> {
    let exe = t.libreoffice.as_ref().ok_or_else(|| Error::Missing("This needs Microsoft Office or LibreOffice.".into()))?;
    (c.progress)(-1.0);
    let made = dir.join("made");
    fs::create_dir(&made)?;
    let filter = match to {
        "txt" => "txt:Text (encoded):UTF8",
        "html" => "html:HTML (StarWriter):EmbedImages",
        to => to,
    };
    let args = [
        // Its own profile, so it neither meets a copy that is already open nor changes settings.
        format!("-env:UserInstallation={}", url(&dir.join("profile"))).into(),
        "--headless".into(),
        "--norestore".into(),
        "--nolockcheck".into(),
        "--nodefault".into(),
        "--convert-to".into(),
        filter.into(),
        "--outdir".into(),
        made.as_os_str().into(),
        src.as_os_str().into(),
    ];
    // A helper of it does the work, so that one gets all the time there is.
    let ok = run(exe, &args, dir, Duration::from_secs(300), Duration::MAX, c, |_| {})?;
    let failed = || Error::Other("LibreOffice couldn't convert this file.".into());
    let file = fs::read_dir(&made)?.flatten().map(|e| e.path()).find(|p| p.is_file()).ok_or_else(failed)?;
    if !complete(ok, &fs::read(&file)?, to) {
        return Err(failed());
    }
    fs::rename(file, out)?;
    Ok(())
}

pub fn ffmpeg(src: &Path, from: &str, out: &Path, to: &str, o: &Options, t: &Tools, c: &Control) -> Result<()> {
    let exe = t.ffmpeg.as_ref().ok_or_else(|| Error::Missing("This needs FFmpeg.".into()))?;
    let pick = |small, good, best| match o.quality {
        Quality::Small => small,
        Quality::Good => good,
        Quality::Best => best,
    };
    let mut args: Vec<OsString> = ["-hide_banner", "-nostdin", "-v", "error", "-progress", "pipe:1", "-protocol_whitelist", "file,pipe", "-i"].iter().map(Into::into).collect();
    args.push(src.as_os_str().into());
    let side = o.max_side.unwrap_or(if to == "gif" { 640 } else { 0 });
    let shrink = (side > 0).then(|| format!("scale='if(gt(iw,ih),min({side},iw),-2)':'if(gt(iw,ih),-2,min({side},ih))':flags=lanczos"));
    let mut more = |a: &[&str]| args.extend(a.iter().map(OsString::from));
    match to {
        "gif" => more(&["-t", "30", "-vf", &format!("fps=12,{},split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=4", shrink.unwrap_or_default())]),
        "webp" => {
            more(&["-c:v", "libwebp", "-quality", pick("65", "82", "95")]);
            if let Some(s) = shrink {
                more(&["-vf", &s]);
            }
        }
        "mp3" => more(&["-vn", "-c:a", "libmp3lame", "-q:a", pick("6", "2", "0")]),
        "m4a" => more(&["-vn", "-c:a", "aac", "-b:a", pick("96k", "192k", "256k")]),
        "ogg" => more(&["-vn", "-c:a", "libvorbis", "-q:a", pick("3", "6", "9")]),
        "opus" => more(&["-vn", "-c:a", "libopus", "-b:a", pick("64k", "128k", "192k")]),
        "wav" | "flac" => more(&["-vn"]),
        // Only the container changes, so this takes seconds and loses nothing.
        "mkv" if side == 0 => more(&["-map", "0:v?", "-map", "0:a?", "-c", "copy"]),
        "mp4" if side == 0 && from == "mkv" && o.quality == Quality::Best => more(&["-c", "copy", "-movflags", "+faststart"]),
        "webm" => {
            more(&["-c:v", "libvpx-vp9", "-b:v", "0", "-crf", pick("38", "32", "24"), "-row-mt", "1", "-cpu-used", "4", "-c:a", "libopus"]);
            if let Some(s) = shrink {
                more(&["-vf", &s]);
            }
        }
        _ => {
            more(&["-c:v", "libx264", "-preset", "veryfast", "-crf", pick("28", "22", "17"), "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "192k", "-movflags", "+faststart"]);
            let even = "pad=ceil(iw/2)*2:ceil(ih/2)*2";
            more(&["-vf", &shrink.map_or(even.into(), |s| format!("{s},{even}"))]);
        }
    }
    args.push(out.as_os_str().into());
    (c.progress)(-1.0);
    let length = length(src).filter(|l| *l > 0.0);
    let ok = run(exe, &args, super::parent(out), Duration::from_secs(12 * 3600), LINGER, c, |l| {
        if let (Some(at), Some(all)) = (l.strip_prefix("out_time_us=").and_then(|v| v.parse::<f64>().ok()), length) {
            (c.progress)((at / 1e6 / all) as f32);
        }
    })?;
    if !ok {
        return Err(Error::Unreadable("FFmpeg couldn't read or convert this file.".into()));
    }
    Ok(())
}

/// Seconds of a sound or video.
fn length(p: &Path) -> Option<f64> {
    super::media::length(p)
}
