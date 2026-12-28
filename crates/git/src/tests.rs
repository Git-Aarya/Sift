use super::*;
use std::{
    process::Command,
    time::{Instant, SystemTime},
};

struct Fixture {
    root: PathBuf,
    exe: PathBuf,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
impl Fixture {
    fn new() -> Option<Self> {
        let exe = std::env::var_os("ProgramFiles")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join("Git/cmd/git.exe");
        if !exe.is_file() {
            eprintln!("Git is not installed in Program Files. Skipping fixture.");
            return None;
        }
        let root = std::env::temp_dir().join(format!(
            "repo-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let f = Fixture { root, exe };
        fs::write(f.root.join("empty"), "").unwrap();
        fs::create_dir(f.path("")).unwrap();
        f.run(&["init", "-q", "-b", "main"]);
        f.run(&["config", "core.autocrlf", "false"]);
        Some(f)
    }
    fn path(&self, p: &str) -> PathBuf {
        self.root.join("work").join(p)
    }
    fn write(&self, p: &str, s: &str) {
        let file = self.path(p);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, s).unwrap()
    }
    fn command(&self, args: &[&str]) -> std::process::Output {
        let mut cmd = Command::new(&self.exe);
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().to_uppercase().starts_with("GIT_") {
                cmd.env_remove(key);
            }
        }
        cmd.current_dir(self.path(""))
            .env("HOME", &self.root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.root.join("empty"))
            .env("GIT_TERMINAL_PROMPT", "0")
            .args([
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "gc.auto=0",
                "-c",
                "maintenance.auto=false",
            ])
            .args(args)
            .output()
            .unwrap()
    }
    fn run(&self, args: &[&str]) -> String {
        let out = self.command(args);
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
    fn save(&self) {
        self.run(&["add", "-A"]);
        self.run(&["commit", "-qm", "snapshot"]);
    }
    fn result(&self) -> Status {
        read(&self.path(""), &AtomicBool::new(false), None).unwrap()
    }
    fn compare(&self) -> Status {
        let ours = self.result();
        let raw = self.run(&[
            "status",
            "--porcelain=v2",
            "-z",
            "--untracked-files=normal",
            "--ignored=matching",
        ]);
        let mut expected = HashMap::new();
        for row in raw.split('\0').filter(|r| !r.is_empty()) {
            let (state, path) = match row.as_bytes()[0] {
                b'?' => (State::Untracked, &row[2..]),
                b'!' => (State::Ignored, &row[2..]),
                b'u' => (State::Conflict, row.splitn(11, ' ').last().unwrap()),
                b'1' => {
                    let xy = &row[2..4];
                    let state = if xy.contains('D') {
                        State::Deleted
                    } else if xy.contains('A') {
                        State::Added
                    } else {
                        State::Changed
                    };
                    (state, row.splitn(9, ' ').last().unwrap())
                }
                _ => panic!("Unexpected fixture record"),
            };
            expected.insert(PathBuf::from(path.trim_end_matches('/')), state);
        }
        assert_eq!(ours.files, expected);
        ours
    }
}
#[test]
fn working_tree() {
    let Some(f) = Fixture::new() else { return };
    f.write("dir/same", "old\n");
    f.write("dir/change", "old\n");
    f.write("gone", "a");
    f.write(".gitignore", "*.tmp\nout/\n!keep.tmp\n");
    f.write("dir/.gitignore", "!visible.tmp\n");
    f.save();
    f.write("dir/change", "new content\n");
    f.write("dir/a.tmp", "hidden");
    f.write("dir/visible.tmp", "ok");
    f.write("keep.tmp", "ok");
    f.write("out/sub/file", "ignored");
    f.write("fresh/sub/test", "new");
    f.write("added", "a");
    f.run(&["add", "added"]);
    fs::remove_file(f.path("gone")).unwrap();
    let s = f.compare();
    assert_eq!(s.branch.as_deref(), Some("main"));
    assert_eq!(s.commit, f.run(&["rev-parse", "HEAD"])[..7]);
    assert_eq!(s.of(&f.path("DIR")), Some(State::Changed));
    assert_eq!(s.of(&f.path("dir/same")), None);
    assert_eq!(s.of(&f.path("out/sub/file")), Some(State::Ignored));
    assert_eq!(s.of(&f.path("FRESH/sub/test")), Some(State::Untracked));
    assert_eq!(root(&f.path("dir")), Some(f.path("")));
}
#[test]
fn index_versions_and_pack() {
    let Some(f) = Fixture::new() else { return };
    for i in 0..80 {
        f.write(&format!("folder/group/file{i}"), "entry\n")
    }
    f.write("folder/abc", "x");
    f.save();
    f.run(&["gc", "--quiet"]);
    f.run(&["pack-refs", "--all"]);
    f.write("folder/group/new", "new");
    f.run(&["add", "folder/group/new"]);
    f.run(&["update-index", "--index-version", "4"]);
    assert_eq!(
        &fs::read(f.path(".git/index")).unwrap()[4..8],
        &4u32.to_be_bytes()
    );
    let s = f.compare();
    assert_eq!(s.of(&f.path("folder/group/new")), Some(State::Added));
    f.run(&["update-index", "--skip-worktree", "folder/abc"]);
    fs::remove_file(f.path("folder/abc")).unwrap();
    f.run(&["update-index", "--index-version", "3"]);
    f.write("intent", "later");
    f.run(&["add", "-N", "intent"]);
    f.compare();
    f.run(&["checkout", "-q", "--detach"]);
    assert!(f.result().branch.is_none())
}
#[test]
fn branch_and_worktree() {
    let Some(f) = Fixture::new() else { return };
    f.write("text", "original\n");
    f.save();
    f.run(&["worktree", "add", "-q", "-b", "side", "../other"]);
    let path = f.root.join("other");
    let status = read(&path, &AtomicBool::new(false), None).unwrap();
    assert_eq!(status.branch.as_deref(), Some("side"));
    assert_eq!(status.commit, f.result().commit);
    assert!(status.files.is_empty());
    f.run(&["checkout", "-qb", "different"]);
    f.write("text", "branch\n");
    f.save();
    f.run(&["checkout", "-q", "main"]);
    f.write("text", "main\n");
    f.save();
    assert!(!f.command(&["merge", "different"]).status.success());
    assert_eq!(f.compare().of(&f.path("text")), Some(State::Conflict));
}
#[test]
fn hash_and_line_endings() {
    let Some(f) = Fixture::new() else { return };
    f.run(&["config", "core.autocrlf", "true"]);
    f.write("file.txt", "old\r\nvalue\r\n");
    f.save();
    f.write("file.txt", "old\nvalue\n");
    // The raw content already matches the stored blob even though the checkout size changed.
    assert!(f.result().files.is_empty());
    f.write("file.txt", "old\r\nvalue\r\n");
    let file = fs::File::options()
        .write(true)
        .open(f.path("file.txt"))
        .unwrap();
    file.set_modified(SystemTime::now() - std::time::Duration::from_secs(600))
        .unwrap();
    drop(file);
    f.compare();
    f.write("file.txt", "new\r\nvalue\r\n");
    let file = fs::File::options()
        .write(true)
        .open(f.path("file.txt"))
        .unwrap();
    file.set_modified(SystemTime::now() - std::time::Duration::from_secs(1200))
        .unwrap();
    drop(file);
    f.compare();
}
#[test]
fn broken() {
    let Some(f) = Fixture::new() else { return };
    f.write("file", "a");
    f.save();
    let data = fs::read(f.path(".git/index")).unwrap();
    let stop = AtomicBool::new(false);
    for n in [0, 1, 12, 32, 45, 90] {
        fs::write(f.path(".git/index"), &data[..n]).unwrap();
        assert!(read(&f.path(""), &stop, None).is_err())
    }
    for sig in [b"link", b"abcd", b"ABCD"] {
        let mut altered = data[..data.len() - 20].to_vec();
        altered.extend(sig);
        altered.extend([0; 24]);
        fs::write(f.path(".git/index"), altered).unwrap();
        assert_eq!(read(&f.path(""), &stop, None).is_ok(), sig == b"ABCD");
    }
    f.write(".git/config", "[extensions]\nobjectFormat = sha256\n");
    assert!(read(&f.path(""), &stop, None)
        .unwrap_err()
        .contains("SHA-256"));
    assert!(status(&f.path(""), &AtomicBool::new(true)).is_none());
}

#[test]
#[ignore = "Read-only timing for the project working tree"]
fn timing() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let start = Instant::now();
    let s = read(dir, &AtomicBool::new(false), None).unwrap();
    eprintln!(
        "Repository inspection {:?}, {} entries",
        start.elapsed(),
        s.files.len()
    );
}

#[test]
fn alternates_and_staging() {
    let Some(f) = Fixture::new() else { return };
    f.write("tracked", "before");
    f.save();
    f.write("tracked", "after");
    f.write("new.txt", "new");
    f.run(&["add", "-A"]);
    fs::rename(f.path(".git/objects"), f.root.join("store")).unwrap();
    f.write(".git/objects/info/alternates", "../../../store\n");
    f.write(".git/info/exclude", "local-*\n");
    f.write("local-only", "abc");
    let rows = f.compare();
    assert_eq!(rows.of(&f.path("tracked")), Some(State::Changed));
    assert_eq!(rows.of(&f.path("new.txt")), Some(State::Added));
    let external = f.root.join("global-ignore");
    fs::write(&external, "*.log\n").unwrap();
    f.write("output.log", "log");
    let s = read(&f.path(""), &AtomicBool::new(false), Some(&external)).unwrap();
    assert_eq!(s.of(&f.path("output.log")), Some(State::Ignored));
}

#[test]
fn folders_with_only_ignored_files() {
    let Some(f) = Fixture::new() else { return };
    f.write("base", "original");
    f.write(".gitignore", "*.lock\nbuild/\n");
    f.save();
    f.write("state/run.lock", "x");
    f.write("state/deeper/other.lock", "x");
    f.write("made/build/out", "x");
    f.write("own/.gitignore", "*\n");
    f.write("own/file", "x");
    f.write("mixed/deep/run.lock", "x");
    f.write("mixed/deep/zz/file", "x");
    fs::create_dir_all(f.path("empty/build")).unwrap();
    let s = f.result();
    for dir in ["state", "made", "own"] {
        assert_eq!(s.of(&f.path(dir)), Some(State::Ignored), "{dir}");
    }
    assert_eq!(s.of(&f.path("mixed")), Some(State::Untracked));
    assert_eq!(s.of(&f.path("empty")), None);
    let git = f.run(&["status", "--porcelain", "--ignored=traditional"]);
    let mut rows: Vec<_> = git.lines().collect();
    rows.sort();
    assert_eq!(
        rows,
        [
            "!! made/",
            "!! mixed/deep/run.lock",
            "!! own/",
            "!! state/",
            "?? mixed/"
        ]
    );
}

#[test]
fn nested_and_empty() {
    let Some(f) = Fixture::new() else { return };
    f.write("base", "original");
    f.save();
    fs::create_dir_all(f.path("empty/child")).unwrap();
    f.write("nested/.git/HEAD", "ref: refs/heads/main\n");
    f.write("nested/file", "content");
    let s = f.result();
    assert_eq!(s.files.len(), 1);
    assert_eq!(s.of(&f.path("nested/file")), Some(State::Untracked));
    assert_eq!(s.of(&f.path("empty")), None);
}
