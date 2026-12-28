use super::*;
struct Meta;
impl Details for Meta {
    fn today(&self) -> Date {
        Date {
            year: 2026,
            month: 12,
            day: 28,
            ..Date::default()
        }
    }
    fn taken(&self, i: usize) -> Option<Date> {
        (i == 1).then_some(Date {
            year: 2020,
            month: 4,
            day: 3,
            ..Date::default()
        })
    }
    fn text(&self, _: usize, key: Detail) -> Option<String> {
        Some(
            match key {
                Detail::Title => " A/b ",
                Detail::Track => "4",
                Detail::Camera => "Lens",
                Detail::Length => "3.25",
                _ => return None,
            }
            .into(),
        )
    }
}
fn file(name: &str) -> File {
    File {
        path: name.into(),
        modified: Date {
            year: 2024,
            month: 1,
            day: 1,
            hour: 8,
            minute: 9,
            second: 7,
        },
        size: 2_400_000,
        ..File::default()
    }
}
fn recipe(s: &str) -> Recipe {
    Recipe {
        pattern: s.into(),
        ..Recipe::default()
    }
}
fn run(name: &str, r: &Recipe) -> Renamed {
    plan(&[file(name)], r, &Meta, &|_| false).unwrap().remove(0)
}
#[test]
fn patterns() {
    let name = "photos/雪éabc.JpG";
    for (s, expected) in [
        ("{{{folder}}} {name:1-2}", "{photos} 雪é.JpG"),
        ("{name:3-} {name:-4}", "abc éabc.JpG"),
        ("{name|upper}.{ext|lower}", "雪ÉABC.jpg"),
        ("{size} {track:2} {length}", "2.4 MB 04 3.25.JpG"),
        ("{camera}", "Lens.JpG"),
        ("{today} {today:d mmmm}", "2026-12-28 28 December.JpG"),
        ("{title|trim|upper}", "A-B.JpG"),
        ("{date} {created}{taken}", "2024-01-01 2024-01-01.JpG"),
        (
            "{taken:dddd ddd dd d mmmm mmm mm m yyyy yy hh h nn ss}",
            "Monday Mon 01 1 January Jan 01 1 2024 24 08 8 09 07.JpG",
        ),
    ] {
        assert_eq!(run(name, &recipe(s)).name, expected)
    }
    let mut folder = file("a.b");
    folder.dir = true;
    let rows = plan(
        &[folder, file("x")],
        &recipe("{name} {taken}"),
        &Meta,
        &|_| false,
    )
    .unwrap();
    assert_eq!(rows[0].name, "a.b 2024-01-01");
    assert_eq!(rows[1].name, "x 2020-04-03");
    assert!(matches!(
        run(name, &recipe("typed/name")).problem,
        Some(Problem::Name(_))
    ));
    assert!(!run(name, &Recipe::default()).changed);
    let mut r = recipe("{track}{album}{track}");
    r.find = "x".into();
    r.with = "{taken}{album}".into();
    assert_eq!(needs(&r), [Detail::Track, Detail::Album, Detail::Taken]);
}
/// Half a name is worse than the old one, so a file without the detail is left alone.
#[test]
fn missing_details() {
    let row = run("song.mp3", &recipe("{artist} - {title}"));
    assert_eq!(row.name, "song.mp3");
    assert!(!row.changed && row.problem.is_none());
    assert_eq!(row.missing, Some(Detail::Artist));
    // What is put in place of something that isn't there doesn't count.
    let mut r = Recipe {
        find: "x".into(),
        with: "{album}".into(),
        ..Recipe::default()
    };
    assert_eq!(run("song.mp3", &r).missing, None);
    r.find = "s".into();
    assert_eq!(run("song.mp3", &r).missing, Some(Detail::Album));
    assert!(!counts(&r));
    r.with = "{n:2}".into();
    assert!(counts(&r) && counts(&recipe("{n}")) && !counts(&recipe("{{n}} {name}")));
    r.find.clear();
    assert!(!counts(&r));
}
#[test]
fn find_and_case() {
    let mut r = Recipe {
        find: "a.".into(),
        with: "b".into(),
        first_only: true,
        ..Recipe::default()
    };
    assert_eq!(run("Aa.a..txt", &r).name, "Aba..txt");
    r.regex = true;
    r.find = "(?P<cap>ab)(c)".into();
    r.with = "$1-${2}-${cap}-$$-{n}".into();
    assert_eq!(run("ABC.txt", &r).name, "AB-C-AB-$-1.txt");
    r.match_case = true;
    assert!(!run("ABC.txt", &r).changed);
    r.part = Part::Extension;
    assert_eq!(run("abc.abc", &r).name, "abc.ab-c-ab-$-1");
    r.part = Part::Both;
    r.first_only = false;
    assert_eq!(run("abc.abc", &r).name, "ab-c-ab-$-1.ab-c-ab-$-1");
    let mut r = Recipe {
        clean: true,
        case: Case::Title,
        extension_case: Case::Lower,
        ..Recipe::default()
    };
    assert_eq!(
        run("_a%20_story  of_NASA_.TXT", &r).name,
        "A Story of NASA.txt"
    );
    r.case = Case::Sentence;
    assert_eq!(run("HELLO_world.TXT", &r).name, "Hello world.txt");
}
#[test]
fn numbers() {
    let files = [file("a/1"), file("b/2"), file("A/3")];
    let mut r = recipe("{n}-{n:3}");
    r.start = -9;
    r.step = -2;
    r.per_folder = true;
    let names = |r: &Recipe| {
        plan(&files, r, &Meta, &|_| false)
            .unwrap()
            .into_iter()
            .map(|v| v.name)
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&r), ["-09--009", "-09--009", "-11--011"]);
    r.per_folder = false;
    r.digits = 1;
    assert_eq!(names(&r), ["-9--009", "-11--011", "-13--013"]);
}
#[test]
fn problems() {
    let files = [file("a"), file("B")];
    let test = |r: &Recipe| plan(&files, r, &Meta, &|_| true).unwrap();
    let rows = test(&recipe("x"));
    assert_eq!(rows[0].problem, Some(Problem::Twice(1)));
    assert_eq!(rows[1].problem, Some(Problem::Twice(0)));
    assert_eq!(test(&recipe("prefix{n}"))[0].problem, Some(Problem::Taken));
    assert!(test(&recipe("{name|upper}"))
        .iter()
        .all(|r| r.problem.is_none()));
    let swap = Recipe {
        regex: true,
        find: "(.)(.)".into(),
        with: "$2$1".into(),
        ..Recipe::default()
    };
    let rows = plan(&[file("aB"), file("Ba")], &swap, &Meta, &|_| true).unwrap();
    assert_eq!(rows[0].name, "Ba");
    assert!(rows.iter().all(|r| r.problem.is_none()));
}
#[test]
fn invalid() {
    let bad = |r: &Recipe| plan(&[], r, &Meta, &|_| false).unwrap_err();
    let e = bad(&recipe("雪{nme}"));
    assert_eq!(e.at, 3);
    assert!(e.why.contains("{name}"));
    for pattern in ["{n", "}", "{name:3-1}", "{name|other}", "{n:99999}"] {
        assert_eq!(bad(&recipe(pattern)).field, Field::Pattern)
    }
    let mut r = Recipe {
        regex: true,
        find: "(".into(),
        with: "{oops}".into(),
        ..Recipe::default()
    };
    assert_eq!(bad(&r).field, Field::Find);
    r.find = "a".into();
    assert_eq!(bad(&r).field, Field::With);
}
#[test]
fn speed() {
    let files: Vec<_> = (0..5000)
        .map(|i| file(&format!("album/item_{i}.jpg")))
        .collect();
    let mut r = recipe("{name} {date} {n}");
    r.regex = true;
    r.find = "item_([0-9]+)".into();
    r.with = "Photo $1".into();
    let start = std::time::Instant::now();
    let rows = plan(&files, &r, &Meta, &|_| false).unwrap();
    eprintln!("5,000 names {:?}", start.elapsed());
    assert_eq!(rows[0].name, "Photo 0 2024-01-01 0001.jpg");
}

#[test]
fn literal_unicode_and_trailing_dot() {
    let r = Recipe {
        find: "é".into(),
        with: "x".into(),
        ..Recipe::default()
    };
    assert_eq!(run("É雪é.png", &r).name, "x雪x.png");
    assert!(matches!(
        run("file", &recipe("typed.")).problem,
        Some(Problem::Name(_))
    ));
}
