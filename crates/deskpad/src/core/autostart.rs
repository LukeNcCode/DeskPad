use std::env;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::process::Command;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RegCloseKey,
    RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::core::win32_util;

const RUN_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const VALUE_NAME: PCWSTR = w!("DeskPad");
const TASK_NAME: &str = "DeskPadAutoStart";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn is_run_key_enabled() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, 0, KEY_QUERY_VALUE, &mut hkey).is_err() {
            return false;
        }
        let mut data_len: u32 = 0;
        let exists = RegQueryValueExW(hkey, VALUE_NAME, None, None, None, Some(&mut data_len)).is_ok()
            && data_len > 2;
        let _ = RegCloseKey(hkey);
        exists
    }
}

fn set_run_key(enabled: bool) -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, 0, KEY_SET_VALUE, &mut hkey).is_err() {
            return false;
        }
        let result = if enabled {
            if let Ok(exe_path) = env::current_exe() {
                let cmd = format!("\"{}\" --silent", exe_path.display());
                let wide: Vec<u16> = std::ffi::OsStr::new(&cmd)
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                let bytes =
                    std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
                RegSetValueExW(hkey, VALUE_NAME, 0, REG_SZ, Some(bytes)).is_ok()
            } else {
                false
            }
        } else {
            RegDeleteValueW(hkey, VALUE_NAME).is_ok()
        };
        let _ = RegCloseKey(hkey);
        result
    }
}

fn is_scheduled_task_enabled() -> bool {
    let schtasks = win32_util::system32_exe("schtasks.exe");
    // Query locale-independent XML definition (`<Enabled>false</Enabled>`) rather than localized strings!
    let Ok(out) = Command::new(&schtasks)
        .args(["/Query", "/TN", TASK_NAME, "/XML"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let text = win32_util::decode_windows_output(&out.stdout).to_ascii_lowercase();
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    !compact.contains("<enabled>false</enabled>")
}

fn delete_scheduled_task() -> bool {
    let schtasks = win32_util::system32_exe("schtasks.exe");
    let ok = Command::new(&schtasks)
        .args(["/Delete", "/TN", TASK_NAME, "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok || !is_scheduled_task_enabled() {
        return true;
    }
    // Task was installed by elevated Setup -> request one-shot UAC elevation only when deleting it
    let schtasks_w = win32_util::path_to_wide(&schtasks);
    let params = format!("/Delete /TN \"{}\" /F", TASK_NAME);
    let params_w: Vec<u16> = params.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut sei = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(schtasks_w.as_ptr()),
            lpParameters: PCWSTR(params_w.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        if ShellExecuteExW(&mut sei).is_ok() {
            if !sei.hProcess.is_invalid() {
                let _ = WaitForSingleObject(sei.hProcess, INFINITE);
                let _ = CloseHandle(sei.hProcess);
            }
        }
    }
    !is_scheduled_task_enabled()
}

pub fn is_autostart_enabled() -> bool {
    is_scheduled_task_enabled() || is_run_key_enabled()
}

pub fn set_autostart_enabled(enabled: bool) -> bool {
    if enabled {
        // Prefer zero-delay Task Scheduler logon task if running with script/admin rights;
        // otherwise fall back seamlessly to HKCU\Run without popping an unexpected UAC prompt.
        if is_scheduled_task_enabled() {
            let _ = set_run_key(false);
            return true;
        }
        if let Ok(exe_path) = env::current_exe() {
            if let Some(dir) = exe_path.parent() {
                let script = dir.join("register_autostart.ps1");
                if script.exists() && !win32_util::has_reparse_point_in_ancestors(&script) {
                    let ok = Command::new(win32_util::system_powershell_exe())
                        .args([
                            "-NoProfile",
                            "-ExecutionPolicy",
                            "Bypass",
                            "-File",
                            &script.to_string_lossy(),
                            "-InstallDir",
                            &dir.to_string_lossy(),
                        ])
                        .creation_flags(CREATE_NO_WINDOW)
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false);
                    if ok && is_scheduled_task_enabled() {
                        let _ = set_run_key(false);
                        return true;
                    }
                }
            }
        }
        set_run_key(true)
    } else {
        let _ = set_run_key(false);
        if is_scheduled_task_enabled() {
            let _ = delete_scheduled_task();
        }
        !is_autostart_enabled()
    }
}
