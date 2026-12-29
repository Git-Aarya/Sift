//! Browser sign-in with PKCE and a single-use loopback callback.
use crate::{
    http::{encode, now, Client, Request},
    secrets::{clear, id, random, wipe},
    Account, AppId, Cancel, Error, Result, Secret, SecretStore, Service,
};
use serde::Deserialize;
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{Mutex, TryLockError},
    thread::sleep,
    time::{Duration, Instant},
};
use windows::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};

struct Config {
    auth: &'static str,
    token: &'static str,
    profile: &'static str,
    scope: &'static str,
    google: bool,
}
fn config(s: Service, write: bool) -> Result<Config> {
    let scope = match s {
        Service::GoogleDrive if !write => {
            "openid email https://www.googleapis.com/auth/drive.readonly"
        }
        Service::GoogleDrive => "openid email https://www.googleapis.com/auth/drive",
        Service::Gmail => "openid email https://www.googleapis.com/auth/gmail.readonly",
        Service::OneDrive if !write => "offline_access User.Read Files.Read",
        Service::OneDrive => "offline_access User.Read Files.ReadWrite",
        Service::Outlook => "offline_access User.Read Mail.Read",
        _ => return Err(Error::Unsupported),
    };
    Ok(if matches!(s, Service::GoogleDrive | Service::Gmail) {
        Config {
            auth: "https://accounts.google.com/o/oauth2/v2/auth",
            token: "https://oauth2.googleapis.com/token",
            profile: "https://openidconnect.googleapis.com/v1/userinfo",
            scope,
            google: true,
        }
    } else {
        Config {
            auth: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
            token: "https://login.microsoftonline.com/common/oauth2/v2.0/token",
            profile: "https://graph.microsoft.com/v1.0/me?$select=mail,userPrincipalName",
            scope,
            google: false,
        }
    })
}
fn auth() -> Error {
    Error::Auth("Could not sign in. Please try again.".into())
}
fn base64url(data: &[u8]) -> String {
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let mut word = [0; 4];
        word[1..=chunk.len()].copy_from_slice(chunk);
        for i in 0..=chunk.len() {
            out.push(alphabet[((u32::from_be_bytes(word) >> (18 - i * 6)) & 63) as usize] as char)
        }
    }
    out
}
fn challenge(verifier: &str) -> Result<String> {
    let mut digest = [0; 32];
    unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            None,
            verifier.as_bytes(),
            &mut digest,
        )
        .ok()
        .map_err(|_| auth())?
    }
    Ok(base64url(&digest))
}
fn form(pairs: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (k, v) in pairs {
        if !out.is_empty() {
            out.push('&')
        }
        out.push_str(k);
        out.push('=');
        let mut s = encode(v);
        out.push_str(&s);
        clear(&mut s)
    }
    out
}
pub(crate) fn decode(s: &str) -> Option<String> {
    let mut out = vec![];
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'%' => {
                let a = (bytes.next()? as char).to_digit(16)?;
                let b = (bytes.next()? as char).to_digit(16)?;
                (a * 16 + b) as u8
            }
            b'+' => b' ',
            _ => b,
        })
    }
    String::from_utf8(out).ok()
}
fn callback(line: &str, state: &str) -> Option<Result<String>> {
    let query = line.strip_prefix("GET /?")?.split_once(' ')?.0;
    let mut valid = false;
    let mut code = None;
    let mut denied = false;
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=')?;
        match k {
            "state" => {
                let value = decode(v)?;
                if valid
                    || value.len() != state.len()
                    || value
                        .bytes()
                        .zip(state.bytes())
                        .fold(0u8, |diff, (a, b)| diff | (a ^ b))
                        != 0
                {
                    return Some(Err(auth()));
                }
                valid = true
            }
            "code" => {
                if code.is_some() {
                    return None;
                }
                code = decode(v)
            }
            "error" => denied = true,
            _ => {}
        }
    }
    if !valid {
        return if code.is_some() || denied {
            Some(Err(auth()))
        } else {
            None
        };
    }
    if denied {
        return Some(Err(auth()));
    }
    Some(Ok(code.filter(|v| !v.is_empty())?))
}
fn listen(listener: TcpListener, state: &str, c: &Cancel) -> Result<String> {
    listener.set_nonblocking(true).map_err(|_| auth())?;
    let end = Instant::now() + Duration::from_secs(300);
    while Instant::now() < end {
        c.check()?;
        let mut stream = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                sleep(Duration::from_millis(30));
                continue;
            }
            Err(_) => return Err(auth()),
        };
        stream.set_nonblocking(false).map_err(|_| auth())?;
        let timeout = Some(Duration::from_millis(250));
        stream.set_read_timeout(timeout).map_err(|_| auth())?;
        stream.set_write_timeout(timeout).map_err(|_| auth())?;
        let mut buf = [0; 16384];
        let mut used = 0;
        while used < buf.len() && Instant::now() < end {
            c.check()?;
            match stream.read(&mut buf[used..]) {
                Ok(0) | Err(_) => break,
                Ok(n) => used += n,
            }
            if buf[..used].windows(4).any(|s| s == b"\r\n\r\n") {
                break;
            }
        }
        if !buf[..used].windows(4).any(|s| s == b"\r\n\r\n") {
            wipe(&mut buf[..used]);
            continue;
        }
        let result = std::str::from_utf8(&buf[..used])
            .ok()
            .and_then(|s| s.lines().next())
            .and_then(|s| callback(s, state));
        wipe(&mut buf[..used]);
        let page = match result {
            Some(Ok(_)) => "You\u{2019}re signed in, you can close this tab.",
            Some(Err(_)) => "Sign-in cancelled.",
            None => "Waiting for sign-in.",
        };
        let _=write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",page.len(),page);
        if let Some(r) = result {
            return r;
        }
    }
    Err(Error::Auth("Sign-in timed out.".into()))
}
#[derive(Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: u32,
    scope: Option<String>,
}
impl Drop for Tokens {
    fn drop(&mut self) {
        clear(&mut self.access_token);
        if let Some(s) = &mut self.refresh_token {
            clear(s)
        }
    }
}
fn exchange(client: &Client, url: &str, fields: &[(&str, &str)], c: &Cancel) -> Result<Tokens> {
    let mut r = client
        .request("POST", url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .bytes(form(fields).into_bytes())
        .send(c, 65536)?;
    let t = r.json::<Tokens>();
    wipe(&mut r.body);
    let t = t.map_err(|_| auth())?;
    if t.access_token.is_empty() {
        Err(auth())
    } else {
        Ok(t)
    }
}
/// What the page of the service is told about the account. Most browsers are signed in already, and
/// if it wasn't told anything, it would connect that account again when someone wants another one.
fn which(google: bool, who: &str) -> Vec<(&'static str, &str)> {
    let mut out = Vec::new();
    if google {
        // Only with both of these does Google always hand out something that lasts.
        out.push(("access_type", "offline"));
        out.push((
            "prompt",
            if who.is_empty() {
                "select_account consent"
            } else {
                "consent"
            },
        ));
    } else if who.is_empty() {
        out.push(("prompt", "select_account"));
    }
    if !who.is_empty() {
        out.push(("login_hint", who));
    }
    out
}
/// Signs in on the page of the service. `who` is the address to do it with, if it has to be a
/// certain one; otherwise the page asks.
pub fn sign_in(
    service: Service,
    app: &AppId,
    write: bool,
    who: &str,
    open_browser: &dyn Fn(&str),
    cancel: &Cancel,
) -> Result<(Account, Secret)> {
    cancel.check()?;
    let write = write && matches!(service, Service::GoogleDrive | Service::OneDrive);
    let cfg = config(service, write)?;
    let client_id = app.client_id.as_str();
    let client_secret = app.client_secret.as_str();
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|_| auth())?;
    let host = if cfg.google { "127.0.0.1" } else { "localhost" };
    let redirect = format!(
        "http://{host}:{}/",
        listener.local_addr().map_err(|_| auth())?.port()
    );
    let state = base64url(&random::<32>()?);
    let mut random_bytes = random::<32>()?;
    let mut verifier = base64url(&random_bytes);
    wipe(&mut random_bytes);
    let challenge = challenge(&verifier)?;
    let mut query = vec![
        ("response_type", "code"),
        ("client_id", client_id),
        ("scope", cfg.scope),
        ("redirect_uri", &redirect),
        ("state", &state),
        ("code_challenge_method", "S256"),
        ("code_challenge", &challenge),
    ];
    query.extend(which(cfg.google, who));
    open_browser(&format!("{}?{}", cfg.auth, form(&query)));
    let mut code = listen(listener, &state, cancel).inspect_err(|_| clear(&mut verifier))?;
    let client = Client::new();
    let mut fields = vec![
        ("grant_type", "authorization_code"),
        ("client_id", client_id),
        ("redirect_uri", &redirect),
        ("code", &code),
        ("code_verifier", &verifier),
    ];
    if cfg.google && !client_secret.is_empty() {
        fields.push(("client_secret", client_secret))
    }
    let tokens = exchange(&client, cfg.token, &fields, cancel);
    clear(&mut code);
    clear(&mut verifier);
    let mut t = tokens?;
    check_scope(cfg.scope, t.scope.as_deref().unwrap_or_default())?;
    let profile: serde_json::Value = bearer(client.request("GET", cfg.profile), &t.access_token)
        .send(cancel, 65536)?
        .json()?;
    let label = ["email", "mail", "userPrincipalName"]
        .iter()
        .filter_map(|k| profile[*k].as_str())
        .find(|v| !v.is_empty())
        .ok_or_else(auth)?;
    Ok((
        Account {
            write,
            id: id()?,
            service,
            label: label.into(),
            name: String::new(),
            client_id: client_id.into(),
            host: String::new(),
        },
        Secret {
            access: std::mem::take(&mut t.access_token),
            refresh: t.refresh_token.take().ok_or_else(auth)?,
            expires_at: now() + i64::from(t.expires_in),
            client_secret: if cfg.google {
                client_secret.into()
            } else {
                String::new()
            },
        },
    ))
}
pub(crate) fn bearer(req: Request, token: &str) -> Request {
    let mut s = format!("Bearer {token}");
    let r = req.header("Authorization", &s);
    clear(&mut s);
    r
}
pub struct TokenSource {
    account: Account,
    store: SecretStore,
    client: Client,
    url: String,
    state: Mutex<(u64, Secret)>,
}
impl TokenSource {
    #[cfg(test)]
    pub(crate) fn endpoint(&mut self, url: String) {
        self.url = url;
    }
    pub fn new(account: &Account, store: &SecretStore) -> Result<Self> {
        Ok(Self {
            account: account.clone(),
            store: store.clone(),
            client: Client::new(),
            url: if account.service == Service::GitHub {
                "https://github.com/login/oauth/access_token"
            } else {
                config(account.service, account.write)?.token
            }
            .into(),
            state: Mutex::new((0, store.load(&account.id)?)),
        })
    }
    fn token(&self, c: &Cancel, rejected: Option<u64>) -> Result<(u64, String)> {
        let mut guard = loop {
            c.check()?;
            match self.state.try_lock() {
                Ok(g) => break g,
                Err(TryLockError::WouldBlock) => sleep(Duration::from_millis(30)),
                Err(_) => return Err(auth()),
            }
        };
        let (version, s) = &mut *guard;
        if rejected == Some(*version)
            || s.access.is_empty()
            || (s.expires_at != 0 && s.expires_at <= now() + 60)
        {
            if s.refresh.is_empty() {
                return Err(auth());
            }
            let mut fields = vec![
                ("grant_type", "refresh_token"),
                ("refresh_token", s.refresh.as_str()),
                ("client_id", self.account.client_id.as_str()),
            ];
            if !s.client_secret.is_empty() {
                fields.push(("client_secret", &s.client_secret))
            }
            let mut t = exchange(&self.client, &self.url, &fields, c)?;
            if let Some(scope) = t
                .scope
                .as_ref()
                .filter(|_| self.account.service != Service::GitHub)
            {
                check_scope(
                    config(self.account.service, self.account.write)?.scope,
                    scope,
                )?
            }
            clear(&mut s.access);
            s.access = std::mem::take(&mut t.access_token);
            s.expires_at = now() + i64::from(t.expires_in);
            if let Some(v) = t.refresh_token.take().filter(|v| !v.is_empty()) {
                clear(&mut s.refresh);
                s.refresh = v
            }
            if let Err(e) = self.store.refresh(&self.account.id, s) {
                clear(&mut s.access);
                return Err(e);
            }
            *version += 1;
        }
        Ok((*version, s.access.clone()))
    }
    pub fn call<T>(&self, c: &Cancel, mut f: impl FnMut(&str) -> Result<T>) -> Result<T> {
        let (version, mut token) = self.token(c, None)?;
        let result = f(&token);
        clear(&mut token);
        if !matches!(result, Err(Error::Auth(_))) {
            return result;
        }
        let (_, mut token) = self.token(c, Some(version))?;
        let result = f(&token);
        clear(&mut token);
        result
    }
}

fn check_scope(expected: &str, actual: &str) -> Result<()> {
    for needed in expected
        .split_whitespace()
        .filter(|s| *s != "offline_access")
    {
        if !actual.split_whitespace().any(|s| {
            s == needed
                || needed == "email" && s == "https://www.googleapis.com/auth/userinfo.email"
        }) {
            return Err(Error::Denied(
                "Required permissions were not granted. Sign in again and allow access.".into(),
            ));
        }
    }
    Ok(())
}
pub fn revoke(account: &Account, store: &SecretStore, cancel: &Cancel) -> Result<()> {
    if matches!(account.service, Service::GoogleDrive | Service::Gmail) {
        let s = store.load(&account.id)?;
        let token = if s.refresh.is_empty() {
            &s.access
        } else {
            &s.refresh
        };
        Client::new()
            .request("POST", "https://oauth2.googleapis.com/revoke")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .bytes(form(&[("token", token)]).into_bytes())
            .send(cancel, 65536)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::tests::{ok, server};
    use std::net::TcpStream;
    #[test]
    fn pkce_and_permissions() {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk").unwrap(),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        assert!(check_scope(config(Service::GoogleDrive,false).unwrap().scope,"openid https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/drive.readonly").is_ok());
        assert!(check_scope(
            config(Service::OneDrive, true).unwrap().scope,
            "User.Read Files.Read"
        )
        .is_err());
        assert!(check_scope(
            config(Service::OneDrive, false).unwrap().scope,
            "User.Read Files.Read"
        )
        .is_ok());
    }
    #[test]
    fn the_page_asks_which_account() {
        let said = |google, who| form(&which(google, who));
        assert_eq!(
            said(true, ""),
            "access_type=offline&prompt=select_account%20consent"
        );
        assert_eq!(said(false, ""), "prompt=select_account");
        assert_eq!(
            said(true, "a+b@example.com"),
            "access_type=offline&prompt=consent&login_hint=a%2Bb%40example.com"
        );
        assert_eq!(said(false, "me@example.com"), "login_hint=me%40example.com");
    }
    #[test]
    fn unfinished_callback() {
        let l = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut s = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        write!(s, "GET /?code=a&state=right HTTP/1.1\r\nHost: localhost\r\n").unwrap();
        s.shutdown(std::net::Shutdown::Write).unwrap();
        let c = Cancel::new();
        let flag = c.clone();
        let task = std::thread::spawn(move || listen(l, "right", &flag));
        let mut page = String::new();
        s.read_to_string(&mut page).unwrap();
        c.cancel();
        assert!(matches!(task.join().unwrap(), Err(Error::Cancelled)));
    }
    #[test]
    fn single_callback() {
        for query in ["code=a&state=wrong", "code=a", "code=a%2Bb&state=right"] {
            let l = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let addr = l.local_addr().unwrap();
            let task = std::thread::spawn(move || listen(l, "right", &Cancel::new()));
            for path in ["/favicon.ico".to_owned(), format!("/?{query}")] {
                let mut s = TcpStream::connect(addr).unwrap();
                write!(s, "GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
                let mut page = String::new();
                s.read_to_string(&mut page).unwrap();
                assert!(!page.contains(query));
            }
            let result = task.join().unwrap();
            if query.ends_with("right") {
                assert_eq!(result.unwrap(), "a+b")
            } else {
                assert!(matches!(result, Err(Error::Auth(_))))
            }
            assert!(TcpStream::connect_timeout(&addr, Duration::from_millis(80)).is_err());
        }
    }
    #[test]
    fn rotate_and_retry() {
        let dir = std::env::temp_dir().join(id().unwrap());
        let store = SecretStore::new(dir.clone());
        let account = Account {
            id: id().unwrap(),
            service: Service::OneDrive,
            client_id: "test".into(),
            label: String::new(),
            name: String::new(),
            host: String::new(),
            write: false,
        };
        let mut s = Secret::default();
        s.refresh = "fixture".into();
        store.save(&account.id, &s).unwrap();
        let (url, h) = server(vec![
            ok(r#"{"access_token":"first","refresh_token":"rotated","expires_in":3600}"#),
            ok(r#"{"access_token":"second","expires_in":3600}"#),
        ]);
        let mut source = TokenSource::new(&account, &store).unwrap();
        source.url = url;
        let c = Cancel::new();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    source
                        .call(&c, |v| {
                            assert_eq!(v, "first");
                            Ok(())
                        })
                        .unwrap()
                });
            }
        });
        source
            .call(&c, |v| if v == "first" { Err(auth()) } else { Ok(()) })
            .unwrap();
        assert_eq!(source.token(&c, Some(1)).unwrap().1, "second");
        assert!(h.join().unwrap()[1].contains("refresh_token=rotated"));
        assert_eq!(store.load(&account.id).unwrap().refresh, "rotated");
        store.remove(&account.id).unwrap();
        // Another window signed out while this one still had a connection.
        let (url, _) = server(vec![ok(r#"{"access_token":"late","expires_in":3600}"#)]);
        source.url = url;
        let result = source.token(&c, Some(2));
        assert!(store.load(&account.id).is_err() && result.is_err());
        std::fs::remove_dir(dir).unwrap()
    }
}
