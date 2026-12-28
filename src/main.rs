#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod cmd;
mod config;
mod helper;
mod shot;
mod sys;
mod ui;
mod win;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--helper") => helper::run(args.get(1).map_or("", String::as_str)),
        Some("--shot") => shot::run(&args[1..]),
        Some("--new-window") => win::run(args[1..].to_vec(), true),
        _ => win::run(args, false),
    }
}
