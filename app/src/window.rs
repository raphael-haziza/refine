// The text visible in a window, read the way a screen reader does: no capture, no keys. P looks
// there before it asks its question (see job.rs), unless the tray menu's "Use window text" is off.

use std::ffi::c_void;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use windows_sys::core::{GUID, HRESULT};
use windows_sys::Win32::System::Com::*;
use windows_sys::Win32::UI::Accessibility::*;

use crate::win::*;

const SETTING: &str = "WindowText";
/// The end is kept: in a conversation, that is the latest exchange.
const MAX_CHARS: usize = 6_000;
/// Browsers and apps built on them expose their text only a moment after they are first asked.
const PATIENCE: Duration = Duration::from_millis(900);

/// On unless it was turned off.
pub fn enabled() -> bool { reg_string(SETTINGS, SETTING).as_deref() != Some("off") }

pub fn set_enabled(on: bool) { reg_set(SETTINGS, SETTING, if on { "on" } else { "off" }); }

/// Asks the window for its text without waiting, so that it is ready when `visible_text` needs it.
pub fn wake(hwnd: isize) { std::thread::spawn(move || unsafe { read(hwnd) }); }

/// The text on screen in the window, one piece per line; None when it shows nothing in time. The
/// reading has its own thread because an app that hangs would block it for much longer.
pub fn visible_text(hwnd: isize) -> Option<String> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let start = Instant::now();
        while start.elapsed() < PATIENCE {
            if let Some(t) = unsafe { read(hwnd) }.filter(|t| !t.is_empty()) { let _ = tx.send(t); return; }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    rx.recv_timeout(PATIENCE).ok()
}

/// Joins the pieces, without the repeats that nested elements give, and keeps the end.
fn join(pieces: impl Iterator<Item = String>) -> String {
    let mut lines: Vec<String> = Vec::new();
    for p in pieces {
        let p = p.trim();
        if !p.is_empty() && lines.last().is_none_or(|l| l != p) { lines.push(p.to_string()); }
    }
    let all = lines.join("\n");
    let extra = all.chars().count().saturating_sub(MAX_CHARS);
    all.chars().skip(extra).collect()
}

// ---------------------------------------------------------------- UI Automation
// windows-sys has no COM interfaces, so methods are called by their place in the interface, as
// listed in the Windows SDK's UIAutomationClient.h.

const IID_IUIAUTOMATION: GUID = GUID::from_u128(0x30cbe57d_d9d0_452a_ab13_7ac5ac4825ee);

type Ptr = *mut c_void;

struct Com(Ptr);
impl Drop for Com { fn drop(&mut self) { unsafe { self.method::<unsafe extern "system" fn(Ptr) -> u32>(2)(self.0); } } }
impl Com {
    unsafe fn method<F: Copy>(&self, place: usize) -> F { std::mem::transmute_copy(&*(*(self.0 as *const *const Ptr)).add(place)) }
}

/// The object a call gives through its last argument, if it succeeded.
unsafe fn made(call: impl FnOnce(*mut Ptr) -> HRESULT) -> Option<Com> {
    let mut p = null_mut();
    (call(&mut p) >= 0 && !p.is_null()).then_some(Com(p))
}

/// A VARIANT holding a VT_I4 or a VT_BOOL.
#[repr(C)]
#[derive(Clone, Copy)]
struct Variant { kind: u64, value: i64, rest: i64 }

unsafe fn read(hwnd: isize) -> Option<String> {
    if CoInitializeEx(null(), COINIT_MULTITHREADED as u32) < 0 { return None; }
    let text = read_elements(hwnd as HWND);
    CoUninitialize();
    text
}

unsafe fn read_elements(hwnd: HWND) -> Option<String> {
    type New = unsafe extern "system" fn(Ptr, *mut Ptr) -> HRESULT;
    type FromHandle = unsafe extern "system" fn(Ptr, HWND, *mut Ptr) -> HRESULT;
    type Property = unsafe extern "system" fn(Ptr, i32, Variant, *mut Ptr) -> HRESULT;
    type And = unsafe extern "system" fn(Ptr, Ptr, Ptr, *mut Ptr) -> HRESULT;
    type Set = unsafe extern "system" fn(Ptr, i32) -> HRESULT;
    type FindAll = unsafe extern "system" fn(Ptr, i32, Ptr, Ptr, *mut Ptr) -> HRESULT;
    type Length = unsafe extern "system" fn(Ptr, *mut i32) -> HRESULT;
    type Get = unsafe extern "system" fn(Ptr, i32, *mut Ptr) -> HRESULT;
    type Name = unsafe extern "system" fn(Ptr, *mut *const u16) -> HRESULT;

    let ui = made(|p| CoCreateInstance(&CUIAutomation, null_mut(), CLSCTX_INPROC_SERVER, &IID_IUIAUTOMATION, p))?;
    let window = made(|p| ui.method::<FromHandle>(6)(ui.0, hwnd, p))?;
    let is = |property, kind, value| made(|p| ui.method::<Property>(23)(ui.0, property, Variant { kind, value, rest: 0 }, p));
    let text = is(UIA_ControlTypePropertyId, 3, UIA_TextControlTypeId as i64)?;
    let on_screen = is(UIA_IsOffscreenPropertyId, 11, 0)?;
    let both = made(|p| ui.method::<And>(25)(ui.0, text.0, on_screen.0, p))?;
    // All the names come with the search: asking each element would be one round trip apiece.
    let cache = made(|p| ui.method::<New>(20)(ui.0, p))?;
    cache.method::<Set>(3)(cache.0, UIA_NamePropertyId);
    cache.method::<Set>(11)(cache.0, 0); // AutomationElementMode_None
    let found = made(|p| window.method::<FindAll>(8)(window.0, TreeScope_Descendants, both.0, cache.0, p))?;
    let mut n = 0;
    found.method::<Length>(3)(found.0, &mut n);
    Some(join((0..n).filter_map(|i| {
        let e = made(|p| found.method::<Get>(4)(found.0, i, p))?;
        let mut name = null();
        if e.method::<Name>(55)(e.0, &mut name) < 0 || name.is_null() { return None; }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(name, SysStringLen(name) as usize));
        SysFreeString(name);
        Some(s)
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_joined() {
        assert_eq!(join(["  a ", "a", "", "b", "a"].iter().map(|s| s.to_string())), "a\nb\na");
        let long = join([format!("é{}", "x".repeat(MAX_CHARS)), "end".into()].into_iter());
        assert_eq!((long.chars().count(), long.ends_with("x\nend")), (MAX_CHARS, true));
    }

    // Shows a small window for a moment: `cargo test -- --ignored window_is_read --nocapture`. With
    // REFINE_HWND set, it also prints how much text that window gives, never the text.
    #[test] #[ignore]
    fn window_is_read() {
        let (tx, rx) = channel();
        std::thread::spawn(move || unsafe {
            let new = |class: &str, text: &str, style, y, parent| CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_TOPMOST, w(class).as_ptr(), w(text).as_ptr(), style | WS_VISIBLE, 0, y, 300, 40, parent, null_mut(), null_mut(), null());
            let top = new("STATIC", "outer", WS_POPUP, 0, null_mut());
            new("STATIC", "the export button is grey", WS_CHILD, 0, top);
            CreateWindowExW(0, w("STATIC").as_ptr(), w("not shown").as_ptr(), WS_CHILD, 0, 0, 9, 9, top, null_mut(), null_mut(), null());
            tx.send(top as isize).unwrap();
            let mut msg: MSG = zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 { DispatchMessageW(&msg); }
        });
        let text = visible_text(rx.recv().unwrap()).unwrap();
        assert!(text.contains("the export button is grey") && !text.contains("not shown"), "{text}");
        if let Some(h) = std::env::var("REFINE_HWND").ok().and_then(|h| h.parse().ok()) {
            for _ in 0..3 { let t = Instant::now(); println!("{:?} characters in {:?}", visible_text(h).map(|t| t.chars().count()), t.elapsed()); }
        }
    }
}
