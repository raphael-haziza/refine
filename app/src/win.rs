// Small Win32 helpers every module shares, and the messages they send to the main window.

pub use std::mem::{size_of, zeroed};
pub use std::ptr::{null, null_mut};
pub use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
pub use windows_sys::Win32::Foundation::*;
pub use windows_sys::Win32::Graphics::Gdi::*;
pub use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
pub use windows_sys::Win32::UI::WindowsAndMessaging::*;

use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};

pub const WM_APP_RESULT: u32 = WM_APP + 1; // wParam = job, lParam = Box<Result<String, String>>
pub const WM_APP_TRAY: u32 = WM_APP + 2;
pub const WM_APP_CANCEL: u32 = WM_APP + 3;
pub const WM_APP_TRIGGER: u32 = WM_APP + 4; // wParam = Action
pub const WM_APP_ARMED: u32 = WM_APP + 5;
pub const WM_APP_DISARM: u32 = WM_APP + 6;
pub const WM_APP_BAR_DONE: u32 = WM_APP + 7; // close the instruction bar
pub const WM_APP_BAR_SEND: u32 = WM_APP + 8; // wParam = 1 to ask, 0 to let Claude choose
pub const WM_APP_BAR_DELTA: u32 = WM_APP + 9; // wParam = stream, lParam = Box<String>
pub const WM_APP_BAR_END: u32 = WM_APP + 10; // wParam = stream, lParam = Box<Result<String, String>>
pub const WM_APP_BAR_CHIP: u32 = WM_APP + 11; // wParam = index of the clicked chip

pub const WM_APP_PROVIDER: u32 = WM_APP + 12; // lParam = Box<provider::Tried>

/// The hidden window that receives every message above.
pub static MAIN: AtomicIsize = AtomicIsize::new(0);

pub fn main_hwnd() -> HWND { MAIN.load(Ordering::SeqCst) as HWND }

/// Posts to the main window, from any thread.
pub fn post(msg: u32, wp: usize, lp: isize) { unsafe { PostMessageW(main_hwnd(), msg, wp, lp); } }

/// Posts with a value the receiver takes back with Box::from_raw.
pub fn post_box<T>(msg: u32, wp: usize, value: T) { post(msg, wp, Box::into_raw(Box::new(value)) as isize) }

pub fn w(s: &str) -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() }

pub fn log(msg: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(std::env::temp_dir().join("refine.log")) {
        let _ = writeln!(f, "{:?} {msg}", std::time::SystemTime::now());
    }
}

/// Brings `hwnd` to the front. Windows only lets the foreground thread hand focus over, so this
/// borrows its input state for the call.
pub unsafe fn force_foreground(hwnd: HWND) {
    let fg = GetWindowThreadProcessId(GetForegroundWindow(), null_mut());
    let me = GetCurrentThreadId();
    AttachThreadInput(me, fg, 1);
    SetForegroundWindow(hwnd);
    AttachThreadInput(me, fg, 0);
}

pub unsafe fn dib(size: i32) -> (HDC, *mut u32) {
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

pub fn theme_is_light(value: &str) -> bool {
    reg_dword(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", value) == Some(1)
}

fn reg_dword(path: &str, name: &str) -> Option<u32> {
    let (mut v, mut n) = (0u32, 4u32);
    let ok = unsafe { RegGetValueW(HKEY_CURRENT_USER, w(path).as_ptr(), w(name).as_ptr(), RRF_RT_REG_DWORD, null_mut(), &mut v as *mut u32 as _, &mut n) };
    (ok == 0).then_some(v)
}

pub fn reg_string(path: &str, name: &str) -> Option<String> {
    let mut buf = [0u16; 2048];
    let mut n = (buf.len() * 2) as u32;
    let ok = unsafe { RegGetValueW(HKEY_CURRENT_USER, w(path).as_ptr(), w(name).as_ptr(), RRF_RT_REG_SZ, null_mut(), buf.as_mut_ptr() as _, &mut n) };
    if ok != 0 { return None; }
    let s = String::from_utf16_lossy(&buf[..(n as usize / 2).saturating_sub(1)]);
    (!s.is_empty()).then_some(s)
}
