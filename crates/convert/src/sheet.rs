//! Excel workbooks, read and written without Excel.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use super::tags::{decode, encode, parts, zip, Part, Zip};
use super::{bad, Control, Error, Result};

pub type Table = Vec<Vec<String>>;

const MOST_CELLS: usize = 20_000_000;

/// All visible sheets that have something in them, by name.
pub fn read(src: &Path, c: &Control) -> Result<Vec<(String, Table)>> {
    let bytes = fs::read(src)?;
    if bytes.starts_with(&[0xd0, 0xcf, 0x11, 0xe0]) {
        return Err(Error::Unreadable("This workbook has a password.".into()));
    }
    let z = Zip::open(&bytes)?;
    let book = z.text("xl/workbook.xml").ok_or_else(bad)?;
    let mut links = HashMap::new();
    for p in parts(&z.text("xl/_rels/workbook.xml.rels").unwrap_or_default()) {
        if let Part::Open(t) = p {
            if let (Some(id), Some(to)) = (t.attr("Id"), t.attr("Target")) {
                links.insert(id.into_owned(), to.into_owned());
            }
        }
    }
    let (mut sheets, mut old_dates) = (Vec::new(), false);
    for p in parts(&book) {
        match p {
            Part::Open(t) if t.is("workbookPr") => old_dates = t.attr("date1904").is_some_and(|v| v == "1" || v == "true"),
            Part::Open(t) if t.is("sheet") && t.attr("state").is_none_or(|s| s == "visible") => {
                let to = t.attrs().find(|(n, _)| n.ends_with(":id")).and_then(|(_, v)| links.get(v));
                if let (Some(name), Some(to)) = (t.attr("name"), to) {
                    let path = to.strip_prefix('/').map_or_else(|| format!("xl/{to}"), String::from);
                    sheets.push((name.into_owned(), path));
                }
            }
            _ => {}
        }
    }
    let shared = z.text("xl/sharedStrings.xml").map(|s| strings(&s)).unwrap_or_default();
    let dates = z.text("xl/styles.xml").map(|s| date_styles(&s)).unwrap_or_default();
    let mut out = Vec::new();
    let mut cells = 0;
    for (name, path) in sheets {
        c.check()?;
        let xml = z.text(&path).ok_or_else(bad)?;
        let t = rows(&xml, &shared, &dates, old_dates, &mut cells, c)?;
        if t.iter().flatten().any(|v| !v.is_empty()) {
            out.push((name, t));
        }
    }
    if out.is_empty() {
        return Err(Error::Unreadable("There\u{2019}s nothing in this workbook.".into()));
    }
    Ok(out)
}

fn strings(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let (mut text, mut phonetic) = (false, false);
    for p in parts(xml) {
        match p {
            Part::Open(t) if t.name == "si" => out.push(String::new()),
            // How to say it, for Japanese. Not part of the text.
            Part::Open(t) if t.name == "rPh" => phonetic = !t.empty,
            Part::Close("rPh") => phonetic = false,
            Part::Open(t) if t.name == "t" => text = !t.empty && !phonetic,
            Part::Close("t") => text = false,
            Part::Text(s) if text => {
                if let Some(l) = out.last_mut() {
                    l.push_str(&decode(s));
                }
            }
            _ => {}
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Number,
    Date,
    Time,
    Both,
}

/// What a number format makes of a number: only the format says that 45000 is a day in 2023.
fn shown(code: &str) -> Shown {
    let mut bare = String::new();
    let mut chars = code.split(';').next().unwrap_or("").chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                chars.by_ref().find(|c| *c == '"');
            }
            '[' => {
                // `[h]` counts hours, everything else in brackets is a colour or a country.
                let inner: String = chars.by_ref().take_while(|c| *c != ']').collect();
                if matches!(inner.to_ascii_lowercase().as_str(), "h" | "hh" | "m" | "mm" | "s" | "ss") {
                    bare.push('h');
                }
            }
            '\\' | '_' | '*' => {
                chars.next();
            }
            c => bare.push(c.to_ascii_lowercase()),
        }
    }
    if bare.contains("general") || bare.contains(['0', '#']) && !bare.contains(['y', 'd', 'h']) {
        return Shown::Number;
    }
    match (bare.contains(['y', 'd']) || bare.contains("mmm"), bare.contains(['h', 's'])) {
        (true, true) => Shown::Both,
        (true, false) => Shown::Date,
        (false, true) => Shown::Time,
        _ => Shown::Number,
    }
}

fn date_styles(xml: &str) -> Vec<Shown> {
    let mut custom = HashMap::new();
    let mut out = Vec::new();
    let mut inside = false;
    for p in parts(xml) {
        match p {
            Part::Open(t) if t.name == "numFmt" => {
                if let (Some(id), Some(code)) = (t.attr("numFmtId").and_then(|v| v.parse::<u32>().ok()), t.attr("formatCode")) {
                    custom.insert(id, shown(&code));
                }
            }
            Part::Open(t) if t.name == "cellXfs" => inside = true,
            Part::Close("cellXfs") => inside = false,
            Part::Open(t) if inside && t.name == "xf" => {
                let id = t.attr("numFmtId").and_then(|v| v.parse().ok()).unwrap_or(0);
                out.push(custom.get(&id).copied().unwrap_or(match id {
                    14..=17 | 27..=31 | 34..=36 | 50..=58 => Shown::Date,
                    18..=21 | 32 | 33 | 45..=47 => Shown::Time,
                    22 => Shown::Both,
                    _ => Shown::Number,
                }));
            }
            _ => {}
        }
    }
    out
}

/// A day count from Excel as a date everyone can read.
fn date(v: f64, how: Shown, old: bool) -> Option<String> {
    let v = if old && how != Shown::Time { v + 1462.0 } else { v };
    if !(0.0..2_958_466.0).contains(&v) {
        return None;
    }
    let mut day = v.floor() as i64;
    let mut secs = ((v - v.floor()) * 86400.0).round() as i64;
    if secs == 86400 {
        day += 1;
        secs = 0;
    }
    let time = format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60);
    if how == Shown::Time {
        return Some(if day > 0 { format!("{}:{:02}:{:02}", day * 24 + secs / 3600, secs / 60 % 60, secs % 60) } else { time });
    }
    // Excel believes that 1900 was a leap year.
    let day = if day < 60 { day + 1 } else { day };
    let z = day - 25569 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + i64::from(m <= 2);
    let date = format!("{y:04}-{m:02}-{d:02}");
    Some(if how == Shown::Both { format!("{date} {time}") } else { date })
}

/// A number the way a person would write it: Excel stores 0.1 as 0.10000000000000001.
fn number(raw: &str) -> String {
    match raw.parse::<f64>() {
        Ok(v) if v.abs() < 1e15 && (v == 0.0 || v.abs() > 1e-9) => v.to_string(),
        _ => raw.into(),
    }
}

fn rows(xml: &str, shared: &[String], dates: &[Shown], old: bool, cells: &mut usize, c: &Control) -> Result<Table> {
    let mut out: Table = Vec::new();
    let (mut kind, mut style, mut col) = (String::new(), 0usize, 0usize);
    let (mut value, mut reading) = (String::new(), false);
    for p in parts(xml) {
        match p {
            Part::Open(t) if t.name == "row" => {
                c.check()?;
                let n = t.attr("r").and_then(|r| r.parse::<usize>().ok()).unwrap_or(out.len() + 1);
                // Empty rows are left out of the file. A single far-away cell shouldn't bring back
                // a million of them.
                if n > out.len() + 1 && n - out.len() < 5000 && !out.is_empty() {
                    out.resize(n - 1, Vec::new());
                }
                out.push(Vec::new());
            }
            Part::Open(t) if t.name == "c" => {
                let row = out.last_mut().ok_or_else(bad)?;
                col = match t.attr("r") {
                    Some(r) => r.bytes().take_while(u8::is_ascii_uppercase).fold(0usize, |n, b| n.saturating_mul(26).saturating_add((b - b'A' + 1) as usize)).saturating_sub(1),
                    None => row.len(),
                };
                if col >= 16384 {
                    return Err(bad());
                }
                kind = t.attr("t").unwrap_or_default().into_owned();
                style = t.attr("s").and_then(|s| s.parse().ok()).unwrap_or(0);
                value.clear();
            }
            Part::Open(t) if matches!(t.name, "v" | "t") => reading = !t.empty,
            Part::Close("v" | "t") => reading = false,
            Part::Text(s) if reading => value.push_str(&decode(s)),
            Part::Close("c") => {
                let text = match kind.as_str() {
                    "s" if value.trim().is_empty() => String::new(),
                    "s" => value.trim().parse::<usize>().ok().and_then(|i| shared.get(i)).cloned().ok_or_else(bad)?,
                    "b" => if value == "1" { "TRUE" } else { "FALSE" }.into(),
                    "str" | "inlineStr" | "e" | "d" => std::mem::take(&mut value),
                    _ => {
                        let how = dates.get(style).copied().unwrap_or(Shown::Number);
                        let day = (how != Shown::Number).then(|| value.parse().ok().and_then(|v| date(v, how, old))).flatten();
                        day.unwrap_or_else(|| number(&value))
                    }
                };
                let row = out.last_mut().ok_or_else(bad)?;
                if text.is_empty() {
                    continue;
                }
                if row.len() <= col {
                    *cells += col + 1 - row.len();
                    if *cells > MOST_CELLS {
                        return Err(Error::Unreadable("This workbook is too large to convert.".into()));
                    }
                    row.resize(col + 1, String::new());
                }
                row[col] = text;
            }
            _ => {}
        }
    }
    while out.last().is_some_and(|r| r.iter().all(String::is_empty)) {
        out.pop();
    }
    Ok(out)
}

/// Whether text is a number that looks the same again after Excel has read it.
fn is_number(s: &str) -> bool {
    let t = s.strip_prefix('-').unwrap_or(s);
    let (whole, part) = t.split_once('.').unwrap_or((t, "0"));
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    digits(whole) && digits(part) && (whole == "0" || !whole.starts_with('0')) && whole.len() + part.len() <= 15 && !(t.contains('.') && part.ends_with('0'))
}

/// The day number for text like "2026-12-27".
fn as_date(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r).filter(|s| s.bytes().all(|b| b.is_ascii_digit()))?.parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    if !(1901..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let (yy, mm) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = yy / 400;
    let yoe = yy - era * 400;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + (153 * mm + 2) / 5 + d - 1 - 719_468 + 25569;
    // The 31st of a short month would come back as another day.
    (date(days as f64, Shown::Date, false)? == s).then_some(days)
}

fn column(mut i: usize) -> String {
    let mut s = String::new();
    i += 1;
    while i > 0 {
        i -= 1;
        s.insert(0, (b'A' + (i % 26) as u8) as char);
        i /= 26;
    }
    s
}

/// Writes a workbook with one sheet, whose first row is the heading. Numbers and dates become real
/// ones, so they can be summed and sorted.
pub fn write(t: &Table, out: &Path, c: &Control) -> Result<()> {
    if t.len() > 1_048_576 || t.iter().any(|r| r.len() > 16384) {
        return Err(Error::Other("This table is larger than Excel allows.".into()));
    }
    fs::write(out, workbook(t, c)?)?;
    Ok(())
}

pub fn workbook(t: &Table, c: &Control) -> Result<Vec<u8>> {
    const MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
    const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    const HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";
    let mut xml = format!("{HEAD}<worksheet xmlns=\"{MAIN}\">");
    if !t.is_empty() {
        xml.push_str("<sheetViews><sheetView workbookViewId=\"0\"><pane ySplit=\"1\" topLeftCell=\"A2\" activePane=\"bottomLeft\" state=\"frozen\"/></sheetView></sheetViews><cols>");
        let width = t.iter().map(Vec::len).max().unwrap_or(0);
        for i in 0..width {
            // As wide as what's in it, within reason.
            let most = t.iter().take(500).filter_map(|r| r.get(i)).map(|v| v.lines().map(|l| l.chars().count()).max().unwrap_or(0)).max().unwrap_or(0);
            xml.push_str(&format!("<col min=\"{0}\" max=\"{0}\" width=\"{1}\" customWidth=\"1\"/>", i + 1, (most + 2).clamp(9, 60)));
        }
        xml.push_str("</cols>");
    }
    xml.push_str("<sheetData>");
    for (i, row) in t.iter().enumerate() {
        c.check()?;
        xml.push_str(&format!("<row r=\"{}\">", i + 1));
        for (j, v) in row.iter().enumerate().filter(|(_, v)| !v.is_empty()) {
            let at = format!("{}{}", column(j), i + 1);
            let head = i == 0;
            if !head && is_number(v) {
                xml.push_str(&format!("<c r=\"{at}\"><v>{v}</v></c>"));
            } else if let Some(d) = as_date(v).filter(|_| !head) {
                xml.push_str(&format!("<c r=\"{at}\" s=\"2\"><v>{d}</v></c>"));
            } else {
                // Excel refuses the whole file over a control character or a cell that is too long.
                let v: String = v.chars().filter(|c| *c >= ' ' || matches!(c, '\n' | '\t')).collect();
                if v.encode_utf16().count() > 32_767 {
                    return Err(Error::Other("A cell has more text than Excel allows.".into()));
                }
                xml.push_str(&format!("<c r=\"{at}\" t=\"inlineStr\"{}><is><t xml:space=\"preserve\">{}</t></is></c>", if head { " s=\"1\"" } else { "" }, encode(&v)));
            }
        }
        xml.push_str("</row>");
    }
    xml.push_str("</sheetData></worksheet>");
    let types = format!("{HEAD}<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/><Override PartName=\"/xl/worksheets/sheet1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/><Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/></Types>");
    let links = |list: &[(&str, &str)]| {
        let all: String = list.iter().enumerate().map(|(i, (kind, to))| format!("<Relationship Id=\"rId{}\" Type=\"{REL}/{kind}\" Target=\"{to}\"/>", i + 1)).collect();
        format!("{HEAD}<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">{all}</Relationships>")
    };
    let book = format!("{HEAD}<workbook xmlns=\"{MAIN}\" xmlns:r=\"{REL}\"><sheets><sheet name=\"Sheet1\" sheetId=\"1\" r:id=\"rId1\"/></sheets></workbook>");
    let styles = format!("{HEAD}<styleSheet xmlns=\"{MAIN}\"><numFmts count=\"1\"><numFmt numFmtId=\"164\" formatCode=\"yyyy\\-mm\\-dd\"/></numFmts><fonts count=\"2\"><font><sz val=\"11\"/><name val=\"Calibri\"/></font><font><b/><sz val=\"11\"/><name val=\"Calibri\"/></font></fonts><fills count=\"2\"><fill><patternFill patternType=\"none\"/></fill><fill><patternFill patternType=\"gray125\"/></fill></fills><borders count=\"1\"><border/></borders><cellStyleXfs count=\"1\"><xf/></cellStyleXfs><cellXfs count=\"3\"><xf/><xf fontId=\"1\" applyFont=\"1\"/><xf numFmtId=\"164\" applyNumberFormat=\"1\"/></cellXfs></styleSheet>");
    zip(&[
        ("[Content_Types].xml", types.as_bytes()),
        ("_rels/.rels", links(&[("officeDocument", "xl/workbook.xml")]).as_bytes()),
        ("xl/workbook.xml", book.as_bytes()),
        ("xl/_rels/workbook.xml.rels", links(&[("worksheet", "worksheets/sheet1.xml"), ("styles", "styles.xml")]).as_bytes()),
        ("xl/styles.xml", styles.as_bytes()),
        ("xl/worksheets/sheet1.xml", xml.as_bytes()),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_in_1904_workbooks() {
        assert_eq!(date(0.5, Shown::Time, true).unwrap(), "12:00:00");
        assert_eq!(date(1.5, Shown::Time, true).unwrap(), "36:00:00");
        assert_eq!(date(0.5, Shown::Both, true).unwrap(), "1904-01-01 12:00:00");
    }

    #[test]
    fn invalid_column() {
        let xml = r#"<row><c r="ZZZZZZZZZZZZZZZZZZ1"><v>1</v></c></row>"#;
        let c = Control { cancel: &std::sync::atomic::AtomicBool::new(false), progress: &|_| {} };
        assert!(rows(xml, &[], &[], false, &mut 0, &c).is_err());
    }

    #[test]
    fn numbers_and_dates() {
        for (s, yes) in [("12", true), ("-0.5", true), ("007", false), ("1.50", false), ("1234567890123456", false), ("", false), ("-", false), ("1e5", false), ("+4", false)] {
            assert_eq!(is_number(s), yes, "{s}");
        }
        assert_eq!(as_date("2026-12-27"), Some(46383));
        assert_eq!(as_date("2025-02-30"), None);
        assert_eq!(date(46383.5, Shown::Both, false).unwrap(), "2026-12-27 12:00:00");
        assert_eq!(date(1.0, Shown::Date, false).unwrap(), "1900-01-01");
        assert_eq!(date(1.5, Shown::Time, false).unwrap(), "36:00:00");
        assert_eq!(number("0.10000000000000001"), "0.1");
        for (code, is) in [("yyyy-mm-dd", Shown::Date), ("h:mm AM/PM", Shown::Time), ("0.00", Shown::Number), ("#,##0 \"days\"", Shown::Number), ("[$-409]d mmm yy h:mm;@", Shown::Both), ("[Red]0", Shown::Number), ("General", Shown::Number), ("[h]:mm:ss", Shown::Time)] {
            assert!(shown(code) == is, "{code}");
        }
        assert_eq!((column(0), column(25), column(26), column(16383)), ("A".into(), "Z".into(), "AA".into(), "XFD".into()));
    }
}
