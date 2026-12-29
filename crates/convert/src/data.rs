//! Tables, documents, notebooks, subtitles and other files made of text.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use serde_json::{Map, Value};
use syntax::markdown::{Align, Block, Span};
use windows::Win32::Globalization::{MultiByteToWideChar, CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS};

use super::sheet::{self, Table};
use super::{bad, docx, html, markup, Control, Error, Piece, Result};

/// Text in whatever encoding it was saved.
pub fn decode_text(b: &[u8]) -> String {
    let wide = |b: &[u8], little: bool| {
        let v: Vec<u16> = b.chunks_exact(2).map(|c| if little { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect();
        String::from_utf16_lossy(&v)
    };
    if let Some(b) = b.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        return String::from_utf8_lossy(b).into_owned();
    }
    if b.starts_with(&[0xff, 0xfe]) || b.starts_with(&[0xfe, 0xff]) {
        return wide(&b[2..], b[0] == 0xff);
    }
    // Plain text in two-byte characters is full of zeros in every other place.
    let head = &b[..b.len().min(512) & !1];
    if head.len() >= 4 {
        let zeros = |from: usize| head.iter().skip(from).step_by(2).filter(|c| **c == 0).count() * 10 / (head.len() / 2);
        match (zeros(0), zeros(1)) {
            (0, 6..) => return wide(b, true),
            (6.., 0) => return wide(b, false),
            _ => {}
        }
    }
    if let Ok(s) = std::str::from_utf8(b) {
        return s.to_owned();
    }
    // Older programs write in the character set of the PC's language.
    unsafe {
        let n = MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), b, None);
        let mut w = vec![0u16; n.max(0) as usize];
        MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), b, Some(&mut w));
        String::from_utf16_lossy(&w)
    }
}

fn text(src: &Path) -> Result<String> {
    if src.metadata()?.len() > 512 << 20 {
        return Err(Error::Unreadable("This file is too large to convert.".into()));
    }
    Ok(decode_text(&fs::read(src)?).replace("\r\n", "\n").replace('\r', "\n"))
}

/// Text with Windows' line breaks, which every program here understands.
fn save(out: &Path, s: &str) -> Result<()> {
    Ok(fs::write(out, s.replace("\r\n", "\n").replace('\n', "\r\n"))?)
}

pub fn convert(src: &Path, from: &str, dir: &Path, to: &str, c: &Control) -> Result<Vec<Piece>> {
    let out = dir.join(format!("result.{to}"));
    let title = src.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let one = |s: String| -> Result<Vec<Piece>> {
        c.check()?;
        save(&out, &s)?;
        Ok(vec![out.clone().into()])
    };
    match (from, to) {
        ("json", "yaml") => {
            let mut s = String::new();
            yaml(&json(&text(src)?)?, 0, false, &mut s);
            one(s)
        }
        ("ipynb", _) => one(notebook(&text(src)?, to, &title)?),
        ("rtf", _) => one(super::words::rich(src, usize::MAX, &|| c.check().is_err()).ok_or_else(super::bad)?),
        ("srt" | "vtt", _) => one(subtitles(&text(src)?, to)),
        ("md", "html") => one(markup::markdown(&text(src)?, &title, src.parent())),
        ("html" | "docx" | "docm" | "dotx", _) => {
            let blocks = if from == "html" { html::read(&text(src)?) } else { docx::read(src)? };
            one(match to {
                "html" => markup::page(&title, &markup::to_html(&blocks, None)),
                "md" => markup::to_markdown(&blocks),
                _ => markup::to_text(&blocks),
            })
        }
        ("csv" | "tsv" | "json" | "jsonl" | "xlsx" | "vcf" | "ics", _) => tables(read(src, from, c)?, dir, &out, to, &title, c),
        (_, "html") => one(markup::code(&text(src)?, from, &src.file_name().unwrap_or_default().to_string_lossy())),
        _ => Err(Error::Unsupported),
    }
}

fn read(src: &Path, from: &str, c: &Control) -> Result<Vec<(String, Table)>> {
    let t = match from {
        "xlsx" => return sheet::read(src, c),
        "csv" | "tsv" => {
            let s = text(src)?;
            let sep = if from == "tsv" { '\t' } else { separator(&s) };
            csv(&s, sep)
        }
        "json" => flatten(&json(&text(src)?)?),
        "jsonl" => {
            let rows = text(src)?.lines().filter(|l| !l.trim().is_empty()).map(json).collect::<Result<Vec<_>>>()?;
            flatten(&Value::Array(rows))
        }
        _ => cells(&text(src)?, from == "vcf"),
    };
    if t.iter().all(|r| r.iter().all(String::is_empty)) {
        return Err(Error::Unreadable("There\u{2019}s nothing in this file.".into()));
    }
    Ok(vec![(String::new(), t)])
}

/// Characters that can't be in a file name.
fn file_note(name: &str) -> String {
    name.chars().map(|c| if c < ' ' || "\\/:*?\"<>|".contains(c) { '_' } else { c }).collect::<String>().trim().trim_end_matches('.').to_string()
}

fn tables(all: Vec<(String, Table)>, dir: &Path, out: &Path, to: &str, title: &str, c: &Control) -> Result<Vec<Piece>> {
    if matches!(to, "md" | "html") {
        let mut blocks = Vec::new();
        let many = all.len() > 1;
        for (name, t) in all {
            if many {
                blocks.push(Block::Heading(2, vec![Span { text: name, ..Default::default() }]));
            }
            let width = t.iter().map(Vec::len).max().unwrap_or(0);
            let rows = t.into_iter().filter(|r| !r.is_empty()).map(|mut r| {
                r.resize(width, String::new());
                r.into_iter().map(cell).collect()
            });
            blocks.push(Block::Table { align: vec![Align::Left; width], rows: rows.collect() });
        }
        save(out, &if to == "md" { markup::to_markdown(&blocks) } else { markup::page(title, &markup::to_html(&blocks, None)) })?;
        return Ok(vec![out.to_path_buf().into()]);
    }
    let many = all.len() > 1;
    let mut made = Vec::new();
    for (i, (name, t)) in all.iter().enumerate() {
        c.check()?;
        let path = if many { dir.join(format!("{i}.{to}")) } else { out.to_path_buf() };
        match to {
            "xlsx" => sheet::write(t, &path, c)?,
            "csv" => fs::write(&path, format!("\u{feff}{}", delimited(t, ',')))?,
            "tsv" => fs::write(&path, delimited(t, '\t'))?,
            "json" => save(&path, &serde_json::to_string_pretty(&objects(t)).map_err(|_| bad())?)?,
            "jsonl" => save(&path, &objects(t).iter().map(|v| v.to_string() + "\n").collect::<String>())?,
            _ => return Err(Error::Unsupported),
        }
        made.push(Piece { path, note: if many { file_note(name) } else { String::new() }, links: 0 });
    }
    Ok(made)
}

fn cell(s: String) -> Vec<Span> {
    let mut out = Vec::new();
    for (i, l) in s.lines().enumerate() {
        if i > 0 {
            out.push(Span { stop: true, ..Default::default() });
        }
        out.push(Span { text: l.into(), ..Default::default() });
    }
    out
}

/// The cells of a table that is written as text.
pub fn separated(s: &str, tabs: bool) -> Table {
    csv(s, if tabs { '\t' } else { separator(s) })
}

/// What separates the columns. Excel writes semicolons where the comma is used in numbers.
fn separator(s: &str) -> char {
    let some = &s[..s.floor_char_boundary(200_000)];
    let count = |sep: char| {
        // The way it would be read, so a line break or a semicolon in quotes doesn't count.
        let mut rows = csv(some, sep);
        if some.len() < s.len() {
            rows.pop();
        }
        let per_row: Vec<usize> = rows.iter().filter(|r| r.iter().any(|v| !v.trim().is_empty())).take(20).map(|r| r.len() - 1).collect();
        let first = per_row.first().copied().unwrap_or(0);
        // The right one is there equally often in every row.
        (per_row.iter().filter(|n| **n == first && first > 0).count(), first)
    };
    [',', ';', '\t', '|'].into_iter().rev().max_by_key(|s| count(*s)).unwrap_or(',')
}

fn csv(s: &str, sep: char) -> Table {
    let (mut t, mut row, mut value) = (Table::new(), Vec::new(), String::new());
    let mut quoted = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c != '"' {
                value.push(c);
            } else if chars.next_if_eq(&'"').is_some() {
                value.push('"');
            } else {
                quoted = false;
            }
        } else if c == '"' && value.is_empty() {
            quoted = true;
        } else if c == sep {
            row.push(std::mem::take(&mut value));
        } else if c == '\n' {
            row.push(std::mem::take(&mut value));
            t.push(std::mem::take(&mut row));
        } else {
            value.push(c);
        }
    }
    if !value.is_empty() || !row.is_empty() || s.ends_with('"') {
        row.push(value);
        t.push(row);
    }
    t
}

fn delimited(t: &Table, sep: char) -> String {
    let width = t.iter().map(Vec::len).max().unwrap_or(0);
    let mut out = String::new();
    for r in t {
        for i in 0..width {
            if i > 0 {
                out.push(sep);
            }
            let v = r.get(i).map(String::as_str).unwrap_or("");
            if v.contains([sep, '"', '\n', '\r']) || v.starts_with(' ') || v.ends_with(' ') {
                out.push('"');
                out.push_str(&v.replace('"', "\"\""));
                out.push('"');
            } else {
                out.push_str(v);
            }
        }
        out.push_str("\r\n");
    }
    out
}

fn json(s: &str) -> Result<Value> {
    serde_json::from_str(s.trim_start_matches('\u{feff}')).map_err(|e| Error::Unreadable(format!("This isn\u{2019}t valid JSON: there\u{2019}s a mistake in line {}, column {}.", e.line(), e.column())))
}

fn plain(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

/// Puts the parts of an object next to each other, as in "address.city".
fn spread<'a>(v: &'a Map<String, Value>, before: &[&'a str], out: &mut Vec<(Vec<&'a str>, String)>) {
    for (k, v) in v {
        let mut path = before.to_vec();
        path.push(k);
        match v {
            Value::Object(m) if !m.is_empty() && path.len() <= 6 => spread(m, &path, out),
            v => out.push((path, plain(v))),
        }
    }
}

/// Makes a table of whatever a JSON file contains.
fn flatten(v: &Value) -> Table {
    let list = |a: &[Value]| -> Table {
        if a.iter().all(Value::is_array) {
            return a.iter().filter_map(Value::as_array).map(|r| r.iter().map(plain).collect()).collect();
        }
        if !a.iter().any(Value::is_object) {
            return std::iter::once(vec!["value".into()]).chain(a.iter().map(|v| vec![plain(v)])).collect();
        }
        let mut keys: Vec<String> = Vec::new();
        let mut at: HashMap<Vec<&str>, usize> = HashMap::new();
        let mut used = HashSet::new();
        let mut rows = Vec::new();
        for v in a {
            let mut parts = Vec::new();
            match v {
                Value::Object(m) => spread(m, &[], &mut parts),
                v => parts.push((vec!["value"], plain(v))),
            }
            let mut row = vec![String::new(); keys.len()];
            for (k, v) in parts {
                // A literal "a.b" and the b inside a need separate columns.
                let i = *at.entry(k).or_insert_with_key(|path| {
                    let base = path.join(".");
                    let mut name = base.clone();
                    let mut n = 1;
                    while !used.insert(name.clone()) {
                        n += 1;
                        name = format!("{base} {n}");
                    }
                    keys.push(name);
                    keys.len() - 1
                });
                if row.len() <= i {
                    row.resize(i + 1, String::new());
                }
                row[i] = v;
            }
            rows.push(row);
        }
        rows.insert(0, keys);
        rows
    };
    match v {
        Value::Array(a) => list(a),
        Value::Object(m) => {
            // Often the list is wrapped, as in {"count": 2, "items": [...]}.
            let wrapped = m.values().filter_map(Value::as_array).filter(|a| a.iter().any(Value::is_object)).max_by_key(|a| a.len());
            if let Some(a) = wrapped {
                return list(a);
            }
            if m.len() > 1 && m.values().all(Value::is_object) {
                let mut key = "key".to_string();
                let mut n = 1;
                while m.values().any(|v| v.get(&key).is_some()) {
                    n += 1;
                    key = format!("key {n}");
                }
                let rows: Vec<Value> = m.iter().map(|(k, v)| {
                    let mut r = Map::new();
                    r.insert(key.clone(), Value::String(k.clone()));
                    r.extend(v.as_object().cloned().unwrap_or_default());
                    Value::Object(r)
                }).collect();
                return list(&rows);
            }
            let mut parts = Vec::new();
            spread(m, &[], &mut parts);
            std::iter::once(vec!["key".into(), "value".into()]).chain(parts.into_iter().map(|(k, v)| vec![k.join("."), v])).collect()
        }
        v => vec![vec!["value".into()], vec![plain(v)]],
    }
}

/// Rows as objects, named by the first row. Numbers become numbers.
fn objects(t: &Table) -> Vec<Value> {
    let Some(head) = t.first() else { return Vec::new() };
    let width = t.iter().map(Vec::len).max().unwrap_or(0);
    let mut names: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for i in 0..width {
        let base = head.get(i).map(|s| s.trim()).filter(|s| !s.is_empty()).map_or_else(|| format!("column {}", i + 1), String::from);
        let name = (1..).map(|n| if n == 1 { base.clone() } else { format!("{base} {n}") }).find(|n| !seen.contains(n)).unwrap();
        seen.insert(name.clone());
        names.push(name);
    }
    let value = |s: &str| {
        // Only what looks the same afterwards, so "007" and "1.50" stay text.
        match s {
            "" => return Value::Null,
            "true" | "TRUE" => return Value::Bool(true),
            "false" | "FALSE" => return Value::Bool(false),
            _ => {}
        }
        if let Some(n) = s.parse::<i64>().ok().filter(|n| n.to_string() == s) {
            return n.into();
        }
        s.parse::<f64>().ok().filter(|n| n.to_string() == s).and_then(serde_json::Number::from_f64).map_or_else(|| Value::String(s.into()), Value::Number)
    };
    let rows = t[1..].iter().filter(|r| r.iter().any(|v| !v.is_empty()));
    rows.map(|r| Value::Object(names.iter().enumerate().map(|(i, k)| (k.clone(), value(r.get(i).map(String::as_str).unwrap_or("")))).collect())).collect()
}

fn yaml(v: &Value, depth: usize, in_list: bool, out: &mut String) {
    let word = |s: &str| {
        let odd = s.is_empty()
            || s.trim() != s
            || s.contains(char::is_control) || s.contains(['"', '\\'])
            || s.contains(": ")
            || s.contains(" #")
            || s.ends_with(':')
            || s.starts_with(|c: char| "-?:,[]{}#&*!|>'%@`".contains(c))
            || s.parse::<f64>().is_ok()
            || matches!(s.to_lowercase().as_str(), "true" | "false" | "null" | "yes" | "no" | "on" | "off" | "~")
            || s.as_bytes().first().is_some_and(u8::is_ascii_digit) && s.contains([':', '-']);
        if odd { Value::String(s.into()).to_string() } else { s.into() }
    };
    let pad = "  ".repeat(depth);
    let put = |key: Option<&str>, v: &Value, first: bool, out: &mut String| {
        // The first line of an object in a list follows its dash.
        if !first {
            out.push_str(&pad);
        }
        out.push_str(&key.map_or("- ".into(), |k| format!("{}:", word(k))));
        match v {
            Value::Object(m) if !m.is_empty() => {
                if key.is_some() {
                    out.push('\n');
                }
                yaml(v, depth + 1, key.is_none(), out);
            }
            Value::Array(a) if !a.is_empty() => {
                out.push('\n');
                yaml(v, depth + 1, false, out);
            }
            v => {
                if key.is_some() {
                    out.push(' ');
                }
                out.push_str(&v.as_str().map_or_else(|| v.to_string(), word));
                out.push('\n');
            }
        }
    };
    match v {
        Value::Object(m) if !m.is_empty() => m.iter().enumerate().for_each(|(i, (k, v))| put(Some(k), v, in_list && i == 0, out)),
        Value::Array(a) if !a.is_empty() => a.iter().for_each(|v| put(None, v, false, out)),
        v => out.push_str(&(v.as_str().map_or_else(|| v.to_string(), word) + "\n")),
    }
}

/// Contacts and calendars.
pub fn cells(s: &str, contacts: bool) -> Table {
    const PEOPLE: &[(&str, &str)] = &[("FN", "Name"), ("EMAIL", "Email"), ("TEL", "Phone"), ("ORG", "Organisation"), ("TITLE", "Title"), ("ADR", "Address"), ("BDAY", "Birthday"), ("URL", "Website"), ("NOTE", "Note")];
    const EVENTS: &[(&str, &str)] = &[("SUMMARY", "Title"), ("DTSTART", "Start"), ("DTEND", "End"), ("LOCATION", "Location"), ("DESCRIPTION", "Description"), ("RRULE", "Repeats"), ("ORGANIZER", "Organiser"), ("URL", "Website")];
    let (fields, close) = if contacts { (PEOPLE, "END:VCARD") } else { (EVENTS, "END:VEVENT") };
    let mut rows = vec![fields.iter().map(|f| f.1.to_string()).collect::<Vec<_>>()];
    let mut row = vec![String::new(); fields.len()];
    // Long lines go on in the next one after a space, or after a `=` at the end in older files.
    for line in s.replace("\n ", "").replace("\n\t", "").replace("=\n", "").lines() {
        if line.trim_end().eq_ignore_ascii_case(close) {
            rows.push(std::mem::replace(&mut row, vec![String::new(); fields.len()]));
            continue;
        }
        let Some((k, v)) = line.split_once(':') else { continue };
        let mut names = k.split(';');
        // Apple puts a group in front, as in "item1.EMAIL".
        let name = names.next().unwrap_or("").rsplit('.').next().unwrap_or("").to_uppercase();
        let Some(i) = fields.iter().position(|f| f.0 == name) else { continue };
        let mut v = v.to_string();
        if k.to_uppercase().contains("QUOTED-PRINTABLE") {
            let mut b = Vec::new();
            let raw = v.as_bytes();
            let mut j = 0;
            while j < raw.len() {
                let hex = (raw[j] == b'=').then(|| std::str::from_utf8(raw.get(j + 1..j + 3)?).ok().and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
                b.push(hex.unwrap_or(raw[j]));
                j += if hex.is_some() { 3 } else { 1 };
            }
            v = decode_text(&b);
        }
        let mut v = v.replace("\\n", "\n").replace("\\N", "\n").replace("\\,", ",").replace("\\;", ";").replace("\\\\", "\\");
        if name == "ADR" || name == "ORG" {
            v = v.split(';').map(str::trim).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(", ");
        }
        if name.starts_with("DT") && v.len() >= 8 && v.as_bytes()[..8].iter().all(u8::is_ascii_digit) {
            let day = format!("{}-{}-{}", &v[..4], &v[4..6], &v[6..8]);
            let time = v.get(9..15).filter(|t| t.bytes().all(|b| b.is_ascii_digit())).map(|t| format!(" {}:{}:{}", &t[..2], &t[2..4], &t[4..])).unwrap_or_default();
            v = format!("{day}{time}{}", if v.ends_with('Z') { " UTC" } else { "" });
        }
        let v = v.trim_start_matches("mailto:").trim_start_matches("MAILTO:").trim();
        if !row[i].is_empty() && !v.is_empty() {
            row[i].push_str(", ");
        }
        row[i].push_str(v);
    }
    // Columns nobody filled in only make the table wide.
    let used: Vec<usize> = (0..fields.len()).filter(|&i| rows[1..].iter().any(|r| !r[i].is_empty())).collect();
    if rows.len() < 2 {
        return Vec::new();
    }
    rows.into_iter().map(|r| used.iter().map(|&i| r[i].clone()).collect()).collect()
}

/// A Jupyter notebook as a page.
pub fn notebook_pages(s: &str) -> Result<Vec<Block>> {
    notebook_parts(s).map(|(_, blocks)| blocks)
}

/// The code of a notebook, and everything in it as blocks.
fn notebook_parts(s: &str) -> Result<(String, Vec<Block>)> {
    let doc = json(s)?;
    let lang = doc["metadata"]["language_info"]["name"].as_str().or(doc["metadata"]["kernelspec"]["language"].as_str()).unwrap_or("python").to_lowercase();
    let joined = |v: &Value| match v {
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect::<String>(),
        v => plain(v),
    };
    let mut code = String::new();
    let mut blocks = Vec::new();
    for c in doc["cells"].as_array().ok_or_else(bad)? {
        let src = joined(&c["source"]);
        if c["cell_type"] == "code" {
            code.push_str("# %%\n");
            for l in src.lines() {
                // Commands for the notebook itself aren't Python.
                if l.trim_start().starts_with(['%', '!']) {
                    code.push_str("# ");
                }
                code.push_str(l);
                code.push('\n');
            }
            code.push('\n');
            blocks.push(Block::Code { lang: lang.clone(), text: src });
            for o in c["outputs"].as_array().into_iter().flatten() {
                let data = &o["data"];
                let image = ["image/png", "image/jpeg"].into_iter().find_map(|k| Some((k, joined(data.get(k)?))));
                if let Some((kind, b)) = image {
                    blocks.push(Block::Html(format!("<img alt=\"Output\" src=\"data:{kind};base64,{}\">", b.replace(['\n', '"'], ""))));
                    continue;
                }
                let text = if o["output_type"] == "stream" { joined(&o["text"]) } else if o["output_type"] == "error" { format!("{}: {}", plain(&o["ename"]), plain(&o["evalue"])) } else { joined(&data["text/plain"]) };
                if !text.trim().is_empty() {
                    blocks.push(Block::Code { lang: String::new(), text: text.trim_end().into() });
                }
            }
        } else {
            code.push_str("# %% [markdown]\n");
            src.lines().for_each(|l| code.push_str(&format!("# {l}\n")));
            code.push('\n');
            blocks.extend(syntax::markdown::parse(&src));
        }
    }
    Ok((code, blocks))
}

fn notebook(s: &str, to: &str, title: &str) -> Result<String> {
    let (code, blocks) = notebook_parts(s)?;
    Ok(match to {
        "py" => code,
        // Pictures don't fit into Markdown as text, so they are left out there.
        "md" => markup::to_markdown(&blocks.into_iter().filter(|b| !matches!(b, Block::Html(h) if h.contains("data:"))).collect::<Vec<_>>()),
        _ => markup::page(title, &markup::to_html(&blocks, None)),
    })
}

fn subtitles(s: &str, to: &str) -> String {
    let mut out = if to == "vtt" { String::from("WEBVTT\n\n") } else { String::new() };
    let mut n = 0;
    for cue in s.split("\n\n") {
        let mut lines = cue.lines();
        let Some((from, rest)) = lines.by_ref().find_map(|l| l.split_once("-->")) else { continue };
        let until = rest.split_whitespace().next().unwrap_or("");
        let words: Vec<&str> = lines.filter(|l| !l.trim().is_empty()).collect();
        n += 1;
        if to == "txt" {
            for w in words {
                let clean: String = super::tags::parts(w).filter_map(|p| if let super::tags::Part::Text(t) = p { Some(super::tags::decode(t).into_owned()) } else { None }).collect();
                out.push_str(&(clean + "\n"));
            }
            continue;
        }
        let time = |t: &str| {
            // WebVTT may leave the hours out, SubRip must have them.
            let t = if t.matches(':').count() == 1 { format!("00:{t}") } else { t.to_string() };
            if to == "vtt" { t.replace(',', ".") } else { t.replace('.', ",") }
        };
        if to == "srt" {
            out.push_str(&format!("{n}\n"));
        }
        out.push_str(&format!("{} --> {}\n{}\n\n", time(from.trim()), time(until), words.join("\n")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiline_csv_header() {
        let table = separated("\"name\nsurname\";age\n\"Doe; Jane\";29", false);
        assert_eq!(table, [["name\nsurname", "age"], ["Doe; Jane", "29"]]);
        assert_eq!(separated("one\n\"\"", false), [["one"], [""]]);
        // A quote in the middle of a value is only a sign for inches.
        assert_eq!(separated("size 5\";name\n3\";a, b\n4\";c", false), [["size 5\"", "name"], ["3\"", "a, b"], ["4\"", "c"]]);
    }

    #[test]
    fn distinct_json_paths() {
        let t = flatten(&json(r#"[{"a.b":1,"a":{"b":2}},{"a":{"b":3},"a.b":4}]"#).unwrap());
        assert_eq!(t[0].len(), 2);
        assert_ne!(t[0][0], t[0][1]);
        assert_eq!(t[1], ["1", "2"]);
        assert_eq!(t[2], ["4", "3"]);
        let t = flatten(&json(r#"{"x":{"key":1},"y":{"key":2}}"#).unwrap());
        assert_eq!(t[1], ["x", "1"]);
    }

    #[test]
    fn yaml_controls() {
        let mut s = String::new();
        yaml(&Value::String("x\ry\0z".into()), 0, false, &mut s);
        assert_eq!(s, "\"x\\ry\\u0000z\"\n");
    }

    #[test]
    fn encodings() {
        assert_eq!(decode_text("é夏".as_bytes()), "é夏");
        assert_eq!(decode_text(b"\xef\xbb\xbfhi"), "hi");
        assert_eq!(decode_text(b"\xff\xfeh\0i\0"), "hi");
        assert_eq!(decode_text(b"\xfe\xff\0h\0i"), "hi");
        assert_eq!(decode_text(b"h\0e\0l\0l\0o\0"), "hello");
        assert_eq!(decode_text(b"caf\xe9").chars().count(), 4);
        assert_eq!(decode_text(b""), "");
    }

    #[test]
    fn separated_values() {
        assert_eq!(separator("a;b;c\n1,5;2;3\n"), ';');
        assert_eq!(separator("a,b\n\"x;y;z\",2\n"), ',');
        assert_eq!(separator("a\tb\n1\t2"), '\t');
        assert_eq!(separator("one column\nonly"), ',');
        let t = csv("a,\"b \"\"q\"\"\n2\",\n,x\n", ',');
        assert_eq!(t, vec![vec!["a", "b \"q\"\n2", ""], vec!["", "x"]]);
        assert_eq!(csv(&delimited(&t, ',').replace("\r\n", "\n"), ',')[0], t[0], "there and back");
    }

    #[test]
    fn json_tables() {
        let t = |s: &str| flatten(&serde_json::from_str(s).unwrap());
        assert_eq!(t(r#"[{"a":1,"b":{"c":"x"}},{"d":null,"a":2.5}]"#), vec![vec!["a", "b.c"], vec!["1", "x"], vec!["2.5", "", ""]].into_iter().enumerate().map(|(i, mut r)| { if i == 0 { r.push("d") } r.into_iter().map(String::from).collect::<Vec<_>>() }).collect::<Vec<_>>());
        assert_eq!(t(r#"{"n":2,"items":[{"a":1}]}"#), [["a"], ["1"]]);
        assert_eq!(t(r#"{"x":{"a":1},"y":{"a":2}}"#), [["key", "a"], ["x", "1"], ["y", "2"]]);
        assert_eq!(t(r#"{"name":"n","on":true}"#), [["key", "value"], ["name", "n"], ["on", "true"]]);
        assert_eq!(t("[1,2]"), [["value"], ["1"], ["2"]]);
        let o = objects(&vec![vec!["id".into(), "".into(), "id".into()], vec!["007".into(), "1.5".into(), "TRUE".into()], vec!["".into()]]);
        assert_eq!(serde_json::to_string(&o).unwrap(), r#"[{"id":"007","column 2":1.5,"id 2":true}]"#);
    }

    #[test]
    fn yaml_keeps_its_types() {
        let mut s = String::new();
        yaml(&serde_json::from_str(r#"{"a":"yes","b":[1,{"c":"x: y","d":[]}],"e":{"f":"12"},"g":"2026-12-27"}"#).unwrap(), 0, false, &mut s);
        assert_eq!(s, "a: \"yes\"\nb:\n  - 1\n  - c: \"x: y\"\n    d: []\ne:\n  f: \"12\"\ng: \"2026-12-27\"\n");
    }

    #[test]
    fn contacts_and_events() {
        let t = cells("BEGIN:VCARD\nFN:Ada L\nitem1.EMAIL;TYPE=work:a@b.c\nEMAIL:d@e.f\nADR:;;1 Road;Town;;;\nNOTE;ENCODING=QUOTED-PRINTABLE:caf=C3=\n=A9\nEND:VCARD\n", true);
        assert_eq!(t, [["Name", "Email", "Address", "Note"], ["Ada L", "a@b.c, d@e.f", "1 Road, Town", "café"]]);
        let t = cells("BEGIN:VEVENT\nSUMMARY:Long\n er\\, title\nDTSTART;TZID=X:20261227T093000\nDTEND;VALUE=DATE:20261228\nEND:VEVENT", false);
        assert_eq!(t[1], ["Longer, title", "2026-12-27 09:30:00", "2026-12-28"]);
    }

    #[test]
    fn subtitle_times() {
        let srt = subtitles("WEBVTT\n\nNOTE x\n\n00:01.500 --> 00:02.000 align:start\nHi <b>you</b>\n\n", "srt");
        assert_eq!(srt, "1\n00:00:01,500 --> 00:00:02,000\nHi <b>you</b>\n\n");
        assert_eq!(subtitles(&srt, "vtt"), "WEBVTT\n\n00:00:01.500 --> 00:00:02.000\nHi <b>you</b>\n\n");
        assert_eq!(subtitles(&srt, "txt"), "Hi you\n");
    }
}
