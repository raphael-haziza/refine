// The tray icon and its menu.

use std::cell::RefCell;

use windows_sys::Win32::System::LibraryLoader::*;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::UI::Shell::*;

use crate::clipboard::clipboard_text;
use crate::indicator::{frame, paint, Dot, Motion, CHIP_HALF};
use crate::provider::{self, Provider};
use crate::win::*;

const CMD_PAUSE: usize = 1;
const CMD_COPIED: usize = 4;
const CMD_PROVIDER: usize = 10; // + index in provider::ALL
const CMD_AUTOSTART: usize = 2;
const CMD_QUIT: usize = 3;
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

struct Tray { paused: bool, icon: HICON, tip: String }

thread_local! { static TRAY: RefCell<Tray> = const { RefCell::new(Tray { paused: false, icon: null_mut(), tip: String::new() }) }; }

fn tray<R>(f: impl FnOnce(&mut Tray) -> R) -> R { TRAY.with(|t| f(&mut t.borrow_mut())) }

pub fn paused() -> bool { tray(|t| t.paused) }

pub unsafe fn remove() { Shell_NotifyIconW(NIM_DELETE, &mut tray_data(main_hwnd())); }

unsafe fn tray_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut nid: NOTIFYICONDATAW = zeroed();
    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid
}

pub fn set_tip(tip: &str) {
    tray(|t| t.tip = tip.to_string());
    unsafe { refresh_tray(NIM_MODIFY) };
}

pub unsafe fn refresh_tray(op: u32) {
    let (main, paused, old, tip) = tray(|t| (main_hwnd(), t.paused, t.icon, t.tip.clone()));
    let icon = make_icon(paused);
    let mut nid = tray_data(main);
    nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    nid.uCallbackMessage = WM_APP_TRAY;
    nid.hIcon = icon;
    let tip = if !tip.is_empty() { tip } else if paused { "Refine (paused)".into() } else { "Refine: Win+Ctrl".into() };
    for (i, c) in tip.encode_utf16().take(nid.szTip.len() - 1).enumerate() { nid.szTip[i] = c; }
    Shell_NotifyIconW(op, &mut nid);
    if !old.is_null() { DestroyIcon(old); }
    tray(|t| t.icon = icon);
}

/// The indicator's four dots, drawn in the taskbar's ink; dimmed while paused.
pub unsafe fn make_icon(paused: bool) -> HICON {
    let s = GetSystemMetrics(SM_CXSMICON);
    let (dc, bits) = dib(s);
    let px = std::slice::from_raw_parts_mut(bits, (s * s) as usize);
    // The chip itself, filling the icon, frozen mid-lap; all dots dim while paused.
    let mut sc = frame(Dot::Working(Motion::Lap), 0.5, 0.0).unwrap();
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

/// A Windows notification from the tray icon.
pub unsafe fn notify(title: &str, text: &str) {
    let mut nid = tray_data(main_hwnd());
    nid.uFlags = NIF_INFO;
    nid.dwInfoFlags = NIIF_NONE;
    let fill = |to: &mut [u16], s: &str| { let last = to.len() - 1; for (t, c) in to[..last].iter_mut().zip(s.encode_utf16()) { *t = c; } };
    fill(&mut nid.szInfoTitle, title);
    fill(&mut nid.szInfo, text);
    Shell_NotifyIconW(NIM_MODIFY, &nid);
}

/// The Provider submenu: what is ready, and a key or address waiting on the clipboard.
unsafe fn provider_menu(copied: Option<Provider>) -> HMENU {
    let menu = CreatePopupMenu();
    for (i, &(p, _, label)) in provider::ALL.iter().enumerate() {
        let (ready, plan) = (p.available(), matches!(p, Provider::Plan(_)));
        if !ready && !plan { continue; }
        let label = if ready { label.to_string() } else { format!("{label} (app not installed)") };
        let state = if provider::current() == Some(p) { MF_CHECKED } else { 0 } | if ready { 0 } else { MF_GRAYED };
        AppendMenuW(menu, MF_STRING | state, CMD_PROVIDER + i, w(&label).as_ptr());
    }
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    match copied {
        Some(p) => AppendMenuW(menu, MF_STRING, CMD_COPIED, w(&format!("Use the copied {}", p.label())).as_ptr()),
        None => AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, w("To add an API key, copy it and reopen this menu").as_ptr()),
    };
    menu
}

pub unsafe fn tray_menu() {
    let (main, paused) = (main_hwnd(), paused());
    let autostart = reg_string(RUN_KEY, "Refine").is_some();
    let menu = CreatePopupMenu();
    AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, w("Refine  ·  Win+Ctrl").as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    let copied = clipboard_text(main).unwrap_or_default();
    let found = provider::recognise(&copied);
    AppendMenuW(menu, MF_POPUP, provider_menu(found) as usize, w("Provider").as_ptr());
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
        CMD_PAUSE => { tray(|t| t.paused = !t.paused); refresh_tray(NIM_MODIFY); }
        CMD_AUTOSTART => set_autostart(!autostart),
        CMD_QUIT => PostQuitMessage(0),
        CMD_COPIED => if let Some(p) = found { provider::try_out(p, Some(copied.trim().to_string())) },
        i if i >= CMD_PROVIDER => provider::try_out(provider::ALL[i - CMD_PROVIDER].0, None),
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
pub unsafe fn allow_dark_menus() {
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
