//! Sizes, dates and counts as people read them.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::Globalization::*;
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime, TzSpecificLocalTimeToSystemTime};

/// 100 ns steps since 1601, the way Windows stores file times. 0 means unknown.
pub type Ticks = i64;

pub const SECOND: i64 = 10_000_000;
pub const DAY: i64 = 86_400 * SECOND;
const UNIX_EPOCH: i64 = 11_644_473_600;

pub fn from_unix(secs: i64) -> Ticks {
    if secs == 0 {
        0
    } else {
        secs.checked_add(UNIX_EPOCH).and_then(|t| t.checked_mul(SECOND)).unwrap_or(0)
    }
}
pub fn to_unix(t: Ticks) -> i64 {
    if t == 0 {
        0
    } else {
        t / SECOND - UNIX_EPOCH
    }
}

pub fn now() -> Ticks {
    let f = unsafe { GetSystemTimeAsFileTime() };
    (f.dwHighDateTime as i64) << 32 | f.dwLowDateTime as i64
}

fn ft(t: Ticks) -> FILETIME {
    FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 }
}

/// Date and time on the wall clock here.
pub fn local(t: Ticks) -> Option<SYSTEMTIME> {
    if t <= 0 {
        return None;
    }
    let (mut utc, mut loc) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        FileTimeToSystemTime(&ft(t), &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut loc).ok()?;
    }
    Some(loc)
}

/// The other way round: a local calendar date and time as ticks.
pub fn from_local(year: u16, month: u16, day: u16, hour: u16, minute: u16, second: u16) -> Option<Ticks> {
    let loc = SYSTEMTIME { wYear: year, wMonth: month, wDay: day, wHour: hour, wMinute: minute, wSecond: second, ..Default::default() };
    let (mut utc, mut f) = (SYSTEMTIME::default(), FILETIME::default());
    unsafe {
        TzSpecificLocalTimeToSystemTime(None, &loc, &mut utc).ok()?;
        SystemTimeToFileTime(&utc, &mut f).ok()?;
    }
    Some((f.dwHighDateTime as i64) << 32 | f.dwLowDateTime as i64)
}

/// Seconds since 1970 on the wall clock here, for counting in days as people do.
pub fn wall(t: Ticks) -> i64 {
    let mut f = FILETIME::default();
    match local(t) {
        Some(l) if unsafe { SystemTimeToFileTime(&l, &mut f) }.is_ok() => to_unix((f.dwHighDateTime as i64) << 32 | f.dwLowDateTime as i64),
        _ => 0,
    }
}

/// Text to compare with: small letters, and the apostrophe that is on the keyboard.
pub fn plain(s: &str) -> String {
    s.to_lowercase().replace('\u{2019}', "'")
}

/// Midnight today, local time.
pub fn today() -> Ticks {
    local(now()).and_then(|l| from_local(l.wYear, l.wMonth, l.wDay, 0, 0, 0)).unwrap_or(0)
}

fn date_text(l: &SYSTEMTIME, format: &str) -> String {
    date_as(l, ENUM_DATE_FORMATS_FLAGS(0), super::wide::Wide::new(format).ptr())
}

fn date_as(l: &SYSTEMTIME, flags: ENUM_DATE_FORMATS_FLAGS, format: PCWSTR) -> String {
    let mut buf = [0u16; 80];
    let n = unsafe { GetDateFormatEx(PCWSTR::null(), flags, Some(l), format, Some(&mut buf), PCWSTR::null()) };
    String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize])
}

/// How this region writes a day of the week with its date, and a short date with the month as a word.
fn patterns() -> &'static [String; 2] {
    static HERE: std::sync::OnceLock<[String; 2]> = std::sync::OnceLock::new();
    HERE.get_or_init(|| {
        let mut buf = [0u16; 81];
        let n = unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_SLONGDATE, Some(&mut buf)) };
        let long = String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize]);
        [pattern(&long, false), pattern(&long, true)]
    })
}

/// Made from the region's own long form, such as "dddd, MMMM d, yyyy": without the year, or
/// short and without the day of the week.
fn pattern(long: &str, short: bool) -> String {
    struct Part { before: String, letter: char, text: String, after: String }
    let mut parts: Vec<Part> = Vec::new();
    let (mut between, mut quoted) = (String::new(), false);
    let mut chars = long.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\'' { quoted = !quoted; }
        if quoted || !"dMyg".contains(c) {
            // What touches a part belongs to it, like the full stop in "19." or the word for "year".
            match parts.last_mut() {
                Some(p) if between.is_empty() && c != ',' && (quoted || !c.is_whitespace()) => p.after.push(c),
                _ => between.push(c),
            }
            continue;
        }
        let mut text = c.to_string();
        while chars.next_if_eq(&c).is_some() { text.push(c); }
        let letter = if c == 'd' && text.len() > 2 { 'w' } else { c };
        parts.push(Part { before: std::mem::take(&mut between), letter, text, after: String::new() });
    }
    if let Some(p) = parts.last_mut() { p.after += &between; }
    parts.retain(|p| if short { p.letter != 'w' } else { !"yg".contains(p.letter) });
    if parts.len() < 2 { return if short { "d MMM yyyy" } else { "dddd d MMMM" }.into() }
    let mut out = String::new();
    for (i, p) in parts.iter().enumerate() {
        let word = p.before.contains(|c: char| c.is_ascii_alphabetic());
        if i > 0 { out += if short && word { " " } else { &p.before }; }
        out += if short && p.text == "MMMM" { "MMM" } else { &p.text };
        out += &p.after;
    }
    if !short && !parts.iter().any(|p| p.letter == 'w') { out += " dddd"; }
    out
}

fn time_text(l: &SYSTEMTIME) -> String {
    let mut buf = [0u16; 80];
    let n = unsafe { GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(l), PCWSTR::null(), Some(&mut buf)) };
    String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize])
}

/// Date and time in the format chosen in Windows settings.
pub fn date(t: Ticks) -> String {
    local(t).map(|l| format!("{}  {}", date_as(&l, DATE_SHORTDATE, PCWSTR::null()), time_text(&l))).unwrap_or_default()
}

/// "Today 14:03", "Yesterday 09:12", then a weekday, then the date.
pub fn friendly_date(t: Ticks, today: Ticks) -> String {
    let Some(l) = local(t) else { return String::new() };
    let time = time_text(&l);
    if t >= today && t < today + DAY {
        format!("Today  {time}")
    } else if t < today && t >= today - DAY {
        format!("Yesterday  {time}")
    } else if t < today && t >= today - 6 * DAY {
        format!("{}  {time}", date_text(&l, "dddd"))
    } else {
        date_text(&l, &patterns()[1])
    }
}

/// "Monday 28 December", or "Monday, December 28" where the month comes first.
pub fn long_day(t: Ticks) -> String {
    local(t).map(|l| date_text(&l, &patterns()[0])).unwrap_or_default()
}

pub fn month(t: Ticks) -> String {
    local(t).map(|l| date_as(&l, DATE_YEARMONTH, PCWSTR::null())).unwrap_or_default()
}

/// "24.5 MB". Units are powers of 1024, as everywhere else in Windows.
pub fn size(n: u64) -> String {
    const UNITS: [&str; 6] = ["bytes", "KB", "MB", "GB", "TB", "PB"];
    if n < 1024 {
        return if n == 1 { "1 byte".into() } else { format!("{n} bytes") };
    }
    let (mut v, mut u) = (n as f64, 0);
    while v >= 1023.95 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if v < 100.0 {
        let s = format!("{v:.1}");
        format!("{} {}", s.strip_suffix(".0").unwrap_or(&s), UNITS[u])
    } else {
        format!("{v:.0} {}", UNITS[u])
    }
}

/// 1234567 as "1,234,567".
pub fn count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Seconds as a clock shows them: "3:25".
pub fn clock(s: f64) -> String {
    let s = s.max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// "1 item", "3 items".
pub fn plural(n: u64, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{} {many}", count(n))
    }
}

/// "12 s", "3 min", "1 h 20 min".
pub fn duration(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs} s"),
        60..=3599 => format!("{} min", (secs + 30) / 60),
        _ => format!("{} h {} min", secs / 3600, secs % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn out_of_range_times_are_unknown() {
        for t in [i64::MAX, i64::MIN, i64::MAX / SECOND] {
            assert_eq!(from_unix(t), 0);
        }
    }

    #[test]
    fn sizes() {
        for (n, s) in [(0, "0 bytes"), (1, "1 byte"), (1023, "1023 bytes"), (1024, "1 KB"), (1536, "1.5 KB"), (1048575, "1 MB"), (24 * 1048576 + 524288, "24.5 MB"), (150 * 1048576, "150 MB"), (u64::MAX, "16384 PB")] {
            assert_eq!(size(n), s, "{n}");
        }
        assert_eq!(count(1234567), "1,234,567");
        assert_eq!(count(12), "12");
        assert_eq!(plural(1, "item", "items"), "1 item");
    }

    #[test]
    fn regions_order_dates_their_own_way() {
        for (long, day, short) in [
            ("dddd, MMMM d, yyyy", "dddd, MMMM d", "MMM d, yyyy"),
            ("dd MMMM yyyy", "dd MMMM dddd", "dd MMM yyyy"),
            ("dddd, d. MMMM yyyy", "dddd, d. MMMM", "d. MMM yyyy"),
            ("dddd d MMMM yyyy", "dddd d MMMM", "d MMM yyyy"),
            ("dddd, d 'de' MMMM 'de' yyyy", "dddd, d 'de' MMMM", "d MMM yyyy"),
            ("yyyy'\u{5e74}'M'\u{6708}'d'\u{65e5}'", "M'\u{6708}'d'\u{65e5}' dddd", "yyyy'\u{5e74}'M'\u{6708}'d'\u{65e5}'"),
            ("yyyy. MMMM d., dddd", "MMMM d., dddd", "yyyy. MMM d."),
            ("d MMMM yyyy '\u{433}.'", "d MMMM dddd", "d MMM yyyy '\u{433}.'"),
            ("yyyy-MM-dd", "MM-dd dddd", "yyyy-MM-dd"),
            ("", "dddd d MMMM", "d MMM yyyy"),
            ("'d' M", "dddd d MMMM", "d MMM yyyy"),
        ] {
            assert_eq!((pattern(long, false).as_str(), pattern(long, true).as_str()), (day, short), "{long}");
        }
        let t = from_local(2026, 12, 28, 9, 0, 0).unwrap();
        assert!(long_day(t).contains("28") && !long_day(t).contains("2026"), "{}", long_day(t));
        assert!(month(t).contains("2026") && !month(t).contains("28"), "{}", month(t));
    }

    #[test]
    fn dates() {
        let t = from_local(2026, 3, 5, 14, 30, 0).unwrap();
        let l = local(t).unwrap();
        assert_eq!((l.wYear, l.wMonth, l.wDay, l.wHour, l.wMinute), (2026, 3, 5, 14, 30));
        assert_eq!(from_unix(to_unix(t)), t);
        let today = from_local(2026, 3, 5, 0, 0, 0).unwrap();
        assert!(friendly_date(t, today).starts_with("Today"));
        assert!(friendly_date(t - DAY, today).starts_with("Yesterday"));
        assert!(friendly_date(t - 60 * DAY, today).contains("2026"));
        assert_eq!(friendly_date(0, today), "");
    }
}
