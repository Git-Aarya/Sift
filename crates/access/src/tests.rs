use super::*;
use std::{sync::mpsc, thread};
use windows::{
    core::{w, Interface, Result},
    Win32::{
        Foundation::{POINT, RECT},
        Graphics::Gdi::ClientToScreen,
        System::{
            Com::*,
            LibraryLoader::GetModuleHandleW,
            Ole::{SafeArrayDestroy, SafeArrayGetElement},
        },
        UI::WindowsAndMessaging::*,
    },
};

fn sample() -> Snapshot {
    let mut nodes = Vec::new();
    for (id, parent, role, name) in [
        (1, 0, Role::List, "Files"),
        (2, 1, Role::Item, "Folder"),
        (3, 0, Role::Button, "Open"),
        (4, 0, Role::Check, "Hidden"),
        (5, 0, Role::Edit, "Search"),
        (6, 0, Role::Slider, "Zoom"),
        (7, 0, Role::Progress, "Done"),
        (8, 0, Role::Text, "Status"),
    ] {
        nodes.push(Node {
            id,
            parent,
            role,
            name: name.into(),
            enabled: true,
            focus: true,
            selected: (id == 2).then_some(true),
            expanded: (id == 2).then_some(false),
            checked: (id == 4).then_some(false),
            invoke: id == 3,
            rect: [10, 20, 80, 45],
            value: if id >= 6 { "25%".into() } else { String::new() },
            ..Node::default()
        });
    }
    Snapshot {
        title: "Example".into(),
        focus: 2,
        nodes,
    }
}

#[test]
fn compare_by_id() {
    use Change::*;
    let old = Frame::new(sample());
    assert!(changes(&old, &old).is_empty());
    let mut s = sample();
    s.nodes[1].selected = Some(false);
    s.nodes[1].expanded = Some(true);
    s.nodes[3].checked = Some(true);
    s.nodes[4].value = "text".into();
    s.nodes[5].value = "50".into();
    s.nodes[6].name = "Complete".into();
    s.nodes.swap(2, 3);
    s.nodes.pop();
    s.focus = 5;
    assert_eq!(
        changes(&old, &Frame::new(s)),
        vec![
            Selected(2, false),
            Property(2, UIA_SelectionItemIsSelectedPropertyId),
            Property(2, UIA_ExpandCollapseExpandCollapseStatePropertyId),
            Property(4, UIA_ToggleToggleStatePropertyId),
            Property(5, UIA_ValueValuePropertyId),
            Property(6, UIA_RangeValueValuePropertyId),
            Property(7, UIA_NamePropertyId),
            Structure,
            Focus(5)
        ]
    );
}

#[test]
fn malformed_and_idle() {
    let mut s = sample();
    for (id, parent) in [(0, 0), (1, 0), (9, 10), (10, 9), (11, 99), (12, 12)] {
        s.nodes.push(Node {
            id,
            parent,
            ..Node::default()
        });
    }
    s.focus = 99;
    let f = Frame::new(s);
    assert_eq!(f.snapshot.nodes, sample().nodes);
    assert_eq!(f.snapshot.focus, 0);
    let mut a = Access::new(HWND::default(), |_, _| {});
    assert!(!a.wanted());
    a.root.get_or_init(|| provider::root(&a.state));
    a.last_poll.set(Some(Instant::now()));
    assert!(a.wanted());
    a.last_active.set(Instant::now() - Duration::from_secs(31));
    assert!(!a.wanted());
    a.root.take();
}

thread_local! {static WINDOW:OnceCell<Access>=const{OnceCell::new()};}
unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_GETOBJECT {
        if let Some(result) = WINDOW.with(|cell| {
            let access = cell.get()?;
            let response = access.answer(w, l)?;
            Some(response)
        }) {
            return result;
        }
    }
    DefWindowProcW(hwnd, msg, w, l)
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

unsafe fn window(
    ready: mpsc::Sender<isize>,
    actions: mpsc::Sender<(u64, Do)>,
    commands: mpsc::Receiver<Snapshot>,
) -> Result<()> {
    CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    let _apt = Apartment;
    let class = WNDCLASSW {
        lpfnWndProc: Some(procedure),
        hInstance: GetModuleHandleW(None)?.into(),
        lpszClassName: w!("AccessTestWindow"),
        ..Default::default()
    };
    assert_ne!(RegisterClassW(&class), 0);
    let hwnd = CreateWindowExW(
        WS_EX_NOACTIVATE,
        class.lpszClassName,
        w!("Example"),
        WS_POPUP,
        40,
        50,
        400,
        300,
        None,
        None,
        Some(class.hInstance),
        None,
    )?;
    let access = WINDOW.with(|cell| {
        let a = cell.get_or_init(|| {
            Access::new(hwnd, move |id, op| {
                let _ = actions.send((id, op));
            })
        });
        assert!(!a.wanted());
        a.state.clone()
    });
    ready.send(hwnd.0 as isize).unwrap();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&msg);
        }
        match commands.recv_timeout(Duration::from_millis(2)) {
            Ok(s) => WINDOW.with(|cell| cell.get().unwrap().update(s)),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            _ => {}
        }
    }
    assert!(!IsWindowVisible(hwnd).as_bool());
    WINDOW.with(|cell| cell.get().unwrap().close());
    assert!(access.closed.load(Ordering::Acquire));
    DestroyWindow(hwnd)?;
    UnregisterClassW(class.lpszClassName, Some(class.hInstance))?;
    Ok(())
}

unsafe fn client() -> Result<()> {
    CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
    let _apt = Apartment;
    let (ready, rx) = mpsc::channel();
    let (tx, actions) = mpsc::channel();
    let (commands, updates) = mpsc::channel();
    let ui = thread::spawn(move || window(ready, tx, updates));
    let hwnd = HWND(rx.recv_timeout(Duration::from_secs(2)).unwrap() as _);
    {
        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        let root = automation.ElementFromHandle(hwnd)?;
        commands.send(sample()).unwrap();
        let walker = automation.RawViewWalker()?;
        let start = Instant::now();
        let list = loop {
            match walker.GetFirstChildElement(&root) {
                Ok(element) => break element,
                Err(_) if start.elapsed() < Duration::from_secs(1) => {
                    thread::sleep(Duration::from_millis(5))
                }
                Err(e) => return Err(e),
            }
        };
        assert_eq!(list.CurrentName()?.to_string(), "Files");
        let item = walker.GetFirstChildElement(&list)?;
        assert_eq!(item.CurrentName()?.to_string(), "Folder");
        assert!(item.CurrentHasKeyboardFocus()?.as_bool());
        let selection = list
            .GetCurrentPatternAs::<IUIAutomationSelectionPattern>(UIA_SelectionPatternId)?
            .GetCurrentSelection()?;
        assert_eq!(selection.Length()?, 1);
        assert_eq!(
            selection.GetElement(0)?.CurrentName()?.to_string(),
            "Folder"
        );
        let button = walker.GetNextSiblingElement(&list)?;
        assert_eq!(
            walker
                .GetPreviousSiblingElement(&button)?
                .CurrentName()?
                .to_string(),
            "Files"
        );
        assert_eq!(button.CurrentName()?.to_string(), "Open");
        let mut p = POINT::default();
        ClientToScreen(hwnd, &mut p).ok()?;
        assert_eq!(
            button.CurrentBoundingRectangle()?,
            RECT {
                left: p.x + 10,
                top: p.y + 20,
                right: p.x + 80,
                bottom: p.y + 45
            }
        );
        let check = walker.GetNextSiblingElement(&button)?;
        let edit = walker.GetNextSiblingElement(&check)?;
        assert!(button.GetCurrentPattern(UIA_TogglePatternId).is_err());
        button
            .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)?
            .Invoke()?;
        check
            .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)?
            .Toggle()?;
        edit.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)?
            .SetValue(&"query".into())?;
        item.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)?
            .Select()?;
        item.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
            UIA_ExpandCollapsePatternId,
        )?
        .Expand()?;
        let zoom = walker.GetNextSiblingElement(&edit)?;
        let slider =
            zoom.GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(UIA_RangeValuePatternId)?;
        assert_eq!(slider.CurrentValue()?, 25.);
        slider.SetValue(80.)?;
        let progress = walker.GetNextSiblingElement(&zoom)?;
        assert!(progress
            .GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(UIA_RangeValuePatternId)?
            .CurrentIsReadOnly()?
            .as_bool());
        let text = walker.GetNextSiblingElement(&progress)?;
        assert!(text
            .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)?
            .CurrentIsReadOnly()?
            .as_bool());
        for expected in [
            (3, Do::Press),
            (4, Do::Press),
            (5, Do::Type("query".into())),
            (2, Do::Select),
            (2, Do::Expand(true)),
            (6, Do::Slide(0.8)),
        ] {
            assert_eq!(
                actions.recv_timeout(Duration::from_secs(1)).unwrap(),
                expected
            );
        }
        commands.send(Snapshot::default()).unwrap();
        let start = Instant::now();
        while button.CurrentName().is_ok() {
            assert!(start.elapsed() < Duration::from_secs(1));
            thread::sleep(Duration::from_millis(5))
        }
    }
    drop(commands);
    ui.join().unwrap()
}

#[test]
fn direct_fragments() -> Result<()> {
    let state = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    let callback = state.clone();
    let a = Access::new(HWND::default(), move |_, _| {
        let shared = callback.get().unwrap().upgrade().unwrap();
        assert!(shared.frame.try_write().is_ok());
    });
    state.set(Arc::downgrade(&a.state)).unwrap();
    let root = provider::root(&a.state);
    let fragment: IRawElementProviderFragmentRoot = root.cast()?;
    let id = 0x1234_5678_ffff_ffff;
    let mut s = Snapshot {
        focus: id,
        ..Default::default()
    };
    s.nodes.push(Node {
        id,
        role: Role::Slider,
        enabled: true,
        focus: true,
        value: "NaN".into(),
        ..Default::default()
    });
    *a.state.frame.write().unwrap() = Arc::new(Frame::new(s));
    unsafe {
        let focused = fragment.GetFocus()?;
        let runtime = focused.GetRuntimeId()?;
        for (index, expected) in [UiaAppendRuntimeId as i32, 0x12345678, -1]
            .into_iter()
            .enumerate()
        {
            let mut actual = 0i32;
            SafeArrayGetElement(
                runtime,
                &(index as i32),
                std::ptr::from_mut(&mut actual).cast(),
            )?;
            assert_eq!(actual, expected);
        }
        SafeArrayDestroy(runtime)?;
        focused.SetFocus()?;
        let range: IRangeValueProvider = focused.cast()?;
        assert_eq!(range.Value()?, 0.);
        assert!(range.SetValue(f64::NAN).is_err());
        *a.state.frame.write().unwrap() = Arc::new(Frame::new(Snapshot::default()));
        assert_eq!(
            range.Value().unwrap_err().code().0 as u32,
            UIA_E_ELEMENTNOTAVAILABLE
        );
    }
    Ok(())
}

#[test]
fn hidden_window() {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(unsafe { client() });
    });
    rx.recv_timeout(Duration::from_secs(6)).unwrap().unwrap();
}
