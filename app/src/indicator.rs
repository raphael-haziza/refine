// Four dots under the pointer, straight on the screen: no chip, no panel. They breathe while
// waiting for the letter, pass a light around while the rewrite is made, stack into a text cursor
// to ask a question (writing it as they sweep right, wiping it on the way back), and merge into
// one green or red dot at the end. Behind them only a soft veil in the backdrop's own colour, so
// they stay readable over text.
//
// Every value on screen is a spring (Spring), which keeps its speed when its target changes: any
// state can interrupt any other without a jump. The thread draws one frame per composition and
// steps time by the display's own vertical blanks, not by when it happened to wake up.

use std::collections::HashMap;
use std::f32::consts::{PI, TAU};
use std::sync::Mutex;
use std::time::Duration;

use windows_sys::Win32::Graphics::Dwm::{DwmFlush, DwmGetCompositionTimingInfo, DWM_TIMING_INFO};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Performance::QueryPerformanceFrequency;
use windows_sys::Win32::System::Threading::{CreateEventW, GetCurrentThread, SetEvent, SetThreadPriority, INFINITE, THREAD_PRIORITY_HIGHEST};

use crate::win::*;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Dot { Ready, Working, Ask, Done, Parked, Cancel, Error }

/// The question on screen and the answer typed so far, with its caret and selection.
#[derive(Clone, Default, PartialEq)]
pub struct Line { pub question: String, pub answer: Vec<char>, pub caret: usize, pub selected: (usize, usize) }

// What to show, counted so that the same state twice is still a change; None = hidden.
static SHOW: Mutex<(Option<Dot>, u32)> = Mutex::new((None, 0));
static LINE: Mutex<Option<Line>> = Mutex::new(None);
static WAKE: AtomicIsize = AtomicIsize::new(0);
/// Frames shown, and those that came late (for --demo).
pub static FRAMES: AtomicU32 = AtomicU32::new(0);
pub static LATE: AtomicU32 = AtomicU32::new(0);

pub fn start(scale: f32) {
    WAKE.store(unsafe { CreateEventW(null(), 0, 0, null()) } as isize, Ordering::SeqCst);
    std::thread::spawn(move || unsafe { indicator_thread(scale) });
}

pub fn dot_show(state: Dot) {
    let mut s = SHOW.lock().unwrap();
    // Cancel only ends visible dots; the others may also appear on their own.
    if s.0.is_none() && state == Dot::Cancel { return; }
    *s = (Some(state), s.1 + 1);
    drop(s);
    unsafe { SetEvent(WAKE.load(Ordering::SeqCst) as HANDLE) };
}

/// The line Dot::Ask shows: set it before the state, then on every edit.
pub fn set_line(line: Line) { *LINE.lock().unwrap() = Some(line); }

unsafe fn indicator_thread(scale: f32) {
    SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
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
    let (cw, ch) = canvas_size(scale);
    let (dc, bits) = dib(cw, ch);
    let px = std::slice::from_raw_parts_mut(bits, (cw * ch) as usize);
    let wake = WAKE.load(Ordering::SeqCst) as HANDLE;
    let mut stage = Stage::new(scale);
    let (mut shown, mut seen, mut clock, mut behind) = (false, 0, None, None::<Backdrop>);
    for c in ' '..='~' { stage.font.glyph(c); } // drawn now, not in the middle of a sweep
    loop {
        let mut msg: MSG = zeroed();
        while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 { DispatchMessageW(&msg); }
        let (state, count) = *SHOW.lock().unwrap();
        let Some(state) = state else {
            if shown { ShowWindow(hwnd, SW_HIDE); (shown, clock, behind) = (false, None, None); }
            MsgWaitForMultipleObjects(1, &wake, 0, INFINITE, QS_ALLINPUT);
            continue;
        };
        let mut cur = POINT { x: 0, y: 0 };
        GetCursorPos(&mut cur);
        let pointer = (cur.x as f32 + OFFSET.0 * scale, cur.y as f32 + OFFSET.1 * scale);
        if seen != count {
            seen = count;
            if !shown {
                let mut on = 1i32;
                SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, &mut on as *mut i32 as _, 0);
                stage.appear(pointer, on == 0);
            }
            stage.show(state, work_area(cur));
        }
        if state == Dot::Ask { if let Some(l) = &*LINE.lock().unwrap() { stage.set_line(l); } }
        if stage.over() {
            let mut s = SHOW.lock().unwrap();
            if s.1 == count { s.0 = None; } // unless a newer state arrived meanwhile
            continue;
        }
        let now = vblank();
        let dt = clock.map_or(0.0, |c| now - c) as f32;
        clock = Some(now);
        if shown {
            FRAMES.fetch_add(1, Ordering::Relaxed);
            if dt as f64 > 1.5 * refresh_period() { LATE.fetch_add(1, Ordering::Relaxed); }
        }
        let area = stage.surroundings();
        // Only a pointer that travelled far needs another look.
        if behind.as_ref().is_none_or(|b| stage.pinned.is_none() && !b.holds(&area)) { behind = Some(Backdrop::capture(stage.home_at(), scale)); }
        stage.backdrop(behind.as_ref().unwrap().colour(&area));
        stage.step(dt.min(0.05), pointer);
        let (origin, size) = stage.paint(px, cw, ch);
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        UpdateLayeredWindow(hwnd, null_mut(), &origin, &size, dc, &POINT { x: 0, y: 0 }, 0, &blend, ULW_ALPHA);
        if !shown { ShowWindow(hwnd, SW_SHOWNOACTIVATE); shown = true; }
        if DwmFlush() != 0 { std::thread::sleep(Duration::from_millis(8)); }
    }
}

unsafe fn timing() -> DWM_TIMING_INFO {
    let mut t: DWM_TIMING_INFO = zeroed();
    t.cbSize = size_of::<DWM_TIMING_INFO>() as u32;
    DwmGetCompositionTimingInfo(null_mut(), &mut t);
    t
}

unsafe fn seconds(ticks: u64) -> f64 {
    let mut f = 1i64;
    QueryPerformanceFrequency(&mut f);
    ticks as f64 / f as f64
}

/// When the display last refreshed, in seconds: evenly spaced, unlike the moments we wake up.
unsafe fn vblank() -> f64 { seconds(timing().qpcVBlank) }

unsafe fn refresh_period() -> f64 { seconds(timing().qpcRefreshPeriod) }

unsafe fn work_area(at: POINT) -> RECT {
    let mut mi: MONITORINFO = zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST), &mut mi);
    mi.rcWork
}

// ---------------------------------------------------------------- what is behind the dots

/// The screen around the dots as it was just before they appeared. Reading the screen stalls the
/// compositor for a frame or two, so it is done once, while there is nothing to animate, over an
/// area wide enough for the pointer to wander and for the line. Never leaves this struct.
struct Backdrop { area: RECT, px: Vec<u32> }

impl Backdrop {
    unsafe fn capture(around: (f32, f32), scale: f32) -> Backdrop {
        let (x, y, dx, dy) = (around.0 as i32, around.1 as i32, (640.0 * scale) as i32, (400.0 * scale) as i32);
        let area = RECT { left: x - dx, top: y - dy, right: x + dx, bottom: y + dy };
        let (dc, bits) = dib(2 * dx, 2 * dy);
        let screen = GetDC(null_mut());
        BitBlt(dc, 0, 0, 2 * dx, 2 * dy, screen, area.left, area.top, SRCCOPY);
        ReleaseDC(null_mut(), screen);
        let px = std::slice::from_raw_parts(bits, (4 * dx * dy) as usize).to_vec();
        let bmp = GetCurrentObject(dc, OBJ_BITMAP as u32);
        DeleteDC(dc);
        DeleteObject(bmp);
        Backdrop { area, px }
    }

    fn holds(&self, r: &RECT) -> bool { r.left >= self.area.left && r.top >= self.area.top && r.right <= self.area.right && r.bottom <= self.area.bottom }

    /// The median colour (0xRRGGBB) behind `r`: text there does not count.
    fn colour(&self, r: &RECT) -> u32 {
        let a = &self.area;
        let across = (r.left.max(a.left) - a.left) as usize..(r.right.min(a.right) - a.left).max(0) as usize;
        let rows = (r.top.max(a.top)..r.bottom.min(a.bottom)).step_by(3);
        median(&rows.flat_map(|y| {
            let row = (y - a.top) as usize * (a.right - a.left) as usize;
            self.px[row..].iter().take(across.end).skip(across.start).step_by(2).copied()
        }).collect::<Vec<_>>())
    }
}

fn median(px: &[u32]) -> u32 {
    [16, 8, 0].iter().fold(0, |c, sh| {
        let mut n = [0usize; 256];
        for p in px { n[(p >> sh & 0xFF) as usize] += 1; }
        let mut sum = 0;
        c << 8 | n.iter().position(|k| { sum += k; sum * 2 >= px.len().max(1) }).unwrap_or(0) as u32
    })
}

// ---------------------------------------------------------------- motion

/// A value that moves like a mass on a spring. The step is the exact solution, so the motion is
/// the same at 60 and 240 Hz.
#[derive(Clone, Copy, Default)]
struct Spring { x: f32, v: f32 }

impl Spring {
    fn at(x: f32) -> Spring { Spring { x, v: 0.0 } }

    /// `speed`: how fast it gets there (1/s); `damping`: 1 settles without overshoot.
    fn to(&mut self, target: f32, speed: f32, damping: f32, dt: f32) {
        let z = damping.min(0.999);
        let wd = speed * (1.0 - z * z).sqrt();
        let (a, zw) = (self.x - target, z * speed);
        let b = (self.v + zw * a) / wd;
        let (e, (s, c)) = ((-zw * dt).exp(), (wd * dt).sin_cos());
        self.x = target + e * (a * c + b * s);
        self.v = e * ((b * wd - zw * a) * c - (a * wd + zw * b) * s);
    }
}

fn smooth(a: f32, b: f32, x: f32) -> f32 { let t = ((x - a) / (b - a)).clamp(0.0, 1.0); t * t * t * (t * (t * 6.0 - 15.0) + 10.0) }
fn mix(a: f32, b: f32, k: f32) -> f32 { a + (b - a) * k }

// Geometry at 100% scale, in pixels.
const OFFSET: (f32, f32) = (24.0, 26.0); // the dots' centre from the pointer's hotspot
const GRID: [(f32, f32); 4] = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)]; // clockwise
const STACK: [f32; 4] = [-1.5, -0.5, 1.5, 0.5]; // each dot's place in the text cursor
const PITCH: f32 = 3.25;
const RADIUS: f32 = 1.6;
const ROW: f32 = 22.0;
const LINE_WIDTH: f32 = 560.0;
const MIN_WIDTH: f32 = 320.0;
const FEATHER: f32 = 13.0; // the veil's soft edge
const GREEN: [f32; 3] = [89.0, 184.0, 120.0];
const RED: [f32; 3] = [224.0, 89.0, 79.0];
const DARK_INK: [f32; 3] = [22.0, 24.0, 27.0];
const LIGHT_INK: [f32; 3] = [221.0, 226.0, 234.0];
const QUIET: f32 = 0.72; // the question's opacity next to the answer's

fn canvas_size(scale: f32) -> (i32, i32) { (((LINE_WIDTH + 100.0) * scale) as i32, ((7.0 * ROW + 60.0) * scale) as i32) }

#[derive(Clone, Copy, Default)]
struct Mark { x: Spring, y: Spring, r: Spring, a: Spring }

struct Letter { ch: char, on: bool, x: Spring, y: Spring, a: Spring }

/// Everything on screen, in physical pixels: the dots and the letters relative to `home`.
struct Stage {
    state: Dot, t: f32, scale: f32, still: bool, font: Font,
    home: (Spring, Spring), pinned: Option<(f32, f32)>, area: RECT, shake: Spring,
    dots: [Mark; 4], tint: [Spring; 3], ink: [Spring; 3], bg: [Spring; 3], veil: Spring,
    edge: [Spring; 4], // the veil's left, top, right and bottom
    // The line: its letters, where each stands (x, row), and `head`, the point along it the dots
    // are heading for. Letters appear once the dots have passed them and, when leaving, go as the
    // dots come back over them.
    letters: Vec<Letter>, spots: Vec<(f32, usize)>, line: Line, asked: usize, width: f32,
    head: Spring, written: bool, edited: f32, dt: f32,
}

impl Stage {
    fn new(scale: f32) -> Stage {
        Stage {
            state: Dot::Ready, t: 0.0, scale, still: false, font: Font::new(scale),
            home: Default::default(), pinned: None, area: RECT { left: 0, top: 0, right: 0, bottom: 0 }, shake: Default::default(),
            dots: Default::default(), tint: Default::default(), ink: Default::default(), bg: Default::default(), veil: Default::default(),
            edge: Default::default(), letters: Vec::new(), spots: vec![(0.0, 0)], line: Line::default(), asked: 0, width: 0.0,
            head: Default::default(), written: false, edited: 0.0, dt: 0.0,
        }
    }

    /// From nothing: one point at the pointer, which opens into the four dots.
    fn appear(&mut self, pointer: (f32, f32), still: bool) {
        self.still = still;
        self.home = (Spring::at(pointer.0), Spring::at(pointer.1));
        (self.pinned, self.shake, self.veil) = (None, Spring::default(), Spring::default());
        (self.dots, self.edge) = (Default::default(), Default::default());
        self.bg[0].x = -1.0; // take the first backdrop as it is
        self.letters.clear();
        self.head = Spring::default();
    }

    fn show(&mut self, state: Dot, area: RECT) {
        if state == Dot::Ask {
            self.area = area;
            self.letters.clear();
            (self.line, self.spots) = (Line::default(), vec![(0.0, 0)]);
            (self.head, self.written) = (Spring::default(), false);
            // Where the dots are, moved left only if the line would get too narrow.
            let s = self.scale;
            let right = area.right as f32 - 28.0 * s;
            let x = self.home.0.x.min(right - MIN_WIDTH * s).max(area.left as f32 + 28.0 * s).round();
            self.width = (right - x).min(LINE_WIDTH * s);
            self.pinned = Some((x, self.home.1.x.round()));
        }
        if state == Dot::Error { self.shake.v = 200.0 * self.scale; }
        if matches!(state, Dot::Done | Dot::Parked | Dot::Error) {
            let to = if state == Dot::Error { RED } else { GREEN };
            // White or black turning into the colour, not one status colour into the other.
            self.tint = to.map(Spring::at);
        }
        (self.state, self.t) = (state, 0.0);
    }

    /// Whether the last state has played out.
    fn over(&self) -> bool {
        let end = match self.state { Dot::Done => 0.72, Dot::Parked => 1.25, Dot::Error => 0.95, Dot::Cancel if !self.letters.is_empty() => 0.6, Dot::Cancel => 0.24, _ => return false };
        self.t >= end
    }

    fn backdrop(&mut self, c: u32) {
        let to = [16, 8, 0].map(|sh| (c >> sh & 0xFF) as f32);
        let light = 0.3 * to[0] + 0.59 * to[1] + 0.11 * to[2] > 128.0;
        let ink = if light { DARK_INK } else { LIGHT_INK };
        if self.bg[0].x < 0.0 { (self.bg, self.ink) = (to.map(Spring::at), ink.map(Spring::at)); }
        for i in 0..3 {
            self.bg[i].to(to[i], 14.0, 1.0, self.dt);
            self.ink[i].to(ink[i], 14.0, 1.0, self.dt);
        }
    }

    /// Takes over the line as typed: letters that stay glide to their new place, new ones fade in.
    fn set_line(&mut self, line: &Line) {
        if *line == self.line { return; }
        let mut text: Vec<char> = line.question.chars().chain("  ".chars()).collect();
        self.asked = text.len();
        text.extend(&line.answer);
        let sizes: Vec<(char, f32)> = text.iter().map(|&c| (c, self.font.advance(c))).collect();
        self.spots = wrap(&sizes, self.width);
        let old = std::mem::take(&mut self.letters);
        let same = old.iter().zip(&text).take_while(|(l, c)| l.ch == **c).count();
        let tail = old[same..].iter().rev().zip(text[same..].iter().rev()).take_while(|(l, c)| l.ch == **c).count();
        let (fresh, gone) = (text.len() - tail, old.len() - tail);
        let (s, mut old) = (self.scale, old.into_iter());
        self.letters.extend(old.by_ref().take(same));
        for (&ch, &(x, row)) in text[..fresh].iter().zip(&self.spots).skip(same) {
            self.letters.push(Letter { ch, on: false, x: Spring::at(x), y: Spring::at((row as f32 * ROW + 5.0) * s), a: Spring::default() });
        }
        self.letters.extend(old.skip(gone - same));
        self.line = line.clone();
        self.edited = 0.0;
    }

    /// The point `head` letters along the line.
    fn along(&self, head: f32) -> (f32, f32) {
        let i = (head.max(0.0) as usize).min(self.spots.len() - 1);
        let (a, b) = (self.spots[i], self.spots[(i + 1).min(self.spots.len() - 1)]);
        let x = if a.1 == b.1 { mix(a.0, b.0, (head - i as f32).clamp(0.0, 1.0)) } else { a.0 };
        (x, a.1 as f32 * ROW * self.scale)
    }

    fn step(&mut self, dt: f32, pointer: (f32, f32)) {
        self.dt = dt;
        self.t += dt;
        self.edited += dt;
        let (t, s, still) = (self.t, self.scale, self.still);
        // Without animations (a Windows setting) everything is where it is going at once.
        let pace = |speed: f32| if still { 1e4 } else { speed };
        let asking = self.state == Dot::Ask;

        let rows = self.spots.last().unwrap().1;
        let (hx, hy) = self.pinned.map_or(pointer, |(x, y)| (x, y.min(self.area.bottom as f32 - (rows as f32 * ROW + 24.0) * s)));
        let follow = if self.pinned.is_some() { 16.0 } else { 38.0 };
        self.home.0.to(hx, pace(follow), 1.0, dt);
        self.home.1.to(hy, pace(follow), 1.0, dt);
        self.shake.to(0.0, 62.0, 0.13, dt);
        if still { self.shake = Spring::default(); }

        // The line: written at a readable sweep, then the caret follows the typing closely.
        let goal = if asking { (self.asked + self.line.caret) as f32 } else { 0.0 };
        if asking && !self.letters.is_empty() && (self.head.x - goal).abs() < 0.1 { self.written = true; }
        let speed = if !asking { 15.0 } else if self.written { 90.0 } else { 11.0 };
        self.head.to(goal, pace(speed), 1.0, dt);
        let last = self.dots.iter().map(|d| d.x.x).fold(f32::MAX, f32::min); // the leftmost dot
        let dots_row = (self.dots.iter().map(|d| d.y.x).sum::<f32>() / 4.0 / (ROW * s)).round() as usize;
        let mut extent = (0.0f32, 0.0f32);
        for (i, l) in self.letters.iter_mut().enumerate() {
            let (x, row) = self.spots[i];
            let middle = x + 5.0 * s;
            let passed = row < dots_row || row == dots_row && last > middle;
            l.on = if asking { l.on || self.written || passed } else { l.on && passed };
            let on = l.on;
            let full = if i < self.asked { QUIET } else { 1.0 };
            l.a.to(if on { full } else { 0.0 }, pace(if asking { 20.0 } else { 34.0 }), 1.0, dt);
            l.x.to(x, pace(34.0), 1.0, dt);
            if on || !asking { l.y.to(row as f32 * ROW * s, pace(24.0), 0.75, dt); }
            if on { extent = (extent.0.max(x), extent.1.max(row as f32)); }
        }
        if !asking && self.head.x < 0.05 && self.letters.iter().all(|l| l.a.x < 0.01) { self.letters.clear(); self.spots = vec![(0.0, 0)]; }

        // The dots.
        let (hx, hy) = self.along(self.head.x);
        let ending = matches!(self.state, Dot::Done | Dot::Parked | Dot::Error);
        // Merging, the grid closes while it turns, so the dots arrive in a curl.
        let merge = if ending { smooth(0.0, 0.26, t) } else { 0.0 };
        let (sn, cs) = (merge * PI * 0.75).sin_cos();
        let out = match self.state { Dot::Done => smooth(0.40, 0.70, t), Dot::Parked => smooth(0.95, 1.22, t), Dot::Error => smooth(0.66, 0.92, t), _ => 0.0 };
        for (i, d) in self.dots.iter_mut().enumerate() {
            let (gx, gy) = GRID[i];
            let mut to = (hx + (gx * cs - gy * sn) * PITCH * (1.0 - merge) * s, hy + (gx * sn + gy * cs) * PITCH * (1.0 - merge) * s);
            let (mut r, mut a);
            match self.state {
                Dot::Ready => {
                    let breath = 0.5 - 0.5 * (TAU * (t / 1.4 - i as f32 * 0.07)).cos();
                    (r, a) = (RADIUS * (0.92 + 0.16 * breath), 0.42 + 0.45 * breath);
                }
                Dot::Working => {
                    // A light travelling clockwise: quick to rise, slow to fade.
                    let lag = (t / 0.86 * 4.0 - i as f32).rem_euclid(4.0);
                    let glow = (-1.7 * lag).exp().max(smooth(3.0, 4.0, lag));
                    (r, a) = (RADIUS * (0.9 + 0.3 * glow), 0.26 + 0.74 * glow);
                }
                Dot::Ask => {
                    to = (hx + 3.0 * s, hy + STACK[i] * 4.2 * s);
                    // Steady while typing, breathing at rest.
                    (r, a) = (1.35, 0.62 + 0.38 * (TAU * (self.edited - 0.5).max(0.0) / 1.5).cos());
                }
                Dot::Done | Dot::Parked | Dot::Error => {
                    (r, a) = (if i == 0 { mix(RADIUS, 2.9, merge) } else { RADIUS * (1.0 - merge) }, 1.0 - out);
                    if i == 0 { r *= 1.0 - 0.7 * out; }
                    if self.state == Dot::Parked && t > 0.35 && t < 0.95 { a = 0.6 + 0.4 * (TAU * (t - 0.35) / 0.3).cos(); }
                }
                Dot::Cancel => (r, a) = (0.6, 0.0),
            }
            // Each dot a little slower than the one before: they trail instead of moving as a block.
            let speed = pace(if ending { 46.0 } else if asking && self.written { 64.0 } else { 34.0 } - i as f32 * 2.5);
            let give = if asking || ending { 0.88 } else { 0.72 };
            d.x.to(to.0, speed, give, dt);
            d.y.to(to.1, speed, give, dt);
            d.r.to(r * s, pace(26.0), 0.8, dt);
            d.a.to(a, pace(if ending { 60.0 } else { 26.0 }), 1.0, dt);
        }

        // The veil: tight around the dots, stretched over what is written of the line.
        let gone = self.state == Dot::Cancel || out > 0.0;
        self.veil.to(if gone { 0.0 } else { 0.97 }, pace(if gone { 14.0 } else { 18.0 }), 1.0, dt);
        let front = self.dots.iter().map(|d| d.x.x).fold(hx, f32::max);
        let wide = if self.letters.is_empty() { 0.0 } else { extent.0.max(front) + 10.0 * s };
        let edge = [-5.0 * s, if asking { -8.0 } else { -5.0 } * s, wide.max(5.0 * s), (extent.1 * ROW + if asking { 8.0 } else { 5.0 }) * s];
        // Quick to open, so letters never stand on bare text; slower to close.
        for (i, (e, to)) in self.edge.iter_mut().zip(edge).enumerate() {
            let opening = if i < 2 { to < e.x } else { to > e.x };
            e.to(to, pace(if opening { 60.0 } else { 20.0 }), 1.0, dt);
        }
    }

    fn home_at(&self) -> (f32, f32) { (self.home.0.x, self.home.1.x) }

    /// The part of the screen whose colour matters: around the dots, or under the line's start.
    fn surroundings(&self) -> RECT {
        let ((x, y), s) = (self.pinned.unwrap_or(self.home_at()), self.scale);
        let (left, right, high) = if self.pinned.is_some() { (8.0, 260.0, 16.0) } else { (30.0, 30.0, 30.0) };
        RECT { left: (x - left * s) as i32, top: (y - high * s) as i32, right: (x + right * s) as i32, bottom: (y + high * s) as i32 }
    }

    /// Draws the frame at the canvas's top-left (premultiplied BGRA); returns where that is on
    /// screen and how much of the canvas is used.
    fn paint(&mut self, px: &mut [u32], stride: i32, max_h: i32) -> (POINT, SIZE) {
        let s = self.scale;
        let (hx, hy) = (self.home.0.x + self.shake.x, self.home.1.x);
        let [l, t, r, b] = self.edge.map(|e| e.x);
        let f = FEATHER * s;
        let mut fit = [l - f, t - f, r + f, b + f];
        for d in &self.dots { fit = [fit[0].min(d.x.x - 5.0 * s), fit[1].min(d.y.x - 5.0 * s), fit[2].max(d.x.x + 5.0 * s), fit[3].max(d.y.x + 5.0 * s)]; }
        let (ox, oy) = ((hx + fit[0]).floor(), (hy + fit[1]).floor());
        let (cw, ch) = (((hx + fit[2] - ox).ceil() as i32 + 1).clamp(1, stride), ((hy + fit[3] - oy).ceil() as i32 + 1).clamp(1, max_h));
        let (dx, dy) = (hx - ox, hy - oy); // home on the canvas

        let bg = self.bg.map(|c| c.x);
        // The veil's opacity falls with the distance to its core; per row and column first, so the
        // square root is only needed around the corners.
        let away = |v: f32, lo: f32, hi: f32| (lo - v).max(v - hi).max(0.0);
        let cols: Vec<f32> = (0..cw).map(|x| away(x as f32 + 0.5 - dx, l, r)).collect();
        for y in 0..ch {
            let ay = away(y as f32 + 0.5 - dy, t, b);
            let row = &mut px[(y * stride) as usize..(y * stride + cw) as usize];
            for (p, &ax) in row.iter_mut().zip(&cols) {
                let d = if ax == 0.0 { ay } else if ay == 0.0 { ax } else { (ax * ax + ay * ay).sqrt() };
                *p = if d >= f { 0 } else { over(0, bg, self.veil.x * (1.0 - smooth(0.0, f, d))) };
            }
        }
        let mut canvas = Canvas { px, stride, w: cw, h: ch };

        let ink = self.ink.map(|c| c.x);
        let picked = self.asked + self.line.selected.0..self.asked + self.line.selected.1;
        for (i, letter) in self.letters.iter().enumerate() {
            if letter.a.x < 0.004 { continue; }
            let (x, y) = (dx + letter.x.x, dy + letter.y.x);
            if picked.contains(&i) { canvas.block(x, y - 9.0 * s, self.font.advance(letter.ch), 18.0 * s, ink, 0.22 * letter.a.x); }
            canvas.glyph(self.font.glyph(letter.ch), x, y, ink, letter.a.x);
        }
        let ending = matches!(self.state, Dot::Done | Dot::Parked | Dot::Error);
        let k = if ending { smooth(0.04, 0.26, self.t) } else { 0.0 };
        let colour: [f32; 3] = std::array::from_fn(|i| mix(ink[i], self.tint[i].x, k));
        for d in self.dots.iter().rev() {
            // Blurred along half a frame's path, as a camera would: fast moves read as one stroke.
            let blur = ((self.home.0.v + d.x.v) * self.dt * 0.5, (self.home.1.v + d.y.v) * self.dt * 0.5);
            canvas.dot(dx + d.x.x, dy + d.y.x, blur, d.r.x, colour, d.a.x);
        }
        (POINT { x: ox as i32, y: oy as i32 }, SIZE { cx: cw, cy: ch })
    }
}

/// Where each letter stands (x, row) within `width`, breaking between words, and where the next
/// one would.
fn wrap(letters: &[(char, f32)], width: f32) -> Vec<(f32, usize)> {
    let mut at: Vec<(f32, usize)> = Vec::with_capacity(letters.len() + 1);
    let (mut x, mut row, mut word) = (0.0, 0, 0);
    for (i, &(c, advance)) in letters.iter().enumerate() {
        if c != ' ' && x + advance > width {
            let start = if word < i && at[word].0 > 0.0 { word } else { i }; // a word longer than the row is cut
            (x, row) = (0.0, row + 1);
            for k in start..i { at[k] = (x, row); x += letters[k].1; }
        }
        at.push((x, row));
        x += advance;
        if c == ' ' { word = i + 1; }
    }
    at.push((x, row));
    at
}

// ---------------------------------------------------------------- drawing

/// `colour` at opacity `a` over a premultiplied pixel.
fn over(p: u32, colour: [f32; 3], a: f32) -> u32 {
    let a = a.clamp(0.0, 1.0);
    let ch = |sh: u32, v: f32| ((v * a + (p >> sh & 0xFF) as f32 * (1.0 - a)) + 0.5) as u32;
    ch(24, 255.0) << 24 | ch(16, colour[0]) << 16 | ch(8, colour[1]) << 8 | ch(0, colour[2])
}

struct Canvas<'a> { px: &'a mut [u32], stride: i32, w: i32, h: i32 }

impl Canvas<'_> {
    /// Blends `colour` with the opacity `f` gives at each pixel of a box.
    fn fill(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, colour: [f32; 3], f: impl Fn(f32, f32) -> f32) {
        for y in (y0.floor() as i32).max(0)..(y1.ceil() as i32).min(self.h) {
            for x in (x0.floor() as i32).max(0)..(x1.ceil() as i32).min(self.w) {
                let a = f(x as f32 + 0.5, y as f32 + 0.5);
                if a > 0.0 { let p = &mut self.px[(y * self.stride + x) as usize]; *p = over(*p, colour, a); }
            }
        }
    }

    /// A round dot, smeared back along `blur`; the longer the smear, the fainter.
    fn dot(&mut self, x: f32, y: f32, blur: (f32, f32), r: f32, colour: [f32; 3], a: f32) {
        if r <= 0.02 || a <= 0.002 { return; }
        let (bx, by) = (-blur.0, -blur.1);
        let len2 = bx * bx + by * by;
        let a = a * (2.0 * r).min(1.0) * PI * r / (PI * r + 2.0 * len2.sqrt());
        let m = r + 1.0;
        self.fill(x + bx.min(0.0) - m, y + by.min(0.0) - m, x + bx.max(0.0) + m, y + by.max(0.0) + m, colour, |px, py| {
            let (qx, qy) = (px - x, py - y);
            let k = if len2 > 1e-6 { ((qx * bx + qy * by) / len2).clamp(0.0, 1.0) } else { 0.0 };
            a * (r + 0.5 - ((qx - bx * k).powi(2) + (qy - by * k).powi(2)).sqrt()).clamp(0.0, 1.0)
        });
    }

    fn block(&mut self, x: f32, y: f32, w: f32, h: f32, colour: [f32; 3], a: f32) { self.fill(x, y, x + w, y + h, colour, |_, _| a); }

    /// A letter with its left edge at `x`, centred on `y`, at any fraction of a pixel.
    fn glyph(&mut self, g: &Glyph, x: f32, y: f32, colour: [f32; 3], a: f32) {
        let (left, top) = (x - GLYPH_PAD as f32, y - g.h as f32 / 2.0);
        let at = |c: i32, r: i32| if c < 0 || r < 0 || c >= g.w || r >= g.h { 0.0 } else { g.ink[(r * g.w + c) as usize] as f32 / 255.0 };
        self.fill(left, top, left + g.w as f32, top + g.h as f32, colour, |px, py| {
            let (u, v) = (px - left - 0.5, py - top - 0.5);
            let (c, r) = (u.floor(), v.floor());
            let (fu, fv, c, r) = (u - c, v - r, c as i32, r as i32);
            a * mix(mix(at(c, r), at(c + 1, r), fu), mix(at(c, r + 1), at(c + 1, r + 1), fu), fv)
        });
    }
}

const GLYPH_PAD: i32 = 2;
const FINE: i32 = 4; // letters are drawn this much larger, then averaged down: smooth at any position

struct Glyph { w: i32, h: i32, advance: f32, ink: Vec<u8> }

struct Font { font: HFONT, glyphs: HashMap<char, Glyph> }

impl Font {
    fn new(scale: f32) -> Font {
        let height = -(14.0 * scale * FINE as f32).round() as i32;
        let font = unsafe { CreateFontW(height, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET as u32, 0, 0, ANTIALIASED_QUALITY as u32, (FIXED_PITCH | FF_MODERN) as u32, w("Cascadia Mono").as_ptr()) };
        Font { font, glyphs: HashMap::new() }
    }

    fn advance(&mut self, c: char) -> f32 { self.glyph(c).advance }

    fn glyph(&mut self, c: char) -> &Glyph {
        let font = self.font;
        self.glyphs.entry(c).or_insert_with(|| unsafe { draw_glyph(font, c) })
    }
}

unsafe fn draw_glyph(font: HFONT, c: char) -> Glyph {
    let mut units = [0u16; 2];
    let text = c.encode_utf16(&mut units);
    let probe = CreateCompatibleDC(null_mut());
    let old = SelectObject(probe, font as _);
    let mut size: SIZE = zeroed();
    GetTextExtentPoint32W(probe, text.as_ptr(), text.len() as i32, &mut size);
    SelectObject(probe, old);
    DeleteDC(probe);
    let advance = (size.cx as f32 / FINE as f32).round(); // whole pixels, so letters at rest are sharp
    let (gw, gh) = (advance as i32 + 2 * GLYPH_PAD, (size.cy / FINE + 2) & !1);
    let (dc, bits) = dib(gw * FINE, gh * FINE);
    let old = SelectObject(dc, font as _);
    SetTextColor(dc, 0xFFFFFF);
    SetBkMode(dc, TRANSPARENT as i32);
    TextOutW(dc, GLYPH_PAD * FINE, (gh * FINE - size.cy) / 2, text.as_ptr(), text.len() as i32);
    GdiFlush();
    let px = std::slice::from_raw_parts(bits, (gw * gh * FINE * FINE) as usize);
    let ink = (0..gw * gh).map(|i| {
        let (x, y) = (i % gw * FINE, i / gw * FINE);
        let sum: u32 = (0..FINE * FINE).map(|k| px[((y + k / FINE) * gw * FINE + x + k % FINE) as usize] & 0xFF).sum();
        (sum / (FINE * FINE) as u32) as u8
    }).collect();
    SelectObject(dc, old);
    let bmp = GetCurrentObject(dc, OBJ_BITMAP as u32);
    DeleteDC(dc);
    DeleteObject(bmp);
    Glyph { w: gw, h: gh, advance, ink }
}

/// The four dots as a still icon, on nothing; dimmed while paused.
pub fn paint_icon(px: &mut [u32], size: i32, light: bool, paused: bool) {
    px.fill(0);
    let s = size as f32;
    let mut canvas = Canvas { px, stride: size, w: size, h: size };
    for (gx, gy) in GRID {
        canvas.dot(s / 2.0 + gx * s * 0.22, s / 2.0 + gy * s * 0.22, (0.0, 0.0), s * 0.125, if light { DARK_INK } else { LIGHT_INK }, if paused { 0.4 } else { 1.0 });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_is_exact_at_any_rate() {
        let run = |n: u32| { let mut s = Spring { x: 0.0, v: 40.0 }; for _ in 0..n { s.to(10.0, 30.0, 0.7, 0.12 / n as f32); } s };
        let (a, b) = (run(1), run(30));
        assert!((a.x - b.x).abs() < 0.01 && (a.v - b.v).abs() < 0.5, "{} {} / {} {}", a.x, a.v, b.x, b.v);
        let mut s = Spring::default();
        s.to(10.0, 30.0, 0.7, 5.0);
        assert!((s.x - 10.0).abs() < 1e-3);
    }

    #[test]
    fn lines_wrap_between_words() {
        let l: Vec<(char, f32)> = "ab cd efghijk".chars().map(|c| (c, 1.0)).collect();
        let at = wrap(&l, 5.0);
        assert_eq!((at[3], at[4]), ((3.0, 0), (4.0, 0)));
        assert_eq!(at[6], (0.0, 1)); // "efghijk" starts a row, and is cut since it is longer than one
        assert_eq!((at[11], at[13]), ((0.0, 2), (2.0, 2)));
        assert_eq!(wrap(&[], 5.0), [(0.0, 0)]);
    }

    #[test]
    fn median_ignores_text() {
        let mut px = vec![0xFFFFFF; 100];
        px[..40].fill(0x101010);
        assert_eq!(median(&px), 0xFFFFFF);
    }

    /// Plays the whole story at `fps`, calling `f` after each frame.
    fn play(scale: f32, fps: f32, bg: u32, mut f: impl FnMut(&mut Stage, f32)) {
        let mut st = Stage::new(scale);
        let area = RECT { left: 0, top: 0, right: 900, bottom: 600 };
        st.appear((120.0, 100.0), false);
        st.show(Dot::Ready, area);
        let answer: Vec<char> = "the settings page".chars().collect();
        let line = |n: usize| Line { question: "What is slow to open?".into(), answer: answer[..n].to_vec(), caret: n, selected: (0, 0) };
        let (mut t, mut at) = (0.0f32, 0);
        loop {
            let stages = [(0.9, Dot::Working), (1.7, Dot::Ask), (4.4, Dot::Working), (5.4, Dot::Done)];
            if at < 4 && t >= stages[at].0 { st.show(stages[at].1, area); at += 1; }
            if st.state == Dot::Ask { st.set_line(&line((((t - 2.6) / 0.08).max(0.0) as usize).min(17))); }
            if st.over() { return; }
            st.backdrop(bg);
            st.step(1.0 / fps, (120.0, 100.0));
            f(&mut st, t);
            t += 1.0 / fps;
        }
    }

    // Nothing jumps: through every change of state each dot moves exactly as far as its speed says,
    // and neither its speed nor its opacity changes abruptly from one frame to the next.
    #[test]
    fn motion_has_no_jumps() {
        let mut last: Option<[Mark; 4]> = None;
        let (mut slip, mut turn, mut fade) = (0.0f32, 0.0f32, 0.0f32);
        play(1.0, 240.0, 0, |s, _| {
            if let Some(l) = last {
                for (a, b) in l.iter().zip(&s.dots) {
                    for (a, b) in [(a.x, b.x), (a.y, b.y)] { slip = slip.max((b.x - a.x - (a.v + b.v) / 480.0).abs()); }
                    turn = turn.max((a.x.v - b.x.v).abs().max((a.y.v - b.y.v).abs()));
                    fade = fade.max((a.a.x - b.a.x).abs());
                }
            }
            last = Some(s.dots);
        });
        println!("largest slip {slip:.3} px, speed change {turn:.0} px/s, opacity {fade:.3}");
        assert!(slip < 0.1 && turn < 250.0 && fade < 0.12);
        // And the line is really gone at the end.
        play(1.0, 60.0, 0, |s, t| assert!(t < 5.2 || s.letters.is_empty(), "a letter stayed"));
    }

    // `cargo test --release -- --ignored film --nocapture`: the story as raw RGB frames over a
    // light and a dark page of text, for a visual check, and the time a frame takes to draw.
    #[test]
    #[ignore]
    fn film() {
        const FPS: f32 = 60.0;
        let scale = 2.0;
        let (w, h) = (1000, 240);
        for (name, bg, text) in [("dark", 0x0D0E10u32, 0x8D939Cu32), ("light", 0xFFFFFF, 0x4B4F55)] {
            let (mut out, mut spent, mut worst, mut n) = (Vec::new(), 0.0, 0.0f64, 0);
            let (cw, ch) = canvas_size(scale);
            let mut px = vec![0u32; (cw * ch) as usize];
            play(scale, FPS, bg, |s, _| {
                let t = std::time::Instant::now();
                let (o, z) = s.paint(&mut px, cw, ch);
                let ms = t.elapsed().as_secs_f64() * 1e3;
                (spent, worst, n) = (spent + ms, worst.max(ms), n + 1);
                for y in 0..h { for x in 0..w {
                    // Stripes stand in for lines of text.
                    let mut c = if (y - 14) % 44 < 14 && x % 90 < 76 && x > 20 { text } else { bg };
                    let (cx, cy) = (x - (o.x - 60), y - o.y);
                    if cx >= 0 && cy >= 0 && cx < z.cx && cy < z.cy {
                        let p = px[(cy * cw + cx) as usize];
                        let a = 1.0 - (p >> 24) as f32 / 255.0;
                        c = [16, 8, 0].iter().fold(0, |v, sh| v << 8 | ((p >> sh & 0xFF) as f32 + (c >> sh & 0xFF) as f32 * a).min(255.0) as u32);
                    }
                    out.extend([(c >> 16) as u8, (c >> 8) as u8, c as u8]);
                } }
            });
            println!("{name}: {n} frames of {w}x{h}, drawn in {:.2} ms on average, {worst:.2} ms at worst", spent / n as f64);
            std::fs::write(std::env::temp_dir().join(format!("refine_film_{name}.rgb")), out).unwrap();
        }
    }
}
