use index::{update, Index, Options, Query};
use std::{
    path::PathBuf,
    sync::atomic::AtomicBool,
    time::{Instant, SystemTime},
};
fn main() -> std::io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let root = PathBuf::from(
        args.next()
            .ok_or_else(|| std::io::Error::other("Usage: find <dir> <query>"))?,
    );
    let query = args
        .map(|v| v.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    let dir = std::env::temp_dir().join(format!(
        "find-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir(&dir)?;
    let result = (|| {
        let o = Options {
            dir: dir.clone(),
            drives: vec![root],
            skip: vec![],
        };
        let cancel = AtomicBool::new(false);
        let now = Instant::now();
        let stats = update(&o, &cancel, &mut |_| {})?;
        eprintln!("{stats:?} in {:?}", now.elapsed());
        let index = Index::open(&dir);
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            * 10_000_000
            + 116444736000000000;
        let q = Query::parse(&query, now, |_| None, |_| 1);
        let start = Instant::now();
        let found = index.search(&q, 100, &cancel);
        eprintln!("{} results in {:?}", found.total, start.elapsed());
        for hit in found.hits {
            if let Some(info) = index.info(hit.id) {
                println!("{}", info.path.display())
            }
        }
        Ok(())
    })();
    std::fs::remove_dir_all(dir)?;
    result
}
