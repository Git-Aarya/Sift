//! Converts real files. What needs a program that isn't installed is skipped and says so.

use super::*;
use std::sync::OnceLock;

struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join(format!("sift-convert-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Dir(p)
    }
    fn file(&self, name: &str, b: impl AsRef<[u8]>) -> PathBuf {
        let p = self.0.join(name);
        fs::write(&p, b).unwrap();
        p
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn tools() -> &'static Tools {
    static T: OnceLock<Tools> = OnceLock::new();
    T.get_or_init(Tools::find)
}
fn quiet<R>(f: impl FnOnce(&Control) -> R) -> R {
    f(&Control { cancel: &AtomicBool::new(false), progress: &|_| {} })
}
fn to(src: &Path, ext: &str) -> Vec<PathBuf> {
    let before = fs::read(src).unwrap();
    let made = quiet(|c| convert(src, ext, src.parent().unwrap(), &Options::default(), tools(), c)).unwrap_or_else(|e| panic!("{} to {ext}: {e:?}", src.display())).files;
    assert_eq!(fs::read(src).unwrap(), before, "the source is never touched");
    assert!(!made.is_empty() && made.iter().all(|p| p.extension().unwrap_or_default() == ext.rsplit('.').next().unwrap()), "{made:?}");
    made
}
fn one(src: &Path, ext: &str) -> PathBuf {
    let m = to(src, ext);
    assert_eq!(m.len(), 1, "{m:?}");
    m.into_iter().next().unwrap()
}
fn read(p: &Path) -> String {
    decode_text(&fs::read(p).unwrap()).replace("\r\n", "\n")
}

/// Red on the left, half transparent blue on the right.
fn picture(d: &Dir, name: &str, w: u32, h: u32) -> PathBuf {
    runtime();
    let mut data = Vec::new();
    for _ in 0..h {
        for x in 0..w {
            data.extend(if x < w / 2 { [0, 0, 255, 255] } else { [255, 0, 0, 128] });
        }
    }
    let p = d.0.join(name);
    images::write(&p, &ext_of(&p).unwrap(), images::Pixels { w, h, data }, Quality::Best).unwrap();
    p
}
/// The colour in the middle of the left and of the right half.
fn halves(l: &Look) -> ([u8; 4], [u8; 4]) {
    let at = |x: u32| {
        let i = ((l.h / 2 * l.w + x) * 4) as usize;
        [l.px[i], l.px[i + 1], l.px[i + 2], l.px[i + 3]]
    };
    (at(l.w / 4), at(l.w * 3 / 4))
}
fn near(a: [u8; 4], b: [u8; 4]) -> bool {
    a.iter().zip(b).all(|(a, b)| a.abs_diff(b) < 14)
}

#[test]
fn unicode_alias() {
    let d = Dir::new("alias");
    let src = d.file("夏.htm", "<p>Hello</p>");
    assert_eq!(one(&src, "txt"), d.0.join("夏.txt"));
}

#[test]
fn bounded_page_ranges() {
    assert_eq!(page_list("-", 0), None);
    assert_eq!(page_list("-", usize::MAX), None);
    assert_eq!(page_list("100000-1", 100000).unwrap().len(), 100000);
    assert_eq!(page_list("1,100000-1", 100000), None);
}

#[test]
fn cancelled_split() {
    let d = Dir::new("cancel-split");
    let p = picture(&d, "pic.png", 10, 10);
    let src = d.0.join("both.pdf");
    quiet(|c| combine(&[p.clone(), p], Combine::Pdf, &src, &Options::default(), c)).unwrap();
    let stop = AtomicBool::new(false);
    let c = Control { cancel: &stop, progress: &|_| stop.store(true, std::sync::atomic::Ordering::Relaxed) };
    assert!(matches!(split(&src, &d.0, &Parts::Every(1), &c), Err(Error::Cancelled)));
    assert_eq!(fs::read_dir(&d.0).unwrap().count(), 2);
}

#[test]
fn long_cell() {
    let d = Dir::new("long-cell");
    let cell = "a".repeat(32_767);
    let path = d.0.join("book.xlsx");
    quiet(|c| sheet::write(&vec![vec![cell.clone()]], &path, c)).unwrap();
    let book = quiet(|c| sheet::read(&path, c)).unwrap();
    assert_eq!(book[0].1[0][0].len(), cell.len());
    let huge = vec![vec![format!("{cell}b")]];
    assert!(quiet(|c| sheet::workbook(&huge, c)).is_err());
}

#[test]
fn what_cannot_be_flushed_replaces_nothing() {
    let d = Dir::new("flush-first");
    let (old, new) = (d.0.join("old"), d.0.join("new"));
    fs::write(&old, "old").unwrap();
    fs::write(&new, "new").unwrap();
    // A file that may only be read can't be flushed.
    let allow = |yes: bool| {
        let mut p = fs::metadata(&new).unwrap().permissions();
        p.set_readonly(!yes);
        fs::set_permissions(&new, p).unwrap();
    };
    allow(false);
    let done = take_place(&old, &new, &d.0.join("spare"));
    assert_eq!(fs::read_to_string(&old).unwrap(), "old");
    assert!(done.is_err());
    allow(true);
}
#[test]
fn busy_rotation() {
    let d = Dir::new("busy-rotation");
    let src = picture(&d, "photo.jpg", 20, 10);
    let before = fs::read(&src).unwrap();
    let _writer = fs::File::options().write(true).open(&src).unwrap();
    assert!(quiet(|c| rotate(&src, 1, c)).is_err());
    assert_eq!(fs::read(&src).unwrap(), before);
}

#[test]
fn repack_with_links() {
    let d = Dir::new("repack-links");
    let mut zip = tags::zip(&[("link", b"file"), ("file", b"text")]).unwrap();
    let at = zip.windows(4).position(|b| b == b"PK\x01\x02").unwrap();
    zip[at + 5] = 3;
    zip[at + 38..at + 42].copy_from_slice(&(0o120777u32 << 16).to_le_bytes());
    let src = d.file("links.zip", zip);
    let got = quiet(|c| convert(&src, "7z", &d.0, &Options::default(), tools(), c)).unwrap();
    assert_eq!(got, Made { files: vec![d.0.join("links.7z")], links: 1 });
}

#[test]
fn damaged_document() {
    let zip = tags::zip(&[("word/document.xml", b"<p><r><t>Hello</t></r></p>")]).unwrap();
    let at = zip.windows(4).position(|b| b == b"PK\x01\x02").unwrap();
    for field in [16, 24] {
        let mut damaged = zip.clone();
        damaged[at + field] ^= 1;
        assert!(tags::Zip::open(&damaged).unwrap().read("word/document.xml").is_none());
    }
}

#[test]
fn high_list_start() {
    let blocks = html::read("<ol start='4294967295'><li>One</li><li>Two</li></ol>");
    assert!(markup::to_text(&blocks).contains("4294967296. Two"));
    assert!(markup::to_markdown(&blocks).contains("4294967296. Two"));
}

#[test]
fn incomplete_sheet() {
    let d = Dir::new("missing-cells");
    let book = br#"<workbook><sheets><sheet name="First" r:id="a"/><sheet name="Second" r:id="b"/></sheets></workbook>"#;
    let links = br#"<Relationship Id="a" Target="one.xml"/><Relationship Id="b" Target="two.xml"/>"#;
    for second in ["", "<row><c t='s'><v>0</v></c></row>"] {
        let mut parts: Vec<(&str, &[u8])> = vec![
            ("xl/workbook.xml", book),
            ("xl/_rels/workbook.xml.rels", links),
            ("xl/one.xml", b"<row><c><v>1</v></c></row>"),
        ];
        if !second.is_empty() {
            parts.push(("xl/two.xml", second.as_bytes()));
        }
        let src = d.file("book.xlsx", tags::zip(&parts).unwrap());
        assert!(quiet(|c| sheet::read(&src, c)).is_err());
    }
}

#[test]
fn pictures() {
    let d = Dir::new("pictures");
    let png = picture(&d, "a.png", 300, 200);
    for ext in ["jpg", "bmp", "gif", "tiff", "pdf"] {
        let l = look(&one(&png, ext), 2000, 2000, 0).unwrap();
        let (left, right) = halves(&l);
        if ext == "pdf" {
            assert!(l.w > 1000 && (l.w as f32 / l.h as f32 - 1.5).abs() < 0.02, "pages fill the box");
        } else {
            assert_eq!((l.w, l.h, l.pages), (300, 200, 1), "{ext}");
        }
        assert!(near(left, [0, 0, 255, 255]), "{ext}: {left:?}");
        if ext != "gif" && ext != "tiff" {
            assert!(near(right, [255, 127, 127, 255]), "{ext} puts transparent pictures on white: {right:?}");
        }
    }
    let ico = one(&png, "ico");
    let l = look(&ico, 999, 999, 0).unwrap();
    assert_eq!((l.w, l.h), (256, 256), "shows the largest");
    assert_eq!(l.px[3], 0, "transparent above a wide picture");
    assert_eq!(one(&png, "jpg").file_name().unwrap(), "a (2).jpg", "never replaces anything");
    let small = quiet(|c| convert(&png, "jpg", &d.0, &Options { max_side: Some(60), ..Default::default() }, tools(), c)).unwrap().files;
    let l = look(&small[0], 999, 999, 0).unwrap();
    assert_eq!((l.w, l.h), (60, 40));
    assert!(matches!(quiet(|c| convert(&d.file("b.png", b"not a picture"), "jpg", &d.0, &Options::default(), tools(), c)), Err(Error::Unreadable(_) | Error::Missing(_))));
    assert!(!fs::read_dir(&d.0).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with(".converting")), "cleans up");
}

/// A JPEG from a phone: a camera, a place, a comment and a film behind it.
fn from_phone(d: &Dir) -> PathBuf {
    let p = picture(d, "photo.jpg", 400, 300);
    let mut b = fs::read(&p).unwrap();
    let block = |kind: u8, data: &[u8]| [&[0xff, kind][..], &(data.len() as u16 + 2).to_be_bytes(), data].concat();
    let mut exif = bare::upright(1)[4..].to_vec();
    exif.extend(b"SECRET PLACE");
    let extra = [block(0xe1, &exif), block(0xe1, b"http://ns.adobe.com/xap/1.0/\0SECRET"), block(0xed, b"Photoshop 3.0\0SECRET"), block(0xfe, b"SECRET"), block(0xe2, b"ICC_PROFILE\0\x01\x01mine")].concat();
    b.splice(2..2, extra);
    b.extend(b"\0\0\0\x18ftypmp42 SECRET film");
    fs::write(&p, b).unwrap();
    p
}

#[test]
fn the_same_type_again() {
    let d = Dir::new("again");
    let photo = from_phone(&d);
    let old = fs::read(&photo).unwrap();
    let says = |b: &[u8], w: &str| b.windows(w.len()).any(|x| x == w.as_bytes());
    let make = |p: &Path, o: Options| {
        let made = quiet(|c| convert(p, p.extension().unwrap().to_str().unwrap(), &d.0, &o, tools(), c)).unwrap().files;
        let b = fs::read(&made[0]).unwrap();
        let l = look(&made[0], 5000, 5000, 0).unwrap();
        assert!(near(halves(&l).0, [0, 0, 255, 255]), "{:?}", halves(&l));
        (made[0].file_name().unwrap().to_string_lossy().into_owned(), b, (l.w, l.h))
    };
    // Smaller, with everything it says or without.
    let (name, b, size) = make(&photo, Options { quality: Quality::Small, max_side: Some(200), strip_metadata: false });
    assert_eq!((name.as_str(), size), ("photo - 200px.jpg", (200, 150)));
    assert!(says(&b, "SECRET PLACE") && b.len() < old.len());
    let (_, b, _) = make(&photo, Options { quality: Quality::Small, max_side: Some(200), strip_metadata: true });
    assert!(!says(&b, "SECRET"));
    // Without its details, and otherwise exactly the same.
    let (name, b, size) = make(&photo, Options { quality: Quality::Best, max_side: None, strip_metadata: true });
    assert_eq!((name.as_str(), size), ("photo - copy.jpg", (400, 300)));
    assert!(!says(&b, "SECRET") && says(&b, "ICC_PROFILE") && b.ends_with(&[0xff, 0xd9]));
    let scan = |b: &[u8]| b.windows(2).position(|w| w == [0xff, 0xda]).unwrap();
    assert!(old[scan(&old)..].starts_with(&b[scan(&b)..]));
    // One that was turned stays that way.
    quiet(|c| rotate(&photo, 1, c)).unwrap();
    let turned = look(&make_bare(&photo, &d), 5000, 5000, 0).unwrap();
    assert_eq!((turned.w, turned.h), (300, 400));
    // Writing it again must not make it larger.
    let tiny = d.0.join("tiny.jpg");
    images::write(&tiny, "jpg", images::Pixels { w: 64, h: 64, data: [0, 0, 255, 255].repeat(64 * 64) }, Quality::Small).unwrap();
    assert!(make(&tiny, Options::default()).1.len() as u64 <= fs::metadata(&tiny).unwrap().len());
    // Drawings and screenshots.
    let png = picture(&d, "shot.png", 300, 200);
    let mut b = fs::read(&png).unwrap();
    b.splice(33..33, [&12u32.to_be_bytes()[..], b"tEXtAuthor\0SECRE", &[0; 4]].concat().iter().copied().chain([]));
    let len = b.len();
    fs::write(&png, &b).unwrap();
    let (name, b, size) = make(&png, Options { strip_metadata: true, ..Default::default() });
    assert_eq!((name.as_str(), size, b.len()), ("shot - copy.png", (300, 200), len - 24));
    let (name, _, size) = make(&png, Options { max_side: Some(150), ..Default::default() });
    assert_eq!((name.as_str(), size), ("shot - 150px.png", (150, 100)));
    assert_eq!(make(&png, Options { max_side: Some(1920), ..Default::default() }).0, "shot - copy (2).png");
    // What is only half there isn't taken apart.
    assert!(bare::jpeg(&old[..old.len() / 2], 1).is_none() && bare::png(&b[..b.len() - 5]).is_none());
    for n in 0..64 {
        let mut b = old.clone();
        b[2 + n * 7] ^= 0xff;
        let _ = bare::jpeg(&b, 1);
    }
    assert!(is_already(Path::new("a.JPEG"), "jpg") && !is_already(Path::new("a.png"), "jpg") && !is_already(Path::new("a"), "jpg"));
}
fn make_bare(p: &Path, d: &Dir) -> PathBuf {
    let o = Options { quality: Quality::Best, max_side: None, strip_metadata: true };
    quiet(|c| convert(p, "jpg", &d.0, &o, tools(), c)).unwrap().files.remove(0)
}

#[test]
fn turning() {
    for name in ["a.jpg", "a.png"] {
        let d = Dir::new(&format!("turning-{name}"));
        let p = picture(&d, name, 120, 80);
        quiet(|c| rotate(&p, 1, c)).unwrap();
        let l = look(&p, 999, 999, 0).unwrap();
        assert_eq!((l.w, l.h), (80, 120), "{name}");
        assert!(near([l.px[0], l.px[1], l.px[2], l.px[3]], [0, 0, 255, 255]), "what was left is on top now");
        quiet(|c| rotate(&p, 3, c)).unwrap();
        let l = look(&p, 999, 999, 0).unwrap();
        assert_eq!((l.w, l.h), (120, 80));
        assert!(near(halves(&l).0, [0, 0, 255, 255]));
        // Converting a turned picture gives an upright one.
        quiet(|c| rotate(&p, 1, c)).unwrap();
        let l = look(&one(&p, if name == "a.jpg" { "png" } else { "jpg" }), 999, 999, 0).unwrap();
        assert_eq!((l.w, l.h), (80, 120));
    }
}

/// A camera that doesn't say which way up it was held.
fn from_camera(d: &Dir, little: bool) -> PathBuf {
    let p = picture(d, "camera.jpg", 120, 80);
    let two = |v: u16| if little { v.to_le_bytes() } else { v.to_be_bytes() };
    let four = |v: u32| if little { v.to_le_bytes() } else { v.to_be_bytes() };
    let mut t = if little { b"II".to_vec() } else { b"MM".to_vec() };
    t.extend(two(42));
    t.extend(four(8));
    t.extend(two(2));
    for (name, len, at) in [(272, 6, 38), (306, 20, 44)] {
        t.extend([two(name), two(2)].concat());
        t.extend([four(len), four(at)].concat());
    }
    t.extend([0; 4]);
    t.extend(b"Canon\x002026:12:28 20:00:00\0!");
    let mut b = fs::read(&p).unwrap();
    assert!(b[2..4] == [0xff, 0xe0] && !b.windows(6).any(|w| w == b"Exif\0\0"));
    let at = 4 + u16::from_be_bytes([b[4], b[5]]) as usize;
    // Some leave a gap in front of it.
    let mut block = b"\xff\xff\xff\xe1".to_vec();
    block.extend((t.len() as u16 + 8).to_be_bytes());
    block.extend(b"Exif\0\0");
    block.extend(t);
    b.splice(at..at, block);
    fs::write(&p, b).unwrap();
    p
}

#[test]
fn turning_what_a_camera_wrote() {
    for little in [true, false] {
        let d = Dir::new(&format!("camera-{little}"));
        let p = from_camera(&d, little);
        quiet(|c| rotate(&p, 1, c)).unwrap();
        let l = look(&p, 999, 999, 0).unwrap();
        assert_eq!((l.w, l.h), (80, 120));
        let b = fs::read(&p).unwrap();
        let all: Vec<usize> = b.windows(6).enumerate().filter(|w| w.1 == b"Exif\0\0").map(|w| w.0).collect();
        assert_eq!(all.len(), 1, "what the camera wrote and the direction are in one place");
        // In the right order, and everything still finds what it belongs to.
        let t = &b[all[0] + 6..];
        let two = |i: usize| if little { u16::from_le_bytes([t[i], t[i + 1]]) } else { u16::from_be_bytes([t[i], t[i + 1]]) } as usize;
        let list = if little { two(4) } else { two(6) };
        assert_eq!((two(list), two(list + 2), two(list + 14), two(list + 26)), (3, 272, 274, 306));
        assert!(t[if little { two(list + 10) } else { two(list + 12) }..].starts_with(b"Canon\0"));
        assert!(t[if little { two(list + 34) } else { two(list + 36) }..].starts_with(b"2026:12:28"));
        quiet(|c| rotate(&p, 3, c)).unwrap();
        assert_eq!((look(&p, 999, 999, 0).unwrap().w, fs::read(&p).unwrap().len()), (120, b.len()));
    }
    // Without anything from a camera, the block that has to come first still does.
    let d = Dir::new("camera-none");
    let p = picture(&d, "a.jpg", 120, 80);
    quiet(|c| rotate(&p, 1, c)).unwrap();
    assert_eq!((fs::read(&p).unwrap()[2..4].to_vec(), look(&p, 999, 999, 0).unwrap().h), (vec![0xff, 0xe0], 120));
}

#[test]
fn a_long_way_down() {
    let d = Dir::new("deep-list");
    let body: String = (0..20_000).map(|n| format!("<w:p><w:pPr><w:numPr><w:ilvl w:val=\"{n}\"/><w:numId w:val=\"1\"/></w:numPr></w:pPr><w:r><w:t>x</w:t></w:r></w:p>")).collect();
    let z = tags::zip(&[("word/document.xml", format!("<w:document><w:body>{body}</w:body></w:document>").as_bytes())]).unwrap();
    assert_eq!(docx::read(&d.file("deep.docx", z)).unwrap().len(), 1);
}

#[test]
fn drawings() {
    let d = Dir::new("drawings");
    let svg = d.file("a.svg", r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="12"><style>.a{fill:#ff0000}</style><rect class="a" width="12" height="12"/><rect x="12" width="12" height="12" style="fill:#0000ff;opacity:.5"/></svg>"##);
    let l = look(&svg, 100, 100, 0).unwrap();
    assert_eq!((l.w, l.h), (100, 50));
    let (left, right) = halves(&l);
    assert!(near(left, [0, 0, 255, 255]) && near(right, [128, 0, 0, 128]), "{left:?} {right:?}");
    let l = look(&one(&svg, "png"), 9999, 9999, 0).unwrap();
    assert_eq!((l.w, l.h), (1024, 512), "an icon becomes a picture of useful size");
    assert!(fs::read(one(&svg, "ico")).unwrap().len() > 500);
}

/// Pages that mix colours on their own arrive without paper, which nobody can read on a dark window.
#[test]
fn pdf_paper_is_white() {
    let d = Dir::new("pdf-paper");
    for (name, group) in [("plain", ""), ("mixed", "/Group<</S/Transparency/CS/DeviceRGB>>"), ("alone", "/Group<</S/Transparency/CS/DeviceRGB/I true>>")] {
        let draw = "/G gs 0 0 1 rg 20 20 40 40 re f";
        let mut b = b"%PDF-1.4\n".to_vec();
        let mut at = vec![];
        for (i, body) in [
            "<</Type/Catalog/Pages 2 0 R>>".to_string(),
            "<</Type/Pages/Count 1/Kids[3 0 R]>>".into(),
            format!("<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 100]/Contents 4 0 R/Resources<</ExtGState<</G<</ca 0.5>>>>>>{group}>>"),
            format!("<</Length {}>>stream\n{draw}\nendstream", draw.len()),
        ]
        .iter()
        .enumerate()
        {
            at.push(b.len());
            b.extend(format!("{} 0 obj\n{body}\nendobj\n", i + 1).bytes());
        }
        let x = b.len();
        b.extend(b"xref\n0 5\n0000000000 65535 f \n");
        at.iter().for_each(|a| b.extend(format!("{a:010} 00000 n \n").bytes()));
        b.extend(format!("trailer <</Size 5/Root 1 0 R>>\nstartxref\n{x}\n%%EOF").bytes());
        let p = d.0.join(format!("{name}.pdf"));
        fs::write(&p, b).unwrap();
        let l = look(&p, 200, 100, 0).unwrap();
        assert_eq!((l.w, l.h), (200, 100));
        let dot = |x: u32, y: u32| { let i = ((y * l.w + x) * 4) as usize; <[u8; 4]>::try_from(&l.px[i..i + 4]).unwrap() };
        assert_eq!(dot(150, 20), [255; 4], "{name}: the paper");
        let [blue, _, red, alpha] = dot(40, 60);
        assert!(blue == 255 && (120..136).contains(&red) && alpha == 255, "{name}: half blue on white, {:?}", dot(40, 60));
    }
}

#[test]
fn pdfs() {
    let d = Dir::new("pdfs");
    let (a, b) = (picture(&d, "a.png", 300, 200), picture(&d, "b.jpg", 200, 300));
    let first = one(&a, "pdf");
    let all = d.0.join("all.pdf");
    quiet(|c| combine(&[a.clone(), first, b], Combine::Pdf, &all, &Options::default(), c)).unwrap();
    let l = look(&all, 500, 500, 2).unwrap();
    assert_eq!(l.pages, 3);
    assert!(l.h == 500 && l.w < 350, "the third page is upright");
    let pages = to(&all, "png");
    assert_eq!(pages.len(), 3);
    assert_eq!(pages[1].file_name().unwrap(), "all - page 02.png");
    let names = |v: &[PathBuf]| v.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
    let parts = quiet(|c| split(&all, &d.0, &Parts::Every(1), c)).unwrap();
    assert_eq!(names(&parts), ["all - page 01.pdf", "all - page 02.pdf", "all - page 03.pdf"]);
    assert_eq!(look(&parts[2], 500, 500, 0).unwrap().w, l.w);
    let parts = quiet(|c| split(&all, &d.0, &Parts::Every(2), c)).unwrap();
    assert_eq!(names(&parts), ["all - pages 01-02.pdf", "all - page 03 (2).pdf"]);
    assert_eq!(parts.iter().map(|p| look(p, 50, 50, 0).unwrap().pages).collect::<Vec<_>>(), [2, 1]);
    let parts = quiet(|c| split(&all, &d.0, &Parts::Only(vec![2, 0, 1]), c)).unwrap();
    assert_eq!(names(&parts), ["all - pages 3, 1-2.pdf"]);
    let turned = look(&parts[0], 500, 500, 0).unwrap();
    assert_eq!((turned.w, turned.h, turned.pages), (l.w, l.h, 3), "in the order that was asked for");
    assert!(quiet(|c| split(&all, &d.0, &Parts::Only(vec![3]), c)).is_err());
    let gif = d.0.join("all.gif");
    quiet(|c| combine(&[a, pages[2].clone()], Combine::Gif { frame_ms: 100 }, &gif, &Options::default(), c)).unwrap();
    let bytes = fs::read(&gif).unwrap();
    assert!(bytes.windows(11).any(|w| w == b"NETSCAPE2.0"), "repeats");
}

#[test]
fn pages_in_words() {
    let list = |s| page_list(s, 12);
    assert_eq!(list("1-3, 7; 11-"), Some(vec![0, 1, 2, 6, 10, 11]));
    assert_eq!(list("-2,2"), Some(vec![0, 1, 1]));
    assert_eq!(list("3-1"), Some(vec![2, 1, 0]));
    assert_eq!((list(""), list("0"), list("13"), list("1-13"), list("a")), (None, None, None, None, None));
    assert_eq!(page_names(&[0, 1, 2, 6], 1), "pages 1-3, 7");
    assert_eq!(page_names(&(0..60).step_by(2).collect::<Vec<_>>(), 1), "30 pages");
}

/// A Word document made by hand.
fn document(d: &Dir) -> PathBuf {
    let body = r#"<w:p><w:pPr><w:pStyle w:val="berschrift1"/></w:pPr><w:r><w:t>Title &amp; more</w:t></w:r></w:p>
<w:p><w:r><w:t xml:space="preserve">Some </w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>bold</w:t></w:r><w:r><w:t xml:space="preserve"> and a </w:t></w:r><w:hyperlink r:id="rId5"><w:r><w:t>link</w:t></w:r></w:hyperlink><w:del w:id="9" w:author="x"><w:r><w:delText>gone</w:delText></w:r></w:del></w:p>
<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>one</w:t></w:r></w:p>
<w:p><w:pPr><w:numPr><w:ilvl w:val="1"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>inner</w:t></w:r></w:p>
<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>two</w:t></w:r></w:p>
<w:tbl><w:tblPr><w:tblW w:w="0" w:type="auto"/></w:tblPr><w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid><w:tr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr><w:tr><w:tc><w:p><w:r><w:t>1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>2</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p/>"#;
    let w = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"";
    let rel = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    let z = tags::zip(&[
        ("[Content_Types].xml", br#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/><Override PartName="/word/numbering.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml"/></Types>"#),
        ("_rels/.rels", format!(r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="{rel}/officeDocument" Target="word/document.xml"/></Relationships>"#).as_bytes()),
        ("word/_rels/document.xml.rels", format!(r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId5" Type="{rel}/hyperlink" Target="https://example.com/a" TargetMode="External"/><Relationship Id="rId1" Type="{rel}/styles" Target="styles.xml"/><Relationship Id="rId2" Type="{rel}/numbering" Target="numbering.xml"/></Relationships>"#).as_bytes()),
        ("word/document.xml", format!("<w:document {w}><w:body>{body}</w:body></w:document>").as_bytes()),
        ("word/styles.xml", format!(r#"<w:styles {w}><w:style w:type="paragraph" w:styleId="berschrift1"><w:name w:val="heading 1"/></w:style></w:styles>"#).as_bytes()),
        ("word/numbering.xml", format!(r#"<w:numbering {w}><w:abstractNum w:abstractNumId="0"><w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/></w:lvl><w:lvl w:ilvl="1"><w:start w:val="1"/><w:numFmt w:val="bullet"/><w:lvlText w:val="-"/></w:lvl></w:abstractNum><w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num></w:numbering>"#).as_bytes()),
    ])
    .unwrap();
    d.file("letter.docx", z)
}

#[test]
fn documents() {
    let d = Dir::new("documents");
    let md = "# Title & more\n\nSome **bold** and a [link](https://example.com/a)\n\n1. one\n   - inner\n2. two\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n";
    let doc = document(&d);
    let back = one(&doc, "md");
    assert_eq!(read(&back), md, "Word to Markdown");
    let page = one(&back, "html");
    assert!(read(&page).contains("<li>one\n<ul>\n<li>inner</li>"), "{}", read(&page));
    assert_eq!(read(&one(&page, "md")), md, "and through a web page");
    assert_eq!(read(&one(&doc, "txt")), "Title & more\n\nSome bold and a link\n\n1. one\n  • inner\n2. two\n\nA\tB\n1\t2\n");
    let nasty = d.file("n.md", "<script>alert(1)</script>\n\n<p onclick=\"x()\">hi <a href=\"javascript:x\">a</a></p>\n\n[b](javascript:y) ![c](https://x/y.png)");
    let html = read(&one(&nasty, "html"));
    let body = html.split_once("<body>").unwrap().1;
    assert!(!body.contains("<script") && !body.contains("onclick") && !body.contains("javascript"), "{body}");
    let code = read(&one(&d.file("x.rs", "fn main() { let s = \"<b>\"; }"), "html"));
    assert!(code.contains("<span class=\"k\">fn</span>") && code.contains("&lt;b&gt;"), "{code}");
}

#[test]
fn sheets() {
    let d = Dir::new("sheets");
    let csv = d.file("t.csv", "Name;Amount;When;Code\nÄnne;1,5;2026-12-27;007\n\"a;b\";-2;;x\n");
    let x = one(&csv, "xlsx");
    let again = one(&x, "csv");
    assert_eq!(read(&again), "Name,Amount,When,Code\nÄnne,\"1,5\",2026-12-27,007\na;b,-2,,x\n");
    let j = one(&again, "json");
    assert!(read(&j).contains("\"Amount\": -2") && read(&j).contains("\"Code\": \"007\"") && read(&j).contains("\"When\": null"), "{}", read(&j));
    assert_eq!(read(&one(&j, "md")).lines().next(), Some("| Name | Amount | When | Code |"));
    assert!(read(&one(&j, "yaml")).contains("Code: \"007\""));
    assert!(!blank_workbook().is_empty());
    if !tools().excel {
        return println!("skipped: Excel isn't installed");
    }
    // Excel reads what was written here and the other way around.
    let ods = one(&x, "ods");
    let round = to(&ods, "csv");
    assert!(read(&round[0]).contains("2026-12-27,007"), "{}", read(&round[0]));
    assert_eq!(look(&one(&x, "pdf"), 500, 500, 0).unwrap().pages, 1);
}

#[test]
fn word() {
    if !tools().word {
        return println!("skipped: Word isn't installed");
    }
    let d = Dir::new("word");
    let doc = document(&d);
    let pdf = one(&doc, "pdf");
    assert_eq!(look(&pdf, 300, 300, 0).unwrap().pages, 1);
    assert!(read(&one(&pdf, "txt")).contains("Title & more"));
    let rtf = one(&doc, "rtf");
    assert!(fs::read(&rtf).unwrap().starts_with(b"{\\rtf"));
    assert!(read(&one(&rtf, "md")).contains("| A | B |"));
}

#[test]
fn web_pages() {
    if tools().edge.is_none() {
        return println!("skipped: Edge isn't installed");
    }
    let d = Dir::new("web");
    let md = d.file("notes ä.md", "# Hello PDF\n\nText with *marks*.\n\n```rs\nfn main() {}\n```\n");
    let pdf = one(&md, "pdf");
    assert_eq!(pdf.file_name().unwrap(), "notes ä.pdf");
    let l = look(&pdf, 800, 800, 0).unwrap();
    assert_eq!(l.pages, 1);
    let dark = l.px.chunks(4).filter(|p| p[0] < 100).count();
    assert!(dark > 200, "there's something on the page: {dark}");
    assert!(read(&one(&pdf, "txt")).contains("Hello PDF"));
}

/// Silence, so that nobody hears the tests.
fn silence(d: &Dir, ms: u32) -> PathBuf {
    let size = 16 * ms;
    let mut b = b"RIFF".to_vec();
    b.extend((36 + size).to_le_bytes());
    b.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    b.extend(8000u32.to_le_bytes());
    b.extend(16000u32.to_le_bytes());
    b.extend(b"\x02\0\x10\0data");
    b.extend(size.to_le_bytes());
    b.resize(b.len() + size as usize, 0);
    d.file(&format!("silence {ms}.wav"), b)
}

#[test]
fn listening() {
    let d = Dir::new("listening");
    let p = silence(&d, 1500);
    let go_on = AtomicBool::new(false);
    let mut heard = vec![];
    play(&p, 0.0, &go_on, |at, of| heard.push((at, of))).unwrap();
    assert!(heard.len() > 2 && heard.windows(2).all(|w| w[0].0 <= w[1].0), "{heard:?}");
    assert!(heard.iter().all(|h| (h.1 - 1.5).abs() < 0.1), "{heard:?}");
    // From somewhere in the middle, and only until someone has heard enough. The file can go.
    let p = silence(&d, 60_000);
    let (stop, mut first) = (AtomicBool::new(false), None);
    play(&p, 20.0, &stop, |at, _| {
        first.get_or_insert(at);
        fs::remove_file(&p).unwrap_or_default();
        stop.store(true, Ordering::Relaxed);
    })
    .unwrap();
    assert!((20.0..22.0).contains(&first.unwrap()) && !p.exists(), "{first:?}");
    assert!(play(&d.file("a.mp3", "no music"), 0.0, &go_on, |_, _| {}).is_err());
}

#[test]
fn sound_and_video() {
    let d = Dir::new("media");
    // One second and a half of a tone.
    let (rate, n) = (44100u32, 66150u32);
    let mut wav = b"RIFF".to_vec();
    wav.extend((36 + n * 2).to_le_bytes());
    wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    wav.extend(rate.to_le_bytes());
    wav.extend((rate * 2).to_le_bytes());
    wav.extend(b"\x02\0\x10\0data");
    wav.extend((n * 2).to_le_bytes());
    wav.extend((0..n).flat_map(|i| (((i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin() * 12000.0) as i16).to_le_bytes()));
    let wav = d.file("tone.wav", wav);
    runtime();
    for ext in ["mp3", "m4a", "flac"] {
        let l = media::length(&one(&wav, ext)).unwrap();
        // Windows only knows whole seconds for some types.
        assert!((1.0..1.8).contains(&l), "{ext}: {l}");
    }
    // A short film from a picture.
    use windows::Media::Editing::*;
    let png = picture(&d, "p.png", 320, 180);
    let mp4 = d.file("film.mp4", b"");
    let made = (|| -> windows::core::Result<()> {
        let file = |p: &Path| windows::Storage::StorageFile::GetFileFromPathAsync(&windows::core::HSTRING::from(p.as_os_str()))?.join();
        let clip = MediaClip::CreateFromImageFileAsync(&file(&png)?, windows::Foundation::TimeSpan { Duration: 10_000_000 })?.join()?;
        let all = MediaComposition::new()?;
        all.Clips()?.Append(&clip)?;
        all.RenderToFileAsync(&file(&mp4)?)?.join()?;
        Ok(())
    })();
    if let Err(e) = made {
        return println!("skipped: this PC can't encode video ({e})");
    }
    let small = one(&mp4, "mp4");
    assert_eq!(small.file_name().unwrap(), "film - smaller.mp4");
    let half = quiet(|c| convert(&mp4, "mp4", &d.0, &Options { max_side: Some(160), ..Default::default() }, tools(), c)).unwrap().files;
    assert_eq!((half[0].file_name().unwrap().to_str().unwrap(), media::longest(&half[0])), ("film - 160px.mp4", Some(160)));
    assert!((0.7..1.4).contains(&media::length(&small).unwrap()));
    let wmv = one(&mp4, "wmv");
    assert!((0.7..1.4).contains(&media::length(&wmv).unwrap()));
    let gif = one(&mp4, "gif");
    let l = look(&gif, 999, 999, 0).unwrap();
    assert!(l.w > 200 && near(halves(&l).0, [0, 0, 255, 255]), "{} {:?}", l.w, halves(&l));
}

#[test]
fn archives_and_fonts() {
    let d = Dir::new("other");
    fs::create_dir(d.0.join("in")).unwrap();
    let f = d.file("in/ü.txt", "text");
    let zip = d.0.join("a.zip");
    let c = archive::Control { cancel: &AtomicBool::new(false), progress: &|_, _, _| {} };
    archive::create(&zip, &[f.parent().unwrap().to_path_buf()], archive::Format::Zip, archive::Level::Normal, None, &c).unwrap();
    let seven = one(&zip, "7z");
    let tgz = to(&seven, "tar.gz");
    assert_eq!(tgz[0].file_name().unwrap(), "a.tar.gz");
    let list = archive::list(&one(&tgz[0], "zip"), &c).unwrap();
    assert!(list.iter().any(|e| e.path.ends_with("in/ü.txt")), "{:?}", list.iter().map(|e| &e.path).collect::<Vec<_>>());
    let font = Path::new("C:\\Windows\\Fonts\\arial.ttf");
    if font.exists() {
        let ttf = d.file("arial.ttf", fs::read(font).unwrap());
        let woff = one(&ttf, "woff");
        assert!(look(&woff, 260, 195, 0).unwrap().px == look(&ttf, 260, 195, 0).unwrap().px);
        assert!(fs::metadata(&woff).unwrap().len() < fs::metadata(&ttf).unwrap().len());
        let back = fs::read(one(&woff, "ttf")).unwrap();
        assert_eq!(back[..12], fs::read(&ttf).unwrap()[..12]);
    }
}

/// Programs like this one can't use long paths unless they are given in a certain form.
#[test]
fn far_down() {
    let mut d = Dir::new("far-down");
    let top = d.0.clone();
    d.0 = (0..10).fold(top.clone(), |d, _| d.join("a folder with a long name"));
    fs::create_dir_all(&d.0).unwrap();
    let png = picture(&d, "red.png", 20, 10);
    one(&png, "jpg");
    one(&png, "pdf");
    one(&d.file("notes.md", "# Notes"), "html");
    one(&d.file("list.csv", "a,b\n1,2"), "xlsx");
    let sound = silence(&d, 300);
    assert!(media::length(&sound).is_some());
    one(&sound, "mp3");
    let both = d.0.join("both.pdf");
    quiet(|c| combine(&[png.clone(), png], Combine::Pdf, &both, &Options::default(), c)).unwrap();
    assert!(both.is_file());
    d.0 = top;
}
#[test]
fn stopping() {
    let d = Dir::new("stopping");
    let p = picture(&d, "a.png", 50, 50);
    let c = Control { cancel: &AtomicBool::new(true), progress: &|_| {} };
    assert_eq!(convert(&p, "jpg", &d.0, &Options::default(), tools(), &c), Err(Error::Cancelled));
    assert_eq!(fs::read_dir(&d.0).unwrap().count(), 1);
}

#[test]
fn says_what_is_wrong() {
    let d = Dir::new("wrong");
    let fails = |p: &Path, ext: &str| match quiet(|c| convert(p, ext, &d.0, &Options::default(), tools(), c)) {
        Err(Error::Unreadable(m)) => m,
        r => panic!("{r:?}"),
    };
    assert_eq!(fails(&d.file("text.png", "This is text"), "jpg"), bad().to_string());
    let film = fails(&d.file("text.mp4", "This is text"), "mp3");
    assert!(!film.contains("sound"), "{film}");
}

#[test]
fn offers() {
    let all = Tools { word: true, excel: true, powerpoint: true, edge: Some("e".into()), webp: true, heic: true, ..Default::default() };
    let names = |exts: &[&str], t: &Tools| targets(exts, t).iter().map(|t| t.ext).collect::<Vec<_>>();
    assert_eq!(names(&["JPEG"], &all), ["jpg", "png", "pdf", "ico", "gif", "bmp", "tiff"]);
    let same = |exts: &[&str]| targets(exts, &all).iter().filter(|t| t.again && !t.common).map(|t| t.ext).collect::<Vec<_>>();
    assert_eq!((same(&["JPEG", "jpg"]), same(&["png", "jpg"]), same(&["mp4"]), same(&["pdf"])), (vec!["jpg"], vec![], vec!["mp4"], vec![]));
    assert_eq!(names(&["docx"], &all)[..2], ["pdf", "txt"]);
    assert_eq!(names(&["docx"], &Tools::default()), ["txt", "html", "md"], "even without Word");
    assert_eq!(names(&["png", "heic"], &all)[..2], ["jpg", "png"], "a type that's already right doesn't stop the others");
    assert_eq!(names(&["png", "mp3"], &all), [""; 0]);
    assert!(names(&["exe"], &all).is_empty() && names(&[], &all).is_empty() && names(&[""], &all).is_empty());
    assert!(names(&["heic"], &Tools::default()).is_empty(), "nothing is offered that wouldn't work");
    let t = targets(&["pptx"], &all);
    assert_eq!((t[0].ext, t[0].with), ("pdf", Some("PowerPoint")));
    // Every way that is offered can be found again by the conversion itself.
    for a in ["jpg", "svg", "pdf", "docx", "odt", "md", "html", "txt", "rs", "ts", "xlsx", "xls", "csv", "json", "ipynb", "srt", "vcf", "mp4", "mov", "m2ts", "mp3", "zip", "rar", "ttf", "pptx"] {
        for t in targets(&[a], &all) {
            assert!(routes::route(&routes::normal(a), t.ext, &all).is_some(), "{a} to {}", t.ext);
            assert_ne!(t.label, t.ext, "{} has a name", t.ext);
        }
    }
    let start = std::time::Instant::now();
    targets(&["png", "jpg", "docx"], &all);
    assert!(start.elapsed().as_millis() < 20);
    println!("on this PC: {:?}", Tools::find());
}

/// Turns every file of a folder into every type that is offered for it and says how that went:
/// `FROM=C:\files TO=C:\out cargo test -p convert -- --ignored every_file --nocapture`
#[test]
#[ignore]
fn every_file_to_every_type() {
    let (Some(from), Some(to)) = (std::env::var_os("FROM"), std::env::var_os("TO")) else { return };
    let mut files: Vec<PathBuf> = fs::read_dir(from).unwrap().flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
    files.sort();
    for f in files {
        let Ok(ext) = ext_of(&f) else { continue };
        let before = fs::read(&f).unwrap();
        for t in targets(&[ext.as_str()], tools()) {
            let dir = Path::new(&to).join(format!("{} to {}", f.file_name().unwrap().to_string_lossy(), t.ext));
            fs::create_dir_all(&dir).unwrap();
            let t0 = std::time::Instant::now();
            let (cancel, done) = (AtomicBool::new(false), AtomicBool::new(false));
            let made = std::thread::scope(|s| {
                s.spawn(|| {
                    while !done.load(Ordering::Relaxed) && t0.elapsed().as_secs() < 90 {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                    cancel.store(true, Ordering::Relaxed);
                });
                let r = convert(&f, t.ext, &dir, &Options::default(), tools(), &Control { cancel: &cancel, progress: &|_| {} });
                done.store(true, Ordering::Relaxed);
                r
            });
            let ms = t0.elapsed().as_millis();
            let name = f.file_name().unwrap().to_string_lossy();
            match made {
                Err(e) => println!("FAILED {name} -> {} in {ms} ms: {e:?}", t.ext),
                Ok(made) => {
                    let p = &made.files[0];
                    let size = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                    let shown = quiet(|c| peek::peek(p, &p.file_name().unwrap().to_string_lossy(), peek::How::Auto, None, false, c));
                    let shown = match shown {
                        Ok(k) => match k.said {
                            peek::Said::Text(t) => t.text,
                            peek::Said::Page(b) => format!("{} blocks: {:?}", b.len(), b.first()),
                            peek::Said::Table(s) => format!("{} sheets: {:?}", s.len(), s.first().map(|s| (s.rows, s.cells.iter().take(2).collect::<Vec<_>>()))),
                            peek::Said::Nothing => String::new(),
                        },
                        Err(e) => format!("{e:?}"),
                    };
                    let seen = images::look(p, 400, 400, 0).map(|l| format!("{}x{}, {} pages", l.w, l.h, l.pages)).unwrap_or_default();
                    let shown: String = shown.chars().filter(|c| !c.is_control()).take(110).collect();
                    println!("ok     {name} -> {}: {} files, {size} bytes, {ms} ms | {seen} | {shown}", t.ext, made.files.len());
                }
            }
            assert_eq!(fs::read(&f).unwrap(), before, "{name} was changed");
            assert!(fs::read_dir(&dir).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(".converting")), "something is left in {}", dir.display());
        }
    }
}

#[test]
fn there_is_nothing_to_convert_in_an_empty_file() {
    let d = Dir::new("empty");
    for (name, ext) in [("a.png", "jpg"), ("b.csv", "json"), ("c.md", "html")] {
        let p = d.file(name, b"");
        let e = quiet(|c| convert(&p, ext, &d.0, &Options::default(), tools(), c)).unwrap_err();
        assert!(e.to_string().contains("empty"), "{name}: {e}");
    }
    assert_eq!(fs::read_dir(&d.0).unwrap().count(), 3, "nothing is left behind");
}

#[test]
fn font_specimens() {
    let d = Dir::new("specimens");
    for file in ["arial.ttf", "wingding.ttf", "cambria.ttc", "segmdl2.ttf", "msgothic.ttc"] {
        let src = Path::new(r"C:\Windows\Fonts").join(file);
        if !src.exists() { continue; }
        for (w, h) in [(1000, 750), (260, 195)] {
            let copy = d.file(file, fs::read(&src).unwrap());
            let card = look(&copy, w, h + 50, 0).unwrap();
            fs::remove_file(copy).unwrap();
            assert_eq!((card.w, card.h), (w, h));
            assert_eq!(card.pages > 1, file.ends_with(".ttc"));
            if card.pages > 1 {
                let other = look(&src, w, h, 1).unwrap();
                assert_eq!(card.pages, other.pages);
                assert!(card.px != other.px);
            }
            // Small enough for a grid of files, and still something to see in the middle of it.
            let small = font_sample(&src, 96).unwrap();
            assert_eq!((small.w, small.h, small.pages > 1), (96, 72, card.pages > 1));
            let ink = |x: std::ops::Range<usize>| small.px.chunks_exact(4).enumerate().filter(|(i, p)| x.contains(&(i % 96)) && p[2] < 128).count();
            assert!(ink(20..76) > 150 && ink(0..8) + ink(88..96) == 0, "{file}");
            for band in card.px.chunks_exact((w * h / 3 * 4) as usize) {
                assert!(band.chunks_exact(4).filter(|p| p[2] < 128).count() > 80, "{file} {w}");
            }
            if let Some(folder) = std::env::var_os("SIFT_SPECIMENS") {
                let small = font_sample(&src, w / 4).unwrap();
                for (name, p) in [("large", card), ("small", small)] {
                    let out = d.0.join(format!("{file}-{name}-{w}.png"));
                    images::write(&out, "png", images::Pixels { w: p.w, h: p.h, data: p.px }, Quality::Best).unwrap();
                    fs::copy(&out, PathBuf::from(&folder).join(out.file_name().unwrap())).unwrap();
                }
            }
        }
    }
}

#[test]
fn damaged_fonts() {
    let d = Dir::new("damaged-fonts");
    let src = Path::new(r"C:\Windows\Fonts\arial.ttf");
    if !src.exists() { return; }
    let original = fs::read(src).unwrap();
    let mut seed = 4781usize;
    let mut next = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        seed % original.len()
    };
    for i in 0..300 {
        let mut bytes = original.clone();
        if i % 2 == 0 {
            bytes.truncate(next());
        } else {
            for _ in 0..16 {
                bytes[next()] ^= 0xff;
            }
        }
        match look(&d.file("damaged.ttf", bytes), 260, 195, 0) {
            Ok(_) | Err(Error::Unreadable(_)) => (),
            Err(e) => panic!("{e:?}"),
        }
    }
    let p = d.file("cut.ttf", &original[..original.len() / 2]);
    assert!(matches!(look(&p, 260, 195, 0), Err(Error::Unreadable(_))));
    let p = d.file("broken.ttf", [0; 100]);
    assert!(matches!(look(&p, 260, 195, 0), Err(Error::Unreadable(_))));
    fs::File::create(&p).unwrap().set_len((64 << 20) + 1).unwrap();
    assert!(matches!(look(&p, 260, 195, 0), Err(Error::Unreadable(_))));
}
