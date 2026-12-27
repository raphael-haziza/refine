// The instruction bar: Win+Ctrl, then C, opens a compact field next to the pointer for talking to
// Claude about the copied selection (or about nothing, with the cursor in a text field). Enter
// sends and Claude decides: it answers in the bar, or applies the request to the text and the bar
// closes; Ctrl+Enter always asks. Answers appear under the field and the bar grows smoothly to
// fit them; the conversation carries on until the bar closes. Shift+Enter adds a line, Esc or a
// click elsewhere closes it, and it can be dragged by its frame. Switching windows (Alt+Tab)
// keeps it open, on top, and it is in the Alt+Tab list to come back to. While Claude works its
// dots turn, as the chip's do. A row of small buttons under it: New (a conversation picked up
// again), Undo (the last rewrite), Explain (with a selection), Changes (why the
// last rewrite changed what it did; without a selection). It is the indicator's chip, morphing: the chip
// stretches into the bar around its own dots, which slide to the bar's left edge, and the bar
// folds back into the chip when it closes. It grows with its text up to MAX_LINES and gives
// focus back to the app before the job starts.

use super::*;
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};

const WIDTH: f32 = 420.0;
const PAD_X: f32 = 12.0;
const PAD_Y: f32 = 10.0;
const GLYPH: f32 = 30.0; // the dots icon on the left
const MAX_LINES: i32 = 6;
const MAX_ANSWER_LINES: i32 = 16; // past that the answer scrolls (mouse wheel)
const GROW: f32 = 0.07; // s: time constant of the bar's height easing
const MORPH_IN: f32 = 0.24; // s
const MORPH_OUT: f32 = 0.17;
const CHIP_H: f32 = 22.0;
const CHIP_PAD: f32 = 9.0; // text inset
const CHIP_GAP: f32 = 6.0;
const RESUME: Duration = Duration::from_secs(120); // a closed conversation can be picked up again
const RECENT: Duration = Duration::from_secs(600); // Undo / Explain stay offered this long
// Edit-control messages (winuser.h; windows-sys keeps them in a feature we do not otherwise need).
const EM_GETSEL: u32 = 0x00B0;
const EM_SETSEL: u32 = 0x00B1;
const EM_REPLACESEL: u32 = 0x00C2;
const EM_SCROLLCARET: u32 = 0x00B7;
const EM_GETLINECOUNT: u32 = 0x00BA;
const EM_SETMARGINS: u32 = 0x00D3;
const WM_MOUSELEAVE: u32 = 0x02A3;

// The stream whose reply is still wanted (0 = none); any other stops at its next fragment.
static LIVE_STREAM: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static NEXT_STREAM: Cell<u64> = const { Cell::new(1) };
    // A reply Claude decided to apply after the bar already closed: (stream, job id).
    static APPLYING: Cell<Option<(u64, u64)>> = const { Cell::new(None) };
    // The last conversation, kept after the bar closes: messages, the answer shown, when, and
    // the selection it was about.
    static LAST_CHAT: RefCell<Option<(Vec<serde_json::Value>, String, Instant, String)>> = const { RefCell::new(None) };
}

/// Where the selection came from, kept until the bar is answered.
pub struct Pending { pub target: HWND, pub text: String, pub lead: String, pub core: String, pub trail: String, pub app: String }

#[derive(Clone, Copy, PartialEq)]
enum Chip { New, Undo, Changes, Explain }

struct Bar {
    hwnd: HWND, edit: HWND, answer: HWND, font: HFONT, brush: HBRUSH,
    colors: Colors, scale: f32, line_h: i32, lines: i32, answer_lines: i32,
    answer_font: HFONT, answer_lh: i32, light: bool, spin: Option<Instant>,
    // The buttons: what each does, its label and width; the one under the pointer.
    chips: Vec<(Chip, Vec<u16>, i32)>, chip_font: HFONT, hover: Option<usize>,
    // Top-left and width; the height `h` (and `hf`, its smooth value) follows the content.
    x: i32, y: i32, w: i32, h: i32, hf: f32, bottom: i32,
    morphing: bool, settling: bool,
    // The chip's centre on screen (where the morph starts and ends), the dots' centre in the
    // finished bar, and what is on screen right now (window origin and dots centre).
    chip: (f32, f32), icon: (f32, f32), now: (i32, i32), dots: (f32, f32),
    edit_at: (i32, i32), // the text field's final screen position, kept still during the morph
    glyph: Vec<u32>, glyph_px: i32,
    pending: Option<Pending>, closing: bool, placeholder: &'static str,
    // The conversation sent to Claude, the reply streaming in (0 = none), what has arrived of
    // it, whether it was found to be an answer or an edit, and its result if it ended mid-close.
    history: Vec<serde_json::Value>, stream: u64, out: String, apply: Option<bool>, failed: bool,
    finished: Option<Result<String, String>>,
}

#[derive(Clone, Copy)]
struct Colors { bg: u32, text: u32, muted: u32, border: u32, answer: u32, rule: u32 }

thread_local! { static BAR: RefCell<Option<Bar>> = const { RefCell::new(None) }; }

fn bar<R>(f: impl FnOnce(&mut Bar) -> R) -> Option<R> { BAR.with(|b| b.borrow_mut().as_mut().map(f)) }

pub fn stop_stream() { LIVE_STREAM.store(0, Ordering::SeqCst); }

pub fn is_open() -> bool { BAR.with(|b| b.borrow().is_some()) }

/// Brings the bar to the front with the keyboard in its field (WM_ACTIVATE): when it opens, and
/// on Win+Ctrl, then C again. Windows only lets the foreground thread hand focus over, so this
/// borrows its input state for the call.
pub unsafe fn focus() {
    if let Some(hwnd) = bar(|b| b.hwnd) { force_foreground(hwnd); }
}

const fn rgb(r: u32, g: u32, b: u32) -> u32 { r | g << 8 | b << 16 }

pub unsafe fn open(pending: Pending, demo: Option<&str>) {
    let scale = GetDpiForSystem() as f32 / 96.0;
    let light = theme_is_light("AppsUseLightTheme");
    // The chip's palette: warm off-white or warm near-black.
    let colors = if light {
        Colors { bg: rgb(250, 249, 245), text: rgb(31, 30, 29), muted: rgb(143, 141, 134), border: rgb(222, 220, 214),
            answer: rgb(82, 80, 75), rule: rgb(236, 234, 228) }
    } else {
        Colors { bg: rgb(38, 38, 36), text: rgb(245, 244, 239), muted: rgb(138, 137, 132), border: rgb(62, 62, 59),
            answer: rgb(196, 194, 187), rule: rgb(50, 50, 48) }
    };
    let hinst = GetModuleHandleW(null());
    let cls = w("RefineBar");
    static REGISTERED: AtomicBool = AtomicBool::new(false);
    if !REGISTERED.swap(true, Ordering::SeqCst) {
        let mut wc: WNDCLASSW = zeroed();
        wc.hInstance = hinst;
        wc.lpfnWndProc = Some(bar_proc);
        wc.lpszClassName = cls.as_ptr();
        wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
        RegisterClassW(&wc);
    }
    let face = w("Segoe UI Variable Text");
    let font = CreateFontW(-(14.5 * scale).round() as i32, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
    // Answers are set a size smaller and in a softer ink, so they read as secondary to your words.
    let answer_font = CreateFontW(-(13.0 * scale).round() as i32, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
    let height_of = |f: HFONT| {
        let dc = GetDC(null_mut());
        let old = SelectObject(dc, f as _);
        let mut tm: TEXTMETRICW = zeroed();
        GetTextMetricsW(dc, &mut tm);
        SelectObject(dc, old);
        ReleaseDC(null_mut(), dc);
        tm.tmHeight
    };
    let (line_h, answer_lh) = (height_of(font), height_of(answer_font));
    let chip_font = CreateFontW(-(12.0 * scale).round() as i32, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
    let (pad_x, pad_y, glyph_w) = ((PAD_X * scale) as i32, (PAD_Y * scale) as i32, (GLYPH * scale) as i32);
    let height = 2 * pad_y + line_h;

    // The dots stay where the chip's are: the chip sits below-right of the pointer (as drawn by
    // the indicator thread), and the bar is laid out so its dots land on that spot, kept on the
    // pointer's monitor and above the pointer when there's no room below.
    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    let mut mi: MONITORINFO = zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    GetMonitorInfoW(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST), &mut mi);
    let wa = mi.rcWork;
    let width = ((WIDTH * scale) as i32).min(wa.right - wa.left - 16);
    let chip = if demo.is_some() {
        (((wa.left + wa.right) / 2 - width / 3) as f32, ((wa.top + wa.bottom) / 2) as f32)
    } else {
        (pt.x as f32 + CHIP_OFFSET.0 * scale, pt.y as f32 + CHIP_OFFSET.1 * scale)
    };
    let icon_off = (PAD_X * 0.4 * scale + glyph_w as f32 / 2.0, pad_y as f32 + line_h as f32 / 2.0);
    let x = ((chip.0 - icon_off.0).round() as i32).clamp(wa.left + 8, wa.right - width - 8);
    let room = (2 * pad_y + MAX_LINES * line_h) + 8;
    let below = (chip.1 - icon_off.1).round() as i32;
    let y = if below + room <= wa.bottom { below } else { pt.y - (14.0 * scale) as i32 - height };
    let icon = (x as f32 + icon_off.0, y as f32 + icon_off.1);
    let edit_at = (x + glyph_w + pad_x / 2, y + pad_y);

    // Not a tool window, so it is listed in Alt+Tab; owned by a hidden window, so it gets no
    // taskbar button.
    static OWNER: AtomicIsize = AtomicIsize::new(0);
    if OWNER.load(Ordering::SeqCst) == 0 {
        let o = CreateWindowExW(0, w("STATIC").as_ptr(), null(), WS_POPUP, 0, 0, 0, 0, null_mut(), null_mut(), hinst, null());
        OWNER.store(o as isize, Ordering::SeqCst);
    }
    let hwnd = CreateWindowExW(WS_EX_TOPMOST, cls.as_ptr(), w("Refine").as_ptr(), WS_POPUP | WS_CLIPCHILDREN,
        x, y, width, height, OWNER.load(Ordering::SeqCst) as HWND, null_mut(), hinst, null());
    let app_icon = make_icon(false);
    SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, app_icon as isize);
    SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, app_icon as isize);
    // Windows 11 rounded corners and a hairline border in the theme's colour.
    let set = |attr: u32, v: u32| { DwmSetWindowAttribute(hwnd, attr, &v as *const u32 as _, 4); };
    set(33, 2); // DWMWA_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND
    set(34, colors.border); // DWMWA_BORDER_COLOR
    set(20, (!light) as u32); // DWMWA_USE_IMMERSIVE_DARK_MODE

    let field = |style: i32| {
        let h = CreateWindowExW(0, w("EDIT").as_ptr(), null(), WS_CHILD | WS_VISIBLE | (ES_MULTILINE | ES_AUTOVSCROLL | style) as u32,
            glyph_w + pad_x / 2, pad_y, width - glyph_w - pad_x / 2 - pad_x, line_h, hwnd, null_mut(), hinst, null());
        SendMessageW(h, WM_SETFONT, font as usize, 0);
        SendMessageW(h, EM_SETMARGINS, (EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize, 0);
        SetWindowSubclass(h, Some(edit_proc), 1, 0);
        h
    };
    let edit = field(0);
    let answer = field(ES_READONLY); // sits below the window's edge until there is an answer
    SendMessageW(answer, WM_SETFONT, answer_font as usize, 0);
    SendMessageW(answer, EM_SETMARGINS, (EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize, 0); // a new font resets them

    // A conversation closed a moment ago is picked up again, if it was about this same selection
    // (or there is none now, e.g. right after its edit was pasted).
    let resumed = LAST_CHAT.with(|c| c.borrow_mut().take()).filter(|(_, _, at, core)| at.elapsed() < RESUME && (pending.core.is_empty() || *core == pending.core));
    let recent = LAST.lock().unwrap().as_ref().is_some_and(|l| l.at.elapsed() < RECENT);
    let mut kinds = Vec::new();
    if resumed.is_some() { kinds.push((Chip::New, "New")); }
    if recent { kinds.push((Chip::Undo, "Undo")); }
    if recent && pending.core.is_empty() { kinds.push((Chip::Changes, "Changes")); }
    if !pending.core.is_empty() { kinds.push((Chip::Explain, "Explain")); }
    let chips = {
        let dc = GetDC(null_mut());
        let old = SelectObject(dc, chip_font as _);
        let (room, gap, mut used) = (width - glyph_w - pad_x * 3 / 2, (CHIP_GAP * scale) as i32, 0);
        let mut chips = Vec::new();
        for (kind, label) in kinds {
            let text: Vec<u16> = label.encode_utf16().collect();
            let mut size: SIZE = zeroed();
            GetTextExtentPoint32W(dc, text.as_ptr(), text.len() as i32, &mut size);
            let cw = size.cx + 2 * (CHIP_PAD * scale) as i32;
            if used + cw > room { log(&format!("bar: no room for the \"{label}\" button")); continue; }
            used += cw + gap;
            chips.push((kind, text, cw));
        }
        SelectObject(dc, old);
        ReleaseDC(null_mut(), dc);
        chips
    };

    let glyph_px = glyph_w;
    let glyph = glyph_pixels(glyph_px, scale, light, colors.bg, None);
    BAR.with(|b| *b.borrow_mut() = Some(Bar {
        hwnd, edit, answer, font, brush: CreateSolidBrush(colors.bg), colors, scale, line_h, lines: 1, answer_lines: 0,
        answer_font, answer_lh, light, spin: None, chips, chip_font, hover: None,
        x, y, w: width, h: height, hf: height as f32, bottom: wa.bottom - 8, morphing: false, settling: false,
        chip, icon, now: (x, y), dots: icon, edit_at, glyph, glyph_px, closing: false,
        history: Vec::new(), stream: 0, out: String::new(), apply: None, failed: false, finished: None,
        placeholder: if pending.core.is_empty() { "What should Claude write?" } else { "Describe the change" },
        pending: Some(pending),
    }));
    bar(|b| { b.h = heights(b).2; b.hf = b.h as f32; });
    let resumed_answer = resumed.map(|(history, answer, _, _)| {
        bar(|b| { b.history = history; b.placeholder = "Follow up"; });
        answer
    });

    place(0.0); // start as the chip
    if let Some(text) = demo {
        SetWindowTextW(edit, w(text).as_ptr());
        fit(); // WM_SETTEXT sends no EN_CHANGE to a multi-line edit
        place(0.0);
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        bar(|b| b.morphing = true);
        morph(hwnd, true);
        bar(|b| { b.morphing = false; b.stream = 1; });
        delta(1, "@answer\nYes, a little: three hedges in a row blur your position. Say when, and keep one caveat.".into());
        return;
    } else {
        ShowWindow(hwnd, SW_SHOW);
        focus();
    }
    dot_hide(); // the bar now stands where the chip was, drawn the same
    bar(|b| b.morphing = true);
    if !morph(hwnd, true) { return; } // closed while it was opening
    let untouched = bar(|b| { b.morphing = false; b.stream == 0 && !b.history.is_empty() }) == Some(true);
    match resumed_answer.filter(|_| untouched) {
        Some(a) if !a.is_empty() => show_answer(answer, &a),
        _ => settle(), // anything typed during the morph
    }
}

/// The dots icon, composited over the bar's background so it can be blitted as is.
/// `turn`: seconds into the working motion (the chip's quarter turn, looped); None for the still grid.
fn glyph_pixels(size: i32, scale: f32, light: bool, bg: u32, turn: Option<f32>) -> Vec<u32> {
    let mut px = vec![0u32; (size * size) as usize];
    let sc = match turn {
        Some(t) => frame(Dot::Working, t % LAP, 0.0, CUSTOM).unwrap(),
        None => {
            let mut sc = frame(Dot::Working, 0.3, 0.0, 0).unwrap(); // mid-lap: the plain grid
            for d in &mut sc.dots { d[3] = 0.8; }
            sc
        }
    };
    paint(&mut px, size, &sc, scale, light, false, false);
    let (br, bgc, bb) = ((bg & 0xFF) as f32, ((bg >> 8) & 0xFF) as f32, ((bg >> 16) & 0xFF) as f32);
    px.iter().map(|&p| {
        let a = (p >> 24) as f32 / 255.0;
        let ch = |sh: u32, back: f32| (((p >> sh) & 0xFF) as f32 + back * (1.0 - a)).round().min(255.0) as u32;
        ch(16, br) << 16 | ch(8, bgc) << 8 | ch(0, bb)
    }).collect()
}

/// Puts the bar `k` of the way from the chip (0) to the finished bar (1): the window's rectangle
/// and the dots' centre are interpolated; the text field stays put on screen and is revealed by
/// the growing window.
unsafe fn place(k: f32) {
    let Some((hwnd, x, y, w, h, chip, icon, scale)) =
        bar(|b| (b.hwnd, b.x, b.y, b.w, b.h, b.chip, b.icon, b.scale)) else { return };
    let half = CHIP_HALF * scale;
    let lerp = |a: f32, b: f32| a + (b - a) * k;
    let (l, t) = (lerp(chip.0 - half, x as f32).round() as i32, lerp(chip.1 - half, y as f32).round() as i32);
    let (r, b) = (lerp(chip.0 + half, (x + w) as f32).round() as i32, lerp(chip.1 + half, (y + h) as f32).round() as i32);
    let dots = (lerp(chip.0, icon.0), lerp(chip.1, icon.1));
    bar(|b| { b.now = (l, t); b.dots = dots; });
    SetWindowPos(hwnd, null_mut(), l, t, r - l, b - t, SWP_NOZORDER | SWP_NOACTIVATE);
    layout();
    InvalidateRect(hwnd, null(), 0);
    UpdateWindow(hwnd);
}

/// Height of the input part (field plus padding), and of the whole bar for its content.
fn heights(b: &Bar) -> (i32, i32, i32) {
    let pad_y = (PAD_Y * b.scale) as i32;
    let input = 2 * pad_y + b.lines * b.line_h;
    let answer = input + if b.answer_lines > 0 { 1 + pad_y * 3 / 4 + b.answer_lines * b.answer_lh + pad_y } else { 0 };
    (input, answer, answer + if b.chips.is_empty() { 0 } else { (CHIP_H * b.scale) as i32 + pad_y })
}

/// The buttons' rectangles in window coordinates: a row under everything else, along the text.
fn chip_rects(b: &Bar) -> Vec<RECT> {
    let top = b.y + heights(b).1 - b.now.1;
    let (h, gap) = ((CHIP_H * b.scale) as i32, (CHIP_GAP * b.scale) as i32);
    let mut x = b.edit_at.0 - b.now.0;
    b.chips.iter().map(|(_, _, cw)| {
        let r = RECT { left: x, top, right: x + cw, bottom: top + h };
        x += cw + gap;
        r
    }).collect()
}

/// A pill of `fill` on `bg`, anti-aliased, as pixels for SetDIBitsToDevice.
fn pill(w: i32, h: i32, fill: u32, bg: u32) -> Vec<u32> {
    let r = h as f32 / 2.0;
    let ch = |c: u32, sh: u32| ((c >> sh) & 0xFF) as f32;
    (0..w * h).map(|i| {
        let (x, y) = ((i % w) as f32 + 0.5, (i / w) as f32 + 0.5);
        let d = ((x - x.clamp(r, w as f32 - r)).powi(2) + (y - r).powi(2)).sqrt() - r;
        let k = (0.5 - d).clamp(0.0, 1.0);
        let mixed = |sh: u32| (ch(bg, sh) + (ch(fill, sh) - ch(bg, sh)) * k).round() as u32;
        mixed(0) << 16 | mixed(8) << 8 | mixed(16) // COLORREF is BGR; DIB pixels are 0xRRGGBB
    }).collect()
}

fn chip_at(b: &Bar, x: i32, y: i32) -> Option<usize> {
    chip_rects(b).iter().position(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
}

/// A button was clicked (posted from the bar's window procedure, so the bar may close safely).
pub unsafe fn chip(i: usize) {
    let Some(Some(kind)) = bar(|b| b.chips.get(i).map(|c| c.0)) else { return };
    match kind {
        Chip::New => {
            let Some((answer, edit)) = bar(|b| {
                b.history.clear();
                b.out.clear();
                (b.stream, b.apply, b.failed) = (0, None, false); // a reply still coming is dropped
                b.chips.retain(|c| c.0 != Chip::New);
                b.hover = None;
                b.answer_lines = 0;
                b.placeholder = if b.pending.as_ref().is_some_and(|p| p.core.is_empty()) { "What should Claude write?" } else { "Describe the change" };
                (b.answer, b.edit)
            }) else { return };
            stop_stream();
            spin(false);
            SetWindowTextW(answer, w("").as_ptr());
            if let Some(hwnd) = bar(|b| b.hwnd) { InvalidateRect(hwnd, null(), 0); }
            InvalidateRect(edit, null(), 1);
            settle();
        }
        Chip::Undo => { close(false); undo_last(); }
        Chip::Explain => { send_text("Explain this clearly and briefly: what it is, what it does, anything notable.", "ask"); }
        Chip::Changes => {
            let Some((original, result)) = LAST.lock().unwrap().as_ref().map(|l| (l.original.clone(), l.result.clone())) else { return };
            send_text(&format!("Explain briefly the main changes between this original and its rewrite: a few short lines, each as \"old → new: why\".\n\nOriginal:\n{original}\n\nRewrite:\n{result}"), "ask");
        }
    }
}

/// Puts both fields at their screen-fixed spots inside the window as it is now: the answer sits
/// under a hairline below the input, and is revealed as the window grows over it.
unsafe fn layout() {
    let Some((edit, answer, now, edit_at, wf, lines, answer_lines, line_h, answer_lh, input, pad_y, y)) = bar(|b| {
        let field_w = b.w - (GLYPH * b.scale) as i32 - (PAD_X * b.scale) as i32 * 3 / 2;
        (b.edit, b.answer, b.now, b.edit_at, field_w, b.lines, b.answer_lines, b.line_h, b.answer_lh, heights(b).0, (PAD_Y * b.scale) as i32, b.y)
    }) else { return };
    let flags = SWP_NOZORDER | SWP_NOACTIVATE;
    SetWindowPos(edit, null_mut(), edit_at.0 - now.0, edit_at.1 - now.1, wf, lines * line_h, flags);
    SetWindowPos(answer, null_mut(), edit_at.0 - now.0, y + input + 1 + pad_y * 3 / 4 - now.1, wf, answer_lines * answer_lh, flags); // no height without an answer: it would cover the buttons
}

/// Eases the bar's height toward what its content needs, one step per DWM frame (exponential,
/// time constant GROW, so new targets mid-way blend in without a jolt), lifting the bar when it
/// would run off the bottom of the screen. Re-entrant calls just let the running loop pick up
/// the new target.
unsafe fn settle() {
    if bar(|b| b.morphing || std::mem::replace(&mut b.settling, true)) != Some(false) { return; }
    let mut last = Instant::now();
    loop {
        let dt = last.elapsed().as_secs_f32();
        last = Instant::now();
        let Some(Some((hwnd, x, y, w, h, shift))) = bar(|b| {
            if b.closing { return None; }
            let target = heights(b).2 as f32;
            b.hf += (target - b.hf) * (1.0 - (-dt / GROW).exp());
            if (target - b.hf).abs() < 0.5 { b.hf = target; }
            b.h = b.hf.round() as i32;
            let shift = (b.bottom - (b.y + b.h)).min(0);
            Some((b.hwnd, b.x, b.y, b.w, b.h, shift))
        }) else { break };
        if shift != 0 { move_by(0, shift); }
        SetWindowPos(hwnd, null_mut(), x, y + shift, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        layout();
        InvalidateRect(hwnd, null(), 0); // the rule and the buttons move with the answer
        if bar(|b| b.hf == heights(b).2 as f32) != Some(false) { break; }
        let mut msg: MSG = zeroed();
        while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
            if msg.message == WM_QUIT { PostQuitMessage(msg.wParam as i32); return; }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if DwmFlush() != 0 { std::thread::sleep(Duration::from_millis(8)); }
    }
    bar(|b| b.settling = false);
}

/// Moves every on-screen anchor of the bar by (dx, dy): after a drag, or to keep it on screen.
fn move_by(dx: i32, dy: i32) {
    bar(|b| {
        (b.x, b.y, b.now) = (b.x + dx, b.y + dy, (b.now.0 + dx, b.now.1 + dy));
        let (fx, fy) = (dx as f32, dy as f32);
        (b.chip, b.icon, b.dots) = ((b.chip.0 + fx, b.chip.1 + fy), (b.icon.0 + fx, b.icon.1 + fy), (b.dots.0 + fx, b.dots.1 + fy));
        b.edit_at = (b.edit_at.0 + dx, b.edit_at.1 + dy);
    });
}

/// Morphs the chip into the bar (ease-out, MORPH_IN) or the bar back into the chip (ease-in-out,
/// MORPH_OUT), one step per DWM frame, pumping messages so typing during the morph is not lost.
/// False when those messages closed the bar.
unsafe fn morph(hwnd: HWND, opening: bool) -> bool {
    let dur = if opening { MORPH_IN } else { MORPH_OUT };
    let t0 = Instant::now();
    loop {
        let p = (t0.elapsed().as_secs_f32() / dur).min(1.0);
        place(if opening { ease(p) } else { 1.0 - ease_in_out(p) });
        if p >= 1.0 { return true; }
        let mut msg: MSG = zeroed();
        while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
            if msg.message == WM_QUIT { PostQuitMessage(msg.wParam as i32); return false; }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if bar(|b| b.hwnd == hwnd && !(opening && b.closing)) != Some(true) { return false; }
        if DwmFlush() != 0 { std::thread::sleep(Duration::from_millis(8)); }
    }
}

/// Folds the bar back into the indicator's chip, pinned where it folds (not at the pointer, which
/// may have moved), and gives the keyboard back to the app. The chip fades out unless a job
/// follows (`job`). Returns where the selection came from.
unsafe fn close(job: bool) -> Option<(Pending, Option<Result<String, String>>)> {
    let hwnd = bar(|b| { let first = !b.closing; b.closing = true; first.then_some(b.hwnd) })??;
    bar(|b| b.morphing = true);
    morph(hwnd, false);
    *PIN.lock().unwrap() = bar(|b| b.chip);
    dot_show(Dot::Ready);
    if !job { dot_show(Dot::Cancel); }
    let mut b = BAR.with(|b| b.borrow_mut().take())?;
    // Keep the conversation for a moment. A reply cut off by the close is dropped with its
    // question; an edit still arriving is added by finish_apply once it is whole.
    if !job {
        stop_stream();
        if b.history.last().is_some_and(|m| m["role"] == "user") { b.history.pop(); }
    }
    if !b.history.is_empty() {
        let len = GetWindowTextLengthW(b.answer);
        let mut buf = vec![0u16; len as usize + 1];
        GetWindowTextW(b.answer, buf.as_mut_ptr(), buf.len() as i32);
        let shown = if b.apply == Some(true) { String::new() } else { String::from_utf16_lossy(&buf[..len as usize]).replace("\r\n", "\n") };
        let core = b.pending.as_ref().map(|p| p.core.clone()).unwrap_or_default();
        LAST_CHAT.with(|c| *c.borrow_mut() = Some((std::mem::take(&mut b.history), shown, Instant::now(), core)));
    }
    let app_icon = SendMessageW(hwnd, WM_GETICON, ICON_BIG as usize, 0) as HICON;
    DestroyWindow(hwnd);
    DestroyIcon(app_icon);
    DeleteObject(b.font as _);
    DeleteObject(b.answer_font as _);
    DeleteObject(b.chip_font as _);
    DeleteObject(b.brush as _);
    let pending = b.pending?;
    if !pending.target.is_null() { SetForegroundWindow(pending.target); }
    Some((pending, b.finished))
}

/// Esc, a click elsewhere: close without doing anything (a reply still streaming is dropped).
pub unsafe fn finish() { close(false); }

/// Sends what is in the field as the next message. `ask` (Ctrl+Enter) asks for an answer; plain
/// Enter lets Claude choose between answering and applying.
pub unsafe fn send(ask: bool) {
    let Some(edit) = bar(|b| b.edit) else { return };
    let len = GetWindowTextLengthW(edit);
    let mut buf = vec![0u16; len as usize + 1];
    GetWindowTextW(edit, buf.as_mut_ptr(), buf.len() as i32);
    let message = String::from_utf16_lossy(&buf[..len as usize]).replace("\r\n", "\n");
    if send_text(message.trim(), if ask { "ask" } else { "auto" }) { SetWindowTextW(edit, w("").as_ptr()); fit(); }
}

/// Sends `message` to Claude in `mode` (ask or auto; see custom.txt). False when there is
/// nothing to send or a reply is still coming.
unsafe fn send_text(message: &str, mode: &str) -> bool {
    let Some(Some((answer, mut history, first, core, app))) = bar(|b| {
        if b.stream != 0 || b.closing || message.is_empty() { return None; }
        let p = b.pending.as_ref();
        Some((b.answer, b.history.clone(), b.history.is_empty(), p.map(|p| p.core.clone()).unwrap_or_default(), p.map(|p| p.app.clone()).unwrap_or_default()))
    }) else { return false };
    let mut content = if first { format!("<text>\n{core}\n</text>\n\n") } else { String::new() };
    content += &format!("<mode>{mode}</mode>\n<message>\n{message}\n</message>");
    history.push(serde_json::json!({"role": "user", "content": content}));

    let stream = NEXT_STREAM.with(|n| { let s = n.get(); n.set(s + 1); s });
    LIVE_STREAM.store(stream, Ordering::SeqCst);
    bar(|b| {
        (b.history, b.stream, b.apply, b.failed, b.finished) = (history.clone(), stream, None, false, None);
        b.out.clear();
        b.placeholder = "Follow up";
        b.answer_lines = 0; // the previous answer gives way; the new one grows in as it arrives
    });
    SetWindowTextW(answer, w("").as_ptr());
    spin(true);
    settle();

    std::thread::spawn(move || {
        let main = MAIN.load(Ordering::SeqCst) as HWND;
        let r = stream_reply(PROMPTS[CUSTOM], &app, &history, |piece| {
            PostMessageW(main, WM_APP_BAR_DELTA, stream as usize, Box::into_raw(Box::new(piece.to_string())) as isize);
            LIVE_STREAM.load(Ordering::SeqCst) == stream
        });
        if let Err(e) = &r { log(e); }
        PostMessageW(main, WM_APP_BAR_END, stream as usize, Box::into_raw(Box::new(r)) as isize);
    });
    true
}

/// "@answer"/"@apply" on the reply's first line, and the reply without it. None while the first
/// line is still arriving.
fn split_marker(out: &str, done: bool) -> Option<(bool, &str)> {
    let (first, rest) = match out.split_once('\n') { Some(p) => p, None if done => (out, ""), None => return None };
    Some(match first.trim() {
        "@apply" => (true, rest),
        "@answer" => (false, rest),
        _ => (false, out), // no marker: show it as an answer, never replace text on a guess
    })
}

/// A piece of the streaming reply: shown as it arrives when it is an answer; when it is an edit,
/// the bar closes at once and the indicator takes over while the rest arrives.
pub unsafe fn delta(stream: u64, piece: String) {
    let Some(Some((answer, shown))) = bar(|b| {
        if b.stream != stream || b.closing { return None; }
        b.out.push_str(&piece);
        let (apply, rest) = split_marker(&b.out, false)?;
        b.apply = Some(apply);
        Some((b.answer, (!apply).then(|| rest.trim_start().to_string())))
    }) else { return };
    match shown {
        Some(text) if !text.is_empty() => { spin(false); show_answer(answer, &text) }
        Some(_) => {}
        None => apply_now(stream),
    }
}

unsafe fn show_answer(answer: HWND, text: &str) {
    SetWindowTextW(answer, w(&text.replace('\n', "\r\n")).as_ptr());
    let lines = (SendMessageW(answer, EM_GETLINECOUNT, 0, 0) as i32).clamp(1, MAX_ANSWER_LINES);
    bar(|b| b.answer_lines = lines);
    InvalidateRect(answer, null(), 1);
    settle();
}

/// Turns the bar's dots while Claude works (true), or settles them back into the still grid.
unsafe fn spin(on: bool) {
    let Some((hwnd, was)) = bar(|b| (b.hwnd, b.spin.is_some())) else { return };
    if on == was { return; }
    if on {
        bar(|b| b.spin = Some(Instant::now()));
        SetTimer(hwnd, 1, 15, None);
    } else {
        KillTimer(hwnd, 1);
        bar(|b| { b.spin = None; b.glyph = glyph_pixels(b.glyph_px, b.scale, b.light, b.colors.bg, None); });
        invalidate_glyph();
    }
}

unsafe fn invalidate_glyph() {
    let Some((hwnd, r)) = bar(|b| {
        let (cx, cy, s) = (b.dots.0 - b.now.0 as f32, b.dots.1 - b.now.1 as f32, b.glyph_px as f32 / 2.0 + 1.0);
        (b.hwnd, RECT { left: (cx - s) as i32, top: (cy - s) as i32, right: (cx + s) as i32 + 1, bottom: (cy + s) as i32 + 1 })
    }) else { return };
    InvalidateRect(hwnd, &r, 0);
}

/// Claude chose to edit: close the bar into the working chip and start the job; the reply's end
/// (now or later) becomes its result.
unsafe fn apply_now(stream: u64) {
    let Some((pending, finished)) = close(true) else { return };
    wait(40); // let the app take the keyboard back
    let id = begin_job(pending, CUSTOM);
    match finished {
        Some(r) => finish_apply(id, r),
        None => APPLYING.with(|a| a.set(Some((stream, id)))),
    }
}

/// The text of a reply that edits ("@apply"); an error for anything else.
fn edit_text(r: Result<String, String>) -> Result<String, String> {
    r.and_then(|full| match split_marker(&full, true) {
        Some((true, text)) if !text.trim().is_empty() => Ok(text.to_string()),
        _ => Err("not an edit".into()),
    })
}

fn finish_apply(id: u64, r: Result<String, String>) {
    LAST_CHAT.with(|c| if let Some((history, ..)) = c.borrow_mut().as_mut() {
        if history.last().is_some_and(|m| m["role"] == "user") {
            match &r {
                Ok(full) => history.push(serde_json::json!({"role": "assistant", "content": full})),
                Err(_) => { history.pop(); }
            }
        }
    });
    unsafe { post_result(id, edit_text(r)); }
}

/// The reply is complete (or failed).
pub unsafe fn end(stream: u64, r: Result<String, String>) {
    if let Some((s, id)) = APPLYING.with(|a| a.get()) {
        if s == stream { APPLYING.with(|a| a.set(None)); return finish_apply(id, r); }
    }
    let Some(Some(answer)) = bar(|b| (b.stream == stream).then_some(b.answer)) else { return };
    spin(false);
    // Mid-close for an edit: hand the result to apply_now.
    if bar(|b| b.closing).unwrap_or(true) { bar(|b| b.finished = Some(r)); return; }
    match r {
        Ok(full) => {
            match split_marker(&full, true) {
                Some((true, _)) => { bar(|b| { b.finished = Some(Ok(full.clone())); b.stream = 0; }); return apply_now(stream); }
                Some((false, text)) => show_answer(answer, text.trim()),
                None => {}
            }
            bar(|b| { b.history.push(serde_json::json!({"role": "assistant", "content": full})); b.stream = 0; });
        }
        Err(e) => {
            bar(|b| { b.history.pop(); b.stream = 0; b.failed = true; });
            show_answer(answer, &format!("Couldn't reach Claude ({})", e.chars().take(80).collect::<String>()));
        }
    }
}

/// Fits the field to its text, up to MAX_LINES (past that it scrolls), and the bar around it.
unsafe fn fit() {
    let Some((edit, old)) = bar(|b| (b.edit, b.lines)) else { return };
    let lines = (SendMessageW(edit, EM_GETLINECOUNT, 0, 0) as i32).clamp(1, MAX_LINES);
    if lines == old { return; }
    bar(|b| b.lines = lines);
    layout();
    SendMessageW(edit, EM_SCROLLCARET, 0, 0);
    settle();
}

unsafe extern "system" fn bar_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => return 1,
        WM_TIMER => {
            if let Some(Some(t)) = bar(|b| b.spin.map(|s| s.elapsed().as_secs_f32())) {
                bar(|b| b.glyph = glyph_pixels(b.glyph_px, b.scale, b.light, b.colors.bg, Some(t)));
                invalidate_glyph();
            }
            return 0;
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = zeroed();
            let dc = BeginPaint(hwnd, &mut ps);
            if let Some((brush, glyph, size, now, dots)) = bar(|b| (b.brush, b.glyph.clone(), b.glyph_px, b.now, b.dots)) {
                FillRect(dc, &ps.rcPaint, brush);
                let mut bi: BITMAPINFO = zeroed();
                bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
                (bi.bmiHeader.biWidth, bi.bmiHeader.biHeight) = (size, -size);
                (bi.bmiHeader.biPlanes, bi.bmiHeader.biBitCount) = (1, 32);
                let (left, top) = ((dots.0 - now.0 as f32 - size as f32 / 2.0).round() as i32, (dots.1 - now.1 as f32 - size as f32 / 2.0).round() as i32);
                SetDIBitsToDevice(dc, left, top, size as u32, size as u32, 0, 0, 0, size as u32,
                    glyph.as_ptr() as _, &bi, DIB_RGB_COLORS);
                // A faint rule between your message and the answer, spanning the text column only.
                if let Some(Some((line_y, rule, left, right))) = bar(|b| (b.answer_lines > 0).then(|| {
                    (b.y + heights(b).0 - b.now.1, b.colors.rule, b.edit_at.0 - b.now.0, b.x + b.w - b.now.0 - (PAD_X * b.scale) as i32)
                })) {
                    let pen = CreateSolidBrush(rule);
                    let r = RECT { left, top: line_y, right, bottom: line_y + 1 };
                    FillRect(dc, &r, pen);
                    DeleteObject(pen as _);
                }
                // The buttons: quiet pills that lift a shade under the pointer.
                if let Some((rects, labels, hover, c, chip_font)) = bar(|b| (chip_rects(b), b.chips.iter().map(|c| c.1.clone()).collect::<Vec<_>>(), b.hover, b.colors, b.chip_font)) {
                    let old = SelectObject(dc, chip_font as _);
                    SetBkMode(dc, TRANSPARENT as i32);
                    for (i, (r, label)) in rects.iter().zip(&labels).enumerate() {
                        let on = hover == Some(i);
                        let (cw, chh) = (r.right - r.left, r.bottom - r.top);
                        let px = pill(cw, chh, if on { c.border } else { c.rule }, c.bg);
                        let mut bi: BITMAPINFO = zeroed();
                        bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
                        (bi.bmiHeader.biWidth, bi.bmiHeader.biHeight) = (cw, -chh);
                        (bi.bmiHeader.biPlanes, bi.bmiHeader.biBitCount) = (1, 32);
                        SetDIBitsToDevice(dc, r.left, r.top, cw as u32, chh as u32, 0, 0, 0, chh as u32, px.as_ptr() as _, &bi, DIB_RGB_COLORS);
                        SetTextColor(dc, if on { c.text } else { c.muted });
                        let mut tr = *r;
                        DrawTextW(dc, label.as_ptr(), label.len() as i32, &mut tr, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                    }
                    SelectObject(dc, old);
                }
            }
            EndPaint(hwnd, &ps);
            return 0;
        }
        // The answer field is read-only, so it asks for static colours: a softer ink, muted on failure.
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
            if let Some((c, brush, ink)) = bar(|b| {
                let ink = if lp as HWND != b.answer { b.colors.text } else if b.failed { b.colors.muted } else { b.colors.answer };
                (b.colors, b.brush, ink)
            }) {
                SetTextColor(wp as HDC, ink);
                SetBkColor(wp as HDC, c.bg);
                return brush as LRESULT;
            }
        }
        WM_COMMAND if (wp >> 16) as u32 == EN_CHANGE => fit(),
        // Its frame (everything but the text field, which is its own window) drags it, the
        // native way: Windows runs the move loop, with its usual feel.
        WM_NCHITTEST => {
            let (x, y) = ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
            let on_chip = bar(|b| chip_at(b, x - b.now.0, y - b.now.1).is_some()) == Some(true);
            return if on_chip { HTCLIENT } else { HTCAPTION } as LRESULT;
        }
        WM_SETCURSOR if (lp & 0xFFFF) as u32 == HTCLIENT => { SetCursor(LoadCursorW(null_mut(), IDC_HAND)); return 1; }
        WM_MOUSEMOVE | WM_MOUSELEAVE => {
            let (x, y) = ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
            let hover = if msg == WM_MOUSELEAVE { None } else { bar(|b| chip_at(b, x, y)).flatten() };
            if bar(|b| std::mem::replace(&mut b.hover, hover) != hover) == Some(true) { InvalidateRect(hwnd, null(), 0); }
            if msg == WM_MOUSEMOVE {
                let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                TrackMouseEvent(&mut tme);
            }
            return 0;
        }
        WM_LBUTTONUP => {
            let (x, y) = ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
            if let Some(Some(i)) = bar(|b| chip_at(b, x, y)) { PostMessageW(MAIN.load(Ordering::SeqCst) as HWND, WM_APP_BAR_CHIP, i, 0); }
            return 0;
        }
        // After a drag, move everything the morph is anchored to by the same amount, and give
        // the text field the keyboard back.
        WM_EXITSIZEMOVE => {
            let mut r: RECT = zeroed();
            GetWindowRect(hwnd, &mut r);
            if let Some((dx, dy, edit)) = bar(|b| (r.left - b.now.0, r.top - b.now.1, b.edit)) {
                move_by(dx, dy);
                SetFocus(edit);
            }
        }
        // A click elsewhere closes the bar without doing anything; switching windows with the
        // keyboard (Alt+Tab, Win) keeps it. A click is the only way out with a mouse button down.
        WM_ACTIVATE if (wp & 0xFFFF) as u32 == WA_INACTIVE => {
            let click = [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter().any(|&k| GetAsyncKeyState(k as i32) < 0);
            if click && bar(|b| !b.closing) == Some(true) { PostMessageW(MAIN.load(Ordering::SeqCst) as HWND, WM_APP_BAR_DONE, 0, 0); }
        }
        // Back to the bar (Alt+Tab, a click on it): the keyboard goes to the field.
        WM_ACTIVATE => { if let Some(edit) = bar(|b| b.edit) { SetFocus(edit); } return 0; }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

unsafe fn delete_word(edit: HWND, back: bool) {
    if GetWindowLongW(edit, GWL_STYLE) & ES_READONLY != 0 { return; }
    let (mut start, mut end) = (0u32, 0u32);
    SendMessageW(edit, EM_GETSEL, &mut start as *mut u32 as usize, &mut end as *mut u32 as isize);
    if start == end {
        let len = GetWindowTextLengthW(edit);
        let mut buf = vec![0u16; len as usize + 1];
        GetWindowTextW(edit, buf.as_mut_ptr(), buf.len() as i32);
        let text = &buf[..len as usize];
        let (s, e) = word_span(text, start as usize, back);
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

unsafe extern "system" fn edit_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    let main = MAIN.load(Ordering::SeqCst) as HWND;
    let shift = GetKeyState(VK_SHIFT as i32) < 0;
    let ctrl = GetKeyState(VK_CONTROL as i32) < 0;
    match msg {
        WM_KEYDOWN if wp == VK_ESCAPE as usize => { PostMessageW(main, WM_APP_BAR_DONE, 0, 0); return 0; }
        WM_KEYDOWN if wp == b'A' as usize && ctrl => { SendMessageW(hwnd, EM_SETSEL, 0, -1); return 0; }
        // The classic edit control has no word deletion: Ctrl+Backspace / Ctrl+Delete would type a
        // box character. Delete the word before / after the caret instead (a selection, if any).
        WM_KEYDOWN if ctrl && (wp == VK_BACK as usize || wp == VK_DELETE as usize) => {
            delete_word(hwnd, wp == VK_BACK as usize);
            return 0;
        }
        WM_CHAR if wp == 0x7F => return 0, // the character Ctrl+Backspace produces
        // Enter sends (Claude answers or applies), Ctrl+Enter asks, Shift+Enter is a new line.
        // (The Ctrl+A and Esc characters would beep.)
        WM_CHAR if (wp == 13 || wp == 10) && !shift => { PostMessageW(main, WM_APP_BAR_SEND, ctrl as usize, 0); return 0; }
        WM_CHAR if wp == 1 || wp == 27 => return 0,
        WM_PAINT => {
            let r = DefSubclassProc(hwnd, msg, wp, lp);
            if GetWindowTextLengthW(hwnd) == 0 {
                if let Some(Some((font, c, placeholder))) = bar(|b| (hwnd == b.edit).then_some((b.font, b.colors, b.placeholder))) {
                    let dc = GetDC(hwnd);
                    let old = SelectObject(dc, font as _);
                    SetTextColor(dc, c.muted);
                    SetBkMode(dc, TRANSPARENT as i32);
                    let s: Vec<u16> = placeholder.encode_utf16().collect();
                    TextOutW(dc, 1, 0, s.as_ptr(), s.len() as i32);
                    SelectObject(dc, old);
                    ReleaseDC(hwnd, dc);
                }
            }
            return r;
        }
        WM_NCDESTROY => { RemoveWindowSubclass(hwnd, Some(edit_proc), 1); }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}
