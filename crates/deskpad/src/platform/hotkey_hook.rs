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
    CallNextHookEx, DispatchMessageW, EVENT_SYSTEM_FOREGROUND, GetForegroundWindow, GetMessageW,
    HHOOK, KBDLLHOOKSTRUCT, MSG, PeekMessageW, PM_NOREMOVE, PostMessageW, PostThreadMessageW,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL,
    WINEVENT_OUTOFCONTEXT, WM_APP, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::core::ipc::{WM_DESKPAD_TOGGLE, WM_DESKPAD_TOGGLE_SPOTLIGHT};
pub(crate) use crate::core::win32_util::{DESKPAD_MASK_TAG, VK_MENU_MASK};
use crate::platform::system_status;

const WM_HOOK_SYNC: u32 = WM_APP + 1;
const WM_HOOK_REINSTALL: u32 = WM_APP + 2;
const WM_HOOK_PROMOTE: u32 = WM_APP + 3;

/// `KBDLLHOOKSTRUCT.flags` bit indicating the Alt context key is down for this event.
const LLKHF_ALTDOWN: u32 = 0x20;
/// Debounce window (ms) preventing duplicate elevated-window Start Menu takeovers.
const ELEVATED_TAKEOVER_COOLDOWN_MS: u64 = 400;
/// Bounded wait on the normal-priority `deskpad-fg-hook` thread for Start Menu dismissal before
/// posting `WM_DESKPAD_TOGGLE` (prevents duplicate `VK_ESCAPE` and async focus bounce).
const ELEVATED_START_DISMISS_WAIT_MS: u64 = 120;
const ELEVATED_START_DISMISS_POLL_MS: u64 = 8;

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
/// Updated asynchronously from the main UI thread so `low_level_keyboard_proc` stays 100% pure-atomic
/// (< 1µs, zero `OpenProcess`/shell queries) and NEVER triggers Windows' `LowLevelHooksTimeout` unhooking!
static GAME_FULLSCREEN_ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Default)]
struct ElevatedStartTakeoverState {
    prev_fg_hwnd: isize,
    prev_fg_elevated: bool,
    last_takeover_ms: u64,
}

impl ElevatedStartTakeoverState {
    fn seed(&mut self, hwnd_raw: isize, is_elevated: bool) {
        self.prev_fg_hwnd = hwnd_raw;
        self.prev_fg_elevated = is_elevated;
    }

    fn reset(&mut self) {
        self.prev_fg_hwnd = 0;
        self.prev_fg_elevated = false;
    }

    #[inline]
    fn is_duplicate_hwnd(&self, hwnd_raw: isize) -> bool {
        hwnd_raw != 0 && self.prev_fg_hwnd == hwnd_raw
    }

    /// Evaluates a foreground window change to recover standalone `Win` presses that Windows UIPI
    /// hides from non-elevated `WH_KEYBOARD_LL` hooks while an Administrator window (e.g. Argus,
    /// Task Manager, Admin Terminal) holds keyboard focus.
    #[allow(clippy::too_many_arguments)]
    fn on_foreground_changed(
        &mut self,
        hwnd_raw: isize,
        is_elevated: bool,
        is_start_menu: bool,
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
            let came_from_elevated = self.prev_fg_elevated;
            self.prev_fg_hwnd = hwnd_raw;
            self.prev_fg_elevated = false;
            if !win_enabled || game_fullscreen || !came_from_elevated {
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
        } else {
            self.prev_fg_hwnd = hwnd_raw;
            self.prev_fg_elevated = is_elevated;
            false
        }
    }
}

fn elevated_start_state() -> &'static Mutex<ElevatedStartTakeoverState> {
    static STATE: OnceLock<Mutex<ElevatedStartTakeoverState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(ElevatedStartTakeoverState::default()))
}

fn seed_elevated_start_state_from_live_fg() {
    unsafe {
        let fg = GetForegroundWindow();
        let (raw, elev) = if !fg.is_invalid() && !system_status::is_start_menu_experience_host_window(fg) {
            (fg.0 as isize, system_status::is_window_process_elevated(fg))
        } else {
            (0, false)
        };
        if let Ok(mut st) = elevated_start_state().lock() {
            st.seed(raw, elev);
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

/// Resets cached Win-key & Spotlight key flags atomically (called immediately on lock/unlock/wake
/// so a `Win+L` lock whose `WM_KEYUP` was swallowed by the Winlogon Secure Desktop can never poison
/// the very first `Win` or `Alt+Space` press after unlocking!).
pub fn reset_state() {
    KEY_STATE.store(0, Ordering::SeqCst);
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
            sync_fg_hook_on_thread(&mut fg_hook);

            let mut msg = MSG::default();
            while !stop_flag.load(Ordering::Acquire) && GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                match msg.message {
                    WM_HOOK_SYNC => sync_fg_hook_on_thread(&mut fg_hook),
                    WM_HOOK_REINSTALL => reinstall_fg_hook_on_thread(&mut fg_hook),
                    _ => {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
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

unsafe fn sync_fg_hook_on_thread(fg_hook: &mut HWINEVENTHOOK) {
    let want_win = WIN_KEY_ENABLED.load(Ordering::SeqCst);
    if want_win && fg_hook.is_invalid() {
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
    } else if !want_win && !fg_hook.is_invalid() {
        let _ = UnhookWinEvent(*fg_hook);
        *fg_hook = HWINEVENTHOOK::default();
        if let Ok(mut st) = elevated_start_state().lock() {
            st.reset();
        }
    }
}

unsafe fn reinstall_fg_hook_on_thread(fg_hook: &mut HWINEVENTHOOK) {
    if !fg_hook.is_invalid() {
        let _ = UnhookWinEvent(*fg_hook);
        *fg_hook = HWINEVENTHOOK::default();
    }
    if let Ok(mut st) = elevated_start_state().lock() {
        st.reset();
    }
    sync_fg_hook_on_thread(fg_hook);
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

fn wait_for_start_menu_dismissal(
    max_wait_ms: u64,
    poll_ms: u64,
    mut is_still_active: impl FnMut() -> bool,
    mut should_abort: impl FnMut() -> bool,
    mut sleep_fn: impl FnMut(u64),
) -> bool {
    let step = poll_ms.max(1);
    let mut waited = 0u64;
    while is_still_active() {
        if should_abort() || waited >= max_wait_ms {
            return false;
        }
        let nap = step.min(max_wait_ms - waited);
        sleep_fn(nap);
        waited = waited.saturating_add(nap);
    }
    true
}

fn dismiss_elevated_start_menu_and_toggle(hwnd: HWND, ipc_hwnd_raw: isize) {
    if !system_status::dismiss_start_menu_if_verified(hwnd) {
        return;
    }
    // Wait briefly on the normal-priority `deskpad-fg-hook` thread so Start Menu finishes hiding
    // before `launchpad::open()` runs (avoids duplicate `VK_ESCAPE` and prevents Start Menu's
    // async close from bouncing focus back to the elevated window during Launchpad's 120ms guard).
    let _ = wait_for_start_menu_dismissal(
        ELEVATED_START_DISMISS_WAIT_MS,
        ELEVATED_START_DISMISS_POLL_MS,
        || system_status::is_start_menu_still_foreground_active(hwnd),
        || !WIN_KEY_ENABLED.load(Ordering::Relaxed) || GAME_FULLSCREEN_ACTIVE.load(Ordering::Relaxed),
        |ms| std::thread::sleep(std::time::Duration::from_millis(ms)),
    );
    if !WIN_KEY_ENABLED.load(Ordering::Relaxed)
        || GAME_FULLSCREEN_ACTIVE.load(Ordering::Relaxed)
        || ipc_hwnd_raw == 0
    {
        return;
    }
    unsafe {
        let _ = PostMessageW(
            HWND(ipc_hwnd_raw as *mut _),
            WM_DESKPAD_TOGGLE,
            WPARAM(0),
            LPARAM(0),
        );
    }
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
    if event != EVENT_SYSTEM_FOREGROUND || id_object != 0 || id_child != 0 || hwnd.is_invalid() {
        return;
    }
    let win_enabled = WIN_KEY_ENABLED.load(Ordering::Relaxed);
    if !win_enabled {
        return;
    }
    let hwnd_raw = hwnd.0 as isize;
    let is_duplicate = elevated_start_state()
        .lock()
        .map(|st| st.is_duplicate_hwnd(hwnd_raw))
        .unwrap_or(false);
    if is_duplicate {
        return;
    }

    let is_start_menu = system_status::is_start_menu_experience_host_window(hwnd);
    let is_elevated = if is_start_menu {
        false
    } else {
        system_status::is_window_process_elevated(hwnd)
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
                hwnd_raw,
                is_elevated,
                is_start_menu,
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
        assert!(!st.on_foreground_changed(100, false, false, true, false, false, false, 1000, 0));
        assert!(!st.on_foreground_changed(200, false, true, true, false, false, false, 1100, 0));

        // 2. Elevated Admin window (Argus) -> Start Menu via Win key: MUST take over immediately!
        assert!(!st.on_foreground_changed(300, true, false, true, false, false, false, 2000, 0));
        assert!(st.on_foreground_changed(200, false, true, true, false, false, false, 2200, 0));

        // 3. Duplicate Start Menu foreground event (even AFTER cooldown!) must be filtered by prev_fg_hwnd
        assert!(!st.on_foreground_changed(200, false, true, true, false, false, false, 2250, 0));
        assert!(st.is_duplicate_hwnd(200));
        assert!(!st.on_foreground_changed(200, false, true, true, false, false, false, 2900, 0));

        // 4. Focus returns to Argus (after closing Launchpad) -> next Win press MUST work again!
        assert!(!st.on_foreground_changed(300, true, false, true, false, false, false, 3000, 0));
        assert!(!st.is_duplicate_hwnd(200));
        assert!(st.is_duplicate_hwnd(300));
        assert!(st.on_foreground_changed(200, false, true, true, false, false, false, 3100, 0));

        // 5. Explicit mouse click over a visible native taskbar -> MUST NOT hijack!
        assert!(!st.on_foreground_changed(300, true, false, true, false, false, false, 4000, 0));
        assert!(!st.on_foreground_changed(200, false, true, true, false, true, false, 4100, 0));

        // 6. Left mouse button held -> MUST NOT hijack!
        assert!(!st.on_foreground_changed(300, true, false, true, false, false, false, 5000, 0));
        assert!(!st.on_foreground_changed(200, false, true, true, false, false, true, 5100, 0));

        // 7. Fullscreen game active or win_key disabled -> MUST stay silent!
        assert!(!st.on_foreground_changed(300, true, false, true, true, false, false, 6000, 0));
        assert!(!st.on_foreground_changed(200, false, true, true, true, false, false, 6100, 0));
        assert!(!st.on_foreground_changed(300, true, false, false, false, false, false, 7000, 0));
        assert!(!st.on_foreground_changed(200, false, true, false, false, false, false, 7100, 0));

        // 8. Recent WH_KEYBOARD_LL Win trigger within cooldown -> MUST NOT double-toggle!
        assert!(!st.on_foreground_changed(300, true, false, true, false, false, false, 8000, 0));
        assert!(!st.on_foreground_changed(200, false, true, true, false, false, false, 8100, 8050));

        // 9. Focus moved from Argus -> DeskPad Launchpad (non-elevated) -> clears prev_fg_elevated
        assert!(!st.on_foreground_changed(300, true, false, true, false, false, false, 9000, 0));
        assert!(!st.on_foreground_changed(400, false, false, true, false, false, false, 9100, 0));
        assert!(!st.on_foreground_changed(200, false, true, true, false, false, false, 9200, 0));
    }

    #[test]
    fn wait_for_start_menu_dismissal_handles_immediate_poll_abort_and_timeout() {
        // Already dismissed -> returns true without sleeping
        let mut sleeps = Vec::new();
        assert!(wait_for_start_menu_dismissal(
            120,
            8,
            || false,
            || false,
            |ms| sleeps.push(ms),
        ));
        assert!(sleeps.is_empty());

        // Dismisses on 3rd check -> stops polling early
        let mut checks = 0;
        let mut sleeps = Vec::new();
        assert!(wait_for_start_menu_dismissal(
            120,
            8,
            || {
                checks += 1;
                checks < 3
            },
            || false,
            |ms| sleeps.push(ms),
        ));
        assert_eq!(sleeps, vec![8, 8]);

        // Aborted (e.g. Win key disabled or shutdown) -> exits immediately returning false
        let mut sleeps = Vec::new();
        assert!(!wait_for_start_menu_dismissal(
            120,
            8,
            || true,
            || true,
            |ms| sleeps.push(ms),
        ));
        assert!(sleeps.is_empty());

        // Stays active past deadline -> bounds total sleep strictly to max_wait_ms
        let mut sleeps = Vec::new();
        assert!(!wait_for_start_menu_dismissal(
            20,
            8,
            || true,
            || false,
            |ms| sleeps.push(ms),
        ));
        assert_eq!(sleeps, vec![8, 8, 4]);
    }
}
