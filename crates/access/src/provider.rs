//! COM methods follow the names of the Windows interfaces.
#![allow(non_snake_case, non_upper_case_globals)]
use super::*;
use std::{ffi::c_void, ptr};
use windows::Win32::{
    Foundation::{E_INVALIDARG, E_OUTOFMEMORY, POINT, RECT},
    Graphics::Gdi::ClientToScreen,
    System::{
        Com::SAFEARRAY,
        LibraryLoader::{GetModuleHandleW, GetProcAddress},
        Ole::*,
        Variant::*,
    },
    UI::WindowsAndMessaging::GetClientRect,
};
use windows_core::{
    implement, s, w, Error, IUnknown, IUnknownImpl, Interface, Result, BOOL, BSTR, HRESULT, PCWSTR,
};

fn error(n: u32) -> Error {
    HRESULT(n as i32).into()
}
fn gone() -> Error {
    error(UIA_E_ELEMENTNOTAVAILABLE)
}
fn invalid() -> Error {
    error(UIA_E_INVALIDOPERATION)
}

fn control(role: Role) -> UIA_CONTROLTYPE_ID {
    match role {
        Role::Group => UIA_GroupControlTypeId,
        Role::Button => UIA_ButtonControlTypeId,
        Role::Check => UIA_CheckBoxControlTypeId,
        Role::Radio => UIA_RadioButtonControlTypeId,
        Role::Slider => UIA_SliderControlTypeId,
        Role::Edit => UIA_EditControlTypeId,
        Role::Text => UIA_TextControlTypeId,
        Role::List => UIA_ListControlTypeId,
        Role::Item => UIA_ListItemControlTypeId,
        Role::TabList => UIA_TabControlTypeId,
        Role::Tab => UIA_TabItemControlTypeId,
        Role::Tree => UIA_TreeControlTypeId,
        Role::TreeItem => UIA_TreeItemControlTypeId,
        Role::Menu => UIA_MenuControlTypeId,
        Role::MenuItem => UIA_MenuItemControlTypeId,
        Role::Link => UIA_HyperlinkControlTypeId,
        Role::Header => UIA_HeaderControlTypeId,
        Role::Progress => UIA_ProgressBarControlTypeId,
        Role::Dialog => UIA_WindowControlTypeId,
        Role::Image => UIA_ImageControlTypeId,
    }
}
fn supports(n: &Node, p: UIA_PATTERN_ID) -> bool {
    match p {
        UIA_InvokePatternId => n.invoke,
        UIA_TogglePatternId => n.checked.is_some(),
        UIA_SelectionItemPatternId => n.selected.is_some(),
        UIA_SelectionPatternId => matches!(n.role, Role::Tree | Role::TabList | Role::List),
        UIA_ExpandCollapsePatternId => n.expanded.is_some(),
        UIA_ValuePatternId => n.role == Role::Edit || n.role == Role::Text && !n.value.is_empty(),
        UIA_RangeValuePatternId => matches!(n.role, Role::Slider | Role::Progress),
        _ => false,
    }
}
fn percent(n: &Node) -> f64 {
    n.value
        .trim()
        .trim_end_matches('%')
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .unwrap_or_default()
        .clamp(0., 100.)
}
fn toggle(n: &Node) -> ToggleState {
    if n.checked == Some(true) {
        ToggleState_On
    } else {
        ToggleState_Off
    }
}
fn expanded(n: &Node) -> ExpandCollapseState {
    match n.expanded {
        Some(true) => ExpandCollapseState_Expanded,
        Some(false) => ExpandCollapseState_Collapsed,
        None => ExpandCollapseState_LeafNode,
    }
}
fn client(hwnd: HWND) -> Result<[i32; 4]> {
    let mut rect = RECT::default();
    unsafe { GetClientRect(hwnd, &mut rect) }?;
    Ok([rect.left, rect.top, rect.right, rect.bottom])
}
fn origin(hwnd: HWND) -> Result<POINT> {
    let mut p = POINT::default();
    unsafe { ClientToScreen(hwnd, &mut p).ok()? }
    Ok(p)
}
fn bounds(hwnd: HWND, node: Option<&Node>) -> Result<UiaRect> {
    let [x, y, r, b] = match node {
        Some(n) => n.rect,
        None => client(hwnd)?,
    };
    let p = origin(hwnd)?;
    Ok(UiaRect {
        left: x as f64 + p.x as f64,
        top: y as f64 + p.y as f64,
        width: (r as f64 - x as f64).max(0.),
        height: (b as f64 - y as f64).max(0.),
    })
}

fn array<T>(
    ty: VARENUM,
    data: &[T],
    mut put: impl FnMut(*mut SAFEARRAY, i32, &T) -> Result<()>,
) -> Result<*mut SAFEARRAY> {
    let n = i32::try_from(data.len()).map_err(|_| Error::from(E_OUTOFMEMORY))?;
    unsafe {
        let arr = SafeArrayCreateVector(ty, 0, n as u32);
        if arr.is_null() {
            return Err(E_OUTOFMEMORY.into());
        }
        for (i, item) in (0..n).zip(data) {
            if let Err(e) = put(arr, i, item) {
                let _ = SafeArrayDestroy(arr);
                return Err(e);
            }
        }
        Ok(arr)
    }
}
fn rect_variant(rect: UiaRect) -> Result<VARIANT> {
    let data = [rect.left, rect.top, rect.width, rect.height];
    let ptr = array(VT_R8, &data, |a, i, value| unsafe {
        SafeArrayPutElement(a, &i, ptr::from_ref(value).cast())
    })?;
    let mut value = VARIANT::default();
    unsafe {
        let inner = &mut *value.Anonymous.Anonymous;
        inner.vt = VT_ARRAY | VT_R8;
        inner.Anonymous.parray = ptr;
    }
    Ok(value)
}
fn property(hwnd: HWND, frame: &Frame, id: u64, key: UIA_PROPERTY_ID) -> Result<VARIANT> {
    let node = frame.node(id);
    let root = id == 0;
    let empty = Node::default();
    let n = if root { &empty } else { node.ok_or_else(gone)? };
    Ok(match key {
        UIA_NamePropertyId => VARIANT::from(if root {
            frame.snapshot.title.as_str()
        } else {
            n.name.as_str()
        }),
        UIA_ControlTypePropertyId => VARIANT::from(
            if root {
                UIA_WindowControlTypeId
            } else {
                control(n.role)
            }
            .0,
        ),
        UIA_LocalizedControlTypePropertyId if n.role == Role::Dialog => VARIANT::from("dialog"),
        UIA_FrameworkIdPropertyId => VARIANT::from("Sift"),
        UIA_ClassNamePropertyId => {
            if root {
                VARIANT::from("SiftWindow")
            } else {
                VARIANT::from(format!("Sift{:?}", n.role).as_str())
            }
        }
        UIA_AutomationIdPropertyId => VARIANT::from(id.to_string().as_str()),
        UIA_HelpTextPropertyId => VARIANT::from(n.help.as_str()),
        UIA_IsEnabledPropertyId => VARIANT::from(root || n.enabled),
        UIA_HasKeyboardFocusPropertyId => VARIANT::from(frame.snapshot.focus == id),
        UIA_IsKeyboardFocusablePropertyId => VARIANT::from(root || n.focus),
        UIA_IsControlElementPropertyId | UIA_IsContentElementPropertyId => VARIANT::from(true),
        UIA_IsDialogPropertyId => VARIANT::from(n.role == Role::Dialog),
        UIA_BoundingRectanglePropertyId => rect_variant(bounds(hwnd, node)?)?,
        UIA_IsOffscreenPropertyId => {
            let [l, t, r, b] = client(hwnd)?;
            let [x, y, u, v] = node.map_or([l, t, r, b], |n| n.rect);
            VARIANT::from(x >= r || y >= b || u <= l || v <= t || x >= u || y >= v)
        }
        UIA_PositionInSetPropertyId | UIA_SizeOfSetPropertyId => {
            n.place.map_or_else(VARIANT::default, |(i, total)| {
                VARIANT::from(
                    if key == UIA_PositionInSetPropertyId {
                        i
                    } else {
                        total
                    }
                    .min(i32::MAX as u32) as i32,
                )
            })
        }
        UIA_ValueValuePropertyId => VARIANT::from(n.value.as_str()),
        UIA_RangeValueValuePropertyId => VARIANT::from(percent(n)),
        UIA_SelectionItemIsSelectedPropertyId => VARIANT::from(n.selected.unwrap_or(false)),
        UIA_ToggleToggleStatePropertyId => VARIANT::from(toggle(n).0),
        UIA_ExpandCollapseExpandCollapseStatePropertyId => VARIANT::from(expanded(n).0),
        _ => VARIANT::default(),
    })
}

#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IRawElementProviderFragmentRoot
)]
struct Root {
    state: Arc<State>,
}
#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IInvokeProvider,
    IToggleProvider,
    ISelectionItemProvider,
    ISelectionProvider,
    IExpandCollapseProvider,
    IValueProvider,
    IRangeValueProvider
)]
struct Child {
    state: Arc<State>,
    root: IRawElementProviderSimple,
    id: u64,
}
pub(super) fn root(state: &Arc<State>) -> IRawElementProviderSimple {
    Root {
        state: state.clone(),
    }
    .into()
}
fn element(
    state: &Arc<State>,
    root: &IRawElementProviderSimple,
    id: u64,
) -> IRawElementProviderSimple {
    if id == 0 {
        return root.clone();
    }
    Child {
        state: state.clone(),
        root: root.clone(),
        id,
    }
    .into()
}
fn frame(state: &State, id: u64) -> Result<Arc<Frame>> {
    if state.closed.load(Ordering::Acquire) {
        return Err(gone());
    }
    let f = state.current();
    if id != 0 && f.node(id).is_none() {
        return Err(gone());
    }
    Ok(f)
}
impl Root_Impl {
    fn id(&self) -> u64 {
        0
    }
    fn owner(&self) -> IRawElementProviderSimple {
        self.to_interface()
    }
}
impl Child_Impl {
    fn id(&self) -> u64 {
        self.id
    }
    fn owner(&self) -> IRawElementProviderSimple {
        self.root.clone()
    }
    fn read<T>(&self, f: impl FnOnce(&Node) -> T) -> Result<T> {
        let now = frame(&self.state, self.id)?;
        Ok(f(now.node(self.id).ok_or_else(gone)?))
    }
    fn send(&self, op: Do, allowed: impl FnOnce(&Node) -> bool) -> Result<()> {
        let (enabled, valid) = self.read(|n| (n.enabled, allowed(n)))?;
        if !enabled {
            return Err(error(UIA_E_ELEMENTNOTENABLED));
        }
        if !valid {
            return Err(invalid());
        }
        action(&self.state, self.id, op)
    }
}
fn action(state: &State, id: u64, op: Do) -> Result<()> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (state.act)(id, op)))
        .map_err(|_| invalid())
}
fn navigate(f: &Frame, id: u64, d: NavigateDirection) -> Option<u64> {
    let nodes = &f.snapshot.nodes;
    let parent = f.node(id).map(|n| n.parent);
    let sibling = |n: &&Node| parent == Some(n.parent);
    match d {
        NavigateDirection_Parent => Some(f.node(id)?.parent),
        NavigateDirection_FirstChild => Some(nodes.iter().find(|n| n.parent == id)?.id),
        NavigateDirection_LastChild => Some(nodes.iter().rfind(|n| n.parent == id)?.id),
        NavigateDirection_NextSibling => Some(
            nodes
                .get(f.positions.get(&id)?.checked_add(1)?..)?
                .iter()
                .find(sibling)?
                .id,
        ),
        NavigateDirection_PreviousSibling => Some(
            nodes
                .get(..*f.positions.get(&id)?)?
                .iter()
                .rfind(sibling)?
                .id,
        ),
        _ => None,
    }
}

// Missing optional interfaces use S_OK with a null result. The bindings represent this by Error::empty().
macro_rules! fragment {
    ($ty:ty) => {
        impl IRawElementProviderSimple_Impl for $ty {
            fn ProviderOptions(&self) -> Result<ProviderOptions> {
                frame(&self.state, self.id())?;
                // Agile providers may receive calls concurrently. Only the frame pointer needs a lock.
                Ok(ProviderOptions_ServerSideProvider | ProviderOptions_UseComThreading)
            }
            fn GetPatternProvider(&self, pattern: UIA_PATTERN_ID) -> Result<IUnknown> {
                let f = frame(&self.state, self.id())?;
                if f.node(self.id()).is_some_and(|n| supports(n, pattern)) {
                    Ok(self.to_interface())
                } else {
                    Err(Error::empty())
                }
            }
            fn GetPropertyValue(&self, key: UIA_PROPERTY_ID) -> Result<VARIANT> {
                let f = frame(&self.state, self.id())?;
                property(self.state.hwnd(), &f, self.id(), key)
            }
            fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
                frame(&self.state, self.id())?;
                if self.id() != 0 {
                    return Err(Error::empty());
                }
                unsafe { UiaHostProviderFromHwnd(self.state.hwnd()) }
            }
        }
        impl IRawElementProviderFragment_Impl for $ty {
            fn Navigate(&self, d: NavigateDirection) -> Result<IRawElementProviderFragment> {
                let f = frame(&self.state, self.id())?;
                let id = navigate(&f, self.id(), d).ok_or_else(Error::empty)?;
                element(&self.state, &self.owner(), id).cast()
            }
            fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
                let id = self.id();
                frame(&self.state, id)?;
                if id == 0 {
                    return Ok(ptr::null_mut());
                }
                let data = [UiaAppendRuntimeId as i32, (id >> 32) as i32, id as i32];
                array(VT_I4, &data, |a, i, value| unsafe {
                    SafeArrayPutElement(a, &i, ptr::from_ref(value).cast())
                })
            }
            fn BoundingRectangle(&self) -> Result<UiaRect> {
                let f = frame(&self.state, self.id())?;
                bounds(self.state.hwnd(), f.node(self.id()))
            }
            fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
                frame(&self.state, self.id())?;
                Ok(ptr::null_mut())
            }
            fn SetFocus(&self) -> Result<()> {
                let f = frame(&self.state, self.id())?;
                if let Some(n) = f.node(self.id()) {
                    if !n.enabled {
                        return Err(error(UIA_E_ELEMENTNOTENABLED));
                    }
                    if !n.focus {
                        return Err(invalid());
                    }
                }
                action(&self.state, self.id(), Do::Focus)
            }
            fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
                frame(&self.state, self.id())?;
                self.owner().cast()
            }
        }
    };
}
fragment!(Root_Impl);
fragment!(Child_Impl);
impl IRawElementProviderFragmentRoot_Impl for Root_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        let f = frame(&self.state, 0)?;
        let p = origin(self.state.hwnd())?;
        let (x, y) = (x - p.x as f64, y - p.y as f64);
        let within = |[l, t, r, b]: [i32; 4]| {
            x >= l as f64 && y >= t as f64 && x < (r as f64) && y < (b as f64)
        };
        if !within(client(self.state.hwnd())?) {
            return Err(Error::empty());
        }
        let id = f
            .snapshot
            .nodes
            .iter()
            .rfind(|n| within(n.rect))
            .map_or(0, |n| n.id);
        element(&self.state, &self.owner(), id).cast()
    }
    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        let f = frame(&self.state, 0)?;
        let id = f.node(f.snapshot.focus).ok_or_else(Error::empty)?.id;
        element(&self.state, &self.owner(), id).cast()
    }
}
impl IInvokeProvider_Impl for Child_Impl {
    fn Invoke(&self) -> Result<()> {
        self.send(Do::Press, |n| n.invoke)
    }
}
impl IToggleProvider_Impl for Child_Impl {
    fn Toggle(&self) -> Result<()> {
        self.send(Do::Press, |n| n.checked.is_some())
    }
    fn ToggleState(&self) -> Result<ToggleState> {
        self.read(toggle)
    }
}
impl IExpandCollapseProvider_Impl for Child_Impl {
    fn Expand(&self) -> Result<()> {
        self.send(Do::Expand(true), |n| n.expanded.is_some())
    }
    fn Collapse(&self) -> Result<()> {
        self.send(Do::Expand(false), |n| n.expanded.is_some())
    }
    fn ExpandCollapseState(&self) -> Result<ExpandCollapseState> {
        self.read(expanded)
    }
}
impl ISelectionItemProvider_Impl for Child_Impl {
    fn Select(&self) -> Result<()> {
        self.send(Do::Select, |n| n.selected.is_some())
    }
    fn AddToSelection(&self) -> Result<()> {
        if self.read(|n| n.selected == Some(true))? {
            return Ok(());
        }
        let f = frame(&self.state, self.id)?;
        if let Some(parent) = f.container(self.id) {
            if f.snapshot
                .nodes
                .iter()
                .any(|n| n.selected == Some(true) && f.container(n.id) == Some(parent))
            {
                return Err(invalid());
            }
        }
        self.Select()
    }
    fn RemoveFromSelection(&self) -> Result<()> {
        if self.read(|n| n.selected == Some(true))? {
            Err(invalid())
        } else {
            Ok(())
        }
    }
    fn IsSelected(&self) -> Result<BOOL> {
        self.read(|n| n.selected.unwrap_or(false).into())
    }
    fn SelectionContainer(&self) -> Result<IRawElementProviderSimple> {
        let f = frame(&self.state, self.id)?;
        let id = f.container(self.id).ok_or_else(Error::empty)?;
        Ok(element(&self.state, &self.root, id))
    }
}
impl ISelectionProvider_Impl for Child_Impl {
    fn GetSelection(&self) -> Result<*mut SAFEARRAY> {
        let f = frame(&self.state, self.id)?;
        let ids: Vec<_> = f
            .snapshot
            .nodes
            .iter()
            .filter(|n| n.selected == Some(true) && f.container(n.id) == Some(self.id))
            .map(|n| n.id)
            .collect();
        array(VT_UNKNOWN, &ids, |a, i, &id| {
            let p = element(&self.state, &self.root, id);
            unsafe { SafeArrayPutElement(a, &i, p.as_raw()) }
        })
    }
    fn CanSelectMultiple(&self) -> Result<BOOL> {
        self.read(|_| false.into())
    }
    fn IsSelectionRequired(&self) -> Result<BOOL> {
        self.read(|n| (n.role == Role::TabList).into())
    }
}
impl IValueProvider_Impl for Child_Impl {
    fn SetValue(&self, val: &PCWSTR) -> Result<()> {
        if val.is_null() {
            return Err(E_INVALIDARG.into());
        }
        self.send(
            Do::Type(unsafe { val.to_string().map_err(|_| Error::from(E_INVALIDARG))? }),
            |n| n.role == Role::Edit,
        )
    }
    fn Value(&self) -> Result<BSTR> {
        self.read(|n| BSTR::from(n.value.as_str()))
    }
    fn IsReadOnly(&self) -> Result<BOOL> {
        self.read(|n| (n.role != Role::Edit).into())
    }
}
impl IRangeValueProvider_Impl for Child_Impl {
    fn SetValue(&self, val: f64) -> Result<()> {
        if !(0.0..=100.0).contains(&val) {
            return Err(E_INVALIDARG.into());
        }
        self.send(Do::Slide(val / 100.), |n| n.role == Role::Slider)
    }
    fn Value(&self) -> Result<f64> {
        self.read(percent)
    }
    fn IsReadOnly(&self) -> Result<BOOL> {
        self.read(|n| (n.role != Role::Slider).into())
    }
    fn Minimum(&self) -> Result<f64> {
        self.read(|_| 0.)
    }
    fn Maximum(&self) -> Result<f64> {
        self.read(|_| 100.)
    }
    fn SmallChange(&self) -> Result<f64> {
        self.read(|_| 1.)
    }
    fn LargeChange(&self) -> Result<f64> {
        self.read(|_| 10.)
    }
}

pub(super) fn notify(
    state: &Arc<State>,
    root: &IRawElementProviderSimple,
    old: &Frame,
    new: &Frame,
) {
    for change in changes(old, new) {
        unsafe {
            match change {
                Change::Structure => {
                    let _ = UiaRaiseStructureChangedEvent(
                        root,
                        StructureChangeType_ChildrenInvalidated,
                        ptr::null_mut(),
                        0,
                    );
                }
                Change::Focus(id) => {
                    let p = element(state, root, id);
                    let _ = UiaRaiseAutomationEvent(&p, UIA_AutomationFocusChangedEventId);
                }
                Change::Selected(id, yes) => {
                    let p = element(state, root, id);
                    let _ = UiaRaiseAutomationEvent(
                        &p,
                        if yes {
                            UIA_SelectionItem_ElementSelectedEventId
                        } else {
                            UIA_SelectionItem_ElementRemovedFromSelectionEventId
                        },
                    );
                }
                Change::Property(id, key) => {
                    if let (Ok(a), Ok(b)) = (
                        property(state.hwnd(), old, id, key),
                        property(state.hwnd(), new, id, key),
                    ) {
                        let p = element(state, root, id);
                        let _ = UiaRaiseAutomationPropertyChangedEvent(&p, key, &a, &b);
                    }
                }
            }
        }
    }
}
pub(super) fn say(root: &IRawElementProviderSimple, text: &str) {
    // Older Windows builds have UI Automation but no notifications.
    type Raise = unsafe extern "system" fn(
        *mut c_void,
        NotificationKind,
        NotificationProcessing,
        *const u16,
        *const u16,
    ) -> HRESULT;
    unsafe {
        let Ok(module) = GetModuleHandleW(w!("uiautomationcore.dll")) else {
            return;
        };
        let Some(entry) = GetProcAddress(module, s!("UiaRaiseNotificationEvent")) else {
            return;
        };
        let raise: Raise = std::mem::transmute(entry);
        let msg = BSTR::from(text);
        let activity = BSTR::from("Sift");
        let _ = raise(
            root.as_raw(),
            NotificationKind_Other,
            NotificationProcessing_MostRecent,
            msg.as_ptr(),
            activity.as_ptr(),
        );
    }
}
