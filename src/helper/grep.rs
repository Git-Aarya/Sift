//! Searching inside files.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

use fileops::Progress;

use super::Outcome;
use crate::sys::list::{self, CLOUD_ONLY};
use crate::sys::{office, wide};

/// Larger files are nearly always data and not something people wrote.
const MOST_BYTES: u64 = 64 << 20;

/// Looks for `text` in every file below `folders` that the rest of the query lets through.
pub fn run(folders: &[PathBuf], query: &str, text: &str, most: usize, stop: &AtomicBool, step: &(dyn Fn(Progress, &str) + Sync), found: &(dyn Fn(PathBuf, u32, String) + Sync)) -> Outcome {
    let q = crate::app::parse_query(query);
    let needle = Needle::new(text);
    let queue = Mutex::new(folders.to_vec());
    let (busy, hits) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let (files, bytes) = (AtomicU64::new(0), AtomicU64::new(0));
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 12);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                let mut buf = Vec::new();
                loop {
                    if stop.load(Ordering::Relaxed) || hits.load(Ordering::Relaxed) >= most {
                        return;
                    }
                    let next = {
                        let mut all = queue.lock().unwrap();
                        let next = all.pop();
                        if next.is_some() {
                            busy.fetch_add(1, Ordering::SeqCst);
                        }
                        next
                    };
                    let Some(dir) = next else {
                        // Others may still find folders to look in.
                        if busy.load(Ordering::SeqCst) == 0 {
                            return;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(2));
                        continue;
                    };
                    step(Progress { files: files.load(Ordering::Relaxed), bytes: bytes.load(Ordering::Relaxed), counting: true, ..Default::default() }, &dir.to_string_lossy());
                    if let Ok(l) = list::read(&dir, &mut |_| !stop.load(Ordering::Relaxed)) {
                        let mut deeper = Vec::new();
                        let inside = q.path.is_empty() || {
                            let path = dir.to_string_lossy().to_lowercase().replace('/', "\\");
                            q.path.iter().all(|p| path.contains(p))
                        };
                        for i in 0..l.len() {
                            let e = &l.entries[i];
                            if e.is_dir() {
                                if !e.link && !e.is_hidden() && e.attrs & CLOUD_ONLY == 0 {
                                    deeper.push(l.path(i));
                                }
                                continue;
                            }
                            // Reading a file that is only in the cloud would download it.
                            if !inside || e.size == 0 || e.size > MOST_BYTES || e.attrs & CLOUD_ONLY != 0 || (e.kind.is_media() && !maybe_text(l.ext(i))) || !q.matches(l.name_bytes(i), l.ext(i), e.size, e.modified as u64, e.attrs) {
                                continue;
                            }
                            if stop.load(Ordering::Relaxed) || hits.load(Ordering::Relaxed) >= most {
                                break;
                            }
                            let p = l.path(i);
                            files.fetch_add(1, Ordering::Relaxed);
                            bytes.fetch_add(e.size, Ordering::Relaxed);
                            if let Some((line, at)) = needle.look_in(&p, &mut buf) {
                                if hits.fetch_add(1, Ordering::Relaxed) < most {
                                    found(p, line, at);
                                }
                            }
                        }
                        if !deeper.is_empty() {
                            queue.lock().unwrap().extend(deeper);
                        }
                    }
                    busy.fetch_sub(1, Ordering::SeqCst);
                }
            });
        }
    });
    Outcome { files: files.into_inner(), bytes: bytes.into_inner(), stopped: stop.load(Ordering::Relaxed), ..Default::default() }
}

/// Endings that say nothing about what is inside.
fn maybe_text(ext: &[u8]) -> bool {
    [&b"bak"[..], b"old", b"tmp", b"dat"].iter().any(|e| ext.eq_ignore_ascii_case(e))
}

/// What to look for, ready for comparing without regard to upper and lower case.
struct Needle {
    low: String,
    /// The first byte in both cases, for finding candidates quickly.
    first: (u8, u8),
    ascii: bool,
}

impl Needle {
    fn new(text: &str) -> Self {
        let low = text.to_lowercase();
        let b = low.bytes().next().unwrap_or(0);
        Self { ascii: low.is_ascii(), first: (b, b.to_ascii_uppercase()), low }
    }

    /// The first place in a file: line number and the line itself.
    fn look_in(&self, p: &Path, buf: &mut Vec<u8>) -> Option<(u32, String)> {
        const MOST_TEXT: usize = 8 << 20;
        let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if office::is_filtered(&ext) {
            return self.look(convert::words(p, MOST_TEXT, &|| false)?.as_bytes());
        }
        buf.clear();
        let mut f = File::open(wide::literal(p)).ok()?;
        if office::is_zipped(&ext) {
            f.read_to_end(buf).ok()?;
            return self.look(office::zipped(buf, MOST_TEXT)?.as_bytes());
        }
        f.by_ref().take(4096).read_to_end(buf).ok()?;
        let big = buf.starts_with(&[0xfe, 0xff]);
        let wide = big || buf.starts_with(&[0xff, 0xfe]);
        // A zero byte near the start means it isn't text, and the rest needn't be read.
        if !wide && buf.contains(&0) {
            return None;
        }
        f.read_to_end(buf).ok()?;
        // UTF-16, as Notepad and PowerShell used to write.
        if wide {
            let words: Vec<u16> = buf[2..].chunks_exact(2).map(|c| if big { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) }).collect();
            return self.look(String::from_utf16_lossy(&words).as_bytes());
        }
        self.look(buf)
    }

    fn look(&self, hay: &[u8]) -> Option<(u32, String)> {
        let at = if self.ascii {
            let n = self.low.as_bytes();
            let mut from = 0;
            loop {
                let i = from + memchr::memchr2(self.first.0, self.first.1, hay.get(from..)?)?;
                if hay.len() - i < n.len() {
                    return None;
                }
                if hay[i..i + n.len()].eq_ignore_ascii_case(n) {
                    break i;
                }
                from = i + 1;
            }
        } else {
            // Lower-casing can change byte lengths. Map the match back to the original line.
            let mut start = 0;
            for raw in hay.split(|b| matches!(b, b'\r' | b'\n')) {
                let line = String::from_utf8_lossy(raw);
                if let Some(offset) = line.to_lowercase().find(&self.low) {
                    let mut low = 0;
                    let at = line.char_indices().find(|(_, c)| {
                        low += c.to_lowercase().map(char::len_utf8).sum::<usize>();
                        low > offset
                    }).map_or(0, |(i, _)| i);
                    let from = line.ceil_char_boundary(at.saturating_sub(40));
                    return Some((line_number(&hay[..start]), shorten(&line[from..])));
                }
                start += raw.len() + 1;
            }
            return None;
        };
        let start = memchr::memrchr2(b'\r', b'\n', &hay[..at]).map_or(0, |i| i + 1);
        let end = memchr::memchr2(b'\r', b'\n', &hay[at..]).map_or(hay.len(), |i| at + i);
        let line = line_number(&hay[..start]);
        // A very long line is shown from a little before the match.
        let mut from = if at - start > 80 { at - 40 } else { start };
        while from < at && hay[from] & 0xc0 == 0x80 {
            from += 1;
        }
        Some((line, shorten(&String::from_utf8_lossy(&hay[from..end.min(at + 800)]))))
    }
}

fn line_number(before: &[u8]) -> u32 {
    1 + memchr::memchr2_iter(b'\r', b'\n', before).filter(|&i| before[i] == b'\n' || before.get(i + 1) != Some(&b'\n')).count() as u32
}

fn shorten(s: &str) -> String {
    s.trim().chars().map(|c| if c == '\t' { ' ' } else { c }).take(200).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_folder_filter() {
        let d = std::env::temp_dir().join(format!("grep-within-{}", std::process::id()));
        std::fs::create_dir_all(d.join("chosen folder")).unwrap();
        for path in ["x.txt", "chosen folder/y.txt"] {
            std::fs::write(d.join(path), "needle").unwrap();
        }
        let hits = Mutex::new(Vec::new());
        run(std::slice::from_ref(&d), "in:\"chosen folder\" text:needle", "needle", 10, &AtomicBool::new(false), &|_, _| {}, &|p, _, _| hits.lock().unwrap().push(p));
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(hits.into_inner().unwrap(), [d.join("chosen folder/y.txt")]);
    }

    #[test]
    fn unicode_hit_in_long_line() {
        let text = format!("{}été", "x".repeat(400));
        assert!(Needle::new("été").look(text.as_bytes()).unwrap().1.contains("été"));
        let text = format!("{}find", "界".repeat(40));
        assert!(!Needle::new("find").look(text.as_bytes()).unwrap().1.contains('\u{fffd}'));
    }

    #[test]
    fn mixed_newlines() {
        for word in ["find", "été"] {
            assert_eq!(Needle::new(word).look("a\r\nb\rc\nfind été\rend".as_bytes()), Some((4, "find été".into())));
        }
    }

    #[test]
    fn big_endian_text() {
        let path = std::env::temp_dir().join(format!("grep-be-{}.txt", std::process::id()));
        let bytes: Vec<u8> = "\u{feff}one\nfind".encode_utf16().flat_map(u16::to_be_bytes).collect();
        std::fs::write(&path, bytes).unwrap();
        let hit = Needle::new("find").look_in(&path, &mut Vec::new());
        std::fs::remove_file(path).unwrap();
        assert_eq!(hit, Some((2, "find".into())));
    }

    #[test]
    fn finds_the_line() {
        let n = Needle::new("InVoice");
        assert_eq!(n.look(b"one\r\ntwo\n\tthe invoice 42 \nend"), Some((3, "the invoice 42".into())));
        assert_eq!(n.look(b"nothing here"), None);
        assert_eq!(n.look(b"invoic"), None);
        let n = Needle::new("GRÖSSE");
        assert_eq!(n.look("a\nb größe\n".as_bytes()), None, "ß isn't ss");
        assert_eq!(Needle::new("Größe").look("a\nb größe\n".as_bytes()), Some((2, "b größe".into())));
    }

    #[test]
    fn looks_through_folders() {
        let d = std::env::temp_dir().join(format!("grep-test-{}", std::process::id()));
        std::fs::create_dir_all(d.join("a/b")).unwrap();
        std::fs::write(d.join("a/b/x.txt"), "hello needle").unwrap();
        std::fs::write(d.join("y.md"), "NEEDLE").unwrap();
        std::fs::write(d.join("z.dat"), b"\0needle").unwrap();
        std::fs::write(d.join("old.BAK"), "\r\n needle").unwrap();
        std::fs::write(d.join("app.dll"), "needle").unwrap();
        let dot = d.join("trailing.");
        std::fs::write(wide::literal(&dot), "found needle here").unwrap();
        let hits = Mutex::new(Vec::new());
        let r = run(&[d.clone()], "", "needle", 100, &AtomicBool::new(false), &|_, _| {}, &|p, l, _| hits.lock().unwrap().push((p.file_name().unwrap().to_string_lossy().into_owned(), l)));
        let mut hits = hits.into_inner().unwrap();
        hits.sort();
        assert_eq!(hits, [("old.BAK".to_string(), 2), ("trailing.".to_string(), 1), ("x.txt".to_string(), 1), ("y.md".to_string(), 1)]);
        assert_eq!(r.files, 5);
        hits.clear();
        run(&[d.clone()], "ext:md", "needle", 100, &AtomicBool::new(false), &|_, _| {}, &|_, _, _| ());
        let _ = std::fs::remove_file(wide::literal(&dot));
        std::fs::remove_dir_all(d).unwrap();
    }
}
