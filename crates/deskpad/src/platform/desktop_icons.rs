use std::path::PathBuf;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, KF_FLAG_DEFAULT, SHGetKnownFolderPath, SHGetSetSettings, SHELLSTATEA,
    SSF_HIDEICONS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, FindWindowW, IsWindowVisible, WM_COMMAND,
};

const TOGGLE_DESKTOP_ICONS_CMD: usize = 0x7402;

struct FindState {
    defview: HWND,
    listview: HWND,
}

unsafe extern "system" fn enum_workerw_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = &mut *(lparam.0 as *mut FindState);
    if let Ok(defview) = FindWindowExW(hwnd, None, w!("SHELLDLL_DefView"), PCWSTR::null()) {
        if !defview.is_invalid() {
            if let Ok(listview) = FindWindowExW(defview, None, w!("SysListView32"), PCWSTR::null()) {
                if !listview.is_invalid() {
                    state.defview = defview;
                    state.listview = listview;
                    return BOOL(0); // stop enumeration
                }
            }
        }
    }
    BOOL(1)
}

/// Locates Windows Explorer's desktop `SHELLDLL_DefView` and `SysListView32` windows.
pub fn find_desktop_defview() -> Option<(HWND, HWND)> {
    unsafe {
        if let Ok(progman) = FindWindowW(w!("Progman"), PCWSTR::null()) {
            if !progman.is_invalid() {
                if let Ok(defview) =
                    FindWindowExW(progman, None, w!("SHELLDLL_DefView"), PCWSTR::null())
                {
                    if !defview.is_invalid() {
                        if let Ok(listview) =
                            FindWindowExW(defview, None, w!("SysListView32"), PCWSTR::null())
                        {
                            if !listview.is_invalid() {
                                return Some((defview, listview));
                            }
                        }
                    }
                }
            }
        }

        let mut state = FindState {
            defview: HWND::default(),
            listview: HWND::default(),
        };
        let _ = EnumWindows(
            Some(enum_workerw_proc),
            LPARAM(&mut state as *mut FindState as isize),
        );
        if !state.defview.is_invalid() && !state.listview.is_invalid() {
            Some((state.defview, state.listview))
        } else {
            None
        }
    }
}

/// Returns true when native Windows desktop icons are currently visible.
#[allow(dead_code)]
pub fn are_desktop_icons_visible() -> bool {
    unsafe {
        if let Some((_, listview)) = find_desktop_defview() {
            return IsWindowVisible(listview).as_bool();
        }
        let mut ss = SHELLSTATEA::default();
        SHGetSetSettings(Some(&mut ss), SSF_HIDEICONS, false);
        // Bit 12 (0x1000) in SHELLSTATEA._bitfield1 corresponds to fHideIcons.
        (ss._bitfield1 & (1 << 12)) == 0
    }
}

/// Sets native desktop icons visibility (Scheme B: non-destructive hide/show synced with Explorer).
/// Returns true if the visibility is now in the requested state.
pub fn set_desktop_icons_visible(visible: bool) -> bool {
    unsafe {
        if let Some((defview, listview)) = find_desktop_defview() {
            let currently_visible = IsWindowVisible(listview).as_bool();
            if currently_visible != visible {
                let mut _res: usize = 0;
                let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageTimeoutW(
                    defview,
                    WM_COMMAND,
                    WPARAM(TOGGLE_DESKTOP_ICONS_CMD),
                    LPARAM(0),
                    windows::Win32::UI::WindowsAndMessaging::SMTO_ABORTIFHUNG,
                    500,
                    Some(&mut _res),
                );
            }
            return IsWindowVisible(listview).as_bool() == visible;
        }
        false
    }
}

pub fn get_user_desktop_path() -> Option<PathBuf> {
    unsafe {
        let pwstr = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None).ok()?;
        let s = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const _));
        s.map(PathBuf::from)
    }
}

/// Opens the user's Desktop folder in File Explorer (minimalist safety net for ordinary files).
pub fn open_desktop_folder() {
    let target = get_user_desktop_path()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "shell:Desktop".to_string());
    crate::platform::shortcuts::shell_execute_smart(&target, None, None, false);
}
