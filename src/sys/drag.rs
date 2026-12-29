//! Dragging files to and from other programs.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use gfx::Bitmap;
use windows::core::{Ref, Result, BOOL, HRESULT};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::SystemServices::*;
use windows::Win32::UI::Shell::*;
use windows_core::implement;

use super::data::{self, Data};

/// What would happen on letting go.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Effect {
    #[default]
    None,
    Copy,
    Move,
    Link,
}

impl Effect {
    fn raw(self) -> DROPEFFECT {
        match self {
            Effect::None => DROPEFFECT_NONE,
            Effect::Copy => DROPEFFECT_COPY,
            Effect::Move => DROPEFFECT_MOVE,
            Effect::Link => DROPEFFECT_LINK,
        }
    }
}

/// The keys and buttons that are held during a drag.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Held {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub right: bool,
    /// What the program allows that the files come from, in Windows' numbers. We allow everything.
    pub may: Option<u32>,
}

impl Held {
    pub fn allows(self, effect: Effect) -> bool {
        self.may.is_none_or(|m| m & effect.raw().0 != 0)
    }
    fn from(m: MODIFIERKEYS_FLAGS, may: DROPEFFECT) -> Self {
        // Alt has no name of its own here.
        Self { ctrl: m.0 & MK_CONTROL.0 != 0, shift: m.0 & MK_SHIFT.0 != 0, alt: m.0 & 0x20 != 0, right: m.0 & MK_RBUTTON.0 != 0, may: Some(may.0) }
    }
}

// Giving files away

/// Kept data: whatever the drag image helper stores here has to come back out of it.
enum Kept {
    Bytes(Vec<u8>),
    Stream(IStream),
}

#[implement(IDataObject)]
struct Files {
    drop: Rc<RefCell<Vec<u8>>>,
    kept: RefCell<Vec<(FORMATETC, Kept)>>,
}

impl Files_Impl {
    fn index(&self, f: &FORMATETC) -> Option<usize> {
        self.kept.borrow().iter().position(|(k, v)| k.cfFormat == f.cfFormat && k.lindex == f.lindex && f.tymed & tymed(v) != 0)
    }
}
fn tymed(k: &Kept) -> u32 {
    match k {
        Kept::Bytes(_) => TYMED_HGLOBAL.0 as u32,
        Kept::Stream(_) => TYMED_ISTREAM.0 as u32,
    }
}
unsafe fn medium(b: &[u8]) -> Result<STGMEDIUM> {
    Ok(STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: data::global(b)? }, pUnkForRelease: Default::default() })
}

impl IDataObject_Impl for Files_Impl {
    fn GetData(&self, f: *const FORMATETC) -> Result<STGMEDIUM> {
        unsafe {
            let f = &*f;
            if f.cfFormat == CF_HDROP.0 && f.tymed & TYMED_HGLOBAL.0 as u32 != 0 {
                return medium(&self.drop.borrow());
            }
            let i = self.index(f).ok_or(DV_E_FORMATETC)?;
            match &self.kept.borrow()[i].1 {
                Kept::Bytes(b) => medium(b),
                Kept::Stream(s) => Ok(STGMEDIUM { tymed: TYMED_ISTREAM.0 as u32, u: STGMEDIUM_0 { pstm: std::mem::ManuallyDrop::new(Some(s.clone())) }, pUnkForRelease: Default::default() }),
            }
        }
    }
    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn QueryGetData(&self, f: *const FORMATETC) -> HRESULT {
        let f = unsafe { &*f };
        if (f.cfFormat == CF_HDROP.0 && f.tymed & TYMED_HGLOBAL.0 as u32 != 0) || self.index(f).is_some() {
            S_OK
        } else {
            DV_E_FORMATETC
        }
    }
    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        unsafe {
            if !out.is_null() {
                (*out).ptd = std::ptr::null_mut();
            }
        }
        DATA_S_SAMEFORMATETC
    }
    fn SetData(&self, f: *const FORMATETC, m: *const STGMEDIUM, release: BOOL) -> Result<()> {
        unsafe {
            let (f, m) = (*f, &*m);
            let kept = match TYMED(m.tymed as i32) {
                TYMED_HGLOBAL => Kept::Bytes(data::bytes_of(m.u.hGlobal)),
                TYMED_ISTREAM => Kept::Stream(m.u.pstm.as_ref().ok_or(E_INVALIDARG)?.clone()),
                _ => return Err(DV_E_TYMED.into()),
            };
            if release.as_bool() {
                ReleaseStgMedium(m as *const _ as *mut _);
            }
            let mut all = self.kept.borrow_mut();
            all.retain(|(k, _)| k.cfFormat != f.cfFormat || k.lindex != f.lindex);
            all.push((f, kept));
            Ok(())
        }
    }
    fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        let mut all = vec![FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }];
        all.extend(self.kept.borrow().iter().map(|(f, k)| FORMATETC { tymed: tymed(k), ptd: std::ptr::null_mut(), ..*f }));
        unsafe { SHCreateStdEnumFmtEtc(&all) }
    }
    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

#[implement(IDropSource)]
struct Source {
    right: bool,
    /// What the program below the mouse would do.
    over: Cell<u32>,
    later: Option<Later>,
}

/// Files that are only made when they are needed.
struct Later {
    fetch: Box<dyn Fn() -> Option<Vec<PathBuf>>>,
    drop: Rc<RefCell<Vec<u8>>>,
    busy: Cell<bool>,
}

impl Later {
    fn get(&self) -> HRESULT {
        // Messages arrive while this waits, and some of them ask once more.
        if self.busy.replace(true) {
            return S_OK;
        }
        let made = (self.fetch)();
        self.busy.set(false);
        match made {
            Some(paths) => {
                if !paths.is_empty() {
                    *self.drop.borrow_mut() = data::hdrop(&paths);
                }
                DRAGDROP_S_DROP
            }
            None => DRAGDROP_S_CANCEL,
        }
    }
}

impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        let (mine, other) = if self.right { (MK_RBUTTON, MK_LBUTTON) } else { (MK_LBUTTON, MK_RBUTTON) };
        if escape.as_bool() || keys.0 & other.0 != 0 {
            DRAGDROP_S_CANCEL
        } else if keys.0 & mine.0 == 0 {
            match &self.later {
                Some(l) if self.over.get() != DROPEFFECT_NONE.0 => l.get(),
                _ => DRAGDROP_S_DROP,
            }
        } else {
            S_OK
        }
    }
    fn GiveFeedback(&self, over: DROPEFFECT) -> HRESULT {
        self.over.set(over.0);
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Drags files until the button is let go. Messages keep arriving in the meantime.
pub fn give(paths: &[PathBuf], right: bool, picture: Option<&Bitmap>) -> Effect {
    unsafe {
        let d: IDataObject = Files { drop: Rc::new(RefCell::new(data::hdrop(paths))), kept: RefCell::default() }.into();
        if let Some(b) = picture {
            let _ = show_picture(&d, b);
        }
        let s: IDropSource = Source { right, over: Cell::new(0), later: None }.into();
        let mut e = DROPEFFECT_NONE;
        let r = DoDragDrop(&d, &s, DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0 | DROPEFFECT_LINK.0), &mut e);
        match e {
            _ if r != DRAGDROP_S_DROP => Effect::None,
            DROPEFFECT_COPY => Effect::Copy,
            DROPEFFECT_MOVE => Effect::Move,
            DROPEFFECT_LINK => Effect::Link,
            _ => Effect::None,
        }
    }
}

/// Drags files that aren't there yet, because they are still inside an archive or an account.
/// Once they are let go over a program that takes them, `fetch` makes them and says where they are.
/// Nothing from it ends the drag, and an empty list means that nobody needs them.
pub fn give_later(paths: &[PathBuf], fetch: impl Fn() -> Option<Vec<PathBuf>> + 'static) {
    let drop = Rc::new(RefCell::new(data::hdrop(paths)));
    let d: IDataObject = Files { drop: drop.clone(), kept: RefCell::default() }.into();
    let s: IDropSource = Source { right: false, over: Cell::new(0), later: Some(Later { fetch: Box::new(fetch), drop, busy: Cell::new(false) }) }.into();
    let mut e = DROPEFFECT_NONE;
    // What is inside stays there, so these are always copies.
    let _ = unsafe { DoDragDrop(&d, &s, DROPEFFECT_COPY, &mut e) };
}

/// The picture other programs show next to the mouse.
unsafe fn show_picture(d: &IDataObject, b: &Bitmap) -> Result<()> {
    let info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: b.w as i32, biHeight: -(b.h as i32), biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
    let mut px: *mut core::ffi::c_void = std::ptr::null_mut();
    let bmp = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut px, None, 0)?;
    std::ptr::copy_nonoverlapping(b.px.as_ptr(), px as *mut u32, b.px.len());
    let helper: IDragSourceHelper = CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER)?;
    let image = SHDRAGIMAGE { sizeDragImage: SIZE { cx: b.w as i32, cy: b.h as i32 }, ptOffset: POINT { x: b.w as i32 / 2, y: b.h as i32 - 6 }, hbmpDragImage: bmp, crColorKey: COLORREF(0xffff_ffff) };
    let r = helper.InitializeFromBitmap(&image, d);
    if r.is_err() {
        // On success the helper owns it.
        let _ = DeleteObject(bmp.into());
    }
    r
}

// Taking files

/// Where drags over the window are reported. Points are on the screen.
pub trait Taker {
    /// `paths` is empty when what is dragged isn't made of files.
    fn over(&self, paths: &[PathBuf], x: i32, y: i32, held: Held) -> Effect;
    fn left(&self);
    fn dropped(&self, d: Data, x: i32, y: i32, held: Held) -> Effect;
}

#[implement(IDropTarget)]
struct Target {
    to: Box<dyn Taker>,
    /// What is over the window now. Nothing when it can't be used.
    now: RefCell<Option<Vec<PathBuf>>>,
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, d: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, p: &POINTL, e: *mut DROPEFFECT) -> Result<()> {
        let d = d.ok()?;
        *self.now.borrow_mut() = data::usable(d).then(|| data::paths(d));
        self.DragOver(keys, p, e)
    }
    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, p: &POINTL, e: *mut DROPEFFECT) -> Result<()> {
        unsafe {
            let may = *e;
            *e = match &*self.now.borrow() {
                Some(paths) => allowed(self.to.over(paths, p.x, p.y, Held::from(keys, may)), may),
                None => DROPEFFECT_NONE,
            };
        }
        Ok(())
    }
    fn DragLeave(&self) -> Result<()> {
        self.now.borrow_mut().take();
        self.to.left();
        Ok(())
    }
    fn Drop(&self, d: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, p: &POINTL, e: *mut DROPEFFECT) -> Result<()> {
        let d = d.ok()?;
        let some = self.now.borrow_mut().take().is_some();
        unsafe {
            let may = *e;
            let done = if some { self.to.dropped(data::read(d, true), p.x, p.y, Held::from(keys, may)) } else { Effect::None };
            // Files are moved here, not by whoever is giving them away. Saying "moved" would make
            // some programs delete their copy a second time, or before it was read. That goes as
            // well for the ones that allow nothing but moving.
            let said = allowed(done, may);
            *e = if done == Effect::Move || said == DROPEFFECT_MOVE { DROPEFFECT_NONE } else { said };
        }
        Ok(())
    }
}

/// A web browser only lets go of a copy, for example.
fn allowed(e: Effect, may: DROPEFFECT) -> DROPEFFECT {
    let raw = e.raw();
    if raw.0 & may.0 != 0 || e == Effect::None {
        return raw;
    }
    [DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE].into_iter().find(|f| f.0 & may.0 != 0).unwrap_or(DROPEFFECT_NONE)
}

/// Starts taking drags over a window. OLE has to be ready on this thread.
pub fn accept(h: HWND, to: impl Taker + 'static) -> Result<()> {
    unsafe {
        OleInitialize(None)?;
        let t: IDropTarget = Target { to: Box::new(to), now: RefCell::default() }.into();
        let r = RegisterDragDrop(h, &t);
        if r.is_err() {
            OleUninitialize();
        }
        r
    }
}
pub fn release(h: HWND) {
    unsafe {
        let _ = RevokeDragDrop(h);
        OleUninitialize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::Interface;

    #[test]
    fn what_goes_in_comes_out() {
        unsafe {
            let _ = OleInitialize(None);
            let paths: Vec<PathBuf> = vec!["C:\\a b.txt".into(), "C:\\é".into()];
            let d: IDataObject = Files { drop: Rc::new(RefCell::new(data::hdrop(&paths))), kept: RefCell::default() }.into();
            assert!(data::usable(&d));
            assert_eq!(data::read(&d, true), Data::Files { paths, cut: false });
            // Other formats are kept, as the drag image needs them to be.
            let f = FORMATETC { cfFormat: 0xc123, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
            assert_eq!(d.QueryGetData(&f), DV_E_FORMATETC);
            let m = medium(b"xyz").unwrap();
            d.SetData(&f, &m, true).unwrap();
            let mut back = d.GetData(&f).unwrap();
            assert!(data::bytes_of(back.u.hGlobal).starts_with(b"xyz"));
            ReleaseStgMedium(&mut back);
            let all = d.EnumFormatEtc(DATADIR_GET.0 as u32).unwrap();
            let mut two = [FORMATETC::default(); 3];
            let mut n = 0;
            let _ = all.Next(&mut two, Some(&mut n));
            assert_eq!(n, 2);
            assert!(d.cast::<IStream>().is_err());
        }
    }

    #[test]
    fn files_that_are_made_on_letting_go() {
        let drop = Rc::new(RefCell::new(data::hdrop(&["C:\\soon.txt".into()])));
        let d: IDataObject = Files { drop: drop.clone(), kept: RefCell::default() }.into();
        let asked = Rc::new(Cell::new(0));
        let n = asked.clone();
        let fetch = move || {
            n.set(n.get() + 1);
            (n.get() < 3).then(|| if n.get() == 1 { vec![PathBuf::from("C:\\made.txt")] } else { Vec::new() })
        };
        let s: IDropSource = Source { right: false, over: Cell::new(0), later: Some(Later { fetch: Box::new(fetch), drop, busy: Cell::new(false) }) }.into();
        let there = |d: &IDataObject| match data::read(d, true) {
            Data::Files { paths, .. } => paths,
            other => panic!("{other:?}"),
        };
        unsafe {
            let _ = OleInitialize(None);
            assert_eq!(s.QueryContinueDrag(false, MK_LBUTTON), S_OK);
            // Over something that doesn't take files, nothing is made.
            assert_eq!((s.QueryContinueDrag(false, MODIFIERKEYS_FLAGS(0)), asked.get()), (DRAGDROP_S_DROP, 0));
            let _ = s.GiveFeedback(DROPEFFECT_COPY);
            assert_eq!(there(&d), [PathBuf::from("C:\\soon.txt")]);
            assert_eq!(s.QueryContinueDrag(false, MODIFIERKEYS_FLAGS(0)), DRAGDROP_S_DROP);
            assert_eq!((there(&d), asked.get()), (vec![PathBuf::from("C:\\made.txt")], 1));
            // Nobody needs them, and then it doesn't work.
            assert_eq!(s.QueryContinueDrag(false, MODIFIERKEYS_FLAGS(0)), DRAGDROP_S_DROP);
            assert_eq!(s.QueryContinueDrag(false, MODIFIERKEYS_FLAGS(0)), DRAGDROP_S_CANCEL);
        }
    }

    #[test]
    fn copy_only_stays_a_copy() {
        use crate::app::stage::Stage;
        struct Folder(RefCell<Stage>, Rc<Cell<Effect>>);
        impl Taker for Folder {
            fn over(&self, paths: &[PathBuf], x: i32, y: i32, held: Held) -> Effect {
                let e = self.0.borrow_mut().0.drag_over(paths, x as f32, y as f32, held);
                self.1.set(e);
                e
            }
            fn left(&self) {}
            fn dropped(&self, _: Data, _: i32, _: i32, _: Held) -> Effect { Effect::None }
        }
        let mut s = Stage::new("only-copy", &["folder/a"]);
        s.frame();
        let r = s.0.ui.rect_of(crate::ui::Wid::Row(0, 0)).unwrap();
        let paths = vec![s.1.join("file.txt")];
        let action = Rc::new(Cell::new(Effect::None));
        let to = Box::new(Folder(RefCell::new(s), action.clone()));
        let target: IDropTarget = Target { to, now: RefCell::new(Some(paths)) }.into();
        let mut shown = DROPEFFECT_COPY;
        unsafe { target.DragOver(MK_LBUTTON, POINTL { x: r.cx() as i32, y: r.cy() as i32 }, &mut shown).unwrap() };
        assert_eq!((shown, action.get()), (DROPEFFECT_COPY, Effect::Copy));
    }

    #[test]
    fn effects_stay_within_what_is_allowed() {
        assert_eq!(allowed(Effect::Move, DROPEFFECT_COPY), DROPEFFECT_COPY);
        assert_eq!(allowed(Effect::Move, DROPEFFECT(3)), DROPEFFECT_MOVE);
        assert_eq!(allowed(Effect::None, DROPEFFECT(7)), DROPEFFECT_NONE);
    }
}
