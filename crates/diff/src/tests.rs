use super::*;
use std::{
    fs,
    sync::atomic::Ordering,
    time::{Duration, Instant, SystemTime},
};
const NORMAL: Ignore = Ignore {
    blank_lines: false,
    space: false,
    case: false,
};
fn run(a: &str, b: &str) -> Text {
    text(a, b, NORMAL, &AtomicBool::new(false)).unwrap()
}

#[test]
fn endings_and_ignores() {
    assert!(lines("").is_empty());
    assert_eq!(lines("\n\r\nx\ry\r"), ["", "", "x", "y"]);
    let out = text(
        "x\n \t\nAb c\n\n",
        "X\r\naBC",
        Ignore {
            blank_lines: true,
            case: true,
            space: true,
        },
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(out.rows.len(), 4);
    assert!(out.rows.iter().all(|r| r.same));
    assert_eq!((out.rows[2].left, out.rows[2].right), (Some(2), Some(1)));
    assert_eq!(run("abc", "ABC").changed, 1);
    assert_eq!(run("", "\n").added, 1);
    assert_eq!(run("\n", "").removed, 1);
}
#[test]
fn words() {
    let out = run(
        "top\nfirst 1234\nété ☀\nbottom",
        "top\nfirst 5678\ninserted\nété ☁\nbottom",
    );
    assert_eq!((out.changed, out.added, out.removed), (2, 1, 0));
    assert_eq!(out.rows[2].left, None);
    assert_eq!(out.rows[3].left_parts, vec![6..9]);
    assert_eq!(out.rows[3].right_parts, vec![6..9]);
    assert!(run("abc", "xyz").rows[0].left_parts.is_empty());
    assert_eq!(run("abcd123zz", "abcd425zz").rows[0].left_parts, vec![4..7]);
}
#[test]
fn rebuild() {
    let mut seed = 33u32;
    let mut random = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        seed
    };
    let mut make = || {
        let mut s = String::new();
        for _ in 0..(random() % 50) {
            s.push_str(
                [
                    "a", "hello", "A", "", "週", "abc", "b", "é", "ß", "aa", "a b", "   ", "İ",
                ][random() as usize % 13],
            );
            s.push('\n')
        }
        s
    };
    for k in 0..600 {
        let (a, b) = (make(), make());
        let ignore = Ignore {
            blank_lines: k & 1 == 1,
            space: k & 2 != 0,
            case: k & 4 != 0,
        };
        let rows = text(&a, &b, ignore, &AtomicBool::new(false)).unwrap().rows;
        for (side, s) in [(true, a), (false, b)] {
            let mut out = String::new();
            let list = lines(&s);
            let mut count = 0;
            for row in &rows {
                let (no, parts) = if side {
                    (row.left, &row.left_parts)
                } else {
                    (row.right, &row.right_parts)
                };
                if let Some(i) = no {
                    assert_eq!(i as usize, count);
                    count += 1;
                    let line = list[i as usize];
                    for p in parts {
                        let _ = &line[p.start as usize..p.end as usize];
                    }
                    out.push_str(line);
                    out.push('\n');
                }
            }
            assert_eq!(out, s)
        }
    }
}
#[test]
fn large() {
    let a: String = (0..100000).map(|i| format!("left text {i}\n")).collect();
    let b: String = (0..100000)
        .map(|i| format!("other {:08x}\n", i * 8317))
        .collect();
    let now = Instant::now();
    let result = run(&a, &b);
    eprintln!(
        "100k lines per side: {:?}, {} rows",
        now.elapsed(),
        result.rows.len()
    );
    assert!(now.elapsed() < Duration::from_secs(5));
    assert!(text(&a, &b, NORMAL, &AtomicBool::new(true)).is_none());
    assert_eq!(
        result.rows.iter().filter(|r| r.left.is_some()).count(),
        100000
    );
}
struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[test]
fn tree() -> io::Result<()> {
    let root = Temp(std::env::temp_dir().join(format!(
            "compare-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )));
    fs::create_dir(&root.0)?;
    let (a, b) = (root.0.join("a"), root.0.join("b"));
    for dir in [&a, &b] {
        fs::create_dir_all(dir.join("nested"))?;
        fs::write(dir.join("img10"), "abcd")?;
        fs::write(dir.join("img2"), "a")?;
        fs::create_dir_all(dir.join("deep".repeat(50)).join("item".repeat(40)))?;
    }
    fs::write(a.join("nested/X"), "aa")?;
    fs::write(b.join("nested/x"), "bb")?;
    fs::create_dir_all(b.join("one/sub"))?;
    fs::write(b.join("one/sub/item"), "")?;
    fs::write(b.join("img10"), "hello")?;
    fs::write(a.join("file"), "hello")?;
    fs::create_dir(b.join("file"))?;
    fs::write(a.join("left"), "")?;
    let stop = AtomicBool::new(false);
    let compare = |y: &Path, contents| {
        folders(
            &a,
            y,
            Folders {
                contents,
                hidden: false,
            },
            &mut |_, _| {},
            &stop,
        )
    };
    assert!(compare(&a, false).is_err());
    assert!(compare(&a.join("nested"), false).is_err());
    let state =
        |rows: &[Entry], s: &str| rows.iter().find(|e| e.path == Path::new(s)).unwrap().state;
    let rows = compare(&b, false)?;
    assert_eq!(state(&rows, "nested"), State::Same);
    let rows = compare(&b, true)?;
    assert_eq!(state(&rows, "nested"), State::Different);
    assert_eq!(state(&rows, "nested/X"), State::Different);
    assert_eq!(state(&rows, "one/sub/item"), State::OnlyRight);
    assert_eq!(state(&rows, "left"), State::OnlyLeft);
    assert_eq!(state(&rows, "file"), State::Unclear);
    assert_eq!(state(&rows, "img2"), State::Same);
    assert_eq!(state(&rows, "img10"), State::Different);
    let pos = |s: &str| rows.iter().position(|e| e.path == Path::new(s)).unwrap();
    assert!(
        pos("nested") < pos("nested/X") && pos("one") < pos("img2") && pos("img2") < pos("img10")
    );
    stop.store(true, Ordering::Relaxed);
    assert!(compare(&b, true).is_err());
    Ok(())
}

#[test]
fn hidden_and_inaccessible() -> io::Result<()> {
    use std::os::windows::fs::{symlink_file, OpenOptionsExt};
    use windows::{core::HSTRING, Win32::Storage::FileSystem::*};
    let root = Temp(
        std::env::temp_dir().join(format!(
            "diff-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )),
    );
    fs::create_dir(&root.0)?;
    let (a, b) = (root.0.join("a"), root.0.join("b"));
    for dir in [&a, &b] {
        fs::create_dir(dir)?;
        fs::write(dir.join("locked"), "same")?;
    }
    let file = a.join("hidden");
    fs::write(&file, "")?;
    unsafe { SetFileAttributesW(&HSTRING::from(file.as_os_str()), FILE_ATTRIBUTE_HIDDEN)? }
    let _held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(a.join("locked"))?;
    let compare = |hidden| {
        folders(
            &a,
            &b,
            Folders {
                contents: true,
                hidden,
            },
            &mut |_, _| {},
            &AtomicBool::new(false),
        )
    };
    let rows = compare(false)?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, State::Unclear);
    assert_eq!(compare(true)?.len(), 2);
    if symlink_file("nonexistent", a.join("link")).is_ok() {
        symlink_file("different", b.join("link"))?;
        assert_eq!(compare(false)?[0].state, State::Different)
    } else {
        eprintln!("Creating links is not enabled here.")
    }
    Ok(())
}
