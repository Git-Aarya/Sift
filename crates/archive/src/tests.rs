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
        assert_eq!(list(&zip, None, &CTL).unwrap().len(), 4);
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
    assert!(list(&zip, None, &CTL).unwrap().is_empty());
    let file = d.0.join("a");
    fs::write(&file, b"first").unwrap();
    for mode in [Conflict::KeepBoth, Conflict::KeepBoth, Conflict::Replace] {
        add_to_zip(&zip, "test", std::slice::from_ref(&file), mode, &CTL).unwrap();
        fs::write(&file, b"second").unwrap()
    }
    let v = list(&zip, None, &CTL).unwrap();
    assert_eq!(v.len(), 3);
    assert_eq!(v[0].path, "test");
    fs::write(zone(&zip), b"[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
    let out = extract_here(&zip, None, &CTL).unwrap();
    assert_eq!(fs::read(out.join("a")).unwrap(), b"second");
    assert!(zone(&out.join("a")).exists());
    assert!(create(&zip, &[], Format::Zip, Level::Fast, None, &CTL).is_err())
}
#[test]
fn tar_roundtrip() {
    let d = temp();
    let name = "two words é.txt";
    let src = d.0.join(name);
    fs::write(&src, b"check").unwrap();
    for format in Format::ALL.into_iter().skip(1) {
        let path = d.0.join(format!("a.{}", format.ext()));
        let dest = d.0.join(format.ext());
        create(
            &path,
            std::slice::from_ref(&src),
            format,
            Level::Fast,
            None,
            &CTL,
        )
        .unwrap_or_else(|e| panic!("{format:?}: {e}"));
        let entries = list(&path, None, &CTL).unwrap_or_else(|e| panic!("{format:?}: {e}"));
        assert_eq!(entries[0].path, name);
        extract(&path, &[], &dest, Conflict::KeepBoth, None, &CTL)
            .unwrap_or_else(|e| panic!("{format:?}: {e}"));
        assert_eq!(fs::read(dest.join(name)).unwrap(), b"check")
    }
}
fn fake(names: &[&str], size: u32) -> Vec<u8> {
    let mut data = vec![];
    let mut dir = vec![];
    for name in names {
        let name = name.as_bytes();
        let offset = data.len() as u32;
        let mut h = vec![0; 26];
        h[0] = 20;
        h[2..4].copy_from_slice(&2048u16.to_le_bytes());
        h[14..18].copy_from_slice(&1u32.to_le_bytes());
        h[18..22].copy_from_slice(&size.to_le_bytes());
        h[22..24].copy_from_slice(&(name.len() as u16).to_le_bytes());
        let mut crc = flate2::Crc::new();
        crc.update(b"x");
        h[10..14].copy_from_slice(&crc.sum().to_le_bytes());
        data.extend(b"PK\x03\x04");
        data.extend(&h);
        data.extend(name);
        data.push(b'x');
        dir.extend(b"PK\x01\x02\x14\x00");
        dir.extend(h);
        dir.extend([0; 10]);
        dir.extend(offset.to_le_bytes());
        dir.extend(name);
    }
    let mut end = vec![0; 22];
    end[..4].copy_from_slice(b"PK\x05\x06");
    for i in [8, 10] {
        end[i..i + 2].copy_from_slice(&(names.len() as u16).to_le_bytes())
    }
    end[12..16].copy_from_slice(&(dir.len() as u32).to_le_bytes());
    end[16..20].copy_from_slice(&(data.len() as u32).to_le_bytes());
    data.extend(dir);
    data.extend(end);
    data
}
#[test]
fn hostile() {
    let d = temp();
    let path = d.0.join("evil.zip");
    let out = d.0.join("dest");
    for name in [
        "../x",
        "/root",
        "C:\\x",
        "\\\\server\\share",
        "file:ads",
        "nul.exe",
        "dir/COM1",
        "lpt².txt",
        "a.",
        "a ",
        "a\nb",
        "a\0b",
        "a\\..\\b",
    ] {
        fs::write(&path, fake(&[name], 1)).unwrap();
        assert!(
            matches!(
                extract(&path, &[], &out, Conflict::KeepBoth, None, &CTL),
                Err(Error::Unsafe(_))
            ),
            "{name:?}"
        );
        assert!(!out.exists())
    }
    fs::write(&path, fake(&["x"], 0)).unwrap();
    assert!(matches!(
        extract(&path, &[], &out, Conflict::KeepBoth, None, &CTL),
        Err(Error::Unsafe(_))
    ));
    let mut bytes = fake(&["x"], 1);
    bytes[31] ^= 1;
    fs::write(&path, bytes).unwrap();
    assert!(extract(&path, &[], &out, Conflict::KeepBoth, None, &CTL).is_err());
    assert!(!out.exists());
    for mode in [Conflict::Skip, Conflict::KeepBoth, Conflict::Replace] {
        fs::write(&path, fake(&["a.txt", "A.txt"], 1)).unwrap();
        let dest = out.join(format!("{mode:?}"));
        extract(&path, &[], &dest, mode, None, &CTL).unwrap();
        assert_eq!(
            fs::read_dir(&dest).unwrap().count(),
            if mode == Conflict::KeepBoth { 2 } else { 1 }
        )
    }
}
#[test]
fn random_and_truncated() {
    let d = temp();
    let zip = d.0.join("random.zip");
    let valid = fake(&["name"], 1);
    let random = mixed(6000);
    for i in 0..valid.len() {
        fs::write(&zip, &valid[..i]).unwrap();
        assert!(list(&zip, None, &CTL).is_err())
    }
    for i in 0..100 {
        fs::write(&zip, &random[i..i + 256]).unwrap();
        let _ = list(&zip, None, &CTL);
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
    let mut tops = extract(&zip, &only, &out, Conflict::KeepBoth, None, &CTL).unwrap();
    tops.sort();
    assert_eq!(tops, [out.join("b"), out.join("z.txt")]);
    assert_eq!(fs::read(out.join("b/deep/x.txt")).unwrap(), b"a/b/deep/x.txt");
    assert_eq!(fs::read(out.join("z.txt")).unwrap(), b"a/z.txt");
    assert!(!out.join("bee.txt").exists() && !out.join("a").exists());
}
