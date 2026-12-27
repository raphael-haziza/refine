// Reading and replacing the selection of another app, through the clipboard and synthetic
// shortcuts, always giving the user's own clipboard back.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::Memory::*;

use crate::win::*;

const CF_UNICODETEXT: u32 = 13;
pub const TIMER_RESTORE: usize = 1;

/// The clipboard's contents: each format with its bytes.
type ClipData = Vec<(u32, Vec<u8>)>;

// The user's clipboard, to put back once the app has read our paste, and the clipboard's
// sequence number after that paste.
thread_local! { static PENDING: RefCell<Option<(ClipData, u32)>> = const { RefCell::new(None) }; }

/// Sleeps on the main thread while still answering messages other apps *send* to us (posted
/// ones wait). This matters: after we write the clipboard our window owns it, so the next app
/// to copy anything sends us WM_DESTROYCLIPBOARD and blocks until we answer. A plain sleep here
/// stalled the target's own Ctrl+C until our wait had given up.
pub fn wait(ms: u64) {
    unsafe {
        let mut msg: MSG = zeroed();
        PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
    }
    std::thread::sleep(Duration::from_millis(ms));
}

/// Waits (up to 1.5 s) for the modifiers to come up: Ctrl+C while Win is still held would be
/// Win+Ctrl+C. False if they stay down.
pub unsafe fn wait_keys_up() -> bool {
    let t = Instant::now();
    while [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN].iter().any(|&k| GetAsyncKeyState(k as i32) < 0) {
        if t.elapsed() > Duration::from_millis(1500) { return false; }
        wait(10);
    }
    true
}

/// The user's own clipboard, to put back later: what is on it now, or, when our last paste is
/// still there, what it replaced (true). None when another app keeps the clipboard locked.
unsafe fn user_clipboard(main: HWND) -> Option<(ClipData, bool)> {
    let seq = GetClipboardSequenceNumber();
    if let Some((saved, _)) = PENDING.with(|p| p.borrow_mut().take_if(|p| p.1 == seq)) {
        KillTimer(main, TIMER_RESTORE);
        return Some((saved, true));
    }
    clipboard_save(main).map(|c| (c, false))
}

/// The copy shortcut `hwnd` takes: Ctrl+C, but Ctrl+Insert in terminals, where Ctrl+C with
/// nothing selected would interrupt the running program.
unsafe fn copy_key(hwnd: HWND) -> u16 {
    let mut b = [0u16; 64];
    let n = GetClassNameW(hwnd, b.as_mut_ptr(), b.len() as i32) as usize;
    let class = String::from_utf16_lossy(&b[..n]);
    if ["ConsoleWindowClass", "CASCADIA_HOSTING_WINDOW_CLASS", "mintty", "org.wezfurlong.wezterm"].contains(&class.as_str()) { VK_INSERT } else { b'C' as u16 }
}

/// Copies the selection with a synthetic copy shortcut, waiting up to `timeout_ms` for the app to
/// write the clipboard, then puts the user's clipboard back. None when nothing was copied
/// (usually: nothing selected), keys stay held, or the clipboard is locked.
pub unsafe fn copy_selection(main: HWND, timeout_ms: u64) -> Option<String> {
    if !wait_keys_up() { return None; }
    let Some((saved, ours)) = user_clipboard(main) else { log("copy: another app holds the clipboard"); return None };
    let seq = GetClipboardSequenceNumber();
    let sent = send_chord(copy_key(GetForegroundWindow()));
    // Browsers and Electron apps write the clipboard in several steps: wait until it carries
    // text and has stopped changing for 40 ms, or reading it races the copy.
    let t = Instant::now();
    let (mut last, mut changed) = (seq, Instant::now());
    loop {
        let now = GetClipboardSequenceNumber();
        if now != last { (last, changed) = (now, Instant::now()); }
        let settled = now != seq && changed.elapsed() >= Duration::from_millis(40);
        if settled && IsClipboardFormatAvailable(CF_UNICODETEXT as u32) != 0 { break; }
        if t.elapsed() > Duration::from_millis(timeout_ms) { break; }
        wait(5);
    }
    if GetClipboardSequenceNumber() == seq {
        log(&format!("copy: the app copied nothing (no selection?) sent={sent} {}", focus_info()));
        if ours { clipboard_restore(main, &saved); }
        return None;
    }
    let text = clipboard_text(main);
    if text.is_none() { log("copy: the clipboard changed but holds no text"); }
    clipboard_restore(main, &saved);
    text
}

/// Replaces the selection with `text` (Ctrl+V); the user's clipboard comes back shortly after.
/// False when another app holds the clipboard.
pub unsafe fn paste(main: HWND, text: &str) -> bool {
    let Some((saved, _)) = user_clipboard(main) else { log("paste: another app holds the clipboard"); return false };
    if !clipboard_set_text(main, text) { return false; }
    let seq = GetClipboardSequenceNumber();
    send_chord(b'V' as u16);
    PENDING.with(|p| *p.borrow_mut() = Some((saved, seq)));
    SetTimer(main, TIMER_RESTORE, 600, None); // the target app reads the clipboard asynchronously
    true
}

/// TIMER_RESTORE: puts the user's clipboard back, unless something else wrote to it since.
pub unsafe fn restore_after_paste(main: HWND) {
    KillTimer(main, TIMER_RESTORE);
    if let Some((saved, seq)) = PENDING.with(|p| p.borrow_mut().take()) {
        if GetClipboardSequenceNumber() == seq { clipboard_restore(main, &saved); }
    }
}

unsafe fn send_keys(keys: &[(u16, bool)]) -> u32 {
    let inputs: Vec<INPUT> = keys.iter().map(|&(vk, up)| {
        let mut i: INPUT = zeroed();
        i.r#type = INPUT_KEYBOARD;
        i.Anonymous.ki.wVk = vk;
        i.Anonymous.ki.dwFlags = if up { KEYEVENTF_KEYUP } else { 0 } | if vk == VK_INSERT { KEYEVENTF_EXTENDEDKEY } else { 0 };
        i
    }).collect();
    SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32)
}

pub unsafe fn send_chord(key: u16) -> u32 {
    send_keys(&[(VK_CONTROL, false), (key, false), (key, true), (VK_CONTROL, true)])
}

/// Where the keyboard is right now, for the log: foreground window class and title, the focused
/// control's class, and whether a menu is active.
unsafe fn focus_info() -> String {
    let class = |h: HWND| {
        let mut b = [0u16; 128];
        let n = GetClassNameW(h, b.as_mut_ptr(), b.len() as i32) as usize;
        String::from_utf16_lossy(&b[..n])
    };
    let fg = GetForegroundWindow();
    let mut title = [0u16; 80];
    let n = GetWindowTextW(fg, title.as_mut_ptr(), title.len() as i32) as usize;
    let mut gi: GUITHREADINFO = zeroed();
    gi.cbSize = size_of::<GUITHREADINFO>() as u32;
    GetGUIThreadInfo(GetWindowThreadProcessId(fg, null_mut()), &mut gi);
    format!("fg={} '{}' focus={} flags={:#x} menu_owner={}", class(fg), String::from_utf16_lossy(&title[..n]),
        class(gi.hwndFocus), gi.flags, !gi.hwndMenuOwner.is_null())
}

unsafe fn open_clipboard(hwnd: HWND) -> bool {
    for _ in 0..25 {
        if OpenClipboard(hwnd) != 0 { return true; }
        wait(10);
    }
    false
}

// Copies every memory-backed format; None when another app keeps the clipboard locked. GDI-handle
// formats are skipped; Windows rebuilds bitmaps from CF_DIB when the clipboard is restored.
unsafe fn clipboard_save(hwnd: HWND) -> Option<ClipData> {
    let mut out = Vec::new();
    if !open_clipboard(hwnd) { return None; }
    let mut fmt = 0;
    loop {
        fmt = EnumClipboardFormats(fmt);
        if fmt == 0 { break; }
        if matches!(fmt, 2 | 3 | 9 | 14 | 0x80 | 0x82 | 0x83 | 0x8E) || (0x300..=0x3FF).contains(&fmt) { continue; }
        let h = GetClipboardData(fmt);
        if h.is_null() { continue; }
        let p = GlobalLock(h) as *const u8;
        if p.is_null() { continue; }
        out.push((fmt, std::slice::from_raw_parts(p, GlobalSize(h)).to_vec()));
        GlobalUnlock(h);
    }
    CloseClipboard();
    Some(out)
}

unsafe fn put(fmt: u32, data: &[u8]) {
    let h = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1));
    if h.is_null() { return; }
    std::ptr::copy_nonoverlapping(data.as_ptr(), GlobalLock(h) as *mut u8, data.len());
    GlobalUnlock(h);
    SetClipboardData(fmt, h);
}

// Keeps our own writes out of Win+V clipboard history and cloud sync.
unsafe fn hide_from_history() {
    for name in ["ExcludeClipboardContentFromMonitorProcessing", "CanIncludeInClipboardHistory", "CanUploadToCloudClipboard"] {
        put(RegisterClipboardFormatW(w(name).as_ptr()), &0u32.to_le_bytes());
    }
}

unsafe fn clipboard_restore(hwnd: HWND, saved: &[(u32, Vec<u8>)]) {
    if !open_clipboard(hwnd) { return; }
    EmptyClipboard();
    for (fmt, data) in saved { put(*fmt, data); }
    hide_from_history();
    CloseClipboard();
}

pub unsafe fn clipboard_set_text(hwnd: HWND, text: &str) -> bool {
    if !open_clipboard(hwnd) { return false; }
    EmptyClipboard();
    let bytes: Vec<u8> = w(text).iter().flat_map(|c| c.to_le_bytes()).collect();
    put(CF_UNICODETEXT, &bytes);
    hide_from_history();
    CloseClipboard();
    true
}

pub unsafe fn clipboard_text(hwnd: HWND) -> Option<String> {
    if !open_clipboard(hwnd) { return None; }
    let h = GetClipboardData(CF_UNICODETEXT);
    let mut out = None;
    if !h.is_null() {
        let p = GlobalLock(h) as *const u16;
        if !p.is_null() {
            let n = GlobalSize(h) / 2;
            let s = std::slice::from_raw_parts(p, n);
            let end = s.iter().position(|&c| c == 0).unwrap_or(n);
            out = Some(String::from_utf16_lossy(&s[..end]));
            GlobalUnlock(h);
        }
    }
    CloseClipboard();
    out
}
