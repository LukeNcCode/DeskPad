use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::core::{w, BSTR, PCWSTR, VARIANT};
use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitors, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR,
    GetPhysicalMonitorsFromHMONITOR, PHYSICAL_MONITOR, SetMonitorBrightness,
};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    CoInitializeSecurity, CoSetProxyBlanket, CoUninitialize, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
    RPC_C_AUTHN_LEVEL_DEFAULT, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Wmi::{
    IWbemClassObject, IWbemLocator, IWbemServices, WBEM_FLAG_FORWARD_ONLY,
    WBEM_FLAG_RETURN_IMMEDIATELY, WbemLocator,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

const RPC_C_AUTHN_WINNT: u32 = 10;
const RPC_C_AUTHZ_NONE: u32 = 0;
const WMI_NEXT_TIMEOUT_MS: i32 = 5_000;

/// Posted to `dock_hwnd` whenever an async brightness query or set finishes.
pub const WM_BRIGHTNESS_UPDATED: u32 = WM_APP + 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrightnessBackend {
    WmiInternal {
        instance_name: String,
        method_rel_path: String,
    },
    DdcExternal {
        monitor_index: usize,
    },
}

#[derive(Debug, Clone)]
pub struct MonitorBrightnessInfo {
    pub label: String,
    pub percent: u8,
    pub backend: BrightnessBackend,
}

#[derive(Debug, Clone, Default)]
pub struct BrightnessSnapshot {
    pub available: bool,
    pub percent: u8,
    pub monitors: Vec<MonitorBrightnessInfo>,
}

static SNAPSHOT_CACHE: OnceLock<Mutex<BrightnessSnapshot>> = OnceLock::new();
static REFRESH_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static SETTER_RUNNING: AtomicBool = AtomicBool::new(false);
static SETTER_GEN: AtomicU64 = AtomicU64::new(1);
/// Encodes `(target_idx_plus_1 << 8) | percent` where `target_idx_plus_1 == 0` means "all monitors".
/// `-1` means no pending write.
static PENDING_SET: AtomicI32 = AtomicI32::new(-1);

struct AtomicFlagGuard(&'static AtomicBool);
impl Drop for AtomicFlagGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn cache() -> &'static Mutex<BrightnessSnapshot> {
    SNAPSHOT_CACHE.get_or_init(|| Mutex::new(BrightnessSnapshot::default()))
}

pub fn get_cached_snapshot() -> BrightnessSnapshot {
    cache()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

/// Immediately updates the cached brightness percentage for snappy optimistic UI while WMI/DDC runs.
pub fn optimistic_update(target_idx: Option<usize>, percent: u8) -> BrightnessSnapshot {
    SETTER_GEN.fetch_add(1, Ordering::SeqCst);
    let pct = percent.min(100);
    if let Ok(mut g) = cache().lock() {
        match target_idx {
            Some(i) => {
                if let Some(m) = g.monitors.get_mut(i) {
                    m.percent = pct;
                }
                if i == 0 {
                    g.percent = pct;
                }
            }
            None => {
                g.percent = pct;
                for m in &mut g.monitors {
                    m.percent = pct;
                }
            }
        }
        return g.clone();
    }
    BrightnessSnapshot::default()
}

/// Non-blocking refresh of internal laptop display (WMI) + external DDC/CI monitors.
pub fn request_async_refresh(notify_hwnd: HWND) {
    if REFRESH_IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let gen_before = SETTER_GEN.load(Ordering::Acquire);
    let raw_hwnd = notify_hwnd.0 as isize;
    std::thread::spawn(move || {
        let _guard = AtomicFlagGuard(&REFRESH_IN_FLIGHT);
        let snap = query_brightness_sync();
        let setter_busy = SETTER_GEN.load(Ordering::Acquire) != gen_before
            || SETTER_RUNNING.load(Ordering::Acquire)
            || PENDING_SET.load(Ordering::Acquire) >= 0;
        if let Ok(mut g) = cache().lock() {
            if !setter_busy {
                *g = snap;
            } else if g.monitors.is_empty() && !snap.monitors.is_empty() {
                let keep_pct = g.percent;
                *g = snap;
                g.percent = keep_pct;
                for m in &mut g.monitors {
                    m.percent = keep_pct;
                }
            }
        }
        post_updated(raw_hwnd);
    });
}

/// Coalesced non-blocking brightness setter: rapid slider drags collapse cleanly to the latest value
/// so WMI/DDC never builds up a backlog!
pub fn set_brightness_async(target_idx: Option<usize>, percent: u8, notify_hwnd: HWND) {
    let pct = percent.min(100);
    let _ = optimistic_update(target_idx, pct);
    let idx_code = target_idx.map(|i| (i + 1) as i32).unwrap_or(0);
    let encoded = (idx_code << 8) | (pct as i32);
    PENDING_SET.store(encoded, Ordering::SeqCst);

    if SETTER_RUNNING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let raw_hwnd = notify_hwnd.0 as isize;
    std::thread::spawn(move || {
        let mut guard = Some(AtomicFlagGuard(&SETTER_RUNNING));
        loop {
            loop {
                let job = PENDING_SET.swap(-1, Ordering::SeqCst);
                if job < 0 {
                    break;
                }
                let pct = (job & 0xFF).clamp(0, 100) as u8;
                let idx_code = (job >> 8) as usize;
                let target = if idx_code == 0 { None } else { Some(idx_code - 1) };

                let monitors = get_cached_snapshot().monitors;
                match target {
                    Some(i) => {
                        if let Some(m) = monitors.get(i) {
                            let _ = apply_monitor_brightness(&m.backend, pct);
                        }
                    }
                    None => {
                        if monitors.is_empty() {
                            // Lazy discover on first wheel/slider use
                            let discovered = query_brightness_sync();
                            for m in &discovered.monitors {
                                let _ = apply_monitor_brightness(&m.backend, pct);
                            }
                            if let Ok(mut g) = cache().lock() {
                                *g = discovered;
                                g.percent = pct;
                                for m in &mut g.monitors {
                                    m.percent = pct;
                                }
                            }
                        } else {
                            for m in &monitors {
                                let _ = apply_monitor_brightness(&m.backend, pct);
                            }
                        }
                    }
                }
            }
            drop(guard.take());
            // Re-enter cleanly in-place if a fresh slider drag arrived right before clearing
            // `SETTER_RUNNING` — NEVER clobber `PENDING_SET` or `SNAPSHOT_CACHE` with a stale value!
            if PENDING_SET.load(Ordering::SeqCst) >= 0
                && SETTER_RUNNING
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                guard = Some(AtomicFlagGuard(&SETTER_RUNNING));
                continue;
            }
            break;
        }
        post_updated(raw_hwnd);
    });
}

fn post_updated(raw_hwnd: isize) {
    if raw_hwnd != 0 {
        unsafe {
            let _ = PostMessageW(
                HWND(raw_hwnd as *mut _),
                WM_BRIGHTNESS_UPDATED,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

/// Synchronously queries internal laptop panel (WMI) + external DDC/CI monitors.
pub fn query_brightness_sync() -> BrightnessSnapshot {
    let mut monitors = Vec::new();

    // 1. Internal laptop display(s) via native COM WMI (zero PowerShell spawning, < 5ms)
    for (i, (inst, rel_path, pct)) in query_wmi_brightness().into_iter().enumerate() {
        let label = if i == 0 {
            "内置显示器".to_string()
        } else {
            format!("内置显示器 {}", i + 1)
        };
        monitors.push(MonitorBrightnessInfo {
            label,
            percent: pct.min(100),
            backend: BrightnessBackend::WmiInternal {
                instance_name: inst,
                method_rel_path: rel_path,
            },
        });
    }

    // 2. External monitor(s) via native Win32 Dxva2 DDC/CI
    for (idx, desc, pct) in query_ddc_monitors() {
        let clean = desc.trim();
        let label = if clean.is_empty() || clean.eq_ignore_ascii_case("Generic PnP Monitor") {
            format!("外接显示器 {}", idx + 1)
        } else {
            clean.to_string()
        };
        monitors.push(MonitorBrightnessInfo {
            label,
            percent: pct.min(100),
            backend: BrightnessBackend::DdcExternal { monitor_index: idx },
        });
    }

    let available = !monitors.is_empty();
    let percent = monitors.first().map(|m| m.percent).unwrap_or(100);
    BrightnessSnapshot {
        available,
        percent,
        monitors,
    }
}

fn apply_monitor_brightness(backend: &BrightnessBackend, percent: u8) -> bool {
    match backend {
        BrightnessBackend::WmiInternal {
            instance_name,
            method_rel_path,
        } => set_wmi_brightness(instance_name, method_rel_path, percent),
        BrightnessBackend::DdcExternal { monitor_index } => {
            set_ddc_brightness(*monitor_index, percent)
        }
    }
}

fn connect_wmi_root() -> Option<IWbemServices> {
    unsafe {
        let _ = CoInitializeSecurity(
            None,
            -1,
            None,
            None,
            RPC_C_AUTHN_LEVEL_DEFAULT,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
            None,
        );
        let locator: IWbemLocator =
            CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).ok()?;
        let ns = BSTR::from("ROOT\\WMI");
        let empty = BSTR::new();
        let svc = locator
            .ConnectServer(&ns, &empty, &empty, &empty, 0, &empty, None)
            .ok()?;
        let _ = CoSetProxyBlanket(
            &svc,
            RPC_C_AUTHN_WINNT,
            RPC_C_AUTHZ_NONE,
            PCWSTR::null(),
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        );
        Some(svc)
    }
}

fn query_wmi_brightness() -> Vec<(String, String, u8)> {
    let mut out = Vec::new();
    unsafe {
        let com_hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let should_uninit = com_hr.is_ok();

        if let Some(svc) = connect_wmi_root() {
            // Query exact __RELPATH of WmiMonitorBrightnessMethods instances so ExecMethod never
            // suffers from WMI object-path quoting/escaping quirks (0x80041002 WBEM_E_NOT_FOUND)!
            let mut method_paths: std::collections::HashMap<String, String> =
                std::collections::HashMap::new();
            let lang = BSTR::from("WQL");
            let q_methods = BSTR::from("SELECT * FROM WmiMonitorBrightnessMethods");
            if let Ok(en) = svc.ExecQuery(
                &lang,
                &q_methods,
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            ) {
                loop {
                    let mut objs: [Option<IWbemClassObject>; 1] = [None];
                    let mut returned = 0u32;
                    if en.Next(WMI_NEXT_TIMEOUT_MS, &mut objs, &mut returned).is_err() || returned == 0 {
                        break;
                    }
                    if let Some(obj) = objs[0].take() {
                        let mut v_inst = VARIANT::default();
                        let mut v_rel = VARIANT::default();
                        if obj
                            .Get(w!("InstanceName"), 0, &mut v_inst, None, None)
                            .is_ok()
                            && obj.Get(w!("__RELPATH"), 0, &mut v_rel, None, None).is_ok()
                        {
                            let inst = v_inst.to_string();
                            let rel = v_rel.to_string();
                            if !inst.is_empty() && !rel.is_empty() {
                                method_paths.insert(inst, rel);
                            }
                        }
                    }
                }
            }

            let query = BSTR::from("SELECT InstanceName, CurrentBrightness FROM WmiMonitorBrightness");
            if let Ok(enumerator) = svc.ExecQuery(
                &lang,
                &query,
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            ) {
                loop {
                    let mut objs: [Option<IWbemClassObject>; 1] = [None];
                    let mut returned = 0u32;
                    let hr = enumerator.Next(WMI_NEXT_TIMEOUT_MS, &mut objs, &mut returned);
                    if hr.is_err() || returned == 0 {
                        break;
                    }
                    if let Some(obj) = objs[0].take() {
                        let mut v_inst = VARIANT::default();
                        let mut v_pct = VARIANT::default();
                        let ok_inst = obj
                            .Get(w!("InstanceName"), 0, &mut v_inst, None, None)
                            .is_ok();
                        let ok_pct = obj
                            .Get(w!("CurrentBrightness"), 0, &mut v_pct, None, None)
                            .is_ok();
                        if ok_inst && ok_pct {
                            let inst_str = v_inst.to_string();
                            let pct = variant_to_u8(&v_pct);
                            if !inst_str.is_empty() {
                                if let Some(p) = pct {
                                    let rel = method_paths
                                        .get(&inst_str)
                                        .cloned()
                                        .unwrap_or_else(|| {
                                            format!(
                                                "WmiMonitorBrightnessMethods.InstanceName=\"{}\"",
                                                escape_wmi_path_value(&inst_str)
                                            )
                                        });
                                    out.push((inst_str, rel, p));
                                }
                            }
                        }
                    }
                }
            }
        }

        if should_uninit {
            CoUninitialize();
        }
    }
    out
}

fn variant_to_u8(v: &VARIANT) -> Option<u8> {
    if let Ok(n) = i32::try_from(v) {
        return Some(n.clamp(0, 100) as u8);
    }
    if let Ok(n) = u32::try_from(v) {
        return Some(n.min(100) as u8);
    }
    if let Ok(n) = i16::try_from(v) {
        return Some(n.clamp(0, 100) as u8);
    }
    if let Ok(n) = u16::try_from(v) {
        return Some(n.min(100) as u8);
    }
    v.to_string().trim().parse::<u8>().ok().map(|b| b.min(100))
}

fn escape_wmi_path_value(raw: &str) -> String {
    raw.replace('\\', "\\\\").replace('"', "\\\"")
}

fn set_wmi_brightness_res(
    instance_name: &str,
    method_rel_path: &str,
    percent: u8,
) -> Result<(), String> {
    unsafe {
        let com_hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let should_uninit = com_hr.is_ok();

        let res = (|| -> Result<(), String> {
            let svc = connect_wmi_root().ok_or_else(|| "connect_wmi_root failed".to_string())?;
            let cls_name = BSTR::from("WmiMonitorBrightnessMethods");
            let mut cls_obj: Option<IWbemClassObject> = None;
            svc.GetObject(&cls_name, Default::default(), None, Some(&mut cls_obj), None)
                .map_err(|e| format!("GetObject failed: {:?}", e))?;
            let cls = cls_obj.ok_or_else(|| "GetObject returned None".to_string())?;

            let mut in_sig: Option<IWbemClassObject> = None;
            cls.GetMethod(w!("WmiSetBrightness"), 0, &mut in_sig, std::ptr::null_mut())
                .map_err(|e| format!("GetMethod failed: {:?}", e))?;
            let sig = in_sig.ok_or_else(|| "GetMethod returned None".to_string())?;

            let in_params = sig
                .SpawnInstance(0)
                .map_err(|e| format!("SpawnInstance failed: {:?}", e))?;

            // CRITICAL WMI COM rule: CIM_UINT32 MUST be passed as VT_I4 (i32), NOT VT_UI4 (u32),
            // otherwise IWbemClassObject::Put rejects it with WBEM_E_TYPE_MISMATCH (0x80041005)!
            let v_timeout = VARIANT::from(0i32);
            in_params
                .Put(w!("Timeout"), 0, &v_timeout, 0)
                .map_err(|e| format!("Put(Timeout) failed: {:?}", e))?;

            let pct = percent.min(100);
            let v_bright = VARIANT::from(pct);
            if in_params.Put(w!("Brightness"), 0, &v_bright, 0).is_err() {
                let v_bright_i4 = VARIANT::from(pct as i32);
                in_params
                    .Put(w!("Brightness"), 0, &v_bright_i4, 0)
                    .map_err(|e| format!("Put(Brightness) failed: {:?}", e))?;
            }

            let obj_path_str = if !method_rel_path.is_empty() {
                method_rel_path.to_string()
            } else {
                format!(
                    "WmiMonitorBrightnessMethods.InstanceName=\"{}\"",
                    escape_wmi_path_value(instance_name)
                )
            };
            let obj_path = BSTR::from(obj_path_str.as_str());
            let method_name = BSTR::from("WmiSetBrightness");
            svc.ExecMethod(
                &obj_path,
                &method_name,
                Default::default(),
                None,
                &in_params,
                None,
                None,
            )
            .map_err(|e| format!("ExecMethod('{}') failed: {:?}", obj_path_str, e))?;
            Ok(())
        })();

        if should_uninit {
            CoUninitialize();
        }
        res
    }
}

fn set_wmi_brightness(instance_name: &str, method_rel_path: &str, percent: u8) -> bool {
    set_wmi_brightness_res(instance_name, method_rel_path, percent).is_ok()
}

fn enumerate_hmonitors() -> Vec<HMONITOR> {
    let mut list: Vec<HMONITOR> = Vec::new();
    unsafe extern "system" fn cb(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        let vec = &mut *(lparam.0 as *mut Vec<HMONITOR>);
        vec.push(hmon);
        BOOL(1)
    }
    unsafe {
        let _ = EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(cb),
            LPARAM(&mut list as *mut Vec<HMONITOR> as isize),
        );
    }
    list
}

fn query_ddc_monitors() -> Vec<(usize, String, u8)> {
    let mut out = Vec::new();
    let mut global_idx = 0usize;
    for hmon in enumerate_hmonitors() {
        unsafe {
            let mut count = 0u32;
            if GetNumberOfPhysicalMonitorsFromHMONITOR(hmon, &mut count).is_err() || count == 0 {
                continue;
            }
            let mut phys = vec![PHYSICAL_MONITOR::default(); count as usize];
            if GetPhysicalMonitorsFromHMONITOR(hmon, &mut phys).is_err() {
                continue;
            }
            for pm in &phys {
                let mut min_b = 0u32;
                let mut cur_b = 0u32;
                let mut max_b = 0u32;
                if GetMonitorBrightness(pm.hPhysicalMonitor, &mut min_b, &mut cur_b, &mut max_b) != 0
                    && max_b > min_b
                {
                    let pct = (((cur_b.saturating_sub(min_b)) as f32 / (max_b - min_b) as f32)
                        * 100.0)
                        .round()
                        .clamp(0.0, 100.0) as u8;
                    let desc_buf = pm.szPhysicalMonitorDescription;
                    let end = desc_buf
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(desc_buf.len());
                    let desc = String::from_utf16_lossy(&desc_buf[..end]);
                    out.push((global_idx, desc, pct));
                }
                global_idx += 1;
            }
            let _ = DestroyPhysicalMonitors(&phys);
        }
    }
    out
}

fn set_ddc_brightness(target_idx: usize, percent: u8) -> bool {
    let mut global_idx = 0usize;
    let pct = percent.min(100);
    for hmon in enumerate_hmonitors() {
        unsafe {
            let mut count = 0u32;
            if GetNumberOfPhysicalMonitorsFromHMONITOR(hmon, &mut count).is_err() || count == 0 {
                continue;
            }
            let mut phys = vec![PHYSICAL_MONITOR::default(); count as usize];
            if GetPhysicalMonitorsFromHMONITOR(hmon, &mut phys).is_err() {
                continue;
            }
            let mut handled = false;
            for pm in &phys {
                if global_idx == target_idx {
                    let mut min_b = 0u32;
                    let mut cur_b = 0u32;
                    let mut max_b = 0u32;
                    if GetMonitorBrightness(
                        pm.hPhysicalMonitor,
                        &mut min_b,
                        &mut cur_b,
                        &mut max_b,
                    ) != 0
                        && max_b >= min_b
                    {
                        let target_val = min_b
                            + (((max_b - min_b) as f32 * (pct as f32 / 100.0)).round() as u32);
                        handled = SetMonitorBrightness(pm.hPhysicalMonitor, target_val) != 0;
                    }
                }
                global_idx += 1;
            }
            let _ = DestroyPhysicalMonitors(&phys);
            if handled {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_native_brightness_gracefully_read_only() {
        let snap = query_brightness_sync();
        println!(
            "Brightness read-only probe: available={} percent={}% monitors={}",
            snap.available,
            snap.percent,
            snap.monitors.len()
        );
        for m in &snap.monitors {
            println!("  Monitor: '{}' -> {}% ({:?})", m.label, m.percent, m.backend);
            // Non-destructive live WMI ExecMethod verification: re-apply the EXACT current brightness
            // so the user's screen never visibly changes while proving WmiSetBrightness succeeds end-to-end!
            if let BrightnessBackend::WmiInternal {
                ref instance_name,
                ref method_rel_path,
            } = m.backend
            {
                let res = set_wmi_brightness_res(instance_name, method_rel_path, m.percent);
                println!(
                    "  WmiSetBrightness(cur={}%, rel='{}'): {:?}",
                    m.percent, method_rel_path, res
                );
                assert!(
                    res.is_ok(),
                    "WmiSetBrightness failed on live WMI monitor: {:?}",
                    res
                );
            }
        }
        assert!(snap.percent <= 100);
        assert_eq!(
            escape_wmi_path_value(r"DISPLAY\BOE0C8B\5&2623d9db&0&UID4357_0"),
            r"DISPLAY\\BOE0C8B\\5&2623d9db&0&UID4357_0"
        );
    }
}
