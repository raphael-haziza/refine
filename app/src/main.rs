// Refine: select a prompt anywhere, press Win+Ctrl, then P (refine it into precise English) or C
// (type your own instruction in a small bar), and the selection is replaced in place by Claude's
// result; Z undoes it. The rest of the UI is a four-dot indicator by the pointer while it works, and a
// tray icon.
#![windows_subsystem = "windows"]

mod bar;

use std::cell::{Cell, RefCell};
use std::f32::consts::PI;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::DwmFlush;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::LibraryLoader::*;
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Threading::{AttachThreadInput, CreateEventW, CreateMutexW, GetCurrentThreadId, OpenProcess,
    QueryFullProcessImageNameW, SetEvent, INFINITE, PROCESS_QUERY_LIMITED_INFORMATION};
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

// Opus in fast mode at low effort: faster than Sonnet with thinking off (about 0.9 s short,
// 3 s long) and scored as well on the prompt eval. Its brief thinking counts toward max_tokens.
const MODEL: &str = "claude-opus-5-5";
// One system prompt per mode, picked by the key pressed after Win+Ctrl (see Leader).
const PROMPTS: [&str; 2] = [
    include_str!("system_prompt.txt"), // P: refine into precise English, shaped as a good prompt
    include_str!("custom.txt"),        // C: the owner's own instruction, typed in the bar
];
const CUSTOM: usize = 1;
const MODE_KEYS: [u8; 2] = [b'P', b'C']; // index = PROMPTS index
// Leader action past the modes: Z undoes the last rewrite.
const UNDO: usize = 2;
const UNDO_KEY: u8 = b'Z';
const LEADER_TIMEOUT: Duration = Duration::from_secs(2);
const KEY_VAR: &str = "REFINE_ANTHROPIC_KEY";
const MAX_CHARS: usize = 20_000;
// A finished result waits this long for its window to come back, then it is dropped.
const RESULT_TTL: Duration = Duration::from_secs(600);

const WM_APP_RESULT: u32 = WM_APP + 1; // wParam = job, lParam = Box<Result<String, String>>
const WM_APP_TRAY: u32 = WM_APP + 2;
const WM_APP_CANCEL: u32 = WM_APP + 3;
const WM_APP_TRIGGER: u32 = WM_APP + 4; // wParam = mode index
const WM_APP_ARMED: u32 = WM_APP + 5;
const WM_APP_DISARM: u32 = WM_APP + 6;
const WM_APP_BAR_DONE: u32 = WM_APP + 7; // close the instruction bar
const WM_APP_BAR_SEND: u32 = WM_APP + 8; // wParam = 1 to ask, 0 to let Claude choose
const WM_APP_BAR_DELTA: u32 = WM_APP + 9; // wParam = stream, lParam = Box<String>
const WM_APP_BAR_END: u32 = WM_APP + 10; // wParam = stream, lParam = Box<Result<String, String>>
const WM_APP_BAR_CHIP: u32 = WM_APP + 11; // wParam = index of the clicked chip
const TIMER_RESTORE: usize = 1;
const TIMER_LEADER: usize = 2;
const CF_UNICODETEXT: u32 = 13;
const CMD_PAUSE: usize = 1;
const CMD_AUTOSTART: usize = 2;
const CMD_QUIT: usize = 3;
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

static MAIN: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(u32::MAX);
// The job waiting for Claude (0 = none): Esc clears it, and its request stops at the next fragment.
static ACTIVE_JOB: AtomicU64 = AtomicU64::new(0);
// The window holding our last paste while nothing was typed there since: only then is Ctrl+Z ours.
static PASTED_IN: AtomicIsize = AtomicIsize::new(0);
static KEY: OnceLock<String> = OnceLock::new();
// What the indicator shows, since when, and how far the dots were already merged when it
// started (so a result arriving mid-merge continues from there); None = hidden.
// WAKE is signalled on every change.
static INDICATOR: Mutex<Option<(Dot, Instant, f32)>> = Mutex::new(None);
static WAKE: AtomicIsize = AtomicIsize::new(0);
// Set when Win+Ctrl fires: the next key within LEADER_TIMEOUT picks the mode.
static ARMED_AT: Mutex<Option<Instant>> = Mutex::new(None);
// The running job's mode, so the indicator plays that mode's motion.
static WORK_MODE: AtomicUsize = AtomicUsize::new(0);
// Screen position the chip is pinned to instead of following the pointer: set when the
// instruction bar folds back into it, so the chip stays where the bar was; cleared once the
// indicator hides.
static PIN: Mutex<Option<(f32, f32)>> = Mutex::new(None);
// The last rewrite pasted into an app: for Undo and Explain.
static LAST: Mutex<Option<Last>> = Mutex::new(None);

struct Last { target: HWND, original: String, result: String, at: Instant }
unsafe impl Send for Last {}

#[derive(Clone, Copy, PartialEq)]
enum Dot { Ready, Working, Done, Parked, Cancel, Error }

// A job lives from the shortcut until its result is pasted (or parked on the clipboard).
// `result` is set once Claude answers; until then Esc cancels it.
struct Job { id: u64, target: HWND, original: String, lead: String, trail: String, result: Option<(String, Instant)> }

struct App {
    main: HWND,
    paused: bool,
    next_id: u64,
    job: Option<Job>,
    // Clipboard to put back once the app has read our paste, and the sequence number of our paste.
    pending_restore: Option<(ClipData, u32)>,
    icon: HICON,
    tip: String,
}

thread_local! { static APP: RefCell<Option<App>> = const { RefCell::new(None) }; }

// Every borrow is short: nothing below pumps messages while APP is borrowed.
fn with<R>(f: impl FnOnce(&mut App) -> R) -> R {
    APP.with(|a| f(a.borrow_mut().as_mut().expect("app")))
}

fn w(s: &str) -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() }

fn log(msg: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(std::env::temp_dir().join("refine.log")) {
        let _ = writeln!(f, "{:?} {msg}", std::time::SystemTime::now());
    }
}

fn main() {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // `refine.exe --demo-bar`: shows the instruction bar mid-screen for 2 s without taking
        // focus, for checking its look; it does nothing else.
        let demo = std::env::args().any(|a| a == "--demo-bar");
        if !demo {
            CreateMutexW(null(), 1, w("Local\\RefineSingleInstance").as_ptr());
            if GetLastError() == ERROR_ALREADY_EXISTS { return; }
        }

        let Some(key) = std::env::var(KEY_VAR).ok().filter(|k| !k.is_empty()).or_else(|| reg_string(r"Environment", KEY_VAR)) else {
            MessageBoxW(null_mut(), w("Set the REFINE_ANTHROPIC_KEY user environment variable to your Anthropic API key.").as_ptr(), w("Refine").as_ptr(), MB_OK | MB_ICONWARNING);
            return;
        };
        let _ = KEY.set(key);
        allow_dark_menus();

        let hinst = GetModuleHandleW(null());
        let main_cls = w("RefineMain");
        let mut wc: WNDCLASSW = zeroed();
        wc.hInstance = hinst;
        wc.lpfnWndProc = Some(main_proc);
        wc.lpszClassName = main_cls.as_ptr();
        RegisterClassW(&wc);

        let main = CreateWindowExW(0, main_cls.as_ptr(), w("Refine").as_ptr(), WS_POPUP, 0, 0, 0, 0, null_mut(), null_mut(), hinst, null());
        MAIN.store(main as isize, Ordering::SeqCst);
        TASKBAR_CREATED.store(RegisterWindowMessageW(w("TaskbarCreated").as_ptr()), Ordering::SeqCst);

        WAKE.store(CreateEventW(null(), 0, 0, null()) as isize, Ordering::SeqCst);
        let scale = GetDpiForSystem() as f32 / 96.0;
        std::thread::spawn(move || indicator_thread(scale));

        APP.with(|a| *a.borrow_mut() = Some(App {
            main, paused: false, next_id: 1, job: None,
            pending_restore: None,
            icon: null_mut(), tip: String::new(),
        }));
        SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, null_mut(), Some(on_foreground), 0, 0, WINEVENT_OUTOFCONTEXT);
        // The hook runs on its own thread so the main thread's short waits never stall system input.
        std::thread::spawn(|| {
            let hinst = GetModuleHandleW(null());
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_hook), hinst, 0);
            let mut msg: MSG = zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {}
        });
        if demo {
            bar::open(bar::Pending { target: null_mut(), text: String::new(), lead: String::new(), core: "demo".into(), trail: String::new(), app: String::new() },
                Some("make this sound more confident, and cut it to two sentences"));
            wait(2000);
            return;
        }
        refresh_tray(NIM_ADD);

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let mut nid = tray_data(main);
        Shell_NotifyIconW(NIM_DELETE, &mut nid);
    }
}

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_APP_TRIGGER => on_hotkey(wp),
        WM_APP_BAR_CHIP => bar::chip(wp),
        WM_APP_ARMED => {
            let busy = with(|a| a.paused || a.job.as_ref().is_some_and(|j| j.result.is_none()));
            if busy { *ARMED_AT.lock().unwrap() = None; } else {
                *PIN.lock().unwrap() = None;
                dot_show(Dot::Ready);
                SetTimer(hwnd, TIMER_LEADER, LEADER_TIMEOUT.as_millis() as u32, None);
            }
        }
        WM_APP_BAR_DONE => bar::finish(),
        WM_APP_BAR_SEND => bar::send(wp != 0),
        WM_APP_BAR_DELTA => bar::delta(wp as u64, *Box::from_raw(lp as *mut String)),
        WM_APP_BAR_END => bar::end(wp as u64, *Box::from_raw(lp as *mut Result<String, String>)),
        WM_APP_DISARM => { KillTimer(hwnd, TIMER_LEADER); dot_show(Dot::Cancel); }
        WM_TIMER if wp == TIMER_LEADER => {
            KillTimer(hwnd, TIMER_LEADER);
            let mut armed = ARMED_AT.lock().unwrap();
            if let Some(t) = *armed {
                // The timer can tick a little early, or belong to an earlier Win+Ctrl: wait the rest.
                let left = LEADER_TIMEOUT.saturating_sub(t.elapsed());
                if !left.is_zero() { SetTimer(hwnd, TIMER_LEADER, left.as_millis() as u32 + 1, None); }
                else { *armed = None; drop(armed); dot_show(Dot::Cancel); }
            }
        }
        WM_APP_RESULT => on_result(wp as u64, *Box::from_raw(lp as *mut Result<String, String>)),
        WM_APP_CANCEL => cancel_job(),
        WM_APP_TRAY if matches!(lp as u32, WM_RBUTTONUP | WM_LBUTTONUP) => tray_menu(),
        WM_TIMER if wp == TIMER_RESTORE => {
            KillTimer(hwnd, TIMER_RESTORE);
            if let Some((saved, seq)) = with(|a| a.pending_restore.take()) {
                // Only put the user's clipboard back if nothing else wrote to it since our paste.
                if GetClipboardSequenceNumber() == seq { clipboard_restore(hwnd, &saved); }
            }
        }
        // The taskbar switched between light and dark: redraw the tray icon in the matching ink.
        WM_SETTINGCHANGE => { refresh_tray(NIM_MODIFY); return DefWindowProcW(hwnd, msg, wp, lp); }
        // Explorer restarted: the tray icon must be added again.
        _ if msg == TASKBAR_CREATED.load(Ordering::SeqCst) => refresh_tray(NIM_ADD),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    0
}

// ---------------------------------------------------------------- the job

/// `action`: a mode (P/C) or UNDO.
unsafe fn on_hotkey(action: usize) {
    KillTimer(with(|a| a.main), TIMER_LEADER);
    let (main, busy) = with(|a| (a.main, a.paused || a.job.as_ref().is_some_and(|j| j.result.is_none())));
    // The waiting chip is up: every way out of here must end it, or it stays on screen.
    if bar::is_open() && action == CUSTOM { dot_hide(); return bar::focus(); }
    if busy || bar::is_open() { return dot_show(Dot::Cancel); }
    // A finished result still waiting for its window is dropped in favour of the new request.
    with(|a| a.job = None);
    if action == UNDO { return undo_last(); }
    let target = GetForegroundWindow();
    // No usable window in front, e.g. Refine's own hidden window right after its tray menu.
    if target.is_null() || target == main { log("copy: no app window in front"); return dot_show(Dot::Error); }
    // C works without a selection too: the result is then typed in at the cursor. It waits less
    // for a copy that may never come, so the bar opens quickly.
    let bar_open = action == CUSTOM;
    let text = match copy_selection(main, if bar_open { 450 } else { 900 }) {
        Some(t) => t,
        None if bar_open => String::new(),
        None => return dot_show(Dot::Error),
    };

    let (lead, core, trail) = split_ws(&text);
    if (core.is_empty() && !bar_open) || core.chars().count() > MAX_CHARS { log("copy: selection empty or too long"); return dot_show(Dot::Error); }
    let p = bar::Pending { target, lead: lead.to_string(), core: core.to_string(), trail: trail.to_string(), text, app: app_context(target) };
    if bar_open {
        // Ask for the instruction first; the job starts when the bar is sent.
        dot_show(Dot::Cancel);
        return bar::open(p, None);
    }
    start_job(p, action);
}

/// Undoes the last rewrite from anywhere: its app comes back to the front and gets Ctrl+Z. If
/// something was typed there since, Ctrl+Z would undo that instead, so the original text goes to
/// the clipboard for Ctrl+V.
unsafe fn undo_last() {
    let Some(last) = LAST.lock().unwrap().take().filter(|l| IsWindow(l.target) != 0) else {
        log("undo: nothing to undo");
        return dot_show(Dot::Error);
    };
    if GetForegroundWindow() != last.target { force_foreground(last.target); wait(80); }
    if !wait_keys_up() || GetForegroundWindow() != last.target { return dot_show(Dot::Cancel); }
    if PASTED_IN.swap(0, Ordering::SeqCst) != last.target as isize {
        let main = with(|a| a.main);
        return dot_show(if clipboard_set_text(main, &last.original) { Dot::Parked } else { Dot::Error });
    }
    send_chord(UNDO_KEY as u16);
    dot_show(Dot::Done);
}

/// Brings `hwnd` to the front. Windows only lets the foreground thread hand focus over, so this
/// borrows its input state for the call.
unsafe fn force_foreground(hwnd: HWND) {
    let fg = GetWindowThreadProcessId(GetForegroundWindow(), null_mut());
    let me = GetCurrentThreadId();
    AttachThreadInput(me, fg, 1);
    SetForegroundWindow(hwnd);
    AttachThreadInput(me, fg, 0);
}

/// The app the text comes from, for tone: its program name and window title.
unsafe fn app_context(hwnd: HWND) -> String {
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, &mut pid);
    let mut exe = String::new();
    let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
    if !process.is_null() {
        let (mut buf, mut n) = ([0u16; 260], 260u32);
        if QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut n) != 0 {
            let path = String::from_utf16_lossy(&buf[..n as usize]);
            exe = path.rsplit('\\').next().unwrap_or("").to_string();
        }
        CloseHandle(process);
    }
    let mut buf = [0u16; 256];
    let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), 256).max(0) as usize;
    let title: String = String::from_utf16_lossy(&buf[..n]).chars().take(80).collect();
    format!("{exe} (window: \"{title}\")")
}

unsafe fn start_job(p: bar::Pending, mode: usize) {
    let (app, content) = (p.app.clone(), p.core.clone());
    let id = begin_job(p, mode);
    std::thread::spawn(move || {
        let r = stream_reply(PROMPTS[mode], &app, &[serde_json::json!({"role": "user", "content": content})],
            |_| ACTIVE_JOB.load(Ordering::SeqCst) == id);
        post_result(id, r);
    });
}

unsafe fn post_result(id: u64, r: Result<String, String>) {
    if let Err(e) = &r { log(e); }
    PostMessageW(MAIN.load(Ordering::SeqCst) as HWND, WM_APP_RESULT, id as usize, Box::into_raw(Box::new(r)) as isize);
}

/// Registers the job and shows the working chip; its result arrives later as WM_APP_RESULT.
unsafe fn begin_job(p: bar::Pending, mode: usize) -> u64 {
    let bar::Pending { target, text, lead, trail, .. } = p;
    let id = with(|a| {
        a.next_id += 1;
        a.job = Some(Job { id: a.next_id, target, original: text, lead, trail, result: None });
        a.next_id
    });
    ACTIVE_JOB.store(id, Ordering::SeqCst);
    WORK_MODE.store(mode, Ordering::SeqCst);
    dot_show(Dot::Working);
    id
}

/// Sleeps on the main thread while still answering messages other apps *send* to us (posted
/// ones wait). This matters: after we write the clipboard our window owns it, so the next app
/// to copy anything sends us WM_DESTROYCLIPBOARD and blocks until we answer. A plain sleep here
/// stalled the target's own Ctrl+C until our wait had given up.
fn wait(ms: u64) {
    unsafe {
        let mut msg: MSG = zeroed();
        PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
    }
    std::thread::sleep(Duration::from_millis(ms));
}

/// Waits (up to 1.5 s) for the modifiers to come up: Ctrl+C while Win is still held would be
/// Win+Ctrl+C. False if they stay down.
unsafe fn wait_keys_up() -> bool {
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
    if let Some((saved, _)) = with(|a| a.pending_restore.take_if(|p| p.1 == seq)) {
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
unsafe fn copy_selection(main: HWND, timeout_ms: u64) -> Option<String> {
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

unsafe fn on_result(id: u64, result: Result<String, String>) {
    if !with(|a| a.job.as_ref().is_some_and(|j| j.id == id)) { return; } // cancelled or replaced
    ACTIVE_JOB.store(0, Ordering::SeqCst);
    match result {
        Err(e) => {
            with(|a| a.job = None);
            set_tip(&format!("Refine: {}", e.chars().take(100).collect::<String>()));
            dot_show(Dot::Error);
        }
        Ok(t) => {
            with(|a| a.job.as_mut().unwrap().result = Some((t, Instant::now())));
            set_tip("");
            // In another window now: wait there quietly, paste when the user comes back.
            if !deliver() { dot_show(Dot::Cancel); }
        }
    }
}

/// Pastes a finished result once its window is in front again. The selection is copied once
/// more first: only if it is still exactly the original text is it replaced. Otherwise (the user
/// typed or moved on) the result is left on the clipboard for Ctrl+V. False while the window is
/// still in the background.
unsafe fn deliver() -> bool {
    let main = with(|a| a.main);
    let job = with(|a| {
        a.job.take_if(|j| j.result.as_ref().is_some_and(|(_, at)| at.elapsed() > RESULT_TTL));
        a.job.take_if(|j| j.result.is_some() && GetForegroundWindow() == j.target)
    });
    let Some(job) = job else { return false };
    let out = rejoin(&job.lead, &job.result.as_ref().unwrap().0, &job.trail);
    // With no selection there is nothing to compare: the result goes in at the cursor.
    let unchanged = if job.original.is_empty() { wait_keys_up() } else { copy_selection(main, 900).is_some_and(|t| same_text(&t, &job.original)) };
    // The user switched windows meanwhile: keep the result for when they come back.
    if GetForegroundWindow() != job.target { with(|a| a.job = Some(job)); return false; }
    let Some((saved, _)) = user_clipboard(main) else { log("paste: another app holds the clipboard"); dot_show(Dot::Error); return true };
    if !clipboard_set_text(main, &out) { dot_show(Dot::Error); return true; }
    if !unchanged { log("paste: the selection changed meanwhile; result left on the clipboard"); dot_show(Dot::Parked); return true; }
    let seq = GetClipboardSequenceNumber();
    send_chord(b'V' as u16);
    PASTED_IN.store(job.target as isize, Ordering::SeqCst);
    dot_show(Dot::Done);
    *LAST.lock().unwrap() = Some(Last {
        target: job.target, original: job.original.trim().to_string(), result: out.trim().to_string(), at: Instant::now(),
    });
    with(|a| a.pending_restore = Some((saved, seq)));
    SetTimer(main, TIMER_RESTORE, 600, None); // the target app reads the clipboard asynchronously
    true
}

fn same_text(a: &str, b: &str) -> bool { a.replace("\r\n", "\n") == b.replace("\r\n", "\n") }

unsafe extern "system" fn on_foreground(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    deliver();
}

unsafe fn cancel_job() {
    if with(|a| a.job.as_ref().is_some_and(|j| j.result.is_none()) && a.job.take().is_some()) {
        bar::stop_stream();
        dot_show(Dot::Cancel);
    }
}

/// Leading whitespace, the text, trailing whitespace: the selection's surrounding spaces and
/// newlines survive the rewrite untouched.
fn split_ws(text: &str) -> (&str, &str, &str) {
    let start = text.len() - text.trim_start().len();
    let end = text.trim_end().len().max(start);
    (&text[..start], &text[start..end], &text[end..])
}

/// Rebuilds the pasted text with Windows line endings, which every edit control accepts.
fn rejoin(lead: &str, rewritten: &str, trail: &str) -> String {
    format!("{lead}{}{trail}", rewritten.trim()).replace("\r\n", "\n").replace('\n', "\r\n")
}

/// One Messages API call, streamed: calls `piece` with each text fragment as it arrives (false
/// stops the request) and returns the whole reply. It goes through WinHTTP, Windows' own HTTPS client (system TLS,
/// certificates and proxy settings), so the app ships no network stack.
/// `app`: where the text comes from (see app_context), added after the cached prompt; may be empty.
fn stream_reply(prompt: &str, app: &str, messages: &[serde_json::Value], mut piece: impl FnMut(&str) -> bool) -> Result<String, String> {
    use windows_sys::Win32::Networking::WinHttp::*;
    struct Handle(*mut std::ffi::c_void);
    impl Drop for Handle { fn drop(&mut self) { unsafe { WinHttpCloseHandle(self.0); } } }
    let fail = |what: &str| format!("{what} failed (error {})", unsafe { GetLastError() });
    let size = serde_json::to_string(messages).map_or(0, |s| s.len());
    let mut system = vec![serde_json::json!({"type": "text", "text": prompt, "cache_control": {"type": "ephemeral"}})];
    if !app.is_empty() {
        system.push(serde_json::json!({"type": "text", "text": format!(
            "Context: the text was selected in {app}. Use this only to settle tone and register where the text itself leaves them open; it never overrides the instructions above.")}));
    }
    let body = serde_json::json!({
        "model": MODEL,
        "max_tokens": (size + 4096).min(32_000),
        "speed": "fast",
        "stream": true,
        "output_config": {"effort": "low"},
        "system": system,
        "messages": messages,
    }).to_string();
    let headers = w(&format!("content-type: application/json\r\nanthropic-version: 2026-10-21\r\nx-api-key: {}", KEY.get().unwrap()));
    let mut raw = Vec::new(); // the whole response
    let status = unsafe {
        let session = Handle(WinHttpOpen(w("Refine").as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0));
        if session.0.is_null() { return Err(fail("WinHttpOpen")); }
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 30_000, 90_000);
        let connection = Handle(WinHttpConnect(session.0, w("api.anthropic.com").as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0));
        if connection.0.is_null() { return Err(fail("connect")); }
        let request = Handle(WinHttpOpenRequest(connection.0, w("POST").as_ptr(), w("/v1/messages").as_ptr(), null(), null(), null(), WINHTTP_FLAG_SECURE));
        if request.0.is_null()
            || WinHttpSendRequest(request.0, headers.as_ptr(), u32::MAX, body.as_ptr() as _, body.len() as u32, body.len() as u32, 0) == 0
            || WinHttpReceiveResponse(request.0, null_mut()) == 0 { return Err(fail("request")); }
        let (mut status, mut len) = (0u32, 4u32);
        WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, null(), &mut status as *mut u32 as _, &mut len, null_mut());

        // Server-sent events, one `data:` line each; text deltas go out as soon as their line ends.
        let (mut out, mut stop, mut seen, mut buf) = (String::new(), None, 0, [0u8; 4096]);
        loop {
            let mut n = 0u32;
            if WinHttpReadData(request.0, buf.as_mut_ptr() as _, buf.len() as u32, &mut n) == 0 { return Err(fail("read")); }
            if n == 0 { break; }
            raw.extend_from_slice(&buf[..n as usize]);
            if status != 200 { continue; }
            while let Some(end) = raw[seen..].iter().position(|&b| b == b'\n') {
                let line = String::from_utf8_lossy(&raw[seen..seen + end]).into_owned();
                seen += end + 1;
                let Some(data) = line.trim_end().strip_prefix("data: ") else { continue };
                let v: serde_json::Value = serde_json::from_str(data).map_err(|e| e.to_string())?;
                match v["type"].as_str() {
                    Some("content_block_delta") if v["delta"]["type"] == "text_delta" => {
                        let s = v["delta"]["text"].as_str().unwrap_or("");
                        out.push_str(s);
                        if !piece(s) { return Err("cancelled".into()); }
                    }
                    Some("message_delta") => stop = v["delta"]["stop_reason"].as_str().map(str::to_string),
                    Some("error") => return Err(v["error"]["message"].as_str().unwrap_or("stream error").to_string()),
                    _ => {}
                }
            }
        }
        if status == 200 {
            if stop.as_deref() != Some("end_turn") { return Err(format!("stopped: {}", stop.as_deref().unwrap_or("?"))); }
            let out = strip_reminders(&out, &body);
            return if out.trim().is_empty() { Err("empty answer".into()) } else { Ok(out) };
        }
        status
    };
    Err(format!("HTTP {status}: {}", String::from_utf8_lossy(&raw)))
}

/// Removes `<something_reminder>...</something_reminder>` blocks. The API sometimes appends such
/// an automated note to the user turn, and the model may copy it into the rewrite; it must never
/// be pasted. A tag that is in the `sent` request is the user's own text and stays. The prompt
/// also says to ignore the note; this is the guarantee.
fn strip_reminders(text: &str, sent: &str) -> String {
    let (mut out, mut from) = (text.to_string(), 0);
    while let Some(i) = out[from..].find("_reminder>") {
        let end = from + i + "_reminder".len();
        from = end;
        let Some(open) = out[..end].rfind('<') else { continue };
        let name = &out[open + 1..end];
        if !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') || sent.contains(&format!("<{name}>")) { continue; }
        let close = format!("</{name}>");
        let stop = out[open..].find(&close).map_or(out.len(), |i| open + i + close.len());
        out.replace_range(open..stop, "");
        from = open;
    }
    out.trim_end().to_string()
}

// Win+Ctrl arms the leader when the first of the two comes up, if no other key was pressed while
// both were down; the next key picks the action (P, C or Z) and is swallowed. Keys pressed before
// the second modifier don't matter, so Ctrl+C rolls into it with Ctrl still held. Esc while Claude
// is still working cancels the job. Our own injected keys are ignored. (Not Win+Alt: in many apps a
// released Alt focuses the menu bar, which then swallows our Ctrl+C. Ctrl has no such effect,
// and pressing it while Win is down already keeps Start from opening.)
#[derive(Default)]
struct Chord { win: bool, ctrl: bool, armed: bool }

fn is_win(vk: u16) -> bool { matches!(vk, VK_LWIN | VK_RWIN) }
fn is_ctrl(vk: u16) -> bool { matches!(vk, VK_CONTROL | VK_LCONTROL | VK_RCONTROL) }

impl Chord {
    /// Feeds one physical key event; true when the shortcut fires. `other_held`: whether the other
    /// modifier is really down. Windows hides key-ups from us on the lock screen and in elevated
    /// windows, so our own record can be stale.
    fn key(&mut self, vk: u16, down: bool, other_held: bool) -> bool {
        let (this, other) = if is_win(vk) { (&mut self.win, &mut self.ctrl) } else if is_ctrl(vk) { (&mut self.ctrl, &mut self.win) } else {
            if down { self.armed = false }
            return false;
        };
        if !down {
            *this = false;
            return std::mem::take(&mut self.armed);
        }
        *other &= other_held;
        let repeat = std::mem::replace(this, true);
        if !*other { self.armed = false } else if !repeat { self.armed = true }
        false
    }
}

/// Whether a key can change text in the app: undo then can't assume our paste was the last edit.
fn edits_text(vk: u16, ctrl: bool) -> bool {
    let quiet = matches!(vk, VK_LWIN | VK_RWIN | VK_CONTROL | VK_LCONTROL | VK_RCONTROL | VK_SHIFT | VK_LSHIFT | VK_RSHIFT
        | VK_MENU | VK_LMENU | VK_RMENU | VK_CAPITAL | VK_ESCAPE | VK_PRIOR | VK_NEXT | VK_END | VK_HOME | VK_LEFT | VK_UP | VK_RIGHT | VK_DOWN);
    !quiet && !(ctrl && (vk == b'C' as u16 || vk == b'A' as u16))
}

thread_local! {
    static CHORD: RefCell<Chord> = RefCell::new(Chord::default());
    // A mode key whose key-up must be swallowed too, so the app never sees half a keystroke.
    static SWALLOW_UP: RefCell<Option<u32>> = const { RefCell::new(None) };
}

enum Leader { Ignore, Mode(usize), Cancel, Drop }

/// What a key pressed while the leader is armed does: modifiers (still being released after
/// Win+Ctrl) are ignored, a mode key picks the mode, Esc cancels, any other key disarms and
/// goes through to the app as usual.
fn leader_key(vk: u16) -> Leader {
    if matches!(vk, VK_LWIN | VK_RWIN | VK_CONTROL | VK_LCONTROL | VK_RCONTROL | VK_SHIFT | VK_LSHIFT | VK_RSHIFT | VK_MENU | VK_LMENU | VK_RMENU) {
        Leader::Ignore
    } else if vk == VK_ESCAPE {
        Leader::Cancel
    } else if let Some(m) = MODE_KEYS.iter().position(|&k| k as u16 == vk) {
        Leader::Mode(m)
    } else if vk == UNDO_KEY as u16 {
        Leader::Mode(UNDO)
    } else {
        Leader::Drop
    }
}

fn user_input() {
    if ACTIVE_JOB.swap(0, Ordering::SeqCst) != 0 {
        unsafe { PostMessageW(MAIN.load(Ordering::SeqCst) as HWND, WM_APP_CANCEL, 0, 0); }
    }
}

unsafe extern "system" fn kb_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let k = &*(lp as *const KBDLLHOOKSTRUCT);
    if code >= 0 && k.flags & LLKHF_INJECTED == 0 {
        let down = matches!(wp as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let main = MAIN.load(Ordering::SeqCst) as HWND;
        if !down && SWALLOW_UP.with(|s| s.borrow_mut().take_if(|v| *v == k.vkCode).is_some()) { return 1; }
        // Auto-repeat of a held mode key must not reach the app either: it would type over the
        // selection before Refine copies it.
        if down && SWALLOW_UP.with(|s| *s.borrow() == Some(k.vkCode)) { return 1; }
        if down {
            let mut armed = ARMED_AT.lock().unwrap();
            if armed.is_some_and(|t| t.elapsed() < LEADER_TIMEOUT) {
                match leader_key(k.vkCode as u16) {
                    Leader::Ignore => {}
                    Leader::Mode(m) => {
                        *armed = None;
                        SWALLOW_UP.with(|s| *s.borrow_mut() = Some(k.vkCode));
                        PostMessageW(main, WM_APP_TRIGGER, m, 0);
                        return 1;
                    }
                    Leader::Cancel => { *armed = None; PostMessageW(main, WM_APP_DISARM, 0, 0); return 1; }
                    Leader::Drop => { *armed = None; PostMessageW(main, WM_APP_DISARM, 0, 0); }
                }
            }
        }
        if down && k.vkCode == VK_ESCAPE as u32 { user_input() }
        let vk = k.vkCode as u16;
        let held = |keys: &[u16]| keys.iter().any(|&k| GetAsyncKeyState(k as i32) < 0);
        let target = PASTED_IN.load(Ordering::SeqCst);
        if down && target != 0 && edits_text(vk, held(&[VK_CONTROL])) && GetForegroundWindow() as isize == target { PASTED_IN.store(0, Ordering::SeqCst); }
        let other_held = if is_win(vk) { held(&[VK_CONTROL]) } else { held(&[VK_LWIN, VK_RWIN]) };
        if CHORD.with(|c| c.borrow_mut().key(vk, down, other_held)) {
            *ARMED_AT.lock().unwrap() = Some(Instant::now());
            PostMessageW(main, WM_APP_ARMED, 0, 0);
        }
    }
    CallNextHookEx(null_mut(), code, wp, lp)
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

unsafe fn send_chord(key: u16) -> u32 {
    send_keys(&[(VK_CONTROL, false), (key, false), (key, true), (VK_CONTROL, true)])
}

// ---------------------------------------------------------------- clipboard

unsafe fn open_clipboard(hwnd: HWND) -> bool {
    for _ in 0..25 {
        if OpenClipboard(hwnd) != 0 { return true; }
        wait(10);
    }
    false
}

/// The clipboard's contents: each format with its bytes.
type ClipData = Vec<(u32, Vec<u8>)>;

// None when another app keeps the clipboard locked. Copies every memory-backed format. GDI-handle formats are skipped; Windows rebuilds
// bitmaps from CF_DIB when the clipboard is restored.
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

unsafe fn clipboard_set_text(hwnd: HWND, text: &str) -> bool {
    if !open_clipboard(hwnd) { return false; }
    EmptyClipboard();
    let bytes: Vec<u8> = w(text).iter().flat_map(|c| c.to_le_bytes()).collect();
    put(CF_UNICODETEXT, &bytes);
    hide_from_history();
    CloseClipboard();
    true
}

unsafe fn clipboard_text(hwnd: HWND) -> Option<String> {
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

// ---------------------------------------------------------------- the indicator
//
// A small rounded chip tucked under the pointer, where Windows shows its own busy badge, holding
// a 2x2 grid of dots. It follows the Windows app theme (warm near-black or warm off-white) and
// has a real drop shadow, no glow. The dots merge into one coloured dot to report status:
// while Claude works, a bright dot laps the grid, then the dots merge into a yellow dot and
// split again, until the answer arrives; on success the merged dot turns green and the chip
// lifts away (blinking twice first if the result went to the clipboard instead); on failure it
// turns red and shakes; on cancel the chip fades. The indicator has its own thread and paces each frame on DWM
// composition (DwmFlush), so it moves at the display's full refresh rate.

unsafe fn dib(size: i32) -> (HDC, *mut u32) {
    let mut bi: BITMAPINFO = zeroed();
    bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = size;
    bi.bmiHeader.biHeight = -size;
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    bi.bmiHeader.biCompression = BI_RGB;
    let mut bits = null_mut();
    let bmp = CreateDIBSection(null_mut(), &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    let dc = CreateCompatibleDC(null_mut());
    SelectObject(dc, bmp);
    (dc, bits as *mut u32)
}

/// Hides the indicator at once, with no fade (the instruction bar takes the chip's place).
fn dot_hide() {
    *INDICATOR.lock().unwrap() = None;
    unsafe { SetEvent(WAKE.load(Ordering::SeqCst) as HANDLE) };
}

fn dot_show(state: Dot) {
    let mut s = INDICATOR.lock().unwrap();
    // Cancel only ends a visible indicator; the others may also appear on their own.
    if s.is_none() && state == Dot::Cancel { return; }
    let from = match *s { Some((Dot::Working, t0, _)) => working_merge(t0.elapsed().as_secs_f32()), _ => 0.0 };
    let mut t0 = Instant::now();
    // The chip is already on screen while waiting for the mode key: skip Working's fade-in.
    if state == Dot::Working && matches!(*s, Some((Dot::Ready, ..))) { t0 -= Duration::from_millis(200); }
    *s = Some((state, t0, from));
    drop(s);
    unsafe { SetEvent(WAKE.load(Ordering::SeqCst) as HANDLE) };
}

unsafe fn indicator_thread(scale: f32) {
    let hinst = GetModuleHandleW(null());
    let cls = w("RefineIndicator");
    let mut wc: WNDCLASSW = zeroed();
    wc.hInstance = hinst;
    wc.lpfnWndProc = Some(DefWindowProcW);
    wc.lpszClassName = cls.as_ptr();
    RegisterClassW(&wc);
    let hwnd = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
        cls.as_ptr(), null(), WS_POPUP, 0, 0, 0, 0, null_mut(), null_mut(), hinst, null());
    let size = indicator_size(scale);
    let (dc, bits) = dib(size);
    let px = std::slice::from_raw_parts_mut(bits, (size * size) as usize);
    let wake = WAKE.load(Ordering::SeqCst) as HANDLE;
    let (mut shown, mut light) = (false, false);
    loop {
        let mut msg: MSG = zeroed();
        while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 { DispatchMessageW(&msg); }
        let current = *INDICATOR.lock().unwrap();
        let Some((state, t0, from)) = current else {
            if shown { ShowWindow(hwnd, SW_HIDE); shown = false; }
            MsgWaitForMultipleObjects(1, &wake, 0, INFINITE, QS_ALLINPUT);
            continue;
        };
        let Some(scene) = frame(state, t0.elapsed().as_secs_f32(), from, WORK_MODE.load(Ordering::SeqCst)) else {
            let mut s = INDICATOR.lock().unwrap();
            if *s == current { *s = None; *PIN.lock().unwrap() = None; } // unless a newer state arrived meanwhile
            continue;
        };
        if !shown { light = theme_is_light("AppsUseLightTheme"); }
        let mut cur = POINT { x: 0, y: 0 };
        GetCursorPos(&mut cur);
        // The chip's centre sits below-right of the pointer's hotspot, clear of the arrow.
        let (cx, cy) = PIN.lock().unwrap().unwrap_or((cur.x as f32 + CHIP_OFFSET.0 * scale, cur.y as f32 + CHIP_OFFSET.1 * scale));
        let origin = POINT { x: cx.round() as i32 - size / 2, y: cy.round() as i32 - size / 2 };
        paint(px, size, &scene, scale, light, true, true);
        let (sz, src) = (SIZE { cx: size, cy: size }, POINT { x: 0, y: 0 });
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        UpdateLayeredWindow(hwnd, null_mut(), &origin, &sz, dc, &src, 0, &blend, ULW_ALPHA);
        if !shown { ShowWindow(hwnd, SW_SHOWNOACTIVATE); shown = true; }
        if DwmFlush() != 0 { std::thread::sleep(Duration::from_millis(8)); }
    }
}

fn theme_is_light(value: &str) -> bool {
    reg_dword(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", value) == Some(1)
}

// Grid positions in clockwise order from the top-left dot.
const GRID: [(f32, f32); 4] = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)];
// Geometry at 100% scale, in pixels.
const CHIP_HALF: f32 = 11.0;
const CHIP_OFFSET: (f32, f32) = (24.0, 26.0); // chip centre from the pointer's hotspot
const CHIP_RADIUS: f32 = 7.0;
const DOT_PITCH: f32 = 3.25;
const DOT_RADIUS: f32 = 1.6;

fn ease(p: f32) -> f32 { 1.0 - (1.0 - p.clamp(0.0, 1.0)).powi(3) }
fn ease_in_out(p: f32) -> f32 {
    let p = p.clamp(0.0, 1.0);
    if p < 0.5 { 4.0 * p * p * p } else { 1.0 - (2.0 - 2.0 * p).powi(3) / 2.0 }
}
fn smooth(a: f32, b: f32, x: f32) -> f32 { let t = ((x - a) / (b - a)).clamp(0.0, 1.0); t * t * (3.0 - 2.0 * t) }

fn indicator_size(scale: f32) -> i32 { (36.0 * scale).ceil() as i32 }

/// One frame: overall opacity and scale, horizontal shake, the merged dot's colour and how far
/// the dots have taken it on (0..1), and each dot as [x, y, radius, opacity] in 100%-scale
/// pixels from the centre.
struct Scene { alpha: f32, scale: f32, shift: f32, tint: [f32; 3], tinted: f32, dots: [[f32; 4]; 4] }

const YELLOW: [f32; 3] = [0.90, 0.71, 0.27];
const GREEN: [f32; 3] = [0.35, 0.72, 0.47];
const RED: [f32; 3] = [0.88, 0.35, 0.31];

// The working cycle: one lap of the grid, merge into the yellow dot, hold, split, repeat.
const LAP: f32 = 0.8;
const MERGE: f32 = 0.22;
const HOLD: f32 = 0.18;
const CYCLE: f32 = LAP + 2.0 * MERGE + HOLD;

/// How merged the dots are (0 = grid, 1 = one dot) `t` seconds into the working cycle.
fn working_merge(t: f32) -> f32 {
    let u = t % CYCLE;
    if u < LAP { 0.0 }
    else if u < LAP + MERGE { ease_in_out((u - LAP) / MERGE) }
    else if u < LAP + MERGE + HOLD { 1.0 }
    else { 1.0 - ease_in_out((u - LAP - MERGE - HOLD) / MERGE) }
}

fn mix(a: [f32; 3], b: [f32; 3], k: f32) -> [f32; 3] { std::array::from_fn(|i| a[i] + (b[i] - a[i]) * k) }

/// The scene at `t` seconds into `state`, or None once that animation is over. `from` is how
/// merged the dots already were (a result can land while the working cycle shows yellow).
fn frame(state: Dot, t: f32, from: f32, mode: usize) -> Option<Scene> {
    let end = match state { Dot::Ready | Dot::Working => f32::INFINITY, Dot::Done => 0.45, Dot::Parked => 0.9, Dot::Cancel => 0.18, Dot::Error => 0.7 };
    if t >= end { return None; }
    let p = t / end;
    let mut sc = Scene {
        alpha: 1.0, scale: 1.0, shift: 0.0, tint: YELLOW, tinted: 0.0,
        dots: std::array::from_fn(|i| [GRID[i].0 * DOT_PITCH, GRID[i].1 * DOT_PITCH, DOT_RADIUS, 1.0]),
    };
    // Merges by k: all four slide to the centre; one grows while the others shrink into it, so
    // they read as a single round dot rather than a blob.
    let merge = |sc: &mut Scene, k: f32| {
        for (i, d) in sc.dots.iter_mut().enumerate() {
            let r = if i == 0 { DOT_RADIUS + 1.0 * k } else { DOT_RADIUS * (1.0 - k) };
            (d[0], d[1], d[2], d[3]) = (d[0] * (1.0 - k), d[1] * (1.0 - k), r, d[3] + (1.0 - d[3]) * k);
        }
        sc.tinted = k;
    };
    // Status colour: a result that lands on the yellow dot shades into its own colour.
    let status = |colour: [f32; 3]| if from > 0.0 { mix(YELLOW, colour, ease(t / 0.15)) } else { colour };
    let merged_by = |t_end: f32| from + (1.0 - from) * ease_in_out(t / t_end);
    match state {
        Dot::Ready => {
            // Waiting for the mode key: the four dots breathe together, slowly, so it reads as
            // listening rather than frozen (and not as one of the working motions).
            let intro = ease(t / 0.16);
            (sc.alpha, sc.scale) = (intro, 0.88 + 0.12 * intro);
            let breath = 0.5 - 0.5 * (2.0 * PI * t / 1.1).cos();
            for d in &mut sc.dots { d[3] = 0.3 + 0.5 * breath; d[2] *= 0.9 + 0.1 * breath; }
        }
        Dot::Working => {
            let intro = ease(t / 0.16);
            (sc.alpha, sc.scale) = (intro, 0.88 + 0.12 * intro);
            // Each cycle opens with the mode's own motion while the grid shows, then the yellow beat.
            let u = (t % CYCLE).min(LAP) / LAP;
            match mode {
                // Custom: the whole grid turns a quarter, all dots brightening as it turns.
                CUSTOM => {
                    let a = ease_in_out(u) * PI / 2.0;
                    let (sn, cs) = a.sin_cos();
                    for d in &mut sc.dots {
                        (d[0], d[1]) = (d[0] * cs - d[1] * sn, d[0] * sn + d[1] * cs);
                        d[3] = 0.4 + 0.6 * (PI * u).sin();
                    }
                }
                // P: a bright dot laps the grid clockwise; the lap only advances while it shows.
                _ => {
                    let spun = (t / CYCLE).floor() * LAP + (t % CYCLE).min(LAP);
                    for (i, d) in sc.dots.iter_mut().enumerate() {
                        let lag = (spun / LAP * 4.0 - i as f32).rem_euclid(4.0);
                        d[3] = 0.25 + 0.75 * (-2.2 * lag).exp().max(smooth(3.5, 4.0, lag));
                    }
                }
            }
            merge(&mut sc, working_merge(t));
        }
        Dot::Done => {
            merge(&mut sc, merged_by(0.2));
            let out = smooth(0.5, 1.0, p);
            (sc.tint, sc.alpha, sc.scale) = (status(GREEN), 1.0 - out, 1.0 - 0.08 * out);
        }
        Dot::Parked => {
            merge(&mut sc, merged_by(0.2));
            sc.tint = status(GREEN);
            if t > 0.25 { sc.dots[0][3] = 0.5 + 0.5 * (2.0 * PI * (t - 0.25) / 0.3).cos(); }
            sc.alpha = 1.0 - smooth(0.75, 1.0, p);
        }
        Dot::Cancel => {
            merge(&mut sc, from);
            for d in &mut sc.dots { d[3] *= 0.5; }
            (sc.alpha, sc.scale) = (1.0 - ease(p), 1.0 - 0.1 * ease(p));
        }
        Dot::Error => {
            merge(&mut sc, merged_by(0.2));
            sc.tint = status(RED);
            sc.shift = (t * 2.0 * PI * 14.0).sin() * 3.0 * smooth(0.15, 0.22, t) * (1.0 - smooth(0.22, 0.5, t));
            sc.alpha = ease(t / 0.06) * (1.0 - smooth(0.75, 1.0, p));
        }
    }
    Some(sc)
}

/// Signed distance from (x, y) to a rounded square of half-size `half` and corner radius `r`.
fn rounded_square(x: f32, y: f32, half: f32, r: f32) -> f32 {
    let (qx, qy) = (x.abs() - half + r, y.abs() - half + r);
    (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r
}

/// Renders a scene into premultiplied BGRA: drop shadow, chip, hairline edge, dots.
fn paint(px: &mut [u32], size: i32, sc: &Scene, scale: f32, light: bool, shadow: bool, chip_on: bool) {
    let rgb = |r: u8, g: u8, b: u8| [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0];
    let (chip, ink, edge, edge_a) = if light {
        (rgb(250, 249, 245), rgb(31, 30, 29), rgb(0, 0, 0), 0.10)
    } else {
        (rgb(38, 38, 36), rgb(245, 244, 239), rgb(255, 255, 255), 0.10)
    };
    let ink = mix(ink, sc.tint, sc.tinted);
    let s = scale * sc.scale;
    let c = (size as f32 - 1.0) / 2.0;
    for y in 0..size {
        for x in 0..size {
            let (fx, fy) = (x as f32 - c - sc.shift * scale, y as f32 - c);
            let sd = rounded_square(fx, fy, CHIP_HALF * s, CHIP_RADIUS * s);
            // Premultiplied colour and alpha, composited back to front.
            let mut acc = [0.0f32; 4];
            let mut over = |col: [f32; 3], a: f32| {
                for i in 0..3 { acc[i] = col[i] * a + acc[i] * (1.0 - a); }
                acc[3] = a + acc[3] * (1.0 - a);
            };
            if shadow {
                let sd_shadow = rounded_square(fx, fy - 1.5 * s, CHIP_HALF * s, CHIP_RADIUS * s);
                over([0.0; 3], 0.30 * (1.0 - smooth(-2.0 * s, 5.0 * s, sd_shadow)));
            }
            let cov = (0.5 - sd).clamp(0.0, 1.0);
            if chip_on {
                over(chip, cov);
                over(edge, edge_a * (cov - (0.5 - (sd + s)).clamp(0.0, 1.0)));
            }
            let mut dot = 0.0f32;
            for &[dx, dy, r, a] in &sc.dots {
                let d = ((fx - dx * s).powi(2) + (fy - dy * s).powi(2)).sqrt();
                dot = dot.max((r * s + 0.5 - d).clamp(0.0, 1.0) * a);
            }
            over(ink, dot * cov);
            let ch = |v: f32| ((v * sc.alpha).clamp(0.0, 1.0) * 255.0).round() as u32;
            px[(y * size + x) as usize] = ch(acc[3]) << 24 | ch(acc[0]) << 16 | ch(acc[1]) << 8 | ch(acc[2]);
        }
    }
}

// ---------------------------------------------------------------- tray

unsafe fn tray_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut nid: NOTIFYICONDATAW = zeroed();
    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid
}

fn set_tip(tip: &str) {
    with(|a| a.tip = tip.to_string());
    unsafe { refresh_tray(NIM_MODIFY) };
}

unsafe fn refresh_tray(op: u32) {
    let (main, paused, old, tip) = with(|a| (a.main, a.paused, a.icon, a.tip.clone()));
    let icon = make_icon(paused);
    let mut nid = tray_data(main);
    nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    nid.uCallbackMessage = WM_APP_TRAY;
    nid.hIcon = icon;
    let tip = if !tip.is_empty() { tip } else if paused { "Refine (paused)".into() } else { "Refine: Win+Ctrl".into() };
    for (i, c) in tip.encode_utf16().take(nid.szTip.len() - 1).enumerate() { nid.szTip[i] = c; }
    Shell_NotifyIconW(op, &mut nid);
    if !old.is_null() { DestroyIcon(old); }
    with(|a| a.icon = icon);
}

/// The indicator's four dots, drawn in the taskbar's ink; dimmed while paused.
unsafe fn make_icon(paused: bool) -> HICON {
    let s = GetSystemMetrics(SM_CXSMICON);
    let (dc, bits) = dib(s);
    let px = std::slice::from_raw_parts_mut(bits, (s * s) as usize);
    // The chip itself, filling the icon, frozen mid-lap; all dots dim while paused.
    let mut sc = frame(Dot::Working, 0.5, 0.0, 0).unwrap();
    for (i, d) in sc.dots.iter_mut().enumerate() { d[3] = if paused { 0.3 } else if i == 0 { 1.0 } else { 0.35 }; }
    paint(px, s, &sc, s as f32 / (2.0 * CHIP_HALF), theme_is_light("SystemUsesLightTheme"), false, true);
    let bmp = GetCurrentObject(dc, OBJ_BITMAP as u32);
    DeleteDC(dc); // a bitmap must not be selected into a DC when the icon is built from it
    let mask_bits = vec![0u8; (((s + 15) / 16 * 2) * s) as usize];
    let mask = CreateBitmap(s, s, 1, 1, mask_bits.as_ptr() as _);
    let ii = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: bmp };
    let icon = CreateIconIndirect(&ii);
    DeleteObject(bmp);
    DeleteObject(mask);
    icon
}

unsafe fn tray_menu() {
    let (main, paused) = with(|a| (a.main, a.paused));
    let autostart = reg_string(RUN_KEY, "Refine").is_some();
    let menu = CreatePopupMenu();
    AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, w("Refine  ·  Win+Ctrl").as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    AppendMenuW(menu, MF_STRING | if paused { MF_CHECKED } else { 0 }, CMD_PAUSE, w("Pause").as_ptr());
    AppendMenuW(menu, MF_STRING | if autostart { MF_CHECKED } else { 0 }, CMD_AUTOSTART, w("Start with Windows").as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    AppendMenuW(menu, MF_STRING, CMD_QUIT, w("Quit").as_ptr());
    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    SetForegroundWindow(main);
    let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, pt.x, pt.y, 0, main, null()) as usize;
    PostMessageW(main, WM_NULL, 0, 0);
    DestroyMenu(menu);
    match cmd {
        CMD_PAUSE => { with(|a| a.paused = !a.paused); refresh_tray(NIM_MODIFY); }
        CMD_AUTOSTART => set_autostart(!autostart),
        CMD_QUIT => PostQuitMessage(0),
        _ => {}
    }
}

unsafe fn set_autostart(on: bool) {
    let (key, name) = (w(RUN_KEY), w("Refine"));
    if on {
        let mut buf = [0u16; 1024];
        let n = GetModuleFileNameW(null_mut(), buf.as_mut_ptr(), buf.len() as u32) as usize;
        let path = w(&format!("\"{}\"", String::from_utf16_lossy(&buf[..n])));
        RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, path.as_ptr() as _, (path.len() * 2) as u32);
    } else {
        RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr());
    }
}

// Native menus follow the Windows dark theme only after this opt-in (uxtheme ordinals 135/136,
// used by Explorer and most native apps; harmless no-op if missing).
unsafe fn allow_dark_menus() {
    let ux = LoadLibraryW(w("uxtheme.dll").as_ptr());
    if ux.is_null() { return; }
    if let Some(f) = GetProcAddress(ux, 135usize as *const u8) {
        let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
        set_mode(1);
    }
    if let Some(f) = GetProcAddress(ux, 136usize as *const u8) {
        let flush: unsafe extern "system" fn() = std::mem::transmute(f);
        flush();
    }
}

// ---------------------------------------------------------------- registry

fn reg_dword(path: &str, name: &str) -> Option<u32> {
    let (mut v, mut n) = (0u32, 4u32);
    let ok = unsafe { RegGetValueW(HKEY_CURRENT_USER, w(path).as_ptr(), w(name).as_ptr(), RRF_RT_REG_DWORD, null_mut(), &mut v as *mut u32 as _, &mut n) };
    (ok == 0).then_some(v)
}

fn reg_string(path: &str, name: &str) -> Option<String> {
    let mut buf = [0u16; 2048];
    let mut n = (buf.len() * 2) as u32;
    let ok = unsafe { RegGetValueW(HKEY_CURRENT_USER, w(path).as_ptr(), w(name).as_ptr(), RRF_RT_REG_SZ, null_mut(), buf.as_mut_ptr() as _, &mut n) };
    if ok != 0 { return None; }
    let s = String::from_utf16_lossy(&buf[..(n as usize / 2).saturating_sub(1)]);
    (!s.is_empty()).then_some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitespace_round_trip() {
        assert_eq!(split_ws("  hi there\r\n"), ("  ", "hi there", "\r\n"));
        assert_eq!(split_ws("   "), ("   ", "", ""));
        assert_eq!(rejoin("  ", "Hello\nworld\n", "\r\n"), "  Hello\r\nworld\r\n");
    }

    #[test]
    fn reminder_stripped() {
        let strip = |t| strip_reminders(t, "the request");
        assert_eq!(strip("Fixed text.\n<ip_reminder>\nnote\n</ip_reminder>"), "Fixed text.");
        assert_eq!(strip("a <x_reminder>n</x_reminder> b"), "a  b");
        assert_eq!(strip("cut <ip_reminder> unterminated"), "cut");
        assert_eq!(strip("set_reminder> then <ip_reminder>note</ip_reminder>"), "set_reminder> then");
        // The user's own text is never cut.
        for t in ["no tags < here", "Render a <reminder> badge, then a page", "if n < 5, print 'set_reminder>' and go on"] { assert_eq!(strip(t), t); }
        assert_eq!(strip_reminders("show <my_reminder> here", "add <my_reminder>"), "show <my_reminder> here");
    }

    #[test]
    fn leader_keys() {
        assert!(matches!(leader_key(b'P' as u16), Leader::Mode(0)));
        assert!(matches!(leader_key(b'C' as u16), Leader::Mode(CUSTOM)));
        assert!(matches!(leader_key(VK_LCONTROL), Leader::Ignore));
        assert!(matches!(leader_key(VK_ESCAPE), Leader::Cancel));
        assert!(matches!(leader_key(UNDO_KEY as u16), Leader::Mode(UNDO)));
        assert!(matches!(leader_key(b'T' as u16), Leader::Drop));
    }

    #[test]
    fn win_ctrl_chord() {
        const W: u16 = VK_LWIN;
        const C: u16 = VK_LCONTROL;
        const X: u16 = b'C' as u16;
        // Fires for a series of (key, down); the other modifier is held as the series says.
        let run = |ev: &[(u16, bool)]| {
            let (mut c, mut held) = (Chord::default(), std::collections::HashSet::new());
            ev.iter().filter(|&&(k, d)| {
                let fired = c.key(k, d, held.contains(&if k == W { C } else { W }));
                if d { held.insert(k); } else { held.remove(&k); }
                fired
            }).count()
        };
        assert_eq!(run(&[(W, true), (C, true), (C, false), (W, false)]), 1);
        assert_eq!(run(&[(C, true), (W, true), (W, false), (C, false)]), 1);
        assert_eq!(run(&[(W, true), (C, true), (X, true), (X, false), (C, false), (W, false)]), 0); // Win+Ctrl+key
        assert_eq!(run(&[(W, true), (W, false), (C, true), (C, false)]), 0);
        assert_eq!(run(&[(W, true), (C, true), (C, true), (C, false), (W, false)]), 1); // auto-repeat
        // Ctrl+C, Ctrl still held, then Win; and once more without letting go of Ctrl.
        assert_eq!(run(&[(C, true), (X, true), (X, false), (W, true), (W, false), (C, false)]), 1);
        assert_eq!(run(&[(C, true), (X, true), (X, false), (W, true), (W, false), (W, true), (W, false), (C, false)]), 2);
        // Win's key-up was hidden from us (lock screen): a plain Ctrl does nothing.
        let mut c = Chord::default();
        c.key(W, true, false);
        c.key(C, true, false);
        assert!(!c.key(C, false, false));
    }

    #[test]
    fn typing_blocks_undo() {
        assert!(edits_text(b'A' as u16, false) && edits_text(VK_RETURN, false) && edits_text(b'Z' as u16, true));
        assert!(!edits_text(b'C' as u16, true) && !edits_text(VK_LEFT, false) && !edits_text(VK_LWIN, false));
    }

    // Live API call: `cargo test -- --ignored` (needs REFINE_ANTHROPIC_KEY).
    #[test]
    #[ignore]
    fn live_rewrite() {
        let key = std::env::var(KEY_VAR).ok().or_else(|| reg_string("Environment", KEY_VAR)).unwrap();
        let _ = KEY.set(key);
        let text = "can you check why its slow, i think its the thing that runs every frame";
        let out = stream_reply(PROMPTS[0], "", &[serde_json::json!({"role": "user", "content": text})], |_| true).unwrap();
        println!("{out}");
        assert!(!out.trim().is_empty());
    }
}

#[cfg(test)]
mod preview {
    use super::*;

    // `cargo test --release -- --ignored preview_frames`: writes the animation as raw frames
    // (RGBA, 4x size, white and dark backgrounds) for a visual check.
    #[test]
    #[ignore]
    fn preview_frames() {
        let scale = 3.0;
        let size = indicator_size(scale);
        let mut out = Vec::new();
        let seqs: [(Dot, usize, f32, usize); 5] = [(Dot::Ready, 0, 1.1, 6), (Dot::Working, 0, 0.64, 8), (Dot::Working, CUSTOM, 0.64, 8), (Dot::Done, 0, 0.45, 4), (Dot::Error, 0, 0.7, 4)];
        for (light, bg) in [(true, 1.0f32), (false, 0.08)] {
            for (state, mode, len, n) in seqs {
                for k in 0..n {
                    let mut px = vec![0u32; (size * size) as usize];
                    if let Some(sc) = frame(state, 0.16 + len * k as f32 / n as f32, 0.0, mode) { paint(&mut px, size, &sc, scale, light, true, true); }
                    for p in px {
                        let a = (p >> 24) as f32 / 255.0;
                        for sh in [16, 8, 0] {
                            let v = ((p >> sh) & 0xFF) as f32 / 255.0 + bg * (1.0 - a);
                            out.push((v.clamp(0.0, 1.0) * 255.0) as u8);
                        }
                    }
                }
            }
        }
        std::fs::write(std::env::temp_dir().join("refine_frames.rgb"), out).unwrap();
    }
}
