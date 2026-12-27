// The shortcut: a keyboard hook, on its own thread, that watches for Win+Ctrl and then the letter.

use std::cell::RefCell;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

use crate::win::*;

/// What the letter after Win+Ctrl asks for; travels as WM_APP_TRIGGER's wParam.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Action { Refine, Bar, Undo }

const KEYS: [(u8, Action); 3] = [(b'P', Action::Refine), (b'C', Action::Bar), (b'Z', Action::Undo)];

impl Action {
    pub fn from_wparam(wp: usize) -> Option<Action> { KEYS.iter().map(|k| k.1).find(|&a| a as usize == wp) }
}

pub const LEADER_TIMEOUT: Duration = Duration::from_secs(2);
// Set when Win+Ctrl fires: the next key within LEADER_TIMEOUT picks the action.
static ARMED_AT: Mutex<Option<Instant>> = Mutex::new(None);
// The window holding our last paste while nothing was typed there since: only then is Ctrl+Z ours.
pub static PASTED_IN: AtomicIsize = AtomicIsize::new(0);

/// Starts the hook. Its own thread, so the main thread's short waits never stall system input.
pub fn start() {
    std::thread::spawn(|| unsafe {
        SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_hook), GetModuleHandleW(null()), 0);
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {}
    });
}

/// Forgets a Win+Ctrl still waiting for its letter.
pub fn disarm() { *ARMED_AT.lock().unwrap() = None; }

/// How long the letter is still awaited; None when nothing is.
pub fn time_left() -> Option<Duration> {
    ARMED_AT.lock().unwrap().map(|t| LEADER_TIMEOUT.saturating_sub(t.elapsed())).filter(|d| !d.is_zero())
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
    // An action key whose key-up must be swallowed too, so the app never sees half a keystroke.
    static SWALLOW_UP: RefCell<Option<u32>> = const { RefCell::new(None) };
}

enum Leader { Ignore, Act(Action), Cancel, Drop }

/// What a key pressed while the leader is armed does: modifiers (still being released after
/// Win+Ctrl) are ignored, an action key picks the action, Esc cancels, any other key disarms and
/// goes through to the app as usual.
fn leader_key(vk: u16) -> Leader {
    if matches!(vk, VK_LWIN | VK_RWIN | VK_CONTROL | VK_LCONTROL | VK_RCONTROL | VK_SHIFT | VK_LSHIFT | VK_RSHIFT | VK_MENU | VK_LMENU | VK_RMENU) {
        Leader::Ignore
    } else if vk == VK_ESCAPE {
        Leader::Cancel
    } else if let Some(&(_, action)) = KEYS.iter().find(|k| k.0 as u16 == vk) {
        Leader::Act(action)
    } else {
        Leader::Drop
    }
}

unsafe extern "system" fn kb_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let k = &*(lp as *const KBDLLHOOKSTRUCT);
    if code >= 0 && k.flags & LLKHF_INJECTED == 0 {
        let down = matches!(wp as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        if !down && SWALLOW_UP.with(|s| s.borrow_mut().take_if(|v| *v == k.vkCode).is_some()) { return 1; }
        // Auto-repeat of a held action key must not reach the app either: it would type over the
        // selection before Refine copies it.
        if down && SWALLOW_UP.with(|s| *s.borrow() == Some(k.vkCode)) { return 1; }
        if down {
            let mut armed = ARMED_AT.lock().unwrap();
            if armed.is_some_and(|t| t.elapsed() < LEADER_TIMEOUT) {
                match leader_key(k.vkCode as u16) {
                    Leader::Ignore => {}
                    Leader::Act(a) => {
                        *armed = None;
                        SWALLOW_UP.with(|s| *s.borrow_mut() = Some(k.vkCode));
                        post(WM_APP_TRIGGER, a as usize, 0);
                        return 1;
                    }
                    Leader::Cancel => { *armed = None; post(WM_APP_DISARM, 0, 0); return 1; }
                    Leader::Drop => { *armed = None; post(WM_APP_DISARM, 0, 0); }
                }
            }
        }
        if down && k.vkCode == VK_ESCAPE as u32 { crate::job::escape() }
        let vk = k.vkCode as u16;
        let held = |keys: &[u16]| keys.iter().any(|&k| GetAsyncKeyState(k as i32) < 0);
        let target = PASTED_IN.load(Ordering::SeqCst);
        if down && target != 0 && edits_text(vk, held(&[VK_CONTROL])) && GetForegroundWindow() as isize == target { PASTED_IN.store(0, Ordering::SeqCst); }
        let other_held = if is_win(vk) { held(&[VK_CONTROL]) } else { held(&[VK_LWIN, VK_RWIN]) };
        if CHORD.with(|c| c.borrow_mut().key(vk, down, other_held)) {
            *ARMED_AT.lock().unwrap() = Some(Instant::now());
            post(WM_APP_ARMED, 0, 0);
        }
    }
    CallNextHookEx(null_mut(), code, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leader_keys() {
        assert!(matches!(leader_key(b'P' as u16), Leader::Act(Action::Refine)));
        assert!(matches!(leader_key(b'C' as u16), Leader::Act(Action::Bar)));
        assert!(matches!(leader_key(VK_LCONTROL), Leader::Ignore));
        assert!(matches!(leader_key(VK_ESCAPE), Leader::Cancel));
        assert!(matches!(leader_key(b'Z' as u16), Leader::Act(Action::Undo)));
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
}
