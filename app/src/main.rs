// Refine: select a prompt anywhere, press Win+Ctrl, then P, and a more precise version
// replaces it in place; Z undoes it. All there is to see is four dots by the pointer, which can
// ask one short question when the prompt leaves out something that matters, and a tray icon.
//
// This file starts everything and routes the main window's messages: hotkey (the shortcut) ->
// job (a rewrite, start to paste) -> provider (who answers: http for API keys, tool for
// subscriptions), with clipboard, indicator, window (its visible text), ask (the question) and
// tray around them.
#![windows_subsystem = "windows"]

mod ask;
mod clipboard;
mod hotkey;
mod http;
mod indicator;
mod job;
mod provider;
mod tool;
mod tray;
mod win;
mod window;

use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Shell::{NIM_ADD, NIM_MODIFY};

use indicator::{dot_show, set_line, Dot, Line};
use win::*;

const TIMER_LEADER: usize = 2;
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(u32::MAX);

fn main() {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // `refine.exe --demo`: plays the dots by the pointer, a question included, without
        // taking focus, and logs how evenly the frames came; it does nothing else.
        let demo = std::env::args().any(|a| a == "--demo");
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
            return play_demo();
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

fn play_demo() {
    let pause = |ms| std::thread::sleep(std::time::Duration::from_millis(ms));
    let line = |answer: &str| set_line(Line { question: "What is slow to open?".into(), answer: answer.chars().collect(), caret: answer.len(), selected: (0, 0) });
    dot_show(Dot::Ready);
    pause(1000);
    dot_show(Dot::Working);
    pause(1100);
    line("");
    dot_show(Dot::Ask);
    pause(1200);
    let answer = "the settings page";
    for n in 1..=answer.len() { line(&answer[..n]); pause(75); }
    pause(700);
    dot_show(Dot::Working);
    pause(1300);
    dot_show(Dot::Done);
    pause(900);
    log(&format!("demo: {} frames, {} late", indicator::FRAMES.load(Ordering::SeqCst), indicator::LATE.load(Ordering::SeqCst)));
}

/// Stops a subscription tool started for a request that did not come.
fn release_unused() { if !job::is_running() { provider::release(); } }

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_APP_ARMED => {
            if tray::paused() || job::is_running() { hotkey::disarm(); } else {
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
        WM_APP_CANCEL => { job::cancel_job(); release_unused(); }
        WM_APP_ANSWER => job::on_answer(),
        WM_APP_PROVIDER => {
            let (title, text) = provider::tried(*Box::from_raw(lp as *mut provider::Tried));
            tray::notify(title, &text);
        }
        WM_APP_TRAY if matches!(lp as u32, WM_RBUTTONUP | WM_LBUTTONUP) => tray::tray_menu(),
        // The taskbar switched between light and dark: redraw the tray icon in the matching ink.
        WM_SETTINGCHANGE => { tray::refresh_tray(NIM_MODIFY); return DefWindowProcW(hwnd, msg, wp, lp); }
        // Explorer restarted: the tray icon must be added again.
        _ if msg == TASKBAR_CREATED.load(Ordering::SeqCst) => tray::refresh_tray(NIM_ADD),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    0
}
