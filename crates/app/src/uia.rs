//! UI Automation client on a dedicated MTA thread.
//!
//! UIA calls go into other processes and can block on a busy or hung app,
//! so they never run on the UI thread or inside the keyboard hook: callers
//! hand a closure to the UIA thread and wait with a timeout. The thread and
//! UIAutomationCore are only loaded the first time an adapter needs them.

use std::sync::mpsc::{Sender, channel, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::UI::Accessibility::*;
use windows::core::{BSTR, Interface, VARIANT};

type Job = Box<dyn FnOnce(&IUIAutomation) + Send>;

static TX: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();

fn sender() -> Sender<Job> {
    TX.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        std::thread::Builder::new()
            .name("uia".into())
            .spawn(move || {
                // SAFETY: per-thread COM initialisation; objects stay on this thread.
                let automation: Option<IUIAutomation> = unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).or_else(|_| CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)).ok()
                };
                if let Some(a2) = automation.as_ref().and_then(|a| a.cast::<IUIAutomation2>().ok()) {
                    // SAFETY: plain setters on our automation object.
                    unsafe {
                        let _ = a2.SetConnectionTimeout(1500);
                        let _ = a2.SetTransactionTimeout(2000);
                    }
                }
                while let Ok(job) = rx.recv() {
                    if let Some(a) = &automation {
                        job(a);
                    }
                }
            })
            .expect("spawn UIA thread");
        Mutex::new(tx)
    })
    .lock()
    .unwrap()
    .clone()
}

/// Run `f` on the UIA thread and wait at most `timeout` for its answer.
pub fn call<R: Send + 'static>(timeout: Duration, f: impl FnOnce(&IUIAutomation) -> Option<R> + Send + 'static) -> Option<R> {
    let (tx, rx) = sync_channel(1);
    sender()
        .send(Box::new(move |a| {
            let _ = tx.send(f(a));
        }))
        .ok()?;
    rx.recv_timeout(timeout).ok().flatten()
}

/// Run `f` on the UIA thread without waiting.
pub fn spawn(f: impl FnOnce(&IUIAutomation) + Send + 'static) {
    let _ = sender().send(Box::new(f));
}

// ---------------------------------------------------------------- helpers (UIA thread)

pub fn element(a: &IUIAutomation, hwnd: isize) -> Option<IUIAutomationElement> {
    // SAFETY: plain UIA query.
    unsafe { a.ElementFromHandle(HWND(hwnd as *mut _)).ok() }
}

fn condition(a: &IUIAutomation, prop: UIA_PROPERTY_ID, value: &str) -> Option<IUIAutomationCondition> {
    // SAFETY: plain UIA object creation.
    unsafe { a.CreatePropertyCondition(prop, &VARIANT::from(BSTR::from(value))).ok() }
}

fn find(a: &IUIAutomation, parent: &IUIAutomationElement, scope: TreeScope, prop: UIA_PROPERTY_ID, value: &str) -> Option<IUIAutomationElement> {
    let c = condition(a, prop, value)?;
    // SAFETY: plain UIA query (a null result maps to an error).
    unsafe { parent.FindFirst(scope, &c).ok() }
}

pub fn child_by_id(a: &IUIAutomation, parent: &IUIAutomationElement, id: &str) -> Option<IUIAutomationElement> {
    find(a, parent, TreeScope_Children, UIA_AutomationIdPropertyId, id)
}

pub fn child_by_class(a: &IUIAutomation, parent: &IUIAutomationElement, class: &str) -> Option<IUIAutomationElement> {
    find(a, parent, TreeScope_Children, UIA_ClassNamePropertyId, class)
}

pub fn descendant_by_class(a: &IUIAutomation, parent: &IUIAutomationElement, class: &str) -> Option<IUIAutomationElement> {
    find(a, parent, TreeScope_Descendants, UIA_ClassNamePropertyId, class)
}

pub fn children_by_class(a: &IUIAutomation, parent: &IUIAutomationElement, class: &str) -> Vec<IUIAutomationElement> {
    let Some(c) = condition(a, UIA_ClassNamePropertyId, class) else { return Vec::new() };
    // SAFETY: plain UIA queries.
    unsafe {
        let Ok(all) = parent.FindAll(TreeScope_Children, &c) else { return Vec::new() };
        (0..all.Length().unwrap_or(0)).filter_map(|i| all.GetElement(i).ok()).collect()
    }
}

pub fn class_name(e: &IUIAutomationElement) -> String {
    // SAFETY: plain UIA property read.
    unsafe { e.CurrentClassName().map(|b| b.to_string()).unwrap_or_default() }
}

/// Text of an edit-like element: Value pattern, else the Text pattern.
pub fn text(e: &IUIAutomationElement) -> Option<String> {
    // SAFETY: plain UIA pattern queries.
    unsafe {
        if let Ok(v) = e.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) {
            if let Ok(s) = v.CurrentValue() {
                return Some(s.to_string());
            }
        }
        let t = e.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId).ok()?;
        Some(t.DocumentRange().ok()?.GetText(-1).ok()?.to_string())
    }
}

/// Replace the text of an edit-like element through its Value pattern.
pub fn set_text(e: &IUIAutomationElement, s: &str) -> bool {
    // SAFETY: plain UIA pattern call.
    unsafe { e.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId).and_then(|v| v.SetValue(&BSTR::from(s))).is_ok() }
}

pub fn focus(e: &IUIAutomationElement) -> bool {
    // SAFETY: plain UIA call.
    unsafe { e.SetFocus().is_ok() }
}

/// Whether the point (already known to be over a shell item view) is empty
/// space rather than an item, a group title, a column header or a rename
/// box: the element there is the list, a pane, or — when the view has not
/// built its UI Automation tree yet — the window itself.
pub fn is_blank_at(a: &IUIAutomation, x: i32, y: i32) -> Option<bool> {
    // SAFETY: plain UIA queries.
    unsafe {
        let e = a.ElementFromPoint(windows::Win32::Foundation::POINT { x, y }).ok()?;
        let t = e.CurrentControlType().ok()?;
        Some(t == UIA_ListControlTypeId || t == UIA_PaneControlTypeId || t == UIA_WindowControlTypeId)
    }
}

/// Centre of the first list item under `hwnd` (self-tests).
pub fn first_item_center(a: &IUIAutomation, hwnd: isize) -> Option<(i32, i32)> {
    let root = element(a, hwnd)?;
    // SAFETY: plain UIA queries.
    unsafe {
        let c = a.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(UIA_ListItemControlTypeId.0)).ok()?;
        let item = root.FindFirst(TreeScope_Descendants, &c).ok()?;
        let r = item.CurrentBoundingRectangle().ok()?;
        Some(((r.left + r.right) / 2, (r.top + r.bottom) / 2))
    }
}

/// Control type id and class name at a screen point (diagnostics).
pub fn control_type_at(a: &IUIAutomation, x: i32, y: i32) -> Option<(i32, String)> {
    // SAFETY: plain UIA queries.
    unsafe {
        let e = a.ElementFromPoint(windows::Win32::Foundation::POINT { x, y }).ok()?;
        Some((e.CurrentControlType().ok()?.0, class_name(&e)))
    }
}

/// Load UI Automation ahead of its first use.
pub fn warm() {
    spawn(|a| {
        // SAFETY: plain UIA query.
        let _ = unsafe { a.GetRootElement() };
    });
}

/// Connect to the item view of a folder window ahead of a click in it (the
/// first query into a process is the slow one).
pub fn preconnect(window: HWND) {
    let Some(view) = crate::shellwin::find_descendant(window, "SHELLDLL_DefView").and_then(|v| crate::shellwin::find_descendant(v, "DirectUIHWND")) else { return };
    let key = view.0 as isize;
    spawn(move |a| {
        if let Some(e) = element(a, key) {
            // SAFETY: plain UIA property read (establishes the connection).
            let _ = unsafe { e.CurrentControlType() };
        }
    });
}
