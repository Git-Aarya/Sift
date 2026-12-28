//! bsdtar never receives a destination path when extracting. It writes
//! regular-file data to stdout, and we control the output path and byte limit.
use super::*;
use std::{
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    sync::mpsc::{sync_channel, RecvTimeoutError},
};
pub fn encrypted() -> Error {
    Error::Unreadable(
        "Password-protected archives in this format cannot be opened safely. Use ZIP instead."
            .into(),
    )
}
fn command() -> Result<Command> {
    use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buf = [0u16; 1024];
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    if n == 0 || n >= buf.len() {
        return Err(bad());
    }
    let mut cmd = Command::new(
        PathBuf::from(String::from_utf16(&buf[..n]).map_err(|_| bad())?).join("tar.exe"),
    );
    cmd.creation_flags(0x08000000)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .env("LC_ALL", "C.UTF-8")
        .env_remove("TAR_OPTIONS");
    Ok(cmd)
}
fn run(
    mut cmd: Command,
    ctl: &Control,
    mut consume: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    ctl.check()?;
    let mut child = cmd.spawn()?;
    let mut pipe = child.stdout.take().ok_or_else(bad)?;
    let err = child.stderr.take().ok_or_else(bad)?;
    let errors = thread::spawn(move || {
        let mut data = vec![];
        let mut r = err.take(8192);
        let _ = r.read_to_end(&mut data);
        let _ = io::copy(&mut r.into_inner(), &mut io::sink());
        String::from_utf8_lossy(&data).to_lowercase()
    });
    let (tx, rx) = sync_channel(2);
    thread::spawn(move || loop {
        let mut b = vec![0; 65536];
        match pipe.read(&mut b) {
            Ok(0) => break,
            Ok(n) => {
                b.truncate(n);
                if tx.send(Ok(b)).is_err() {
                    break;
                }
            }
            Err(e) => {
                let _ = tx.send(Err(e));
                break;
            }
        }
    });
    let r: Result<bool> = (|| {
        loop {
            ctl.check()?;
            match rx.recv_timeout(Duration::from_millis(60)) {
                Ok(data) => consume(&data?)?,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        loop {
            ctl.check()?;
            if let Some(status) = child.try_wait()? {
                return Ok(status.success());
            }
            thread::sleep(Duration::from_millis(30))
        }
    })();
    if r.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let errors = errors.join().map_err(|_| bad())?;
    if !r? {
        if errors.contains("passphrase")
            || errors.contains("password")
            || errors.contains("encrypted")
        {
            return Err(encrypted());
        }
        return Err(bad());
    }
    Ok(())
}
fn field<'a>(line: &mut &'a str) -> Result<&'a str> {
    let s = line.trim_start();
    let i = s.find(char::is_whitespace).ok_or_else(bad)?;
    *line = &s[i + 1..];
    Ok(&s[..i])
}
fn parse(mut line: &str) -> Result<Option<Entry>> {
    let mode = field(&mut line)?;
    let is_dir = match mode.as_bytes().first() {
        Some(b'd') => true,
        Some(b'-') => false,
        _ => return Err(unsafe_path()),
    };
    for _ in 0..3 {
        field(&mut line)?;
    }
    let size = field(&mut line)?.parse::<u64>().map_err(|_| bad())?;
    for _ in 0..3 {
        field(&mut line)?;
    }
    if is_dir && matches!(line, "." | "./") {
        return Ok(None);
    }
    if line.contains('\\') || line.contains(" link to ") || line.contains(" -> ") {
        return Err(unsafe_path());
    }
    let path = clean(line)?;
    Ok(Some(Entry {
        path,
        size,
        is_dir,
        ..Default::default()
    }))
}
pub fn list(path: &Path, ctl: &Control) -> Result<Vec<Entry>> {
    let mut cmd = command()?;
    cmd.arg("-tvf")
        .arg(fs::canonicalize(path)?)
        .arg("--numeric-owner");
    let mut data = vec![];
    run(cmd, ctl, |b| {
        if data.len() + b.len() > 64 << 20 {
            return Err(bad());
        }
        data.extend(b);
        Ok(())
    })?;
    let text = match String::from_utf8(data) {
        Ok(t) => t,
        Err(e) => zip::name(e.as_bytes(), false)?,
    };
    let mut result = vec![];
    for line in text.lines() {
        ctl.check()?;
        if let Some(e) = parse(line)? {
            result.push(e)
        }
    }
    Ok(result)
}
pub fn extract(path: &Path, e: &Entry, dest: &Path, meter: &Meter) -> Result<()> {
    let mut cmd = command()?;
    let pattern = e.path.replace('[', "[[]");
    cmd.arg("-xOf")
        .arg(fs::canonicalize(path)?)
        .args(["--no-recursion", "--"])
        .arg(format!("./{pattern}"));
    let mut f = File::create_new(dest)?;
    let mut left = e.size;
    run(cmd, meter.ctl, |b| {
        left = left.checked_sub(b.len() as u64).ok_or_else(unsafe_path)?;
        f.write_all(b)?;
        meter.step(b.len() as u64, &e.path)
    })?;
    if left != 0 {
        return Err(bad());
    }
    Ok(())
}
pub fn create(dest: &Path, sources: &[PathBuf], format: Format, ctl: &Control) -> Result<()> {
    let mut cmd = command()?;
    cmd.arg("-cf").arg(dest);
    match format {
        Format::SevenZ => {
            cmd.arg("--format=7zip");
        }
        Format::TarGz => {
            cmd.arg("-z");
        }
        Format::TarXz => {
            cmd.arg("-J");
        }
        Format::TarZst => {
            cmd.arg("--zstd");
        }
        Format::Tar => {}
        _ => return Err(bad()),
    }
    if sources.is_empty() {
        cmd.args(["-T", "NUL"]);
    } else {
        for path in sources {
            let full = std::path::absolute(path)?;
            let name = full
                .file_name()
                .and_then(|v| v.to_str())
                .ok_or_else(unsafe_path)?;
            cmd.arg("-C").arg(parent(&full)).arg(format!("./{name}"));
        }
    }
    run(cmd, ctl, |_| Ok(()))
}
