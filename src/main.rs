#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod cmd;
mod config;
mod helper;
mod shot;
mod store;
mod sys;
mod ui;
mod win;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).map(whole).collect();
    match args.first().map(String::as_str) {
        Some("--helper") => {
            sys::errors::keep("helper");
            return helper::run(args.get(1).map_or("", String::as_str));
        }
        Some("--shot") => return shot::run(&args[1..]),
        _ => {}
    }
    sys::errors::keep("window");
    let has = |s: &str| args.iter().any(|a| a == s);
    win::run(win::Start {
        new_window: has("--new-window"),
        wait: has("--background"),
        remove: has("--uninstall"),
        again: has("--again"),
        places: args.iter().filter(|a| !a.starts_with("--")).cloned().collect(),
    })
}

/// Windows puts paths in quotes without looking at them. The backslash at the end of a drive then
/// belongs to the quote after it: `"C:\"` arrives as `C:"`.
fn whole(arg: String) -> String {
    match arg.strip_suffix('"') {
        Some(a) => format!("{a}\\"),
        None => arg,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn drives_arrive_whole() {
        assert_eq!(super::whole("C:\"".into()), "C:\\");
        assert_eq!(super::whole("C:\\Some folder".into()), "C:\\Some folder");
    }
}
