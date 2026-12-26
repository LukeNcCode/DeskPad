use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_LWIN,
    VK_RWIN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HHOOK, KBDLLHOOKSTRUCT, PostMessageW, SetWindowsHookExW, UnhookWindowsHookEx,
    WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::ipc::WM_DESKPAD_TOGGLE;

/// Magic tag on our injected unassigned mask key (0xE8) so the hook ignores its own events.
const DESKPAD_MASK_TAG: usize = 0x4450_574B; // "DPWK"
/// Official Windows-unassigned virtual key code used by PowerToys & AutoHotkey (#MenuMaskKey)
/// to cleanly cancel the Windows Start Menu without sticking Win modifiers or breaking Win+Key combos.
const VK_MENU_MASK: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

static HOOK_ENABLED: AtomicBool = AtomicBool::new(false);
static IPC_TARGET_HWND: AtomicIsize = AtomicIsize::new(0);
static WIN_DOWN: AtomicBool = AtomicBool::new(false);
static WIN_COMBO_USED: AtomicBool = AtomicBool::new(false);
/// Updated asynchronously from the main UI thread so `low_level_keyboard_proc` stays 100% pure-atomic
/// (< 1µs, zero `OpenProcess`/shell queries) and NEVER triggers Windows' `LowLevelHooksTimeout` unhooking!
static GAME_FULLSCREEN_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Updates whether a fullscreen 3D/Steam/Epic game is currently foreground.
pub fn set_game_fullscreen_active(active: bool) {
    GAME_FULLSCREEN_ACTIVE.store(active, Ordering::Relaxed);
}

/// Resets cached Win-key press/combo flags (called immediately on lock/unlock/wake so a
/// `Win+L` lock whose `WM_KEYUP` was swallowed by the Winlogon Secure Desktop can never poison
/// the very first `Win` press after unlocking!).
pub fn reset_state() {
    WIN_DOWN.store(false, Ordering::SeqCst);
    WIN_COMBO_USED.store(false, Ordering::SeqCst);
}

/// Pure testable Win-key state transition shared by `low_level_keyboard_proc`.
/// Returns `true` when a standalone Win-key release should open DeskPad Launchpad and suppress
/// the Windows Start Menu.
fn transition_key_event(
    win_down: &mut bool,
    combo_used: &mut bool,
    msg: u32,
    is_win: bool,
    game_fullscreen: bool,
) -> bool {
    match msg {
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            if is_win {
                // If `!was_down` -> fresh press.
                // If `*combo_used` -> a prior `Win+<Key>` combo (e.g. `Win+L` lock screen, UAC,
                // elevated app, RDP) swallowed its `WM_KEYUP(Win)` on a secure desktop! Because
                // keyboards never emit `Win` auto-repeat after another key is pressed, receiving
                // `WM_KEYDOWN(Win)` while `combo_used == true` guarantees a brand-new physical press.
                if !*win_down || *combo_used {
                    *win_down = true;
                    *combo_used = false;
                }
            } else if *win_down {
                // User is pressing a Win+<Key> combo (Win+E, Win+V, Win+Shift+S, etc.) -> let Windows handle natively!
                *combo_used = true;
            }
            false
        }
        WM_KEYUP | WM_SYSKEYUP => {
            if is_win {
                let was_down = std::mem::replace(win_down, false);
                let was_combo = std::mem::replace(combo_used, false);
                was_down && !was_combo && !game_fullscreen
            } else {
                false
            }
        }
        _ => false,
    }
}

/// Ultra-lightweight `WH_KEYBOARD_LL` hook that binds standalone `Win` key release to DeskPad Launchpad
/// and cleanly suppresses Windows' Start Menu — while preserving 100% of `Win + Key` shortcuts
/// (`Win+E`, `Win+D`, `Win+L`, `Win+V`, `Win+R`, `Win+Shift+S`, `Win+Tab`, `Win+Arrows`) and staying
/// silent inside fullscreen 3D games!
pub struct WinKeyHook {
    hook: HHOOK,
}

impl WinKeyHook {
    pub fn new(ipc_hwnd: HWND, enabled: bool) -> Self {
        IPC_TARGET_HWND.store(ipc_hwnd.0 as isize, Ordering::SeqCst);
        let mut h = Self {
            hook: HHOOK::default(),
        };
        h.set_enabled(enabled);
        h
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        HOOK_ENABLED.store(enabled, Ordering::SeqCst);
        WIN_DOWN.store(false, Ordering::SeqCst);
        WIN_COMBO_USED.store(false, Ordering::SeqCst);

        if enabled && self.hook.is_invalid() {
            unsafe {
                if let Ok(hh) = SetWindowsHookExW(
                    WH_KEYBOARD_LL,
                    Some(low_level_keyboard_proc),
                    None,
                    0,
                ) {
                    self.hook = hh;
                }
            }
        } else if !enabled && !self.hook.is_invalid() {
            unsafe {
                let _ = UnhookWindowsHookEx(self.hook);
            }
            self.hook = HHOOK::default();
        }
    }

    /// Resets transient key state and cleanly reinstalls `WH_KEYBOARD_LL` if currently enabled
    /// (protects against Windows sleep / lock-screen / Secure Desktop hook detachment).
    pub fn reinstall_if_enabled(&mut self) {
        reset_state();
        if HOOK_ENABLED.load(Ordering::SeqCst) {
            if !self.hook.is_invalid() {
                unsafe {
                    let _ = UnhookWindowsHookEx(self.hook);
                }
                self.hook = HHOOK::default();
            }
            unsafe {
                if let Ok(hh) = SetWindowsHookExW(
                    WH_KEYBOARD_LL,
                    Some(low_level_keyboard_proc),
                    None,
                    0,
                ) {
                    self.hook = hh;
                }
            }
        }
    }
}

impl Drop for WinKeyHook {
    fn drop(&mut self) {
        self.set_enabled(false);
    }
}

fn inject_start_menu_mask_key() {
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_MENU_MASK,
                    dwExtraInfo: DESKPAD_MASK_TAG,
                    ..Default::default()
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_MENU_MASK,
                    dwFlags: KEYEVENTF_KEYUP,
                    dwExtraInfo: DESKPAD_MASK_TAG,
                    ..Default::default()
                },
            },
        },
    ];
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

unsafe extern "system" fn low_level_keyboard_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 && HOOK_ENABLED.load(Ordering::Relaxed) && lparam.0 != 0 {
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        // Never react to our own injected mask key
        if kb.dwExtraInfo != DESKPAD_MASK_TAG {
            let msg = wparam.0 as u32;
            let vk = VIRTUAL_KEY(kb.vkCode as u16);
            let is_win = vk == VK_LWIN || vk == VK_RWIN;

            let mut win_down = WIN_DOWN.load(Ordering::SeqCst);
            let mut combo_used = WIN_COMBO_USED.load(Ordering::SeqCst);
            let trigger = transition_key_event(
                &mut win_down,
                &mut combo_used,
                msg,
                is_win,
                GAME_FULLSCREEN_ACTIVE.load(Ordering::Relaxed),
            );
            WIN_DOWN.store(win_down, Ordering::SeqCst);
            WIN_COMBO_USED.store(combo_used, Ordering::SeqCst);

            if trigger {
                // Inject harmless unassigned mask key 0xE8 before passing Win UP through:
                // cleanly suppresses Windows Start Menu with ZERO stuck Win modifier!
                inject_start_menu_mask_key();
                let ipc = IPC_TARGET_HWND.load(Ordering::Relaxed);
                if ipc != 0 {
                    let _ = PostMessageW(
                        HWND(ipc as *mut _),
                        WM_DESKPAD_TOGGLE,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win_l_lock_swallowed_keyup_does_not_break_first_win_after_unlock() {
        let mut down = false;
        let mut combo = false;

        // 1. User presses Win+L to lock screen; Secure Desktop swallows Win UP!
        assert!(!transition_key_event(&mut down, &mut combo, WM_KEYDOWN, true, false));
        assert!(!transition_key_event(&mut down, &mut combo, WM_KEYDOWN, false, false));
        assert!(down && combo);

        // 2. User unlocks and presses standalone Win for the VERY FIRST time (even without WTS reset!)
        assert!(!transition_key_event(&mut down, &mut combo, WM_KEYDOWN, true, false));
        assert!(down && !combo, "new Win press must clear stale combo_used from Win+L");
        assert!(
            transition_key_event(&mut down, &mut combo, WM_KEYUP, true, false),
            "first standalone Win release after Win+L unlock MUST trigger Launchpad!"
        );
        assert!(!down && !combo);
    }

    #[test]
    fn normal_win_combos_and_game_fullscreen_remain_native() {
        let mut down = false;
        let mut combo = false;

        // Win + E combo -> must NOT trigger Launchpad
        assert!(!transition_key_event(&mut down, &mut combo, WM_KEYDOWN, true, false));
        assert!(!transition_key_event(&mut down, &mut combo, WM_KEYDOWN, false, false));
        assert!(!transition_key_event(&mut down, &mut combo, WM_KEYUP, false, false));
        assert!(!transition_key_event(&mut down, &mut combo, WM_KEYUP, true, false));

        // Standalone Win with key auto-repeat -> triggers Launchpad on release
        assert!(!transition_key_event(&mut down, &mut combo, WM_KEYDOWN, true, false));
        assert!(!transition_key_event(&mut down, &mut combo, WM_KEYDOWN, true, false));
        assert!(transition_key_event(&mut down, &mut combo, WM_KEYUP, true, false));

        // Fullscreen game -> silent
        assert!(!transition_key_event(&mut down, &mut combo, WM_KEYDOWN, true, true));
        assert!(!transition_key_event(&mut down, &mut combo, WM_KEYUP, true, true));
    }
}
