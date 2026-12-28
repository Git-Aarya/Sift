//! OneDrive via Microsoft Graph.
use crate::{gdrive::common::*, *};
struct Drive(Cloud);
pub fn open(a: &Account, s: &SecretStore) -> Result<Arc<dyn Provider>> {
    Ok(Arc::new(Drive(Cloud::new(a, s, GRAPH)?)))
}
const FIELDS: &str =
    "id,name,size,lastModifiedDateTime,folder,webUrl,shared,remoteItem,parentReference,createdBy";
fn path(id: &str) -> Result<String> {
    if id.is_empty() {
        return Ok("/me/drive/root".into());
    }
    if matches!(id, ":recent" | ":shared") {
        return Err(Error::Unsupported);
    }
    if let Some((drive, item)) = id.split_once('/') {
        Ok(format!("/drives/{}/items/{}", key(drive)?, key(item)?))
    } else {
        Ok(format!("/me/drive/items/{}", key(id)?))
    }
}
fn item(v: &Value) -> Result<Item> {
    let remote = v["remoteItem"].is_object();
    let v = if remote { &v["remoteItem"] } else { v };
    let id = required(v, "id")?;
    let id = if let Some(drive) = v["parentReference"]["driveId"].as_str() {
        format!("{drive}/{id}")
    } else {
        id.into()
    };
    Ok(Item {
        id,
        name: required(v, "name")?.into(),
        is_dir: v["folder"].is_object(),
        size: size(&v["size"]),
        modified: github::timestamp(&text(v, "lastModifiedDateTime")),
        web_url: text(v, "webUrl"),
        who: if remote {
            text(&v["createdBy"]["user"], "displayName")
        } else {
            String::new()
        },
        badge: if remote || !v["shared"].is_null() {
            Badge::Shared
        } else {
            Badge::None
        },
        ..Default::default()
    })
}
impl Drive {
    fn pages(&self, base: String, c: &Cancel, sink: Sink) -> Result<()> {
        self.0
            .pages(format!("{base}?$select={FIELDS}&$top=200"), false, c, |v| {
                sink(rows(v, "value")?.iter().map(item).collect::<Result<_>>()?);
                Ok(())
            })
    }
}
impl Provider for Drive {
    fn caps(&self) -> Caps {
        self.0.caps()
    }
    fn list(&self, id: &str, c: &Cancel, sink: Sink) -> Result<()> {
        self.pages(
            match id {
                ":recent" => "/me/drive/recent".into(),
                ":shared" => "/me/drive/sharedWithMe".into(),
                _ => format!("{}/children", path(id)?),
            },
            c,
            sink,
        )
    }
    fn search(&self, q: &str, c: &Cancel, sink: Sink) -> Result<()> {
        self.pages(
            format!(
                "/me/drive/root/search(q='{}')",
                encode(&q.replace('\'', "''"))
            ),
            c,
            sink,
        )
    }
    fn choices(&self, id: &str, c: &Cancel) -> Result<Vec<Choice>> {
        c.check()?;
        if !matches!(id, "" | ":recent" | ":shared") {
            return Ok(vec![]);
        }
        Ok(vec![
            choice("My files", "", id),
            choice("Recent", ":recent", id),
            choice("Shared with me", ":shared", id),
        ])
    }
    fn download(&self, i: &Item, dest: &Path, c: &Cancel, p: Progress) -> Result<()> {
        self.0
            .download(&format!("{}/content", path(&i.id)?), dest, c, p)
    }
    fn make_dir(&self, id: &str, name: &str, c: &Cancel) -> Result<Item> {
        self.0.writable()?;
        item(&self.0.send("POST",&format!("{}/children",path(id)?),Some(&json!({"name":name,"folder":{},"@microsoft.graph.conflictBehavior":"fail"})),c)?.json()?)
    }
    fn rename(&self, i: &Item, name: &str, c: &Cancel) -> Result<Item> {
        self.0.writable()?;
        item(
            &self
                .0
                .send("PATCH", &path(&key_id(i)?)?, Some(&json!({"name":name})), c)?
                .json()?,
        )
    }
    fn delete(&self, i: &Item, c: &Cancel) -> Result<()> {
        self.0.writable()?;
        self.0.send("DELETE", &path(&key_id(i)?)?, None, c)?;
        Ok(())
    }
    fn upload(&self, id: &str, source: &Path, c: &Cancel, p: Progress) -> Result<Item> {
        self.0.writable()?;
        let name = file_name(source)?;
        let target = format!("{}:/{}:", path(id)?, key(name)?);
        let len = source.metadata().map_err(http::io)?.len();
        if len <= 4 << 20 {
            let result = self.0.call(
                "PUT",
                &format!("{target}/content?@microsoft.graph.conflictBehavior=fail"),
                c,
                |r| {
                    r.header("Content-Type", "application/octet-stream")
                        .file(source, 0, len as u32)
                        .send(c, 1 << 20)
                },
            )?;
            let uploaded = item(&result.json()?)?;
            p(len, Some(len));
            return Ok(uploaded);
        }
        let session: Value = self
            .0
            .send(
                "POST",
                &format!("{target}/createUploadSession"),
                Some(&json!({"item":{"@microsoft.graph.conflictBehavior":"fail","name":name}})),
                c,
            )?
            .json()?;
        let url = required(&session, "uploadUrl")?;
        if !(url.starts_with("https://")
            || cfg!(test) && url.starts_with(&format!("{}/", self.0.base)))
        {
            return Err(unexpected());
        }
        let mut offset = 0;
        // The preauthenticated upload URL must not receive our Graph bearer token.
        while offset < len {
            let n = (len - offset).min(10 * 320 * 1024);
            let response = self
                .0
                .client
                .request("PUT", url)
                .header(
                    "Content-Range",
                    &format!("bytes {offset}-{}/{len}", offset + n - 1),
                )
                .file(source, offset, n as u32)
                .send(c, 1 << 20)?;
            offset += n;
            p(offset, Some(len));
            if response.status != 202 {
                return item(&response.json()?);
            }
        }
        Err(unexpected())
    }
}
fn key_id(i: &Item) -> Result<String> {
    if i.id.is_empty() {
        Err(unexpected())
    } else {
        Ok(i.id.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::tests::{ok, server};
    #[test]
    fn graph_pages_and_redirect() {
        let (dest, log) = server(vec![ok("file")]);
        let (base, h) = server(vec![
            ok(
                r#"{"@odata.nextLink":"$base/more","value":[{"name":"folder","id":"1","folder":{}}]}"#,
            ),
            ok(r#"{"value":[{"name":"x","id":"2"}]}"#),
            format!("302 Found\r\nLocation: {dest}/file\r\n\r\n"),
        ]);
        let drive = Drive(fixture(Service::OneDrive, base, false).0);
        let c = Cancel::new();
        let mut all = vec![];
        drive.list("", &c, &mut |v| all.extend(v)).unwrap();
        assert!(all[0].is_dir);
        assert_eq!(all.len(), 2);
        assert!(!drive.caps().upload);
        assert!(drive.delete(&all[1], &c).is_err());
        let tmp = std::env::temp_dir().join(secrets::id().unwrap());
        drive.download(&all[1], &tmp, &c, &mut |_, _| {}).unwrap();
        std::fs::remove_file(tmp).unwrap();
        assert!(!log.join().unwrap()[0]
            .to_lowercase()
            .contains("authorization"));
        assert!(h.join().unwrap()[1].contains("GET /more"))
    }
    #[test]
    fn cancel_between_pages() {
        let (base, _) = server(vec![ok(r#"{"value":[],"@odata.nextLink":"$base/more"}"#)]);
        let d = Drive(fixture(Service::OneDrive, base, false).0);
        let c = Cancel::new();
        assert_eq!(d.list("", &c, &mut |_| c.cancel()), Err(Error::Cancelled))
    }
    #[test]
    fn conflict_on_put() {
        let (base, h) = server(vec!["409 Conflict\r\n\r\n".into()]);
        let d = Drive(fixture(Service::OneDrive, base, true).0);
        let path = std::env::temp_dir().join(secrets::id().unwrap());
        std::fs::write(&path, b"abc").unwrap();
        assert!(d.upload("", &path, &Cancel::new(), &mut |_, _| {}).is_err());
        std::fs::remove_file(path).unwrap();
        assert!(h.join().unwrap()[0].contains("conflictBehavior=fail"))
    }
}
