use super::*;
use std::{os::windows::process::CommandExt, process::Command, time::Instant};
static CANCEL: AtomicBool = AtomicBool::new(false);
static CTL: Control = Control {
    cancel: &CANCEL,
    progress: &|_, _, _| {},
};
fn temp() -> Stage {
    Stage::new(&std::env::temp_dir()).unwrap()
}
fn mixed(n: usize) -> Vec<u8> {
    let mut x = 23456u32;
    (0..n)
        .map(|i| {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            if i % 6000 < 3000 {
                (x >> 24) as u8
            } else {
                (i % 80) as u8
            }
        })
        .collect()
}
fn powershell(script: &str, input: &Path, out: &Path) -> bool {
    Command::new(
        PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32/WindowsPowerShell/v1.0/powershell.exe"),
    )
    .creation_flags(0x08000000)
    .args(["-NoProfile", "-NonInteractive", "-Command", script])
    .env("ARCHIVE_IN", input)
    .env("ARCHIVE_OUT", out)
    .status()
    .unwrap()
    .success()
}
#[test]
fn nested_junction() {
    let d = temp();
    let (zip, out, other) = (d.0.join("x.zip"), d.0.join("out"), d.0.join("other"));
    fs::create_dir(&out).unwrap();
    fs::create_dir(&other).unwrap();
    let link = out.join("folder");
    assert!(powershell("New-Item -ItemType Junction -Path $env:ARCHIVE_OUT -Target $env:ARCHIVE_IN | Out-Null", &other, &link));
    fs::write(&zip, by_hand(&[odd("folder/file", b"new")])).unwrap();
    let got = unpack(&zip, &out);
    fs::remove_dir(&link).unwrap();
    assert!(!other.join("file").exists());
    assert!(got.is_err() || out.join("folder (2)/file").is_file());
}
#[test]
fn growing_source() {
    let d = temp();
    for format in [Format::SevenZ, Format::Tar, Format::Zip] {
        let (file, zip) = (d.0.join("work"), d.0.join(format!("x.{}", format.ext())));
        fs::write(&file, "first").unwrap();
        let ctl = Control { cancel: &CANCEL, progress: &|_, _, _| fs::write(&file, "first and more").unwrap() };
        // As a program that runs does with its log. That is no reason to have no archive at all.
        let got = create(&zip, std::slice::from_ref(&file), format, Level::Store, None, &ctl).unwrap();
        assert_eq!(got.changed, [file.clone()], "{format:?}");
        let out = d.0.join(format!("{format:?}"));
        unpack(&zip, &out).unwrap();
        assert_eq!(fs::read_to_string(out.join("work")).unwrap(), "first", "{format:?}");
    }
}
#[test]
fn zip_changed_during_edit() {
    let d = temp();
    let zip = d.0.join("work.zip");
    fs::write(&zip, by_hand(&[odd("old", b"old")])).unwrap();
    let later = by_hand(&[odd("later", b"another version")]);
    let ctl = Control { cancel: &CANCEL, progress: &|_, _, _| fs::write(&zip, &later).unwrap() };
    let got = change_zip(&zip, &Change::Rename(vec![("old".into(), "new".into())]), &ctl);
    assert_eq!(fs::read(&zip).unwrap(), later);
    assert!(got.is_err());
}
#[test]
fn zip_invalid_folder() {
    let d = temp();
    let zip = d.0.join("work.zip");
    let before = by_hand(&[odd("letter", b"letter")]);
    fs::write(&zip, &before).unwrap();
    let got = change_zip(&zip, &Change::NewFolder("../outside".into()), &CTL);
    assert!(list(&zip, &CTL).is_ok());
    assert!(got.is_err() && fs::read(&zip).unwrap() == before);
}
#[test]
fn zip_case_collision() {
    let d = temp();
    let zip = d.0.join("case.zip");
    let before = by_hand(&[odd("A", b"one"), odd("a", b"two")]);
    fs::write(&zip, &before).unwrap();
    let got = change_zip(&zip, &Change::Rename(vec![("A".into(), "a".into())]), &CTL);
    assert!(got.is_err() && fs::read(&zip).unwrap() == before);
}
#[test]
fn a_failed_move_puts_everything_back() {
    use std::os::windows::fs::OpenOptionsExt;
    let d = temp();
    let (zip, out) = (d.0.join("x.zip"), d.0.join("out"));
    fs::create_dir_all(out.join("folder")).unwrap();
    for name in ["folder/a", "held"] {
        fs::write(out.join(name), "mine").unwrap();
    }
    fs::write(&zip, by_hand(&[odd("folder/a", b"new"), odd("folder/b", b"new"), odd("held", b"new")])).unwrap();
    // Others may read it, but not move or replace it.
    let held = File::options().read(true).share_mode(1).open(out.join("held")).unwrap();
    assert!(extract(&zip, &[], &out, Conflict::Replace, None, &CTL).is_err());
    drop(held);
    assert_eq!(fs::read(out.join("folder/a")).unwrap(), b"mine");
    assert_eq!(fs::read(out.join("held")).unwrap(), b"mine");
    assert!(!out.join("folder/b").exists());
    assert_eq!(fs::read_dir(&out).unwrap().count(), 2, "no stage is left");
}
#[test]
fn merged_folder_reports_only_new_files() {
    let d = temp();
    let (zip, out) = (d.0.join("x.zip"), d.0.join("out"));
    fs::create_dir_all(out.join("folder")).unwrap();
    fs::write(out.join("folder/old"), "old").unwrap();
    fs::write(&zip, by_hand(&[odd("folder/new", b"new")])).unwrap();
    let got = unpack(&zip, &out).unwrap();
    assert_eq!(got.paths, [out.join("folder/new")]);
}
#[test]
fn zip_roundtrip() {
    let d = temp();
    let dir = d.0.join("夏");
    fs::create_dir(&dir).unwrap();
    fs::create_dir(dir.join("empty")).unwrap();
    fs::write(dir.join("zero"), []).unwrap();
    let data = mixed(3 * 1024 * 1024 + 123);
    fs::write(dir.join("block.txt"), &data).unwrap();
    for password in [None, Some("example")] {
        let id = if password.is_some() {
            "locked"
        } else {
            "public"
        };
        let zip = d.0.join(format!("{id}.zip"));
        let out = d.0.join(id);
        create(
            &zip,
            std::slice::from_ref(&dir),
            Format::Zip,
            Level::Normal,
            password,
            &CTL,
        )
        .unwrap();
        assert_eq!(list(&zip, &CTL).unwrap().len(), 4);
        if password.is_some() {
            for wrong in [None, Some("different")] {
                assert_eq!(
                    extract(&zip, &[], &out, Conflict::KeepBoth, wrong, &CTL).unwrap_err(),
                    Error::Password {
                        wrong: wrong.is_some()
                    }
                );
                assert!(!out.exists())
            }
        } else {
            let external = d.0.join("external");
            assert!(powershell("$ErrorActionPreference='Stop'; Expand-Archive -LiteralPath $env:ARCHIVE_IN -DestinationPath $env:ARCHIVE_OUT",&zip,&external));
            assert_eq!(fs::read(external.join("夏/block.txt")).unwrap(), data);
            let compatible = d.0.join("compatible.zip");
            create(
                &compatible,
                &[dir.join("block.txt")],
                Format::Zip,
                Level::Normal,
                None,
                &CTL,
            )
            .unwrap();
            let mut cmd = Command::new(
                PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/tar.exe"),
            );
            let bytes = cmd
                .creation_flags(0x08000000)
                .arg("-xOf")
                .arg(&compatible)
                .output()
                .unwrap();
            assert!(
                bytes.status.success(),
                "{}",
                String::from_utf8_lossy(&bytes.stderr)
            );
            assert_eq!(bytes.stdout.len(), data.len());
            assert!(bytes.stdout == data);
        }
        extract(&zip, &[], &out, Conflict::KeepBoth, password, &CTL).unwrap();
        assert!(out.join("夏/empty").is_dir());
        assert_eq!(fs::metadata(out.join("夏/zero")).unwrap().len(), 0);
        assert!(fs::read(out.join("夏/block.txt")).unwrap() == data);
    }
}
#[test]
fn empty_and_add() {
    let d = temp();
    let zip = d.0.join("test.zip");
    create(&zip, &[], Format::Zip, Level::Fast, None, &CTL).unwrap();
    assert!(list(&zip, &CTL).unwrap().is_empty());
    let file = d.0.join("a");
    fs::write(&file, b"first").unwrap();
    for mode in [Conflict::KeepBoth, Conflict::KeepBoth, Conflict::Replace] {
        let new = add_to_zip(&zip, "test", std::slice::from_ref(&file), mode, &CTL).unwrap().paths;
        // The folder came with the first one.
        let first = fs::read(&file).unwrap() == b"first";
        assert_eq!(new, [if first { "test" } else if mode == Conflict::Replace { "test/a" } else { "test/a (2)" }]);
        fs::write(&file, b"second").unwrap()
    }
    let v = list(&zip, &CTL).unwrap();
    assert_eq!(v.len(), 3);
    assert_eq!(v[0].path, "test");
    fs::write(zone(&zip), b"[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
    let out = extract_here(&zip, None, &CTL).unwrap().paths.remove(0);
    assert_eq!(out, d.0.join("test"));
    assert_eq!(fs::read(out.join("a")).unwrap(), b"second");
    assert_eq!(fs::read(out.join("a (2)")).unwrap(), b"second");
    assert!(zone(&out.join("a")).exists());
    assert!(create(&zip, &[], Format::Zip, Level::Fast, None, &CTL).is_err())
}
/// Gives something a time in the past.
fn age(p: &Path, t: i64) {
    if p.is_dir() {
        return stamp_folder(p, t);
    }
    stamp(&File::options().write(true).open(p).unwrap(), t).unwrap()
}
fn time_of(p: &Path) -> i64 {
    time(&fs::metadata(p).unwrap())
}
fn unpack(archive: &Path, to: &Path) -> Result<Unpacked> {
    extract(archive, &[], to, Conflict::KeepBoth, None, &CTL)
}
#[test]
fn every_format() {
    let d = temp();
    let src = d.0.join("Größe 文");
    fs::create_dir_all(src.join("empty")).unwrap();
    fs::create_dir_all(src.join("a/b")).unwrap();
    let large = mixed(900_000);
    let files = [("Größe 文 😀.txt", &b"check"[..]), ("nothing", b""), ("a/b/large.bin", &large), ("a/.hidden", b"1"), ("a/[x] {y} %z% *".trim_end_matches(" *"), b"2")];
    for (i, (name, data)) in files.iter().enumerate() {
        fs::write(src.join(name), data).unwrap();
        age(&src.join(name), 1_000_000_000 + i as i64 * 86400);
    }
    for (i, dir) in ["empty", "a/b", "a", ""].into_iter().enumerate() {
        age(&src.join(dir), 1_100_000_000 + i as i64 * 86400)
    }
    for format in Format::ALL {
        for level in [Level::Store, Level::Fast, Level::Normal, Level::Smallest] {
            let what = format!("{format:?} {level:?}");
            let file = d.0.join(format!("{level:?}.{}", format.ext()));
            assert_eq!(create(&file, std::slice::from_ref(&src), format, level, None, &CTL), Ok(Packed::default()), "{what}");
            assert_eq!(is_zip(&file), format == Format::Zip);
            let mut all = list(&file, &CTL).unwrap_or_else(|e| panic!("{what}: {e}"));
            all.sort_by(|a, b| a.path.cmp(&b.path));
            assert_eq!(all.len(), 9, "{what}");
            assert!(all[0].path == "Größe 文" && all[0].is_dir && all[0].modified == 1_100_259_200, "{what}: {:?}", all[0]);
            for (i, (name, data)) in files.iter().enumerate() {
                let e = all.iter().find(|e| e.path == format!("Größe 文/{name}")).unwrap();
                assert!(!e.is_dir && e.size == data.len() as u64 && e.modified == 1_000_000_000 + i as i64 * 86400, "{what}: {e:?}");
            }
            fs::write(zone(&file), b"[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
            let to = d.0.join(format!("{what} out/new"));
            let out = unpack(&file, &to).unwrap_or_else(|e| panic!("{what}: {e}"));
            assert_eq!(out, Unpacked { paths: vec![to.join("Größe 文")], links: 0 });
            for (i, (name, data)) in files.iter().enumerate() {
                let p = out.paths[0].join(name);
                assert!(fs::read(&p).unwrap() == *data, "{what}: {name}");
                assert_eq!(time_of(&p), 1_000_000_000 + i as i64 * 86400, "{what}: {name}");
                assert!(zone(&p).exists(), "{what}: {name}");
            }
            for (i, dir) in ["empty", "a/b", "a", ""].into_iter().enumerate() {
                assert_eq!(time_of(&out.paths[0].join(dir)), 1_100_000_000 + i as i64 * 86400, "{what}: {dir}")
            }
            // Only a part of it.
            let only = ["Größe 文/a/b".to_string(), "Größe 文/nothing".into()];
            let some = extract(&file, &only, &to, Conflict::KeepBoth, None, &CTL).unwrap();
            assert_eq!(some.paths, [to.join("b"), to.join("nothing")], "{what}");
            assert_eq!(fs::read_dir(to.join("b")).unwrap().count(), 1);
        }
    }
    // Nothing else is left behind.
    assert!(fs::read_dir(&d.0).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(".archive")));
}
/// Programs like this one can't use long paths unless they are given in a certain form.
#[test]
fn far_down() {
    let d = temp();
    let dir = (0..10).fold(d.0.clone(), |d, _| d.join("a folder with a long name"));
    fs::create_dir_all(&dir).unwrap();
    let src = dir.join("notes.txt");
    fs::write(&src, "notes").unwrap();
    for format in Format::ALL {
        let file = dir.join(format!("all.{}", format.ext()));
        create(&file, std::slice::from_ref(&src), format, Level::Fast, None, &CTL).unwrap_or_else(|e| panic!("{format:?}: {e}"));
        assert_eq!(list(&file, &CTL).unwrap().len(), 1, "{format:?}");
        let out = extract_here(&file, None, &CTL).unwrap_or_else(|e| panic!("{format:?}: {e}"));
        assert_eq!(fs::read(&out.paths[0]).unwrap(), b"notes", "{format:?}");
    }
    let zip = dir.join("all.zip");
    let made = fs::metadata(&zip).unwrap().created().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    change_zip(&zip, &Change::NewFolder("new".into()), &CTL).unwrap();
    assert_eq!(list(&zip, &CTL).unwrap().len(), 2);
    assert_eq!(fs::metadata(&zip).unwrap().created().unwrap(), made, "still the same file");
}
#[test]
fn others_can_read_it() {
    let d = temp();
    let src = d.0.join("many things");
    for k in 0..3 {
        fs::create_dir_all(src.join(format!("folder {k}"))).unwrap();
        for i in 0..40 {
            fs::write(src.join(format!("folder {k}/{i} é.txt")), &mixed(300 * (i + 1))[..]).unwrap();
        }
    }
    for format in Format::ALL {
        let file = d.0.join(format!("x.{}", format.ext()));
        create(&file, std::slice::from_ref(&src), format, Level::Normal, None, &CTL).unwrap();
        let out = d.0.join(format!("{format:?}"));
        fs::create_dir(&out).unwrap();
        assert!(Command::new("C:/Windows/System32/tar.exe").creation_flags(0x08000000).arg("-xf").arg(&file).arg("-C").arg(&out).status().unwrap().success(), "{format:?}");
        for k in 0..3 {
            let dir = out.join(format!("many things/folder {k}"));
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 40, "{format:?}");
            assert!(fs::read(dir.join("39 é.txt")).unwrap() == mixed(12000), "{format:?}");
        }
    }
}
/// Something in a ZIP file as only other programs would write it.
#[derive(Clone)]
struct Odd<'a> {
    name: &'a [u8],
    data: &'a [u8],
    size: u32,
    method: u16,
    flags: u16,
    system: u8,
    attr: u32,
    stamp: u32,
    extra: &'a [u8],
}
fn odd<'a>(name: &'a str, data: &'a [u8]) -> Odd<'a> {
    Odd { name: name.as_bytes(), data, size: data.len() as u32, method: 0, flags: 2048, system: 0, attr: 0, stamp: 0, extra: b"" }
}
fn by_hand(all: &[Odd]) -> Vec<u8> {
    let mut data = vec![];
    let mut dir = vec![];
    for o in all {
        let offset = data.len() as u32;
        let mut crc = flate2::Crc::new();
        crc.update(o.data);
        let mut h = vec![20, 0];
        h.extend(o.flags.to_le_bytes());
        h.extend(o.method.to_le_bytes());
        h.extend(o.stamp.to_le_bytes());
        h.extend(if o.method == 0 { crc.sum() } else { o.stamp }.to_le_bytes());
        h.extend((o.data.len() as u32).to_le_bytes());
        h.extend(o.size.to_le_bytes());
        h.extend((o.name.len() as u16).to_le_bytes());
        data.extend(b"PK\x03\x04");
        data.extend(&h);
        data.extend([0; 2]);
        data.extend(o.name);
        data.extend(o.data);
        dir.extend(b"PK\x01\x02\x14");
        dir.push(o.system);
        dir.extend(h);
        dir.extend((o.extra.len() as u16).to_le_bytes());
        dir.extend([0; 6]);
        dir.extend(o.attr.to_le_bytes());
        dir.extend(offset.to_le_bytes());
        dir.extend(o.name);
        dir.extend(o.extra);
    }
    let mut end = vec![0; 22];
    end[..4].copy_from_slice(b"PK\x05\x06");
    for i in [8, 10] {
        end[i..i + 2].copy_from_slice(&(all.len() as u16).to_le_bytes())
    }
    end[12..16].copy_from_slice(&(dir.len() as u32).to_le_bytes());
    end[16..20].copy_from_slice(&(data.len() as u32).to_le_bytes());
    data.extend(dir);
    data.extend(end);
    data
}
fn fake(names: &[&str]) -> Vec<u8> {
    by_hand(&names.iter().map(|n| odd(n, b"x")).collect::<Vec<_>>())
}
/// Names in there and how large each is, folders as they are.
fn names(archive: &Path) -> Vec<String> {
    list(archive, &CTL).unwrap().into_iter().map(|e| e.path).collect()
}
#[test]
fn hostile() {
    let d = temp();
    let path = d.0.join("evil.zip");
    let out = d.0.join("dest");
    for name in ["../x", "a\\..\\b", "..", "a/b/../../../c", "C:\\..\\x"] {
        fs::write(&path, fake(&[name])).unwrap();
        assert!(matches!(unpack(&path, &out), Err(Error::Unsafe(_))), "{name:?}");
        assert!(!out.exists())
    }
    // Names that can't be on Windows get one that can, and everything stays below the folder.
    for (name, new) in [
        ("/root", "root"),
        ("C:\\x", "x"),
        ("\\\\server\\share", "server/share"),
        ("file:ads", "file_ads"),
        ("nul.exe", "_nul.exe"),
        ("dir/COM1", "dir/_COM1"),
        ("lpt².txt", "_lpt².txt"),
        ("a.", "a_"),
        ("a ", "a_"),
        (". ./a", ". _/a"),
        ("...", ".._"),
        ("a\nb", "a_b"),
        ("a\0b", "a_b"),
        ("./x//y", "x/y"),
        ("what?*<x>|\".txt", "what___x___.txt"),
    ] {
        fs::write(&path, fake(&[name])).unwrap();
        assert_eq!(names(&path).last().unwrap(), new, "{name:?}");
        unpack(&path, &out).unwrap_or_else(|e| panic!("{name:?}: {e}"));
        assert!(fs::symlink_metadata(out.join(new)).is_ok_and(|m| m.is_file()), "{name:?}");
        fs::remove_dir_all(&out).unwrap()
    }
    let long = format!("{}.txt", "ä".repeat(300));
    fs::write(&path, fake(&[&long, "./"])).unwrap();
    assert_eq!(names(&path), [format!("{}.txt", "ä".repeat(120))]);
    unpack(&path, &out).unwrap();
    fs::remove_dir_all(&out).unwrap();
    // More comes out than it said, less than it said, and something else than there was.
    let wrong = |size: u32, at: usize| {
        let mut b = by_hand(&[Odd { size, ..odd("x", b"x") }]);
        b[at] ^= (at > 0) as u8;
        fs::write(&path, b).unwrap();
        assert!(matches!(unpack(&path, &out), Err(Error::Unreadable(m)) if m.contains('x')), "{size} {at}");
        assert!(!out.exists())
    };
    wrong(0, 0);
    wrong(2, 0);
    wrong(1, 31);
    wrong(1, 1);
    for mode in [Conflict::Skip, Conflict::KeepBoth, Conflict::Replace] {
        fs::write(&path, fake(&["a.txt", "A.txt", "b", "b/c"])).unwrap();
        let dest = out.join(format!("{mode:?}"));
        extract(&path, &[], &dest, mode, None, &CTL).unwrap();
        assert_eq!(fs::read_dir(&dest).unwrap().count(), if mode == Conflict::KeepBoth { 4 } else { 3 }, "{mode:?}");
        assert!(dest.join("b/c").is_file() && dest.join("b (2)").is_file());
    }
}
#[test]
fn from_other_programs() {
    let d = temp();
    let path = d.0.join("x.zip");
    let out = d.0.join("out");
    let half = b"\x55\x54\x05\x00\x01\x00\xe1\xf5\x05";
    let mut unicode = b"\x75\x70\x0b\x00\x01".to_vec();
    let mut crc = flate2::Crc::new();
    crc.update(b"a.txt");
    unicode.extend(crc.sum().to_le_bytes());
    unicode.extend("文.txt".as_bytes());
    assert_eq!(unicode.len(), 4 + 5 + 7);
    unicode[2] = 12;
    let all = [
        // A Mac doesn't say that its names are UTF-8.
        Odd { flags: 0, ..odd("Größe/", b"") },
        Odd { flags: 0, system: 3, attr: 0o100644 << 16, extra: half, ..odd("Größe/ü.txt", b"u") },
        // Links, which only lead somewhere where they were made.
        Odd { system: 3, attr: 0o120777 << 16, ..odd("Größe/link", b"../../secret") },
        Odd { attr: 0x400, ..odd("junction", b"") },
        // On Windows that isn't what kind of file it is.
        Odd { attr: 0o120777 << 16, ..odd("no link", b"n") },
        // The old way to have other names, and rubbish after it.
        Odd { flags: 0, extra: &[&unicode[..], b"\0\0\0"].concat(), ..odd("a.txt", b"1") },
        Odd { extra: b"\xff\xff\xff\xff", ..odd("b.txt", b"2") },
    ];
    unicode[2] = 4 + 5 + 3;
    fs::write(&path, by_hand(&all)).unwrap();
    let list = list(&path, &CTL).unwrap();
    let names: Vec<&str> = list.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(names, ["Größe", "Größe/ü.txt", "no link", "文.txt", "b.txt"]);
    assert!(list[0].is_dir && list[1].modified == 100_000_000 && list[2].modified == 0);
    let got = unpack(&path, &out).unwrap();
    assert_eq!((got.paths.len(), got.links), (4, 2));
    assert_eq!(fs::read(out.join("Größe/ü.txt")).unwrap(), b"u");
    assert_eq!(time_of(&out.join("Größe/ü.txt")), 100_000_000);
    // Adding something leaves everything that was there as it is.
    let new = d.0.join("new.txt");
    fs::write(&new, b"new").unwrap();
    assert_eq!(add_to_zip(&path, "", std::slice::from_ref(&new), Conflict::KeepBoth, &CTL), Ok(Added { paths: vec!["new.txt".into()], links: 0, changed: vec![] }));
    let got = unpack(&path, &d.0.join("again")).unwrap();
    assert_eq!((got.paths.len(), got.links), (5, 2));
    // A program in front of it that unpacks it, and a comment behind it that nobody announced.
    let zip = by_hand(&all[..2]);
    fs::write(&path, [&mixed(5000)[..], &zip].concat()).unwrap();
    assert!(is_zip(&path));
    assert_eq!(fs::read(unpack(&path, &d.0.join("front")).unwrap().paths[0].join("ü.txt")).unwrap(), b"u");
    assert!(add_to_zip(&path, "", &[new], Conflict::KeepBoth, &CTL).is_err());
    fs::write(&path, [&zip[..], b"what is this"].concat()).unwrap();
    assert_eq!(fs::read(unpack(&path, &d.0.join("behind")).unwrap().paths[0].join("ü.txt")).unwrap(), b"u");
}
/// What is in the files of an archive, by path. Folders have nothing.
fn inside(zip: &Path, password: Option<&str>) -> std::collections::BTreeMap<String, Option<Vec<u8>>> {
    let d = temp();
    extract(zip, &[], &d.0, Conflict::KeepBoth, password, &CTL).unwrap();
    let read = |e: Entry| {
        let data = (!e.is_dir).then(|| fs::read(d.0.join(&e.path)).unwrap());
        (e.path, data)
    };
    list(zip, &CTL).unwrap().into_iter().map(read).collect()
}
#[test]
fn changing_what_is_inside() {
    let d = temp();
    let dir = d.0.join("All");
    for (name, n) in [("a.txt", 10), ("b/c.txt", 200_000), ("b/d/e.bin", 3_000_000), ("bb.txt", 5), ("last.txt", 70_000)] {
        let p = dir.join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, mixed(n)).unwrap()
    }
    let zip = d.0.join("x.zip");
    let s = str::to_owned;
    for password in [None, Some("example")] {
        let _ = fs::remove_file(&zip);
        create(&zip, std::slice::from_ref(&dir), Format::Zip, Level::Normal, password, &CTL).unwrap();
        let names = || inside(&zip, password).into_iter().map(|e| format!("{} {}", e.0, e.1.map_or(0, |d| d.len()))).collect::<Vec<_>>();
        let change = |c: Change| change_zip(&zip, &c, &CTL);
        let rename = |all: &[(&str, &str)]| change(Change::Rename(all.iter().map(|(a, b)| (s(a), s(b))).collect()));
        let born = fs::metadata(&zip).unwrap().created().unwrap();
        change(Change::Remove(vec![s("All/b")])).unwrap();
        assert_eq!(names(), ["All 0", "All/a.txt 10", "All/bb.txt 5", "All/last.txt 70000"]);
        rename(&[("All/last.txt", "All/Größe 夏.txt"), ("All/a.txt", "All/bb.txt"), ("All/bb.txt", "All/a.txt")]).unwrap();
        assert_eq!(names(), ["All 0", "All/Größe 夏.txt 70000", "All/a.txt 5", "All/bb.txt 10"], "two traded places");
        rename(&[("All", "Everything there is")]).unwrap();
        assert!(inside(&zip, password)["Everything there is/Größe 夏.txt"].as_deref() == Some(&mixed(70_000)[..]));
        let before = fs::read(&zip).unwrap();
        assert!(rename(&[("Everything there is/a.txt", "Everything there is/BB.txt")]).is_err(), "taken already");
        assert!(change(Change::NewFolder(s("everything THERE is"))).is_err());
        assert!(fs::read(&zip).unwrap() == before, "nothing happens then");
        rename(&[("Everything there is/a.txt", "Everything there is/A.txt")]).unwrap();
        if password.is_none() {
            change(Change::NewFolder(s("Everything there is/New"))).unwrap();
            let e = list(&zip, &CTL).unwrap().into_iter().find(|e| e.path.ends_with("New")).unwrap();
            assert!(e.is_dir && e.modified > 1_700_000_000);
        }
        assert_eq!(fs::metadata(&zip).unwrap().created().unwrap(), born, "it is still the same file");
        change(Change::Remove(vec![s("Everything there is")])).unwrap();
        assert!(names().is_empty() && fs::metadata(&zip).unwrap().len() == 22);
    }
    assert_eq!(fs::read_dir(&d.0).unwrap().count(), 2, "nothing is left behind");
}
#[test]
fn changing_odd_archives() {
    let d = temp();
    let path = d.0.join("x.zip");
    let s = str::to_owned;
    // Something in front that everything counts, a comment, links, and a folder that isn't listed.
    let all = [odd("a.txt", b"1"), Odd { system: 3, attr: 0o120777 << 16, ..odd("in/link", b"../..") }, odd("in/b.txt", b"22"), odd("c.txt", b"333")];
    let mut zip = by_hand(&all);
    let at = zip.len() - 2;
    zip[at..].copy_from_slice(&5u16.to_le_bytes());
    zip.extend(b"hello");
    fs::write(&path, &zip).unwrap();
    change_zip(&path, &Change::Rename(vec![(s("in"), s("inside"))]), &CTL).unwrap();
    change_zip(&path, &Change::Remove(vec![s("a.txt")]), &CTL).unwrap();
    let got = inside(&path, None);
    assert_eq!(got.keys().collect::<Vec<_>>(), ["c.txt", "inside", "inside/b.txt"]);
    assert_eq!(got["inside/b.txt"].as_deref(), Some(&b"22"[..]));
    let now = fs::read(&path).unwrap();
    assert!(now.ends_with(b"\x05\0hello") && now.windows(11).filter(|w| w == b"inside/link").count() == 2);
    let more = d.0.join("more");
    fs::write(&more, "more").unwrap();
    add_to_zip(&path, "", std::slice::from_ref(&more), Conflict::KeepBoth, &CTL).unwrap();
    assert!(fs::read(&path).unwrap().ends_with(b"hello"));
    // Large archives have the place of everything in an extra field.
    let mut f = File::open(&path).unwrap();
    let records = zip::read(&mut f, &CTL).unwrap();
    let start = now_start(&fs::read(&path).unwrap());
    let mut large = fs::read(&path).unwrap()[..start].to_vec();
    let mut len = 0;
    for r in &records {
        let raw = zip::placed_far(r);
        len += raw.len();
        large.extend(raw)
    }
    large.extend(zip::end(records.len() as u64, len as u64, start as u64, b""));
    drop(f);
    fs::write(&path, &large).unwrap();
    let before = inside(&path, None);
    assert_eq!(before.len(), 4);
    change_zip(&path, &Change::Remove(vec![s("c.txt")]), &CTL).unwrap();
    change_zip(&path, &Change::Rename(vec![(s("more"), s("much more"))]), &CTL).unwrap();
    let got = inside(&path, None);
    assert_eq!(got.keys().collect::<Vec<_>>(), ["inside", "inside/b.txt", "much more"]);
    assert_eq!(got["much more"].as_deref(), Some(&b"more"[..]));
    // Two entries in one place are a trick, and a program in front of it is best left alone.
    let mut twice = by_hand(&[odd("a.txt", b"1"), odd("b.txt", b"2")]);
    let second = now_start(&twice) + 46 + 5 + 42;
    twice[second..second + 4].fill(0);
    fs::write(&path, &twice).unwrap();
    assert!(change_zip(&path, &Change::Remove(vec![s("a.txt")]), &CTL).is_err());
    fs::write(&path, [&mixed(5000)[..], &by_hand(&all)].concat()).unwrap();
    assert!(change_zip(&path, &Change::Remove(vec![s("a.txt")]), &CTL).is_err());
}
/// Where the list of an archive starts.
fn now_start(zip: &[u8]) -> usize {
    zip.windows(4).position(|w| w == b"PK\x01\x02").unwrap()
}
#[test]
fn changing_at_random() {
    use std::collections::BTreeMap;
    let d = temp();
    let path = d.0.join("x.zip");
    let mut x = 77u32;
    let mut roll = move |n: usize| {
        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        (x >> 8) as usize % n
    };
    create(&path, &[], Format::Zip, Level::Normal, None, &CTL).unwrap();
    let mut model: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for round in 0..160 {
        let names: Vec<String> = model.keys().cloned().collect();
        if names.len() < 4 || roll(3) == 0 {
            let name = format!("{}{round}", ["f", "Ü", "long name "][roll(3)]);
            let folder = ["", "one", "one/two"][roll(3)];
            let data = mixed([0, 1, 900, 70_000][roll(4)]);
            fs::write(d.0.join(&name), &data).unwrap();
            add_to_zip(&path, folder, &[d.0.join(&name)], Conflict::KeepBoth, &CTL).unwrap();
            model.insert(if folder.is_empty() { name } else { format!("{folder}/{name}") }, data);
        } else {
            let mut some: Vec<String> = (0..1 + roll(3)).map(|_| names[roll(names.len())].clone()).collect();
            some.sort();
            some.dedup();
            if roll(2) == 0 {
                some.iter().for_each(|n| drop(model.remove(n)));
                change_zip(&path, &Change::Remove(some), &CTL).unwrap();
            } else {
                let new = |n: &String| (n.clone(), format!("{}{}", &n[..n.rfind('/').map_or(0, |i| i + 1)], ["r", "é", "something longer "][round % 3].to_owned() + &format!("{round} {}", n.len()) + &n.replace('/', "")));
                let all: Vec<_> = some.iter().map(new).collect();
                for (a, b) in &all {
                    let data = model.remove(a).unwrap();
                    model.insert(b.clone(), data);
                }
                change_zip(&path, &Change::Rename(all), &CTL).unwrap();
            }
        }
        if round % 8 == 0 || round > 155 {
            let files: BTreeMap<_, _> = inside(&path, None).into_iter().filter_map(|(k, v)| v.map(|v| (k, v))).collect();
            assert!(files == model, "round {round}: {:?} and not {:?}", files.keys(), model.keys());
        }
    }
    // Windows agrees.
    let out = Command::new(PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/tar.exe")).creation_flags(0x08000000).arg("-tf").arg(&path).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.ends_with('/')).count(), model.len());
}
#[test]
fn deflate64() {
    // Explorer does this for large files. By hand it is "a" and a match of 60003 bytes, one back.
    let d = temp();
    let path = d.0.join("x.zip");
    let mut bits = vec![true, true, false];
    let code = |bits: &mut Vec<bool>, v: u32, n: u32| (0..n).rev().for_each(|i| bits.push(v >> i & 1 == 1));
    code(&mut bits, 0x30 + b'a' as u32, 8);
    code(&mut bits, 0b11000000 + 285 - 280, 8);
    (0..16).for_each(|i| bits.push(60000 >> i & 1 == 1));
    bits.extend([false; 12]);
    let packed: Vec<u8> = bits.chunks(8).map(|c| c.iter().enumerate().fold(0, |b, (i, v)| b | (*v as u8) << i)).collect();
    let data = vec![b'a'; 60004];
    let mut crc = flate2::Crc::new();
    crc.update(&data);
    // `stamp` is where the checksum comes from for something that is packed.
    fs::write(&path, by_hand(&[Odd { method: 9, size: 60004, stamp: crc.sum(), ..odd("big.txt", &packed) }])).unwrap();
    unpack(&path, &d.0.join("out")).unwrap();
    assert!(fs::read(d.0.join("out/big.txt")).unwrap() == data);
}
/// A TAR file: name, kind, where it leads, and what is in it.
fn tar(all: &[(&str, u8, &str, &[u8])]) -> Vec<u8> {
    let mut out = vec![];
    for (name, kind, to, data) in all {
        let mut h = [0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[100..107].copy_from_slice(b"0000644");
        h[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
        h[136..147].copy_from_slice(format!("{:011o}", 1_000_000_000).as_bytes());
        h[156] = *kind;
        h[157..157 + to.len()].copy_from_slice(to.as_bytes());
        h[257..265].copy_from_slice(b"ustar\x0000");
        h[148..156].fill(b' ');
        let sum: u32 = h.iter().map(|b| *b as u32).sum();
        h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        out.extend(h);
        out.extend(*data);
        out.resize(out.len().next_multiple_of(512), 0)
    }
    out.extend([0; 1024]);
    out
}
#[test]
fn tar_from_linux() {
    let d = temp();
    let path = d.0.join("x.tar");
    let out = d.0.join("out");
    let large = mixed(700_000);
    let all: &[(&str, u8, &str, &[u8])] = &[
        ("./", b'5', "", b""),
        ("./app/", b'5', "", b""),
        ("./app/aux.c", b'0', "", b"aux"),
        ("./app/größe: 1?.txt", b'0', "", b"old"),
        ("./app/größe: 1?.txt", b'0', "", b"new"),
        ("./app/large", b'0', "", &large),
        ("./app/same", b'1', "./app/large", b""),
        ("./app/twin.c", b'1', "./app/aux.c", b""),
        ("./app/link", b'2', "../../etc/passwd", b""),
        ("./app/lost", b'1', "nowhere", b""),
        ("./app/pipe", b'6', "", b""),
        ("/usr/bin/x", b'0', "", b"x"),
    ];
    fs::write(&path, tar(all)).unwrap();
    assert!(!is_zip(&path));
    assert_eq!(names(&path), ["app", "app/_aux.c", "app/größe_ 1_.txt", "app/large", "app/same", "app/twin.c", "usr", "usr/bin", "usr/bin/x"]);
    let got = unpack(&path, &out).unwrap();
    assert_eq!(got, Unpacked { paths: vec![out.join("app"), out.join("usr")], links: 3 });
    for (name, data) in [("_aux.c", &b"aux"[..]), ("größe_ 1_.txt", b"new"), ("large", &large), ("same", &large), ("twin.c", b"aux")] {
        assert!(fs::read(out.join("app").join(name)).unwrap() == data, "{name}");
        assert_eq!(time_of(&out.join("app").join(name)), 1_000_000_000, "{name}");
    }
    // The same when it is compressed, once in one go and once with a look at it first.
    let gz = d.0.join("x.tar.gz");
    for (some, links) in [(tar(all), 3), (tar(&[&all[..3], &all[4..]].concat()), 3), (tar(&all[..3]), 0)] {
        let mut z = flate2::write::GzEncoder::new(vec![], flate2::Compression::default());
        z.write_all(&some).unwrap();
        fs::write(&gz, z.finish().unwrap()).unwrap();
        let to = d.0.join(format!("gz {}", some.len()));
        let got = unpack(&gz, &to).unwrap();
        assert_eq!((got.links, got.paths[0].clone()), (links, to.join("app")));
        assert_eq!(time_of(&to.join("app/_aux.c")), 1_000_000_000);
        if some.len() > 5000 {
            assert_eq!(fs::read(to.join("app/größe_ 1_.txt")).unwrap(), b"new");
            assert!(fs::read(to.join("app/same")).unwrap() == large && time_of(&to.join("app/same")) == 1_000_000_000);
        }
    }
    // Only the second name of a file, without the first.
    let got = extract(&path, &["app/twin.c".into()], &out, Conflict::KeepBoth, None, &CTL).unwrap();
    assert_eq!((got.paths.len(), fs::read(out.join("twin.c")).unwrap()), (1, b"aux".to_vec()));
    // Nothing gets out of the folder, and half an archive is none.
    for name in ["../x", "a/../../x"] {
        fs::write(&path, tar(&[("ok", b'0', "", b"1"), (name, b'0', "", b"x")])).unwrap();
        assert!(matches!(unpack(&path, &d.0.join("no")), Err(Error::Unsafe(_))));
    }
    let whole = tar(all);
    for n in [100, 5000, 400_000] {
        fs::write(&path, &whole[..n]).unwrap();
        assert!(unpack(&path, &d.0.join("no")).is_err(), "{n}");
    }
    assert!(!d.0.join("no").exists());
    fs::write(&path, mixed(9000)).unwrap();
    assert!(list(&path, &CTL).is_err());
}
#[test]
fn only_compressed() {
    let d = temp();
    let path = d.0.join("notes.txt.gz");
    let data = mixed(400_000);
    let mut z = flate2::write::GzEncoder::new(vec![], flate2::Compression::default());
    z.write_all(&data).unwrap();
    fs::write(&path, z.finish().unwrap()).unwrap();
    assert!(system::pour(&path, &d.0, u64::MAX, None, &CTL).unwrap().is_some());
    fs::remove_file(d.0.join("notes.txt")).unwrap();
    assert_eq!(system::pour(&path, &d.0, 1000, None, &CTL).unwrap_err(), Error::DiskFull);
    let all = list(&path, &CTL).unwrap();
    assert!(all.len() == 1 && all[0].path == "notes.txt" && all[0].size == 400_000, "{all:?}");
    let got = extract_here(&path, None, &CTL).unwrap();
    assert_eq!(got.paths, [d.0.join("notes.txt")]);
    assert!(fs::read(&got.paths[0]).unwrap() == data);
    assert_eq!(extract_here(&path, None, &CTL).unwrap().paths, [d.0.join("notes (2).txt")]);
    fs::write(&path, "only its name says so").unwrap();
    assert!(list(&path, &CTL).is_err() && extract_here(&path, None, &CTL).is_err());
}
#[test]
fn drives_that_keep_no_notes() {
    let d = temp();
    let p = d.0.join("a.zip");
    fs::write(&p, "x").unwrap();
    // A note about a note is turned down with the same number as any note on a USB stick.
    assert_eq!(File::open(zone(&zone(&p))).unwrap_err().raw_os_error(), Some(123));
    assert!(matches!(mark(&zone(&p)), Ok(None)));
}

#[test]
fn swapped_halfway() {
    let d = temp();
    let [at, new, spare] = ["a.zip", "new.zip", "old.zip"].map(|n| d.0.join(n));
    let say = |p: &Path| fs::read_to_string(p).unwrap_or_default();
    fs::write(&at, "one").unwrap();
    fs::write(&new, "two").unwrap();
    swap(&at, &new, &spare).unwrap();
    assert_eq!((say(&at), say(&spare)), ("two".into(), "one".into()));
    // The old one is out of the way already.
    fs::rename(&at, &spare).unwrap();
    fs::write(&new, "three").unwrap();
    swap(&at, &new, &spare).unwrap();
    assert_eq!((say(&at), new.exists(), spare.exists()), ("three".into(), false, false));
    // And something holds on to the new one: then it is as if nothing had happened.
    fs::rename(&at, &spare).unwrap();
    fs::write(&new, "four").unwrap();
    use std::os::windows::fs::OpenOptionsExt;
    let held = File::options().read(true).share_mode(1).open(&new).unwrap();
    assert!(swap(&at, &new, &spare).is_err());
    assert_eq!(say(&at), "three");
    drop(held);
}

#[test]
fn next_to_it() {
    let d = temp();
    for (name, short) in [("a.zip", "a"), ("a.b.rar", "a.b"), ("a.tar.gz", "a"), ("A.TAR.XZ", "A"), ("a.tgz", "a"), ("notes.txt.gz", "notes.txt"), (".tar.gz", ".tar"), ("ä.tar", "ä")] {
        assert_eq!(stem(Path::new(name)), short);
    }
    for (name, all, new) in [
        // One thing goes there directly, and several get a folder with the name of the archive.
        ("one.zip", &["a.txt"][..], "a.txt"),
        ("a folder.zip", &["f/1", "f/2"], "f"),
        ("two.zip", &["1", "2"], "two"),
        ("v1.2.zip", &["1", "2"], "v1.2"),
        ("nothing.zip", &[], "nothing"),
    ] {
        let zip = d.0.join(name);
        fs::write(&zip, fake(all)).unwrap();
        assert_eq!(extract_here(&zip, None, &CTL).unwrap().paths, [d.0.join(new)]);
        assert!(d.0.join(new).exists());
    }
    let tgz = d.0.join("x.tar.gz");
    create(&tgz, &[d.0.join("a.txt"), d.0.join("f")], Format::TarGz, Level::Normal, None, &CTL).unwrap();
    assert_eq!(extract_here(&tgz, None, &CTL).unwrap().paths, [d.0.join("x")]);
    assert_eq!(extract_here(&tgz, None, &CTL).unwrap().paths, [d.0.join("x (2)")]);
    // Into a folder that has some of it.
    let to = d.0.join("x");
    fs::write(to.join("a.txt"), b"mine").unwrap();
    fs::remove_file(to.join("f/1")).unwrap();
    for (mode, a, n) in [(Conflict::Skip, &b"mine"[..], 2), (Conflict::KeepBoth, b"mine", 4), (Conflict::Replace, b"x", 4)] {
        extract(&tgz, &[], &to, mode, None, &CTL).unwrap();
        assert_eq!(fs::read(to.join("a.txt")).unwrap(), a, "{mode:?}");
        assert_eq!(fs::read_dir(to.join("f")).unwrap().count(), n, "{mode:?}");
    }
}
#[test]
fn links_of_this_pc() {
    let d = temp();
    let src = d.0.join("src");
    let other = d.0.join("other");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("secret"), b"s").unwrap();
    fs::write(src.join("a"), b"a").unwrap();
    // A junction can be made without any rights.
    assert!(powershell("New-Item -ItemType Junction -Path $env:ARCHIVE_OUT -Target $env:ARCHIVE_IN | Out-Null", &other, &src.join("j")));
    for format in [Format::Zip, Format::Tar] {
        let file = d.0.join(format!("x.{}", format.ext()));
        assert_eq!(create(&file, std::slice::from_ref(&src), format, Level::Fast, None, &CTL), Ok(Packed { links: 1, changed: vec![] }));
        assert_eq!(names(&file), ["src", "src/a"]);
    }
    // Unpacking through one is fine, since it was chosen.
    let got = extract(&d.0.join("x.zip"), &[], &src.join("j/deeper"), Conflict::KeepBoth, None, &CTL).unwrap();
    assert_eq!(got.paths, [src.join("j/deeper/src")]);
    assert!(other.join("deeper/src/a").is_file());
    fs::remove_dir(src.join("j")).unwrap();
}
#[test]
fn in_use() {
    use std::os::windows::fs::OpenOptionsExt;
    let d = temp();
    let file = d.0.join("busy.txt");
    fs::write(&file, b"1").unwrap();
    let _held = File::options().read(true).write(true).share_mode(0).open(&file).unwrap();
    for format in [Format::Zip, Format::SevenZ] {
        let to = d.0.join(format!("x.{}", format.ext()));
        assert!(matches!(create(&to, std::slice::from_ref(&file), format, Level::Fast, None, &CTL), Err(Error::Io(m)) if m.contains("busy.txt") && m.contains("using")));
        assert!(!to.exists());
    }
    assert_eq!(fs::read_dir(&d.0).unwrap().count(), 1);
}
#[test]
fn random_and_truncated() {
    let d = temp();
    let zip = d.0.join("random.zip");
    let valid = fake(&["name"]);
    let random = mixed(6000);
    for i in 0..valid.len() {
        fs::write(&zip, &valid[..i]).unwrap();
        // Without the list at the end, everything up to where it breaks off can still be found.
        assert!(!is_zip(&zip));
        let all = list(&zip, &CTL);
        assert!(if i < 4 { all.is_err() } else { all.is_err() || all.unwrap().len() <= 1 }, "{i}");
        let to = d.0.join(format!("{i}"));
        if unpack(&zip, &to).is_ok_and(|u| !u.paths.is_empty()) {
            assert_eq!(fs::read(to.join("name")).unwrap(), b"x", "{i}")
        }
    }
    for i in 0..100 {
        fs::write(&zip, &random[i..i + 256]).unwrap();
        let _ = list(&zip, &CTL);
    }
}
#[test]
fn cancelled() {
    let d = temp();
    let source = d.0.join("x");
    fs::write(&source, mixed(65536)).unwrap();
    let zip = d.0.join("c.zip");
    let flag = AtomicBool::new(false);
    let c = Control {
        cancel: &flag,
        progress: &|_, _, _| flag.store(true, Ordering::Relaxed),
    };
    assert_eq!(
        create(
            &zip,
            std::slice::from_ref(&source),
            Format::Zip,
            Level::Fast,
            None,
            &c
        ),
        Err(Error::Cancelled)
    );
    assert!(!zip.exists());
    assert_eq!(fs::read_dir(&d.0).unwrap().count(), 1);
    create(&zip, &[source], Format::Zip, Level::Fast, None, &CTL).unwrap();
    flag.store(false, Ordering::Relaxed);
    let out = d.0.join("out");
    assert_eq!(
        extract(&zip, &[], &out, Conflict::Replace, None, &c),
        Err(Error::Cancelled)
    );
    assert!(!out.exists());
}
#[test]
#[ignore]
fn speed() {
    let d = temp();
    let src = d.0.join("mixed");
    fs::create_dir(&src).unwrap();
    let chunk = mixed(1 << 20);
    let mut f = File::create(src.join("big.bin")).unwrap();
    for _ in 0..150 {
        f.write_all(&chunk).unwrap()
    }
    drop(f);
    for i in 0..200 {
        fs::write(src.join(format!("{i}.dat")), &chunk[..256 * 1024]).unwrap()
    }
    let ours = d.0.join("ours.zip");
    let theirs = d.0.join("other.zip");
    let now = Instant::now();
    create(
        &ours,
        std::slice::from_ref(&src),
        Format::Zip,
        Level::Normal,
        None,
        &CTL,
    )
    .unwrap();
    let elapsed = now.elapsed();
    let now = Instant::now();
    assert!(powershell("$ErrorActionPreference='Stop'; Compress-Archive -LiteralPath $env:ARCHIVE_IN -DestinationPath $env:ARCHIVE_OUT",&src,&theirs));
    println!(
        "200 MiB: native {:?}, {} bytes; Compress-Archive {:?}, {} bytes",
        elapsed,
        ours.metadata().unwrap().len(),
        now.elapsed(),
        theirs.metadata().unwrap().len()
    );
}
#[test]
fn picked_parts_land_without_the_folders_above_them() {
    let d = temp();
    fs::create_dir_all(d.0.join("a/b/deep")).unwrap();
    for f in ["a/b/deep/x.txt", "a/b/y.txt", "a/bee.txt", "a/z.txt"] {
        fs::write(d.0.join(f), f).unwrap();
    }
    let zip = d.0.join("x.zip");
    let all = [d.0.join("a")];
    create(&zip, &all, Format::Zip, Level::Fast, None, &CTL).unwrap();
    let out = d.0.join("out");
    let only = ["a/b".to_string(), "a/z.txt".to_string()];
    let tops = extract(&zip, &only, &out, Conflict::KeepBoth, None, &CTL).unwrap().paths;
    assert_eq!(tops, [out.join("b"), out.join("z.txt")]);
    assert_eq!(fs::read(out.join("b/deep/x.txt")).unwrap(), b"a/b/deep/x.txt");
    assert_eq!(fs::read(out.join("z.txt")).unwrap(), b"a/z.txt");
    assert!(!out.join("bee.txt").exists() && !out.join("a").exists());
}
#[test]
#[ignore]
fn speed_of_many() {
    let d = temp();
    let src = d.0.join("many");
    for k in 0..50 {
        fs::create_dir_all(src.join(format!("folder {k}"))).unwrap();
        for i in 0..100 {
            fs::write(src.join(format!("folder {k}/{i}.txt")), &mixed(3000 + i)[..]).unwrap();
        }
    }
    let tar = |args: &[&std::ffi::OsStr]| {
        let now = Instant::now();
        assert!(Command::new("C:/Windows/System32/tar.exe").creation_flags(0x08000000).args(args).status().unwrap().success());
        now.elapsed().as_millis()
    };
    for format in Format::ALL {
        let file = d.0.join(format!("x.{}", format.ext()));
        let ms = |f: &mut dyn FnMut()| {
            let now = Instant::now();
            f();
            now.elapsed().as_millis()
        };
        let made = ms(&mut || assert_eq!(create(&file, std::slice::from_ref(&src), format, Level::Normal, None, &CTL), Ok(Packed::default())));
        let listed = ms(&mut || assert_eq!(list(&file, &CTL).unwrap().len(), 5051));
        let unpacked = ms(&mut || assert_eq!(unpack(&file, &d.0.join(format!("{format:?}"))).unwrap().paths.len(), 1));
        let some = ms(&mut || assert_eq!(extract(&file, &["many/folder 1".into()], &d.0.join(format!("{format:?} some")), Conflict::KeepBoth, None, &CTL).unwrap().paths.len(), 1));
        let out = d.0.join(format!("{format:?} sys"));
        fs::create_dir(&out).unwrap();
        let theirs = tar(&["-xf".as_ref(), file.as_ref(), "-C".as_ref(), out.as_ref()]);
        println!("speed: {format:?} {} KB: made {made} ms, listed {listed} ms, unpacked {unpacked} ms (Windows' tar {theirs} ms), 100 of the 5000 files {some} ms", file.metadata().unwrap().len() >> 10);
    }
}
/// Thousands of broken archives. Nothing may crash or hang, whatever is in them.
#[test]
#[ignore]
fn broken() {
    let d = temp();
    let src = d.0.join("src");
    fs::create_dir_all(src.join("a/b")).unwrap();
    for i in 0..12 {
        fs::write(src.join(format!("a/{i} é.txt")), &mixed(700 * i)[..]).unwrap();
    }
    let mut files: Vec<PathBuf> = Format::ALL.iter().map(|f| d.0.join(format!("x.{}", f.ext()))).collect();
    for (f, to) in Format::ALL.iter().zip(&files) {
        create(to, std::slice::from_ref(&src), *f, Level::Normal, None, &CTL).unwrap();
    }
    let locked = d.0.join("locked.zip");
    create(&locked, std::slice::from_ref(&src), Format::Zip, Level::Normal, Some("x"), &CTL).unwrap();
    let cab = d.0.join("x.cab");
    let made = Command::new("C:/Windows/System32/makecab.exe").creation_flags(0x08000000).arg(src.join("a/9 é.txt")).arg(&cab).output();
    assert!(made.unwrap().status.success());
    files.extend([locked, cab]);
    // Says which one it was when it doesn't come back.
    static AT: AtomicU64 = AtomicU64::new(0);
    static SINCE: AtomicU64 = AtomicU64::new(0);
    let start = Instant::now();
    thread::spawn(move || loop {
        thread::sleep(Duration::from_millis(500));
        if start.elapsed().as_millis() as u64 > SINCE.load(Ordering::Relaxed) + 10_000 {
            println!("broken: number {} hangs", AT.load(Ordering::Relaxed));
            std::process::exit(9)
        }
    });
    let from = std::env::var("FROM").ok().and_then(|v| v.parse().ok()).unwrap_or(0u64);
    let count = std::env::var("COUNT").ok().and_then(|v| v.parse().ok()).unwrap_or(4000u64);
    let (mut fine, mut wrong) = (0, 0);
    for n in from..from + count {
        AT.store(n, Ordering::Relaxed);
        SINCE.store(start.elapsed().as_millis() as u64, Ordering::Relaxed);
        let mut x = n.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut some = |most: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 8) as usize % most.max(1)
        };
        let file = &files[n as usize % files.len()];
        let mut b = fs::read(file).unwrap();
        for _ in 0..1 + some(8) {
            let (at, len) = (some(b.len()), some(40));
            match some(5) {
                0 => b.truncate(at.max(1)),
                1 => b[at] = 0xff,
                2 => b[at] ^= 1 << some(8),
                3 => {
                    // Near the ends is what says how everything is put together.
                    let at = if some(2) == 0 { some(b.len().min(600)) } else { b.len() - 1 - some(b.len().min(600)) };
                    b[at] = some(256) as u8
                }
                _ => {
                    let part = b[at..(at + len).min(b.len())].to_vec();
                    let to = some(b.len());
                    b.splice(to..to, part);
                }
            }
        }
        let path = d.0.join(format!("b{n}")).with_extension(file.file_name().unwrap().to_string_lossy().split_once('.').unwrap().1);
        fs::write(&path, b).unwrap();
        let to = d.0.join(format!("o{n}"));
        let _ = list(&path, &CTL);
        match extract(&path, &[], &to, Conflict::KeepBoth, Some("x"), &CTL) {
            Ok(_) => fine += 1,
            Err(_) => {
                assert!(!to.exists(), "{n}");
                wrong += 1
            }
        }
        let _ = fs::remove_dir_all(&to);
        fs::remove_file(&path).unwrap()
    }
    println!("broken: {count} from {from}: {fine} still readable, {wrong} refused, {:?}", start.elapsed());
}
