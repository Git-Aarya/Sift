//! The Recycle Bin, read straight from its folders so that opening it is instant.

use std::path::PathBuf;

use crate::{Error, Progress, Watcher};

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

use super::{outermost, parent, plain, real, safe_root, same, surrogate, volume};
use std::{
    collections::HashMap,
    ffi::OsString,
    fs,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::HSTRING,
    Win32::{
        Foundation::{CloseHandle, E_ABORT, HANDLE},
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
    // Very long ones are written down with `\\?\` in front.
    let path = plain(Path::new(&OsString::from_wide(&words[..end])));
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
/// The bin of a drive: where it is, and how much it takes.
#[derive(Clone)]
struct Bin {
    folder: PathBuf,
    limit: u64,
}
fn bin_of(root: &HSTRING) -> Result<Bin, Error> {
    if unsafe { GetDriveTypeW(root) } != 3 {
        return Err(unsupported());
    }
    let mut guid = [0u16; 128];
    unsafe { GetVolumeNameForVolumeMountPointW(root, &mut guid)? }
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
    if folder.is_dir() && !same(&real(&folder)?, &folder) {
        return Err(unsupported());
    }
    Ok(Bin { folder, limit })
}
/// The bins of the drives that came up, and which folder is on which of them.
#[derive(Default)]
struct Bins {
    roots: HashMap<PathBuf, HSTRING>,
    bins: HashMap<String, Result<Bin, Error>>,
}
impl Bins {
    fn of(&mut self, p: &Path) -> Result<Bin, Error> {
        let dir = parent(p);
        let root = match self.roots.get(dir) {
            Some(r) => r.clone(),
            None => {
                let r = volume(dir)?;
                self.roots.insert(dir.into(), r.clone());
                r
            }
        };
        self.bins.entry(root.to_string_lossy().to_lowercase()).or_insert_with(|| bin_of(&root)).clone()
    }
}
/// When something in a folder has a path as long as this, Windows doesn't move the folder to the bin
/// but goes through it and deletes everything for good.
const TOO_LONG: usize = 260;
/// Which bin something goes to, and how large it is.
fn check(p: &Path, bins: &mut Bins, w: &dyn Watcher) -> Result<(Bin, u64), Error> {
    safe_root(p)?;
    let bin = bins.of(p)?;
    if p.starts_with(bin.folder.parent().unwrap_or(&bin.folder)) {
        return Err(unsupported());
    }
    let len = |s: &std::ffi::OsStr| s.encode_wide().count();
    let mut stack = vec![(p.to_path_buf(), fs::symlink_metadata(p)?)];
    let mut total = 0u64;
    while let Some((path, m)) = stack.pop() {
        if m.is_dir() && !surrogate(&path, &m)? {
            if !w.go_on() {
                return Err(Error::Stopped);
            }
            let left = TOO_LONG.saturating_sub(len(path.as_os_str()) + 1);
            for child in fs::read_dir(&path)? {
                // The size comes with the listing, so there is no need to ask for each file again.
                let child = child?;
                if len(&child.file_name()) >= left {
                    return Err(unsupported());
                }
                let m = child.metadata()?;
                if m.is_dir() {
                    stack.push((child.path(), m))
                } else {
                    total = total.saturating_add(m.len())
                }
            }
        } else {
            total = total.saturating_add(m.len())
        }
        if total >= bin.limit {
            return Err(unsupported());
        }
    }
    Ok((bin, total))
}
/// What became of each item: where it was, where it is now, and whether that worked.
type Fates = Vec<(PathBuf, Option<PathBuf>, windows_core::HRESULT)>;
/// Who wants to know how far it is. Only there while [`recycle`] is running, which is also the only
/// time that Windows calls the [`Sink`].
struct Listener(*const (dyn Watcher + 'static));
unsafe impl Send for Listener {}
#[derive(Default)]
struct Told {
    fates: Mutex<Fates>,
    listener: Mutex<Option<Listener>>,
    /// How many were done before this, and how many there are.
    before: u64,
    total: u64,
}
impl Told {
    fn go_on(&self) -> bool {
        super::lock(&self.listener).as_ref().is_some_and(|l| unsafe { (*l.0).go_on() })
    }
}

#[windows_core::implement(IFileOperationProgressSink)]
struct Sink {
    told: Arc<Told>,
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
        // An error here also ends everything that would come after this.
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 || !self.told.go_on() {
            return Err(E_ABORT.into());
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
            let to = path_of(new_item);
            let mut fates = super::lock(&self.told.fates);
            fates.push((from, to, hr));
            let files = self.told.before + fates.len() as u64;
            let p = Progress { files, total_files: self.told.total.max(files), ..Default::default() };
            if let Some(l) = super::lock(&self.told.listener).as_ref() {
                // Often enough for a bar to move smoothly.
                if p.files % 8 == 0 {
                    unsafe { (*l.0).progress(p, &fates[fates.len() - 1].0) }
                }
            }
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
/// The names of files as Windows' shell wants them. Finding a folder takes it a while, and all the
/// files in there next to nothing.
struct Ids(Vec<*const Common::ITEMIDLIST>);
impl Drop for Ids {
    fn drop(&mut self) {
        for id in &self.0 {
            unsafe { ILFree(Some(*id)) }
        }
    }
}
impl Ids {
    /// Things that aren't there any more are left out.
    fn of(paths: &[PathBuf]) -> Ids {
        let mut ids = Ids(vec![]);
        for group in paths.chunk_by(|a, b| parent(a) == parent(b)) {
            unsafe {
                let folder = ILCreateFromPathW(&HSTRING::from(parent(&group[0]).as_os_str()));
                let inside = if folder.is_null() { None } else { SHBindToObject::<_, _, IShellFolder>(None, folder, None).ok() };
                for p in group {
                    let mut id = std::ptr::null_mut();
                    if let (Some(inside), Some(name)) = (&inside, p.file_name()) {
                        let mut child = std::ptr::null_mut();
                        if inside.ParseDisplayName(Default::default(), None, &HSTRING::from(name), None, &mut child, std::ptr::null_mut()).is_ok() {
                            id = ILCombine(Some(folder), Some(child));
                            ILFree(Some(child))
                        }
                    }
                    if id.is_null() {
                        id = ILCreateFromPathW(&HSTRING::from(p.as_os_str()))
                    }
                    if !id.is_null() {
                        ids.0.push(id)
                    }
                }
                if !folder.is_null() {
                    ILFree(Some(folder))
                }
            }
        }
        ids
    }
}
/// What became of something. `None` when Windows never got to it.
type Fate = Option<Result<Binned, Error>>;
/// Moves things to the bin in one go, so that a thousand files take no longer than they must. The
/// first one that Windows would rather delete for good ends that, and stays where it is.
fn recycle_some(paths: &[PathBuf], before: u64, w: &dyn Watcher) -> Result<Vec<(PathBuf, Fate)>, Error> {
    // Only for as long as this function runs: it is taken away again before that returns.
    let listener = Listener(unsafe { std::mem::transmute::<*const (dyn Watcher + '_), *const (dyn Watcher + 'static)>(w) });
    let told = Arc::new(Told { listener: Mutex::new(Some(listener)), before, total: before + paths.len() as u64, ..Default::default() });
    let asked = (|| unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
        op.SetOperationFlags(FOF_NO_UI | FOFX_RECYCLEONDELETE | FOF_NO_CONNECTED_ELEMENTS)?;
        let sink: IFileOperationProgressSink = Sink { told: told.clone() }.into();
        op.Advise(&sink)?;
        let ids = Ids::of(paths);
        op.DeleteItems(&SHCreateShellItemArrayFromIDLists(&ids.0)?)?;
        // What went wrong with each file is in `fates`.
        let _ = op.PerformOperations();
        windows::core::Result::Ok(())
    })();
    *super::lock(&told.listener) = None;
    asked?;
    let key = |p: &Path| p.to_string_lossy().to_lowercase();
    let mut fates: HashMap<String, _> = HashMap::new();
    let mut binned: HashMap<String, Binned> = HashMap::new();
    for (from, to, hr) in super::lock(&told.fates).drain(..) {
        // What is written in the bin counts: Windows may call something with a very long path by its
        // short names here.
        match to.and_then(|to| read(&counterpart(&to, "$R", "$I")?)) {
            Some(b) => drop(binned.insert(key(&b.original), b)),
            None => drop(fates.insert(key(&from), hr)),
        }
    }
    Ok(paths
        .iter()
        .map(|p| {
            let result = match (binned.remove(&key(p)), fates.remove(&key(p))) {
                (Some(b), _) => Some(Ok(b)),
                // This is how [`Sink`] says no.
                (None, Some(E_ABORT)) => Some(Err(if w.go_on() { Error::NoBin } else { Error::Stopped })),
                (None, Some(hr)) if hr.is_err() => Some(Err(windows::core::Error::from(hr).into())),
                // It is still there, so nothing happened to it.
                _ if fs::symlink_metadata(p).is_ok() => None,
                _ => Some(Err(Error::Other("It was deleted, but isn\u{2019}t in the Recycle Bin.".into()))),
            };
            (p.clone(), result)
        })
        .collect())
}
/// Moves everything to the bin that it takes.
fn recycle(paths: &[PathBuf], w: &dyn Watcher) -> Vec<(PathBuf, Result<Binned, Error>)> {
    let mut all = vec![];
    let mut rest = paths.to_vec();
    while !rest.is_empty() {
        let before = rest.len();
        let some = match recycle_some(&rest, all.len() as u64, w) {
            Ok(some) => some,
            Err(e) => {
                all.extend(rest.into_iter().map(|p| (p, Err(e.clone()))));
                break;
            }
        };
        rest = vec![];
        for (p, fate) in some {
            match fate {
                Some(r) => all.push((p, r)),
                None => rest.push(p),
            }
        }
        if rest.len() == before || !w.go_on() {
            let e = if w.go_on() { Error::Denied } else { Error::Stopped };
            all.extend(rest.drain(..).map(|p| (p, Err(e.clone()))));
        }
    }
    all
}
/// Moves files and folders to the Recycle Bin. Returns what is there now, and what isn't and why.
/// Nothing is ever deleted for good: what the bin can't take fails with [`Error::NoBin`]. What it
/// didn't get to because somebody stopped it is still where it was, which is no failure.
pub fn put(paths: &[PathBuf], w: &dyn Watcher) -> (Vec<Binned>, Vec<(PathBuf, Error)>) {
    let (mut done, mut failed, mut plan) = (vec![], vec![], vec![]);
    let mut sizes = HashMap::new();
    let mut bins = Bins::default();
    for p in outermost(paths) {
        let full = std::path::absolute(p).map(|p| plain(&p)).map_err(Error::from);
        match full.and_then(|full| check(&full, &mut bins, w).map(|c| (full, c))) {
            Ok((full, (bin, n))) => {
                let used = sizes.entry(bin.folder).or_insert(0u64);
                *used = used.saturating_add(n);
                if *used >= bin.limit {
                    failed.push((full, unsupported()));
                } else {
                    plan.push(full);
                }
            }
            Err(e) => failed.push((p.clone(), e)),
        }
    }
    if !plan.is_empty() && w.go_on() {
        let made = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() };
        let result = made.map_err(Error::from).map(|_| {
            let _apt = Apartment;
            recycle(&plan, w)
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
    }
    failed.retain(|f| f.1 != Error::Stopped);
    (done, failed)
}
/// The bins of this user, without any that lead somewhere else.
fn own_bins() -> Vec<PathBuf> {
    folders().into_iter().filter(|f| real(f).is_ok_and(|r| same(&r, f))).collect()
}
/// Makes sure that this is what is in the bin, and finds the file that says so.
fn validate(item: &Binned, bins: &[PathBuf]) -> Result<PathBuf, Error> {
    let p = &item.stored;
    if !bins.iter().any(|folder| same(folder, parent(p))) {
        return Err(Error::Denied);
    }
    let info = counterpart(p, "$R", "$I").ok_or(Error::Denied)?;
    if read(&info).as_ref() != Some(item) {
        return Err(Error::Denied);
    }
    Ok(info)
}
pub fn restore(items: &[Binned], w: &dyn Watcher) -> Vec<(Binned, Result<PathBuf, Error>)> {
    let bins = own_bins();
    let mut results = vec![];
    let mut told = Instant::now();
    for (i, item) in items.iter().enumerate() {
        if !w.go_on() {
            break;
        }
        let result = (|| {
            let info = validate(item, &bins)?;
            let target = super::free_name(&item.original);
            fs::create_dir_all(parent(&target))?;
            super::rename(&item.stored, &target, false)?;
            fs::remove_file(info)?;
            Ok(target)
        })();
        results.push((item.clone(), result));
        if told.elapsed() >= Duration::from_millis(50) {
            told = Instant::now();
            w.progress(Progress { files: i as u64 + 1, total_files: items.len() as u64, ..Default::default() }, &item.original)
        }
    }
    results
}
/// Deletes what is in the bin for good.
pub fn purge(items: &[Binned], w: &dyn Watcher) -> Vec<(Binned, Error)> {
    let bins = own_bins();
    let mut failed = vec![];
    let mut plan = vec![];
    for item in items {
        match validate(item, &bins) {
            Ok(info) => plan.push((item, info)),
            Err(e) => failed.push((item.clone(), e)),
        }
    }
    let stored: Vec<PathBuf> = plan.iter().map(|p| p.0.stored.clone()).collect();
    let report = super::erase(&stored, w);
    // Something in a folder that couldn't go speaks for the whole folder.
    let mut why: HashMap<PathBuf, Error> = HashMap::new();
    for (p, e) in report.failed {
        if let Some(item) = p.ancestors().find(|a| a.parent().is_some_and(|d| bins.iter().any(|b| same(b, d)))) {
            why.entry(item.into()).or_insert(e);
        }
    }
    let mut infos = vec![];
    for (item, info) in plan {
        if let Some(e) = why.remove(&item.stored) {
            failed.push((item.clone(), e))
        } else if matches!(fs::symlink_metadata(&item.stored), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
            infos.push(info)
        }
    }
    // The note about a file has to stay until the file is gone, or nobody would find it any more.
    thread::scope(|scope| {
        for some in infos.chunks(infos.len().div_ceil(8).max(64)) {
            scope.spawn(move || some.iter().for_each(|info| drop(fs::remove_file(info))));
        }
    });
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
