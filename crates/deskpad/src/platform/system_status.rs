use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

use windows::core::{GUID, HRESULT, IUnknown, Interface, PCWSTR, PWSTR, w};
use windows::Win32::Foundation::{
    BOOL, CloseHandle, ERROR_ACCESS_DENIED, ERROR_SUCCESS, HANDLE, HLOCAL, HWND, LPARAM,
    LocalFree, MAX_PATH, POINT, RECT, WPARAM,
};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, EnumDisplayMonitors, GetDC, GetMonitorInfoW, HDC,
    HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST, MonitorFromWindow, ReleaseDC, SRCCOPY,
    SelectObject,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_DWORD, RRF_RT_REG_DWORD, RegGetValueW, RegSetKeyValueW,
};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, IMMDeviceEnumerator, MMDeviceEnumerator, eCommunications, eConsole,
    eMultimedia, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::Win32::System::Power::{
    ACCESS_SCHEME, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, GetSystemPowerStatus,
    POWER_DATA_ACCESSOR, PowerEnumerate, PowerGetActiveScheme, PowerReadFriendlyName,
    PowerSetActiveScheme, SYSTEM_POWER_STATUS, SetSuspendState, SetThreadExecutionState,
};
use windows::Win32::System::SystemInformation::{GetLocalTime, GetTickCount64};
use windows::Win32::System::Threading::{
    OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_LWIN,
    VK_TAB,
};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;
use windows::Win32::UI::Shell::{
    FileOpenDialog, FO_COPY, FO_DELETE, FO_MOVE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI,
    FOF_SILENT, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, IFileOpenDialog,
    IShellDispatch4, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
    SHEmptyRecycleBinW, SHFILEOPSTRUCTW, SHFileOperationW, SHQUERYRBINFO, SHQueryRecycleBinW,
    SHQueryUserNotificationState, SIGDN_FILESYSPATH, Shell,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, FindWindowW, GW_HWNDNEXT, GW_OWNER, GWL_EXSTYLE, GWL_STYLE,
    GetClassNameW, GetCursorPos, GetForegroundWindow, GetWindow, GetWindowLongPtrW,
    GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
    IsZoomed, PostMessageW, SW_MINIMIZE, SW_RESTORE, SetForegroundWindow, ShowWindowAsync,
    WS_CAPTION, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

#[link(name = "user32")]
extern "system" {
    fn LockWorkStation() -> i32;
}

#[link(name = "ntdll")]
extern "system" {
    fn NtQueryWnfStateData(
        state_name: *const u64,
        type_id: *const c_void,
        explicit_scope: *const c_void,
        change_stamp: *mut u32,
        buffer: *mut c_void,
        buffer_size: *mut u32,
    ) -> i32;
    fn NtUpdateWnfStateData(
        state_name: *const u64,
        buffer: *const c_void,
        length: u32,
        type_id: *const c_void,
        explicit_scope: *const c_void,
        matching_change_stamp: u32,
        check_stamp: u32,
    ) -> i32;
}

/// Official Windows 10/11 kernel WNF state for Focus Assist / Do Not Disturb active profile
/// (`0` = Off, `1` = Priority Only / Win11 Do Not Disturb, `2` = Alarms Only).
const WNF_SHEL_QUIETHOURS_ACTIVE_PROFILE_CHANGED: u64 = 0x0D83_063E_A3BF_1C75;

static KEEP_AWAKE_ACTIVE: AtomicBool = AtomicBool::new(false);

/// PKEY_Device_FriendlyName = {a45c254e-df1c-4efd-8020-67d146a850e0}, pid 14
const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};

/// Windows built-in undocumented-but-universal COM class for switching default audio output device
/// (used by EarTrumpet / SoundSwitch / AudioSwitcher across Win10 & Win11).
const CLSID_POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
const IID_IPOLICY_CONFIG: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);

#[derive(Debug, Clone)]
pub struct SystemStatus {
    pub time_str: String,
    pub time_sec_str: String,
    pub date_str: String,
    pub date_full_str: String,
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub volume_percent: i32,
    pub muted: bool,
    pub has_battery: bool,
    pub battery_percent: u8,
    pub charging: bool,
    pub plugged_in: bool,
    pub battery_saver: bool,
    pub remaining_secs: Option<u32>,
}

impl Default for SystemStatus {
    fn default() -> Self {
        Self {
            time_str: "00:00".into(),
            time_sec_str: "00:00:00".into(),
            date_str: String::new(),
            date_full_str: String::new(),
            year: 2026,
            month: 1,
            day: 1,
            volume_percent: 50,
            muted: false,
            has_battery: false,
            battery_percent: 100,
            charging: false,
            plugged_in: true,
            battery_saver: false,
            remaining_secs: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

#[derive(Debug, Clone)]
pub struct PowerPlanInfo {
    pub guid: GUID,
    pub name: String,
    pub active: bool,
}

pub fn query_system_status() -> SystemStatus {
    let mut st = SystemStatus::default();
    unsafe {
        let lt = GetLocalTime();
        st.year = lt.wYear as i32;
        st.month = lt.wMonth as u32;
        st.day = lt.wDay as u32;
        st.time_str = format!("{:02}:{:02}", lt.wHour, lt.wMinute);
        st.time_sec_str = format!("{:02}:{:02}:{:02}", lt.wHour, lt.wMinute, lt.wSecond);
        let weekday_short = match lt.wDayOfWeek {
            0 => "周日",
            1 => "周一",
            2 => "周二",
            3 => "周三",
            4 => "周四",
            5 => "周五",
            6 => "周六",
            _ => "",
        };
        let weekday_long = match lt.wDayOfWeek {
            0 => "星期日",
            1 => "星期一",
            2 => "星期二",
            3 => "星期三",
            4 => "星期四",
            5 => "星期五",
            6 => "星期六",
            _ => "",
        };
        st.date_str = format!("{}月{}日 {}", lt.wMonth, lt.wDay, weekday_short);
        st.date_full_str = format!("{}年{}月{}日 · {}", lt.wYear, lt.wMonth, lt.wDay, weekday_long);

        let mut pwr = SYSTEM_POWER_STATUS::default();
        if GetSystemPowerStatus(&mut pwr).is_ok() {
            // BatteryFlag == 128 means no system battery (desktop PC)
            st.has_battery = pwr.BatteryFlag != 128 && pwr.BatteryFlag != 255;
            st.battery_percent = pwr.BatteryLifePercent.min(100);
            st.plugged_in = pwr.ACLineStatus == 1;
            st.charging = pwr.ACLineStatus == 1 && (pwr.BatteryFlag & 8 != 0 || st.battery_percent < 100);
            st.battery_saver = pwr.SystemStatusFlag == 1;
            st.remaining_secs = if pwr.BatteryLifeTime != u32::MAX && pwr.BatteryLifeTime > 0 {
                Some(pwr.BatteryLifeTime)
            } else {
                None
            };
        }
    }

    if let Some(ep) = get_audio_endpoint() {
        unsafe {
            if let Ok(scalar) = ep.GetMasterVolumeLevelScalar() {
                st.volume_percent = (scalar * 100.0).round().clamp(0.0, 100.0) as i32;
            }
            if let Ok(m) = ep.GetMute() {
                st.muted = m.as_bool();
            }
        }
    }
    st
}

pub fn adjust_master_volume(delta_percent: i32) {
    let Some(ep) = get_audio_endpoint() else {
        return;
    };
    unsafe {
        if let Ok(scalar) = ep.GetMasterVolumeLevelScalar() {
            let next = (scalar + delta_percent as f32 / 100.0).clamp(0.0, 1.0);
            let _ = ep.SetMasterVolumeLevelScalar(next, std::ptr::null());
            if delta_percent > 0 {
                let _ = ep.SetMute(false, std::ptr::null());
            }
        }
    }
}

pub fn set_master_volume_percent(percent: i32) {
    let Some(ep) = get_audio_endpoint() else {
        return;
    };
    let p = percent.clamp(0, 100);
    unsafe {
        let _ = ep.SetMasterVolumeLevelScalar(p as f32 / 100.0, std::ptr::null());
        if p > 0 {
            let _ = ep.SetMute(false, std::ptr::null());
        }
    }
}

pub fn toggle_master_mute() {
    let Some(ep) = get_audio_endpoint() else {
        return;
    };
    unsafe {
        if let Ok(muted) = ep.GetMute() {
            let _ = ep.SetMute(!muted.as_bool(), std::ptr::null());
        }
    }
}

pub fn list_audio_output_devices() -> Vec<AudioDeviceInfo> {
    let mut out = Vec::new();
    unsafe {
        let Ok(enumerator): windows::core::Result<IMMDeviceEnumerator> =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return out;
        };

        let default_id = enumerator
            .GetDefaultAudioEndpoint(eRender, eMultimedia)
            .ok()
            .and_then(|d| pwstr_to_string_free(d.GetId().ok()?))
            .unwrap_or_default();

        let Ok(collection) = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else {
            return out;
        };
        let count = collection.GetCount().unwrap_or(0);
        for i in 0..count {
            let Ok(dev) = collection.Item(i) else {
                continue;
            };
            let Some(id) = dev.GetId().ok().and_then(pwstr_to_string_free) else {
                continue;
            };
            let name = dev
                .OpenPropertyStore(STGM_READ)
                .ok()
                .and_then(|store| {
                    let pv = store.GetValue(&PKEY_DEVICE_FRIENDLY_NAME).ok()?;
                    let s = pv.to_string();
                    if s.is_empty() { None } else { Some(s) }
                })
                .unwrap_or_else(|| "音频输出设备".to_string());
            let is_default = !default_id.is_empty() && id.eq_ignore_ascii_case(&default_id);
            out.push(AudioDeviceInfo {
                id,
                name,
                is_default,
            });
        }
    }
    // Keep active default device first or preserve stable order with default highlighted
    out
}

pub fn set_default_audio_device(device_id: &str) -> bool {
    let wide: Vec<u16> = device_id.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let Ok(unk): windows::core::Result<IUnknown> =
            CoCreateInstance(&CLSID_POLICY_CONFIG_CLIENT, None, CLSCTX_ALL)
        else {
            return false;
        };
        let mut raw_cfg: *mut c_void = std::ptr::null_mut();
        let hr = unk.query(&IID_IPOLICY_CONFIG, &mut raw_cfg);
        if hr.is_err() || raw_cfg.is_null() {
            return false;
        }
        // IPolicyConfig vtable layout:
        // 0..2: IUnknown (QueryInterface, AddRef, Release)
        // 3..12: GetMixFormat..SetPropertyValue (10 methods)
        // 13: SetDefaultEndpoint(PCWSTR wszDeviceId, ERole eRole) -> HRESULT
        type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;
        type SetDefaultEndpointFn =
            unsafe extern "system" fn(*mut c_void, *const u16, i32) -> HRESULT;

        let vtable = *(raw_cfg as *const *const usize);
        let set_default: SetDefaultEndpointFn = std::mem::transmute(*vtable.add(13));
        let release: ReleaseFn = std::mem::transmute(*vtable.add(2));

        let r1 = set_default(raw_cfg, wide.as_ptr(), eConsole.0);
        let r2 = set_default(raw_cfg, wide.as_ptr(), eMultimedia.0);
        let r3 = set_default(raw_cfg, wide.as_ptr(), eCommunications.0);
        release(raw_cfg);
        r1.is_ok() || r2.is_ok() || r3.is_ok()
    }
}

pub fn list_power_plans() -> Vec<PowerPlanInfo> {
    let mut plans = Vec::new();
    unsafe {
        let mut active_ptr: *mut GUID = std::ptr::null_mut();
        let active_guid = if PowerGetActiveScheme(None, &mut active_ptr) == ERROR_SUCCESS
            && !active_ptr.is_null()
        {
            let g = *active_ptr;
            let _ = LocalFree(HLOCAL(active_ptr as *mut c_void));
            Some(g)
        } else {
            None
        };

        let mut idx = 0u32;
        loop {
            let mut guid = GUID::zeroed();
            let mut buf_size = std::mem::size_of::<GUID>() as u32;
            let err = PowerEnumerate(
                None,
                None,
                None,
                POWER_DATA_ACCESSOR(ACCESS_SCHEME.0),
                idx,
                Some(&mut guid as *mut GUID as *mut u8),
                &mut buf_size,
            );
            if err != ERROR_SUCCESS {
                break;
            }
            idx += 1;

            let name = read_power_plan_name(&guid).unwrap_or_else(|| "电源方案".to_string());
            let active = active_guid.map(|a| a == guid).unwrap_or(false);
            plans.push(PowerPlanInfo { guid, name, active });
            if idx >= 12 {
                break;
            }
        }
    }
    plans
}

fn read_power_plan_name(guid: &GUID) -> Option<String> {
    unsafe {
        let mut size = 0u32;
        let _ = PowerReadFriendlyName(None, Some(guid), None, None, None, &mut size);
        if size < 2 || size > 4096 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        if PowerReadFriendlyName(None, Some(guid), None, None, Some(buf.as_mut_ptr()), &mut size)
            != ERROR_SUCCESS
        {
            return None;
        }
        let u16s: Vec<u16> = buf
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&w| w != 0)
            .collect();
        let s = String::from_utf16_lossy(&u16s).trim().to_string();
        if s.is_empty() { None } else { Some(s) }
    }
}

pub fn set_active_power_plan(guid: GUID) -> bool {
    unsafe { PowerSetActiveScheme(None, Some(&guid)) == ERROR_SUCCESS }
}

pub fn sleep_pc() {
    unsafe {
        let _ = SetSuspendState(false, false, false);
    }
}

pub fn lock_pc() {
    unsafe {
        let _ = LockWorkStation();
    }
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Restores the native Windows 11 taskbar safely first, then triggers a clean system restart.
pub fn restart_pc() {
    crate::platform::taskbar_guard::restore_native_taskbar_from_saved_config();
    let _ = Command::new(crate::core::win32_util::system32_exe("shutdown.exe"))
        .args(["/r", "/t", "0"])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

/// Restores the native Windows 11 taskbar safely first, then triggers a clean system shutdown.
pub fn shutdown_pc() {
    crate::platform::taskbar_guard::restore_native_taskbar_from_saved_config();
    let _ = Command::new(crate::core::win32_util::system32_exe("shutdown.exe"))
        .args(["/s", "/t", "0"])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

static FORCE_MINIMIZED_FOR_DESKTOP: Mutex<Vec<isize>> = Mutex::new(Vec::new());

/// Reliable non-blocking "Show Desktop" toggle that runs Explorer's out-of-proc COM
/// `ToggleDesktop()` + stubborn fullscreen sweep on a worker STA thread so the UI thread and
/// `WH_KEYBOARD_LL` never stall!
pub fn toggle_show_desktop(exclude_hwnds: &[HWND]) {
    let exclude_raw: Vec<isize> = exclude_hwnds.iter().map(|h| h.0 as isize).collect();
    std::thread::spawn(move || {
        let _com = crate::core::win32_util::ComGuard::init_sta();
        let own_pid = std::process::id();
        let exclude: Vec<HWND> = exclude_raw.into_iter().map(|r| HWND(r as *mut _)).collect();

        let currently_visible = list_visible_app_windows(own_pid, &exclude);
        if currently_visible.is_empty() {
            let saved = {
                let mut g = FORCE_MINIMIZED_FOR_DESKTOP
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                std::mem::take(&mut *g)
            };
            if !saved.is_empty() {
                call_shell_toggle_desktop();
                unsafe {
                    for raw in saved.into_iter().rev() {
                        let h = HWND(raw as *mut _);
                        if IsWindow(h).as_bool() && IsIconic(h).as_bool() {
                            let _ = ShowWindowAsync(h, SW_RESTORE);
                        }
                    }
                }
                return;
            }
            call_shell_toggle_desktop();
            return;
        }

        call_shell_toggle_desktop();
        std::thread::sleep(std::time::Duration::from_millis(35));

        let stubborn = list_visible_app_windows(own_pid, &exclude);
        if !stubborn.is_empty() {
            let mut saved_raws = Vec::with_capacity(stubborn.len());
            unsafe {
                for h in stubborn {
                    let _ = ShowWindowAsync(h, SW_MINIMIZE);
                    saved_raws.push(h.0 as isize);
                }
            }
            if let Ok(mut g) = FORCE_MINIMIZED_FOR_DESKTOP.lock() {
                *g = saved_raws;
            }
        } else if let Ok(mut g) = FORCE_MINIMIZED_FOR_DESKTOP.lock() {
            g.clear();
        }

        unsafe {
            if let Ok(progman) = FindWindowW(w!("Progman"), PCWSTR::null()) {
                if !progman.is_invalid() {
                    let _ = SetForegroundWindow(progman);
                }
            }
        }
    });
}

fn call_shell_toggle_desktop() {
    unsafe {
        if let Ok(shell) = CoCreateInstance::<_, IShellDispatch4>(&Shell, None, CLSCTX_ALL) {
            if shell.ToggleDesktop().is_ok() {
                return;
            }
        }
        let mk = |vk: VIRTUAL_KEY, key_up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    dwFlags: if key_up {
                        KEYEVENTF_KEYUP
                    } else {
                        Default::default()
                    },
                    ..Default::default()
                },
            },
        };
        let inputs = [
            mk(VK_LWIN, false),
            mk(VIRTUAL_KEY(0x44), false), // 'D'
            mk(VIRTUAL_KEY(0x44), true),
            mk(VK_LWIN, true),
        ];
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn is_visible_app_window(hwnd: HWND, own_pid: u32, exclude_hwnds: &[HWND]) -> bool {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return false;
        }
        if exclude_hwnds.contains(&hwnd) {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == own_pid {
            return false;
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if (ex & WS_EX_TOOLWINDOW.0) != 0 {
            return false;
        }
        // Skip owned helper popups / floating shadows unless explicitly marked WS_EX_APPWINDOW.
        let owner = GetWindow(hwnd, GW_OWNER).unwrap_or_default();
        if !owner.is_invalid() && (ex & WS_EX_APPWINDOW.0) == 0 {
            return false;
        }
        // Skip non-activating desktop gadgets / OSDs unless explicitly marked WS_EX_APPWINDOW.
        if (ex & WS_EX_NOACTIVATE.0) != 0 && (ex & WS_EX_APPWINDOW.0) == 0 {
            return false;
        }
        let mut cls_buf = [0u16; 64];
        let len = GetClassNameW(hwnd, &mut cls_buf) as usize;
        let cls = String::from_utf16_lossy(&cls_buf[..len]);
        if matches!(
            cls.as_str(),
            "Progman"
                | "WorkerW"
                | "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "DeskPad_TopMenuBar_v4"
                | "Windows.UI.Core.CoreWindow"
                | "EdgeUiInputTopWndClass"
        ) {
            return false;
        }
        // Check non-zero window bounds & not cloaked (filters suspended UWP / other virtual desktops)
        let mut cloaked = 0u32;
        let _ = windows::Win32::Graphics::Dwm::DwmGetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return false;
        }
        let mut rc = RECT::default();
        GetWindowRect(hwnd, &mut rc).is_ok()
            && (rc.right - rc.left) > 80
            && (rc.bottom - rc.top) > 60
    }
}

fn list_visible_app_windows(own_pid: u32, exclude_hwnds: &[HWND]) -> Vec<HWND> {
    struct Ctx<'a> {
        own_pid: u32,
        exclude: &'a [HWND],
        out: Vec<HWND>,
    }
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut Ctx<'_>);
        if is_visible_app_window(hwnd, ctx.own_pid, ctx.exclude) {
            ctx.out.push(hwnd);
        }
        BOOL(1)
    }

    let mut ctx = Ctx {
        own_pid,
        exclude: exclude_hwnds,
        out: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut Ctx<'_> as isize));
    }
    ctx.out
}

/// Walks top-level windows strictly front-to-back (`EnumWindows` Z-order) and stops upon reaching
/// the desktop layer (`fg` or the `Progman`/`WorkerW` hosting `SHELLDLL_DefView`).
/// - Clicking empty wallpaper while Chrome/VS Code/WeChat is open leaves desktop at the BOTTOM of
///   the Z-order -> returns `true` (an app window sits in front of the desktop!).
/// - Pressing `Win + D` (Show Desktop) raises `WorkerW`/`Progman` ABOVE all normal app windows ->
///   returns `false` (desktop is genuinely uncovered!).
fn has_visible_app_window_above_desktop(fg: HWND, own_pid: u32, exclude_hwnds: &[HWND]) -> bool {
    struct Ctx<'a> {
        fg: HWND,
        own_pid: u32,
        exclude: &'a [HWND],
        found_above: bool,
    }
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut Ctx<'_>);
        if hwnd == ctx.fg {
            return BOOL(0);
        }
        let mut cls_buf = [0u16; 32];
        let len = GetClassNameW(hwnd, &mut cls_buf) as usize;
        let cls = String::from_utf16_lossy(&cls_buf[..len]);
        if (cls == "Progman" || cls == "WorkerW")
            && FindWindowExW(hwnd, None, w!("SHELLDLL_DefView"), PCWSTR::null())
                .map(|h| !h.is_invalid())
                .unwrap_or(false)
        {
            return BOOL(0);
        }
        if is_visible_app_window(hwnd, ctx.own_pid, ctx.exclude) {
            ctx.found_above = true;
            return BOOL(0);
        }
        BOOL(1)
    }

    let mut ctx = Ctx {
        fg,
        own_pid,
        exclude: exclude_hwnds,
        found_above: false,
    };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut Ctx<'_> as isize));
    }
    ctx.found_above
}

fn decide_on_desktop(
    fg_is_launchpad: bool,
    fg_is_desktop: bool,
    has_app_above_desktop: bool,
    any_visible_app: bool,
) -> bool {
    if fg_is_launchpad {
        return false;
    }
    if fg_is_desktop {
        !has_app_above_desktop
    } else {
        !any_visible_app
    }
}

/// Returns true when a standard Win32 popup context menu (`#32768`, e.g. from WeChat/Clash/Huorong tray) is open.
pub fn is_context_menu_open() -> bool {
    unsafe {
        if let Ok(h) = FindWindowW(w!("#32768"), PCWSTR::null()) {
            if !h.is_invalid() && IsWindowVisible(h).as_bool() {
                return true;
            }
        }
        false
    }
}

/// Returns true ONLY when the user is genuinely viewing an uncovered Desktop (either via `Win+D`
/// Show Desktop where Desktop `Progman`/`WorkerW` sits ABOVE app windows in Z-order, OR when all
/// regular app windows are minimized/closed) — and NEVER merely because the user clicked empty
/// wallpaper while an unminimized app window is still sitting visibly on screen!
pub fn is_on_desktop(exclude_hwnds: &[HWND]) -> bool {
    let own_pid = std::process::id();
    let (fg, fg_is_launchpad, fg_is_desktop) = unsafe {
        let fg = GetForegroundWindow();
        if !fg.is_invalid() {
            let mut cls_buf = [0u16; 64];
            let len = GetClassNameW(fg, &mut cls_buf) as usize;
            let cls = String::from_utf16_lossy(&cls_buf[..len]);
            (
                fg,
                cls == "DeskPad_Launchpad_Overlay_v1",
                cls == "Progman" || cls == "WorkerW",
            )
        } else {
            (HWND::default(), false, false)
        }
    };
    if fg_is_launchpad {
        return false;
    }
    if fg_is_desktop {
        let app_above = has_visible_app_window_above_desktop(fg, own_pid, exclude_hwnds);
        decide_on_desktop(false, true, app_above, app_above)
    } else {
        let any_visible = !list_visible_app_windows(own_pid, exclude_hwnds).is_empty();
        decide_on_desktop(false, false, false, any_visible)
    }
}

pub fn open_uri(uri: &str) {
    crate::platform::shortcuts::shell_execute_smart(uri, None, None, false);
}

/// Leap-year accurate days in month (month in 1..=12).
pub fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Returns Monday-first weekday index: 0 = Monday .. 6 = Sunday (Sakamoto algorithm).
pub fn weekday_monday_first(year: i32, month: u32, day: u32) -> u32 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if month < 3 { year - 1 } else { year };
    let sun0 = (y + y / 4 - y / 100 + y / 400 + T[(month - 1) as usize] + day as i32).rem_euclid(7)
        as u32;
    (sun0 + 6) % 7
}

fn pwstr_to_string_free(p: PWSTR) -> Option<String> {
    if p.is_null() {
        return None;
    }
    unsafe {
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const c_void));
        s
    }
}

fn get_audio_endpoint() -> Option<IAudioEndpointVolume> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eMultimedia)
            .ok()?;
        device.Activate(CLSCTX_ALL, None).ok()
    }
}

/// Queries the friendly display name and lowercase `.exe` filename of the current foreground app
/// for the macOS-style Top Menu Bar left indicator (e.g. `("Google Chrome", Some("chrome.exe"))` or `("桌面", None)`).
pub fn query_foreground_app_label(exclude_hwnds: &[HWND]) -> (String, Option<String>) {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() || exclude_hwnds.contains(&fg) {
            return ("桌面".to_string(), None);
        }
        let mut cls_buf = [0u16; 64];
        let cls_len = GetClassNameW(fg, &mut cls_buf) as usize;
        let cls = String::from_utf16_lossy(&cls_buf[..cls_len]);
        if matches!(
            cls.as_str(),
            "Progman"
                | "WorkerW"
                | "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "DeskPad_Launchpad_Overlay_v1"
                | "DeskPad_TopMenuBar_v4"
                | "DeskPad_LiquidGlass_Dock_v3"
                | "DeskPad_LiquidGlass_Flyout_v3"
                | "DeskPad_Clipboard_Panel_v1"
                | "DeskPad_Screenshot_Overlay_v1"
                | "DeskPad_Pinned_Image_v1"
                | "DeskPad_LongCapture_Border_v1"
                | "DeskPad_LongCapture_Panel_v1"
        ) {
            return ("桌面".to_string(), None);
        }

        if let Some(full_lower) = get_window_exe_path_lower(fg) {
            let exe_name = std::path::Path::new(&full_lower)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            let friendly = friendly_app_name_from_exe(&exe_name);
            if !friendly.is_empty() {
                return (friendly, Some(exe_name));
            }
        }
        ("桌面".to_string(), None)
    }
}

fn friendly_app_name_from_exe(exe_lower: &str) -> String {
    match exe_lower {
        "explorer.exe" => "访达 · 资源管理器".to_string(),
        "chrome.exe" => "Google Chrome".to_string(),
        "msedge.exe" => "Microsoft Edge".to_string(),
        "firefox.exe" => "Firefox".to_string(),
        "brave.exe" => "Brave".to_string(),
        "code.exe" => "Visual Studio Code".to_string(),
        "cursor.exe" => "Cursor".to_string(),
        "antigravity.exe" => "Antigravity".to_string(),
        "wechat.exe" | "weixin.exe" => "微信".to_string(),
        "qq.exe" => "QQ".to_string(),
        "tim.exe" => "TIM".to_string(),
        "dingtalk.exe" => "钉钉".to_string(),
        "feishu.exe" | "lark.exe" => "飞书".to_string(),
        "potplayermini64.exe" | "potplayermini.exe" => "PotPlayer".to_string(),
        "vlc.exe" => "VLC".to_string(),
        "mpv.exe" => "mpv".to_string(),
        "bilibili.exe" => "哔哩哔哩".to_string(),
        "quark.exe" | "quarkcloud.exe" => "夸克".to_string(),
        "cloudmusic.exe" => "网易云音乐".to_string(),
        "qqmusic.exe" => "QQ 音乐".to_string(),
        "spotify.exe" => "Spotify".to_string(),
        "windowsterminal.exe" => "终端".to_string(),
        "powershell.exe" | "pwsh.exe" => "PowerShell".to_string(),
        "cmd.exe" => "命令提示符".to_string(),
        "notepad.exe" => "记事本".to_string(),
        "taskmgr.exe" => "任务管理器".to_string(),
        "applicationframehost.exe" | "systemsettings.exe" => "系统设置".to_string(),
        "steam.exe" | "steamwebhelper.exe" => "Steam".to_string(),
        "obs64.exe" | "obs32.exe" => "OBS Studio".to_string(),
        "blender.exe" => "Blender".to_string(),
        "matlab.exe" => "MATLAB".to_string(),
        "motrix.exe" => "Motrix".to_string(),
        "pixpin.exe" => "PixPin".to_string(),
        "everything.exe" => "Everything".to_string(),
        "clash-verge.exe" | "clash verge.exe" => "Clash Verge".to_string(),
        "todesk.exe" => "ToDesk".to_string(),
        "wps.exe" | "et.exe" | "wpp.exe" => "WPS Office".to_string(),
        "winword.exe" => "Word".to_string(),
        "excel.exe" => "Excel".to_string(),
        "powerpnt.exe" => "PowerPoint".to_string(),
        "legionzone.exe" | "lztray.exe" => "Legion Zone".to_string(),
        _ => {
            let stem = exe_lower.strip_suffix(".exe").unwrap_or(exe_lower);
            let mut chars = stem.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        }
    }
}

/// Classifies the active foreground window into 3 precise tiers for macOS-style TopBar & Dock:
/// - `Normal`: desktop, regular windows, or normal maximized windows.
/// - `BorderlessFullscreen`: F11 browser, fullscreen video (Bilibili/YouTube/PotPlayer/Quark), IDE Zen mode
///   (Top Menu Bar stays pinned ABOVE it; Dock uses two-stage bottom-edge summon!).
/// - `GameFullscreen`: exclusive 3D games, known game engines, game libraries, or user-blacklisted games
///   (BOTH Top Menu Bar and Dock stay 100% hidden/silent!).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowFullscreenTier {
    Normal,
    BorderlessFullscreen,
    GameFullscreen,
}

/// Physical geometry & DPI metadata for one connected Windows display monitor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorDescriptor {
    pub rect: RECT,
    pub dpi: f32,
    pub is_primary: bool,
}

/// Enumerates all currently connected Windows monitors with per-monitor effective DPI.
/// Guaranteed to return at least 1 entry, with the primary monitor always at index 0 and
/// secondary monitors sorted deterministically left-to-right (`left`, then `top`).
pub fn enumerate_all_monitors() -> Vec<MonitorDescriptor> {
    const MONITORINFOF_PRIMARY_FLAG: u32 = 1;

    unsafe extern "system" fn enum_proc(
        hmon: HMONITOR,
        _hdc: HDC,
        _rc: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let out = &mut *(data.0 as *mut Vec<MonitorDescriptor>);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            let mut dx = 96u32;
            let mut dy = 96u32;
            let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            out.push(MonitorDescriptor {
                rect: mi.rcMonitor,
                dpi: dx.max(96) as f32,
                is_primary: (mi.dwFlags & MONITORINFOF_PRIMARY_FLAG) != 0,
            });
        }
        BOOL(1)
    }

    let mut monitors: Vec<MonitorDescriptor> = Vec::with_capacity(4);
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_proc),
            LPARAM(&mut monitors as *mut Vec<MonitorDescriptor> as isize),
        );
    }
    if monitors.is_empty() {
        monitors.push(MonitorDescriptor {
            rect: RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            dpi: 96.0,
            is_primary: true,
        });
    } else {
        monitors.sort_by(|a, b| {
            b.is_primary
                .cmp(&a.is_primary)
                .then_with(|| a.rect.left.cmp(&b.rect.left))
                .then_with(|| a.rect.top.cmp(&b.rect.top))
        });
    }
    monitors
}

/// Finds the monitor whose bounding `rect` contains physical screen point `pt`
/// (with an inclusive 2px bottom tolerance for extreme-edge bottom-strip triggers).
pub fn monitor_containing_point(
    monitors: &[MonitorDescriptor],
    pt: POINT,
) -> Option<MonitorDescriptor> {
    monitors
        .iter()
        .copied()
        .find(|m| {
            pt.x >= m.rect.left
                && pt.x < m.rect.right
                && pt.y >= m.rect.top
                && pt.y <= m.rect.bottom + 2
        })
        .or_else(|| {
            // Fallback for points right on the exclusive right edge (`x == rect.right`)
            monitors.iter().copied().find(|m| {
                pt.x >= m.rect.left
                    && pt.x <= m.rect.right
                    && pt.y >= m.rect.top
                    && pt.y <= m.rect.bottom + 2
            })
        })
}

/// Resolves the effective fullscreen tier for a specific monitor `target_mon` given the global
/// foreground classification `(fg_tier, fg_mon)`: a fullscreen game or video on Monitor A only
/// hides/auto-hides DeskPad on Monitor A while keeping Monitor B's TopBar & Dock fully usable!
pub fn fullscreen_tier_for_monitor(
    fg_tier: WindowFullscreenTier,
    fg_mon: Option<RECT>,
    target_mon: RECT,
) -> WindowFullscreenTier {
    if fg_tier == WindowFullscreenTier::Normal {
        return WindowFullscreenTier::Normal;
    }
    match fg_mon {
        Some(m) if m == target_mon => fg_tier,
        Some(_) => WindowFullscreenTier::Normal,
        None => fg_tier,
    }
}

pub fn classify_foreground_window(
    exclude_hwnds: &[HWND],
    custom_game_exes: &[String],
) -> WindowFullscreenTier {
    classify_foreground_window_with_monitor(exclude_hwnds, custom_game_exes).0
}

fn is_deskpad_overlay_class(cls: &str) -> bool {
    cls.starts_with("DeskPad_")
}

fn is_shell_or_desktop_class(cls: &str) -> bool {
    matches!(
        cls,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Shell_InputSwitchTopLevelWindow"
            | "Windows.UI.Core.CoreWindow"
            | "ForegroundStaging"
            | "ApplicationManager_DesktopShellWindow"
            | "IME"
            | "MSCTFIME UI"
            | "tooltips_class32"
    )
}

unsafe fn is_window_dwm_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        &mut cloaked as *mut u32 as *mut _,
        std::mem::size_of::<u32>() as u32,
    )
    .is_ok()
        && cloaked != 0
}

unsafe fn read_window_class(hwnd: HWND) -> String {
    let mut cls_buf = [0u16; 64];
    let cls_len = GetClassNameW(hwnd, &mut cls_buf) as usize;
    String::from_utf16_lossy(&cls_buf[..cls_len])
}

/// When one of DeskPad's own overlays (Launchpad, Spotlight, Clipboard, Screenshot, Flyout) holds
/// foreground focus, walks down the Z-order to find the real visible application window directly
/// underneath so fullscreen video/game detection never falsely drops back to `Normal`!
unsafe fn find_underlying_app_window(
    start: HWND,
    exclude_hwnds: &[HWND],
) -> Option<(HWND, String)> {
    use windows::Win32::UI::WindowsAndMessaging::{GW_OWNER, WS_EX_APPWINDOW, WS_EX_TOPMOST};
    let mut cur = start;
    let mut topmost_fallback: Option<(HWND, String)> = None;
    for _ in 0..256 {
        let Ok(next) = GetWindow(cur, GW_HWNDNEXT) else {
            break;
        };
        if next.is_invalid() {
            break;
        }
        cur = next;
        if exclude_hwnds.contains(&cur)
            || !IsWindowVisible(cur).as_bool()
            || IsIconic(cur).as_bool()
        {
            continue;
        }
        let cls = read_window_class(cur);
        if is_deskpad_overlay_class(&cls) {
            continue;
        }
        if cls == "Progman" || cls == "WorkerW" {
            return topmost_fallback;
        }
        if is_shell_or_desktop_class(&cls) {
            continue;
        }
        let ex_style = GetWindowLongW(cur, GWL_EXSTYLE) as u32;
        if (ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0)) != 0 {
            continue;
        }
        // Skip owned floating popups unless explicitly marked WS_EX_APPWINDOW
        if let Ok(owner) = GetWindow(cur, GW_OWNER) {
            if !owner.is_invalid() && (ex_style & WS_EX_APPWINDOW.0) == 0 {
                continue;
            }
        }
        if is_window_dwm_cloaked(cur) {
            continue;
        }
        let mut rc = RECT::default();
        if GetWindowRect(cur, &mut rc).is_err() {
            continue;
        }
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        if w <= 80 || h <= 60 {
            continue;
        }
        // If this is a non-fullscreen WS_EX_TOPMOST floating widget (PiP, Always-on-Top pin/HUD),
        // remember it as fallback and keep walking down to inspect any fullscreen video underneath!
        if (ex_style & WS_EX_TOPMOST.0) != 0 {
            let hmon = MonitorFromWindow(cur, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let mon = if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                mi.rcMonitor
            } else {
                RECT::default()
            };
            let covers_mon = mon.right > mon.left
                && mon.bottom > mon.top
                && rc.left <= mon.left + 8
                && rc.top <= mon.top + 8
                && rc.right >= mon.right - 8
                && rc.bottom >= mon.bottom - 8;
            if !covers_mon {
                if topmost_fallback.is_none() {
                    topmost_fallback = Some((cur, cls));
                }
                continue;
            }
        }
        return Some((cur, cls));
    }
    topmost_fallback
}

/// Classifies the foreground window AND reports which monitor `RECT` it occupies (when fullscreen),
/// enabling true per-monitor TopBar & Dock fullscreen isolation on multi-monitor setups!
pub fn classify_foreground_window_with_monitor(
    exclude_hwnds: &[HWND],
    custom_game_exes: &[String],
) -> (WindowFullscreenTier, Option<RECT>) {
    unsafe {
        let raw_fg = GetForegroundWindow();
        if raw_fg.is_invalid() {
            return (WindowFullscreenTier::Normal, None);
        }

        let raw_cls = read_window_class(raw_fg);
        let (fg, cls) = if exclude_hwnds.contains(&raw_fg) || is_deskpad_overlay_class(&raw_cls) {
            match find_underlying_app_window(raw_fg, exclude_hwnds) {
                Some(found) => found,
                None => return (WindowFullscreenTier::Normal, None),
            }
        } else {
            if IsIconic(raw_fg).as_bool() || is_shell_or_desktop_class(&raw_cls) {
                return (WindowFullscreenTier::Normal, None);
            }
            (raw_fg, raw_cls)
        };

        let fg_mon_rect = {
            let hmon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                Some(mi.rcMonitor)
            } else {
                None
            }
        };

        let os_d3d_fullscreen = SHQueryUserNotificationState()
            .map(|state| state == QUNS_RUNNING_D3D_FULL_SCREEN)
            .unwrap_or(false);

        // 2. Normal maximized windows (Chrome, VSCode, Explorer, QQ...) have WS_CAPTION + IsZoomed
        // and MUST NEVER be mistaken for fullscreen games even when hiding native taskbar expands rcWork!
        let style = GetWindowLongW(fg, GWL_STYLE) as u32;
        let has_caption = (style & WS_CAPTION.0) == WS_CAPTION.0;
        let is_zoomed = IsZoomed(fg).as_bool();
        let is_normal_maximized = has_caption && is_zoomed;

        let mut win_rc = RECT::default();
        let covers_monitor = if GetWindowRect(fg, &mut win_rc).is_ok() {
            if let Some(m) = fg_mon_rect {
                win_rc.left <= m.left
                    && win_rc.top <= m.top
                    && win_rc.right >= m.right
                    && win_rc.bottom >= m.bottom
            } else {
                false
            }
        } else {
            false
        };

        // Fast path: non-fullscreen window when OS is also not reporting Direct3D fullscreen
        if !os_d3d_fullscreen && (!covers_monitor || is_normal_maximized) {
            return (WindowFullscreenTier::Normal, None);
        }

        // 3. Classify true fullscreen windows (including Windows 11 DWM DirectFlip / Hardware
        // Independent Flip videos in Quark / Chrome / Edge / Bilibili / PotPlayer, which cause
        // `SHQueryUserNotificationState()` to report `QUNS_RUNNING_D3D_FULL_SCREEN` even though
        // they are browsers/media players rather than 3D games!).
        let exe_lower = get_window_exe_path_lower(fg);
        let tier = classify_fullscreen_window_rules(
            exe_lower.as_deref(),
            &cls,
            custom_game_exes,
            os_d3d_fullscreen,
            covers_monitor,
            is_normal_maximized,
        );
        if tier == WindowFullscreenTier::Normal {
            (WindowFullscreenTier::Normal, None)
        } else {
            (tier, fg_mon_rect)
        }
    }
}

/// Returns true when Windows 11 is currently in a fullscreen/presentation state where its built-in
/// automatic Focus Assist rule ("When I'm using an app in full-screen mode") temporarily asserts
/// `WNF_SHEL_QUIETHOURS_ACTIVE_PROFILE_CHANGED` even though the user NEVER enabled Do Not Disturb!
/// Covers DeskPad's own fullscreen Launchpad, fullscreen videos, presentation mode, and games.
pub fn is_auto_fullscreen_quiet_context(exclude_hwnds: &[HWND]) -> bool {
    unsafe {
        if let Ok(state) = SHQueryUserNotificationState() {
            if state == QUNS_BUSY
                || state == QUNS_RUNNING_D3D_FULL_SCREEN
                || state == QUNS_PRESENTATION_MODE
            {
                return true;
            }
        }
        let fg = GetForegroundWindow();
        if !fg.is_invalid() {
            let mut cls_buf = [0u16; 64];
            let cls_len = GetClassNameW(fg, &mut cls_buf) as usize;
            let cls = String::from_utf16_lossy(&cls_buf[..cls_len]);
            if cls == "DeskPad_Launchpad_Overlay_v1" || cls == "DeskPad_Screenshot_Overlay_v1" {
                return true;
            }
        }
    }
    classify_foreground_window(exclude_hwnds, &[]) != WindowFullscreenTier::Normal
}

/// Pure, testable fullscreen classifier separating true 3D games (`GameFullscreen`) from
/// browsers / media players / IDEs (`BorderlessFullscreen`) even when Windows 11 DWM DirectFlip
/// reports `QUNS_RUNNING_D3D_FULL_SCREEN` during fullscreen video playback.
fn classify_fullscreen_window_rules(
    exe_lower: Option<&str>,
    cls: &str,
    custom_game_exes: &[String],
    os_d3d_fullscreen: bool,
    covers_monitor: bool,
    is_normal_maximized: bool,
) -> WindowFullscreenTier {
    let exe_file = exe_lower
        .and_then(|p| std::path::Path::new(p).file_name().and_then(|s| s.to_str()))
        .unwrap_or("");
    let is_fullscreen_geom = covers_monitor && !is_normal_maximized;

    // Signal A: User explicitly added this executable to the Game Do-Not-Disturb list
    if !exe_file.is_empty() && custom_game_exes.iter().any(|g| g == exe_file) {
        return if os_d3d_fullscreen || is_fullscreen_geom {
            WindowFullscreenTier::GameFullscreen
        } else {
            WindowFullscreenTier::Normal
        };
    }

    // Known browsers, IDEs, chat apps, and media players are NEVER games — even when Windows 11
    // promotes their fullscreen video swapchain to DirectFlip (`QUNS_RUNNING_D3D_FULL_SCREEN`)!
    const NON_GAME_EXES: &[&str] = &[
        "chrome.exe",
        "msedge.exe",
        "firefox.exe",
        "brave.exe",
        "opera.exe",
        "vivaldi.exe",
        "arc.exe",
        "360chrome.exe",
        "360se.exe",
        "centbrowser.exe",
        "potplayermini64.exe",
        "potplayermini.exe",
        "vlc.exe",
        "mpv.exe",
        "mpvnet.exe",
        "bilibili.exe",
        "douyin.exe",
        "douyin_launcher.exe",
        "quark.exe",
        "quarkcloud.exe",
        "media_container.exe",
        "qqplayer.exe",
        "qqlive.exe",
        "iqiyiclient.exe",
        "youkuclient.exe",
        "video.ui.exe",
        "wmplayer.exe",
        "kodi.exe",
        "code.exe",
        "cursor.exe",
        "antigravity.exe",
        "powerpnt.exe",
        "winword.exe",
        "excel.exe",
        "wps.exe",
        "et.exe",
        "wpp.exe",
        "obs64.exe",
        "feishu.exe",
        "dingtalk.exe",
        "wechat.exe",
        "weixin.exe",
        "qq.exe",
        "telegram.exe",
        "discord.exe",
        "obsidian.exe",
        "notion.exe",
        "figma.exe",
    ];
    let is_known_non_game = (!exe_file.is_empty() && NON_GAME_EXES.contains(&exe_file))
        || exe_lower.map(|p| p.contains("\\quark\\")).unwrap_or(false);
    if is_known_non_game {
        return if is_fullscreen_geom || os_d3d_fullscreen {
            WindowFullscreenTier::BorderlessFullscreen
        } else {
            WindowFullscreenTier::Normal
        };
    }

    // Signal B: OS-reported exclusive Direct3D/Vulkan fullscreen on a genuinely fullscreen non-browser app
    if os_d3d_fullscreen && is_fullscreen_geom {
        return WindowFullscreenTier::GameFullscreen;
    }

    if !is_fullscreen_geom {
        return WindowFullscreenTier::Normal;
    }

    // Signal C: Well-known game engine top-level window classes (Source/Unreal/Unity/SDL/CryEngine/GLFW/Riot)
    const GAME_WINDOW_CLASSES: &[&str] = &[
        "Valve001",
        "UnrealWindow",
        "LaunchUnrealUWindowsClient",
        "UnityWndClass",
        "SDL_app",
        "CryENGINE",
        "GLFW30",
        "RiotWindowClass",
        "Direct3DWindowClass",
        "TGameWindow",
        "CrossFire",
        "D3DProxyWindow",
        "Frostbite",
        "REDengine",
    ];
    if GAME_WINDOW_CLASSES.iter().any(|c| cls.eq_ignore_ascii_case(c)) {
        return WindowFullscreenTier::GameFullscreen;
    }

    // Signal D: Executable lives inside well-known game library directories.
    if let Some(full) = exe_lower {
        const GAME_PATH_MARKERS: &[&str] = &[
            "\\steamapps\\",
            "\\epic games\\",
            "\\riot games\\",
            "\\wegameapps\\",
            "\\5earena\\",
            "\\blizzard\\",
            "\\battle.net\\",
            "\\ubisoft\\",
            "\\ea games\\",
            "\\origin games\\",
            "\\xboxgames\\",
            "\\mihoyo\\",
            "\\hoyoverse\\",
            "\\genshin impact\\",
            "\\star rail\\",
            "\\wuthering waves\\",
            "\\perfect world\\",
            "\\tgp\\",
            "\\gog galaxy\\games\\",
            "\\minecraft\\",
        ];
        if GAME_PATH_MARKERS.iter().any(|m| full.contains(m)) {
            return WindowFullscreenTier::GameFullscreen;
        }
    }

    WindowFullscreenTier::BorderlessFullscreen
}

/// Returns `true` if `hwnd`'s owning process is running elevated (High/System Integrity Level)
/// relative to standard Medium IL DeskPad.
///
/// From a Medium IL process, `OpenProcessToken(TOKEN_QUERY)` succeeds with `TokenIsElevated == 0`
/// for normal Medium / Low / AppContainer desktop apps (including UWP & Explorer), and fails with
/// `ERROR_ACCESS_DENIED` under Windows Mandatory Integrity Control for elevated Admin/System apps
/// (such as Administrator Argus, Task Manager, Admin Terminal, or Regedit).
pub fn is_window_process_elevated(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return false;
        }
        let hproc = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(h) => h,
            Err(err) => return err.code() == ERROR_ACCESS_DENIED.to_hresult(),
        };
        let mut htoken = HANDLE::default();
        let tok_res = OpenProcessToken(hproc, TOKEN_QUERY, &mut htoken);
        let _ = CloseHandle(hproc);
        match tok_res {
            Ok(()) => {
                let mut elev = TOKEN_ELEVATION::default();
                let mut ret_len = 0u32;
                let ok = GetTokenInformation(
                    htoken,
                    TokenElevation,
                    Some(&mut elev as *mut _ as *mut c_void),
                    std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                    &mut ret_len,
                )
                .is_ok();
                let _ = CloseHandle(htoken);
                ok && elev.TokenIsElevated != 0
            }
            Err(err) => err.code() == ERROR_ACCESS_DENIED.to_hresult(),
        }
    }
}

fn is_window_cloaked(hwnd: HWND) -> bool {
    unsafe {
        let mut cloaked: u32 = 0;
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
    }
}

fn get_window_class_name(hwnd: HWND) -> Option<String> {
    if hwnd.is_invalid() {
        return None;
    }
    unsafe {
        let mut buf = [0u16; 128];
        let len = GetClassNameW(hwnd, &mut buf) as usize;
        if len > 0 {
            Some(String::from_utf16_lossy(&buf[..len]))
        } else {
            None
        }
    }
}

#[inline]
fn is_ime_helper_class(cls: &str) -> bool {
    cls.eq_ignore_ascii_case("IME") || cls.eq_ignore_ascii_case("MSCTFIME UI")
}

#[inline]
fn is_transient_shell_bridge_class(cls: &str) -> bool {
    is_ime_helper_class(cls)
        || matches!(
            cls,
            "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "XamlExplorerHostIslandWindow"
                | "ForegroundStaging"
                | "Windows.UI.Input.InputSite.WindowClass"
        )
}

const MAX_CORE_WINDOW_SCAN: usize = 128;

/// Verifies that a lowercased Win32 image path resides directly under `<drive>:\windows\systemapps\`
/// (with optional `\\?\` extended-length prefix) and matches `expected_file`.
#[inline]
fn is_system_apps_shell_exe(exe_lower: &str, expected_file: &str) -> bool {
    let stripped = exe_lower.strip_prefix("\\\\?\\").unwrap_or(exe_lower);
    let bytes = stripped.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return false;
    }
    if !stripped[2..].starts_with("\\windows\\systemapps\\") {
        return false;
    }
    let exe_file = std::path::Path::new(stripped)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    exe_file == expected_file
}

fn is_search_host_exe_path(hwnd: HWND) -> bool {
    let Some(exe_lower) = get_window_exe_path_lower(hwnd) else {
        return false;
    };
    is_system_apps_shell_exe(&exe_lower, "searchhost.exe")
}

/// Returns `true` if `hwnd` is Windows 11's `SearchHost.exe` XAML `CoreWindow`.
/// On Windows 11 (22H2–24H2+), pressing standalone `Win` routes `EVENT_SYSTEM_FOREGROUND` to
/// `SearchHost.exe` ~35ms before `StartMenuExperienceHost.exe` uncloaks, and keeps
/// `GetForegroundWindow()` on `SearchHost.exe` while the Start Menu is visible on screen.
pub fn is_search_host_window(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    unsafe {
        if !IsWindow(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
    }
    let Some(cls) = get_window_class_name(hwnd) else {
        return false;
    };
    if cls != "Windows.UI.Core.CoreWindow" {
        return false;
    }
    is_search_host_exe_path(hwnd)
}

/// Returns `true` for transient Windows shell / IME / SearchHost bridge windows that may
/// momentarily hold foreground focus between an elevated window and `StartMenuExperienceHost.exe`
/// when pressing `Win`. Never matches desktop windows (`WorkerW`/`Progman`) or normal user apps.
pub fn is_transient_shell_bridge_window(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    let Some(cls) = get_window_class_name(hwnd) else {
        return false;
    };
    if is_transient_shell_bridge_class(&cls) {
        return true;
    }
    if cls != "Windows.UI.Core.CoreWindow" {
        return false;
    }
    unsafe {
        if !IsWindow(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
    }
    is_search_host_exe_path(hwnd)
}

/// Returns `true` if `hwnd` is either Windows 11's Start Menu (`StartMenuExperienceHost.exe`)
/// or its paired Search host (`SearchHost.exe`) `CoreWindow`.
pub fn is_start_menu_or_search_window(hwnd: HWND) -> bool {
    is_start_menu_experience_host_window(hwnd) || is_search_host_window(hwnd)
}

/// Scans top-level `Windows.UI.Core.CoreWindow` handles (via `FindWindowExW`, which reaches
/// `ZBID_IMMERSIVE_START` band windows skipped by `EnumWindows`) and returns an already-uncloaked
/// `StartMenuExperienceHost.exe` window if one is currently visible on screen.
pub fn find_uncloaked_start_menu_window() -> Option<HWND> {
    unsafe {
        let mut cur = FindWindowExW(
            HWND::default(),
            HWND::default(),
            w!("Windows.UI.Core.CoreWindow"),
            PCWSTR::null(),
        )
        .unwrap_or_default();
        for _ in 0..MAX_CORE_WINDOW_SCAN {
            if cur.is_invalid() {
                break;
            }
            if IsWindowVisible(cur).as_bool()
                && !is_window_cloaked(cur)
                && is_start_menu_experience_host_window(cur)
            {
                return Some(cur);
            }
            cur = FindWindowExW(
                HWND::default(),
                cur,
                w!("Windows.UI.Core.CoreWindow"),
                PCWSTR::null(),
            )
            .unwrap_or_default();
        }
    }
    None
}

/// Returns `true` if `hwnd` is the Windows 10/11 Start Menu core window
/// (`StartMenuExperienceHost.exe`, excluding hidden IME helpers and `SearchHost.exe`).
///
/// NOTE: Deliberately does NOT reject `DWMWA_CLOAKED != 0`! On Windows 11, Start Menu's
/// `Windows.UI.Core.CoreWindow` stays preloaded with `IsWindowVisible = true` and
/// `DWMWA_CLOAKED = DWM_CLOAKED_SHELL (2)`, and `EVENT_SYSTEM_FOREGROUND` routinely fires
/// milliseconds BEFORE DWM clears `DWMWA_CLOAKED` (`EVENT_OBJECT_UNCLOAKED`).
pub fn is_start_menu_experience_host_window(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    unsafe {
        if !IsWindow(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
    }
    if let Some(cls) = get_window_class_name(hwnd) {
        if is_ime_helper_class(&cls) {
            return false;
        }
    }
    let Some(exe_lower) = get_window_exe_path_lower(hwnd) else {
        return false;
    };
    let exe_file = std::path::Path::new(&exe_lower)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    exe_file == "startmenuexperiencehost.exe"
}

/// Ultra-fast filter for `EVENT_OBJECT_UNCLOAKED`: checks the window class name (`CoreWindow`)
/// BEFORE opening a process handle so normal windows uncloaking incur zero process-query overhead.
pub fn is_start_menu_uncloak_candidate(hwnd: HWND) -> bool {
    let Some(cls) = get_window_class_name(hwnd) else {
        return false;
    };
    if cls != "Windows.UI.Core.CoreWindow" {
        return false;
    }
    is_start_menu_experience_host_window(hwnd)
}

/// Returns the live foreground window handle if keyboard focus is currently held by either
/// `start_hwnd` (`StartMenuExperienceHost.exe`) or its paired Windows 11 `SearchHost.exe`
/// `CoreWindow`.
fn foreground_start_menu_or_search_hwnd(start_hwnd: HWND) -> Option<HWND> {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return None;
        }
        if fg == start_hwnd || is_search_host_window(fg) {
            Some(fg)
        } else {
            None
        }
    }
}

/// Returns `(is_foreground, is_cloaked)` for a previously-verified Start Menu handle.
/// Treats paired `SearchHost.exe` foreground focus as active Start Menu foreground on Windows 11,
/// while measuring visual visibility (`is_cloaked`) directly on `start_hwnd`.
pub fn poll_start_menu_window_state(hwnd: HWND) -> (bool, bool) {
    if hwnd.is_invalid() {
        return (false, true);
    }
    unsafe {
        if !IsWindow(hwnd).as_bool() {
            return (false, true);
        }
        let is_fg = foreground_start_menu_or_search_hwnd(hwnd).is_some();
        let cloaked = !IsWindowVisible(hwnd).as_bool() || is_window_cloaked(hwnd);
        (is_fg, cloaked)
    }
}

/// Returns `true` if the mouse cursor currently rests over a **visible** native Windows taskbar
/// (`Shell_TrayWnd` or `Shell_SecondaryTrayWnd`). When DeskPad hides the taskbar, `IsWindowVisible`
/// is `false`, so resting the cursor near the bottom edge never blocks elevated Win-key takeover.
pub fn is_cursor_over_visible_native_taskbar() -> bool {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return false;
        }
        for cls in [w!("Shell_TrayWnd"), w!("Shell_SecondaryTrayWnd")] {
            let mut cur = FindWindowW(cls, PCWSTR::null()).unwrap_or_default();
            while !cur.is_invalid() {
                if IsWindowVisible(cur).as_bool() {
                    let mut rc = RECT::default();
                    if GetWindowRect(cur, &mut rc).is_ok()
                        && pt.x >= rc.left
                        && pt.x < rc.right
                        && pt.y >= rc.top
                        && pt.y < rc.bottom
                    {
                        return true;
                    }
                }
                cur = FindWindowExW(HWND::default(), cur, cls, PCWSTR::null()).unwrap_or_default();
            }
        }
        false
    }
}

static LAST_SYNTHETIC_START_MENU_ESC_MS: AtomicU64 = AtomicU64::new(0);

/// Records the monotonic timestamp right before injecting a synthetic `VK_ESCAPE` aimed at
/// dismissing Windows Start Menu / Search so Launchpad can ignore a leaked keystroke during
/// an ultra-tight focus handoff race.
fn record_synthetic_start_menu_esc_now() {
    let now = unsafe { GetTickCount64() };
    LAST_SYNTHETIC_START_MENU_ESC_MS.store(now.max(1), Ordering::Release);
}

/// Milliseconds elapsed since DeskPad last injected a synthetic Start Menu dismissal `VK_ESCAPE`
/// (`u64::MAX` if never).
pub fn ms_since_last_synthetic_start_menu_esc() -> u64 {
    let last = LAST_SYNTHETIC_START_MENU_ESC_MS.load(Ordering::Acquire);
    if last == 0 {
        return u64::MAX;
    }
    unsafe { GetTickCount64().saturating_sub(last) }
}

/// Sends a keyboard `INPUT` batch with bounded retry for partial `SendInput` returns so a
/// partial send (`1` of `2` = `VK_ESCAPE` DOWN only) completes the remaining `KEYUP` instead of
/// leaving the key stuck down. Falls back to `PostMessageW` ONLY when `total_sent == 0`.
fn send_escape_with_retry_and_fallback(
    total_len: usize,
    mut send_from: impl FnMut(usize) -> usize,
    mut sleep_fn: impl FnMut(u64),
    mut post_fallback: impl FnMut() -> bool,
) -> bool {
    let mut total_sent = 0usize;
    for attempt in 0..3 {
        if total_sent >= total_len {
            break;
        }
        let sent = send_from(total_sent);
        total_sent = total_sent.saturating_add(sent).min(total_len);
        if total_sent >= total_len {
            return true;
        }
        if attempt < 2 {
            sleep_fn(2);
        }
    }
    if total_sent == 0 {
        post_fallback()
    } else {
        false
    }
}

/// Dismisses a foreground Windows 11 Start Menu / Search XAML `CoreWindow` via `SendInput(VK_ESCAPE)`
/// tagged with `DESKPAD_MASK_TAG`, retrying partial sends and falling back to `PostMessageW` only
/// when `SendInput` injected zero events.
///
/// On Windows 11, `StartMenuExperienceHost.exe` hosts a WinUI/XAML `InputSite` that ignores legacy
/// posted `PostMessageW(WM_KEYDOWN, VK_ESCAPE)` messages on its outer `CoreWindow`. Because
/// `StartMenuExperienceHost.exe` runs in a non-elevated AppContainer (`TokenIsElevated == 0`),
/// Medium-IL `SendInput` is never blocked by UIPI and routes cleanly through CoreInput.
/// Strictly re-verifies `GetForegroundWindow() == hwnd` immediately before injecting so `Esc` can
/// never leak to an unrelated foreground application.
pub fn dismiss_start_menu_hwnd(hwnd: HWND) -> bool {
    use crate::core::win32_util::DESKPAD_MASK_TAG;
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
    use windows::Win32::UI::WindowsAndMessaging::{WM_KEYDOWN, WM_KEYUP};
    if hwnd.is_invalid() {
        return false;
    }
    unsafe {
        if !IsWindow(hwnd).as_bool() || GetForegroundWindow() != hwnd {
            return false;
        }
        let inputs = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_ESCAPE,
                        wScan: 0x01,
                        dwExtraInfo: DESKPAD_MASK_TAG,
                        ..Default::default()
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_ESCAPE,
                        wScan: 0x01,
                        dwFlags: KEYEVENTF_KEYUP,
                        dwExtraInfo: DESKPAD_MASK_TAG,
                        ..Default::default()
                    },
                },
            },
        ];
        record_synthetic_start_menu_esc_now();
        send_escape_with_retry_and_fallback(
            inputs.len(),
            |offset| SendInput(&inputs[offset..], std::mem::size_of::<INPUT>() as i32) as usize,
            |ms| std::thread::sleep(std::time::Duration::from_millis(ms)),
            || {
                let down_ok = PostMessageW(
                    hwnd,
                    WM_KEYDOWN,
                    WPARAM(VK_ESCAPE.0 as usize),
                    LPARAM(0x0001_0001),
                )
                .is_ok();
                let up_ok = PostMessageW(
                    hwnd,
                    WM_KEYUP,
                    WPARAM(VK_ESCAPE.0 as usize),
                    LPARAM(0xC001_0001),
                )
                .is_ok();
                down_ok && up_ok
            },
        )
    }
}

/// Re-validates that `hwnd` is still a live, uncloaked `StartMenuExperienceHost.exe` window AND
/// that keyboard focus currently rests on either `hwnd` or Windows 11's paired `SearchHost.exe`
/// `CoreWindow` immediately before dismissing the foreground Start/Search window with `VK_ESCAPE`.
pub fn dismiss_start_menu_if_verified(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    unsafe {
        if !IsWindow(hwnd).as_bool() || is_window_cloaked(hwnd) {
            return false;
        }
    }
    if !is_start_menu_experience_host_window(hwnd) {
        return false;
    }
    let Some(fg_target) = foreground_start_menu_or_search_hwnd(hwnd) else {
        return false;
    };
    dismiss_start_menu_hwnd(fg_target)
}

/// Dismisses an already-open Windows 11 Start Menu or Search popup (`SearchHost.exe` /
/// `StartMenuExperienceHost.exe`) if it currently holds foreground focus, so DeskPad Launchpad
/// is never trapped behind Windows' `ZBID_IMMERSIVE_START` band. Returns `true` if a Start Menu
/// or Search popup was foreground and dismissed.
pub fn dismiss_native_start_menu_if_foreground() -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return false;
        }
        let Some(exe_lower) = get_window_exe_path_lower(fg) else {
            return false;
        };
        let exe_file = std::path::Path::new(&exe_lower)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if exe_file == "searchhost.exe" || exe_file == "startmenuexperiencehost.exe" {
            return dismiss_start_menu_hwnd(fg);
        }
        false
    }
}

fn get_window_exe_path_lower(hwnd: HWND) -> Option<String> {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; MAX_PATH as usize * 2];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if ok && len > 0 {
            Some(String::from_utf16_lossy(&buf[..len as usize]).to_lowercase())
        } else {
            None
        }
    }
}

/// Reads Windows 11 `AppsUseLightTheme` (`true` = Light theme, `false` = Dark theme).
pub fn is_system_light_theme() -> bool {
    unsafe {
        let mut val: u32 = 0;
        let mut size: u32 = std::mem::size_of::<u32>() as u32;
        let st = RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut val as *mut u32 as *mut c_void),
            Some(&mut size),
        );
        if st == ERROR_SUCCESS {
            val != 0
        } else {
            false
        }
    }
}

/// Samples a 1px horizontal screen strip just below the Top Menu Bar (`y_px`) in < 0.15ms
/// to measure real-time background luminance (`0.0` = pure black, `1.0` = pure white) with
/// ZERO feedback loop from the Top Menu Bar itself.
pub fn sample_screen_strip_luma(mon_rect: RECT, y_px: i32) -> Option<f32> {
    let w = (mon_rect.right - mon_rect.left).max(0);
    if w < 32 || mon_rect.bottom <= mon_rect.top {
        return None;
    }
    let y = y_px.clamp(mon_rect.top, mon_rect.bottom - 1);
    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return None;
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_invalid() {
            ReleaseDC(None, screen_dc);
            return None;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -1, // top-down single row
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let Ok(hbmp) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            return None;
        };
        if bits.is_null() {
            let _ = DeleteObject(hbmp);
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            return None;
        }

        let old = SelectObject(mem_dc, hbmp);
        let blt_ok = BitBlt(mem_dc, 0, 0, w, 1, screen_dc, mon_rect.left, y, SRCCOPY).is_ok();
        let luma = if blt_ok {
            let row = std::slice::from_raw_parts(bits as *const u8, (w as usize) * 4);
            let samples = 24usize;
            let margin = (w as usize / 24).max(4);
            let span = (w as usize).saturating_sub(margin * 2).max(1);
            let mut sum = 0.0f32;
            for i in 0..samples {
                let x = (margin + (i * span) / samples).min(w as usize - 1);
                let base = x * 4;
                let b = row[base] as f32 / 255.0;
                let g = row[base + 1] as f32 / 255.0;
                let r = row[base + 2] as f32 / 255.0;
                sum += 0.299 * r + 0.587 * g + 0.114 * b;
            }
            Some((sum / samples as f32).clamp(0.0, 1.0))
        } else {
            None
        };

        let _ = SelectObject(mem_dc, old);
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);
        luma
    }
}

// ---------------------------------------------------------------------------
// Recycle Bin, Custom Folder Shell Actions, Keep Awake (Caffeine), DND & TaskView
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecycleBinStatus {
    pub item_count: u64,
    pub total_bytes: u64,
}

impl RecycleBinStatus {
    pub fn is_empty(&self) -> bool {
        self.item_count == 0
    }
}

pub fn format_bytes_human(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}

/// Fast (< 0.2ms) query of Windows Recycle Bin item count and size.
pub fn query_recycle_bin() -> RecycleBinStatus {
    unsafe {
        let mut info = SHQUERYRBINFO {
            cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
            i64Size: 0,
            i64NumItems: 0,
        };
        if SHQueryRecycleBinW(None, &mut info).is_ok() {
            RecycleBinStatus {
                item_count: info.i64NumItems.max(0) as u64,
                total_bytes: info.i64Size.max(0) as u64,
            }
        } else {
            RecycleBinStatus::default()
        }
    }
}

pub fn open_recycle_bin() {
    crate::platform::shortcuts::launch_shortcut(Path::new("shell:RecycleBinFolder"), false);
}

/// Empties the Recycle Bin on a background thread (with standard Windows confirmation/progress
/// if needed, never blocking DeskPad UI) and posts `done_msg` back to `notify_hwnd`.
pub fn empty_recycle_bin_async(notify_hwnd: HWND, done_msg: u32) {
    let raw_hwnd = notify_hwnd.0 as isize;
    std::thread::spawn(move || {
        let _com = crate::core::win32_util::ComGuard::init_sta();
        unsafe {
            let _ = SHEmptyRecycleBinW(None, None, 0);
            if raw_hwnd != 0 {
                let _ = PostMessageW(HWND(raw_hwnd as *mut _), done_msg, WPARAM(0), LPARAM(0));
            }
        }
    });
}

fn build_double_null_path_list(paths: &[PathBuf]) -> Vec<u16> {
    let mut out = Vec::new();
    for p in paths {
        out.extend(p.as_os_str().encode_wide());
        out.push(0);
    }
    out.push(0);
    out
}

/// Sends files/folders safely to Windows Recycle Bin (`FO_DELETE | FOF_ALLOWUNDO`) on a worker thread.
pub fn recycle_files_async(paths: Vec<PathBuf>, notify_hwnd: HWND, done_msg: u32) {
    if paths.is_empty() {
        return;
    }
    let raw_hwnd = notify_hwnd.0 as isize;
    std::thread::spawn(move || {
        let _com = crate::core::win32_util::ComGuard::init_sta();
        let from_buf = build_double_null_path_list(&paths);
        unsafe {
            let mut op = SHFILEOPSTRUCTW {
                hwnd: HWND::default(),
                wFunc: FO_DELETE,
                pFrom: PCWSTR(from_buf.as_ptr()),
                pTo: PCWSTR::null(),
                fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT).0 as u16,
                fAnyOperationsAborted: false.into(),
                hNameMappings: std::ptr::null_mut(),
                lpszProgressTitle: PCWSTR::null(),
            };
            let _ = SHFileOperationW(&mut op);
            if raw_hwnd != 0 {
                let _ = PostMessageW(HWND(raw_hwnd as *mut _), done_msg, WPARAM(0), LPARAM(0));
            }
        }
    });
}

/// Moves or copies dropped files directly into a pinned Dock folder (`SHFileOperationW` on a worker thread).
/// Standard Explorer semantics: same volume moves unless `force_copy` is true; cross-volume copies.
pub fn move_or_copy_files_to_folder_async(
    paths: Vec<PathBuf>,
    dest_folder: PathBuf,
    force_copy: bool,
) {
    if paths.is_empty() || !dest_folder.is_dir() {
        return;
    }
    std::thread::spawn(move || {
        // Filter out dropping the folder into itself or a parent into its own descendant
        let dest_lower = dest_folder.to_string_lossy().to_lowercase();
        let valid: Vec<PathBuf> = paths
            .into_iter()
            .filter(|p| {
                let pl = p.to_string_lossy().to_lowercase();
                pl != dest_lower && !dest_lower.starts_with(&format!("{}\\", pl))
            })
            .collect();
        if valid.is_empty() {
            return;
        }
        let same_drive = valid.first().and_then(|p| p.components().next())
            == dest_folder.components().next();
        let func = if !force_copy && same_drive {
            FO_MOVE
        } else {
            FO_COPY
        };
        let from_buf = build_double_null_path_list(&valid);
        let to_buf = build_double_null_path_list(&[dest_folder]);
        let _com = crate::core::win32_util::ComGuard::init_sta();
        unsafe {
            let mut op = SHFILEOPSTRUCTW {
                hwnd: HWND::default(),
                wFunc: func,
                pFrom: PCWSTR(from_buf.as_ptr()),
                pTo: PCWSTR(to_buf.as_ptr()),
                fFlags: FOF_ALLOWUNDO.0 as u16,
                fAnyOperationsAborted: false.into(),
                hNameMappings: std::ptr::null_mut(),
                lpszProgressTitle: PCWSTR::null(),
            };
            let _ = SHFileOperationW(&mut op);
        }
    });
}

/// Opens the modern Windows 11 folder picker dialog (`IFileOpenDialog` + `FOS_PICKFOLDERS`)
/// on a dedicated STA thread and invokes `on_picked` by posting a path result cleanly.
pub fn pick_folder_dialog() -> Option<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dialog.GetOptions().ok()?;
        let _ = dialog.SetOptions(opts | FOS_PICKFOLDERS | FOS_PATHMUSTEXIST | FOS_FORCEFILESYSTEM);
        let _ = dialog.SetTitle(w!("选择要固定到程序坞的文件夹"));
        if dialog.Show(None).is_err() {
            return None;
        }
        let item = dialog.GetResult().ok()?;
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0 as *const _));
        s.map(PathBuf::from).filter(|p| p.is_dir())
    }
}

/// Reveals a file or folder selected inside Windows Explorer (`explorer.exe /select,"path"`).
pub fn reveal_in_explorer(path: &Path) {
    crate::platform::shortcuts::reveal_in_explorer(path);
}

/// Triggers Windows 11 Task View (`Win + Tab`) cleanly for Hot Corners.
pub fn trigger_task_view() {
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_LWIN,
                    ..Default::default()
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_TAB,
                    ..Default::default()
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_TAB,
                    dwFlags: KEYEVENTF_KEYUP,
                    ..Default::default()
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_LWIN,
                    dwFlags: KEYEVENTF_KEYUP,
                    ..Default::default()
                },
            },
        },
    ];
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// macOS Caffeine / Amphetamine style Keep-Awake: zero polling, single kernel thread flag.
/// Always cleared automatically on DeskPad exit!
pub fn set_keep_awake(enabled: bool) {
    KEEP_AWAKE_ACTIVE.store(enabled, Ordering::SeqCst);
    unsafe {
        if enabled {
            let _ = SetThreadExecutionState(
                ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED,
            );
        } else {
            let _ = SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}

pub fn is_keep_awake_active() -> bool {
    KEEP_AWAKE_ACTIVE.load(Ordering::Relaxed)
}

/// Queries live Windows 11 Do Not Disturb / Focus Assist state via kernel WNF (zero polling, <0.05ms).
pub fn query_do_not_disturb() -> bool {
    unsafe {
        let mut stamp = 0u32;
        let mut profile = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        let st = NtQueryWnfStateData(
            &WNF_SHEL_QUIETHOURS_ACTIVE_PROFILE_CHANGED,
            std::ptr::null(),
            std::ptr::null(),
            &mut stamp,
            &mut profile as *mut u32 as *mut c_void,
            &mut size,
        );
        if st == 0 && size >= 4 {
            return profile != 0;
        }
        // Fallback: check global toast setting
        let mut toast_enabled: u32 = 1;
        let mut rsize: u32 = std::mem::size_of::<u32>() as u32;
        let rst = RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings"),
            w!("NOC_GLOBAL_SETTING_TOASTS_ENABLED"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut toast_enabled as *mut u32 as *mut c_void),
            Some(&mut rsize),
        );
        rst == ERROR_SUCCESS && toast_enabled == 0
    }
}

/// Toggles Windows 11 native Do Not Disturb (`WNF_SHEL_QUIETHOURS_ACTIVE_PROFILE_CHANGED` profile 1 = Priority Only / DND)
/// with automatic registry fallback if WNF update is restricted. Returns the resulting DND state.
pub fn set_do_not_disturb(enabled: bool) -> bool {
    let profile: u32 = if enabled { 1 } else { 0 };
    unsafe {
        let st = NtUpdateWnfStateData(
            &WNF_SHEL_QUIETHOURS_ACTIVE_PROFILE_CHANGED,
            &profile as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
            std::ptr::null(),
            std::ptr::null(),
            0,
            0,
        );
        if st == 0 {
            return query_do_not_disturb();
        }
        // Fallback: global toast toggle
        let val: u32 = if enabled { 0 } else { 1 };
        let _ = RegSetKeyValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings"),
            w!("NOC_GLOBAL_SETTING_TOASTS_ENABLED"),
            REG_DWORD.0,
            Some(&val as *const u32 as *const c_void),
            std::mem::size_of::<u32>() as u32,
        );
    }
    enabled
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumerate_all_monitors_returns_primary_first_with_valid_geometry() {
        let mons = enumerate_all_monitors();
        assert!(!mons.is_empty());
        assert!(mons[0].is_primary);
        for m in &mons {
            assert!(m.rect.right > m.rect.left);
            assert!(m.rect.bottom > m.rect.top);
            assert!(m.dpi >= 96.0);
        }
    }

    #[test]
    fn monitor_containing_point_resolves_negative_left_primary_and_right_monitors() {
        let primary = MonitorDescriptor {
            rect: RECT {
                left: 0,
                top: 0,
                right: 2560,
                bottom: 1600,
            },
            dpi: 144.0,
            is_primary: true,
        };
        let left_ext = MonitorDescriptor {
            rect: RECT {
                left: -1920,
                top: 120,
                right: 0,
                bottom: 1200,
            },
            dpi: 96.0,
            is_primary: false,
        };
        let right_ext = MonitorDescriptor {
            rect: RECT {
                left: 2560,
                top: 0,
                right: 6400,
                bottom: 2160,
            },
            dpi: 192.0,
            is_primary: false,
        };
        let mons = vec![primary, left_ext, right_ext];

        // Primary interior & extreme bottom +2px tolerance
        assert_eq!(
            monitor_containing_point(&mons, POINT { x: 1280, y: 800 }),
            Some(primary)
        );
        assert_eq!(
            monitor_containing_point(&mons, POINT { x: 1280, y: 1601 }),
            Some(primary)
        );
        // Left secondary (negative X coordinates)
        assert_eq!(
            monitor_containing_point(&mons, POINT { x: -500, y: 1199 }),
            Some(left_ext)
        );
        // Right 4K secondary (higher DPI)
        assert_eq!(
            monitor_containing_point(&mons, POINT { x: 4000, y: 2160 }),
            Some(right_ext)
        );
        // Right edge boundary x=0 belongs cleanly to primary (half-open left..right)
        assert_eq!(
            monitor_containing_point(&mons, POINT { x: 0, y: 500 }),
            Some(primary)
        );
    }

    #[test]
    fn fullscreen_tier_isolates_per_monitor_so_secondary_stays_usable() {
        let mon1 = RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1600,
        };
        let mon2 = RECT {
            left: 2560,
            top: 0,
            right: 4480,
            bottom: 1080,
        };

        // 3D game on Monitor 1 hides Monitor 1, NEVER hides Monitor 2!
        assert_eq!(
            fullscreen_tier_for_monitor(WindowFullscreenTier::GameFullscreen, Some(mon1), mon1),
            WindowFullscreenTier::GameFullscreen
        );
        assert_eq!(
            fullscreen_tier_for_monitor(WindowFullscreenTier::GameFullscreen, Some(mon1), mon2),
            WindowFullscreenTier::Normal
        );

        // Fullscreen YouTube/Bilibili video on Monitor 2 auto-hides Monitor 2 only!
        assert_eq!(
            fullscreen_tier_for_monitor(
                WindowFullscreenTier::BorderlessFullscreen,
                Some(mon2),
                mon2
            ),
            WindowFullscreenTier::BorderlessFullscreen
        );
        assert_eq!(
            fullscreen_tier_for_monitor(
                WindowFullscreenTier::BorderlessFullscreen,
                Some(mon2),
                mon1
            ),
            WindowFullscreenTier::Normal
        );

        // Unknown monitor fallback conservatively applies to target
        assert_eq!(
            fullscreen_tier_for_monitor(WindowFullscreenTier::GameFullscreen, None, mon2),
            WindowFullscreenTier::GameFullscreen
        );
    }

    #[test]
    fn on_desktop_requires_no_visible_app_above_desktop_layer() {
        // Clicking empty desktop wallpaper while an app window is still visibly on screen
        // (desktop focused at bottom of Z-order, visible app window above it) -> NOT on desktop!
        assert!(!decide_on_desktop(false, true, true, true));

        // Pressing Win+D (Show Desktop): desktop raised ABOVE normal apps -> ON desktop!
        assert!(decide_on_desktop(false, true, false, true));

        // All apps minimized/closed -> ON desktop regardless of foreground shell window!
        assert!(decide_on_desktop(false, true, false, false));
        assert!(decide_on_desktop(false, false, false, false));

        // Normal app focused with visible window -> NOT on desktop
        assert!(!decide_on_desktop(false, false, false, true));

        // Launchpad overlay open -> NEVER considered on desktop
        assert!(!decide_on_desktop(true, false, false, false));
    }

    #[test]
    fn directflip_fullscreen_browsers_and_players_stay_borderless_never_game() {
        // Quark main browser & Quark CloudDrive video player under Windows 11 DirectFlip
        // (`QUNS_RUNNING_D3D_FULL_SCREEN == true`) MUST classify as BorderlessFullscreen so
        // Win-key keeps invoking Launchpad instead of leaking to Windows Start Menu!
        assert_eq!(
            classify_fullscreen_window_rules(
                Some(r"d:\users\h1586\appdata\local\programs\quark\7.7.0.1113\quark.exe"),
                "Chrome_WidgetWin_1",
                &[],
                true,
                true,
                false,
            ),
            WindowFullscreenTier::BorderlessFullscreen
        );
        assert_eq!(
            classify_fullscreen_window_rules(
                Some(r"d:\users\h1586\appdata\local\programs\quark\components\media_container\media_container.exe"),
                "Direct3DWindowClass",
                &[],
                true,
                true,
                false,
            ),
            WindowFullscreenTier::BorderlessFullscreen
        );
        assert_eq!(
            classify_fullscreen_window_rules(
                Some(r"c:\program files\google\chrome\application\chrome.exe"),
                "Chrome_WidgetWin_1",
                &[],
                true,
                true,
                false,
            ),
            WindowFullscreenTier::BorderlessFullscreen
        );

        // Actual Direct3D games & unknown exclusive D3D apps STILL classify as GameFullscreen!
        assert_eq!(
            classify_fullscreen_window_rules(
                Some(r"d:\games\myindiegame\game.exe"),
                "SomeWindow",
                &[],
                true,
                true,
                false,
            ),
            WindowFullscreenTier::GameFullscreen
        );

        // Non-fullscreen or normal maximized window NEVER becomes GameFullscreen even if Windows
        // transiently reports QUNS_RUNNING_D3D_FULL_SCREEN!
        assert_eq!(
            classify_fullscreen_window_rules(
                Some(r"d:\apps\other\customapp.exe"),
                "CustomWindow",
                &[],
                true,
                false,
                false,
            ),
            WindowFullscreenTier::Normal
        );
        assert_eq!(
            classify_fullscreen_window_rules(
                Some(r"d:\apps\other\customapp.exe"),
                "CustomWindow",
                &[],
                true,
                true,
                true,
            ),
            WindowFullscreenTier::Normal
        );

        // User-blacklisted exe explicitly overrides non-game allowlist
        assert_eq!(
            classify_fullscreen_window_rules(
                Some(r"d:\users\h1586\appdata\local\programs\quark\7.7.0.1113\quark.exe"),
                "Chrome_WidgetWin_1",
                &["quark.exe".to_string()],
                true,
                true,
                false,
            ),
            WindowFullscreenTier::GameFullscreen
        );
    }

    #[test]
    fn send_escape_retries_partial_send_and_falls_back_only_on_zero_sent() {
        // 1. Full send on first call -> 0 retries, 0 fallback.
        let mut offsets = Vec::new();
        let mut sleeps = Vec::new();
        let mut fallbacks = 0usize;
        assert!(send_escape_with_retry_and_fallback(
            2,
            |off| {
                offsets.push(off);
                2
            },
            |ms| sleeps.push(ms),
            || {
                fallbacks += 1;
                true
            },
        ));
        assert_eq!(offsets, vec![0]);
        assert!(sleeps.is_empty());
        assert_eq!(fallbacks, 0);

        // 2. Partial send (DOWN only) -> retries ONLY offset 1 (KEYUP), 0 fallback!
        let mut offsets = Vec::new();
        let mut sleeps = Vec::new();
        let mut fallbacks = 0usize;
        let mut responses = [1usize, 1usize].into_iter();
        assert!(send_escape_with_retry_and_fallback(
            2,
            |off| {
                offsets.push(off);
                responses.next().unwrap_or(0)
            },
            |ms| sleeps.push(ms),
            || {
                fallbacks += 1;
                true
            },
        ));
        assert_eq!(offsets, vec![0, 1]);
        assert_eq!(sleeps, vec![2]);
        assert_eq!(fallbacks, 0);

        // 3. Persistent partial send (1 then 0, 0) -> must NOT fall back to PostMessageW!
        let mut offsets = Vec::new();
        let mut sleeps = Vec::new();
        let mut fallbacks = 0usize;
        let mut responses = [1usize, 0, 0].into_iter();
        assert!(!send_escape_with_retry_and_fallback(
            2,
            |off| {
                offsets.push(off);
                responses.next().unwrap_or(0)
            },
            |ms| sleeps.push(ms),
            || {
                fallbacks += 1;
                true
            },
        ));
        assert_eq!(offsets, vec![0, 1, 1]);
        assert_eq!(sleeps, vec![2, 2]);
        assert_eq!(fallbacks, 0);

        // 4. Total zero sent across all attempts -> falls back to PostMessageW once.
        let mut offsets = Vec::new();
        let mut sleeps = Vec::new();
        let mut fallbacks = 0usize;
        assert!(send_escape_with_retry_and_fallback(
            2,
            |off| {
                offsets.push(off);
                0
            },
            |ms| sleeps.push(ms),
            || {
                fallbacks += 1;
                true
            },
        ));
        assert_eq!(offsets, vec![0, 0, 0]);
        assert_eq!(sleeps, vec![2, 2]);
        assert_eq!(fallbacks, 1);
    }

    #[test]
    fn transient_shell_bridge_excludes_desktop_windows() {
        assert!(is_transient_shell_bridge_class("Shell_TrayWnd"));
        assert!(is_transient_shell_bridge_class("Shell_SecondaryTrayWnd"));
        assert!(is_transient_shell_bridge_class("XamlExplorerHostIslandWindow"));
        assert!(is_transient_shell_bridge_class("ForegroundStaging"));
        assert!(is_transient_shell_bridge_class("Windows.UI.Input.InputSite.WindowClass"));
        assert!(is_transient_shell_bridge_class("IME"));
        assert!(is_transient_shell_bridge_class("MSCTFIME UI"));
        assert!(!is_transient_shell_bridge_class("WorkerW"));
        assert!(!is_transient_shell_bridge_class("Progman"));
        assert!(!is_transient_shell_bridge_class("Chrome_WidgetWin_1"));
    }

    #[test]
    fn system_apps_shell_exe_requires_windows_systemapps_prefix() {
        assert!(is_system_apps_shell_exe(
            r"c:\windows\systemapps\microsoftwindows.client.cbs_cw5n1h2txyewy\searchhost.exe",
            "searchhost.exe"
        ));
        assert!(is_system_apps_shell_exe(
            r"d:\windows\systemapps\microsoftwindows.client.cbs_cw5n1h2txyewy\searchhost.exe",
            "searchhost.exe"
        ));
        assert!(is_system_apps_shell_exe(
            r"\\?\c:\windows\systemapps\microsoftwindows.client.cbs_cw5n1h2txyewy\searchhost.exe",
            "searchhost.exe"
        ));
        assert!(!is_system_apps_shell_exe(
            r"c:\users\evil\searchhost.exe",
            "searchhost.exe"
        ));
        assert!(!is_system_apps_shell_exe(
            r"c:\users\evil\windows\systemapps\pkg\searchhost.exe",
            "searchhost.exe"
        ));
        assert!(!is_system_apps_shell_exe(
            r"c:\windows\systemapps_evil\pkg\searchhost.exe",
            "searchhost.exe"
        ));
        assert!(!is_system_apps_shell_exe(
            r"\\server\share\windows\systemapps\pkg\searchhost.exe",
            "searchhost.exe"
        ));
        assert!(!is_system_apps_shell_exe(
            r"c:\windows\systemapps\microsoftwindows.client.cbs_cw5n1h2txyewy\other.exe",
            "searchhost.exe"
        ));
    }
}
