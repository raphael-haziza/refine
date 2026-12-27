// Refine: select a prompt anywhere, press Win+Ctrl, then P (refine it into precise English) or C
// (type your own instruction in a small bar), and the selection is replaced in place by Claude's
// result; Z undoes it. The rest of the UI is a four-dot indicator by the pointer while it works, and a
// tray icon.
//
// This file starts everything and routes the main window's messages: hotkey (the shortcut) ->
// job (a rewrite, start to paste) -> provider (who answers: http for API keys, tool for
// subscriptions), with clipboard, indicator, bar and tray around them.
#![windows_subsystem = "windows"]

mod bar;
mod clipboard;
mod hotkey;
mod http;
mod indicator;
mod job;
mod provider;
mod tool;
mod tray;
mod win;

use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Shell::{NIM_ADD, NIM_MODIFY};

use indicator::{dot_show, Dot, PIN};
use win::*;

const TIMER_LEADER: usize = 2;
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(u32::MAX);

fn main() {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // `refine.exe --demo-bar`: shows the instruction bar mid-screen for 2 s without taking
        // focus, for checking its look; it does nothing else.
        let demo = std::env::args().any(|a| a == "--demo-bar");
        if !demo {
            CreateMutexW(null(), 1, w("Local\\RefineSingleInstance").as_ptr());
            if GetLastError() == ERROR_ALREADY_EXISTS { return; }
            provider::init();
        }
        tray::allow_dark_menus();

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

        indicator::start(GetDpiForSystem() as f32 / 96.0);
        if demo {
            bar::open(bar::Pending { target: null_mut(), text: String::new(), lead: String::new(), core: "demo".into(), trail: String::new(), app: String::new() },
                Some("make this sound more confident, and cut it to two sentences"));
            clipboard::wait(2000);
            return;
        }
        SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, null_mut(), Some(on_foreground), 0, 0, WINEVENT_OUTOFCONTEXT);
        hotkey::start();
        tray::refresh_tray(NIM_ADD);
        if provider::current().is_none() { tray::notify("One step left", "Click the Refine icon, then Provider, to choose who answers."); }

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        tray::remove();
    }
}

unsafe extern "system" fn on_foreground(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    job::deliver();
}

/// Stops a subscription tool started for a request that did not come.
fn release_unused() { if !job::is_running() && !bar::is_open() { provider::release(); } }

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_APP_ARMED => {
            if tray::paused() || job::is_running() { hotkey::disarm(); } else {
                *PIN.lock().unwrap() = None;
                dot_show(Dot::Ready);
                job::prepare();
                SetTimer(hwnd, TIMER_LEADER, hotkey::LEADER_TIMEOUT.as_millis() as u32, None);
            }
        }
        WM_APP_DISARM => { KillTimer(hwnd, TIMER_LEADER); dot_show(Dot::Cancel); release_unused(); }
        WM_APP_TRIGGER => {
            KillTimer(hwnd, TIMER_LEADER);
            if let Some(action) = hotkey::Action::from_wparam(wp) { job::on_hotkey(action); }
            release_unused();
        }
        // The timer can tick a little early, or belong to an earlier Win+Ctrl: wait the rest.
        WM_TIMER if wp == TIMER_LEADER => match hotkey::time_left() {
            Some(left) => { SetTimer(hwnd, TIMER_LEADER, left.as_millis() as u32 + 1, None); }
            None => { KillTimer(hwnd, TIMER_LEADER); hotkey::disarm(); dot_show(Dot::Cancel); release_unused(); }
        },
        WM_TIMER if wp == clipboard::TIMER_RESTORE => clipboard::restore_after_paste(hwnd),
        WM_APP_RESULT => job::on_result(wp as u64, *Box::from_raw(lp as *mut Result<String, String>)),
        WM_APP_CANCEL => job::cancel_job(),
        WM_APP_PROVIDER => {
            let (title, text) = provider::tried(*Box::from_raw(lp as *mut provider::Tried));
            tray::notify(title, &text);
        }
        WM_APP_BAR_DONE => bar::finish(),
        WM_APP_BAR_SEND => bar::send(wp != 0),
        WM_APP_BAR_DELTA => bar::delta(wp as u64, *Box::from_raw(lp as *mut String)),
        WM_APP_BAR_END => bar::end(wp as u64, *Box::from_raw(lp as *mut Result<String, String>)),
        WM_APP_BAR_CHIP => bar::chip(wp),
        WM_APP_TRAY if matches!(lp as u32, WM_RBUTTONUP | WM_LBUTTONUP) => tray::tray_menu(),
        // The taskbar switched between light and dark: redraw the tray icon in the matching ink.
        WM_SETTINGCHANGE => { tray::refresh_tray(NIM_MODIFY); return DefWindowProcW(hwnd, msg, wp, lp); }
        // Explorer restarted: the tray icon must be added again.
        _ if msg == TASKBAR_CREATED.load(Ordering::SeqCst) => tray::refresh_tray(NIM_ADD),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    0
}
