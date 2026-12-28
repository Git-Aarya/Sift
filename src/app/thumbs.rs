//! Pictures of files: thumbnails of images, videos and documents, and the icons of programs.
//!
//! The shell helper makes them. Only what is on screen is asked for, a few at a time, and requests
//! for what scrolled away are taken back. The ones that weren't seen for the longest make room for
//! new ones.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gfx::{hash_of, Bitmap, FxMap};

use super::pane::Pane;
use super::App;
use crate::helper::{Ask, Role, Tell};
use crate::sys::kind::Kind;
use crate::sys::list::{Listing, CLOUD_ONLY};

/// How much memory they may use together. What is on screen always stays.
const ROOM: usize = 24 << 20;
/// Files known to have no picture are cheap to remember, but not free.
const MOST: usize = 4000;
/// Requests that are out at the same time. Enough to keep all threads of the helper busy.
const OUT: usize = 16;
/// Sizes in pixels. With a few fixed ones, dragging the size slider doesn't make every picture
/// again at each step.
const SIZES: [u32; 10] = [24, 32, 48, 64, 96, 128, 192, 256, 384, 512];
/// Seconds a new picture takes to fade in.
const FADE: f64 = 0.14;
/// Seconds between the attempts at a file that may only need a moment.
pub const LATER: [f64; 6] = [0.3, 1.0, 3.0, 8.0, 20.0, 45.0];

type Key = (u64, u32);

#[derive(Default)]
pub struct Thumbs {
    all: FxMap<Key, Thumb>,
    /// What the last frame would have liked to show.
    wishes: Vec<Wish>,
    frame: u32,
    out: usize,
    bytes: usize,
    /// The helper crashed over one of these, so now they are made one by one to find out which.
    careful: bool,
    strikes: FxMap<Key, u8>,
    /// When one that is on screen should be asked for again.
    pub again: Option<f64>,
}

struct Thumb {
    state: State,
    /// The last frame that showed it.
    used: u32,
    /// How often there was no picture yet.
    tries: u8,
}

enum State {
    /// Asked for under this number.
    Coming(u32),
    /// There is none. Files that are still being written get another try.
    Missing { again: Option<f64> },
    Here { art: Art, since: f64 },
}

#[derive(Clone)]
pub struct Art {
    pub img: Arc<Bitmap>,
    /// Without transparent corners, so it looks better with an edge.
    pub solid: bool,
}

struct Wish {
    key: Key,
    path: PathBuf,
    icon: bool,
}

/// What a file is shown as.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Want {
    /// The icon Windows has for this very file.
    Icon,
    /// The icon Windows has for its type. Files of one type share it.
    TypeIcon,
    /// Its contents.
    Thumb,
}

/// Whether a file looks better than the icon Sift draws for its type. Thumbnails only make sense
/// when they are large enough to see something.
pub fn want(kind: Kind, ext: &[u8], large: bool, system: bool) -> Option<Want> {
    let own = [&b"exe"[..], b"lnk", b"url", b"scr", b"cpl", b"msc", b"appref-ms"].iter().any(|x| ext.eq_ignore_ascii_case(x));
    match kind {
        _ if own => Some(Want::Icon),
        Kind::Image | Kind::Video | Kind::Pdf | Kind::Audio | Kind::Document | Kind::Slides | Kind::Sheet | Kind::Ebook if large => Some(Want::Thumb),
        _ => system.then_some(Want::TypeIcon),
    }
}

/// Stands for a file and what is in it, for as long as it has its name and nobody changes it.
pub fn contents(l: &Listing, i: usize) -> u64 {
    let e = &l.entries[i];
    hash_of(&(l.dirs.get(e.dir as usize).map(|d| d.as_os_str().as_encoded_bytes()), l.name_bytes(i), e.modified, e.size))
}

impl Thumbs {
    /// Starts a frame.
    pub fn begin(&mut self) {
        self.frame = self.frame.wrapping_add(1);
        self.wishes.clear();
        self.again = None;
    }

    /// The picture for a row at `px` pixels, and how far it has faded in. Remembers to ask for it
    /// when it isn't here.
    pub fn get(&mut self, p: &Pane, i: usize, want: Want, px: f32, now: f64) -> Option<(Art, f32)> {
        let e = &p.list.entries[i];
        if !p.on_disk() || (e.attrs & CLOUD_ONLY != 0 && want != Want::TypeIcon) {
            // Reading a file that is only in the cloud would download all of it.
            return None;
        }
        let file = match want {
            Want::TypeIcon if e.is_dir() => 0,
            Want::TypeIcon => hash_of(&p.list.ext(i).to_ascii_lowercase()),
            _ => contents(&p.list, i),
        };
        self.look(file, || p.list.path(i), want, px, now)
    }

    /// The same for a file that isn't in a list.
    pub fn of(&mut self, path: &Path, stamp: i64, want: Want, px: f32, now: f64) -> Option<(Art, f32)> {
        self.look(hash_of(&(path.as_os_str().as_encoded_bytes(), stamp)), || path.to_path_buf(), want, px, now)
    }

    fn look(&mut self, file: u64, path: impl FnOnce() -> PathBuf, want: Want, px: f32, now: f64) -> Option<(Art, f32)> {
        let size = *SIZES.iter().find(|&&s| s as f32 >= px - 0.5).unwrap_or(&SIZES[SIZES.len() - 1]);
        let key = (hash_of(&(file, want as u8)), size);
        if let Some(t) = self.all.get_mut(&key) {
            t.used = self.frame;
            return match &t.state {
                State::Here { art, since } => Some((art.clone(), ((now - since) / FADE).clamp(0.0, 1.0) as f32)),
                // Better slightly blurred than gone for a moment.
                State::Coming(_) => self.other(key),
                State::Missing { again } => {
                    match *again {
                        Some(at) if at <= now => self.wishes.push(Wish { key, path: path(), icon: want != Want::Thumb }),
                        Some(at) => self.again = Some(self.again.map_or(at, |a| a.min(at))),
                        None => {}
                    }
                    None
                }
            };
        }
        self.wishes.push(Wish { key, path: path(), icon: want != Want::Thumb });
        self.other(key)
    }

    /// The same picture in another size.
    fn other(&mut self, key: Key) -> Option<(Art, f32)> {
        let found = SIZES.iter().rev().map(|&s| (key.0, s)).find(|k| matches!(self.all.get(k), Some(Thumb { state: State::Here { .. }, .. })))?;
        let t = self.all.get_mut(&found)?;
        t.used = self.frame;
        match &t.state {
            State::Here { art, .. } => Some((art.clone(), 1.0)),
            _ => None,
        }
    }

    /// Files that have other names now still look the same. Takes what stood for each before and
    /// what stands for it now.
    pub fn renamed(&mut self, files: &[(u64, u64)]) {
        let mut found = Vec::new();
        for (was, is) in files {
            for want in [Want::Icon, Want::Thumb] {
                let of = |file: u64| hash_of(&(file, want as u8));
                found.extend(SIZES.iter().filter_map(|&s| match &self.all.get(&(of(*was), s))?.state {
                    State::Here { art, since } => Some(((of(*is), s), art.clone(), *since)),
                    _ => None,
                }));
            }
        }
        // Only now, because names can be traded.
        for (key, art, since) in found {
            self.remove(key);
            self.bytes += art.img.bytes();
            self.all.insert(key, Thumb { state: State::Here { art, since }, used: self.frame, tries: 0 });
        }
        if self.bytes > ROOM {
            self.make_room(ROOM / 4 * 3, MOST / 4 * 3);
        }
    }

    /// Takes in what came for a request. With `later` a missing one is asked for again.
    fn put(&mut self, key: Key, img: Option<Bitmap>, later: bool, now: f64) {
        self.out = self.out.saturating_sub(1);
        self.strikes.remove(&key);
        let mut tries = self.all.get(&key).map_or(0, |t| t.tries);
        let state = match img {
            Some(b) => {
                self.bytes += b.bytes();
                let (w, h) = (b.w as usize, b.h as usize);
                let solid = [0, w - 1, w * (h - 1), w * h - 1].iter().all(|&at| b.px[at] >> 24 > 250);
                State::Here { art: Art { img: Arc::new(b), solid }, since: now }
            }
            None => {
                let wait = LATER.get(tries as usize).filter(|_| later);
                tries = tries.saturating_add(1);
                State::Missing { again: wait.map(|w| now + w) }
            }
        };
        self.remove(key);
        self.all.insert(key, Thumb { state, used: self.frame, tries });
        if self.bytes > ROOM || self.all.len() > MOST {
            self.make_room(ROOM / 4 * 3, MOST / 4 * 3);
        }
    }

    fn remove(&mut self, key: Key) {
        if let Some(Thumb { state: State::Here { art, .. }, .. }) = self.all.remove(&key) {
            self.bytes -= art.img.bytes();
        }
    }

    /// Lets go of those that weren't seen for the longest, but of nothing that is on screen.
    fn make_room(&mut self, bytes: usize, count: usize) {
        let mut old: Vec<(u32, Key)> = self.all.iter().filter(|(_, t)| t.used != self.frame && !matches!(t.state, State::Coming(_))).map(|(k, t)| (self.frame.wrapping_sub(t.used), *k)).collect();
        old.sort_unstable_by(|a, b| b.0.cmp(&a.0));
        for (_, k) in old {
            if self.bytes <= bytes && self.all.len() <= count {
                break;
            }
            self.remove(k);
        }
    }

    pub fn trim(&mut self) {
        self.make_room(0, 0);
    }
}

impl App {
    /// Asks for the pictures that were missing in the last frame, and takes back requests for
    /// those that aren't needed any more.
    pub fn fetch_thumbs(&mut self) {
        let t = &mut self.thumbs;
        if t.out > 0 {
            let gone: Vec<(Key, u32)> = t.all.iter().filter(|(_, v)| v.used != t.frame).filter_map(|(k, v)| if let State::Coming(id) = v.state { Some((*k, id)) } else { None }).collect();
            for (key, id) in gone {
                self.thumbs.all.remove(&key);
                self.thumbs.out -= 1;
                self.forget(Role::Shell, id);
            }
        }
        let t = &mut self.thumbs;
        let room = if t.careful { 1 } else { OUT }.saturating_sub(t.out);
        let mut next = std::mem::take(&mut t.wishes);
        // There is no file yet with a name that it is only just getting.
        next.retain(|w| !self.names_to_come.contains(&w.path));
        next.truncate(room);
        for w in next {
            let tries = match self.thumbs.all.get(&w.key) {
                Some(Thumb { state: State::Missing { .. }, tries, .. }) => *tries,
                Some(_) => continue,
                None => 0,
            };
            let (key, size) = (w.key, w.key.1);
            let ask = if w.icon { Ask::Icon { path: w.path, size, dir: false } } else { Ask::Thumb { path: w.path, size } };
            let id = self.ask(Role::Shell, ask, move |app, tell, blob| {
                app.thumb_came(key, tell, blob);
                false
            });
            let t = &mut self.thumbs;
            t.out += 1;
            t.all.insert(key, Thumb { state: State::Coming(id), used: t.frame, tries });
        }
    }

    fn thumb_came(&mut self, key: Key, tell: Tell, blob: Vec<u8>) {
        let now = self.ui.now;
        let t = &mut self.thumbs;
        match tell {
            Tell::Picture { w, h, .. } => {
                let px = (w > 0 && blob.len() == w as usize * h as usize * 4).then(|| blob.chunks_exact(4).map(|p| u32::from_le_bytes([p[0], p[1], p[2], p[3]])).collect::<Vec<u32>>());
                t.put(key, px.map(|px| Bitmap::new(w, h, px.into_boxed_slice())), false, now);
            }
            Tell::NoPicture { later } => t.put(key, None, later, now),
            _ => {
                // Every request that was out hears this, so one more try each, and one at a time.
                t.careful = true;
                let n = t.strikes.entry(key).or_default();
                *n += 1;
                if *n >= 2 {
                    t.put(key, None, false, now);
                } else {
                    t.out = t.out.saturating_sub(1);
                    t.all.remove(&key);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(n: u32) -> Option<Bitmap> {
        Some(Bitmap::new(n, n, vec![!0; (n * n) as usize].into_boxed_slice()))
    }

    #[test]
    fn what_is_on_screen_stays() {
        let mut t = Thumbs::default();
        // Each of these takes a megabyte.
        for i in 0..40u64 {
            t.begin();
            t.put((i, 512), square(512), false, 0.0);
            if let Some(first) = t.all.get_mut(&(0, 512)) {
                first.used = t.frame;
            }
            assert!(t.bytes <= ROOM, "{}", t.bytes);
            assert_eq!(t.bytes, t.all.len() << 20);
        }
        assert!(t.all.contains_key(&(0, 512)) && t.all.contains_key(&(39, 512)));
        assert!(!t.all.contains_key(&(1, 512)));
        t.trim();
        assert_eq!((t.all.len(), t.bytes), (2, 2 << 20));
    }

    #[test]
    fn a_picture_stays_with_its_file() {
        let (mut t, key) = (Thumbs::default(), |file: u64, size: u32| (hash_of(&(file, Want::Thumb as u8)), size));
        t.put(key(1, 64), square(64), false, 0.0);
        t.put(key(1, 512), square(512), false, 0.0);
        t.put(key(2, 64), square(48), false, 0.0);
        let side = |t: &mut Thumbs, file: u64| t.look(file, PathBuf::new, Want::Thumb, 64.0, 9.0).map(|a| (a.0.img.w, a.1));
        t.renamed(&[(1, 2), (2, 1), (3, 4)]);
        assert_eq!((side(&mut t, 1), side(&mut t, 2), side(&mut t, 4)), (Some((48, 1.0)), Some((64, 1.0)), None));
        let used: usize = t.all.values().map(|v| if let State::Here { art, .. } = &v.state { art.img.bytes() } else { 0 }).sum();
        assert_eq!(t.bytes, used);
    }

    #[test]
    fn a_file_that_needs_a_moment_is_asked_for_again() {
        let mut t = Thumbs::default();
        let key = (hash_of(&(7u64, Want::Thumb as u8)), 64);
        let mut now = 0.0;
        for wait in LATER {
            t.put(key, None, true, now);
            t.begin();
            assert!(t.look(7, PathBuf::new, Want::Thumb, 64.0, now + wait / 2.0).is_none() && t.wishes.is_empty());
            assert_eq!(t.again, Some(now + wait), "the window wakes up for it");
            now += wait;
            t.begin();
            t.look(7, PathBuf::new, Want::Thumb, 64.0, now);
            assert_eq!((t.wishes.len(), t.again), (1, None));
        }
        // Some files just don't have one.
        t.put(key, None, true, now);
        t.begin();
        t.look(7, PathBuf::new, Want::Thumb, 64.0, now + 999.0);
        assert!(t.wishes.is_empty() && t.again.is_none());
    }

    #[test]
    fn files_that_get_a_picture() {
        assert_eq!(want(Kind::App, b"EXE", false, false), Some(Want::Icon));
        assert_eq!(want(Kind::Image, b"png", true, false), Some(Want::Thumb));
        assert_eq!(want(Kind::Image, b"png", false, false), None);
        assert_eq!(want(Kind::Image, b"png", false, true), Some(Want::TypeIcon));
        assert_eq!(want(Kind::Code, b"rs", true, false), None);
    }
}
