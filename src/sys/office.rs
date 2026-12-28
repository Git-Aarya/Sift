//! The text in the newer Office and OpenDocument formats, for searching and quick previews.

use std::io::Read;

/// Types [`zipped`] understands.
pub fn is_zipped(ext: &str) -> bool {
    matches!(ext, "docx" | "docm" | "dotx" | "xlsx" | "xlsm" | "pptx" | "pptm" | "ppsx" | "odt" | "ods" | "odp")
}
/// Types that Windows, or an installed program, usually has a text filter for. See
/// `convert::words`.
pub fn is_filtered(ext: &str) -> bool {
    matches!(ext, "pdf" | "doc" | "xls" | "ppt" | "rtf" | "msg" | "one" | "xps" | "oxps" | "vsdx")
}

/// The words in a zipped document, a paragraph per line, up to about `most` bytes.
pub fn zipped(file: &[u8], most: usize) -> Option<String> {
    let mut parts: Vec<(String, &[u8], u16, usize)> = entries(file)?
        .into_iter()
        .filter(|(n, ..)| n == "word/document.xml" || n == "content.xml" || n == "xl/sharedStrings.xml" || (n.starts_with("ppt/slides/slide") && n.ends_with(".xml")))
        .collect();
    // "slide10" comes after "slide9".
    parts.sort_by(|a, b| (a.0.len(), &a.0).cmp(&(b.0.len(), &b.0)));
    let mut out = String::new();
    for (_, data, method, size) in parts {
        let mut xml = Vec::new();
        let room = (most * 12).min(size.max(1));
        match method {
            0 => xml.extend_from_slice(&data[..data.len().min(room)]),
            8 => {
                flate2::read::DeflateDecoder::new(data).take(room as u64).read_to_end(&mut xml).ok()?;
            }
            _ => continue,
        }
        strip(&xml, most, &mut out);
        out.push('\n');
        if out.len() >= most {
            break;
        }
    }
    Some(out)
}

/// Files in a ZIP that is already in memory: name, stored bytes, method, full size.
fn entries(z: &[u8]) -> Option<Vec<(String, &[u8], u16, usize)>> {
    let u16_at = |i: usize| Some(u16::from_le_bytes(z.get(i..i + 2)?.try_into().ok()?) as usize);
    let u32_at = |i: usize| Some(u32::from_le_bytes(z.get(i..i + 4)?.try_into().ok()?) as usize);
    // The directory is described at the very end, before an optional comment.
    let from = z.len().checked_sub(22)?;
    let end = (from.saturating_sub(65_535)..=from).rev().find(|&i| z[i..].starts_with(b"PK\x05\x06"))?;
    let (n, mut at) = (u16_at(end + 10)?, u32_at(end + 16)?);
    let mut out = Vec::new();
    for _ in 0..n.min(10_000) {
        if !z.get(at..)?.starts_with(b"PK\x01\x02") {
            return None;
        }
        let (method, packed, size) = (u16_at(at + 10)?, u32_at(at + 20)?, u32_at(at + 24)?);
        let (name, extra, note, local) = (u16_at(at + 28)?, u16_at(at + 30)?, u16_at(at + 32)?, u32_at(at + 42)?);
        let title = String::from_utf8_lossy(z.get(at + 46..at + 46 + name)?).into_owned();
        let data = local + 30 + u16_at(local + 26)? + u16_at(local + 28)?;
        if let Some(d) = z.get(data..data.checked_add(packed)?) {
            out.push((title, d, method as u16, size));
        }
        at += 46 + name + extra + note;
    }
    Some(out)
}

/// Drops the tags from XML, keeping paragraphs apart.
fn strip(xml: &[u8], most: usize, out: &mut String) {
    let text = String::from_utf8_lossy(xml);
    let mut rest = &text[..];
    while let Some(a) = rest.find('<') {
        unescape(&rest[..a], out);
        rest = &rest[a..];
        let Some(b) = rest.find('>') else { return };
        let tag = &rest[1..b];
        if matches!(tag, "/w:p" | "/a:p" | "/si" | "/text:p" | "/text:h" | "w:br/" | "/table:table-row") {
            out.push('\n');
        } else if matches!(tag, "w:tab/" | "/table:table-cell" | "/w:tc") {
            out.push('\t');
        }
        rest = &rest[b + 1..];
        if out.len() >= most {
            return;
        }
    }
}

fn unescape(s: &str, out: &mut String) {
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';').filter(|e| *e < 12) else { break };
        let name = &rest[1..end];
        let ch = match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => name.strip_prefix('#').and_then(|n| n.strip_prefix('x').map_or_else(|| n.parse().ok(), |h| u32::from_str_radix(h, 16).ok())).and_then(char::from_u32),
        };
        match ch {
            Some(c) => out.push(c),
            None => out.push_str(&rest[..=end]),
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_without_tags() {
        let mut s = String::new();
        strip(b"<w:p><w:t>a &amp; b</w:t></w:p><w:p><w:t>&#233;&#x41;&nope;</w:t></w:p>", 1000, &mut s);
        assert_eq!(s, "a & b\n\u{e9}A&nope;\n");
    }

    #[test]
    fn damaged_documents_are_refused() {
        assert!(zipped(b"", 100).is_none());
        assert!(zipped(&[0x50; 400], 100).is_none());
        let mut bad = b"PK\x05\x06".to_vec();
        bad.extend([0xff; 18]);
        assert!(zipped(&bad, 100).is_none());
    }
}
