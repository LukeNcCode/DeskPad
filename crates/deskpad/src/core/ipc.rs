use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM,
    WPARAM,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, ChangeWindowMessageFilterEx, FindWindowW, GetWindowThreadProcessId,
    MSGFLT_ALLOW, PostMessageW, WM_APP,
};

pub const IPC_WINDOW_CLASS: PCWSTR = w!("DeskPad_IPC_Window_v1");
pub const IPC_WINDOW_TITLE: PCWSTR = w!("DeskPad_IPC_Host");
const MUTEX_NAME: PCWSTR = w!("Local\\DeskPad_SingleInstance_Mutex_v1");

pub const WM_DESKPAD_TOGGLE: u32 = WM_APP + 1;
pub const WM_DESKPAD_SHOW: u32 = WM_APP + 2;
pub const WM_DESKPAD_COLLECT: u32 = WM_APP + 3;
pub const WM_DESKPAD_RESTORE: u32 = WM_APP + 4;
pub const WM_DESKPAD_REFRESH: u32 = WM_APP + 5;
pub const WM_DESKPAD_QUIT: u32 = WM_APP + 6;
pub const WM_DESKPAD_APPS_INDEXED: u32 = WM_APP + 7;
pub const WM_DESKPAD_TOGGLE_SPOTLIGHT: u32 = WM_APP + 8;
pub const WM_DESKPAD_START_SCREENSHOT: u32 = WM_APP + 9;
pub const WM_DESKPAD_TOGGLE_CLIPBOARD: u32 = WM_APP + 10;
pub const WM_DESKPAD_PIN_IMAGE: u32 = WM_APP + 11;
pub const WM_DESKPAD_SYNC_CLIPBOARD_CFG: u32 = WM_APP + 12;

pub struct SingleInstanceGuard {
    handle: HANDLE,
}

impl SingleInstanceGuard {
    /// Tries to acquire the single-instance mutex. Returns `Ok(Some(guard))` if this process
    /// is the primary instance, or `Ok(None)` if another instance is already running
    /// (including when the existing instance is running elevated and returns ERROR_ACCESS_DENIED).
    pub fn try_acquire() -> windows::core::Result<Option<Self>> {
        unsafe {
            match CreateMutexW(None, false, MUTEX_NAME) {
                Ok(handle) => {
                    if GetLastError() == ERROR_ALREADY_EXISTS {
                        let _ = CloseHandle(handle);
                        return Ok(None);
                    }
                    Ok(Some(Self { handle }))
                }
                Err(e) => {
                    if e.code() == ERROR_ACCESS_DENIED.to_hresult()
                        || GetLastError() == ERROR_ACCESS_DENIED
                    {
                        return Ok(None);
                    }
                    Err(e)
                }
            }
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.handle.is_invalid() {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

/// Allows lower/normal integrity processes (and Explorer shell extensions) to deliver IPC
/// messages even if DeskPad was ever launched elevated.
/// Internal-only messages (`WM_DESKPAD_PIN_IMAGE`, `WM_DESKPAD_SYNC_CLIPBOARD_CFG`) are
/// deliberately excluded so external processes cannot tamper with clipboard retention or pin state.
pub fn allow_uipi_messages(hwnd: HWND) {
    unsafe {
        for msg in [
            WM_DESKPAD_TOGGLE,
            WM_DESKPAD_SHOW,
            WM_DESKPAD_COLLECT,
            WM_DESKPAD_RESTORE,
            WM_DESKPAD_REFRESH,
            WM_DESKPAD_QUIT,
            WM_DESKPAD_TOGGLE_SPOTLIGHT,
            WM_DESKPAD_START_SCREENSHOT,
            WM_DESKPAD_TOGGLE_CLIPBOARD,
        ] {
            let _ = ChangeWindowMessageFilterEx(hwnd, msg, MSGFLT_ALLOW, None);
        }
    }
}

/// Finds an existing running DeskPad instance and forwards an IPC message to it.
pub fn notify_existing_instance(msg: u32) -> bool {
    unsafe {
        if let Ok(hwnd) = FindWindowW(IPC_WINDOW_CLASS, IPC_WINDOW_TITLE) {
            if !hwnd.is_invalid() {
                let mut pid: u32 = 0;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if pid != 0 {
                    let _ = AllowSetForegroundWindow(pid);
                }
                return PostMessageW(hwnd, msg, WPARAM(0), LPARAM(0)).is_ok();
            }
        }
        false
    }
}

pub fn post_refresh(hwnd: HWND) {
    unsafe {
        if !hwnd.is_invalid() {
            let _ = PostMessageW(hwnd, WM_DESKPAD_REFRESH, WPARAM(0), LPARAM(0));
        }
    }
}
