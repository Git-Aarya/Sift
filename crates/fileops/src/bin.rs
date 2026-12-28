//! The Recycle Bin, read straight from its folders so that opening it is instant.

use std::path::PathBuf;

use crate::{Error, Watcher};

/// Something in the bin.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Binned {
    /// Where it was before.
    pub original: PathBuf,
    /// Where its contents are now: `X:\$Recycle.Bin\<user>\$Rxxxxxx.ext`.
    pub stored: PathBuf,
    /// FILETIME ticks, UTC.
    pub deleted: u64,
    /// As it was when deleted. For a folder, everything in it.
    pub size: u64,
    pub is_dir: bool,
}

use super::{parent, plain, real, safe_root, same, surrogate, volume};
use std::{
    collections::HashMap,
    ffi::OsString,
    fs,
    os::windows::ffi::OsStringExt,
    path::Path,
    sync::{Arc, Mutex},
};
use windows::{
    core::HSTRING,
    Win32::{
        Foundation::{CloseHandle, HANDLE},
        Security::*,
        Storage::FileSystem::*,
        System::{
            Com::*,
            Registry::*,
            Threading::{GetCurrentProcess, OpenProcessToken},
        },
        UI::Shell::*,
    },
};
fn unsupported() -> Error {
    Error::NoBin
}
fn sid() -> Result<String, Error> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let mut data = [0usize; 128];
        let mut used = 0;
        let result = GetTokenInformation(
            token,
            TokenUser,
            Some(data.as_mut_ptr().cast()),
            size_of_val(&data) as u32,
            &mut used,
        );
        let _ = CloseHandle(token);
        result?;
        let sid = (*(data.as_ptr().cast::<TOKEN_USER>())).User.Sid;
        let authority = (*GetSidIdentifierAuthority(sid))
            .Value
            .into_iter()
            .fold(0u64, |v, n| v * 256 + n as u64);
        let mut s = format!("S-1-{authority}");
        for i in 0..*GetSidSubAuthorityCount(sid) {
            s.push_str(&format!("-{}", *GetSidSubAuthority(sid, i as u32)))
        }
        Ok(s)
    }
}
fn folders() -> Vec<PathBuf> {
    let Ok(user) = sid() else { return vec![] };
    let drives = unsafe { GetLogicalDrives() };
    (0..26)
        .filter(|i| drives & (1 << i) != 0)
        .filter_map(|i| {
            let root = format!("{}:\\", (b'A' + i) as char);
            if !matches!(unsafe { GetDriveTypeW(&HSTRING::from(&root)) }, 2 | 3) {
                return None;
            }
            Some(PathBuf::from(root).join("$Recycle.Bin").join(&user))
        })
        .collect()
}
fn counterpart(path: &Path, from: &str, to: &str) -> Option<PathBuf> {
    let s = path.file_name()?.to_str()?.strip_prefix(from)?;
    if s.is_empty() {
        return None;
    }
    Some(path.with_file_name(format!("{to}{s}")))
}
fn parse(data: &[u8]) -> Option<(PathBuf, u64, u64)> {
    let at = |i: usize| Some(u64::from_le_bytes(data.get(i..i + 8)?.try_into().ok()?));
    let (start, n) = match at(0)? {
        1 => (24, 260),
        2 => (
            28,
            u32::from_le_bytes(data.get(24..28)?.try_into().ok()?) as usize,
        ),
        _ => return None,
    };
    if !(2..=32768).contains(&n) {
        return None;
    }
    let words: Vec<_> = data
        .get(start..start + 2 * n)?
        .chunks_exact(2)
        .map(|v| u16::from_le_bytes([v[0], v[1]]))
        .collect();
    let end = words.iter().position(|v| *v == 0)?;
    if start == 28 && end + 1 != n {
        return None;
    }
    let path = PathBuf::from(OsString::from_wide(&words[..end]));
    if !path.is_absolute()
        || path.file_name().is_none()
        || path
            .components()
            .any(|v| matches!(v, std::path::Component::ParentDir))
    {
        return None;
    }
    Some((path, at(8)?, at(16)?))
}
fn read(info: &Path) -> Option<Binned> {
    let stored = counterpart(info, "$I", "$R")?;
    let meta = fs::symlink_metadata(info).ok()?;
    if !meta.is_file() || meta.len() > 65564 || surrogate(info, &meta).ok()? {
        return None;
    }
    let (original, size, deleted) = parse(&fs::read(info).ok()?)?;
    let is_dir = fs::symlink_metadata(&stored).ok()?.is_dir();
    Some(Binned {
        original,
        stored,
        deleted,
        size,
        is_dir,
    })
}
fn entries(dir: &Path) -> Vec<Binned> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| read(&e.path()))
        .collect()
}
pub fn list() -> Vec<Binned> {
    folders().iter().flat_map(|p| entries(p)).collect()
}
fn setting(path: &str, key: &str) -> Option<u32> {
    let mut value = 0u32;
    let mut size = 4;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(path),
            &HSTRING::from(key),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
        .ok()
        .ok()?
    }
    Some(value)
}
fn check(p: &Path) -> Result<(PathBuf, u64, u64), Error> {
    safe_root(p)?;
    let root = volume(p)?;
    if unsafe { GetDriveTypeW(&root) } != 3 {
        return Err(unsupported());
    }
    let mut guid = [0u16; 128];
    unsafe { GetVolumeNameForVolumeMountPointW(&root, &mut guid)? }
    let text = String::from_utf16_lossy(&guid);
    let guid = text
        .split_once('{')
        .and_then(|v| v.1.split_once('}'))
        .ok_or_else(unsupported)?
        .0;
    let key =
        format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{{{guid}}}");
    if setting(&key, "NukeOnDelete").unwrap_or(0) != 0
        || setting(
            r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer",
            "NoRecycleFiles",
        )
        .unwrap_or(0)
            != 0
    {
        return Err(unsupported());
    }
    let limit = setting(&key, "MaxCapacity").map_or(128u64 << 20, |v| (v as u64) << 20);
    let root = plain(Path::new(&root.to_os_string()));
    let folder = root.join("$Recycle.Bin").join(sid()?);
    // Windows makes the folder when the first thing is deleted from a drive.
    if folder.is_dir() && !same(&real(&folder)?, &folder)
        || p.starts_with(root.join("$Recycle.Bin"))
    {
        return Err(unsupported());
    }
    let mut stack = vec![(p.to_path_buf(), fs::symlink_metadata(p)?)];
    let mut total = 0u64;
    while let Some((path, m)) = stack.pop() {
        if m.is_dir() && !surrogate(&path, &m)? {
            for child in fs::read_dir(&path)? {
                // The size comes with the listing, so there is no need to ask for each file again.
                let child = child?;
                stack.push((child.path(), child.metadata()?))
            }
        } else {
            total = total.saturating_add(m.len())
        }
        if total >= limit {
            return Err(unsupported());
        }
    }
    Ok((folder, total, limit))
}
/// What became of each item: where it was, where it is now, and whether that worked.
type Fates = Arc<Mutex<Vec<(PathBuf, Option<PathBuf>, windows_core::HRESULT)>>>;

#[windows_core::implement(IFileOperationProgressSink)]
struct Sink {
    fates: Fates,
}
fn path_of(item: windows_core::Ref<IShellItem>) -> Option<PathBuf> {
    let p = unsafe { item.as_ref()?.GetDisplayName(SIGDN_FILESYSPATH) }.ok()?;
    let path = PathBuf::from(OsString::from_wide(unsafe { p.as_wide() }));
    unsafe { CoTaskMemFree(Some(p.0.cast())) }
    Some(path)
}
#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn StartOperations(&self) -> windows_core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _hrresult: windows_core::HRESULT) -> windows_core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(
        &self,
        _dwflags: u32,
        _psiitem: windows_core::Ref<IShellItem>,
        _psznewname: &windows_core::PCWSTR,
    ) -> windows_core::Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _dwflags: u32,
        _psiitem: windows_core::Ref<IShellItem>,
        _psznewname: &windows_core::PCWSTR,
        _hrrename: windows_core::HRESULT,
        _psinewlycreated: windows_core::Ref<IShellItem>,
    ) -> windows_core::Result<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _dwflags: u32,
        _psiitem: windows_core::Ref<IShellItem>,
        _psidestinationfolder: windows_core::Ref<IShellItem>,
        _psznewname: &windows_core::PCWSTR,
    ) -> windows_core::Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _dwflags: u32,
        _psiitem: windows_core::Ref<IShellItem>,
        _psidestinationfolder: windows_core::Ref<IShellItem>,
        _psznewname: &windows_core::PCWSTR,
        _hrmove: windows_core::HRESULT,
        _psinewlycreated: windows_core::Ref<IShellItem>,
    ) -> windows_core::Result<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _dwflags: u32,
        _psiitem: windows_core::Ref<IShellItem>,
        _psidestinationfolder: windows_core::Ref<IShellItem>,
        _psznewname: &windows_core::PCWSTR,
    ) -> windows_core::Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _dwflags: u32,
        _psiitem: windows_core::Ref<IShellItem>,
        _psidestinationfolder: windows_core::Ref<IShellItem>,
        _psznewname: &windows_core::PCWSTR,
        _hrcopy: windows_core::HRESULT,
        _psinewlycreated: windows_core::Ref<IShellItem>,
    ) -> windows_core::Result<()> {
        Ok(())
    }
    fn PreDeleteItem(
        &self,
        flags: u32,
        _item: windows_core::Ref<IShellItem>,
    ) -> windows_core::Result<()> {
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
            return Err(windows::Win32::Foundation::E_ABORT.into());
        }
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _flags: u32,
        item: windows_core::Ref<IShellItem>,
        hr: windows_core::HRESULT,
        new_item: windows_core::Ref<IShellItem>,
    ) -> windows_core::Result<()> {
        if let Some(from) = path_of(item) {
            super::lock(&self.fates).push((from, path_of(new_item), hr));
        }
        Ok(())
    }
    fn PreNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: windows_core::Ref<IShellItem>,
        _psznewname: &windows_core::PCWSTR,
    ) -> windows_core::Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: windows_core::Ref<IShellItem>,
        _psznewname: &windows_core::PCWSTR,
        _psztemplatename: &windows_core::PCWSTR,
        _dwfileattributes: u32,
        _hrnew: windows_core::HRESULT,
        _psinewitem: windows_core::Ref<IShellItem>,
    ) -> windows_core::Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _iworktotal: u32, _iworksofar: u32) -> windows_core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows_core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows_core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows_core::Result<()> {
        Ok(())
    }
}
struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}
/// Moves things to the bin in one go, so that a thousand files take no longer than they must.
fn recycle(paths: &[PathBuf]) -> Result<Vec<(PathBuf, Result<Binned, Error>)>, Error> {
    let fates = Fates::default();
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
        op.SetOperationFlags(FOF_NO_UI | FOFX_RECYCLEONDELETE)?;
        let sink: IFileOperationProgressSink = Sink { fates: fates.clone() }.into();
        for p in paths {
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(p.as_os_str()), None)?;
            op.DeleteItem(&item, &sink)?;
        }
        // What went wrong with each file is in `fates`.
        let _ = op.PerformOperations();
    }
    let fates = std::mem::take(&mut *super::lock(&fates));
    Ok(paths
        .iter()
        .map(|p| {
            let fate = fates.iter().find(|f| same(&f.0, p));
            let binned = fate
                .and_then(|f| counterpart(f.1.as_ref()?, "$R", "$I"))
                .and_then(|info| read(&info));
            let result = match (binned, fate) {
                (Some(b), _) => Ok(b),
                (None, Some((_, _, hr))) if hr.is_err() => Err(windows::core::Error::from(*hr).into()),
                // It is still there, so nothing happened to it.
                _ if fs::symlink_metadata(p).is_ok() => Err(Error::Denied),
                _ => Err(Error::Other("It was deleted, but isn't in the Recycle Bin.".into())),
            };
            (p.clone(), result)
        })
        .collect())
}
/// Moves files and folders to the Recycle Bin. Returns what is there now, and what isn't and why.
/// Nothing is ever deleted for good: what the bin can't take fails with [`Error::NoBin`].
pub fn put(paths: &[PathBuf]) -> (Vec<Binned>, Vec<(PathBuf, Error)>) {
    let (mut done, mut failed, mut plan) = (vec![], vec![], vec![]);
    let mut sizes = HashMap::new();
    for p in paths {
        let full = std::path::absolute(p).map(|p| plain(&p)).map_err(Error::from);
        match full.and_then(|full| check(&full).map(|c| (full, c))) {
            Ok((full, (dir, n, limit))) => {
                let used = sizes.entry(dir).or_insert(0u64);
                *used = used.saturating_add(n);
                if *used >= limit {
                    failed.push((full, unsupported()));
                } else {
                    plan.push(full);
                }
            }
            Err(e) => failed.push((p.clone(), e)),
        }
    }
    if plan.is_empty() {
        return (done, failed);
    }
    let made = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() };
    let result = made.map_err(Error::from).and_then(|_| {
        let _apt = Apartment;
        recycle(&plan)
    });
    match result {
        Ok(all) => {
            for (p, r) in all {
                match r {
                    Ok(b) => done.push(b),
                    Err(e) => failed.push((p, e)),
                }
            }
        }
        Err(e) => failed.extend(plan.into_iter().map(|p| (p, e.clone()))),
    }
    (done, failed)
}
fn validate(item: &Binned) -> Result<PathBuf, Error> {
    let p = &item.stored;
    if !folders().iter().any(|folder| same(folder, parent(p)))
        || !same(&real(parent(p))?, parent(p))
    {
        return Err(Error::Denied);
    }
    let info = counterpart(p, "$R", "$I").ok_or(Error::Denied)?;
    if read(&info).as_ref() != Some(item) {
        return Err(Error::Denied);
    }
    Ok(info)
}
pub fn restore(items: &[Binned], w: &dyn Watcher) -> Vec<(Binned, Result<PathBuf, Error>)> {
    let mut results = vec![];
    for item in items {
        if !w.go_on() {
            break;
        }
        let result = (|| {
            let info = validate(item)?;
            let target = super::free_name(&item.original);
            fs::create_dir_all(parent(&target))?;
            super::rename(&item.stored, &target, false)?;
            fs::remove_file(info)?;
            Ok(target)
        })();
        results.push((item.clone(), result))
    }
    results
}
pub fn purge(items: &[Binned], w: &dyn Watcher) -> Vec<(Binned, Error)> {
    let mut failed = vec![];
    for item in items {
        if !w.go_on() {
            break;
        }
        let r = (|| {
            let info = validate(item)?;
            let report = super::erase(std::slice::from_ref(&item.stored), w);
            if let Some((_, e)) = report.failed.into_iter().next() {
                return Err(e);
            }
            if report.stopped {
                return Err(Error::Denied);
            }
            fs::remove_file(info)?;
            Ok(())
        })();
        if let Err(e) = r {
            failed.push((item.clone(), e))
        }
    }
    failed
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn versions() {
        for v in [1u64, 2] {
            let mut bytes = v.to_le_bytes().to_vec();
            bytes.extend(4u64.to_le_bytes());
            bytes.extend(5u64.to_le_bytes());
            let path = r"C:\temporary\文.txt";
            let mut name: Vec<_> = path.encode_utf16().chain([0]).collect();
            if v == 2 {
                bytes.extend((name.len() as u32).to_le_bytes())
            } else {
                name.resize(260, 0)
            }
            for b in name {
                bytes.extend(b.to_le_bytes())
            }
            let (actual, size, deleted) = parse(&bytes).unwrap();
            assert_eq!(actual, PathBuf::from(path));
            assert_eq!((size, deleted), (4, 5));
            for n in 0..bytes.len() {
                assert!(parse(&bytes[..n]).is_none())
            }
        }
        assert!(parse(&[0xff; 100]).is_none())
    }
}
