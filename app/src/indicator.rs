// A small rounded chip tucked under the pointer, where Windows shows its own busy badge, holding
// a 2x2 grid of dots. It follows the Windows app theme (warm near-black or warm off-white) and
// has a real drop shadow, no glow. The dots merge into one coloured dot to report status:
// while Claude works, a bright dot laps the grid, then the dots merge into a yellow dot and
// split again, until the answer arrives; on success the merged dot turns green and the chip
// lifts away (blinking twice first if the result went to the clipboard instead); on failure it
// turns red and shakes; on cancel the chip fades. The indicator has its own thread and paces each frame on DWM
// composition (DwmFlush), so it moves at the display's full refresh rate.

use std::f32::consts::PI;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows_sys::Win32::Graphics::Dwm::DwmFlush;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent, INFINITE};

use crate::win::*;

/// How the dots move while Claude works: a lap for a rewrite, a quarter turn for the bar.
#[derive(Clone, Copy, PartialEq)]
pub enum Motion { Lap, Turn }

#[derive(Clone, Copy, PartialEq)]
pub enum Dot { Ready, Working(Motion), Done, Parked, Cancel, Error }

// What the indicator shows, since when, and how far the dots were already merged when it
// started (so a result arriving mid-merge continues from there); None = hidden.
// WAKE is signalled on every change.
static INDICATOR: Mutex<Option<(Dot, Instant, f32)>> = Mutex::new(None);

static WAKE: AtomicIsize = AtomicIsize::new(0);

// Screen position the chip is pinned to instead of following the pointer: set when the
// instruction bar folds back into it, so the chip stays where the bar was; cleared once the
// indicator hides.
pub static PIN: Mutex<Option<(f32, f32)>> = Mutex::new(None);

pub fn start(scale: f32) {
    WAKE.store(unsafe { CreateEventW(null(), 0, 0, null()) } as isize, Ordering::SeqCst);
    std::thread::spawn(move || unsafe { indicator_thread(scale) });
}

/// Hides the indicator at once, with no fade (the instruction bar takes the chip's place).
pub fn dot_hide() {
    *INDICATOR.lock().unwrap() = None;
    unsafe { SetEvent(WAKE.load(Ordering::SeqCst) as HANDLE) };
}

pub fn dot_show(state: Dot) {
    let mut s = INDICATOR.lock().unwrap();
    // Cancel only ends a visible indicator; the others may also appear on their own.
    if s.is_none() && state == Dot::Cancel { return; }
    let from = match *s { Some((Dot::Working(_), t0, _)) => working_merge(t0.elapsed().as_secs_f32()), _ => 0.0 };
    let mut t0 = Instant::now();
    // The chip is already on screen while waiting for the letter: skip Working's fade-in.
    if matches!(state, Dot::Working(_)) && matches!(*s, Some((Dot::Ready, ..))) { t0 -= Duration::from_millis(200); }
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
        let Some(scene) = frame(state, t0.elapsed().as_secs_f32(), from) else {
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

// Grid positions in clockwise order from the top-left dot.
const GRID: [(f32, f32); 4] = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)];
// Geometry at 100% scale, in pixels.
pub const CHIP_HALF: f32 = 11.0;
pub const CHIP_OFFSET: (f32, f32) = (24.0, 26.0); // chip centre from the pointer's hotspot
const CHIP_RADIUS: f32 = 7.0;
const DOT_PITCH: f32 = 3.25;
const DOT_RADIUS: f32 = 1.6;

pub fn ease(p: f32) -> f32 { 1.0 - (1.0 - p.clamp(0.0, 1.0)).powi(3) }
pub fn ease_in_out(p: f32) -> f32 {
    let p = p.clamp(0.0, 1.0);
    if p < 0.5 { 4.0 * p * p * p } else { 1.0 - (2.0 - 2.0 * p).powi(3) / 2.0 }
}
fn smooth(a: f32, b: f32, x: f32) -> f32 { let t = ((x - a) / (b - a)).clamp(0.0, 1.0); t * t * (3.0 - 2.0 * t) }

fn indicator_size(scale: f32) -> i32 { (36.0 * scale).ceil() as i32 }

/// One frame: overall opacity and scale, horizontal shake, the merged dot's colour and how far
/// the dots have taken it on (0..1), and each dot as [x, y, radius, opacity] in 100%-scale
/// pixels from the centre.
pub struct Scene { alpha: f32, scale: f32, shift: f32, tint: [f32; 3], tinted: f32, pub dots: [[f32; 4]; 4] }

const YELLOW: [f32; 3] = [0.90, 0.71, 0.27];
const GREEN: [f32; 3] = [0.35, 0.72, 0.47];
const RED: [f32; 3] = [0.88, 0.35, 0.31];

// The working cycle: one lap of the grid, merge into the yellow dot, hold, split, repeat.
pub const LAP: f32 = 0.8;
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
pub fn frame(state: Dot, t: f32, from: f32) -> Option<Scene> {
    let end = match state { Dot::Ready | Dot::Working(_) => f32::INFINITY, Dot::Done => 0.45, Dot::Parked => 0.9, Dot::Cancel => 0.18, Dot::Error => 0.7 };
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
            // Waiting for the letter: the four dots breathe together, slowly, so it reads as
            // listening rather than frozen (and not as one of the working motions).
            let intro = ease(t / 0.16);
            (sc.alpha, sc.scale) = (intro, 0.88 + 0.12 * intro);
            let breath = 0.5 - 0.5 * (2.0 * PI * t / 1.1).cos();
            for d in &mut sc.dots { d[3] = 0.3 + 0.5 * breath; d[2] *= 0.9 + 0.1 * breath; }
        }
        Dot::Working(motion) => {
            let intro = ease(t / 0.16);
            (sc.alpha, sc.scale) = (intro, 0.88 + 0.12 * intro);
            // Each cycle opens with its own motion while the grid shows, then the yellow beat.
            let u = (t % CYCLE).min(LAP) / LAP;
            match motion {
                // Custom: the whole grid turns a quarter, all dots brightening as it turns.
                Motion::Turn => {
                    let a = ease_in_out(u) * PI / 2.0;
                    let (sn, cs) = a.sin_cos();
                    for d in &mut sc.dots {
                        (d[0], d[1]) = (d[0] * cs - d[1] * sn, d[0] * sn + d[1] * cs);
                        d[3] = 0.4 + 0.6 * (PI * u).sin();
                    }
                }
                // P: a bright dot laps the grid clockwise; the lap only advances while it shows.
                Motion::Lap => {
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
pub fn paint(px: &mut [u32], size: i32, sc: &Scene, scale: f32, light: bool, shadow: bool, chip_on: bool) {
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
        let seqs: [(Dot, f32, usize); 5] = [(Dot::Ready, 1.1, 6), (Dot::Working(Motion::Lap), 0.64, 8), (Dot::Working(Motion::Turn), 0.64, 8), (Dot::Done, 0.45, 4), (Dot::Error, 0.7, 4)];
        for (light, bg) in [(true, 1.0f32), (false, 0.08)] {
            for (state, len, n) in seqs {
                for k in 0..n {
                    let mut px = vec![0u32; (size * size) as usize];
                    if let Some(sc) = frame(state, 0.16 + len * k as f32 / n as f32, 0.0) { paint(&mut px, size, &sc, scale, light, true, true); }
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
