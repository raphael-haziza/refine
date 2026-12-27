// The one short question P may ask. The indicator draws it, with its dots as the text cursor; the
// typing itself goes to a Windows edit control nobody sees, so accents, paste, undo, selection and
// the like work as everywhere. Enter answers (nothing typed: rewrite as is), Esc or a click
// elsewhere gives up; switching windows with the keyboard keeps the question open.

use std::cell::Cell;

use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};

use crate::indicator::{dot_show, set_line, Dot, Line};
use crate::tray::make_icon;
use crate::win::*;

const MAX_ANSWER: usize = 300;
// Edit-control messages (winuser.h; windows-sys keeps them in a feature we do not otherwise need).
const EM_GETSEL: u32 = 0x00B0;
const EM_SETSEL: u32 = 0x00B1;
const EM_REPLACESEL: u32 = 0x00C2;
const EM_LIMITTEXT: u32 = 0x00C5;

#[derive(Clone, Copy)]
struct Open { hwnd: HWND, edit: HWND, icon: HICON }

thread_local! {
    static OPEN: Cell<Option<Open>> = const { Cell::new(None) };
    static QUESTION: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Shows the question and takes the keyboard.
pub unsafe fn open(question: &str) {
    let hinst = GetModuleHandleW(null());
    let cls = w("RefineAsk");
    static OWNER: AtomicIsize = AtomicIsize::new(0);
    if OWNER.load(Ordering::SeqCst) == 0 {
        let mut wc: WNDCLASSW = zeroed();
        wc.hInstance = hinst;
        wc.lpfnWndProc = Some(ask_proc);
        wc.lpszClassName = cls.as_ptr();
        RegisterClassW(&wc);
        // Not a tool window, so it is listed in Alt+Tab; owned by a hidden one, so it gets no
        // taskbar button.
        OWNER.store(CreateWindowExW(0, w("STATIC").as_ptr(), null(), WS_POPUP, 0, 0, 0, 0, null_mut(), null_mut(), hinst, null()) as isize, Ordering::SeqCst);
    }
    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    let hwnd = CreateWindowExW(WS_EX_LAYERED, cls.as_ptr(), w("Refine").as_ptr(), WS_POPUP, pt.x, pt.y, 1, 1, OWNER.load(Ordering::SeqCst) as HWND, null_mut(), hinst, null());
    SetLayeredWindowAttributes(hwnd, 0, 0, LWA_ALPHA);
    let icon = make_icon(false);
    SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, icon as isize);
    let edit = CreateWindowExW(0, w("EDIT").as_ptr(), null(), WS_CHILD | WS_VISIBLE | ES_AUTOHSCROLL as u32, 0, 0, 1, 1, hwnd, null_mut(), hinst, null());
    SendMessageW(edit, EM_LIMITTEXT, MAX_ANSWER, 0);
    SetWindowSubclass(edit, Some(edit_proc), 1, 0);
    QUESTION.with(|q| *q.borrow_mut() = question.to_string());
    OPEN.set(Some(Open { hwnd, edit, icon }));
    show(edit);
    dot_show(Dot::Ask);
    ShowWindow(hwnd, SW_SHOW);
    force_foreground(hwnd);
    SetFocus(edit);
}

/// Ends the question and returns what was typed; None when there is none.
pub unsafe fn close() -> Option<String> {
    let o = OPEN.take()?;
    let answer = String::from_utf16_lossy(&text_of(o.edit)).trim().to_string();
    DestroyWindow(o.hwnd);
    DestroyIcon(o.icon);
    Some(answer)
}

unsafe fn text_of(edit: HWND) -> Vec<u16> {
    let mut buf = vec![0u16; GetWindowTextLengthW(edit) as usize + 1];
    let n = GetWindowTextW(edit, buf.as_mut_ptr(), buf.len() as i32);
    buf.truncate(n as usize);
    buf
}

/// Sends the edit control's text, caret and selection to the indicator, which draws them.
unsafe fn show(edit: HWND) {
    let text = text_of(edit);
    let (mut start, mut end) = (0u32, 0u32);
    SendMessageW(edit, EM_GETSEL, &mut start as *mut u32 as usize, &mut end as *mut u32 as isize);
    let chars = |units: u32| String::from_utf16_lossy(&text[..(units as usize).min(text.len())]).chars().count();
    let selected = (chars(start), chars(end));
    set_line(Line { question: QUESTION.with(|q| q.borrow().clone()), answer: String::from_utf16_lossy(&text).chars().collect(), caret: selected.1, selected });
}

unsafe extern "system" fn ask_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_ACTIVATE {
        if let Some(o) = OPEN.get() {
            // A click is the only way out with a mouse button down; Alt+Tab keeps the question.
            if (wp & 0xFFFF) as u32 != WA_INACTIVE { SetFocus(o.edit); }
            else if [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter().any(|&k| GetAsyncKeyState(k as i32) < 0) { post(WM_APP_CANCEL, 0, 0); }
        }
        return 0;
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

unsafe extern "system" fn edit_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    let ctrl = GetKeyState(VK_CONTROL as i32) < 0;
    match msg {
        WM_KEYDOWN if wp == VK_RETURN as usize => { post(WM_APP_ANSWER, 0, 0); return 0; }
        WM_KEYDOWN if wp == b'A' as usize && ctrl => { SendMessageW(hwnd, EM_SETSEL, 0, -1); show(hwnd); return 0; }
        // The classic edit control has no word deletion: Ctrl+Backspace would type a box character.
        WM_KEYDOWN if ctrl && (wp == VK_BACK as usize || wp == VK_DELETE as usize) => {
            delete_word(hwnd, wp == VK_BACK as usize);
            show(hwnd);
            return 0;
        }
        // The characters of the keys above, and Esc (the shortcut's hook handles it), would beep.
        WM_CHAR if matches!(wp, 1 | 10 | 13 | 27 | 0x7F) => return 0,
        WM_CONTEXTMENU => return 0,
        _ => {}
    }
    let r = DefSubclassProc(hwnd, msg, wp, lp);
    if matches!(msg, WM_KEYDOWN | WM_CHAR | WM_PASTE | WM_CUT | WM_UNDO | WM_IME_CHAR) { show(hwnd); }
    r
}

unsafe fn delete_word(edit: HWND, back: bool) {
    let (mut start, mut end) = (0u32, 0u32);
    SendMessageW(edit, EM_GETSEL, &mut start as *mut u32 as usize, &mut end as *mut u32 as isize);
    if start == end {
        let text = text_of(edit);
        let (s, e) = word_span(&text, start as usize, back);
        (start, end) = (s as u32, e as u32);
    }
    SendMessageW(edit, EM_SETSEL, start as usize, end as isize);
    SendMessageW(edit, EM_REPLACESEL, 1, w("").as_ptr() as isize); // 1: undoable
}

/// The range Ctrl+Backspace (`back`) or Ctrl+Delete removes from caret `at`: back skips spaces,
/// then one run of word characters or of punctuation; forward takes that run, then the spaces.
fn word_span(text: &[u16], at: usize, back: bool) -> (usize, usize) {
    let class = |c: u16| match char::from_u32(c as u32) {
        Some(ch) if ch.is_whitespace() => 0,
        Some(ch) if ch.is_alphanumeric() || ch == '_' || ch == '\'' => 1,
        _ => 2,
    };
    if back {
        let mut i = at;
        while i > 0 && class(text[i - 1]) == 0 { i -= 1; }
        if i > 0 { let k = class(text[i - 1]); while i > 0 && class(text[i - 1]) == k { i -= 1; } }
        (i, at)
    } else {
        let mut i = at;
        if i < text.len() { let k = class(text[i]); while i < text.len() && class(text[i]) == k { i += 1; } }
        while i < text.len() && class(text[i]) == 0 { i += 1; }
        (at, i)
    }
}

#[test]
fn word_spans() {
    let t: Vec<u16> = "make it, more  confident".encode_utf16().collect();
    assert_eq!(word_span(&t, 24, true), (15, 24)); // "confident"
    assert_eq!(word_span(&t, 15, true), (9, 15)); // "more  ": the spaces, then the word
    assert_eq!(word_span(&t, 8, true), (7, 8)); // the comma
    assert_eq!(word_span(&t, 0, false), (0, 5)); // "make "
    assert_eq!(word_span(&t, 0, true), (0, 0));
}
