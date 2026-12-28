use super::*;
use std::fs;

fn run(dir: &Temp, files: &[PathBuf], s: &Script, expected: i32) -> String {
    let temp = Temp::new().unwrap();
    let output = Output::default();
    let cmd = runner::command(s, &temp, files, &dir.0).unwrap();
    let code = runner::execute(cmd, &output, &Cancel::new(), || {}).unwrap();
    let text = output.lock().unwrap().text();
    assert_eq!(code, expected, "{text}");
    text
}

#[test]
fn types_and_arguments() {
    let paths = [PathBuf::from(r"C:\A B\{ext}.JPG"), PathBuf::from(r"C:\Z\p.png")];
    assert!(fits("", &paths));
    assert!(fits(".jpg, png", &paths));
    assert!(!fits("jpg", &paths));
    assert!(!fits("jpg", &[]));
    let args = runner::arguments(r#"--test "a b" "" --file={files} {name}.{ext} "{folder}\dir" {file}"#, &paths, std::path::Path::new("C:\\A B")).unwrap();
    assert_eq!(args, ["--test", "a b", "", r"--file=C:\A B\{ext}.JPG", r"--file=C:\Z\p.png", "{ext}.JPG", r"C:\A B\dir", r"C:\A B\{ext}.JPG"]);
}

#[test]
fn actual_arguments_and_exit_codes() {
    let dir = Temp::new().unwrap();
    let files = ["it's [1] & 100%.txt", "à %PATH% ^(2)!.txt"].map(|name| dir.0.join(name));
    for p in &files { fs::write(p, "x").unwrap(); }
    for (kind, text) in [
        (PowerShell, r#"if ($args.Count -ne 2 -or $files[0] -ne $file -or $folder -ne $pwd.Path) {exit 2}
$args
exit 17"#),
        (Python, "import sys,os\nassert files == sys.argv[1:] and file == files[0] and folder == os.getcwd()\nprint(*files, sep='\\n')\nsys.exit(17)"),
        (Cmd, "@echo off\r\necho %1\r\necho %2\r\nexit /b 17"),
        (Program, ""),
    ] {
        let s = Script { kind, text: text.into(), program: "py.exe".into(), args: r#"-X utf8 -c "import sys; print(*sys.argv[1:], sep='\n'); sys.exit(17)" {files}"#.into(), ..Default::default() };
        if matches!(kind, Python | Program) && runner::command(&Script {kind: Python, ..Default::default()}, &dir, &files, &dir.0).is_err() { continue; }
        let out = run(&dir, &files, &s, 17);
        for p in &files { assert!(out.contains(p.to_str().unwrap()), "{kind:?}: {out}"); }
    }
}

#[test]
fn each_gets_one_path_in_order() {
    let dir = Temp::new().unwrap();
    let files = ["first.txt", "second.txt"].map(|name| dir.0.join(name));
    for p in &files { fs::write(p, "text").unwrap(); }
    let script = Script { each: true, text: r#"if ($files.Count -ne 1 -or $args.Count -ne 1) {exit 4}
[IO.Path]::GetFileName($file)"#.into(), ..Default::default() };
    let request = Request { script, folder: dir.0.clone(), files: files.to_vec() };
    let run = Run { request, stop: Cancel::new(), start: Instant::now(), log: Output::default(), opened: Default::default(), result: Mutex::default() };
    let work = crate::app::work::Work::new(|| {});
    assert_eq!(run.perform(&work.tx, 1).unwrap(), 0);
    let log = run.log.lock().unwrap();
    assert_eq!(log.text().lines().collect::<Vec<_>>(), ["first.txt", "second.txt"]);
    assert_eq!(log.last_line(), "second.txt");
}

#[test]
fn defaults_and_command_history() {
    let commands: Vec<_> = (0..20).map(|i| format!("echo {i}")).collect();
    let config = crate::config::Config::from_value(&serde_json::json!({"scripts":[{"name":"Test"}], "commands":commands}));
    assert_eq!(config.commands, commands[..12]);
    assert_eq!(config.scripts, [Script { name: "Test".into(), ..Default::default() }]);
}

#[test]
fn output_keeps_a_megabyte() {
    let mut log = runner::Log::default();
    log.append(b"early\n");
    log.append(&vec![b'x'; 2 * 1024 * 1024]);
    log.append(b"\nlast\n");
    assert_eq!(log.text().len(), 1024 * 1024);
    assert_eq!(log.lines(1, 2), "last\n");
}

#[test]
fn noninteractive_errors_and_exit() {
    let dir = Temp::new().unwrap();
    let s = Script { text: "throw 'example error'".into(), ..Default::default() };
    let output = run(&dir, std::slice::from_ref(&dir.0), &s, 1);
    assert!(output.contains("example error") && output.contains("script.ps1:1") && !output.contains("CLIXML"), "{output}");
}

#[test]
fn examples_on_temporary_files() {
    let dir = Temp::new().unwrap();
    let file = dir.0.join("it's [1] & 100%.txt");
    let files = std::slice::from_ref(&file);
    fs::write(&file, "test").unwrap();
    assert!(run(&dir, files, &examples::example(0), 0).contains(file.to_str().unwrap()));
    let zone = file.with_extension("txt:Zone.Identifier");
    fs::write(&zone, "[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
    run(&dir, files, &examples::example(2), 0);
    assert!(!zone.exists());
    let empty = dir.0.join("it's [1] & 100%");
    let full = dir.0.join("full");
    fs::create_dir_all(empty.join("deep [2]/deeper")).unwrap();
    fs::create_dir_all(full.join("nothing")).unwrap();
    fs::write(full.join("kept.txt"), "kept").unwrap();
    let said = run(&dir, std::slice::from_ref(&dir.0), &examples::example(3), 0);
    assert!(!empty.exists() && file.exists() && full.join("kept.txt").exists() && !full.join("nothing").exists());
    assert_eq!(said.lines().count(), 4, "{said}");
    run(&dir, files, &examples::example(4), 0);
    assert_eq!(fs::read(dir.0.join("001.txt")).unwrap(), b"test");
    let image = file.with_extension("png");
    let input = std::slice::from_ref(&image);
    let ps = |text: &str| run(&dir, input, &Script { text: format!("Add-Type -AssemblyName System.Drawing\n{text}"), ..Default::default() }, 0);
    ps("$b=[Drawing.Bitmap]::new(2400,1200); $b.Save($file,[Drawing.Imaging.ImageFormat]::Png); $b.Dispose()");
    run(&dir, input, &examples::example(1), 0);
    let copy = dir.0.join("it's [1] & 100%-1920.jpg");
    let out = run(&dir, std::slice::from_ref(&copy), &Script { text: "Add-Type -AssemblyName System.Drawing\n$b=[Drawing.Image]::FromFile($file); \"$($b.Width)x$($b.Height)\"; $b.Dispose()".into(), ..Default::default() }, 0);
    assert_eq!(out.trim(), "1920x960");
    fs::write(&copy, b"keep").unwrap();
    run(&dir, input, &examples::example(1), 1);
    assert_eq!(fs::read(copy).unwrap(), b"keep");
}

/// A script that is done doesn't take along what it started, and isn't kept waiting by it either.
#[test]
fn what_it_opened_stays() {
    use windows::Win32::{Foundation::{CloseHandle, WAIT_TIMEOUT}, System::Threading::{OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE}};
    let dir = Temp::new().unwrap();
    // It gets the same pipes, which is what a batch file does with whatever it starts.
    let text = r#"$i = [Diagnostics.ProcessStartInfo]::new("$PSHOME\powershell.exe", '-NoProfile -NonInteractive -Command Start-Sleep 20')
$i.UseShellExecute = $false
[Diagnostics.Process]::Start($i).Id"#;
    let start = Instant::now();
    let said = run(&dir, std::slice::from_ref(&dir.0), &Script { text: text.into(), ..Default::default() }, 0);
    assert!(start.elapsed().as_secs() < 15);
    let pid = said.trim().parse::<u32>().unwrap_or_else(|_| panic!("{said}"));
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, false, pid).unwrap();
        assert_eq!(WaitForSingleObject(h, 300), WAIT_TIMEOUT, "it should still be there");
        TerminateProcess(h, 0).unwrap();
        CloseHandle(h).unwrap();
    }
}

#[test]
fn programs_with_a_window() {
    let s = |program: &str| Script { kind: Program, program: program.into(), ..Default::default() };
    let root = std::env::var("SystemRoot").unwrap();
    for (name, window) in [("notepad", true), ("explorer.exe", true), ("find.exe", false), ("cmd", false), ("nothing here.exe", false)] {
        assert_eq!(runner::has_window(std::path::Path::new(name)), window, "{name}");
    }
    assert!(runner::has_window(&std::path::Path::new(&root).join("regedit.exe")));
    // Only one that writes something is waited for.
    let dir = Temp::new().unwrap();
    let mut cmd = runner::command(&s("find.exe"), &dir, std::slice::from_ref(&dir.0), &dir.0).unwrap();
    assert!(!runner::opens(&s("find.exe"), &mut cmd).unwrap());
}

#[test]
fn stop_reaches_grandchild() {
    use windows::Win32::{Foundation::{CloseHandle, WAIT_OBJECT_0}, System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE}};
    let dir = Temp::new().unwrap();
    let temp = Temp::new().unwrap();
    let s = Script { text: r#"& "$PSHOME\powershell.exe" -NoProfile -NonInteractive -Command '& "$PSHOME\powershell.exe" -NoProfile -NonInteractive -Command ''$PID; Start-Sleep 30'''"#.into(), ..Default::default() };
    let cmd = runner::command(&s, &temp, std::slice::from_ref(&dir.0), &dir.0).unwrap();
    let stop = Cancel::new();
    let output = Output::default();
    let start = Instant::now();
    let mut grandchild = None;
    runner::execute(cmd, &output, &stop, || {
        if let Ok(pid) = output.lock().unwrap().text().trim().parse::<u32>() {
            grandchild = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }.ok();
            stop.cancel();
        }
        if start.elapsed().as_secs() > 12 { stop.cancel(); }
    }).unwrap();
    let handle = grandchild.unwrap_or_else(|| panic!("{}", output.lock().unwrap().text()));
    unsafe {
        assert_eq!(WaitForSingleObject(handle, 2000), WAIT_OBJECT_0);
        CloseHandle(handle).unwrap();
    }
}

#[test]
fn an_unsaved_script_replaces_no_other() {
    let mut s = crate::app::stage::Stage::new("script-recover", &[]);
    let first = Script { name: "First".into(), text: "1".into(), ..Default::default() };
    let second = Script { name: "Second".into(), text: "2".into(), ..Default::default() };
    s.0.cfg.scripts = vec![first.clone(), second.clone()];
    s.0.edit_script(Some(0), first);
    s.0.form.set("script", "3");
    s.0.dismiss_dialog();
    let reopen = s.0.next_id;
    s.0.cfg.scripts.remove(0);
    s.0.toast_action(reopen);
    s.0.accept_dialog();
    assert_eq!(s.0.cfg.scripts[0], second);
    assert_eq!(s.0.cfg.scripts[1].text, "3");
}
