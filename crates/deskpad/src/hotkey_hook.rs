use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    VIRTUAL_KEY, VK_CONTROL, VK_LMENU, VK_LWIN, VK_MENU, VK_RMENU, VK_RWIN, VK_SHIFT, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HHOOK, KBDLLHOOKSTRUCT, PostMessageW, SetWindowsHookExW, UnhookWindowsHookEx,
    WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::ipc::{WM_DESKPAD_TOGGLE, WM_DESKPAD_TOGGLE_SPOTLIGHT};

/// Magic tag on our injected unassigned mask key (0xE8) / synthetic unlock key so the hook ignores its own events.
pub(crate) const DESKPAD_MASK_TAG: usize = 0x4450_574B; // "DPWK"
/// Official Windows-unassigned virtual key code used by PowerToys & AutoHotkey (#MenuMaskKey)
/// to cleanly cancel the Windows Start Menu / foreground Alt Menu without sticking modifiers.
const VK_MENU_MASK: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);
/// `KBDLLHOOKSTRUCT.flags` bit indicating the Alt context key is down for this event.
const LLKHF_ALTDOWN: u32 = 0x20;

static WIN_KEY_ENABLED: AtomicBool = AtomicBool::new(false);
static SPOTLIGHT_HOTKEY_ENABLED: AtomicBool = AtomicBool::new(false);
static IPC_TARGET_HWND: AtomicIsize = AtomicIsize::new(0);
static WIN_DOWN: AtomicBool = AtomicBool::new(false);
static WIN_COMBO_USED: AtomicBool = AtomicBool::new(false);
static SPOTLIGHT_SPACE_HELD: AtomicBool = AtomicBool::new(false);
/// Monotonic `GetTickCount64()` timestamp of the last `Alt+Space` triggered by `WH_KEYBOARD_LL`
/// so the kernel `RegisterHotKey` fallback (kept for elevated Admin windows) can never double-toggle.
static LAST_SPOTLIGHT_LL_TRIGGER_MS: AtomicU64 = AtomicU64::new(0);
/// Updated asynchronously from the main UI thread so `low_level_keyboard_proc` stays 100% pure-atomic
/// (< 1µs, zero `OpenProcess`/shell queries) and NEVER triggers Windows' `LowLevelHooksTimeout` unhooking!
static GAME_FULLSCREEN_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Updates whether a fullscreen 3D/Steam/Epic game is currently foreground.
pub fn set_game_fullscreen_active(active: bool) {
    GAME_FULLSCREEN_ACTIVE.store(active, Ordering::Relaxed);
}

/// Milliseconds elapsed since `WH_KEYBOARD_LL` last triggered Spotlight (`u64::MAX` if never).
pub fn ms_since_last_spotlight_trigger() -> u64 {
    let last = LAST_SPOTLIGHT_LL_TRIGGER_MS.load(Ordering::SeqCst);
    if last == 0 {
        return u64::MAX;
    }
    unsafe { GetTickCount64().saturating_sub(last) }
}

/// Resets cached Win-key & Spotlight key flags (called immediately on lock/unlock/wake so a
/// `Win+L` lock whose `WM_KEYUP` was swallowed by the Winlogon Secure Desktop can never poison
/// the very first `Win` or `Alt+Space` press after unlocking!).
pub fn reset_state() {
    WIN_DOWN.store(false, Ordering::SeqCst);
    WIN_COMBO_USED.store(false, Ordering::SeqCst);
    SPOTLIGHT_SPACE_HELD.store(false, Ordering::SeqCst);
}

/// Pure testable `Alt + Space` Spotlight state transition shared by `low_level_keyboard_proc`.
/// Returns `(trigger_spotlight, swallow_key_event)`.
fn transition_spotlight_alt_space(
    space_held: &mut bool,
    msg: u32,
    is_space: bool,
    is_alt: bool,
    alt_down: bool,
    other_mod_down: bool,
    game_fullscreen: bool,
) -> (bool, bool) {
    match msg {
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            if is_alt {
                // Fresh Alt chord always clears any stale `space_held` (e.g. if a previous Space UP
                // was swallowed by a UAC/Secure Desktop transition).
                *space_held = false;
                (false, false)
            } else if is_space && alt_down && !other_mod_down && !game_fullscreen {
                let was_held = std::mem::replace(space_held, true);
                (!was_held, true)
            } else {
                *space_held = false;
                (false, false)
            }
        }
        WM_KEYUP | WM_SYSKEYUP => {
            if is_space && *space_held {
                *space_held = false;
                (false, true)
            } else {
                (false, false)
            }
        }
        _ => (false, false),
    }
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

/// Ultra-lightweight `WH_KEYBOARD_LL` hook that:
/// 1. Binds standalone `Win` key release to DeskPad Launchpad while preserving 100% of `Win + Key` combos.
/// 2. Intercepts pure `Alt + Space` for DeskPad Spotlight BEFORE foreground apps (Chrome/VS Code/Electron/
///    Qt/IME/System Menu) or conflicting `RegisterHotKey` owners can swallow it, cancelling the foreground
///    app's Alt menu cleanly with `VK_MENU_MASK (0xE8)`!
/// Stays 100% silent inside fullscreen 3D games.
pub struct WinKeyHook {
    hook: HHOOK,
}

impl WinKeyHook {
    pub fn new(ipc_hwnd: HWND, win_enabled: bool, spotlight_enabled: bool) -> Self {
        IPC_TARGET_HWND.store(ipc_hwnd.0 as isize, Ordering::SeqCst);
        let mut h = Self {
            hook: HHOOK::default(),
        };
        WIN_KEY_ENABLED.store(win_enabled, Ordering::SeqCst);
        SPOTLIGHT_HOTKEY_ENABLED.store(spotlight_enabled, Ordering::SeqCst);
        reset_state();
        h.sync_hook_installed();
        h
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        WIN_KEY_ENABLED.store(enabled, Ordering::SeqCst);
        WIN_DOWN.store(false, Ordering::SeqCst);
        WIN_COMBO_USED.store(false, Ordering::SeqCst);
        self.sync_hook_installed();
    }

    pub fn set_spotlight_enabled(&mut self, enabled: bool) {
        SPOTLIGHT_HOTKEY_ENABLED.store(enabled, Ordering::SeqCst);
        SPOTLIGHT_SPACE_HELD.store(false, Ordering::SeqCst);
        self.sync_hook_installed();
    }

    fn needs_hook() -> bool {
        WIN_KEY_ENABLED.load(Ordering::SeqCst) || SPOTLIGHT_HOTKEY_ENABLED.load(Ordering::SeqCst)
    }

    fn sync_hook_installed(&mut self) {
        let want = Self::needs_hook();
        if want && self.hook.is_invalid() {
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
        } else if !want && !self.hook.is_invalid() {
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
        if Self::needs_hook() {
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
        WIN_KEY_ENABLED.store(false, Ordering::SeqCst);
        SPOTLIGHT_HOTKEY_ENABLED.store(false, Ordering::SeqCst);
        self.sync_hook_installed();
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
    if code >= 0 && lparam.0 != 0 {
        let win_enabled = WIN_KEY_ENABLED.load(Ordering::Relaxed);
        let spotlight_enabled = SPOTLIGHT_HOTKEY_ENABLED.load(Ordering::Relaxed);
        if win_enabled || spotlight_enabled {
            let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            // Never react to our own injected mask / unlock keys
            if kb.dwExtraInfo != DESKPAD_MASK_TAG {
                let msg = wparam.0 as u32;
                let vk = VIRTUAL_KEY(kb.vkCode as u16);
                let game_fs = GAME_FULLSCREEN_ACTIVE.load(Ordering::Relaxed);

                if spotlight_enabled {
                    let is_space = vk == VK_SPACE;
                    let is_alt = vk == VK_LMENU || vk == VK_RMENU || vk == VK_MENU;
                    let alt_down = (kb.flags.0 & LLKHF_ALTDOWN) != 0;
                    // Only check modifier keys on actual Alt+Space down (zero overhead on all other keys!)
                    let other_mod_down = if is_space && alt_down {
                        WIN_DOWN.load(Ordering::Relaxed)
                            || (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0
                            || (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0
                            || (GetAsyncKeyState(VK_LWIN.0 as i32) as u16 & 0x8000) != 0
                            || (GetAsyncKeyState(VK_RWIN.0 as i32) as u16 & 0x8000) != 0
                    } else {
                        false
                    };
                    let mut space_held = SPOTLIGHT_SPACE_HELD.load(Ordering::SeqCst);
                    let (trigger_sp, swallow_sp) = transition_spotlight_alt_space(
                        &mut space_held,
                        msg,
                        is_space,
                        is_alt,
                        alt_down,
                        other_mod_down,
                        game_fs,
                    );
                    SPOTLIGHT_SPACE_HELD.store(space_held, Ordering::SeqCst);

                    if trigger_sp {
                        LAST_SPOTLIGHT_LL_TRIGGER_MS.store(GetTickCount64(), Ordering::SeqCst);
                        // Cancel foreground app's Alt menu bar before opening Spotlight so releasing
                        // Alt never focuses the previous app's menu bar and bounces focus back!
                        inject_start_menu_mask_key();
                        let ipc = IPC_TARGET_HWND.load(Ordering::Relaxed);
                        if ipc != 0 {
                            let _ = PostMessageW(
                                HWND(ipc as *mut _),
                                WM_DESKPAD_TOGGLE_SPOTLIGHT,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                    if swallow_sp {
                        return LRESULT(1);
                    }
                }

                if win_enabled {
                    let is_win = vk == VK_LWIN || vk == VK_RWIN;
                    let mut win_down = WIN_DOWN.load(Ordering::SeqCst);
                    let mut combo_used = WIN_COMBO_USED.load(Ordering::SeqCst);
                    let trigger = transition_key_event(
                        &mut win_down,
                        &mut combo_used,
                        msg,
                        is_win,
                        game_fs,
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

    #[test]
    fn alt_space_triggers_once_swallows_space_and_respects_other_modifiers() {
        let mut held = false;

        // Pure Alt+Space: rising edge triggers & swallows, repeat only swallows, Space UP swallows
        assert_eq!(
            transition_spotlight_alt_space(&mut held, WM_SYSKEYDOWN, false, true, false, false, false),
            (false, false)
        );
        assert_eq!(
            transition_spotlight_alt_space(&mut held, WM_SYSKEYDOWN, true, false, true, false, false),
            (true, true)
        );
        assert_eq!(
            transition_spotlight_alt_space(&mut held, WM_SYSKEYDOWN, true, false, true, false, false),
            (false, true),
            "key auto-repeat must NOT double-toggle Spotlight"
        );
        // Releasing Alt before Space must NOT break Space UP swallowing
        assert_eq!(
            transition_spotlight_alt_space(&mut held, WM_KEYUP, false, true, false, false, false),
            (false, false)
        );
        assert_eq!(
            transition_spotlight_alt_space(&mut held, WM_KEYUP, true, false, false, false, false),
            (false, true),
            "matching Space UP must be swallowed even when Alt was released first"
        );
        assert!(!held);

        // Ctrl+Alt+Space / Shift+Alt+Space / Win+Alt+Space -> pass through untouched!
        assert_eq!(
            transition_spotlight_alt_space(&mut held, WM_SYSKEYDOWN, true, false, true, true, false),
            (false, false)
        );

        // Fullscreen 3D game -> silent & pass through
        assert_eq!(
            transition_spotlight_alt_space(&mut held, WM_SYSKEYDOWN, true, false, true, false, true),
            (false, false)
        );

        // Lost Space UP recovery: fresh Alt keydown clears stale `held`
        held = true;
        assert_eq!(
            transition_spotlight_alt_space(&mut held, WM_SYSKEYDOWN, false, true, false, false, false),
            (false, false)
        );
        assert!(!held);
        assert_eq!(
            transition_spotlight_alt_space(&mut held, WM_SYSKEYDOWN, true, false, true, false, false),
            (true, true)
        );
    }
}
