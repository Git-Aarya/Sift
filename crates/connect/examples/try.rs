use connect::{github, Cancel};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) != Some("github") || !(2..=3).contains(&args.len()) {
        return Err("usage: try github owner/repo [path]".into());
    }
    let mut id = args[1].clone();
    let provider = github::public(id.split_once('/').ok_or("expected owner/repo")?.0);
    let c = Cancel::new();
    if let Some(path) = args.get(2) {
        for component in std::path::Path::new(path).components() {
            let std::path::Component::Normal(name) = component else {
                return Err("invalid path".into());
            };
            let mut items = vec![];
            provider.list(&id, &c, &mut |page| items.extend(page))?;
            let item = items
                .into_iter()
                .find(|i| name == i.name.as_str())
                .ok_or("not found")?;
            if item.is_dir {
                id = item.id
            } else {
                let dest = std::path::Path::new(name);
                if dest.exists() {
                    return Err("destination exists".into());
                }
                provider.download(&item, dest, &c, &mut |_, _| {})?;
                return Ok(());
            }
        }
    }
    provider.list(&id, &c, &mut |page| {
        for i in page {
            println!("{}", i.name)
        }
    })?;
    Ok(())
}
