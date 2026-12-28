//! File and reference attachments in Outlook.
use crate::{gdrive::common::*, *};
struct Outlook(Cloud);
pub fn open(a: &Account, s: &SecretStore) -> Result<Arc<dyn Provider>> {
    Ok(Arc::new(Outlook(Cloud::new(a, s, GRAPH)?)))
}
fn attachments(v: &Value) -> Result<Vec<Item>> {
    let mut items = vec![];
    for m in rows(v, "value")? {
        if m["hasAttachments"] == false {
            continue;
        }
        let from = &m["from"]["emailAddress"];
        let mut who = text(from, "name");
        if who.is_empty() {
            who = text(from, "address")
        }
        let note = text(m, "subject");
        let modified = github::timestamp(&text(m, "receivedDateTime"));
        for part in rows(m, "attachments")? {
            let kind = text(part, "@odata.type");
            if part["isInline"] == true || kind.ends_with("itemAttachment") {
                continue;
            }
            let reference = kind.ends_with("referenceAttachment");
            let id = format!(
                "{}/{}/{}",
                if reference { "link" } else { "file" },
                key(required(m, "id")?)?,
                key(required(part, "id")?)?
            );
            let web_url = if reference {
                part["sourceUrl"]
                    .as_str()
                    .unwrap_or_else(|| m["webLink"].as_str().unwrap_or_default())
                    .to_owned()
            } else {
                text(m, "webLink")
            };
            items.push(Item {
                id,
                name: required(part, "name")?.into(),
                size: size(&part["size"]),
                note: note.clone(),
                who: who.clone(),
                modified,
                web_url,
                badge: if reference {
                    Badge::Shared
                } else {
                    Badge::None
                },
                ..Default::default()
            })
        }
    }
    items.sort_by_key(|v| std::cmp::Reverse(v.modified));
    Ok(items)
}
impl Outlook {
    fn messages(&self, path: &str, query: &str, c: &Cancel, sink: Sink) -> Result<()> {
        self.0.pages(format!("{path}?{query}&$top=50&$select=id,from,subject,receivedDateTime,hasAttachments,webLink&$expand=attachments($select=id,name,size,contentType,isInline)"),false,c,|v|{sink(attachments(v)?);Ok(())})
    }
}
impl Provider for Outlook {
    fn caps(&self) -> Caps {
        Caps {
            search: true,
            ..Default::default()
        }
    }
    fn list(&self, id: &str, c: &Cancel, sink: Sink) -> Result<()> {
        let path = if id.is_empty() {
            "/me/messages".into()
        } else {
            format!("/me/mailFolders/{}/messages", key(id)?)
        };
        self.messages(&path,"$filter=receivedDateTime%20ge%200001-01-01T00:00:00Z%20and%20hasAttachments%20eq%20true&$orderby=receivedDateTime%20desc",c,sink)
    }
    fn search(&self, q: &str, c: &Cancel, sink: Sink) -> Result<()> {
        self.messages(
            "/me/messages",
            &format!(
                "$search={}",
                encode(&format!(
                    "\"{}\"",
                    q.replace('\\', "\\\\").replace('"', "\\\"")
                ))
            ),
            c,
            sink,
        )
    }
    fn choices(&self, id: &str, c: &Cancel) -> Result<Vec<Choice>> {
        let mut result = vec![
            choice("All mail", "", id),
            choice("Inbox", "inbox", id),
            choice("Sent Items", "sentitems", id),
        ];
        self.0.pages(
            "/me/mailFolders?$select=id,displayName&$top=100".into(),
            false,
            c,
            |v| {
                for entry in rows(v, "value")? {
                    let name = required(entry, "displayName")?;
                    if !matches!(name.to_ascii_lowercase().as_str(), "inbox" | "sent items") {
                        result.push(choice(name, required(entry, "id")?, id))
                    }
                }
                Ok(())
            },
        )?;
        result[3..].sort_by_key(|v| v.label.to_lowercase());
        Ok(result)
    }
    fn download(&self, i: &Item, dest: &Path, c: &Cancel, p: Progress) -> Result<()> {
        let (m, a) =
            i.id.strip_prefix("file/")
                .ok_or(Error::Unsupported)?
                .split_once('/')
                .ok_or_else(unexpected)?;
        let m = oauth::decode(m).ok_or_else(unexpected)?;
        let a = oauth::decode(a).ok_or_else(unexpected)?;
        self.0.download(
            &format!("/me/messages/{}/attachments/{}/$value", key(&m)?, key(&a)?),
            dest,
            c,
            p,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::tests::{ok, server};
    #[test]
    fn search() {
        let (base, h) = server(vec![ok(
            r##"{"value":[{"id":"m","subject":"α","webLink":"link","attachments":[{"id":"one","name":"x","isInline":true},{"id":"two","name":"y","@odata.type":"#microsoft.graph.itemAttachment"},{"id":"three","name":"z","@odata.type":"#microsoft.graph.referenceAttachment"},{"id":"four","name":"z"}]}]}"##,
        )]);
        let mail = Outlook(fixture(Service::Outlook, base, false).0);
        let mut items = vec![];
        let c = Cancel::new();
        mail.search("sample", &c, &mut |v| items = v).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].web_url, "link");
        assert_eq!(items[1].note, "α");
        assert_ne!(items[0].id, items[1].id);
        assert_eq!(
            mail.download(&items[0], Path::new("unused"), &c, &mut |_, _| {}),
            Err(Error::Unsupported)
        );
        let log = h.join().unwrap();
        assert!(log[0].contains("$search="));
        assert!(!log[0].contains("$filter") && !log[0].contains("$orderby"))
    }
}
