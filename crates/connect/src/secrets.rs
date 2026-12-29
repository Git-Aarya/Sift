//! Sign-ins, encrypted with the Windows user's own key (DPAPI) before they touch the disk.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

/// Everything needed to act as an account. `Debug` must never print the contents.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]

pub struct Secret {
    /// Access token, personal access token or app password.
    #[serde(default)]
    pub access: String,
    #[serde(default)]
    pub refresh: String,
    /// When `access` stops working, in Unix seconds. 0 means it does not expire.
    #[serde(default)]
    pub expires_at: i64,
    /// Google desktop apps need one. It is empty for everything else.
    #[serde(default)]
    pub client_secret: String,
}

/// A folder of encrypted files, one per account id. Cheap to clone.
#[derive(Clone, Debug)]
pub struct SecretStore {
    dir: PathBuf,
}

enum WriteAs {
    Download,
    SignIn,
    Refresh,
}

impl SecretStore {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }
    fn path(&self, id: &str) -> Result<PathBuf> {
        if matches!(id, "" | "." | "..")
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(Error::Other("Invalid account.".into()));
        }
        Ok(self.dir.join(format!("account-{id}.bin")))
    }
    pub fn save(&self, id: &str, secret: &Secret) -> Result<()> {
        self.write(id, secret, WriteAs::SignIn)
    }
    pub(crate) fn refresh(&self, id: &str, secret: &Secret) -> Result<()> {
        self.write(id, secret, WriteAs::Refresh)
    }
    fn write(&self, id: &str, secret: &Secret, how: WriteAs) -> Result<()> {
        let path = self.path(id)?;
        let mut data = serde_json::to_vec(secret).map_err(|_| failed())?;
        let result = protect(&mut data, true);
        wipe(&mut data);
        let encrypted = result?;
        std::fs::create_dir_all(&self.dir).map_err(crate::http::io)?;
        write_atomic(&path, how, |f| {
            use std::io::Write;
            f.write_all(&encrypted)
                .and_then(|_| f.sync_all())
                .map_err(crate::http::io)
        })
    }
    pub fn load(&self, id: &str) -> Result<Secret> {
        let mut data = std::fs::read(self.path(id)?).map_err(|_| failed())?;
        let mut plain = protect(&mut data, false)?;
        let result = serde_json::from_slice(&plain).map_err(|_| failed());
        wipe(&mut plain);
        result
    }
    pub fn remove(&self, id: &str) -> Result<()> {
        match std::fs::remove_file(self.path(id)?) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            r => r.map_err(crate::http::io),
        }
    }
}
impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret([redacted])")
    }
}
pub(crate) fn wipe(bytes: &mut [u8]) {
    for b in bytes {
        unsafe { std::ptr::write_volatile(b, 0) }
    }
}
pub(crate) fn clear(s: &mut String) {
    unsafe { wipe(s.as_bytes_mut()) }
    s.clear()
}
fn failed() -> Error {
    Error::Auth("Could not access the saved sign-in.".into())
}
use windows::Win32::{
    Foundation::{LocalFree, HLOCAL},
    Security::Cryptography::*,
};
fn protect(data: &mut [u8], encrypt: bool) -> Result<Vec<u8>> {
    let mut entropy = *b"FileManager account v1";
    let entropy = CRYPT_INTEGER_BLOB {
        cbData: entropy.len() as u32,
        pbData: entropy.as_mut_ptr(),
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len().try_into().map_err(|_| failed())?,
        pbData: data.as_mut_ptr(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        if encrypt {
            CryptProtectData(
                &input,
                None,
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &input,
                None,
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        }
        .map_err(|_| failed())?;
        if out.pbData.is_null() {
            return Err(failed());
        }
        let bytes = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let result = bytes.to_vec();
        wipe(bytes);
        let _ = LocalFree(Some(HLOCAL(out.pbData.cast())));
        Ok(result)
    }
}
pub(crate) fn random<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0; N];
    unsafe {
        BCryptGenRandom(None, &mut out, BCRYPT_USE_SYSTEM_PREFERRED_RNG)
            .ok()
            .map_err(|_| failed())?
    }
    Ok(out)
}
pub(crate) fn id() -> Result<String> {
    Ok(format!("{:032x}", u128::from_le_bytes(random()?)))
}
pub(crate) fn atomic(
    dest: &std::path::Path,
    write: impl FnOnce(&mut std::fs::File) -> Result<()>,
) -> Result<()> {
    write_atomic(dest, WriteAs::Download, write)
}
/// Someone else may have taken the name while the download was on its way.
pub(crate) fn finish_download(tmp: &std::path::Path, dest: &std::path::Path) -> Result<()> {
    longpath::move_new(tmp, dest).map_err(|_| Error::Other("Couldn\u{2019}t save the file here.".into()))
}
fn write_atomic(
    dest: &std::path::Path,
    how: WriteAs,
    write: impl FnOnce(&mut std::fs::File) -> Result<()>,
) -> Result<()> {
    use crate::http::io;
    let tmp = dest.with_file_name(format!(".{}.part", id()?));
    let mut f = std::fs::File::create_new(&tmp).map_err(io)?;
    let result = write(&mut f);
    drop(f);
    let result = result.and_then(|_| match how {
        WriteAs::Download => finish_download(&tmp, dest),
        WriteAs::SignIn => std::fs::rename(&tmp, dest).map_err(io),
        WriteAs::Refresh => {
            // Don't bring back a sign-in another window has removed.
            use longpath::long;
            use windows::{core::PCWSTR, Win32::Storage::FileSystem::ReplaceFileW};
            unsafe { ReplaceFileW(&long(dest), &long(&tmp), PCWSTR::null(), Default::default(), None, None) }
                .map_err(|_| failed())
        }
    });
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}
impl Drop for Secret {
    fn drop(&mut self) {
        clear(&mut self.access);
        clear(&mut self.refresh);
        clear(&mut self.client_secret);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        let dir = std::env::temp_dir().join(id().unwrap());
        let s = SecretStore::new(dir.clone());
        for bad in ["", ".", "..", "a/b", "a\\b", "foo:bar", "a "] {
            assert!(s.remove(bad).is_err());
        }
        let mut secret = Secret::default();
        secret.access = "fictional-test-secret".into();
        assert!(!format!("{secret:?}").contains(&secret.access));
        s.save("a-1", &secret).unwrap();
        assert_eq!(s.load("a-1").unwrap(), secret);
        assert!(
            !String::from_utf8_lossy(&std::fs::read(s.path("a-1").unwrap()).unwrap())
                .contains(&secret.access)
        );
        secret.refresh = "new".into();
        s.save("a-1", &secret).unwrap();
        assert_eq!(s.load("a-1").unwrap(), secret);
        s.remove("a-1").unwrap();
        s.remove("a-1").unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
