//! Windows UI Automation for the custom window. No provider exists before WM_GETOBJECT.
mod provider;
#[cfg(test)]
mod tests;
use std::{
    cell::Cell,
    time::{Duration, Instant},
};

use std::{
    cell::OnceCell,
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, RwLock,
    },
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    UI::Accessibility::*,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Role {
    #[default]
    Group,
    Button,
    Check,
    Radio,
    Slider,
    Edit,
    Text,
    List,
    Item,
    TabList,
    Tab,
    Tree,
    TreeItem,
    Menu,
    MenuItem,
    Link,
    Header,
    Progress,
    Dialog,
    Image,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Node {
    pub id: u64,     // unique, stable between frames for the same thing, never 0
    pub parent: u64, // 0 = the window itself; parents always come before their children
    pub role: Role,
    pub name: String,
    pub value: String,  // text of a field, percentage of a slider or progress bar
    pub help: String,   // tooltip, shortcut
    pub rect: [i32; 4], // left, top, right, bottom in client pixels
    pub enabled: bool,
    pub selected: Option<bool>,
    pub checked: Option<bool>,
    pub expanded: Option<bool>,
    pub invoke: bool,              // can be pressed
    pub focus: bool,               // can take the keyboard
    pub place: Option<(u32, u32)>, // 1-based position and how many there are, for list items
}
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Snapshot {
    pub title: String,
    pub focus: u64,
    pub nodes: Vec<Node>,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Do {
    Press,
    Focus,
    Select,
    Expand(bool),
    Type(String),
    Slide(f64),
} // Slide: 0.0..=1.0

struct Frame {
    snapshot: Snapshot,
    positions: HashMap<u64, usize>,
}
impl Frame {
    fn new(mut snapshot: Snapshot) -> Self {
        // Parents precede children. Rejecting forward references also rules out cycles.
        let mut positions = HashMap::with_capacity(snapshot.nodes.len());
        snapshot.nodes.retain(|n| {
            if n.id == 0 || (n.parent != 0 && !positions.contains_key(&n.parent)) {
                return false;
            }
            let index = positions.len();
            if let std::collections::hash_map::Entry::Vacant(slot) = positions.entry(n.id) {
                slot.insert(index);
                true
            } else {
                false
            }
        });
        if !positions.contains_key(&snapshot.focus) {
            snapshot.focus = 0
        }
        Self {
            snapshot,
            positions,
        }
    }
    fn node(&self, id: u64) -> Option<&Node> {
        self.snapshot.nodes.get(*self.positions.get(&id)?)
    }
    fn container(&self, mut id: u64) -> Option<u64> {
        for _ in 0..self.snapshot.nodes.len() {
            let node = self.node(id)?;
            if matches!(node.role, Role::List | Role::TabList | Role::Tree) {
                return Some(id);
            }
            id = node.parent;
        }
        None
    }
}
struct State {
    window: isize,
    frame: RwLock<Arc<Frame>>,
    act: Box<dyn Fn(u64, Do) + Send + Sync>,
    closed: AtomicBool,
}
impl State {
    fn hwnd(&self) -> HWND {
        HWND(self.window as _)
    }
    fn current(&self) -> Arc<Frame> {
        self.frame.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Change {
    Structure,
    Focus(u64),
    Selected(u64, bool),
    Property(u64, UIA_PROPERTY_ID),
}
fn changes(before: &Frame, after: &Frame) -> Vec<Change> {
    let a = &before.snapshot;
    let b = &after.snapshot;
    let mut out = Vec::new();
    let mut structure = a.nodes.len() != b.nodes.len();
    if a.title != b.title {
        out.push(Change::Property(0, UIA_NamePropertyId))
    }
    for (i, n) in b.nodes.iter().enumerate() {
        structure |= a
            .nodes
            .get(i)
            .is_none_or(|v| (v.id, v.parent, v.role) != (n.id, n.parent, n.role));
        let Some(old) = before.node(n.id) else {
            continue;
        };
        if old.selected != n.selected {
            out.push(Change::Selected(n.id, n.selected.unwrap_or(false)));
            out.push(Change::Property(
                n.id,
                UIA_SelectionItemIsSelectedPropertyId,
            ))
        }
        for (different, prop) in [
            (n.name != old.name, UIA_NamePropertyId),
            (
                n.value != old.value,
                if matches!(n.role, Role::Progress | Role::Slider) {
                    UIA_RangeValueValuePropertyId
                } else {
                    UIA_ValueValuePropertyId
                },
            ),
            (n.checked != old.checked, UIA_ToggleToggleStatePropertyId),
            (
                n.expanded != old.expanded,
                UIA_ExpandCollapseExpandCollapseStatePropertyId,
            ),
            (n.enabled != old.enabled, UIA_IsEnabledPropertyId),
        ] {
            if different {
                out.push(Change::Property(n.id, prop))
            }
        }
    }
    if structure {
        out.push(Change::Structure)
    }
    if a.focus != b.focus || b.focus != 0 && before.node(b.focus).is_none() {
        out.push(Change::Focus(b.focus))
    }
    out
}

/// Window-thread entry point. Providers read immutable frames on the calling thread.
pub struct Access {
    state: Arc<State>,
    last_active: Cell<Instant>,
    last_poll: Cell<Option<Instant>>,
    root: OnceCell<IRawElementProviderSimple>,
}
impl Access {
    /// Queue the action on the window thread and return immediately.
    pub fn new(window: HWND, act: impl Fn(u64, Do) + Send + Sync + 'static) -> Self {
        Self {
            last_active: Cell::new(Instant::now()),
            last_poll: Cell::new(None),
            state: Arc::new(State {
                window: window.0 as isize,
                frame: RwLock::new(Arc::new(Frame::new(Snapshot::default()))),
                act: Box::new(act),
                closed: AtomicBool::new(false),
            }),
            root: OnceCell::new(),
        }
    }
    /// Handle the UI Automation request, leaving other object ids to DefWindowProc.
    pub fn answer(&self, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        if lparam.0 as i32 != UiaRootObjectId || self.state.closed.load(Ordering::Acquire) {
            return None;
        }
        self.last_active.set(Instant::now());
        let root = self.root.get_or_init(|| provider::root(&self.state));
        Some(unsafe { UiaReturnRawElementProvider(self.state.hwnd(), wparam, lparam, root) })
    }
    /// Keep polling after a one-off query so a listener can resume without a new WM_GETOBJECT.
    pub fn wanted(&self) -> bool {
        if self.root.get().is_none() || self.state.closed.load(Ordering::Acquire) {
            return false;
        }
        let now = Instant::now();
        if self
            .last_poll
            .get()
            .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(1))
        {
            self.last_poll.set(Some(now));
            if unsafe { UiaClientsAreListening().as_bool() } {
                self.last_active.set(now)
            }
        }
        now.duration_since(self.last_active.get()) < Duration::from_secs(30)
    }
    /// Swap the frame before sending events. A client can call back while an event is being raised.
    pub fn update(&self, now: Snapshot) {
        if !self.wanted() {
            return;
        }
        let frame = Arc::new(Frame::new(now));
        let previous = {
            let mut w = self.state.frame.write().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *w, frame.clone())
        };
        if unsafe { UiaClientsAreListening().as_bool() } {
            if let Some(root) = self.root.get() {
                provider::notify(&self.state, root, &previous, &frame)
            }
        }
    }
    pub fn say(&self, text: &str) {
        if self.wanted() && unsafe { UiaClientsAreListening().as_bool() } {
            if let Some(root) = self.root.get() {
                provider::say(root, text)
            }
        }
    }
    pub fn close(&self) {
        if self.state.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(root) = self.root.get() {
            unsafe {
                let _ = UiaReturnRawElementProvider(self.state.hwnd(), WPARAM(0), LPARAM(0), None);
                let _ = UiaDisconnectProvider(root);
            }
        }
    }
}
impl Drop for Access {
    fn drop(&mut self) {
        self.close()
    }
}
