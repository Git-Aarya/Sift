//! Writes documents as web pages, Markdown and plain text.

use std::path::Path;

use syntax::markdown::{Align, Block, Span};
use syntax::{State, Token};

use super::tags::{encode, parts, Part};

const STYLE: &str = "body{font:16px/1.6 'Segoe UI',system-ui,sans-serif;color:#1c1d20;background:#fff;max-width:820px;margin:0 auto;padding:40px 32px;overflow-wrap:break-word}\
h1,h2,h3,h4,h5,h6{line-height:1.25;margin:1.6em 0 .6em;break-after:avoid}h1{font-size:2em;margin-top:0}h2{font-size:1.5em;border-bottom:1px solid #e3e5ea;padding-bottom:.25em}h3{font-size:1.2em}\
p,ul,ol,table,pre,blockquote{margin:0 0 1em}li>p{margin:0 0 .3em}a{color:#0047ff;text-decoration:none}\
code{font:.88em/1.5 'Cascadia Mono',Consolas,monospace;background:#f1f2f5;border-radius:4px;padding:.12em .35em}\
pre{background:#f6f7f9;border:1px solid #e3e5ea;border-radius:8px;padding:14px 16px;white-space:pre-wrap;overflow-wrap:anywhere}pre code{background:none;padding:0}\
blockquote{border-left:4px solid #d5d8df;margin-left:0;padding-left:16px;color:#5a5d65}hr{border:0;border-top:1px solid #dfe2e8;margin:2em 0}\
table{border-collapse:collapse}th,td{border:1px solid #d9dce3;padding:6px 12px;text-align:left;vertical-align:top}th{background:#f1f2f5}tr{break-inside:avoid}\
img{max-width:100%}.task{list-style:none;margin-left:-1.4em}\
.k{color:#8250df}.t{color:#0550ae}.f{color:#6639ba}.s{color:#0a6b3d}.n{color:#9a4b00}.c{color:#6e7781}.m{color:#a0481f}.a{color:#116329;background:#dafbe1}.r{color:#82071e;background:#ffebe9}\
.source{max-width:none}.source pre{border:0;background:none;padding:0;font-size:13px}@page{margin:16mm}@media print{body{padding:0;max-width:none}}";

/// A complete page. Scripts can't run in it, whatever the text it was made from contains.
pub fn page(title: &str, body: &str) -> String {
    format!(
        "<!doctype html>\n<html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; img-src * data:\"><title>{}</title><style>{STYLE}</style></head>\n<body>\n{body}\n</body></html>\n",
        encode(title)
    )
}

/// Markdown as a web page. Pictures next to the file at `base` are put into it.
pub fn markdown(text: &str, title: &str, base: Option<&Path>) -> String {
    let blocks = syntax::markdown::parse(text);
    page(title, &to_html(&blocks, base))
}

/// Source code as a web page, in colour.
pub fn code(text: &str, ext: &str, title: &str) -> String {
    page(title, &format!("<div class=\"source\"><pre><code>{}</code></pre></div>", colours(text, ext, title)))
}

fn colours(text: &str, ext: &str, name: &str) -> String {
    // Colouring a file of many megabytes would only make a page nobody can open.
    let lang = syntax::lang(ext, name, text.lines().next().unwrap_or("")).filter(|_| text.len() < 4 << 20);
    let Some(lang) = lang else { return encode(text) };
    let mut out = String::with_capacity(text.len() * 2);
    let mut state = State::default();
    let mut parts = Vec::new();
    for line in text.lines() {
        parts.clear();
        syntax::line(lang, &mut state, line, &mut parts);
        let mut at = 0;
        for &(end, t) in &parts {
            let s = encode(&line[at..end as usize]);
            at = end as usize;
            let class = match t {
                Token::Keyword => "k",
                Token::Type | Token::Name | Token::Link => "t",
                Token::Function | Token::Heading | Token::Strong => "f",
                Token::String => "s",
                Token::Number => "n",
                Token::Comment => "c",
                Token::Meta => "m",
                Token::Added => "a",
                Token::Removed => "r",
                Token::Plain | Token::Operator => "",
            };
            if class.is_empty() {
                out.push_str(&s);
            } else {
                out.push_str(&format!("<span class=\"{class}\">{s}</span>"));
            }
        }
        out.push('\n');
    }
    out
}

/// Addresses that can't run anything.
fn safe(url: &str) -> bool {
    let u = url.trim().to_ascii_lowercase();
    let scheme = u.split(['/', '?', '#']).next().unwrap_or("").split_once(':').map(|s| s.0);
    matches!(scheme, None | Some("http" | "https" | "mailto" | "tel")) || u.starts_with("data:image/") && !u.starts_with("data:image/svg")
}

/// A picture lying next to the document, as text that can go into the page.
fn embed(src: &str, base: Option<&Path>) -> Option<String> {
    let clean = src.split(['?', '#']).next()?;
    if clean.contains(':') || clean.starts_with(['/', '\\']) {
        return None;
    }
    let kind = match clean.rsplit('.').next()?.to_ascii_lowercase().as_str() {
        "png" => "png",
        "jpg" | "jpeg" => "jpeg",
        "gif" => "gif",
        "webp" => "webp",
        "bmp" => "bmp",
        "svg" => "svg+xml",
        _ => return None,
    };
    let path = base?.join(clean.replace("%20", " "));
    if std::fs::metadata(&path).ok()?.len() > 24 << 20 {
        return None;
    }
    Some(format!("data:image/{kind};base64,{}", base64(&std::fs::read(path).ok()?)))
}

pub fn base64(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { A[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
}

fn inline_html(spans: &[Span], base: Option<&Path>) -> String {
    let mut out = String::new();
    for s in spans {
        if s.stop {
            out.push_str("<br>\n");
            continue;
        }
        let mut t = match &s.image {
            Some(src) => match embed(src, base).or_else(|| safe(src).then(|| encode(src))) {
                Some(src) => format!("<img src=\"{src}\" alt=\"{}\">", encode(&s.text)),
                None => encode(&s.text),
            },
            None => encode(&s.text),
        };
        for (on, tag) in [(s.code, "code"), (s.italic, "em"), (s.bold, "strong"), (s.strike, "del")] {
            if on {
                t = format!("<{tag}>{t}</{tag}>");
            }
        }
        if let Some(l) = s.link.as_ref().filter(|l| safe(l)) {
            t = format!("<a href=\"{}\">{t}</a>", encode(l));
        }
        out.push_str(&t);
    }
    out
}

pub fn to_html(blocks: &[Block], base: Option<&Path>) -> String {
    let mut out = String::new();
    for b in blocks {
        match b {
            Block::Heading(n, s) => out.push_str(&format!("<h{n}>{}</h{n}>\n", inline_html(s, base))),
            Block::Para(s) => out.push_str(&format!("<p>{}</p>\n", inline_html(s, base))),
            Block::Code { lang, text } => out.push_str(&format!("<pre><code>{}</code></pre>\n", colours(text, lang, "").trim_end())),
            Block::Quote(b) => out.push_str(&format!("<blockquote>\n{}</blockquote>\n", to_html(b, base))),
            Block::List { start, items } => {
                let (tag, from) = match start {
                    Some(1) => ("ol", String::new()),
                    Some(n) => ("ol", format!(" start=\"{n}\"")),
                    None => ("ul", String::new()),
                };
                out.push_str(&format!("<{tag}{from}>\n"));
                for i in items {
                    let inner = match &i.blocks[..] {
                        [Block::Para(s)] => inline_html(s, base),
                        [Block::Para(s), rest @ ..] => format!("{}\n{}", inline_html(s, base), to_html(rest, base)),
                        b => to_html(b, base),
                    };
                    let (class, tick) = match i.done {
                        Some(true) => (" class=\"task\"", "<input type=\"checkbox\" checked disabled> "),
                        Some(false) => (" class=\"task\"", "<input type=\"checkbox\" disabled> "),
                        None => ("", ""),
                    };
                    out.push_str(&format!("<li{class}>{tick}{}</li>\n", inner.trim_end()));
                }
                out.push_str(&format!("</{tag}>\n"));
            }
            Block::Table { align, rows } => {
                out.push_str("<table>\n");
                for (i, r) in rows.iter().enumerate() {
                    let tag = if i == 0 { "th" } else { "td" };
                    out.push_str("<tr>");
                    for (c, a) in r.iter().zip(align.iter().chain(std::iter::repeat(&Align::Left))) {
                        let how = match a {
                            Align::Left => "",
                            Align::Center => " style=\"text-align:center\"",
                            Align::Right => " style=\"text-align:right\"",
                        };
                        out.push_str(&format!("<{tag}{how}>{}</{tag}>", inline_html(c, base)));
                    }
                    out.push_str("</tr>\n");
                }
                out.push_str("</table>\n");
            }
            Block::Rule => out.push_str("<hr>\n"),
            Block::Html(h) => out.push_str(&clean(h, base)),
        }
    }
    out
}

/// Web page code from someone else's document, with only harmless tags left in it.
fn clean(html: &str, base: Option<&Path>) -> String {
    const TAGS: &str = " p div br hr img h1 h2 h3 h4 h5 h6 table thead tbody tr td th ul ol li a center details summary blockquote pre code kbd sup sub b i em strong span del s dl dt dd picture ";
    const ATTRS: &str = " alt title width height align valign colspan rowspan open start ";
    let known = |n: &str| TAGS.contains(&format!(" {n} "));
    let mut out = String::new();
    let mut code = false;
    for p in parts(html) {
        match p {
            Part::Text(_) if code => code = false,
            Part::Text(t) => out.push_str(&t.replace('<', "&lt;")),
            Part::Close(n) => {
                let n = n.to_ascii_lowercase();
                if known(&n) {
                    out.push_str(&format!("</{n}>"));
                }
            }
            Part::Open(t) => {
                let n = t.name.to_ascii_lowercase();
                code = !t.empty && matches!(n.as_str(), "script" | "style");
                if !known(&n) {
                    continue;
                }
                out.push_str(&format!("<{n}"));
                for (k, v) in t.attrs() {
                    let k = k.to_ascii_lowercase();
                    let v = super::tags::decode(v);
                    let v = match k.as_str() {
                        "src" => embed(&v, base).or_else(|| safe(&v).then(|| v.into_owned())),
                        "href" => safe(&v).then(|| v.into_owned()),
                        k if ATTRS.contains(&format!(" {k} ")) => Some(v.into_owned()),
                        _ => None,
                    };
                    if let Some(v) = v {
                        out.push_str(&format!(" {k}=\"{}\"", encode(&v)));
                    }
                }
                out.push('>');
            }
        }
    }
    out.push('\n');
    out
}

fn inline_md(spans: &[Span], in_cell: bool) -> String {
    let mut out = String::new();
    for s in spans {
        if s.stop {
            out.push_str(if in_cell { "<br>" } else { "  \n" });
            continue;
        }
        if let Some(i) = &s.image {
            out.push_str(&format!("![{}]({i})", s.text.replace(['[', ']', '\n'], " ")));
            continue;
        }
        if s.code {
            let mark = if s.text.contains('`') { "``" } else { "`" };
            out.push_str(&format!("{mark}{}{mark}", s.text));
            continue;
        }
        let mut t = String::new();
        for c in s.text.chars() {
            if matches!(c, '*' | '_' | '`' | '[' | ']' | '<' | '\\') || c == '|' && in_cell {
                t.push('\\');
            }
            t.push(c);
        }
        // Marks only work right next to the text, so spaces go outside.
        let core = t.trim();
        if core.is_empty() {
            out.push_str(&t);
            continue;
        }
        let lead = &t[..t.len() - t.trim_start().len()];
        let tail = &t[t.trim_end().len()..];
        let mut m = core.to_string();
        for (on, mark) in [(s.italic, "*"), (s.bold, "**"), (s.strike, "~~")] {
            if on {
                m = format!("{mark}{m}{mark}");
            }
        }
        if let Some(l) = &s.link {
            m = format!("[{m}]({})", l.replace(' ', "%20"));
        }
        out.push_str(&format!("{lead}{m}{tail}"));
    }
    out
}

pub fn to_markdown(blocks: &[Block]) -> String {
    let mut out = String::new();
    for b in blocks {
        if !out.is_empty() {
            out.push('\n');
        }
        match b {
            Block::Heading(n, s) => out.push_str(&format!("{} {}\n", "#".repeat(*n as usize), inline_md(s, false).replace("  \n", " "))),
            Block::Para(s) => {
                let t = inline_md(s, false);
                // Text that would read as a list or heading has to say that it isn't one.
                let tricky = t.starts_with(['#', '>', '+', '-']) || t.split_once(['.', ')']).is_some_and(|(n, r)| !n.is_empty() && n.len() < 4 && n.bytes().all(|b| b.is_ascii_digit()) && r.starts_with(' '));
                out.push_str(&if tricky { format!("\\{t}\n") } else { format!("{t}\n") });
            }
            Block::Code { lang, text } => out.push_str(&format!("```{lang}\n{text}\n```\n")),
            Block::Quote(b) => {
                for l in to_markdown(b).lines() {
                    out.push_str(if l.is_empty() { ">" } else { "> " });
                    out.push_str(l);
                    out.push('\n');
                }
            }
            Block::List { start, items } => {
                for (i, item) in items.iter().enumerate() {
                    let mark = start.map_or("- ".into(), |s| format!("{}. ", s as u64 + i as u64));
                    let tick = item.done.map_or("", |d| if d { "[x] " } else { "[ ] " });
                    let pad = " ".repeat(mark.len());
                    let inner = item.blocks.iter().enumerate().fold(String::new(), |mut a, (i, b)| {
                        // A list right below the item's text needs no gap.
                        if i > 0 && !matches!(b, Block::List { .. }) {
                            a.push('\n');
                        }
                        a.push_str(&to_markdown(std::slice::from_ref(b)));
                        a
                    });
                    for (j, l) in inner.lines().enumerate() {
                        let lead = if j == 0 { format!("{mark}{tick}") } else if l.is_empty() { String::new() } else { pad.clone() };
                        out.push_str(&format!("{lead}{l}\n"));
                    }
                    if inner.is_empty() {
                        out.push_str(&format!("{mark}\n"));
                    }
                }
            }
            Block::Table { align, rows } => {
                for (i, r) in rows.iter().enumerate() {
                    let cells: Vec<String> = r.iter().map(|c| inline_md(c, true).replace('\n', " ")).collect();
                    out.push_str(&format!("| {} |\n", cells.join(" | ")));
                    if i == 0 {
                        let marks: Vec<&str> = align.iter().map(|a| match a {
                            Align::Left => "---",
                            Align::Center => ":---:",
                            Align::Right => "---:",
                        }).collect();
                        out.push_str(&format!("| {} |\n", marks.join(" | ")));
                    }
                }
            }
            Block::Rule => out.push_str("---\n"),
            Block::Html(h) => out.push_str(h),
        }
    }
    out
}

fn plain(spans: &[Span]) -> String {
    spans.iter().map(|s| if s.stop { "\n" } else { s.text.as_str() }).collect()
}

pub fn to_text(blocks: &[Block]) -> String {
    let mut out = String::new();
    for (i, b) in blocks.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        match b {
            Block::Heading(_, s) | Block::Para(s) => out.push_str(&(plain(s) + "\n")),
            Block::Code { text, .. } => out.push_str(&format!("{text}\n")),
            Block::Quote(b) => out.push_str(&to_text(b).lines().map(|l| format!("  {l}\n")).collect::<String>()),
            Block::List { start, items } => {
                for (i, item) in items.iter().enumerate() {
                    let mark = start.map_or("• ".into(), |s| format!("{}. ", s as u64 + i as u64));
                    let tick = item.done.map_or("", |d| if d { "[x] " } else { "[ ] " });
                    let inner = item.blocks.iter().map(|b| to_text(std::slice::from_ref(b))).collect::<String>();
                    for (j, l) in inner.lines().enumerate() {
                        out.push_str(&if j == 0 { format!("{mark}{tick}{l}\n") } else { format!("  {l}\n") });
                    }
                }
            }
            Block::Table { rows, .. } => rows.iter().for_each(|r| out.push_str(&(r.iter().map(|c| plain(c).replace('\n', " ")).collect::<Vec<_>>().join("\t") + "\n"))),
            Block::Rule => out.push_str("----------\n"),
            Block::Html(h) => out.push_str(&(to_text(&super::html::read(h)) + "\n")),
        }
    }
    out
}
