use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::JoinHandle;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_LBUTTON, VK_LMENU, VK_LWIN, VK_MENU,
    VK_RMENU, VK_RWIN, VK_SHIFT, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, EVENT_OBJECT_UNCLOAKED, EVENT_SYSTEM_FOREGROUND,
    GetForegroundWindow, GetMessageW, HHOOK, KBDLLHOOKSTRUCT, MSG, PeekMessageW, PM_NOREMOVE,
    PostMessageW, PostThreadMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx,
    WH_KEYBOARD_LL, WINEVENT_OUTOFCONTEXT, WM_APP, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN,
    WM_SYSKEYUP,
};

use crate::core::ipc::{WM_DESKPAD_SHOW, WM_DESKPAD_TOGGLE, WM_DESKPAD_TOGGLE_SPOTLIGHT};
pub(crate) use crate::core::win32_util::{DESKPAD_MASK_TAG, VK_MENU_MASK};
use crate::platform::system_status;

const WM_HOOK_SYNC: u32 = WM_APP + 1;
const WM_HOOK_REINSTALL: u32 = WM_APP + 2;
const WM_HOOK_PROMOTE: u32 = WM_APP + 3;

/// `KBDLLHOOKSTRUCT.flags` bit indicating the Alt context key is down for this event.
const LLKHF_ALTDOWN: u32 = 0x20;
/// Debounce window (ms) preventing duplicate elevated-window Start Menu takeovers
/// across paired `EVENT_SYSTEM_FOREGROUND` + `EVENT_OBJECT_UNCLOAKED` deliveries.
const ELEVATED_TAKEOVER_COOLDOWN_MS: u64 = 400;
/// Grace window (ms) preserving elevated provenance across a transient shell/IME foreground bridge
/// (`Shell_TrayWnd`, `XamlExplorerHostIslandWindow`, `IME`, etc.) between an elevated app and Start Menu.
const ELEVATED_BRIDGE_GRACE_MS: u64 = 400;
/// Bounded post-takeover watchdog on a dedicated `deskpad-start-wd` worker thread ensuring
/// late-uncloaking Windows 11 Start Menu (`DWMWA_CLOAKED: 2 -> 0`) is reliably dismissed via
/// `SendInput(VK_ESCAPE)` without blocking `deskpad-fg-hook` or racing `WM_DESKPAD_SHOW`'s
/// `force_activate_window(overlay_hwnd)`.
const ELEVATED_START_WATCHDOG_MS: u64 = 360;
const ELEVATED_START_WATCHDOG_POLL_MS: u64 = 10;
const ELEVATED_START_INITIAL_DISMISS_DELAY_MS: u64 = 60;
const ELEVATED_START_RETRY_INTERVAL_MS: u64 = 45;
const ELEVATED_START_SETTLE_TICKS: u8 = 3;
const ELEVATED_START_MAX_DISMISS_ATTEMPTS: u8 = 3;

const STATE_WIN_DOWN: u8 = 0x01;
const STATE_WIN_COMBO_USED: u8 = 0x02;
const STATE_SPOTLIGHT_SPACE_HELD: u8 = 0x04;

static WIN_KEY_ENABLED: AtomicBool = AtomicBool::new(false);
static SPOTLIGHT_HOTKEY_ENABLED: AtomicBool = AtomicBool::new(false);
static IPC_TARGET_HWND: AtomicIsize = AtomicIsize::new(0);
/// Packed hook key state (`STATE_WIN_DOWN | STATE_WIN_COMBO_USED | STATE_SPOTLIGHT_SPACE_HELD`)
/// updated via atomic CAS so `reset_state()` and transitions never observe torn flag pairs.
static KEY_STATE: AtomicU8 = AtomicU8::new(0);
/// Monotonic `GetTickCount64()` timestamp of the last `Alt+Space` triggered by `WH_KEYBOARD_LL`
/// so the kernel `RegisterHotKey` fallback (kept for elevated Admin windows) can never double-toggle.
static LAST_SPOTLIGHT_LL_TRIGGER_MS: AtomicU64 = AtomicU64::new(0);
/// Monotonic `GetTickCount64()` timestamp of the last standalone `Win` triggered by `WH_KEYBOARD_LL`
/// so the elevated-window `EVENT_SYSTEM_FOREGROUND` fallback never double-toggles.
static LAST_WIN_LL_TRIGGER_MS: AtomicU64 = AtomicU64::new(0);
/// Monotonic `GetTickCount64()` timestamp of the last elevated-window Start Menu takeover show
/// request so Launchpad's `WM_ACTIVATE(WA_INACTIVE)` guard only recovers late `Open`-phase
/// Start/Search steals when an elevated takeover is actually in flight.
static LAST_ELEVATED_START_TAKEOVER_MS: AtomicU64 = AtomicU64::new(0);
/// Updated asynchronously from the main UI thread so `low_level_keyboard_proc` stays 100% pure-atomic
/// (< 1µs, zero `OpenProcess`/shell queries) and NEVER triggers Windows' `LowLevelHooksTimeout` unhooking!
static GAME_FULLSCREEN_ACTIVE: AtomicBool = AtomicBool::new(false);
/// True while the UI thread is executing `LaunchpadAppInner::open()` / `force_activate_window`.
static LAUNCHPAD_UI_ACTIVATING: AtomicBool = AtomicBool::new(false);
/// Incremented each time `LaunchpadAppInner::open()` finishes its foreground-activation attempt.
static LAUNCHPAD_SHOW_COMPLETED_SEQ: AtomicU64 = AtomicU64::new(0);
/// Monotonic generation cancelling superseded elevated Start Menu watchdogs cleanly.
static WATCHDOG_GEN: AtomicU64 = AtomicU64::new(0);

/// RAII guard marking an in-flight Launchpad `open()` / `force_activate_window()` call on the UI
/// thread so the elevated Start Menu watchdog never races it with global `SendInput(VK_ESCAPE)`.
pub struct LaunchpadShowGuard {
    _private: (),
}

impl Drop for LaunchpadShowGuard {
    fn drop(&mut self) {
        LAUNCHPAD_SHOW_COMPLETED_SEQ.fetch_add(1, Ordering::Release);
        LAUNCHPAD_UI_ACTIVATING.store(false, Ordering::Release);
    }
}

pub fn begin_launchpad_show_guard() -> LaunchpadShowGuard {
    LAUNCHPAD_UI_ACTIVATING.store(true, Ordering::Release);
    LaunchpadShowGuard { _private: () }
}

fn is_ui_show_ready_for_dismiss(show_seq_before: u64) -> bool {
    !LAUNCHPAD_UI_ACTIVATING.load(Ordering::Acquire)
        && LAUNCHPAD_SHOW_COMPLETED_SEQ.load(Ordering::Acquire) != show_seq_before
}

/// Resolves the effective foreground handle for an out-of-context `EVENT_SYSTEM_FOREGROUND`
/// delivery. Only overrides `event_hwnd` with `live_fg_hwnd` when:
/// - `event_hwnd` is a transient shell bridge (e.g., closing Alt+Tab `XamlExplorerHostIslandWindow`
///   delivered 3ms after an elevated app already gained live focus), OR
/// - `live_fg_hwnd == prev_fg_hwnd` (stale intermediate bounce after focus already returned).
/// Non-bridge intermediate windows (e.g., `E -> N -> StartMenu`) are preserved so
/// `prev_fg_elevated` is properly cleared instead of being swallowed by `live_fg_hwnd`.
#[inline]
fn resolve_effective_foreground_hwnd(
    event_hwnd: isize,
    live_fg_hwnd: isize,
    prev_fg_hwnd: isize,
    event_is_transient_shell_bridge: bool,
) -> isize {
    if live_fg_hwnd != 0
        && live_fg_hwnd != event_hwnd
        && (event_is_transient_shell_bridge || live_fg_hwnd == prev_fg_hwnd)
    {
        live_fg_hwnd
    } else {
        event_hwnd
    }
}

#[derive(Debug, Default)]
struct ElevatedStartTakeoverState {
    prev_fg_hwnd: isize,
    prev_fg_elevated: bool,
    prev_was_shell_bridge: bool,
    bridge_started_ms: u64,
    last_takeover_ms: u64,
}

impl ElevatedStartTakeoverState {
    fn seed(&mut self, hwnd_raw: isize, is_elevated: bool, _now_ms: u64) {
        self.prev_fg_hwnd = hwnd_raw;
        self.prev_fg_elevated = is_elevated;
        self.prev_was_shell_bridge = false;
        self.bridge_started_ms = 0;
    }

    fn reset(&mut self) {
        self.prev_fg_hwnd = 0;
        self.prev_fg_elevated = false;
        self.prev_was_shell_bridge = false;
        self.bridge_started_ms = 0;
    }

    #[inline]
    fn is_duplicate_hwnd(&self, hwnd_raw: isize) -> bool {
        hwnd_raw != 0 && self.prev_fg_hwnd == hwnd_raw
    }

    fn try_consume_start_menu_takeover(
        &mut self,
        hwnd_raw: isize,
        win_enabled: bool,
        game_fullscreen: bool,
        cursor_on_visible_taskbar: bool,
        lbutton_down: bool,
        now_ms: u64,
        last_ll_win_trigger_ms: u64,
    ) -> bool {
        let came_from_elevated = self.prev_fg_elevated;
        let came_via_bridge = self.prev_was_shell_bridge;
        let bridge_ms = self.bridge_started_ms;
        self.prev_fg_hwnd = hwnd_raw;
        self.prev_fg_elevated = false;
        self.prev_was_shell_bridge = false;
        self.bridge_started_ms = 0;
        if !win_enabled || game_fullscreen || !came_from_elevated {
            return false;
        }
        // Only enforce ELEVATED_BRIDGE_GRACE_MS from when focus LEFT the elevated window into
        // the transient bridge (e.g. SearchHost.exe / Shell_TrayWnd); dwelling directly on an
        // elevated window for minutes before pressing Win must still recover seamlessly.
        if came_via_bridge
            && (bridge_ms == 0 || now_ms.saturating_sub(bridge_ms) >= ELEVATED_BRIDGE_GRACE_MS)
        {
            return false;
        }
        if cursor_on_visible_taskbar || lbutton_down {
            return false;
        }
        if self.last_takeover_ms != 0
            && now_ms.saturating_sub(self.last_takeover_ms) < ELEVATED_TAKEOVER_COOLDOWN_MS
        {
            return false;
        }
        if last_ll_win_trigger_ms != 0
            && now_ms.saturating_sub(last_ll_win_trigger_ms) < ELEVATED_TAKEOVER_COOLDOWN_MS
        {
            return false;
        }
        self.last_takeover_ms = now_ms;
        true
    }

    /// Evaluates a foreground window change to recover standalone `Win` presses that Windows UIPI
    /// hides from non-elevated `WH_KEYBOARD_LL` hooks while an Administrator window (e.g. Argus,
    /// HiBit Uninstaller, Task Manager, Admin Terminal) holds keyboard focus.
    #[allow(clippy::too_many_arguments)]
    fn on_foreground_changed(
        &mut self,
        hwnd_raw: isize,
        is_elevated: bool,
        is_start_menu: bool,
        is_transient_shell_bridge: bool,
        win_enabled: bool,
        game_fullscreen: bool,
        cursor_on_visible_taskbar: bool,
        lbutton_down: bool,
        now_ms: u64,
        last_ll_win_trigger_ms: u64,
    ) -> bool {
        if self.is_duplicate_hwnd(hwnd_raw) {
            return false;
        }
        if is_start_menu {
            self.try_consume_start_menu_takeover(
                hwnd_raw,
                win_enabled,
                game_fullscreen,
                cursor_on_visible_taskbar,
                lbutton_down,
                now_ms,
                last_ll_win_trigger_ms,
            )
        } else if is_elevated {
            self.prev_fg_hwnd = hwnd_raw;
            self.prev_fg_elevated = true;
            self.prev_was_shell_bridge = false;
            self.bridge_started_ms = 0;
            false
        } else if is_transient_shell_bridge && self.prev_fg_elevated {
            if !self.prev_was_shell_bridge {
                // Direct transition from elevated window -> transient shell / SearchHost bridge:
                // start the bounded bridge grace window NOW so dwelling arbitrarily long inside
                // Argus / HiBit before pressing Win never expires the bridge prematurely.
                self.prev_fg_hwnd = hwnd_raw;
                self.prev_was_shell_bridge = true;
                self.bridge_started_ms = now_ms.max(1);
                false
            } else if self.bridge_started_ms != 0
                && now_ms.saturating_sub(self.bridge_started_ms) < ELEVATED_BRIDGE_GRACE_MS
            {
                // Chained transient bridge within grace window: keep original `bridge_started_ms`
                // so chained bridges can never extend the grace period.
                self.prev_fg_hwnd = hwnd_raw;
                false
            } else {
                self.prev_fg_hwnd = hwnd_raw;
                self.prev_fg_elevated = false;
                self.prev_was_shell_bridge = false;
                self.bridge_started_ms = 0;
                false
            }
        } else {
            self.prev_fg_hwnd = hwnd_raw;
            self.prev_fg_elevated = false;
            self.prev_was_shell_bridge = false;
            self.bridge_started_ms = 0;
            false
        }
    }

    /// Evaluates `EVENT_OBJECT_UNCLOAKED` for `StartMenuExperienceHost.exe` (`CoreWindow`).
    /// Ignores background or still-cloaked uncloaks so preloading never consumes `prev_fg_elevated`
    /// or pops Launchpad unexpectedly.
    #[allow(clippy::too_many_arguments)]
    fn on_start_menu_uncloaked(
        &mut self,
        hwnd_raw: isize,
        is_foreground: bool,
        is_cloaked: bool,
        win_enabled: bool,
        game_fullscreen: bool,
        cursor_on_visible_taskbar: bool,
        lbutton_down: bool,
        now_ms: u64,
        last_ll_win_trigger_ms: u64,
    ) -> bool {
        if !is_foreground || is_cloaked {
            return false;
        }
        self.try_consume_start_menu_takeover(
            hwnd_raw,
            win_enabled,
            game_fullscreen,
            cursor_on_visible_taskbar,
            lbutton_down,
            now_ms,
            last_ll_win_trigger_ms,
        )
    }
}

fn elevated_start_state() -> &'static Mutex<ElevatedStartTakeoverState> {
    static STATE: OnceLock<Mutex<ElevatedStartTakeoverState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(ElevatedStartTakeoverState::default()))
}

fn seed_elevated_start_state_from_live_fg() {
    unsafe {
        let fg = GetForegroundWindow();
        let now_ms = GetTickCount64();
        let (raw, elev) = if !fg.is_invalid() && !system_status::is_start_menu_experience_host_window(fg) {
            (fg.0 as isize, system_status::is_window_process_elevated(fg))
        } else {
            (0, false)
        };
        if let Ok(mut st) = elevated_start_state().lock() {
            st.seed(raw, elev, now_ms);
        }
    }
}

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

/// Milliseconds elapsed since the elevated-window Win-key fallback last posted a Start Menu
/// takeover show request (`u64::MAX` if never or after `reset_state()`).
pub fn ms_since_last_elevated_start_takeover() -> u64 {
    let last = LAST_ELEVATED_START_TAKEOVER_MS.load(Ordering::Acquire);
    if last == 0 {
        return u64::MAX;
    }
    unsafe { GetTickCount64().saturating_sub(last) }
}

/// Resets cached Win-key & Spotlight key flags atomically (called immediately on lock/unlock/wake
/// so a `Win+L` lock whose `WM_KEYUP` was swallowed by the Winlogon Secure Desktop can never poison
/// the very first `Win` or `Alt+Space` press after unlocking!).
pub fn reset_state() {
    KEY_STATE.store(0, Ordering::SeqCst);
    LAST_ELEVATED_START_TAKEOVER_MS.store(0, Ordering::Release);
    WATCHDOG_GEN.fetch_add(1, Ordering::SeqCst);
    if let Ok(mut st) = elevated_start_state().lock() {
        st.reset();
    }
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

/// Returns `true` if a `WH_KEYBOARD_LL` event should be ignored by our state machines:
/// - our own synthetic mask/release keys (`DESKPAD_MASK_TAG` or `VK_MENU_MASK`)
/// - non-key sentinel codes (`0x00` / `0xFF`) emitted by some laptop Fn drivers or IMEs
#[inline]
fn should_ignore_ll_event(vk: VIRTUAL_KEY, extra_info: usize) -> bool {
    extra_info == DESKPAD_MASK_TAG || vk == VK_MENU_MASK || vk.0 == 0 || vk.0 == 0xFF
}

/// Pure testable Win-key state transition shared by `low_level_keyboard_proc`.
/// Returns `true` when a standalone Win-key release should open DeskPad Launchpad and suppress
/// the Windows Start Menu.
fn transition_key_event_with_mods(
    win_down: &mut bool,
    combo_used: &mut bool,
    msg: u32,
    is_win: bool,
    other_mod_held: bool,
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
                    // If Ctrl/Shift/Alt was ALREADY held before Win went down (e.g. Ctrl+Win),
                    // treat this Win press as a chord from the start so releasing Win never pops Launchpad.
                    *combo_used = other_mod_held;
                } else if other_mod_held {
                    *combo_used = true;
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
                was_down && !was_combo && !other_mod_held && !game_fullscreen
            } else {
                false
            }
        }
        _ => false,
    }
}

#[cfg(test)]
fn transition_key_event(
    win_down: &mut bool,
    combo_used: &mut bool,
    msg: u32,
    is_win: bool,
    game_fullscreen: bool,
) -> bool {
    transition_key_event_with_mods(win_down, combo_used, msg, is_win, false, game_fullscreen)
}

/// Dedicated-thread `WH_KEYBOARD_LL` hook host + isolated foreground WinEvent monitor:
/// - `deskpad-hotkey-hook` (`THREAD_PRIORITY_HIGHEST`) owns ONLY `WH_KEYBOARD_LL` with pure
///   atomic state transitions (< 1µs, zero DWM IPC / `OpenProcess` / token queries) so it can
///   NEVER trigger Windows' ~300ms `LowLevelHooksTimeout`.
/// - `deskpad-fg-hook` (normal priority) owns `SetWinEventHook(EVENT_SYSTEM_FOREGROUND)` to
///   recover standalone `Win` presses from elevated foreground windows blocked by UIPI.
/// - Binds standalone `Win` key release to DeskPad Launchpad while preserving 100% of `Win + Key` combos.
/// - Intercepts pure `Alt + Space` for DeskPad Spotlight BEFORE foreground apps can swallow it.
/// - Stays 100% silent inside fullscreen 3D games.
pub struct WinKeyHook {
    thread_id: Arc<AtomicU32>,
    fg_thread_id: Arc<AtomicU32>,
    stop_flag: Arc<AtomicBool>,
    join_handle: Option<JoinHandle<()>>,
    fg_join_handle: Option<JoinHandle<()>>,
}

impl WinKeyHook {
    pub fn new(ipc_hwnd: HWND, win_enabled: bool, spotlight_enabled: bool) -> Self {
        IPC_TARGET_HWND.store(ipc_hwnd.0 as isize, Ordering::SeqCst);
        WIN_KEY_ENABLED.store(win_enabled, Ordering::SeqCst);
        SPOTLIGHT_HOTKEY_ENABLED.store(spotlight_enabled, Ordering::SeqCst);
        reset_state();
        // Pre-warm the high-priority mask/release worker thread so even the very first Win press
        // after startup has zero thread-spawn latency.
        let _ = mask_sender();

        let thread_id = Arc::new(AtomicU32::new(0));
        let fg_thread_id = Arc::new(AtomicU32::new(0));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let join_handle = spawn_keyboard_hook_thread(Arc::clone(&thread_id), Arc::clone(&stop_flag));
        let fg_join_handle =
            spawn_fg_hook_thread(Arc::clone(&fg_thread_id), Arc::clone(&stop_flag));

        Self {
            thread_id,
            fg_thread_id,
            stop_flag,
            join_handle,
            fg_join_handle,
        }
    }

    fn post_control(tid_slot: &AtomicU32, msg: u32) {
        let tid = tid_slot.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, msg, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        WIN_KEY_ENABLED.store(enabled, Ordering::SeqCst);
        KEY_STATE.fetch_and(!(STATE_WIN_DOWN | STATE_WIN_COMBO_USED), Ordering::SeqCst);
        Self::post_control(&self.thread_id, WM_HOOK_SYNC);
        Self::post_control(&self.fg_thread_id, WM_HOOK_SYNC);
    }

    pub fn set_spotlight_enabled(&mut self, enabled: bool) {
        SPOTLIGHT_HOTKEY_ENABLED.store(enabled, Ordering::SeqCst);
        KEY_STATE.fetch_and(!STATE_SPOTLIGHT_SPACE_HELD, Ordering::SeqCst);
        Self::post_control(&self.thread_id, WM_HOOK_SYNC);
    }

    fn needs_hook() -> bool {
        WIN_KEY_ENABLED.load(Ordering::SeqCst) || SPOTLIGHT_HOTKEY_ENABLED.load(Ordering::SeqCst)
    }

    /// Resets transient key state and cleanly reinstalls `WH_KEYBOARD_LL` and the foreground
    /// WinEvent hook if currently enabled (protects against sleep / lock-screen / Secure Desktop
    /// hook detachment).
    pub fn reinstall_if_enabled(&mut self) {
        reset_state();
        Self::post_control(&self.thread_id, WM_HOOK_REINSTALL);
        Self::post_control(&self.fg_thread_id, WM_HOOK_REINSTALL);
    }

    /// Seamlessly promotes DeskPad's `WH_KEYBOARD_LL` hook back to the head (Position #1) of
    /// Windows' LIFO hook chain whenever no `Win` or `Alt+Space` chord is currently held.
    /// Prevents newly launched apps that install their own `WH_KEYBOARD_LL` hook on a busy UI
    /// thread (e.g. Quark / Chromium / screenshot tools) from stalling `LowLevelHooksTimeout`
    /// ahead of DeskPad and leaking standalone `Win` presses to the native Start Menu!
    pub fn promote_if_idle(&self) {
        if !Self::needs_hook() {
            return;
        }
        let st = KEY_STATE.load(Ordering::Relaxed);
        if (st & (STATE_WIN_DOWN | STATE_SPOTLIGHT_SPACE_HELD)) != 0 {
            return;
        }
        Self::post_control(&self.thread_id, WM_HOOK_PROMOTE);
    }
}

fn spawn_keyboard_hook_thread(
    thread_id: Arc<AtomicU32>,
    stop_flag: Arc<AtomicBool>,
) -> Option<JoinHandle<()>> {
    let (ready_tx, ready_rx) = mpsc::channel::<u32>();
    let handle = std::thread::Builder::new()
        .name("deskpad-hotkey-hook".to_string())
        .spawn(move || unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
            // Force Win32 message queue creation BEFORE publishing our thread ID
            let mut dummy = MSG::default();
            let _ = PeekMessageW(&mut dummy, None, 0, 0, PM_NOREMOVE);
            let tid = GetCurrentThreadId();
            thread_id.store(tid, Ordering::Release);
            let _ = ready_tx.send(tid);
            if stop_flag.load(Ordering::Acquire) {
                return;
            }

            let mut hook = HHOOK::default();
            sync_hook_on_thread(&mut hook);

            let mut msg = MSG::default();
            while !stop_flag.load(Ordering::Acquire) && GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                match msg.message {
                    WM_HOOK_SYNC => sync_hook_on_thread(&mut hook),
                    WM_HOOK_REINSTALL => reinstall_hook_on_thread(&mut hook),
                    WM_HOOK_PROMOTE => promote_hook_on_thread(&mut hook),
                    _ => {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }

            if !hook.is_invalid() {
                let _ = UnhookWindowsHookEx(hook);
            }
        })
        .ok();
    let _ = ready_rx.recv_timeout(std::time::Duration::from_secs(2));
    handle
}

fn spawn_fg_hook_thread(
    thread_id: Arc<AtomicU32>,
    stop_flag: Arc<AtomicBool>,
) -> Option<JoinHandle<()>> {
    let (ready_tx, ready_rx) = mpsc::channel::<u32>();
    let handle = std::thread::Builder::new()
        .name("deskpad-fg-hook".to_string())
        .spawn(move || unsafe {
            // Keep default normal priority: this thread performs DWM IPC, process-path, and
            // token-elevation queries for EVENT_SYSTEM_FOREGROUND and must stay isolated from
            // `deskpad-hotkey-hook`.
            let mut dummy = MSG::default();
            let _ = PeekMessageW(&mut dummy, None, 0, 0, PM_NOREMOVE);
            let tid = GetCurrentThreadId();
            thread_id.store(tid, Ordering::Release);
            let _ = ready_tx.send(tid);
            if stop_flag.load(Ordering::Acquire) {
                return;
            }

            let mut fg_hook = HWINEVENTHOOK::default();
            let mut uncloak_hook = HWINEVENTHOOK::default();
            sync_fg_hooks_on_thread(&mut fg_hook, &mut uncloak_hook);

            let mut msg = MSG::default();
            while !stop_flag.load(Ordering::Acquire) && GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                match msg.message {
                    WM_HOOK_SYNC => sync_fg_hooks_on_thread(&mut fg_hook, &mut uncloak_hook),
                    WM_HOOK_REINSTALL => reinstall_fg_hooks_on_thread(&mut fg_hook, &mut uncloak_hook),
                    _ => {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }

            if !uncloak_hook.is_invalid() {
                let _ = UnhookWinEvent(uncloak_hook);
            }
            if !fg_hook.is_invalid() {
                let _ = UnhookWinEvent(fg_hook);
            }
        })
        .ok();
    let _ = ready_rx.recv_timeout(std::time::Duration::from_secs(2));
    handle
}

unsafe fn install_ll_keyboard_hook() -> windows::core::Result<HHOOK> {
    let hmod = GetModuleHandleW(None)
        .map(HINSTANCE::from)
        .unwrap_or_default();
    SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_keyboard_proc), hmod, 0)
        .or_else(|_| SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_keyboard_proc), None, 0))
}

unsafe fn sync_fg_hooks_on_thread(
    fg_hook: &mut HWINEVENTHOOK,
    uncloak_hook: &mut HWINEVENTHOOK,
) {
    let want_win = WIN_KEY_ENABLED.load(Ordering::SeqCst);
    if want_win {
        if fg_hook.is_invalid() {
            seed_elevated_start_state_from_live_fg();
            // Omit `WINEVENT_SKIPOWNPROCESS` so transitions into DeskPad's own Launchpad/Settings
            // also clear `prev_fg_elevated` accurately.
            let h = SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(foreground_win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            );
            if !h.is_invalid() {
                *fg_hook = h;
            }
        }
        if uncloak_hook.is_invalid() {
            let h = SetWinEventHook(
                EVENT_OBJECT_UNCLOAKED,
                EVENT_OBJECT_UNCLOAKED,
                None,
                Some(foreground_win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            );
            if !h.is_invalid() {
                *uncloak_hook = h;
            }
        }
    } else {
        if !uncloak_hook.is_invalid() {
            let _ = UnhookWinEvent(*uncloak_hook);
            *uncloak_hook = HWINEVENTHOOK::default();
        }
        if !fg_hook.is_invalid() {
            let _ = UnhookWinEvent(*fg_hook);
            *fg_hook = HWINEVENTHOOK::default();
        }
        if let Ok(mut st) = elevated_start_state().lock() {
            st.reset();
        }
    }
}

unsafe fn reinstall_fg_hooks_on_thread(
    fg_hook: &mut HWINEVENTHOOK,
    uncloak_hook: &mut HWINEVENTHOOK,
) {
    if !uncloak_hook.is_invalid() {
        let _ = UnhookWinEvent(*uncloak_hook);
        *uncloak_hook = HWINEVENTHOOK::default();
    }
    if !fg_hook.is_invalid() {
        let _ = UnhookWinEvent(*fg_hook);
        *fg_hook = HWINEVENTHOOK::default();
    }
    if let Ok(mut st) = elevated_start_state().lock() {
        st.reset();
    }
    sync_fg_hooks_on_thread(fg_hook, uncloak_hook);
}

unsafe fn sync_hook_on_thread(hook: &mut HHOOK) {
    let want = WinKeyHook::needs_hook();
    if want && hook.is_invalid() {
        if let Ok(hh) = install_ll_keyboard_hook() {
            *hook = hh;
        }
    } else if !want && !hook.is_invalid() {
        let _ = UnhookWindowsHookEx(*hook);
        *hook = HHOOK::default();
    }
}

unsafe fn reinstall_hook_on_thread(hook: &mut HHOOK) {
    if !hook.is_invalid() {
        let _ = UnhookWindowsHookEx(*hook);
        *hook = HHOOK::default();
    }
    if WinKeyHook::needs_hook() {
        if let Ok(hh) = install_ll_keyboard_hook() {
            *hook = hh;
        }
    }
}

/// Pure, deterministic post-takeover watchdog coordinating Launchpad activation and Windows 11
/// Start Menu dismissal:
/// 1. Opens Launchpad immediately while `StartMenuExperienceHost` (`elev=0`, AppContainer) holds
///    foreground focus so `force_activate_window` can steal focus directly (light-dismissing Start
///    Menu) instead of bouncing focus back to an elevated Admin window first.
/// 2. Waits until `initial_dismiss_delay_ms` has elapsed AND the UI thread has finished its
///    `open()` / `force_activate_window()` handoff before sending `SendInput(VK_ESCAPE)`, preventing
///    TOCTOU races that could leak `VK_ESCAPE` into Launchpad or an unrelated foreground window.
/// 3. Monitors `(is_fg, is_cloaked)` in bounded steps to catch Windows 11's late-uncloak race
///    (`DWMWA_CLOAKED: 2 -> 0`), dismissing any still-open foreground Start Menu with bounded retry
///    and re-activating Launchpad once Start Menu finishes closing.
#[allow(clippy::too_many_arguments)]
fn run_elevated_start_takeover_watchdog(
    max_wait_ms: u64,
    poll_ms: u64,
    initial_dismiss_delay_ms: u64,
    retry_interval_ms: u64,
    settle_ticks: u8,
    max_dismiss_attempts: u8,
    send_initial_show: bool,
    mut is_ui_show_ready: impl FnMut() -> bool,
    mut request_show_launchpad: impl FnMut(),
    mut poll_start_menu_state: impl FnMut() -> (bool, bool),
    mut dismiss_start_menu: impl FnMut() -> bool,
    mut should_abort: impl FnMut() -> bool,
    mut sleep_fn: impl FnMut(u64),
) -> bool {
    if should_abort() {
        return false;
    }
    if send_initial_show {
        request_show_launchpad();
    }

    let step = poll_ms.max(1);
    let mut elapsed = 0u64;
    let mut dismiss_attempts = 0u8;
    let mut last_dismiss_ms = 0u64;
    let mut needs_reactivate = false;
    let mut settled_ticks = 0u8;

    loop {
        if should_abort() {
            return false;
        }
        let (is_fg, is_cloaked) = poll_start_menu_state();
        if is_fg && !is_cloaked {
            settled_ticks = 0;
            let ready_for_watchdog_esc =
                elapsed >= initial_dismiss_delay_ms && is_ui_show_ready();
            let can_retry = ready_for_watchdog_esc
                && dismiss_attempts < max_dismiss_attempts
                && (dismiss_attempts == 0
                    || elapsed.saturating_sub(last_dismiss_ms) >= retry_interval_ms);
            if can_retry {
                if dismiss_start_menu() {
                    needs_reactivate = true;
                }
                dismiss_attempts = dismiss_attempts.saturating_add(1);
                last_dismiss_ms = elapsed;
            }
        } else if !is_fg && is_cloaked {
            if needs_reactivate {
                request_show_launchpad();
                needs_reactivate = false;
            }
            settled_ticks = settled_ticks.saturating_add(1);
            if settled_ticks >= settle_ticks {
                return true;
            }
        } else {
            // Either Start Menu is foreground but still mid-uncloak (`is_fg && is_cloaked`), or
            // fading out (`!is_fg && !is_cloaked`) -> keep watching until settled or timeout.
            settled_ticks = 0;
        }

        if elapsed >= max_wait_ms {
            if needs_reactivate && !should_abort() {
                request_show_launchpad();
            }
            return !is_fg && is_cloaked;
        }
        let nap = step.min(max_wait_ms - elapsed);
        sleep_fn(nap);
        elapsed = elapsed.saturating_add(nap);
    }
}

struct StartWatchdogTask {
    hwnd_raw: isize,
    ipc_hwnd_raw: isize,
    gen: u64,
    show_seq_before: u64,
}

fn watchdog_sender() -> &'static mpsc::Sender<StartWatchdogTask> {
    static SENDER: OnceLock<mpsc::Sender<StartWatchdogTask>> = OnceLock::new();
    SENDER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<StartWatchdogTask>();
        let _ = std::thread::Builder::new()
            .name("deskpad-start-wd".to_string())
            .spawn(move || {
                while let Ok(task) = rx.recv() {
                    if WATCHDOG_GEN.load(Ordering::Acquire) != task.gen {
                        continue;
                    }
                    let hwnd = HWND(task.hwnd_raw as *mut _);
                    let ipc_raw = task.ipc_hwnd_raw;
                    let my_gen = task.gen;
                    let show_seq_before = task.show_seq_before;
                    let _ = run_elevated_start_takeover_watchdog(
                        ELEVATED_START_WATCHDOG_MS,
                        ELEVATED_START_WATCHDOG_POLL_MS,
                        ELEVATED_START_INITIAL_DISMISS_DELAY_MS,
                        ELEVATED_START_RETRY_INTERVAL_MS,
                        ELEVATED_START_SETTLE_TICKS,
                        ELEVATED_START_MAX_DISMISS_ATTEMPTS,
                        false,
                        || is_ui_show_ready_for_dismiss(show_seq_before),
                        || {
                            if WATCHDOG_GEN.load(Ordering::Acquire) == my_gen
                                && WIN_KEY_ENABLED.load(Ordering::Relaxed)
                                && !GAME_FULLSCREEN_ACTIVE.load(Ordering::Relaxed)
                                && IPC_TARGET_HWND.load(Ordering::Relaxed) == ipc_raw
                            {
                                unsafe {
                                    let _ = PostMessageW(
                                        HWND(ipc_raw as *mut _),
                                        WM_DESKPAD_SHOW,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                            }
                        },
                        || system_status::poll_start_menu_window_state(hwnd),
                        || system_status::dismiss_start_menu_if_verified(hwnd),
                        || {
                            WATCHDOG_GEN.load(Ordering::Acquire) != my_gen
                                || !WIN_KEY_ENABLED.load(Ordering::Relaxed)
                                || GAME_FULLSCREEN_ACTIVE.load(Ordering::Relaxed)
                                || IPC_TARGET_HWND.load(Ordering::Relaxed) != ipc_raw
                        },
                        |ms| std::thread::sleep(std::time::Duration::from_millis(ms)),
                    );
                }
            });
        tx
    })
}

fn dismiss_elevated_start_menu_and_toggle(hwnd: HWND, ipc_hwnd_raw: isize) {
    if ipc_hwnd_raw == 0 {
        return;
    }
    let show_seq_before = LAUNCHPAD_SHOW_COMPLETED_SEQ.load(Ordering::Acquire);
    let posted = unsafe {
        PostMessageW(
            HWND(ipc_hwnd_raw as *mut _),
            WM_DESKPAD_SHOW,
            WPARAM(0),
            LPARAM(0),
        )
        .is_ok()
    };
    if !posted {
        return;
    }
    let now_ms = unsafe { GetTickCount64().max(1) };
    LAST_ELEVATED_START_TAKEOVER_MS.store(now_ms, Ordering::Release);
    let gen = WATCHDOG_GEN.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
    let _ = watchdog_sender().send(StartWatchdogTask {
        hwnd_raw: hwnd.0 as isize,
        ipc_hwnd_raw,
        gen,
        show_seq_before,
    });
}

unsafe extern "system" fn foreground_win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != 0 || id_child != 0 || hwnd.is_invalid() {
        return;
    }
    let win_enabled = WIN_KEY_ENABLED.load(Ordering::Relaxed);
    if !win_enabled {
        return;
    }

    if event == EVENT_OBJECT_UNCLOAKED {
        let live_fg = GetForegroundWindow();
        if live_fg.is_invalid() {
            return;
        }
        // Fast reject before inspecting `hwnd`'s process: on Windows 11 (22H2–24H2+), pressing
        // standalone `Win` focuses `SearchHost.exe` (`CoreWindow`) while uncloaking
        // `StartMenuExperienceHost.exe` (`CoreWindow`) ~35ms later. Background preloading
        // uncloaks occur while a normal app holds `live_fg`, so checking `live_fg == hwnd` OR
        // `SearchHost.exe` rejects them with zero process queries on normal windows.
        if live_fg != hwnd && !system_status::is_search_host_window(live_fg) {
            return;
        }
        if !system_status::is_start_menu_uncloak_candidate(hwnd) {
            return;
        }
        let (is_fg, is_cloaked) = system_status::poll_start_menu_window_state(hwnd);
        if !is_fg || is_cloaked {
            return;
        }
        let game_fs = GAME_FULLSCREEN_ACTIVE.load(Ordering::Relaxed);
        let cursor_on_taskbar = system_status::is_cursor_over_visible_native_taskbar();
        let lbutton_down = (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0;
        let now_ms = GetTickCount64();
        let last_ll_win_ms = LAST_WIN_LL_TRIGGER_MS.load(Ordering::Relaxed);
        let should_takeover = elevated_start_state()
            .lock()
            .map(|mut st| {
                st.on_start_menu_uncloaked(
                    hwnd.0 as isize,
                    is_fg,
                    is_cloaked,
                    win_enabled,
                    game_fs,
                    cursor_on_taskbar,
                    lbutton_down,
                    now_ms,
                    last_ll_win_ms,
                )
            })
            .unwrap_or(false);
        if should_takeover {
            let ipc_hwnd_raw = IPC_TARGET_HWND.load(Ordering::Relaxed);
            dismiss_elevated_start_menu_and_toggle(hwnd, ipc_hwnd_raw);
        }
        return;
    }

    if event != EVENT_SYSTEM_FOREGROUND {
        return;
    }

    // Filter stale out-of-order EVENT_SYSTEM_FOREGROUND deliveries (e.g., Alt+Tab's closing
    // `XamlExplorerHostIslandWindow` firing 3ms AFTER an elevated app already took live focus!)
    // without swallowing non-bridge intermediate apps (`E -> N -> StartMenu`).
    let event_raw = hwnd.0 as isize;
    let live_fg = GetForegroundWindow();
    let live_raw = live_fg.0 as isize;
    let prev_fg_hwnd = elevated_start_state()
        .lock()
        .map(|st| st.prev_fg_hwnd)
        .unwrap_or(0);
    let (event_is_bridge, checked_event_not_bridge) =
        if live_raw != 0 && live_raw != event_raw && live_raw != prev_fg_hwnd {
            let bridge = system_status::is_transient_shell_bridge_window(hwnd);
            (bridge, !bridge)
        } else {
            (false, false)
        };
    let effective_raw =
        resolve_effective_foreground_hwnd(event_raw, live_raw, prev_fg_hwnd, event_is_bridge);
    if effective_raw != 0 && effective_raw == prev_fg_hwnd {
        return;
    }
    let effective_hwnd = HWND(effective_raw as *mut _);
    let effective_is_known_not_bridge = checked_event_not_bridge && effective_raw == event_raw;

    let mut takeover_target_hwnd = effective_hwnd;
    let mut is_start_menu = system_status::is_start_menu_experience_host_window(effective_hwnd);
    let (is_elevated, is_transient_shell_bridge) = if is_start_menu {
        (false, false)
    } else if !effective_is_known_not_bridge && system_status::is_search_host_window(effective_hwnd)
    {
        // Reverse-order race guard: if `StartMenuExperienceHost.exe` ALREADY uncloaked 1ms before
        // `EVENT_SYSTEM_FOREGROUND(SearchHost.exe)` arrived, take over immediately targeting that
        // Start Menu window. Otherwise treat `SearchHost.exe` as a transient shell bridge so the
        // paired `EVENT_OBJECT_UNCLOAKED(StartMenuExperienceHost)` ~35ms later triggers takeover
        // (while standalone `Win+S` Search, which keeps Start Menu cloaked, is never hijacked!).
        if let Some(uncloaked_start) = system_status::find_uncloaked_start_menu_window() {
            let mapped_raw = uncloaked_start.0 as isize;
            if mapped_raw != 0 && mapped_raw == prev_fg_hwnd {
                return;
            }
            is_start_menu = true;
            takeover_target_hwnd = uncloaked_start;
            (false, false)
        } else {
            (false, true)
        }
    } else {
        let bridge = if effective_is_known_not_bridge {
            false
        } else {
            system_status::is_transient_shell_bridge_window(effective_hwnd)
        };
        let elev = if bridge {
            false
        } else {
            system_status::is_window_process_elevated(effective_hwnd)
        };
        (elev, bridge)
    };
    let game_fs = GAME_FULLSCREEN_ACTIVE.load(Ordering::Relaxed);
    let (cursor_on_taskbar, lbutton_down) = if is_start_menu {
        (
            system_status::is_cursor_over_visible_native_taskbar(),
            (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0,
        )
    } else {
        (false, false)
    };
    let now_ms = GetTickCount64();
    let last_ll_win_ms = LAST_WIN_LL_TRIGGER_MS.load(Ordering::Relaxed);

    let should_takeover = elevated_start_state()
        .lock()
        .map(|mut st| {
            st.on_foreground_changed(
                takeover_target_hwnd.0 as isize,
                is_elevated,
                is_start_menu,
                is_transient_shell_bridge,
                win_enabled,
                game_fs,
                cursor_on_taskbar,
                lbutton_down,
                now_ms,
                last_ll_win_ms,
            )
        })
        .unwrap_or(false);

    if should_takeover {
        let ipc_hwnd_raw = IPC_TARGET_HWND.load(Ordering::Relaxed);
        dismiss_elevated_start_menu_and_toggle(takeover_target_hwnd, ipc_hwnd_raw);
    }
}

/// Zero-gap head promotion on the hook-owning thread: installs the new `WH_KEYBOARD_LL` at
/// Position #1 BEFORE unhooking the previous handle. Because `WH_KEYBOARD_LL` callbacks are only
/// dispatched while this thread is inside `GetMessageW`, this guarantees zero coverage gap, zero
/// duplicate callbacks, and retains the old hook if `SetWindowsHookExW` ever fails.
unsafe fn promote_hook_on_thread(hook: &mut HHOOK) {
    if !WinKeyHook::needs_hook() {
        return;
    }
    let st = KEY_STATE.load(Ordering::SeqCst);
    if (st & (STATE_WIN_DOWN | STATE_SPOTLIGHT_SPACE_HELD)) != 0
        || (GetAsyncKeyState(VK_LWIN.0 as i32) as u16 & 0x8000) != 0
        || (GetAsyncKeyState(VK_RWIN.0 as i32) as u16 & 0x8000) != 0
    {
        return;
    }
    if let Ok(new_hh) = install_ll_keyboard_hook() {
        if !hook.is_invalid() {
            let _ = UnhookWindowsHookEx(*hook);
        }
        *hook = new_hh;
    }
}

fn shutdown_message_thread(thread_id: &AtomicU32, handle: &mut Option<JoinHandle<()>>) {
    // Handle both normal shutdown and slow-boot startup where `tid` wasn't ready yet.
    let mut tid = thread_id.load(Ordering::Acquire);
    if tid == 0 {
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(5));
            tid = thread_id.load(Ordering::Acquire);
            if tid != 0 {
                break;
            }
        }
    }
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
    if let Some(h) = handle.take() {
        let _ = h.join();
    }
}

impl Drop for WinKeyHook {
    fn drop(&mut self) {
        WIN_KEY_ENABLED.store(false, Ordering::SeqCst);
        SPOTLIGHT_HOTKEY_ENABLED.store(false, Ordering::SeqCst);
        IPC_TARGET_HWND.store(0, Ordering::SeqCst);
        reset_state();
        self.stop_flag.store(true, Ordering::Release);
        shutdown_message_thread(&self.fg_thread_id, &mut self.fg_join_handle);
        shutdown_message_thread(&self.thread_id, &mut self.join_handle);
    }
}

enum MaskAction {
    /// Cancels foreground app's Alt menu bar cleanly without sticking Alt (`Alt+Space` Spotlight).
    CancelAltMenu,
    /// Atomically cancels Windows Start Menu (`0xE8` down+up) and releases the swallowed hardware
    /// `Win` key (`VK_LWIN` / `VK_RWIN`) in ONE `SendInput` batch, then toggles DeskPad Launchpad.
    CancelStartMenuAndToggle {
        win_vk: VIRTUAL_KEY,
        scan_code: u16,
        ipc_hwnd_raw: isize,
    },
}

fn mask_sender() -> &'static mpsc::Sender<MaskAction> {
    static SENDER: OnceLock<mpsc::Sender<MaskAction>> = OnceLock::new();
    SENDER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<MaskAction>();
        let _ = std::thread::Builder::new()
            .name("deskpad-mask-key".to_string())
            .spawn(move || {
                unsafe {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
                }
                while let Ok(action) = rx.recv() {
                    match action {
                        MaskAction::CancelAltMenu => inject_start_menu_mask_key(),
                        MaskAction::CancelStartMenuAndToggle {
                            win_vk,
                            scan_code,
                            ipc_hwnd_raw,
                        } => {
                            inject_start_menu_mask_and_release_win(win_vk, scan_code);
                            if ipc_hwnd_raw != 0 {
                                unsafe {
                                    let _ = PostMessageW(
                                        HWND(ipc_hwnd_raw as *mut _),
                                        WM_DESKPAD_TOGGLE,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                            }
                        }
                    }
                }
            });
        tx
    })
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

fn inject_start_menu_mask_and_release_win(win_vk: VIRTUAL_KEY, scan_code: u16) {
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
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: win_vk,
                    wScan: scan_code,
                    dwFlags: KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP,
                    dwExtraInfo: DESKPAD_MASK_TAG,
                    ..Default::default()
                },
            },
        },
    ];
    unsafe {
        let mut total_sent = 0usize;
        for attempt in 0..3 {
            let remaining = &inputs[total_sent..];
            if remaining.is_empty() {
                break;
            }
            let sent = SendInput(remaining, std::mem::size_of::<INPUT>() as i32) as usize;
            total_sent = total_sent.saturating_add(sent).min(inputs.len());
            if total_sent >= inputs.len() {
                break;
            }
            if attempt < 2 {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        // Final safeguard: verify Windows actually sees `win_vk` released so partial sends or
        // transient focus/UIPI transitions never leave the Win modifier stuck down!
        for _ in 0..2 {
            if (GetAsyncKeyState(win_vk.0 as i32) as u16 & 0x8000) == 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
            let _ = SendInput(&inputs[2..3], std::mem::size_of::<INPUT>() as i32);
        }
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
            let vk = VIRTUAL_KEY(kb.vkCode as u16);
            // Ignore our own injected mask/release keys (by both `dwExtraInfo` AND `VK_MENU_MASK`)
            // plus non-key sentinel codes (`0x00`/`0xFF`) emitted by laptop Fn/IME drivers.
            if !should_ignore_ll_event(vk, kb.dwExtraInfo) {
                let msg = wparam.0 as u32;
                let game_fs = GAME_FULLSCREEN_ACTIVE.load(Ordering::Relaxed);

                if spotlight_enabled {
                    let is_space = vk == VK_SPACE;
                    let is_alt = vk == VK_LMENU || vk == VK_RMENU || vk == VK_MENU;
                    let alt_down = (kb.flags.0 & LLKHF_ALTDOWN) != 0;
                    // Only check modifier keys on actual Alt+Space down (zero overhead on all other keys!)
                    let other_mod_down = if is_space && alt_down {
                        (KEY_STATE.load(Ordering::Relaxed) & STATE_WIN_DOWN) != 0
                            || (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0
                            || (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0
                            || (GetAsyncKeyState(VK_LWIN.0 as i32) as u16 & 0x8000) != 0
                            || (GetAsyncKeyState(VK_RWIN.0 as i32) as u16 & 0x8000) != 0
                    } else {
                        false
                    };
                    let mut trigger_sp = false;
                    let mut swallow_sp = false;
                    let _ = KEY_STATE.try_update(Ordering::SeqCst, Ordering::SeqCst, |cur| {
                        let mut space_held = (cur & STATE_SPOTLIGHT_SPACE_HELD) != 0;
                        let (t, sw) = transition_spotlight_alt_space(
                            &mut space_held,
                            msg,
                            is_space,
                            is_alt,
                            alt_down,
                            other_mod_down,
                            game_fs,
                        );
                        trigger_sp = t;
                        swallow_sp = sw;
                        let next = if space_held {
                            cur | STATE_SPOTLIGHT_SPACE_HELD
                        } else {
                            cur & !STATE_SPOTLIGHT_SPACE_HELD
                        };
                        Some(next)
                    });

                    if trigger_sp {
                        LAST_SPOTLIGHT_LL_TRIGGER_MS.store(GetTickCount64(), Ordering::SeqCst);
                        // Dispatch mask key off the hook callback so `SendInput` never blocks
                        // `WH_KEYBOARD_LL` against slow third-party keyboard hooks!
                        let _ = mask_sender().send(MaskAction::CancelAltMenu);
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
                    let other_mod_held = if is_win {
                        (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0
                            || (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0
                            || (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0
                    } else {
                        false
                    };
                    let mut trigger = false;
                    let _ = KEY_STATE.try_update(Ordering::SeqCst, Ordering::SeqCst, |cur| {
                        let mut win_down = (cur & STATE_WIN_DOWN) != 0;
                        let mut combo_used = (cur & STATE_WIN_COMBO_USED) != 0;
                        trigger = transition_key_event_with_mods(
                            &mut win_down,
                            &mut combo_used,
                            msg,
                            is_win,
                            other_mod_held,
                            game_fs,
                        );
                        let mut next = cur & !(STATE_WIN_DOWN | STATE_WIN_COMBO_USED);
                        if win_down {
                            next |= STATE_WIN_DOWN;
                        }
                        if combo_used {
                            next |= STATE_WIN_COMBO_USED;
                        }
                        Some(next)
                    });

                    if trigger {
                        LAST_WIN_LL_TRIGGER_MS.store(GetTickCount64(), Ordering::SeqCst);
                        // Swallow the hardware `Win UP` (`return LRESULT(1)`) and atomically send
                        // `[0xE8 DOWN, 0xE8 UP, Win UP]` + `WM_DESKPAD_TOGGLE` off the hook thread:
                        // 1. Hardware `Win UP` can NEVER race ahead of `0xE8` or reach a slow
                        //    downstream hook to pop up Windows Start Menu.
                        // 2. Zero synchronous `SendInput` re-entrancy inside `WH_KEYBOARD_LL` (< 1µs!).
                        let ipc_hwnd_raw = IPC_TARGET_HWND.load(Ordering::Relaxed);
                        if mask_sender()
                            .send(MaskAction::CancelStartMenuAndToggle {
                                win_vk: vk,
                                scan_code: kb.scanCode as u16,
                                ipc_hwnd_raw,
                            })
                            .is_ok()
                        {
                            return LRESULT(1);
                        }
                        // Unreachable fallback if worker channel ever closed: preserve behavior cleanly
                        inject_start_menu_mask_key();
                        if ipc_hwnd_raw != 0 {
                            let _ = PostMessageW(
                                HWND(ipc_hwnd_raw as *mut _),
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

    #[test]
    fn ignores_own_mask_release_and_non_key_sentinel_codes() {
        assert!(should_ignore_ll_event(VK_LWIN, DESKPAD_MASK_TAG));
        assert!(should_ignore_ll_event(VK_RWIN, DESKPAD_MASK_TAG));
        assert!(should_ignore_ll_event(VK_MENU_MASK, 0));
        assert!(should_ignore_ll_event(VIRTUAL_KEY(0x00), 0));
        assert!(should_ignore_ll_event(VIRTUAL_KEY(0xFF), 0));
        assert!(!should_ignore_ll_event(VK_LWIN, 0));
        assert!(!should_ignore_ll_event(VK_SPACE, 0));

        // Even if a downstream hook strips `DESKPAD_MASK_TAG` from our synthetic `Win UP`,
        // `win_down` is already `false`, so it passes straight through without re-triggering.
        let mut down = false;
        let mut combo = false;
        assert!(!transition_key_event(&mut down, &mut combo, WM_KEYUP, true, false));
        assert!(!down && !combo);
    }

    #[test]
    fn modifier_held_before_win_key_never_triggers_launchpad() {
        let mut down = false;
        let mut combo = false;
        // User holds Ctrl first, then presses and releases Win (e.g. aborted Ctrl+Win+Left)
        assert!(!transition_key_event_with_mods(
            &mut down, &mut combo, WM_KEYDOWN, true, true, false
        ));
        assert!(down && combo);
        assert!(!transition_key_event_with_mods(
            &mut down, &mut combo, WM_KEYUP, true, true, false
        ));
        assert!(!down && !combo);

        // Even if Ctrl was released slightly before Win UP, combo_used remembers the chord!
        assert!(!transition_key_event_with_mods(
            &mut down, &mut combo, WM_KEYDOWN, true, true, false
        ));
        assert!(!transition_key_event_with_mods(
            &mut down, &mut combo, WM_KEYUP, true, false, false
        ));
    }

    #[test]
    fn elevated_window_start_menu_takeover_recovers_uipi_win_key_without_false_positives() {
        let mut st = ElevatedStartTakeoverState::default();

        // 1. Normal non-elevated app -> Start Menu (e.g. explicit Start click): MUST NOT hijack!
        assert!(!st.on_foreground_changed(100, false, false, false, true, false, false, false, 1000, 0));
        assert!(!st.on_foreground_changed(200, false, true, false, true, false, false, false, 1100, 0));

        // 2. Elevated Admin window (Argus / HiBit) -> Start Menu via Win key: MUST take over immediately!
        assert!(!st.on_foreground_changed(300, true, false, false, true, false, false, false, 2000, 0));
        assert!(st.on_foreground_changed(200, false, true, false, true, false, false, false, 2200, 0));

        // 3. Duplicate Start Menu foreground event & immediate paired uncloak MUST be debounced!
        assert!(!st.on_foreground_changed(200, false, true, false, true, false, false, false, 2250, 0));
        assert!(!st.on_start_menu_uncloaked(200, true, false, true, false, false, false, 2260, 0));
        assert!(st.is_duplicate_hwnd(200));
        assert!(!st.on_foreground_changed(200, false, true, false, true, false, false, false, 2900, 0));

        // 4. Focus returns to Argus (after closing Launchpad) -> next Win press MUST work again!
        assert!(!st.on_foreground_changed(300, true, false, false, true, false, false, false, 3000, 0));
        assert!(!st.is_duplicate_hwnd(200));
        assert!(st.is_duplicate_hwnd(300));
        assert!(st.on_foreground_changed(200, false, true, false, true, false, false, false, 3100, 0));

        // 5. Transient Shell_TrayWnd / IME bridge within grace window preserves elevated provenance!
        assert!(!st.on_foreground_changed(300, true, false, false, true, false, false, false, 3600, 0));
        assert!(!st.on_foreground_changed(350, false, false, true, true, false, false, false, 3650, 0));
        assert!(
            st.on_foreground_changed(200, false, true, false, true, false, false, false, 3700, 0),
            "transient shell bridge between elevated app and Start Menu must not wipe elevated flag"
        );

        // 6. Lingering in a transient shell bridge (> grace window) MUST NOT hijack!
        assert!(!st.on_foreground_changed(300, true, false, false, true, false, false, false, 4000, 0));
        assert!(!st.on_foreground_changed(350, false, false, true, true, false, false, false, 4100, 0));
        assert!(!st.on_foreground_changed(200, false, true, false, true, false, false, false, 4650, 0));

        // 7. Background or cloaked uncloak MUST NOT hijack or wipe prev_fg_elevated; foreground uncloak triggers once and debounces foreground!
        assert!(!st.on_foreground_changed(300, true, false, false, true, false, false, false, 5000, 0));
        assert!(!st.on_start_menu_uncloaked(200, false, false, true, false, false, false, 5010, 0));
        assert!(!st.on_start_menu_uncloaked(200, true, true, true, false, false, false, 5020, 0));
        assert!(st.on_start_menu_uncloaked(200, true, false, true, false, false, false, 5050, 0));
        assert!(!st.on_foreground_changed(200, false, true, false, true, false, false, false, 5065, 0));

        // 8. Explicit mouse click over a visible native taskbar -> MUST NOT hijack!
        assert!(!st.on_foreground_changed(300, true, false, false, true, false, false, false, 6000, 0));
        assert!(!st.on_foreground_changed(200, false, true, false, true, false, true, false, 6100, 0));

        // 9. Left mouse button held -> MUST NOT hijack!
        assert!(!st.on_foreground_changed(300, true, false, false, true, false, false, false, 7000, 0));
        assert!(!st.on_foreground_changed(200, false, true, false, true, false, false, true, 7100, 0));

        // 10. Fullscreen game active or win_key disabled -> MUST stay silent!
        assert!(!st.on_foreground_changed(300, true, false, false, true, true, false, false, 8000, 0));
        assert!(!st.on_foreground_changed(200, false, true, false, true, true, false, false, 8100, 0));
        assert!(!st.on_foreground_changed(300, true, false, false, false, false, false, false, 9000, 0));
        assert!(!st.on_foreground_changed(200, false, true, false, false, false, false, false, 9100, 0));

        // 11. Recent WH_KEYBOARD_LL Win trigger within cooldown -> MUST NOT double-toggle!
        assert!(!st.on_foreground_changed(300, true, false, false, true, false, false, false, 10000, 0));
        assert!(!st.on_foreground_changed(200, false, true, false, true, false, false, false, 10100, 10050));

        // 12. Focus moved from Argus -> DeskPad Launchpad / Chrome (non-elevated real app) -> clears prev_fg_elevated
        assert!(!st.on_foreground_changed(300, true, false, false, true, false, false, false, 11000, 0));
        assert!(!st.on_foreground_changed(400, false, false, false, true, false, false, false, 11100, 0));
        assert!(!st.on_foreground_changed(200, false, true, false, true, false, false, false, 11200, 0));
    }

    #[test]
    fn bridge_window_grace_period_is_rechecked_when_consuming_start_menu() {
        let mut st = ElevatedStartTakeoverState::default();

        // 1. Staying directly on an elevated window longer than ELEVATED_BRIDGE_GRACE_MS must STILL take over.
        assert!(!st.on_foreground_changed(300, true, false, false, true, false, false, false, 1000, 0));
        assert!(
            st.on_foreground_changed(200, false, true, false, true, false, false, false, 10_000, 0),
            "ordinary elevated window held >400ms must still recover standalone Win key"
        );

        // 2. Real Win11 live-captured sequence: dwell arbitrarily long (e.g. 10 minutes!) on
        //    elevated HiBit/Argus, press Win -> SearchHost.exe gets FG first (transient bridge),
        //    then 35ms later StartMenuExperienceHost.exe uncloaks -> MUST take over!
        assert!(!st.on_foreground_changed(300, true, false, false, true, false, false, false, 11_000, 0));
        assert!(!st.on_foreground_changed(350, false, false, true, true, false, false, false, 611_000, 0));
        assert!(
            st.on_start_menu_uncloaked(200, true, false, true, false, false, false, 611_035, 0),
            "dwelling on elevated app for minutes then pressing Win via SearchHost bridge must take over"
        );

        // 3. Entering a transient shell bridge (e.g. Win+S SearchHost) and lingering past 400ms
        //    must NOT hijack a later Start Menu!
        assert!(!st.on_foreground_changed(300, true, false, false, true, false, false, false, 620_000, 0));
        assert!(!st.on_foreground_changed(350, false, false, true, true, false, false, false, 625_000, 0));
        assert!(
            !st.on_foreground_changed(200, false, true, false, true, false, false, false, 625_450, 0),
            "stale bridge provenance past ELEVATED_BRIDGE_GRACE_MS must not hijack Start Menu"
        );

        // 4. Bridge followed by Start Menu within grace window still takes over.
        assert!(!st.on_foreground_changed(300, true, false, false, true, false, false, false, 630_000, 0));
        assert!(!st.on_foreground_changed(350, false, false, true, true, false, false, false, 632_000, 0));
        assert!(st.on_foreground_changed(200, false, true, false, true, false, false, false, 632_250, 0));

        // 5. Chained bridges do NOT refresh bridge_started_ms and expire strictly from first bridge entry.
        assert!(!st.on_foreground_changed(300, true, false, false, true, false, false, false, 640_000, 0));
        assert!(!st.on_foreground_changed(350, false, false, true, true, false, false, false, 641_000, 0));
        assert!(!st.on_foreground_changed(351, false, false, true, true, false, false, false, 641_250, 0));
        assert!(!st.on_foreground_changed(200, false, true, false, true, false, false, false, 641_450, 0));

        // 6. Returning from bridge directly back to an elevated window clears prev_was_shell_bridge.
        assert!(!st.on_foreground_changed(300, true, false, false, true, false, false, false, 650_000, 0));
        assert!(!st.on_foreground_changed(350, false, false, true, true, false, false, false, 650_100, 0));
        assert!(!st.on_foreground_changed(300, true, false, false, true, false, false, false, 650_200, 0));
        assert!(
            st.on_foreground_changed(200, false, true, false, true, false, false, false, 660_000, 0),
            "returning to elevated window must clear shell-bridge flag"
        );

        // 7. Stale out-of-order Alt+Tab EVENT_SYSTEM_FOREGROUND (XamlExplorerHostIslandWindow arriving
        //    3ms AFTER HiBit is already live foreground) resolves back to live HiBit HWND, while
        //    non-bridge intermediate events (E -> N -> StartMenu) are preserved so `prev_fg_elevated`
        //    is properly cleared!
        assert_eq!(resolve_effective_foreground_hwnd(0x809D8, 0xD01B8, 0x1000, true), 0xD01B8);
        assert_eq!(resolve_effective_foreground_hwnd(0x2000, 0x3000, 0x3000, false), 0x3000);
        assert_eq!(resolve_effective_foreground_hwnd(0x4000, 0x5000, 0x3000, false), 0x4000);
        assert_eq!(resolve_effective_foreground_hwnd(0x5000, 0x6000, 0x3000, false), 0x5000);
        assert_eq!(resolve_effective_foreground_hwnd(0xD01B8, 0xD01B8, 0x1000, false), 0xD01B8);
        assert_eq!(resolve_effective_foreground_hwnd(0xD01B8, 0, 0x1000, false), 0xD01B8);
    }

    #[test]
    fn elevated_start_takeover_watchdog_handles_light_dismiss_late_uncloak_retry_and_abort() {
        // 1. Immediate light-dismiss: Launchpad steals focus before Start Menu even uncloaks -> 0 Esc sent!
        let mut shows = 0;
        let mut dismisses = 0;
        let mut sleeps = Vec::new();
        assert!(run_elevated_start_takeover_watchdog(
            240,
            10,
            60,
            45,
            3,
            3,
            true,
            || true,
            || shows += 1,
            || (false, true),
            || {
                dismisses += 1;
                true
            },
            || false,
            |ms| sleeps.push(ms),
        ));
        assert_eq!(shows, 1);
        assert_eq!(dismisses, 0);
        assert_eq!(sleeps, vec![10, 10]);

        // 2. Delay + UI-handoff guard: even if Start Menu is already uncloaked at t=0, watchdog
        //    must NOT fire Esc before initial_dismiss_delay_ms AND UI open() handoff completes!
        let mut shows = 0;
        let dismiss_times = std::cell::RefCell::new(Vec::new());
        let elapsed_ms = std::cell::Cell::new(0u64);
        assert!(run_elevated_start_takeover_watchdog(
            240,
            10,
            60,
            45,
            3,
            3,
            false,
            || elapsed_ms.get() >= 80,
            || shows += 1,
            || {
                if dismiss_times.borrow().is_empty() {
                    (true, false)
                } else {
                    (false, true)
                }
            },
            || {
                dismiss_times.borrow_mut().push(elapsed_ms.get());
                true
            },
            || false,
            |ms| elapsed_ms.set(elapsed_ms.get() + ms),
        ));
        assert_eq!(*dismiss_times.borrow(), vec![80]);
        assert_eq!(shows, 1, "reactivation only, since initial show was already posted");

        // 3. Late uncloak race: cloaked at t=0..10ms, uncloaks at t=20ms, first Esc at t=60ms absorbed,
        //    retry Esc at t=110ms dismisses it -> re-activates Launchpad cleanly!
        let mut shows = 0;
        let mut dismisses = 0;
        let mut tick = 0usize;
        let mut sleeps = Vec::new();
        assert!(run_elevated_start_takeover_watchdog(
            240,
            10,
            60,
            45,
            3,
            3,
            true,
            || true,
            || shows += 1,
            || {
                tick += 1;
                match tick {
                    1..=2 => (true, true),    // foreground, still DWMWA_CLOAKED=2
                    3..=12 => (true, false),  // uncloaked & active until 2nd Esc (t=110ms)
                    _ => (false, true),       // dismissed and cloaked again
                }
            },
            || {
                dismisses += 1;
                true
            },
            || false,
            |ms| sleeps.push(ms),
        ));
        assert_eq!(dismisses, 2, "must dismiss once after delay and retry after interval");
        assert_eq!(shows, 2, "must open initially and re-activate after Start Menu dismisses");
        assert!(sleeps.iter().sum::<u64>() < 240);

        // 4. Aborted immediately when Win key disabled -> 0 shows, 0 dismisses, 0 sleeps
        let mut shows = 0;
        let mut dismisses = 0;
        let mut sleeps = Vec::new();
        assert!(!run_elevated_start_takeover_watchdog(
            240,
            10,
            60,
            45,
            3,
            3,
            true,
            || true,
            || shows += 1,
            || (true, false),
            || {
                dismisses += 1;
                true
            },
            || true,
            |ms| sleeps.push(ms),
        ));
        assert_eq!(shows, 0);
        assert_eq!(dismisses, 0);
        assert!(sleeps.is_empty());

        // 5. Persistent stubborn Start Menu -> strictly caps dismisses and total sleep time
        let mut shows = 0;
        let mut dismisses = 0;
        let mut sleeps = Vec::new();
        assert!(!run_elevated_start_takeover_watchdog(
            200,
            10,
            60,
            45,
            3,
            3,
            true,
            || true,
            || shows += 1,
            || (true, false),
            || {
                dismisses += 1;
                true
            },
            || false,
            |ms| sleeps.push(ms),
        ));
        assert_eq!(dismisses, 3);
        assert_eq!(shows, 2);
        assert_eq!(sleeps.iter().sum::<u64>(), 200);
    }
}
