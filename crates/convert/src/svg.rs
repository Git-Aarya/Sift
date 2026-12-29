//! Draws SVG pictures with Direct2D, in software.
//!
//! Direct2D reads the drawing part of SVG but not style sheets, which most design programs write.
//! So those are first turned into plain attributes.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_F;
use windows::Win32::UI::Shell::SHCreateMemStream;

use super::images::{straight, write, Pixels};
use super::canvas;
use super::tags::{encode, parts, Part, Tag};
use super::{bad, Error, Options, Quality, Result};

pub enum Size {
    /// The longer side gets this many pixels.
    Longest(u32),
    Within(u32, u32),
}

pub fn convert(src: &Path, out: &Path, o: &Options) -> Result<()> {
    // A drawing has no pixels of its own, and one the size of an icon helps nobody.
    let mut p = render(src, Size::Longest(o.max_side.unwrap_or(0)))?;
    straight(&mut p.data);
    write(out, "png", p, Quality::Best)
}

/// A length in pixels. Percentages say nothing without a page around them.
fn length(s: &str) -> Option<f32> {
    let s = s.trim();
    let split = s.find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+'))).unwrap_or(s.len());
    let unit = match s[split..].trim() {
        "" | "px" => 1.0,
        "pt" => 4.0 / 3.0,
        "pc" => 16.0,
        "mm" => 96.0 / 25.4,
        "cm" => 96.0 / 2.54,
        "in" => 96.0,
        "em" | "rem" => 16.0,
        _ => return None,
    };
    s[..split].parse::<f32>().ok().map(|v| v * unit).filter(|v| v.is_finite() && *v > 0.0)
}

struct Rule {
    tag: String,
    class: String,
    id: String,
    set: Vec<(String, String)>,
}

fn declarations(s: &str) -> Vec<(String, String)> {
    s.split(';').filter_map(|d| d.split_once(':')).map(|(k, v)| (k.trim().to_lowercase(), v.trim().trim_end_matches("!important").trim().to_string())).filter(|(k, v)| !k.is_empty() && !v.is_empty()).collect()
}

/// Reads the simple selectors that design programs use: `.a`, `path`, `#b` and `path.a`.
fn rules(css: &str) -> Vec<Rule> {
    let mut plain = String::new();
    let mut rest = css;
    while let Some((a, b)) = rest.split_once("/*") {
        plain.push_str(a);
        rest = b.split_once("*/").map_or("", |r| r.1);
    }
    plain.push_str(rest);
    let mut out = Vec::new();
    for part in plain.split('}') {
        let Some((who, what)) = part.rsplit_once('{') else { continue };
        let set = declarations(what);
        for w in who.split(',').map(str::trim).filter(|w| !w.contains([' ', '>', ':', '@', '[', '+', '~', '{'])) {
            let (w, id) = w.split_once('#').unwrap_or((w, ""));
            let (tag, class) = w.split_once('.').unwrap_or((w, ""));
            out.push(Rule { tag: tag.trim_matches('*').into(), class: class.into(), id: id.into(), set: set.clone() });
        }
    }
    // The more exact rule wins, and the later one among equals.
    out.sort_by_key(|r| (!r.id.is_empty(), !r.class.is_empty(), !r.tag.is_empty()));
    out
}

/// The drawing in a form Direct2D understands, and how large it wants to be.
fn prepare(xml: &str) -> Result<(String, f32, f32)> {
    let mut css = String::new();
    let mut in_style = false;
    for p in parts(xml) {
        match p {
            Part::Open(t) => in_style = t.name == "style" && !t.empty,
            Part::Close(_) => in_style = false,
            Part::Text(s) if in_style => css.push_str(s),
            _ => {}
        }
    }
    let rules = rules(&css);
    let mut out = String::with_capacity(xml.len() + 256);
    let mut size = None;
    let mut skip = 0;
    for p in parts(xml) {
        match p {
            Part::Open(t) => {
                if skip > 0 || matches!(t.name, "style" | "script" | "metadata" | "foreignObject" | "title" | "desc" | "namedview") {
                    skip += u32::from(!t.empty);
                    continue;
                }
                let mut set = attributes(&t, &rules);
                if size.is_none() {
                    if t.name != "svg" {
                        return Err(bad());
                    }
                    let own = |k: &str| set.get(k).and_then(|v: &String| length(v));
                    let view: Vec<f32> = set.get("viewBox").map(|v| v.split([' ', ',']).filter_map(|n| n.parse().ok()).collect()).unwrap_or_default();
                    let view = (view.len() == 4 && view[2] > 0.0 && view[3] > 0.0).then_some(view);
                    let shape = view.as_ref().map(|v| (v[2], v[3]));
                    let (w, h) = match (own("width"), own("height"), shape) {
                        (Some(w), Some(h), _) => (w, h),
                        (Some(w), None, Some(s)) => (w, w * s.1 / s.0),
                        (None, Some(h), Some(s)) => (h * s.0 / s.1, h),
                        (_, _, Some(s)) => s,
                        _ => (300.0, 150.0),
                    };
                    // With a view box and no size of its own, it fills whatever it is given.
                    if view.is_none() {
                        set.insert("viewBox".into(), format!("0 0 {w} {h}"));
                    }
                    for k in ["width", "height", "x", "y"] {
                        set.remove(k);
                    }
                    set.insert("xmlns".into(), "http://www.w3.org/2000/svg".into());
                    set.insert("xmlns:xlink".into(), "http://www.w3.org/1999/xlink".into());
                    size = Some((w, h));
                }
                out.push('<');
                out.push_str(t.name);
                for (k, v) in set {
                    out.push_str(&format!(" {k}=\"{}\"", encode(&v)));
                }
                out.push_str(if t.empty { "/>" } else { ">" });
            }
            Part::Close(_) if skip > 0 => skip -= 1,
            Part::Close(n) => out.push_str(&format!("</{n}>")),
            Part::Text(s) if skip == 0 => out.push_str(s.trim()),
            _ => {}
        }
    }
    let (w, h) = size.ok_or_else(bad)?;
    Ok((out, w, h))
}

/// An element's attributes with everything style sheets say about it.
fn attributes(t: &Tag, rules: &[Rule]) -> BTreeMap<String, String> {
    let mut set: BTreeMap<String, String> = BTreeMap::new();
    let (mut style, mut class, mut id) = (String::new(), String::new(), String::new());
    for (k, v) in t.attrs() {
        let v = super::tags::decode(v).into_owned();
        match k {
            "style" => style = v,
            "class" => class = v,
            // Prefixes of design programs mean nothing here, and undeclared ones are an error.
            k if k.starts_with("xmlns") || k.contains(':') && !matches!(k, "xlink:href" | "xml:space") => {}
            k => {
                if k == "id" {
                    id = v.clone();
                }
                set.insert(k.into(), v);
            }
        }
    }
    let fits = |r: &&Rule| (r.tag.is_empty() || r.tag == t.name) && (r.class.is_empty() || class.split_whitespace().any(|c| c == r.class)) && (r.id.is_empty() || r.id == id);
    for (k, v) in rules.iter().filter(fits).flat_map(|r| r.set.iter().cloned()).chain(declarations(&style)) {
        set.insert(k, v);
    }
    set
}

/// The colours come multiplied by alpha.
pub fn render(src: &Path, size: Size) -> Result<Pixels> {
    let bytes = fs::read(src)?;
    if bytes.len() > 64 << 20 {
        return Err(bad());
    }
    let (xml, w, h) = prepare(&super::data::decode_text(&bytes))?;
    let scale = match size {
        Size::Longest(0) => (1024.0 / w.max(h)).max(1.0),
        Size::Longest(n) => n as f32 / w.max(h),
        Size::Within(bw, bh) => (bw as f32 / w).min(bh as f32 / h),
    };
    let scale = scale.min(8192.0 / w.max(h));
    let (w, h) = (((w * scale).round() as u32).max(1), ((h * scale).round() as u32).max(1));
    let data = draw(&xml, w, h).map_err(|e| match Error::from(e) {
        Error::Unreadable(_) => Error::Unreadable("Windows can\u{2019}t draw this SVG.".into()),
        e => e,
    })?;
    Ok(Pixels { w, h, data })
}

fn draw(xml: &str, w: u32, h: u32) -> windows::core::Result<Vec<u8>> {
    canvas::draw(w, h, |ctx, _| unsafe {
        let stream = SHCreateMemStream(Some(xml.as_bytes())).ok_or(E_FAIL)?;
        let doc = ctx.CreateSvgDocument(&stream, D2D_SIZE_F { width: w as f32, height: h as f32 })?;
        ctx.DrawSvgDocument(&doc);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn style_sheets_become_attributes() {
        let xml = r##"<?xml version="1.0"?><!DOCTYPE svg [<!ENTITY a "b">]><svg width="20mm" viewBox="0 0 10 5" xmlns:x="y"><style>/* c */ .a, .b{fill:#f00;stroke:none} path{fill:blue} #z{fill:lime}</style><title>T</title><x:named/><path class="a" d="M0 0"/><path id="z" style="opacity:.5" class="b"/><circle r="1"/></svg>"##;
        let (out, w, h) = prepare(xml).unwrap();
        assert!((w - 75.59).abs() < 0.1 && (h - 37.8).abs() < 0.1, "{w} {h}");
        assert!(out.contains(r##"<path d="M0 0" fill="#f00" stroke="none"/>"##), "{out}");
        assert!(out.contains(r##"fill="lime" id="z" opacity=".5" stroke="none""##), "{out}");
        assert!(!out.contains("style") && !out.contains("title") && !out.contains("width"));
        assert!(prepare("<html></html>").is_err());
        assert_eq!((length("10px"), length("50%"), length("1in"), length("x")), (Some(10.0), None, Some(96.0), None));
    }
}
