use super::{
    http::{encode, filename, mime},
    Offer,
};
use std::fmt::Write;

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
fn size(n: u64) -> String {
    if n < 1000 {
        return format!("{n} B");
    }
    let mut v = n as f64;
    for unit in ["KB", "MB", "GB", "TB"] {
        v /= 1000.;
        if v < 1000. || unit == "TB" {
            return format!("{v:.1} {unit}");
        }
    }
    String::new()
}
pub fn render(offer: &Offer, nonce: &str) -> String {
    let mut out = include_str!("page.html").replace("@nonce", nonce);
    let n = offer.files.len();
    if n > 1 {
        out.push_str(r#"<a class="button" href="all.zip" download>Download all</a>"#)
    }
    out.push_str("</header>");
    if offer.into.is_some() {
        out.push_str(&include_str!("upload.html").replace("@nonce", nonce))
    }
    if n != 0 {
        let _ = write!(out, "<h2>Shared with you <span>{n}</span></h2>");
    }
    for (i, path) in offer.files.iter().enumerate() {
        let meta = path.symlink_metadata().ok();
        let dir = meta.as_ref().is_some_and(|m| m.is_dir());
        let mut name = filename(path);
        let label = if dir {
            name.push_str(".zip");
            "Folder · ZIP".into()
        } else if let Some(m) = meta {
            let ext = path.extension().unwrap_or_default().to_string_lossy();
            format!(
                "{} · {}",
                if ext.is_empty() {
                    "File".into()
                } else {
                    escape(&ext.to_uppercase())
                },
                size(m.len())
            )
        } else {
            "Unavailable".into()
        };
        let url = format!("{i}/{}", encode(&name));
        let kind = mime(&name);
        out.push_str("<article>");
        if kind.starts_with("image/") {
            let _ = write!(
                out,
                r#"<a href="view/{url}" aria-label="Preview"><img loading="lazy" alt="" src="view/{url}"></a>"#
            );
        }
        let _ = write!(
            out,
            r#"<div><strong dir="auto">{}</strong><small>{label}</small></div>"#,
            escape(&name)
        );
        if kind.starts_with("video/") || kind.starts_with("audio/") {
            let _ = write!(out, r#"<a href="view/{url}">Play</a>"#);
        }
        let _ = write!(out, r#"<a href="f/{url}" download>Download</a></article>"#);
    }
    out.push_str("</main></body></html>");
    out
}
