use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use windows::core::{GUID, HSTRING, Interface, PCWSTR};
use windows::Devices::Bluetooth::{BluetoothCacheMode, BluetoothDevice, BluetoothLEDevice};
use windows::Devices::Enumeration::DeviceInformation;
use windows::Devices::Radios::{Radio, RadioKind, RadioState};
use windows::Foundation::Collections::IIterable;
use windows::Win32::Devices::Bluetooth::{
    BLUETOOTH_FIND_RADIO_PARAMS, BluetoothFindFirstRadio, BluetoothFindRadioClose,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS, HANDLE, HWND, LPARAM, WPARAM,
};
use windows::Win32::Media::Audio::{
    DEVICE_STATE, DEVICE_STATE_ACTIVE, DEVICE_STATE_UNPLUGGED, IDeviceTopology,
    IMMDeviceEnumerator, IPart, MMDeviceEnumerator, eRender,
};
use windows::Win32::Media::KernelStreaming::{
    IKsControl, KSIDENTIFIER, KSIDENTIFIER_0, KSIDENTIFIER_0_0, KSPROPERTY_TYPE_GET,
};
use windows::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses,
    IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::NetworkManagement::WiFi::{
    DOT11_BSS_TYPE, WLAN_AVAILABLE_NETWORK, WLAN_AVAILABLE_NETWORK_CONNECTED,
    WLAN_AVAILABLE_NETWORK_HAS_PROFILE, WLAN_AVAILABLE_NETWORK_INCLUDE_ALL_MANUAL_HIDDEN_PROFILES,
    WLAN_AVAILABLE_NETWORK_LIST, WLAN_CONNECTION_ATTRIBUTES, WLAN_CONNECTION_PARAMETERS,
    WLAN_INTERFACE_INFO, WLAN_INTERFACE_INFO_LIST, WLAN_PROFILE_USER, WlanCloseHandle,
    WlanConnect, WlanDisconnect, WlanEnumInterfaces, WlanFreeMemory, WlanGetAvailableNetworkList,
    WlanGetProfile, WlanOpenHandle, WlanQueryInterface, WlanScan, WlanSetProfile,
    wlan_connection_mode_profile, wlan_interface_state_connected,
    wlan_interface_state_disconnected, wlan_intf_opcode_current_connection,
};
use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, STGM_READ};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// Posted to `dock_hwnd` whenever an asynchronous background connectivity query or action completes.
pub const WM_CONNECTIVITY_UPDATED: u32 = WM_APP + 44;

const IF_TYPE_ETHERNET_CSMACD: u32 = 6;
/// Official Windows Bluetooth Audio one-shot reconnect/disconnect KS property set
/// (used by Windows 11 Quick Settings to connect/disconnect Bluetooth headphones & speakers without Admin).
const KSPROPSETID_BT_AUDIO: GUID = GUID::from_u128(0x7FA06C40_B8F6_4C7E_8556_E8C33A12E54D);
const KSPROPERTY_ONESHOT_RECONNECT: u32 = 1;
const KSPROPERTY_ONESHOT_DISCONNECT: u32 = 2;
/// `CTL_CODE(FILE_DEVICE_BLUETOOTH=0x41, 3, METHOD_BUFFERED, FILE_ANY_ACCESS)` -> disconnects Classic BT ACL link.
const IOCTL_BTH_DISCONNECT_DEVICE: u32 = 0x0041_000C;
const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnectivitySummary {
    pub bt_available: bool,
    pub bt_enabled: bool,
    pub bt_connected_count: usize,
    pub wifi_available: bool,
    pub wifi_enabled: bool,
    pub wifi_connected: bool,
    pub wifi_ssid: String,
    pub wifi_signal: u8,
    pub ethernet_connected: bool,
    pub ethernet_name: String,
    pub local_ip: String,
}

#[derive(Debug, Clone)]
pub struct BluetoothDeviceInfo {
    pub aep_id: String,
    pub address: u64,
    pub name: String,
    pub connected: bool,
    pub is_ble: bool,
}

#[derive(Debug, Clone)]
pub struct WifiNetworkInfo {
    pub ssid: String,
    pub signal: u8,
    pub secured: bool,
    pub connected: bool,
    pub profile_name: String,
    pub auth_algo: u32,
    pub cipher_algo: u32,
}

#[derive(Debug, Clone, Default)]
pub struct ConnectivitySnapshot {
    pub summary: ConnectivitySummary,
    pub bt_devices: Vec<BluetoothDeviceInfo>,
    pub wifi_networks: Vec<WifiNetworkInfo>,
    pub busy_notice: Option<String>,
    pub initialized: bool,
}

static SNAPSHOT_CACHE: OnceLock<Mutex<ConnectivitySnapshot>> = OnceLock::new();
static REFRESH_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static ACTIVE_ACTIONS: AtomicUsize = AtomicUsize::new(0);
static ACTION_GEN: AtomicU64 = AtomicU64::new(1);

struct ActionGuard;
impl Drop for ActionGuard {
    fn drop(&mut self) {
        ACTIVE_ACTIONS.fetch_sub(1, Ordering::AcqRel);
    }
}

fn begin_action() -> (u64, ActionGuard) {
    ACTIVE_ACTIONS.fetch_add(1, Ordering::AcqRel);
    let gen = ACTION_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    (gen, ActionGuard)
}

fn cache() -> &'static Mutex<ConnectivitySnapshot> {
    SNAPSHOT_CACHE.get_or_init(|| Mutex::new(ConnectivitySnapshot::default()))
}

pub fn get_cached_snapshot() -> ConnectivitySnapshot {
    cache()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

/// Triggers a non-blocking MTA background query of Bluetooth radios/devices, Wi-Fi networks, and Ethernet.
/// Posts `WM_CONNECTIVITY_UPDATED` to `notify_hwnd` as soon as the fresh snapshot is ready.
pub fn request_async_refresh(notify_hwnd: HWND, include_devices: bool) {
    if REFRESH_IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let start_gen = ACTION_GEN.load(Ordering::Acquire);
    let raw_hwnd = notify_hwnd.0 as isize;
    std::thread::spawn(move || {
        struct RefreshGuard;
        impl Drop for RefreshGuard {
            fn drop(&mut self) {
                REFRESH_IN_FLIGHT.store(false, Ordering::Release);
            }
        }
        let _guard = RefreshGuard;
        let fresh = query_connectivity_sync(include_devices);
        let stale_vs_action =
            ACTION_GEN.load(Ordering::Acquire) != start_gen || ACTIVE_ACTIONS.load(Ordering::Acquire) > 0;
        if let Ok(mut g) = cache().lock() {
            if !stale_vs_action {
                if include_devices {
                    g.bt_devices = fresh.bt_devices;
                    g.wifi_networks = fresh.wifi_networks;
                }
                g.summary = fresh.summary;
                g.initialized = true;
                g.busy_notice = None;
            } else if !g.initialized {
                if include_devices {
                    g.bt_devices = fresh.bt_devices;
                    g.wifi_networks = fresh.wifi_networks;
                }
                g.summary = fresh.summary;
                g.initialized = true;
            }
        }
        post_updated(raw_hwnd);
    });
}

pub fn toggle_bluetooth_async(enable: bool, notify_hwnd: HWND) {
    let (my_gen, guard) = begin_action();
    if let Ok(mut g) = cache().lock() {
        g.busy_notice = Some(if enable {
            "正在开启蓝牙...".to_string()
        } else {
            "正在关闭蓝牙...".to_string()
        });
    }
    let raw_hwnd = notify_hwnd.0 as isize;
    post_updated(raw_hwnd);
    std::thread::spawn(move || {
        let _guard = guard;
        let mut applied_ok = false;
        with_winrt_mta(|| {
            applied_ok = set_radio_state_mta(RadioKind::Bluetooth, enable).unwrap_or(false);
        });
        // Phase 1: Confirm radio state quickly (~250ms) and clear "正在开启/关闭" immediately
        // without blocking on slow PnP device bring-up!
        std::thread::sleep(Duration::from_millis(260));
        let mut quick = query_connectivity_sync(false);
        if !applied_ok && quick.summary.bt_enabled != enable {
            quick.busy_notice = Some("系统拒绝修改蓝牙开关，请点下方系统设置".to_string());
        }
        if ACTION_GEN.load(Ordering::Acquire) == my_gen {
            if let Ok(mut g) = cache().lock() {
                g.summary = quick.summary;
                g.initialized = true;
                g.busy_notice = quick.busy_notice;
            }
            post_updated(raw_hwnd);
        }

        // Phase 2: Refresh paired Bluetooth device list using fast zero-inquiry selector (~80ms)
        if enable {
            std::thread::sleep(Duration::from_millis(350));
        }
        let fresh = query_connectivity_sync(true);
        if ACTION_GEN.load(Ordering::Acquire) == my_gen {
            if let Ok(mut g) = cache().lock() {
                g.summary = fresh.summary;
                g.bt_devices = fresh.bt_devices;
                g.wifi_networks = fresh.wifi_networks;
                g.initialized = true;
                if applied_ok {
                    g.busy_notice = None;
                }
            }
            post_updated(raw_hwnd);
        }
    });
}

pub fn toggle_wifi_async(enable: bool, notify_hwnd: HWND) {
    let (my_gen, guard) = begin_action();
    if let Ok(mut g) = cache().lock() {
        g.busy_notice = Some(if enable {
            "正在开启 Wi-Fi...".to_string()
        } else {
            "正在关闭 Wi-Fi...".to_string()
        });
    }
    let raw_hwnd = notify_hwnd.0 as isize;
    post_updated(raw_hwnd);
    std::thread::spawn(move || {
        let _guard = guard;
        with_winrt_mta(|| {
            let _ = set_radio_state_mta(RadioKind::WiFi, enable);
        });
        std::thread::sleep(Duration::from_millis(450));
        let fresh = query_connectivity_sync(true);
        if ACTION_GEN.load(Ordering::Acquire) == my_gen {
            if let Ok(mut g) = cache().lock() {
                *g = fresh;
                g.initialized = true;
                g.busy_notice = None;
            }
            post_updated(raw_hwnd);
        }
    });
}

pub fn scan_wifi_async(notify_hwnd: HWND) {
    let (my_gen, guard) = begin_action();
    if let Ok(mut g) = cache().lock() {
        g.busy_notice = Some("正在扫描附近 Wi-Fi...".to_string());
    }
    let raw_hwnd = notify_hwnd.0 as isize;
    post_updated(raw_hwnd);
    std::thread::spawn(move || {
        let _guard = guard;
        trigger_wifi_scan_sync();
        std::thread::sleep(Duration::from_millis(1400));
        let fresh = query_connectivity_sync(true);
        if ACTION_GEN.load(Ordering::Acquire) == my_gen {
            if let Ok(mut g) = cache().lock() {
                *g = fresh;
                g.initialized = true;
                g.busy_notice = None;
            }
            post_updated(raw_hwnd);
        }
    });
}

pub fn connect_wifi_profile_async(profile_name: String, notify_hwnd: HWND) {
    let (my_gen, guard) = begin_action();
    if let Ok(mut g) = cache().lock() {
        g.busy_notice = Some(format!("正在连接 {}...", profile_name));
    }
    let raw_hwnd = notify_hwnd.0 as isize;
    post_updated(raw_hwnd);
    std::thread::spawn(move || {
        let _guard = guard;
        let _ = connect_wifi_profile_sync(&profile_name);
        std::thread::sleep(Duration::from_millis(1200));
        let fresh = query_connectivity_sync(true);
        if ACTION_GEN.load(Ordering::Acquire) == my_gen {
            if let Ok(mut g) = cache().lock() {
                *g = fresh;
                g.initialized = true;
                g.busy_notice = None;
            }
            post_updated(raw_hwnd);
        }
    });
}

pub fn disconnect_wifi_async(notify_hwnd: HWND) {
    let (my_gen, guard) = begin_action();
    if let Ok(mut g) = cache().lock() {
        g.busy_notice = Some("正在断开 Wi-Fi...".to_string());
    }
    let raw_hwnd = notify_hwnd.0 as isize;
    post_updated(raw_hwnd);
    std::thread::spawn(move || {
        let _guard = guard;
        let _ = disconnect_wifi_sync();
        std::thread::sleep(Duration::from_millis(450));
        let fresh = query_connectivity_sync(true);
        if ACTION_GEN.load(Ordering::Acquire) == my_gen {
            if let Ok(mut g) = cache().lock() {
                *g = fresh;
                g.initialized = true;
                g.busy_notice = None;
            }
            post_updated(raw_hwnd);
        }
    });
}

/// Connects to an unsaved Wi-Fi network (open or WPA2/WPA3 password) by installing a native
/// Windows WLAN profile and initiating `WlanConnect`, then verifying live connection status.
pub fn connect_wifi_with_password_async(
    ssid: String,
    password: String,
    secured: bool,
    auth_algo: u32,
    cipher_algo: u32,
    notify_hwnd: HWND,
) {
    let (my_gen, guard) = begin_action();
    if let Ok(mut g) = cache().lock() {
        g.busy_notice = Some(format!("正在连接 {}...", ssid));
    }
    let raw_hwnd = notify_hwnd.0 as isize;
    post_updated(raw_hwnd);

    std::thread::spawn(move || {
        let _guard = guard;
        let xml = build_wlan_profile_xml(&ssid, &password, secured, auth_algo, cipher_algo);
        let ok = set_and_connect_wlan_profile_sync(&ssid, &xml);
        if !ok {
            let fresh = query_connectivity_sync(true);
            if ACTION_GEN.load(Ordering::Acquire) == my_gen {
                if let Ok(mut g) = cache().lock() {
                    *g = fresh;
                    g.initialized = true;
                    g.busy_notice = Some("密码格式无效或无法写入配置".to_string());
                }
                post_updated(raw_hwnd);
            }
            return;
        }
        let mut connected_now = false;
        for _ in 0..9 {
            std::thread::sleep(Duration::from_millis(500));
            let snap = query_connectivity_sync(false);
            if snap.summary.wifi_connected && snap.summary.wifi_ssid == ssid {
                connected_now = true;
                break;
            }
        }
        let fresh = query_connectivity_sync(true);
        let notice = if connected_now
            || (fresh.summary.wifi_connected && fresh.summary.wifi_ssid == ssid)
        {
            None
        } else {
            Some("连接未成功，请核对 Wi-Fi 密码".to_string())
        };
        if ACTION_GEN.load(Ordering::Acquire) == my_gen {
            if let Ok(mut g) = cache().lock() {
                *g = fresh;
                g.initialized = true;
                g.busy_notice = notice;
            }
            post_updated(raw_hwnd);
        }
    });
}

/// Directly triggers native Windows 11 connect / disconnect for a paired Bluetooth device:
/// - Bluetooth Audio (headphones/speakers): `KSPROPSETID_BtAudio` one-shot reconnect/disconnect
/// - BLE devices: `BluetoothLEDevice::FromIdAsync` + uncached GATT discovery
/// - Classic BT devices: `BluetoothDevice::FromIdAsync` + uncached RFCOMM / `IOCTL_BTH_DISCONNECT_DEVICE`
pub fn toggle_bt_device_async(dev: BluetoothDeviceInfo, connect: bool, notify_hwnd: HWND) {
    let (my_gen, guard) = begin_action();
    if let Ok(mut g) = cache().lock() {
        g.busy_notice = Some(if connect {
            format!("正在连接 {}...", dev.name)
        } else {
            format!("正在断开 {}...", dev.name)
        });
    }
    let raw_hwnd = notify_hwnd.0 as isize;
    post_updated(raw_hwnd);

    std::thread::spawn(move || {
        let _guard = guard;
        let triggered = toggle_bt_device_mta(&dev, connect);
        std::thread::sleep(Duration::from_millis(1300));
        let fresh = query_connectivity_sync(true);
        let now_connected = fresh
            .bt_devices
            .iter()
            .find(|d| d.name.eq_ignore_ascii_case(&dev.name))
            .map(|d| d.connected)
            .unwrap_or(!connect);
        let notice = if now_connected == connect {
            None
        } else if connect {
            if triggered {
                Some("已发送连接请求（休眠外设请轻触唤醒）".to_string())
            } else {
                Some("未能直连此设备，可点下方打开蓝牙设置".to_string())
            }
        } else {
            Some("已发送断开指令".to_string())
        };
        if ACTION_GEN.load(Ordering::Acquire) == my_gen {
            if let Ok(mut g) = cache().lock() {
                *g = fresh;
                g.initialized = true;
                g.busy_notice = notice;
            }
            post_updated(raw_hwnd);
        }
    });
}

fn post_updated(raw_hwnd: isize) {
    if raw_hwnd != 0 {
        unsafe {
            let _ = PostMessageW(
                HWND(raw_hwnd as *mut c_void),
                WM_CONNECTIVITY_UPDATED,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

/// Runs a closure inside a fresh WinRT Multithreaded Apartment (`RO_INIT_MULTITHREADED`)
/// so `.get()` on WinRT `IAsyncOperation` NEVER deadlocks or hits STA `E_ILLEGAL_METHOD_CALL`.
fn with_winrt_mta<F, R>(f: F) -> R
where
    F: FnOnce() -> R,
{
    let inited = unsafe { RoInitialize(RO_INIT_MULTITHREADED).is_ok() };
    let res = f();
    if inited {
        unsafe {
            RoUninitialize();
        }
    }
    res
}

/// Synchronously queries native WinRT Radios, paired Classic+BLE Bluetooth devices,
/// native `wlanapi.dll` Wi-Fi state & available networks, and `iphlpapi.dll` Ethernet/IPv4.
/// MUST be invoked from a worker thread (never directly from an STA UI thread!).
pub fn query_connectivity_sync(include_devices: bool) -> ConnectivitySnapshot {
    let mut snap = ConnectivitySnapshot::default();

    // 1. WinRT Radios + paired Bluetooth devices (runs in clean MTA)
    with_winrt_mta(|| {
        if let Ok((bt_avail, bt_on, wifi_avail, wifi_on)) = query_radios_mta() {
            snap.summary.bt_available = bt_avail;
            snap.summary.bt_enabled = bt_on;
            snap.summary.wifi_available = wifi_avail;
            snap.summary.wifi_enabled = wifi_on;
        }
        if include_devices && snap.summary.bt_available {
            snap.bt_devices = query_paired_bt_devices_mta();
            snap.summary.bt_connected_count =
                snap.bt_devices.iter().filter(|d| d.connected).count();
        }
    });

    // 2. Native wlanapi.dll Wi-Fi connection & nearby networks
    let (wifi_has_iface, connected, ssid, signal, networks) = query_wlan_sync(include_devices);
    if wifi_has_iface {
        snap.summary.wifi_available = true;
    }
    snap.summary.wifi_connected = connected;
    snap.summary.wifi_ssid = ssid;
    snap.summary.wifi_signal = signal;
    if connected {
        snap.summary.wifi_enabled = true;
    }
    if include_devices {
        snap.wifi_networks = networks;
    }

    // 3. Native iphlpapi.dll Ethernet status & primary IPv4 address
    let (eth_conn, eth_name, local_ip) = query_ip_and_ethernet_sync();
    snap.summary.ethernet_connected = eth_conn;
    snap.summary.ethernet_name = eth_name;
    snap.summary.local_ip = local_ip;
    snap.initialized = true;
    snap
}

fn query_radios_mta() -> windows::core::Result<(bool, bool, bool, bool)> {
    let radios = Radio::GetRadiosAsync()?.get()?;
    let count = radios.Size()?;
    let mut bt_avail = false;
    let mut bt_on = false;
    let mut wifi_avail = false;
    let mut wifi_on = false;

    for i in 0..count {
        let Ok(r) = radios.GetAt(i) else {
            continue;
        };
        let Ok(kind) = r.Kind() else {
            continue;
        };
        let state = r.State().unwrap_or(RadioState::Unknown);
        if kind == RadioKind::Bluetooth {
            bt_avail = true;
            bt_on = state == RadioState::On;
        } else if kind == RadioKind::WiFi {
            wifi_avail = true;
            wifi_on = state == RadioState::On;
        }
    }
    Ok((bt_avail, bt_on, wifi_avail, wifi_on))
}

fn set_radio_state_mta(target_kind: RadioKind, enable: bool) -> windows::core::Result<bool> {
    let radios = Radio::GetRadiosAsync()?.get()?;
    let count = radios.Size()?;
    let target_state = if enable {
        RadioState::On
    } else {
        RadioState::Off
    };
    for i in 0..count {
        let Ok(r) = radios.GetAt(i) else {
            continue;
        };
        if r.Kind().ok() == Some(target_kind) {
            let status = r.SetStateAsync(target_state)?.get()?;
            return Ok(status == windows::Devices::Radios::RadioAccessStatus::Allowed);
        }
    }
    Ok(false)
}

fn query_paired_bt_devices_mta() -> Vec<BluetoothDeviceInfo> {
    // CRITICAL: Always use official `GetDeviceSelectorFromPairingState(true)` (which includes
    // `System.Devices.Aep.Bluetooth.IssueInquiry:=False`). Omitting `IssueInquiry:=False` on
    // `DeviceInformationKind::AssociationEndpoint` triggers a 30+ second blocking RF radio scan
    // whenever Bluetooth is ON, freezing "正在开启蓝牙..."!
    let mut out: Vec<BluetoothDeviceInfo> = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();

    let extra_props: Option<IIterable<HSTRING>> = windows_collections_iterable(&[
        "System.Devices.Aep.IsConnected",
        "System.Devices.Aep.DeviceAddress",
        "System.Devices.Aep.IsPaired",
    ]);

    let selectors: [(Option<HSTRING>, bool); 2] = [
        (BluetoothDevice::GetDeviceSelectorFromPairingState(true).ok(), false),
        (BluetoothLEDevice::GetDeviceSelectorFromPairingState(true).ok(), true),
    ];

    for (aqs_opt, is_ble) in selectors {
        let Some(aqs_h) = aqs_opt else {
            continue;
        };
        let list_res = if let Some(ref props) = extra_props {
            DeviceInformation::FindAllAsyncAqsFilterAndAdditionalProperties(&aqs_h, props)
                .and_then(|op| op.get())
        } else {
            DeviceInformation::FindAllAsyncAqsFilter(&aqs_h).and_then(|op| op.get())
        };
        let Ok(list) = list_res else {
            continue;
        };
        let count = list.Size().unwrap_or(0);
        for i in 0..count {
            let Ok(dev) = list.GetAt(i) else {
                continue;
            };
            let name = dev
                .Name()
                .ok()
                .map(|s| s.to_string())
                .unwrap_or_default()
                .trim()
                .to_string();
            if name.is_empty() {
                continue;
            }
            let aep_id = dev.Id().ok().map(|s| s.to_string()).unwrap_or_default();
            let mut connected = false;
            let mut paired = true;
            let mut address = parse_bt_mac_from_str(&aep_id).unwrap_or(0);
            if let Ok(props) = dev.Properties() {
                let paired_key = HSTRING::from("System.Devices.Aep.IsPaired");
                if let Ok(val) = props.Lookup(&paired_key) {
                    if let Ok(pv) = val.cast::<windows::Foundation::IPropertyValue>() {
                        paired = pv.GetBoolean().unwrap_or(true);
                    }
                }
                let key = HSTRING::from("System.Devices.Aep.IsConnected");
                if let Ok(val) = props.Lookup(&key) {
                    if let Ok(pv) = val.cast::<windows::Foundation::IPropertyValue>() {
                        connected = pv.GetBoolean().unwrap_or(false);
                    }
                }
                if address == 0 {
                    let addr_key = HSTRING::from("System.Devices.Aep.DeviceAddress");
                    if let Ok(val) = props.Lookup(&addr_key) {
                        if let Ok(pv) = val.cast::<windows::Foundation::IPropertyValue>() {
                            if let Ok(s) = pv.GetString() {
                                address = parse_bt_mac_from_str(&s.to_string()).unwrap_or(0);
                            }
                        }
                    }
                }
            }
            if !paired {
                continue;
            }
            let norm = name.to_lowercase();
            if let Some(existing) = out.iter_mut().find(|d| d.name.to_lowercase() == norm) {
                existing.connected |= connected;
                if existing.address == 0 && address != 0 {
                    existing.address = address;
                }
                if existing.aep_id.is_empty() && !aep_id.is_empty() {
                    existing.aep_id = aep_id;
                }
                continue;
            }
            seen_names.insert(norm);
            out.push(BluetoothDeviceInfo {
                aep_id,
                address,
                name,
                connected,
                is_ble,
            });
        }
    }

    out.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

fn windows_collections_iterable(keys: &[&str]) -> Option<IIterable<HSTRING>> {
    Some(HStringIterable::new(keys).into())
}

#[windows::core::implement(windows::Foundation::Collections::IIterable<HSTRING>)]
struct HStringIterable {
    items: Vec<HSTRING>,
}

impl HStringIterable {
    fn new(keys: &[&str]) -> Self {
        Self {
            items: keys.iter().map(|s| HSTRING::from(*s)).collect(),
        }
    }
}

impl windows::Foundation::Collections::IIterable_Impl<HSTRING> for HStringIterable_Impl {
    fn First(&self) -> windows::core::Result<windows::Foundation::Collections::IIterator<HSTRING>> {
        Ok(HStringIterator {
            items: self.items.clone(),
            idx: std::sync::atomic::AtomicUsize::new(0),
        }
        .into())
    }
}

#[windows::core::implement(windows::Foundation::Collections::IIterator<HSTRING>)]
struct HStringIterator {
    items: Vec<HSTRING>,
    idx: std::sync::atomic::AtomicUsize,
}

impl windows::Foundation::Collections::IIterator_Impl<HSTRING> for HStringIterator_Impl {
    fn Current(&self) -> windows::core::Result<HSTRING> {
        let i = self.idx.load(Ordering::Acquire);
        self.items
            .get(i)
            .cloned()
            .ok_or_else(|| windows::core::Error::from(windows::core::HRESULT(0x8000_000Bu32 as i32)))
    }

    fn HasCurrent(&self) -> windows::core::Result<bool> {
        Ok(self.idx.load(Ordering::Acquire) < self.items.len())
    }

    fn MoveNext(&self) -> windows::core::Result<bool> {
        let next = self.idx.fetch_add(1, Ordering::AcqRel) + 1;
        Ok(next < self.items.len())
    }

    fn GetMany(&self, items: &mut [HSTRING]) -> windows::core::Result<u32> {
        let mut count = 0u32;
        for slot in items.iter_mut() {
            let i = self.idx.load(Ordering::Acquire);
            if let Some(val) = self.items.get(i) {
                *slot = val.clone();
                self.idx.store(i + 1, Ordering::Release);
                count += 1;
            } else {
                break;
            }
        }
        Ok(count)
    }
}

fn query_wlan_sync(include_networks: bool) -> (bool, bool, String, u8, Vec<WifiNetworkInfo>) {
    unsafe {
        let mut neg_ver = 0u32;
        let mut handle = windows::Win32::Foundation::HANDLE::default();
        if WlanOpenHandle(2, None, &mut neg_ver, &mut handle) != ERROR_SUCCESS.0 {
            return (false, false, String::new(), 0, Vec::new());
        }

        let mut iface_list_ptr: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        let enum_rc = WlanEnumInterfaces(handle, None, &mut iface_list_ptr);
        if enum_rc != ERROR_SUCCESS.0 || iface_list_ptr.is_null() {
            let _ = WlanCloseHandle(handle, None);
            return (false, false, String::new(), 0, Vec::new());
        }

        let iface_count = (*iface_list_ptr).dwNumberOfItems as usize;
        if iface_count == 0 {
            WlanFreeMemory(iface_list_ptr as *const c_void);
            let _ = WlanCloseHandle(handle, None);
            return (false, false, String::new(), 0, Vec::new());
        }

        let ifaces = std::slice::from_raw_parts(
            std::ptr::addr_of!((*iface_list_ptr).InterfaceInfo).cast::<WLAN_INTERFACE_INFO>(),
            iface_count,
        );

        let mut connected = false;
        let mut active_ssid = String::new();
        let mut active_signal = 0u8;
        let mut best_iface = ifaces[0].InterfaceGuid;

        for iface in ifaces {
            if iface.isState == wlan_interface_state_connected {
                best_iface = iface.InterfaceGuid;
                let mut data_sz = 0u32;
                let mut data_ptr: *mut c_void = std::ptr::null_mut();
                if WlanQueryInterface(
                    handle,
                    &iface.InterfaceGuid,
                    wlan_intf_opcode_current_connection,
                    None,
                    &mut data_sz,
                    &mut data_ptr,
                    None,
                ) == ERROR_SUCCESS.0
                    && !data_ptr.is_null()
                {
                    if (data_sz as usize) >= std::mem::size_of::<WLAN_CONNECTION_ATTRIBUTES>() {
                        let attrs = &*(data_ptr as *const WLAN_CONNECTION_ATTRIBUTES);
                        let ssid_raw = &attrs.wlanAssociationAttributes.dot11Ssid;
                        let len = (ssid_raw.uSSIDLength as usize).min(ssid_raw.ucSSID.len());
                        active_ssid = String::from_utf8_lossy(&ssid_raw.ucSSID[..len]).to_string();
                        active_signal = attrs
                            .wlanAssociationAttributes
                            .wlanSignalQuality
                            .min(100) as u8;
                        connected = true;
                    }
                    WlanFreeMemory(data_ptr as *const c_void);
                    if connected {
                        break;
                    }
                }
            }
        }

        let mut networks = Vec::new();
        if include_networks {
            let mut net_list_ptr: *mut WLAN_AVAILABLE_NETWORK_LIST = std::ptr::null_mut();
            if WlanGetAvailableNetworkList(
                handle,
                &best_iface,
                WLAN_AVAILABLE_NETWORK_INCLUDE_ALL_MANUAL_HIDDEN_PROFILES,
                None,
                &mut net_list_ptr,
            ) == ERROR_SUCCESS.0
                && !net_list_ptr.is_null()
            {
                let count = (*net_list_ptr).dwNumberOfItems as usize;
                let items: &[WLAN_AVAILABLE_NETWORK] = if count > 0 {
                    std::slice::from_raw_parts(
                        std::ptr::addr_of!((*net_list_ptr).Network)
                            .cast::<WLAN_AVAILABLE_NETWORK>(),
                        count,
                    )
                } else {
                    &[]
                };
                let mut dedup: HashMap<String, WifiNetworkInfo> = HashMap::new();
                for n in items {
                    let slen = (n.dot11Ssid.uSSIDLength as usize).min(n.dot11Ssid.ucSSID.len());
                    if slen == 0 {
                        continue;
                    }
                    let ssid = String::from_utf8_lossy(&n.dot11Ssid.ucSSID[..slen]).to_string();
                    if ssid.trim().is_empty() {
                        continue;
                    }
                    let signal = n.wlanSignalQuality.min(100) as u8;
                    let secured = n.bSecurityEnabled.as_bool();
                    let is_conn = (n.dwFlags & WLAN_AVAILABLE_NETWORK_CONNECTED) != 0
                        || (connected && ssid == active_ssid);
                    let has_profile = (n.dwFlags & WLAN_AVAILABLE_NETWORK_HAS_PROFILE) != 0;
                    let profile_name = if has_profile {
                        let plen = n
                            .strProfileName
                            .iter()
                            .position(|&c| c == 0)
                            .unwrap_or(n.strProfileName.len());
                        String::from_utf16_lossy(&n.strProfileName[..plen])
                            .trim()
                            .to_string()
                    } else {
                        String::new()
                    };

                    let auth_algo = n.dot11DefaultAuthAlgorithm.0 as u32;
                    let cipher_algo = n.dot11DefaultCipherAlgorithm.0 as u32;
                    dedup
                        .entry(ssid.clone())
                        .and_modify(|existing| {
                            existing.connected |= is_conn;
                            if signal > existing.signal {
                                existing.signal = signal;
                                existing.auth_algo = auth_algo;
                                existing.cipher_algo = cipher_algo;
                            }
                            if existing.profile_name.is_empty() && !profile_name.is_empty() {
                                existing.profile_name = profile_name.clone();
                            }
                            existing.secured |= secured;
                        })
                        .or_insert(WifiNetworkInfo {
                            ssid,
                            signal,
                            secured,
                            connected: is_conn,
                            profile_name,
                            auth_algo,
                            cipher_algo,
                        });
                }
                WlanFreeMemory(net_list_ptr as *const c_void);

                networks = dedup.into_values().collect();
                networks.sort_by(|a, b| {
                    b.connected
                        .cmp(&a.connected)
                        .then_with(|| (!b.profile_name.is_empty()).cmp(&(!a.profile_name.is_empty())))
                        .then_with(|| b.signal.cmp(&a.signal))
                        .then_with(|| a.ssid.to_lowercase().cmp(&b.ssid.to_lowercase()))
                });
            }
        }

        WlanFreeMemory(iface_list_ptr as *const c_void);
        let _ = WlanCloseHandle(handle, None);
        (true, connected, active_ssid, active_signal, networks)
    }
}

fn trigger_wifi_scan_sync() {
    unsafe {
        let mut neg_ver = 0u32;
        let mut handle = windows::Win32::Foundation::HANDLE::default();
        if WlanOpenHandle(2, None, &mut neg_ver, &mut handle) != ERROR_SUCCESS.0 {
            return;
        }
        let mut iface_list_ptr: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        if WlanEnumInterfaces(handle, None, &mut iface_list_ptr) == ERROR_SUCCESS.0
            && !iface_list_ptr.is_null()
        {
            let count = (*iface_list_ptr).dwNumberOfItems as usize;
            if count > 0 {
                let ifaces = std::slice::from_raw_parts(
                    std::ptr::addr_of!((*iface_list_ptr).InterfaceInfo)
                        .cast::<WLAN_INTERFACE_INFO>(),
                    count,
                );
                for iface in ifaces {
                    let _ = WlanScan(handle, &iface.InterfaceGuid, None, None, None);
                }
            }
            WlanFreeMemory(iface_list_ptr as *const c_void);
        }
        let _ = WlanCloseHandle(handle, None);
    }
}

fn select_best_wlan_interface(ifaces: &[WLAN_INTERFACE_INFO]) -> Option<GUID> {
    ifaces
        .iter()
        .find(|i| i.isState == wlan_interface_state_connected)
        .or_else(|| {
            ifaces
                .iter()
                .find(|i| i.isState == wlan_interface_state_disconnected)
        })
        .or_else(|| ifaces.first())
        .map(|i| i.InterfaceGuid)
}

fn connect_wifi_profile_sync(profile_name: &str) -> bool {
    if profile_name.is_empty() {
        return false;
    }
    let wide: Vec<u16> = profile_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let mut neg_ver = 0u32;
        let mut handle = windows::Win32::Foundation::HANDLE::default();
        if WlanOpenHandle(2, None, &mut neg_ver, &mut handle) != ERROR_SUCCESS.0 {
            return false;
        }
        let mut ok = false;
        let mut iface_list_ptr: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        if WlanEnumInterfaces(handle, None, &mut iface_list_ptr) == ERROR_SUCCESS.0
            && !iface_list_ptr.is_null()
        {
            let count = (*iface_list_ptr).dwNumberOfItems as usize;
            if count > 0 {
                let ifaces = std::slice::from_raw_parts(
                    std::ptr::addr_of!((*iface_list_ptr).InterfaceInfo)
                        .cast::<WLAN_INTERFACE_INFO>(),
                    count,
                );
                if let Some(iface_guid) = select_best_wlan_interface(ifaces) {
                    let params = WLAN_CONNECTION_PARAMETERS {
                        wlanConnectionMode: wlan_connection_mode_profile,
                        strProfile: PCWSTR(wide.as_ptr()),
                        pDot11Ssid: std::ptr::null_mut(),
                        pDesiredBssidList: std::ptr::null_mut(),
                        dot11BssType: DOT11_BSS_TYPE(1), // dot11_BSS_type_infrastructure
                        dwFlags: 0,
                    };
                    ok = WlanConnect(handle, &iface_guid, &params, None) == ERROR_SUCCESS.0;
                }
            }
            WlanFreeMemory(iface_list_ptr as *const c_void);
        }
        let _ = WlanCloseHandle(handle, None);
        ok
    }
}

fn disconnect_wifi_sync() -> bool {
    unsafe {
        let mut neg_ver = 0u32;
        let mut handle = windows::Win32::Foundation::HANDLE::default();
        if WlanOpenHandle(2, None, &mut neg_ver, &mut handle) != ERROR_SUCCESS.0 {
            return false;
        }
        let mut ok = false;
        let mut iface_list_ptr: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        if WlanEnumInterfaces(handle, None, &mut iface_list_ptr) == ERROR_SUCCESS.0
            && !iface_list_ptr.is_null()
        {
            let count = (*iface_list_ptr).dwNumberOfItems as usize;
            if count > 0 {
                let ifaces = std::slice::from_raw_parts(
                    std::ptr::addr_of!((*iface_list_ptr).InterfaceInfo)
                        .cast::<WLAN_INTERFACE_INFO>(),
                    count,
                );
                for iface in ifaces {
                    if iface.isState == wlan_interface_state_connected
                        && WlanDisconnect(handle, &iface.InterfaceGuid, None) == ERROR_SUCCESS.0
                    {
                        ok = true;
                    }
                }
            }
            WlanFreeMemory(iface_list_ptr as *const c_void);
        }
        let _ = WlanCloseHandle(handle, None);
        ok
    }
}

pub fn build_wlan_profile_xml(
    ssid: &str,
    password: &str,
    secured: bool,
    auth_algo: u32,
    cipher_algo: u32,
) -> String {
    let ssid_esc = xml_escape(ssid);
    let mut ssid_hex = String::with_capacity(ssid.len() * 2);
    for b in ssid.as_bytes() {
        use std::fmt::Write;
        let _ = write!(&mut ssid_hex, "{:02X}", b);
    }

    if !secured {
        return format!(
            concat!(
                "<?xml version=\"1.0\"?>",
                "<WLANProfile xmlns=\"http://www.microsoft.com/networking/WLAN/profile/v1\">",
                "<name>{name}</name>",
                "<SSIDConfig><SSID><hex>{hex}</hex><name>{name}</name></SSID></SSIDConfig>",
                "<connectionType>ESS</connectionType>",
                "<connectionMode>manual</connectionMode>",
                "<MSM><security><authEncryption>",
                "<authentication>open</authentication>",
                "<encryption>none</encryption>",
                "<useOneX>false</useOneX>",
                "</authEncryption></security></MSM>",
                "</WLANProfile>"
            ),
            name = ssid_esc,
            hex = ssid_hex
        );
    }

    let auth_str = match auth_algo {
        4 => "WPAPSK",
        9 => "WPA3SAE",
        _ => "WPA2PSK",
    };
    let enc_str = match cipher_algo {
        2 => "TKIP",
        _ => "AES",
    };
    let pwd_esc = xml_escape(password);
    format!(
        concat!(
            "<?xml version=\"1.0\"?>",
            "<WLANProfile xmlns=\"http://www.microsoft.com/networking/WLAN/profile/v1\">",
            "<name>{name}</name>",
            "<SSIDConfig><SSID><hex>{hex}</hex><name>{name}</name></SSID></SSIDConfig>",
            "<connectionType>ESS</connectionType>",
            "<connectionMode>auto</connectionMode>",
            "<MSM><security><authEncryption>",
            "<authentication>{auth}</authentication>",
            "<encryption>{enc}</encryption>",
            "<useOneX>false</useOneX>",
            "</authEncryption>",
            "<sharedKey><keyType>passPhrase</keyType><protected>false</protected>",
            "<keyMaterial>{pwd}</keyMaterial></sharedKey>",
            "</security></MSM>",
            "</WLANProfile>"
        ),
        name = ssid_esc,
        hex = ssid_hex,
        auth = auth_str,
        enc = enc_str,
        pwd = pwd_esc
    )
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn would_downgrade_existing_wlan_profile(existing_xml: &str, new_xml: &str) -> bool {
    let existing_lower = existing_xml.to_ascii_lowercase();
    let new_lower = new_xml.to_ascii_lowercase();
    // Never clobber an Enterprise 802.1X profile with a simple PSK/open profile.
    if existing_lower.contains("<useonex>true</useonex>") {
        return true;
    }
    // Never downgrade an existing encrypted/authenticated profile to open/none (evil-twin defense).
    let new_is_open = new_lower.contains("<authentication>open</authentication>")
        && new_lower.contains("<encryption>none</encryption>");
    let existing_is_secured = !existing_lower.contains("<encryption>none</encryption>")
        || existing_lower.contains("<authentication>wpa")
        || existing_lower.contains("<authentication>owe");
    new_is_open && existing_is_secured
}

struct ZeroizeU16SliceGuard<'a>(&'a mut [u16]);

impl Drop for ZeroizeU16SliceGuard<'_> {
    fn drop(&mut self) {
        for unit in self.0.iter_mut() {
            unsafe {
                std::ptr::write_volatile(unit, 0);
            }
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

fn set_and_connect_wlan_profile_sync(profile_name: &str, xml: &str) -> bool {
    let mut xml_w: Vec<u16> = xml.encode_utf16().chain(std::iter::once(0)).collect();
    // Scrub plaintext Wi-Fi passphrase XML from heap memory on ALL exit paths (including early return).
    let xml_guard = ZeroizeU16SliceGuard(&mut xml_w);
    let prof_w: Vec<u16> = profile_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let mut neg_ver = 0u32;
        let mut handle = HANDLE::default();
        if WlanOpenHandle(2, None, &mut neg_ver, &mut handle) != ERROR_SUCCESS.0 {
            return false;
        }
        let mut ok = false;
        let mut iface_list_ptr: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        if WlanEnumInterfaces(handle, None, &mut iface_list_ptr) == ERROR_SUCCESS.0
            && !iface_list_ptr.is_null()
        {
            let count = (*iface_list_ptr).dwNumberOfItems as usize;
            if count > 0 {
                let ifaces = std::slice::from_raw_parts(
                    std::ptr::addr_of!((*iface_list_ptr).InterfaceInfo)
                        .cast::<WLAN_INTERFACE_INFO>(),
                    count,
                );
                if let Some(iface_guid) = select_best_wlan_interface(ifaces) {
                    // Check whether an existing profile exists and refuse security downgrades / 802.1X clobber.
                    let mut existing_pwstr = windows::core::PWSTR::null();
                    let mut blocked_downgrade = false;
                    if WlanGetProfile(
                        handle,
                        &iface_guid,
                        PCWSTR(prof_w.as_ptr()),
                        None,
                        &mut existing_pwstr,
                        None,
                        None,
                    ) == ERROR_SUCCESS.0
                        && !existing_pwstr.is_null()
                    {
                        if let Ok(existing_xml) = existing_pwstr.to_string() {
                            blocked_downgrade =
                                would_downgrade_existing_wlan_profile(&existing_xml, xml);
                        }
                        WlanFreeMemory(existing_pwstr.0 as *const c_void);
                    }

                    if !blocked_downgrade {
                        let mut reason = 0u32;
                        let mut set_rc = WlanSetProfile(
                            handle,
                            &iface_guid,
                            0,
                            PCWSTR(xml_guard.0.as_ptr()),
                            PCWSTR::null(),
                            true,
                            None,
                            &mut reason,
                        );
                        if set_rc != ERROR_SUCCESS.0 {
                            set_rc = WlanSetProfile(
                                handle,
                                &iface_guid,
                                WLAN_PROFILE_USER,
                                PCWSTR(xml_guard.0.as_ptr()),
                                PCWSTR::null(),
                                true,
                                None,
                                &mut reason,
                            );
                        }
                        if set_rc == ERROR_SUCCESS.0 {
                            let params = WLAN_CONNECTION_PARAMETERS {
                                wlanConnectionMode: wlan_connection_mode_profile,
                                strProfile: PCWSTR(prof_w.as_ptr()),
                                pDot11Ssid: std::ptr::null_mut(),
                                pDesiredBssidList: std::ptr::null_mut(),
                                dot11BssType: DOT11_BSS_TYPE(1),
                                dwFlags: 0,
                            };
                            ok = WlanConnect(handle, &iface_guid, &params, None)
                                == ERROR_SUCCESS.0;
                        }
                    }
                }
            }
            WlanFreeMemory(iface_list_ptr as *const c_void);
        }
        let _ = WlanCloseHandle(handle, None);
        ok
    }
}

fn parse_bt_mac_from_str(s: &str) -> Option<u64> {
    let bytes = s.as_bytes();
    if bytes.len() < 17 {
        return None;
    }
    for start in (0..=bytes.len() - 17).rev() {
        let sub = &bytes[start..start + 17];
        let sep = sub[2];
        if (sep == b':' || sep == b'-')
            && sub[5] == sep
            && sub[8] == sep
            && sub[11] == sep
            && sub[14] == sep
        {
            let mut val = 0u64;
            let mut valid = true;
            for (i, &b) in sub.iter().enumerate() {
                if matches!(i, 2 | 5 | 8 | 11 | 14) {
                    continue;
                }
                let nibble = match b {
                    b'0'..=b'9' => (b - b'0') as u64,
                    b'a'..=b'f' => (b - b'a' + 10) as u64,
                    b'A'..=b'F' => (b - b'A' + 10) as u64,
                    _ => {
                        valid = false;
                        break;
                    }
                };
                val = (val << 4) | nibble;
            }
            if valid {
                return Some(val);
            }
        }
    }
    None
}

fn toggle_bt_device_mta(dev: &BluetoothDeviceInfo, connect: bool) -> bool {
    let mut triggered = false;
    unsafe {
        let ro = RoInitialize(RO_INIT_MULTITHREADED);
        let should_uninit = ro.is_ok();

        if trigger_bt_audio_oneshot(&dev.name, connect) {
            triggered = true;
        }

        if connect {
            if !dev.aep_id.is_empty() {
                let id_h = HSTRING::from(&dev.aep_id);
                if dev.is_ble {
                    if let Ok(op) = BluetoothLEDevice::FromIdAsync(&id_h) {
                        if let Ok(ble) = op.get() {
                            if let Ok(svc_op) =
                                ble.GetGattServicesWithCacheModeAsync(BluetoothCacheMode::Uncached)
                            {
                                let _ = svc_op.get();
                                triggered = true;
                            }
                        }
                    }
                } else if let Ok(op) = BluetoothDevice::FromIdAsync(&id_h) {
                    if let Ok(bt) = op.get() {
                        if let Ok(svc_op) =
                            bt.GetRfcommServicesWithCacheModeAsync(BluetoothCacheMode::Uncached)
                        {
                            let _ = svc_op.get();
                            triggered = true;
                        }
                    }
                }
            }
        } else if dev.address != 0 && disconnect_bt_radio_acl(dev.address) {
            triggered = true;
        }

        if should_uninit {
            RoUninitialize();
        }
    }
    triggered
}

fn trigger_bt_audio_oneshot(device_name: &str, connect: bool) -> bool {
    let needle = device_name.trim().to_lowercase();
    if needle.is_empty() {
        return false;
    }
    let mut any_ok = false;
    unsafe {
        let Ok(enumerator): windows::core::Result<IMMDeviceEnumerator> =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return false;
        };
        let Ok(coll) = enumerator.EnumAudioEndpoints(
            eRender,
            DEVICE_STATE(DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_UNPLUGGED.0),
        ) else {
            return false;
        };
        let count = coll.GetCount().unwrap_or(0);
        for i in 0..count {
            let Ok(dev) = coll.Item(i) else { continue };
            let friendly = dev
                .OpenPropertyStore(STGM_READ)
                .ok()
                .and_then(|st| st.GetValue(&PKEY_DEVICE_FRIENDLY_NAME).ok())
                .map(|v| v.to_string().to_lowercase())
                .unwrap_or_default();
            if !friendly.contains(&needle) {
                continue;
            }
            if let Ok(topo) = dev.Activate::<IDeviceTopology>(CLSCTX_ALL, None) {
                if let Ok(conn) = topo.GetConnector(0) {
                    if let Ok(peer_conn) = conn.GetConnectedTo() {
                        if let Ok(part) = peer_conn.cast::<IPart>() {
                            if let Ok(peer_topo) = part.GetTopologyObject() {
                                if let Ok(peer_id) = peer_topo.GetDeviceId() {
                                    if let Ok(peer_dev) = enumerator.GetDevice(PCWSTR(peer_id.0)) {
                                        if let Ok(ks) =
                                            peer_dev.Activate::<IKsControl>(CLSCTX_ALL, None)
                                        {
                                            let prop = KSIDENTIFIER {
                                                Anonymous: KSIDENTIFIER_0 {
                                                    Anonymous: KSIDENTIFIER_0_0 {
                                                        Set: KSPROPSETID_BT_AUDIO,
                                                        Id: if connect {
                                                            KSPROPERTY_ONESHOT_RECONNECT
                                                        } else {
                                                            KSPROPERTY_ONESHOT_DISCONNECT
                                                        },
                                                        Flags: KSPROPERTY_TYPE_GET,
                                                    },
                                                },
                                            };
                                            let mut bytes_ret = 0u32;
                                            if ks
                                                .KsProperty(
                                                    &prop,
                                                    std::mem::size_of::<KSIDENTIFIER>() as u32,
                                                    std::ptr::null_mut(),
                                                    0,
                                                    &mut bytes_ret,
                                                )
                                                .is_ok()
                                            {
                                                any_ok = true;
                                            }
                                        }
                                    }
                                    windows::Win32::System::Com::CoTaskMemFree(Some(
                                        peer_id.0 as *const c_void,
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    any_ok
}

fn disconnect_bt_radio_acl(bt_addr: u64) -> bool {
    unsafe {
        let params = BLUETOOTH_FIND_RADIO_PARAMS {
            dwSize: std::mem::size_of::<BLUETOOTH_FIND_RADIO_PARAMS>() as u32,
        };
        let mut radio = HANDLE::default();
        let Ok(find) = BluetoothFindFirstRadio(&params, &mut radio) else {
            return false;
        };
        let mut bytes_ret = 0u32;
        let addr_copy = bt_addr;
        let ok = DeviceIoControl(
            radio,
            IOCTL_BTH_DISCONNECT_DEVICE,
            Some(&addr_copy as *const u64 as *const c_void),
            std::mem::size_of::<u64>() as u32,
            None,
            0,
            Some(&mut bytes_ret),
            None,
        )
        .is_ok();
        let _ = CloseHandle(radio);
        let _ = BluetoothFindRadioClose(find);
        ok
    }
}

fn query_ip_and_ethernet_sync() -> (bool, String, String) {
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut buf_len = 16384u32;
    // Use `Vec<u64>` so `IP_ADAPTER_ADDRESSES_LH` (8-byte alignment on x64) is strictly aligned.
    let mut buf = vec![0u64; (buf_len as usize).div_ceil(8)];

    let rc = unsafe {
        GetAdaptersAddresses(
            AF_INET.0 as u32,
            flags,
            None,
            Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
            &mut buf_len,
        )
    };
    if rc == ERROR_BUFFER_OVERFLOW.0 {
        buf.resize((buf_len as usize).div_ceil(8), 0);
        let rc2 = unsafe {
            GetAdaptersAddresses(
                AF_INET.0 as u32,
                flags,
                None,
                Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut buf_len,
            )
        };
        if rc2 != ERROR_SUCCESS.0 {
            return (false, String::new(), String::new());
        }
    } else if rc != ERROR_SUCCESS.0 {
        return (false, String::new(), String::new());
    }

    let mut eth_connected = false;
    let mut eth_name = String::new();
    let mut wifi_ip = String::new();
    let mut eth_ip = String::new();
    let mut fallback_ip = String::new();

    unsafe {
        let mut cur = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !cur.is_null() {
            let adapter = &*cur;
            if adapter.OperStatus == IfOperStatusUp {
                let friendly = pwstr_lossy(adapter.FriendlyName);
                let desc = pwstr_lossy(adapter.Description);
                let combined_lower = format!("{} {}", friendly, desc).to_lowercase();
                let is_virtual = combined_lower.contains("virtual")
                    || combined_lower.contains("vmware")
                    || combined_lower.contains("hyper-v")
                    || combined_lower.contains("vethernet")
                    || combined_lower.contains("wsl")
                    || combined_lower.contains("loopback")
                    || combined_lower.contains("wintun")
                    || combined_lower.contains("clash")
                    || combined_lower.contains("mihomo")
                    || combined_lower.contains("tap-windows")
                    || combined_lower.contains("zerotier")
                    || combined_lower.contains("tailscale")
                    || combined_lower.contains("bluetooth");

                let ip = first_ipv4_string(adapter);
                let valid_ip = !ip.is_empty() && !ip.starts_with("127.") && !ip.starts_with("169.254.");

                if !is_virtual && adapter.IfType == IF_TYPE_ETHERNET_CSMACD && valid_ip {
                    eth_connected = true;
                    eth_name = if friendly.is_empty() {
                        "以太网".to_string()
                    } else {
                        friendly
                    };
                    eth_ip = ip.clone();
                } else if !is_virtual && adapter.IfType == 71 /* IF_TYPE_IEEE80211 */ && valid_ip {
                    wifi_ip = ip.clone();
                } else if !is_virtual && valid_ip && fallback_ip.is_empty() {
                    fallback_ip = ip;
                }
            }
            cur = adapter.Next;
        }
    }

    let best_ip = if !wifi_ip.is_empty() {
        wifi_ip
    } else if !eth_ip.is_empty() {
        eth_ip
    } else {
        fallback_ip
    };
    (eth_connected, eth_name, best_ip)
}

unsafe fn pwstr_lossy(p: windows::core::PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    p.to_string().unwrap_or_default()
}

unsafe fn first_ipv4_string(adapter: &IP_ADAPTER_ADDRESSES_LH) -> String {
    let mut u = adapter.FirstUnicastAddress;
    while !u.is_null() {
        let sa = (*u).Address.lpSockaddr;
        let sa_len = (*u).Address.iSockaddrLength;
        if !sa.is_null()
            && sa_len >= 0
            && (sa_len as usize) >= std::mem::size_of::<SOCKADDR_IN>()
            && (*sa).sa_family == AF_INET
        {
            let sin = std::ptr::read_unaligned(sa as *const SOCKADDR_IN);
            let bytes = sin.sin_addr.S_un.S_addr.to_ne_bytes();
            return format!("{}.{}.{}.{}", bytes[0], bytes[1], bytes[2], bytes[3]);
        }
        u = (*u).Next;
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_native_win11_bluetooth_and_network_gracefully_on_mta() {
        // Must execute on a clean MTA thread without toggling user's actual BT/Wi-Fi state!
        let handle = std::thread::spawn(|| query_connectivity_sync(true));
        let snap = handle.join().expect("connectivity query thread panicked");
        assert!(snap.initialized);
        println!(
            "Connectivity: BT(avail={}, on={}, devs={}) | WiFi(avail={}, on={}, conn={}, ssid='{}', sig={}%, nearby={}) | Eth(conn={}, name='{}') | IP={}",
            snap.summary.bt_available,
            snap.summary.bt_enabled,
            snap.bt_devices.len(),
            snap.summary.wifi_available,
            snap.summary.wifi_enabled,
            snap.summary.wifi_connected,
            snap.summary.wifi_ssid,
            snap.summary.wifi_signal,
            snap.wifi_networks.len(),
            snap.summary.ethernet_connected,
            snap.summary.ethernet_name,
            snap.summary.local_ip,
        );
        for d in snap.bt_devices.iter().take(5) {
            println!("  BT device: '{}' connected={} ble={}", d.name, d.connected, d.is_ble);
        }
        for n in snap.wifi_networks.iter().take(5) {
            println!(
                "  WiFi: '{}' sig={}% sec={} conn={} profile='{}'",
                n.ssid, n.signal, n.secured, n.connected, n.profile_name
            );
        }
    }

    #[test]
    fn builds_valid_escaped_wlan_xml_and_parses_bt_mac() {
        let xml = build_wlan_profile_xml("My<Cafe>&5G", "p@ss\"word'<1>", true, 9, 4);
        assert!(xml.contains("<name>My&lt;Cafe&gt;&amp;5G</name>"));
        assert!(xml.contains("<authentication>WPA3SAE</authentication>"));
        assert!(xml.contains("<encryption>AES</encryption>"));
        assert!(xml.contains("<keyMaterial>p@ss&quot;word&apos;&lt;1&gt;</keyMaterial>"));

        let open = build_wlan_profile_xml("PublicFree", "", false, 1, 0);
        assert!(open.contains("<authentication>open</authentication>"));
        assert!(open.contains("<encryption>none</encryption>"));
        assert!(open.contains("<connectionMode>manual</connectionMode>"));

        // Must refuse downgrading WPA2/WPA3 or 802.1X profiles to open/PSK
        assert!(would_downgrade_existing_wlan_profile(&xml, &open));
        let eap_xml = "<WLANProfile><MSM><security><authEncryption><authentication>WPA2</authentication><encryption>AES</encryption><useOneX>true</useOneX></authEncryption></security></MSM></WLANProfile>";
        assert!(would_downgrade_existing_wlan_profile(eap_xml, &xml));
        assert!(!would_downgrade_existing_wlan_profile(&open, &xml));

        assert_eq!(
            parse_bt_mac_from_str("BluetoothLE#BluetoothLEbc:17:b8:2f:a1:00-de:ad:be:ef:01:23"),
            Some(0xDEADBEEF0123)
        );
        // UTF-8 multi-byte Chinese & emoji strings must NEVER panic on byte boundaries!
        assert_eq!(
            parse_bt_mac_from_str("🎧我的蓝牙耳机-bc:17:b8:2f:a1:00"),
            Some(0xBC17B82FA100)
        );
        assert_eq!(parse_bt_mac_from_str("这是一个完全没有MAC地址的中文字符串🔥🔥🔥"), None);
    }

    #[test]
    fn zeroize_u16_guard_clears_buffer_on_early_return() {
        let mut secret: Vec<u16> = "s3cr3t-wifi-passphrase".encode_utf16().collect();
        let simulate_early_return = |buf: &mut [u16]| -> bool {
            let _guard = ZeroizeU16SliceGuard(buf);
            false
        };
        assert!(!simulate_early_return(&mut secret));
        assert!(secret.iter().all(|&unit| unit == 0));
    }
}
