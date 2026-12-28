//! Taking a PDF apart: every page on its own, parts of several pages, or only some of them.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::dialog::Dialog;
use super::jobs::name_of;
use super::App;
use crate::helper::{Ask, Role, Tell};
use crate::sys::fmt;
use crate::ui::glyph;

const EACH: &str = "pdf_each";
const ONLY: &str = "pdf_only";

/// What was asked for, once it makes sense.
#[derive(Clone, PartialEq, Debug)]
enum Take {
    Every(usize),
    Only(Vec<usize>),
}

impl Take {
    fn read(way: usize, each: &str, only: &str, pages: usize) -> Option<Self> {
        match way {
            0 => Some(Self::Every(1)),
            1 => each.trim().parse().ok().filter(|n| (1..pages).contains(n)).map(Self::Every),
            _ => convert::page_list(only, pages).map(Self::Only),
        }
    }
    fn files(&self, pages: usize) -> usize {
        match self {
            Self::Every(n) => pages.div_ceil(*n),
            Self::Only(_) => 1,
        }
    }
}

/// The folder for the parts of a PDF.
fn folder(pdf: &Path) -> PathBuf {
    pdf.with_file_name(format!("{} (pages)", pdf.file_stem().unwrap_or_default().to_string_lossy()))
}

impl App {
    pub fn split_pdf(&mut self) {
        let files = self.chosen_on_disk();
        let [pdf] = &files[..] else { return self.toast(glyph::DOCUMENT, "Select one PDF first") };
        if !pdf.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")) {
            return self.toast(glyph::DOCUMENT, "Select one PDF first");
        }
        // Whoever draws the pages also knows how many there are.
        let pdf = pdf.clone();
        self.ask(Role::Shell, Ask::Look { path: pdf.clone(), w: 16, h: 16, page: 0 }, move |app, tell, _| {
            match tell {
                Tell::Picture { pages: 0, .. } | Tell::NoPicture { .. } | Tell::Gone => app.warn(format!("\u{201c}{}\u{201d} can\u{2019}t be opened. It may need a password.", name_of(&pdf))),
                Tell::Picture { pages: 1, .. } => app.toast(glyph::DOCUMENT, "That PDF has only one page"),
                Tell::Picture { pages, .. } => app.ask_split(pdf.clone(), pages as usize),
                _ => {}
            }
            false
        });
    }

    fn ask_split(&mut self, pdf: PathBuf, pages: usize) {
        let way = Rc::new(Cell::new(0usize));
        let take = move |app: &App, way: usize| Take::read(way, &app.said(EACH), &app.said(ONLY), pages);
        let (w1, w2, w3, to) = (way.clone(), way.clone(), way, name_of(&folder(&pdf)));
        let d = Dialog::new(format!("Split \u{201c}{}\u{201d}", name_of(&pdf)), glyph::CUT, move |app| {
            let way = w1.get();
            let set = w1.clone();
            app.f_radios(
                &[("Every page on its own", &format!("{pages} files")), ("Parts of several pages", ""), ("Only some pages", "One new file")],
                Some(way),
                move |app, i| {
                    set.set(i);
                    // The arrow keys go on to the next row. A click goes on to what has to be typed.
                    match i {
                        1 if !app.ui.show_focus => app.focus_field(EACH),
                        2 if !app.ui.show_focus => app.focus_field(ONLY),
                        _ => {}
                    }
                },
            );
            app.f_gap(6.0);
            match way {
                1 => app.f_field("Pages in each part", EACH, "2"),
                2 => app.f_field("Pages", ONLY, "1-3, 7, 10-"),
                _ => {}
            }
            app.f_gap(4.0);
            let text = match take(app, way) {
                Some(t) if t.files(pages) > 1 => format!("{} in a new folder, \u{201c}{to}\u{201d}. The PDF itself stays as it is.", fmt::plural(t.files(pages) as u64, "file", "files")),
                Some(Take::Only(v)) => format!("A new PDF with {}. The old one stays as it is.", fmt::plural(v.len() as u64, "page", "pages")),
                _ => format!("The PDF has {pages} pages."),
            };
            app.f_note(&text);
        })
        .field(EACH, "2")
        .field(ONLY, "")
        .start(0)
        .ready(move |app| take(app, w2.get()).is_some())
        .ok("Split", move |app| {
            let Some(t) = take(app, w3.get()) else { return };
            let to = (t.files(pages) > 1).then(|| folder(&pdf));
            let (every, only) = match t {
                Take::Every(n) => (n, Vec::new()),
                Take::Only(v) => (0, v),
            };
            let what = format!("splitting \u{201c}{}\u{201d}", name_of(&pdf));
            app.start(super::ops::capital(&what), glyph::CUT, Ask::Split { from: pdf.clone(), to, every, only }, move |app, o| {
                app.made(&what, "This PDF couldn\u{2019}t be split", &o);
            });
        });
        self.open_dialog(d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_people_type() {
        let read = |way, text| Take::read(way, text, text, 10);
        assert_eq!(read(0, ""), Some(Take::Every(1)));
        assert_eq!((read(1, " 3 "), read(1, "0"), read(1, "10"), read(1, "x")), (Some(Take::Every(3)), None, None, None));
        assert_eq!((read(2, "1-2, 9-"), read(2, "11"), read(2, "")), (Some(Take::Only(vec![0, 1, 8, 9])), None, None));
        assert_eq!((Take::Every(3).files(10), Take::Every(5).files(10), Take::Only(vec![1, 2]).files(10)), (4, 2, 1));
        assert_eq!(folder(Path::new("C:\\a\\Big report.v2.pdf")), Path::new("C:\\a\\Big report.v2 (pages)"));
    }
}
