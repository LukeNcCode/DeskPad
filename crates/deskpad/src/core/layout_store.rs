use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::core::{w, Interface, VARIANT};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, EnumDisplayMonitors, GetMonitorInfoW, InvalidateRect, HDC, HMONITOR,
    MONITORINFO,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, IServiceProvider,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Accessibility::{AccessibleObjectFromWindow, IAccessible};
use windows::Win32::UI::Controls::{
    LVM_GETITEMCOUNT, LVM_SETITEMPOSITION, LVS_AUTOARRANGE,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::Common::{ITEMIDLIST, STRRET};
use windows::Win32::UI::Shell::{
    FWF_AUTOARRANGE, IEnumIDList, IFolderView, IFolderView2, IShellBrowser, IShellFolder,
    IShellView, IShellWindows, SHCNE_UPDATEDIR, SHCNF_FLUSH, SHCNF_PATHW, SHCONTF_FOLDERS,
    SHCONTF_INCLUDEHIDDEN, SHCONTF_NONFOLDERS, SHChangeNotify, SHGDNF, SHGDN_FORPARSING,
    SHGDN_INFOLDER, SHGDN_NORMAL, SHGetDesktopFolder, SID_STopLevelBrowser, SVGIO_ALLVIEW,
    SVSI_POSITIONITEM, SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows, StrRetToBufW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_STYLE, GetWindowLongW, OBJID_CLIENT, PostMessageW, SMTO_ABORTIFHUNG, SendMessageTimeoutW,
    WM_COMMAND,
};

use crate::platform::desktop_icons;
use crate::platform::shortcuts;

const REFRESH_DESKTOP_CMD: usize = 0x7103;
static LOGGED_SHELLWINDOWS_FALLBACK: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct IconPos {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DesktopLayout {
    /// Legacy flat layout map (v2.1–v4.10.1), preserved untouched when writing per-display
    /// profiles so layouts saved on another monitor (e.g. laptop 2560x1600) are NEVER
    /// overwritten when switching desktop modes on an external monitor (e.g. 1920x1080).
    #[serde(default)]
    pub items: HashMap<String, IconPos>,
    /// Per-display-topology layout snapshots keyed by active monitor bounds + DPI signature
    /// (e.g. `"0,0,1920x1080@96"` vs `"0,0,2560x1600@144"`). Keeps laptop screen, external
    /// monitor, and multi-monitor layouts strictly isolated from one another.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub profiles: HashMap<String, HashMap<String, IconPos>>,
    #[serde(skip)]
    pub load_failed_io: bool,
}

impl DesktopLayout {
    pub fn load(path: &Path) -> Self {
        match crate::core::persistence::load_json_with_backup::<DesktopLayout>(path) {
            crate::core::persistence::LoadOutcome::Loaded(d) => d,
            crate::core::persistence::LoadOutcome::IoError => Self {
                load_failed_io: true,
                ..Self::default()
            },
            _ => Self::default(),
        }
    }

    pub fn save(&self, path: &Path) {
        if self.load_failed_io {
            return;
        }
        let _ = crate::core::persistence::atomic_write_json(path, self, true);
    }

    /// Returns true if an explicit snapshot already exists for `profile_key`.
    pub fn has_profile(&self, profile_key: &str) -> bool {
        self.profiles
            .get(profile_key)
            .map(|m| !m.is_empty())
            .unwrap_or(false)
    }

    /// Replaces the snapshot for `profile_key` while leaving every other display profile
    /// and legacy `self.items` untouched.
    pub fn replace_profile(&mut self, profile_key: &str, items: HashMap<String, IconPos>) {
        self.profiles.insert(profile_key.to_string(), items);
    }

    /// Merges freshly captured icon coordinates into `profile_key` so previously collected
    /// shortcuts keep their remembered positions on THIS display profile without touching
    /// any other display profile or mismatched legacy layout.
    pub fn merge_profile_from(
        &mut self,
        profile_key: &str,
        live: &DesktopLayout,
        work_rects: &[RECT],
    ) {
        let entry = self.profile_entry_mut(profile_key, work_rects);
        for (k, v) in &live.items {
            entry.insert(k.clone(), *v);
        }
    }

    /// Merges only specific lowercase item keys from `live` into `profile_key` (used when
    /// stashing newly installed shortcuts during Clean mode so Original Desktop's folder
    /// positions and other display profiles stay completely untouched).
    pub fn merge_profile_only_keys(
        &mut self,
        profile_key: &str,
        live: &DesktopLayout,
        keys: &[String],
        work_rects: &[RECT],
    ) {
        let entry = self.profile_entry_mut(profile_key, work_rects);
        for raw in keys {
            let k = raw.to_lowercase();
            if let Some(pos) = live.items.get(&k) {
                entry.insert(k, *pos);
            }
        }
    }

    /// Resolves the icon layout snapshot applicable to `profile_key`:
    /// 1. Uses the exact per-display profile if present.
    /// 2. Otherwise falls back to legacy flat `self.items` ONLY when its coordinates actually
    ///    fit the current display topology (preventing 2560x1600 laptop coords from smashing
    ///    onto a 1920x1080 external monitor).
    pub fn resolve_for_profile(
        &self,
        profile_key: &str,
        work_rects: &[RECT],
    ) -> Option<DesktopLayout> {
        if let Some(profile) = self.profiles.get(profile_key) {
            if !profile.is_empty() {
                return Some(DesktopLayout {
                    items: profile.clone(),
                    profiles: HashMap::new(),
                    load_failed_io: false,
                });
            }
        }
        if !self.items.is_empty() && layout_fits_monitor_work_rects(&self.items, work_rects) {
            return Some(DesktopLayout {
                items: self.items.clone(),
                profiles: HashMap::new(),
                load_failed_io: false,
            });
        }
        None
    }

    fn profile_entry_mut(
        &mut self,
        profile_key: &str,
        work_rects: &[RECT],
    ) -> &mut HashMap<String, IconPos> {
        if !self.profiles.contains_key(profile_key) {
            let seed = if !self.items.is_empty()
                && layout_fits_monitor_work_rects(&self.items, work_rects)
            {
                self.items.clone()
            } else {
                HashMap::new()
            };
            self.profiles.insert(profile_key.to_string(), seed);
        }
        self.profiles
            .get_mut(profile_key)
            .expect("profile entry just inserted")
    }
}

/// Checks whether a legacy flat coordinate map belongs to the current monitor topology.
/// Allows generous 64px top/bottom slack so toggling TopBar/Taskbar never causes a false mismatch,
/// while rejecting snapshots captured on a taller/wider/multi-monitor topology (e.g. y=1433 on 1080p).
pub fn layout_fits_monitor_work_rects(
    items: &HashMap<String, IconPos>,
    work_rects: &[RECT],
) -> bool {
    if items.is_empty() {
        return false;
    }
    if work_rects.is_empty() {
        return true;
    }
    for pos in items.values() {
        let inside_any = work_rects.iter().any(|r| {
            pos.x >= r.left - 48
                && pos.x <= r.right + 16
                && pos.y >= r.top - 64
                && pos.y <= r.bottom + 64
        });
        if !inside_any {
            return false;
        }
    }
    true
}

fn get_desktop_views_result() -> Result<(IShellView, IFolderView, IShellFolder), String> {
    unsafe {
        let shell_windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL)
            .map_err(|e| format!("CoCreateInstance(ShellWindows): {e:?}"))?;
        let empty = VARIANT::default();
        let mut hwnd: i32 = 0;
        let disp = shell_windows
            .FindWindowSW(&empty, &empty, SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)
            .map_err(|e| format!("FindWindowSW(SWC_DESKTOP, hwnd={hwnd:#x}): {e:?}"))?;
        let sp: IServiceProvider = disp
            .cast()
            .map_err(|e| format!("IDispatch->IServiceProvider (hwnd={hwnd:#x}): {e:?}"))?;
        let browser: IShellBrowser = sp
            .QueryService(&SID_STopLevelBrowser)
            .map_err(|e| format!("QueryService(SID_STopLevelBrowser): {e:?}"))?;
        let shell_view = browser
            .QueryActiveShellView()
            .map_err(|e| format!("QueryActiveShellView: {e:?}"))?;
        let folder_view: IFolderView = shell_view
            .cast()
            .map_err(|e| format!("IShellView->IFolderView: {e:?}"))?;
        let shell_folder: IShellFolder = folder_view
            .GetFolder()
            .map_err(|e| format!("IFolderView::GetFolder: {e:?}"))?;
        Ok((shell_view, folder_view, shell_folder))
    }
}

fn get_desktop_views() -> Option<(IShellView, IFolderView, IShellFolder)> {
    match get_desktop_views_result() {
        Ok(v) => {
            LOGGED_SHELLWINDOWS_FALLBACK.store(false, Ordering::Relaxed);
            Some(v)
        }
        Err(err) => {
            if !LOGGED_SHELLWINDOWS_FALLBACK.swap(true, Ordering::Relaxed) {
                crate::core::logger::log_warn(
                    "layout",
                    &format!(
                        "IShellWindows desktop lookup unavailable ({err}); using zero-injection SysListView32 fallback"
                    ),
                );
            }
            None
        }
    }
}

fn pidl_display_name(folder: &IShellFolder, pidl: *const ITEMIDLIST, flags: SHGDNF) -> Option<String> {
    unsafe {
        let mut strret = STRRET::default();
        folder.GetDisplayNameOf(pidl, flags, &mut strret).ok()?;
        let mut buf = [0u16; 520];
        StrRetToBufW(&mut strret, Some(pidl), &mut buf).ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        if len == 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

fn pidl_key(folder: &IShellFolder, pidl: *const ITEMIDLIST) -> Option<String> {
    pidl_display_name(folder, pidl, SHGDNF(SHGDN_INFOLDER.0 | SHGDN_FORPARSING.0))
        .map(|s| s.to_lowercase())
}

/// Builds a `display_name_lower -> Vec<parsing_key_lower>` lookup map directly from the in-process
/// `SHGetDesktopFolder()` COM shell folder (zero `IShellWindows` dependency, zero process injection).
/// Matches Explorer's exact shown icon text (including user's "hide known file extensions" setting)
/// to the canonical `IFolderView` parsing key (e.g. `"此电脑"` -> `"::{20d04fe0-...}"`, `"QQ"` -> `"qq.lnk"`).
fn build_desktop_display_to_parsing_map() -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    unsafe {
        let Ok(desktop) = SHGetDesktopFolder() else {
            return map;
        };
        let mut enum_list: Option<IEnumIDList> = None;
        let flags = (SHCONTF_FOLDERS.0 | SHCONTF_NONFOLDERS.0 | SHCONTF_INCLUDEHIDDEN.0) as u32;
        if desktop.EnumObjects(HWND::default(), flags, &mut enum_list).is_ok() {
            if let Some(enum_list) = enum_list {
                let mut batch = [std::ptr::null_mut::<ITEMIDLIST>(); 16];
                loop {
                    let mut fetched: u32 = 0;
                    let hr = enum_list.Next(&mut batch, Some(&mut fetched));
                    if fetched == 0 {
                        break;
                    }
                    for &pidl in batch.iter().take(fetched as usize) {
                        if !pidl.is_null() {
                            if let (Some(parsing), Some(normal)) = (
                                pidl_key(&desktop, pidl),
                                pidl_display_name(
                                    &desktop,
                                    pidl,
                                    SHGDNF(SHGDN_INFOLDER.0 | SHGDN_NORMAL.0),
                                )
                                .map(|s| s.to_lowercase()),
                            ) {
                                let entry = map.entry(normal).or_default();
                                if !entry.contains(&parsing) {
                                    entry.push(parsing);
                                }
                            }
                            CoTaskMemFree(Some(pidl as *const _));
                        }
                    }
                    if hr.is_err() || fetched < batch.len() as u32 {
                        break;
                    }
                }
            }
        }

        // Explicitly map standard Windows Desktop shell CLSIDs (This PC, Recycle Bin, Control
        // Panel, Network, User's Files) using their OS-localized display names so fallback keys
        // always match `IFolderView`'s canonical `::{GUID}` format regardless of Explorer flags.
        const DESKTOP_CLSIDS: &[&str] = &[
            "::{20d04fe0-3aea-1069-a2d8-08002b30309d}",
            "::{645ff040-5081-101b-9f08-00aa002f954e}",
            "::{5399e694-6ce5-4d6c-8fce-1d8870fdcba0}",
            "::{f02c1a0d-be21-4350-88b0-7367fc96ef3c}",
            "::{59031a47-3f72-44a7-89c5-5595fe6b30ee}",
        ];
        for clsid in DESKTOP_CLSIDS {
            let wide: Vec<u16> = clsid.encode_utf16().chain(std::iter::once(0)).collect();
            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            if desktop
                .ParseDisplayName(
                    HWND::default(),
                    None,
                    windows::core::PCWSTR(wide.as_ptr()),
                    None,
                    &mut pidl,
                    std::ptr::null_mut(),
                )
                .is_ok()
                && !pidl.is_null()
            {
                if let Some(normal) = pidl_display_name(
                    &desktop,
                    pidl,
                    SHGDNF(SHGDN_INFOLDER.0 | SHGDN_NORMAL.0),
                )
                .map(|s| s.to_lowercase())
                {
                    let entry = map.entry(normal).or_default();
                    let canonical = clsid.to_string();
                    if !entry.contains(&canonical) {
                        entry.push(canonical);
                    }
                }
                CoTaskMemFree(Some(pidl as *const _));
            }
        }
    }
    map
}

fn read_desktop_icon_size_96() -> i32 {
    unsafe {
        let mut val: u32 = 0;
        let mut size: u32 = std::mem::size_of::<u32>() as u32;
        let rc = RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\Shell\Bags\1\Desktop"),
            w!("IconSize"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut val as *mut u32 as *mut c_void),
            Some(&mut size),
        );
        if rc.is_ok() && (16..=256).contains(&val) {
            val as i32
        } else {
            48
        }
    }
}

/// Converts a `SysListView32` `IAccessible::accLocation` virtual-screen bounding rect into the
/// icon-origin coordinate in virtual-screen space (matching `MONITORINFO::rcWork`).
pub fn acc_bounds_to_icon_pos(
    screen_left: i32,
    screen_top: i32,
    bounds_width: i32,
    icon_size_px: i32,
    dpi: u32,
) -> IconPos {
    let x_off = ((bounds_width - icon_size_px) / 2).clamp(0, (bounds_width / 2).max(0));
    let y_off = ((2 * dpi.max(96) as i32) + 48) / 96;
    IconPos {
        x: screen_left + x_off,
        y: screen_top + y_off,
    }
}

/// Converts a virtual-screen icon coordinate (matching `MONITORINFO::rcWork`) into
/// `SysListView32` client coordinates given the ListView client origin `(0, 0)` in screen space
/// (e.g. `(-1920, 0)` when a 1920px secondary monitor is positioned left of primary).
pub fn screen_to_listview_client_pos(screen_pos: IconPos, client_origin: IconPos) -> IconPos {
    IconPos {
        x: screen_pos.x.saturating_sub(client_origin.x),
        y: screen_pos.y.saturating_sub(client_origin.y),
    }
}

/// Packs signed `(x, y)` `SysListView32` **client** coordinates into `LVM_SETITEMPOSITION`'s
/// `LPARAM`. Virtual-screen coordinates must be converted via `screen_to_listview_client_pos()`
/// first; signed 16-bit packing remains safe if a client offset is negative (e.g. clipped icon).
pub fn pack_lvm_position_lparam(x: i32, y: i32) -> LPARAM {
    let cx = x.clamp(i16::MIN as i32, i16::MAX as i32) as i16 as u16;
    let cy = y.clamp(i16::MIN as i32, i16::MAX as i32) as i16 as u16;
    let packed = ((cy as u32) << 16) | (cx as u32);
    LPARAM(packed as usize as isize)
}

/// Distinguishes a genuinely empty desktop (`count == 0`) from an Explorer MSAA read failure
/// (`count > 0 && entries.is_empty()`), preventing callers from overwriting saved layouts with `{}`.
fn finalize_listview_entries(
    count: usize,
    entries: Vec<(usize, String, IconPos)>,
) -> Option<Vec<(usize, String, IconPos)>> {
    if count > 0 && entries.is_empty() {
        return None;
    }
    Some(entries)
}

fn desktop_listview_item_count(lv: HWND) -> Option<usize> {
    let mut res: usize = 0;
    let ok = unsafe {
        SendMessageTimeoutW(
            lv,
            LVM_GETITEMCOUNT,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            500,
            Some(&mut res),
        )
    };
    if ok.0 == 0 {
        return None;
    }
    Some((res as i32).clamp(0, 4096) as usize)
}

fn desktop_listview_accessible(lv: HWND) -> Option<IAccessible> {
    unsafe {
        let mut raw: *mut c_void = std::ptr::null_mut();
        AccessibleObjectFromWindow(lv, OBJID_CLIENT.0 as u32, &IAccessible::IID, &mut raw).ok()?;
        if raw.is_null() {
            return None;
        }
        Some(IAccessible::from_raw(raw))
    }
}

fn desktop_listview_entries() -> Option<(HWND, Vec<(usize, String, IconPos)>)> {
    let (_, lv) = desktop_icons::find_desktop_defview()?;
    let count = desktop_listview_item_count(lv)?;
    if count == 0 {
        return Some((lv, Vec::new()));
    }
    let acc = desktop_listview_accessible(lv)?;
    // Desktop `SysListView32` hosts a single shared icon image list; keep window DPI so cell
    // offsets stay self-consistent across read/write passes (note: mixed-DPI secondary monitors
    // may still vary by a few pixels relative to `IFolderView` snapshots).
    let dpi = unsafe { GetDpiForWindow(lv).max(96) };
    let icon_size_px = ((read_desktop_icon_size_96() * dpi as i32) + 48) / 96;

    let mut out = Vec::with_capacity(count);
    unsafe {
        for idx in 0..count {
            let child = VARIANT::from((idx + 1) as i32);
            let Ok(bstr_name) = acc.get_accName(&child) else {
                continue;
            };
            let name = bstr_name.to_string();
            if name.is_empty() {
                continue;
            }
            let (mut left, mut top, mut width, mut height) = (0i32, 0i32, 0i32, 0i32);
            if acc
                .accLocation(&mut left, &mut top, &mut width, &mut height, &child)
                .is_err()
            {
                continue;
            }
            // `IAccessible::accLocation` returns virtual-screen coordinates matching `mi.rcWork`
            // (primary top-left is (0, 0); left/top secondary monitors are negative).
            let pos = acc_bounds_to_icon_pos(left, top, width, icon_size_px, dpi);
            out.push((idx, name.to_lowercase(), pos));
        }
    }
    let out = finalize_listview_entries(count, out)?;
    Some((lv, out))
}

fn capture_desktop_layout_via_listview() -> Option<DesktopLayout> {
    let (_, entries) = desktop_listview_entries()?;
    if entries.is_empty() {
        return Some(DesktopLayout::default());
    }
    let display_map = build_desktop_display_to_parsing_map();
    let mut used_keys: HashSet<String> = HashSet::with_capacity(entries.len());
    let mut items: HashMap<String, IconPos> = HashMap::with_capacity(entries.len());

    for (_, display_lower, pos) in entries {
        let key = if let Some(candidates) = display_map.get(&display_lower) {
            candidates
                .iter()
                .find(|c| !used_keys.contains(*c))
                .or_else(|| candidates.first())
                .cloned()
                .unwrap_or(display_lower)
        } else {
            display_lower
        };
        used_keys.insert(key.clone());
        items.insert(key, pos);
    }

    Some(DesktopLayout {
        items,
        profiles: HashMap::new(),
        load_failed_io: false,
    })
}

/// Captures exact `(x, y)` coordinates of every icon currently on the Windows Desktop.
/// Uses Explorer's documented `IFolderView` COM interface first, and automatically falls back to
/// zero-injection `IAccessible` + in-process `SHGetDesktopFolder()` if `IShellWindows` lost its
/// `SWC_DESKTOP` registration (e.g. after an Explorer restart while a folder window stayed open).
pub fn capture_desktop_layout() -> Option<DesktopLayout> {
    if let Some((_, view, folder)) = get_desktop_views() {
        unsafe {
            if let Ok(count) = view.ItemCount(SVGIO_ALLVIEW) {
                if count <= 0 {
                    return Some(DesktopLayout::default());
                }
                let mut items = HashMap::with_capacity((count as usize).min(4096));
                for idx in 0..count {
                    if let Ok(pidl) = view.Item(idx) {
                        if !pidl.is_null() {
                            if let (Some(key), Ok(pt)) =
                                (pidl_key(&folder, pidl), view.GetItemPosition(pidl))
                            {
                                items.insert(key, IconPos { x: pt.x, y: pt.y });
                            }
                            CoTaskMemFree(Some(pidl as *const _));
                        }
                    }
                }
                return Some(DesktopLayout {
                    items,
                    profiles: HashMap::new(),
                    load_failed_io: false,
                });
            }
        }
    }
    capture_desktop_layout_via_listview()
}

/// Notifies Windows Explorer to refresh Desktop directories immediately.
pub fn refresh_desktop_view() {
    unsafe {
        for dir in shortcuts::desktop_directories() {
            let wide: Vec<u16> = dir
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            SHChangeNotify(
                SHCNE_UPDATEDIR,
                SHCNF_PATHW | SHCNF_FLUSH,
                Some(wide.as_ptr() as *const _),
                None,
            );
        }
        if let Some((shell_view, _, _)) = get_desktop_views() {
            let _ = shell_view.Refresh();
        }
        if let Some((defview, _)) = desktop_icons::find_desktop_defview() {
            let _ = PostMessageW(defview, WM_COMMAND, WPARAM(REFRESH_DESKTOP_CMD), LPARAM(0));
        }
    }
}

/// Restores EVERY icon present in `layout` (app shortcuts + folders + documents + system icons)
/// back to its saved `(x, y)` coordinates in that snapshot. If `wait_for_filenames` is non-empty,
/// waits briefly until Explorer's Desktop view has populated those newly restored files first.
pub fn restore_full_layout(layout: &DesktopLayout, wait_for_filenames: &[String]) {
    refresh_desktop_view();
    if layout.items.is_empty() {
        return;
    }

    if !wait_for_filenames.is_empty() {
        let targets: HashSet<String> = wait_for_filenames
            .iter()
            .map(|s| s.to_lowercase())
            .collect();
        wait_until_present(&targets);
    } else {
        // Give Explorer a moment to finish updating items before positioning remaining icons
        thread::sleep(Duration::from_millis(160));
    }

    apply_positions_once(layout, None);
    thread::sleep(Duration::from_millis(180));
    apply_positions_once(layout, None);
}

/// Waits briefly until Explorer finishes removing `removed_filenames` from the Desktop view,
/// then applies `clean_layout` so Clean Desktop icon positions never fight Explorer's delete pass.
pub fn restore_full_layout_after_collect(layout: &DesktopLayout, removed_filenames: &[String]) {
    refresh_desktop_view();
    if !removed_filenames.is_empty() {
        let targets: HashSet<String> = removed_filenames
            .iter()
            .map(|s| s.to_lowercase())
            .collect();
        wait_until_absent(&targets);
    } else {
        thread::sleep(Duration::from_millis(160));
    }

    if layout.items.is_empty() {
        return;
    }

    apply_positions_once(layout, None);
    thread::sleep(Duration::from_millis(180));
    apply_positions_once(layout, None);
}

/// Waits briefly until collected files disappear from Desktop view (used before capturing an
/// initial Clean Desktop snapshot on a brand-new display profile).
pub fn wait_for_collect_removal(removed_filenames: &[String]) {
    refresh_desktop_view();
    if !removed_filenames.is_empty() {
        let targets: HashSet<String> = removed_filenames
            .iter()
            .map(|s| s.to_lowercase())
            .collect();
        wait_until_absent(&targets);
    } else {
        thread::sleep(Duration::from_millis(200));
    }
}

fn count_present_keys(
    targets: &HashSet<String>,
    cached_display_map: &mut Option<HashMap<String, Vec<String>>>,
) -> Option<usize> {
    if let Some((_, view, folder)) = get_desktop_views() {
        return Some(count_matching(&view, &folder, targets));
    }
    let (_, entries) = desktop_listview_entries()?;
    let display_map = cached_display_map.get_or_insert_with(build_desktop_display_to_parsing_map);
    let mut matched_keys: HashSet<String> = HashSet::new();
    for (_, display_lower, _) in entries {
        if let Some(candidates) = display_map.get(&display_lower) {
            for c in candidates {
                if targets.contains(c) && matched_keys.insert(c.clone()) {
                    break;
                }
            }
        } else if targets.contains(&display_lower) {
            matched_keys.insert(display_lower);
        }
    }
    Some(matched_keys.len())
}

fn wait_until_present(targets: &HashSet<String>) {
    let deadline = Instant::now() + Duration::from_millis(1600);
    let mut last_matched = 0usize;
    let mut stable_ticks = 0u32;
    let mut cached_display_map: Option<HashMap<String, Vec<String>>> = None;

    while Instant::now() < deadline {
        if let Some(matched) = count_present_keys(targets, &mut cached_display_map) {
            if matched >= targets.len() {
                break;
            }
            if matched > 0 && matched == last_matched {
                stable_ticks += 1;
                if stable_ticks >= 4 {
                    break;
                }
            } else {
                last_matched = matched;
                stable_ticks = 0;
            }
        }
        thread::sleep(Duration::from_millis(75));
    }
}

fn wait_until_absent(targets: &HashSet<String>) {
    let deadline = Instant::now() + Duration::from_millis(1200);
    let mut last_remaining = usize::MAX;
    let mut stable_ticks = 0u32;
    let mut cached_display_map: Option<HashMap<String, Vec<String>>> = None;

    while Instant::now() < deadline {
        if let Some(remaining) = count_present_keys(targets, &mut cached_display_map) {
            if remaining == 0 {
                break;
            }
            if remaining == last_remaining {
                stable_ticks += 1;
                if stable_ticks >= 4 {
                    break;
                }
            } else {
                last_remaining = remaining;
                stable_ticks = 0;
            }
        }
        thread::sleep(Duration::from_millis(75));
    }
}

fn count_matching(view: &IFolderView, folder: &IShellFolder, targets: &HashSet<String>) -> usize {
    unsafe {
        let Ok(count) = view.ItemCount(SVGIO_ALLVIEW) else {
            return 0;
        };
        let mut matched = 0usize;
        for idx in 0..count {
            if let Ok(pidl) = view.Item(idx) {
                if !pidl.is_null() {
                    if let Some(key) = pidl_key(folder, pidl) {
                        if targets.contains(&key) {
                            matched += 1;
                        }
                    }
                    CoTaskMemFree(Some(pidl as *const _));
                }
            }
        }
        matched
    }
}

unsafe extern "system" fn collect_monitor_work_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _rc: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let list = &mut *(lparam.0 as *mut Vec<RECT>);
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(hmon, &mut mi).as_bool() {
        let r = mi.rcWork;
        if r.right > r.left && r.bottom > r.top {
            list.push(r);
        }
    }
    BOOL(1)
}

pub fn active_monitor_work_rects() -> Vec<RECT> {
    let mut rects = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(collect_monitor_work_proc),
            LPARAM(&mut rects as *mut Vec<RECT> as isize),
        );
    }
    rects
}

unsafe extern "system" fn collect_monitor_topology_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _rc: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let list = &mut *(lparam.0 as *mut Vec<(RECT, u32)>);
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(hmon, &mut mi).as_bool() {
        let r = mi.rcMonitor;
        if r.right > r.left && r.bottom > r.top {
            let mut dx = 96u32;
            let mut dy = 96u32;
            let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            list.push((r, dx.max(96)));
        }
    }
    BOOL(1)
}

/// Formats a canonical display-topology key from monitor full bounds (`rcMonitor`, invariant to
/// TopBar/Taskbar work-area adjustments) and effective DPI.
pub fn format_display_profile_key(monitors: &[(RECT, u32)]) -> String {
    if monitors.is_empty() {
        return "default".to_string();
    }
    let mut sorted = monitors.to_vec();
    sorted.sort_by_key(|(r, dpi)| (r.left, r.top, r.right, r.bottom, *dpi));
    sorted
        .into_iter()
        .map(|(r, dpi)| {
            format!(
                "{},{},{}x{}@{}",
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                dpi.max(96)
            )
        })
        .collect::<Vec<_>>()
        .join("|")
}

/// Returns the deterministic display-profile key for the currently attached monitor topology
/// (e.g. `"0,0,1920x1080@96"` for an external 1080p monitor vs `"0,0,2560x1600@144"` for a laptop).
pub fn current_display_profile_key() -> String {
    let mut monitors: Vec<(RECT, u32)> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(collect_monitor_topology_proc),
            LPARAM(&mut monitors as *mut Vec<(RECT, u32)> as isize),
        );
    }
    format_display_profile_key(&monitors)
}

/// Ensures a saved desktop icon coordinate stays visible when restoring onto a display whose work
/// area shifted slightly (e.g. TopBar/Taskbar height changed):
/// - Leaves any coordinate already inside ANY active monitor's work area 100% untouched.
/// - Clamps out-of-bounds coordinates safely onto the nearest active monitor.
pub fn clamp_icon_pos_to_monitors(pos: IconPos, work_rects: &[RECT]) -> IconPos {
    if work_rects.is_empty() {
        return pos;
    }
    // Preserve exact pixel coordinate whenever it already lies inside an active monitor work area.
    for r in work_rects {
        let max_x = (r.right - 24).max(r.left);
        let max_y = (r.bottom - 24).max(r.top);
        if pos.x >= r.left && pos.x <= max_x && pos.y >= r.top && pos.y <= max_y {
            return pos;
        }
    }
    // Otherwise clamp to the nearest active monitor work area with clean visual margins.
    let mut best = pos;
    let mut best_dist_sq = i64::MAX;
    for r in work_rects {
        let min_x = (r.left + 16).min(r.right - 1);
        let max_x = (r.right - 64).max(min_x);
        let min_y = (r.top + 16).min(r.bottom - 1);
        let max_y = (r.bottom - 64).max(min_y);
        let cx = pos.x.clamp(min_x, max_x);
        let cy = pos.y.clamp(min_y, max_y);
        let dx = (pos.x - cx) as i64;
        let dy = (pos.y - cy) as i64;
        let dist_sq = dx.saturating_mul(dx).saturating_add(dy.saturating_mul(dy));
        if dist_sq < best_dist_sq {
            best_dist_sq = dist_sq;
            best = IconPos { x: cx, y: cy };
        }
    }
    best
}

fn apply_positions_via_listview(
    layout: &DesktopLayout,
    only_keys: Option<&HashSet<String>>,
    work_rects: &[RECT],
) {
    let Some((lv, entries)) = desktop_listview_entries() else {
        return;
    };
    unsafe {
        let style = GetWindowLongW(lv, GWL_STYLE) as u32;
        if (style & LVS_AUTOARRANGE) != 0 {
            return;
        }
    }
    if entries.is_empty() {
        return;
    }

    let display_map = build_desktop_display_to_parsing_map();
    let mut matched_keys: HashSet<String> = HashSet::new();
    let mut moves: Vec<(usize, IconPos, IconPos)> = Vec::new();
    let mut occupied: Vec<IconPos> = Vec::with_capacity(entries.len());

    for (idx, display_lower, current_pos) in entries {
        occupied.push(current_pos);
        let chosen_key = if let Some(candidates) = display_map.get(&display_lower) {
            candidates
                .iter()
                .find(|c| {
                    !matched_keys.contains(*c)
                        && only_keys.map(|s| s.contains(*c)).unwrap_or(true)
                        && layout.items.contains_key(*c)
                })
                .cloned()
        } else if only_keys
            .map(|s| s.contains(&display_lower))
            .unwrap_or(true)
            && layout.items.contains_key(&display_lower)
        {
            Some(display_lower)
        } else {
            None
        };

        if let Some(key) = chosen_key {
            if let Some(raw_target) = layout.items.get(&key) {
                matched_keys.insert(key);
                let target = clamp_icon_pos_to_monitors(*raw_target, work_rects);
                if (current_pos.x - target.x).abs() > 4 || (current_pos.y - target.y).abs() > 4 {
                    moves.push((idx, current_pos, target));
                }
            }
        }
    }

    if moves.is_empty() {
        return;
    }

    // Move icons targeting currently unoccupied grid slots first to minimize Snap-to-Grid nudges
    moves.sort_by_key(|(_, _, target)| {
        let collides = occupied
            .iter()
            .any(|cur| (cur.x - target.x).abs() <= 24 && (cur.y - target.y).abs() <= 24);
        collides as u8
    });

    let mut lv_origin = POINT { x: 0, y: 0 };
    if !unsafe { ClientToScreen(lv, &mut lv_origin) }.as_bool() {
        return;
    }
    let client_origin = IconPos {
        x: lv_origin.x,
        y: lv_origin.y,
    };

    unsafe {
        for (idx, _, target) in &moves {
            let client_target = screen_to_listview_client_pos(*target, client_origin);
            let _ = SendMessageTimeoutW(
                lv,
                LVM_SETITEMPOSITION,
                WPARAM(*idx),
                pack_lvm_position_lparam(client_target.x, client_target.y),
                SMTO_ABORTIFHUNG,
                500,
                None,
            );
        }
        let _ = InvalidateRect(lv, None, false);
    }
}

fn apply_positions_once(layout: &DesktopLayout, only_keys: Option<&HashSet<String>>) {
    let work_rects = active_monitor_work_rects();
    if let Some((_, view, folder)) = get_desktop_views() {
        unsafe {
            // Respect Windows Auto-Arrange if enabled
            if let Ok(v2) = view.cast::<IFolderView2>() {
                if let Ok(flags) = v2.GetCurrentFolderFlags() {
                    if (flags & FWF_AUTOARRANGE.0 as u32) != 0 {
                        return;
                    }
                }
            }

            if let Ok(count) = view.ItemCount(SVGIO_ALLVIEW) {
                let mut owned_pidls: Vec<*mut ITEMIDLIST> = Vec::new();
                let mut const_pidls: Vec<*const ITEMIDLIST> = Vec::new();
                let mut points: Vec<POINT> = Vec::new();

                for idx in 0..count {
                    if let Ok(pidl) = view.Item(idx) {
                        if !pidl.is_null() {
                            if let Some(key) = pidl_key(&folder, pidl) {
                                let allowed = only_keys.map(|s| s.contains(&key)).unwrap_or(true);
                                if allowed {
                                    if let Some(pos) = layout.items.get(&key) {
                                        let safe_pos = clamp_icon_pos_to_monitors(*pos, &work_rects);
                                        owned_pidls.push(pidl);
                                        const_pidls.push(pidl as *const ITEMIDLIST);
                                        points.push(POINT {
                                            x: safe_pos.x,
                                            y: safe_pos.y,
                                        });
                                        continue;
                                    }
                                }
                            }
                            CoTaskMemFree(Some(pidl as *const _));
                        }
                    }
                }

                if !const_pidls.is_empty() {
                    let _ = view.SelectAndPositionItems(
                        const_pidls.len() as u32,
                        const_pidls.as_ptr(),
                        Some(points.as_ptr()),
                        SVSI_POSITIONITEM.0 as u32,
                    );
                }

                for pidl in owned_pidls {
                    CoTaskMemFree(Some(pidl as *const _));
                }
                return;
            }
        }
    }

    apply_positions_via_listview(layout, only_keys, &work_rects);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_icon_pos_preserves_in_bounds_and_clamps_disconnected_monitor_coords() {
        let external_1080p = [RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        }];
        // In-bounds icon stays pixel-identical
        let ok = IconPos { x: 263, y: 425 };
        assert_eq!(clamp_icon_pos_to_monitors(ok, &external_1080p), ok);

        // Coordinate saved on a taller 2560x1600 screen (y=1350) clamps cleanly inside 1080p external screen
        let clamped = clamp_icon_pos_to_monitors(IconPos { x: 2200, y: 1350 }, &external_1080p);
        assert_eq!(clamped, IconPos { x: 1856, y: 976 });

        // Extended dual monitor with left secondary screen (negative X) keeps negative X untouched!
        let dual = [
            RECT { left: 0, top: 0, right: 1920, bottom: 1040 },
            RECT { left: -1920, top: 0, right: 0, bottom: 1040 },
        ];
        let on_left = IconPos { x: -400, y: 200 };
        assert_eq!(clamp_icon_pos_to_monitors(on_left, &dual), on_left);
    }

    #[test]
    fn display_profile_key_is_canonical_and_separates_laptop_external_and_dual_topologies() {
        let laptop = [(RECT { left: 0, top: 0, right: 2560, bottom: 1600 }, 144)];
        let external = [(RECT { left: 0, top: 0, right: 1920, bottom: 1080 }, 96)];
        let dual_ab = [
            (RECT { left: 0, top: 0, right: 2560, bottom: 1600 }, 144),
            (RECT { left: -1920, top: 0, right: 0, bottom: 1080 }, 96),
        ];
        let dual_ba = [dual_ab[1], dual_ab[0]];

        assert_eq!(format_display_profile_key(&laptop), "0,0,2560x1600@144");
        assert_eq!(format_display_profile_key(&external), "0,0,1920x1080@96");
        assert_eq!(
            format_display_profile_key(&dual_ab),
            format_display_profile_key(&dual_ba),
            "monitor enumeration order must not affect profile key"
        );
        assert_ne!(
            format_display_profile_key(&laptop),
            format_display_profile_key(&external)
        );
    }

    #[test]
    fn per_display_profiles_stay_isolated_and_reject_mismatched_legacy_resolution() {
        let laptop_work = [RECT { left: 0, top: 45, right: 2560, bottom: 1555 }];
        let ext_work = [RECT { left: 0, top: 30, right: 1920, bottom: 1050 }];
        let laptop_key = "0,0,2560x1600@144";
        let ext_key = "0,0,1920x1080@96";

        // Legacy layout captured on 2560x1600 laptop (contains y=1433)
        let mut layout = DesktopLayout::default();
        layout.items.insert("this_pc".into(), IconPos { x: 33, y: 47 });
        layout.items.insert("git bash.lnk".into(), IconPos { x: 33, y: 1433 });
        layout.items.insert("微机原理".into(), IconPos { x: 1528, y: 803 });

        // On 1920x1080 external screen, mismatched 2560x1600 legacy items MUST NOT be applied!
        assert!(
            layout.resolve_for_profile(ext_key, &ext_work).is_none(),
            "2560x1600 legacy layout (y=1433) must not smash onto 1920x1080 external display"
        );
        // On 2560x1600 laptop screen, the exact same legacy items fit and resolve cleanly!
        let resolved_laptop = layout
            .resolve_for_profile(laptop_key, &laptop_work)
            .expect("legacy 2560x1600 layout must match 2560x1600 laptop display");
        assert_eq!(resolved_laptop.items.get("git bash.lnk"), Some(&IconPos { x: 33, y: 1433 }));

        // Saving external-monitor layout into `ext_key` MUST NOT overwrite laptop's legacy items or laptop profile!
        let mut ext_live = DesktopLayout::default();
        ext_live.items.insert("this_pc".into(), IconPos { x: 22, y: 32 });
        ext_live.items.insert("微机原理".into(), IconPos { x: 1542, y: 797 });
        layout.merge_profile_from(ext_key, &ext_live, &ext_work);

        let resolved_ext = layout.resolve_for_profile(ext_key, &ext_work).unwrap();
        assert_eq!(resolved_ext.items.get("微机原理"), Some(&IconPos { x: 1542, y: 797 }));
        assert!(
            !resolved_ext.items.contains_key("git bash.lnk"),
            "external profile must not inherit mismatched 2560x1600 legacy coordinates"
        );
        // Laptop layout remains 100% preserved!
        let resolved_laptop_after = layout.resolve_for_profile(laptop_key, &laptop_work).unwrap();
        assert_eq!(
            resolved_laptop_after.items.get("微机原理"),
            Some(&IconPos { x: 1528, y: 803 })
        );
        assert_eq!(
            resolved_laptop_after.items.get("git bash.lnk"),
            Some(&IconPos { x: 33, y: 1433 })
        );
    }

    #[test]
    fn acc_bounds_and_lvm_lparam_roundtrip_positive_and_negative_coords() {
        // 100% DPI, 32px icons, 76px cell width: left=0 -> x=22, top=30 -> y=32
        assert_eq!(acc_bounds_to_icon_pos(0, 30, 76, 32, 96), IconPos { x: 22, y: 32 });
        // 150% DPI, 48px icons, 115px cell width: left=0 -> x=33, top=44 -> y=47
        assert_eq!(acc_bounds_to_icon_pos(0, 44, 115, 48, 144), IconPos { x: 33, y: 47 });

        // Negative client offset (e.g. clipped icon) packs and sign-extends cleanly as i16 pairs
        let lp = pack_lvm_position_lparam(-400, 200);
        let raw = lp.0 as usize as u32;
        let x = (raw & 0xFFFF) as u16 as i16 as i32;
        let y = ((raw >> 16) & 0xFFFF) as u16 as i16 as i32;
        assert_eq!((x, y), (-400, 200));
    }

    #[test]
    fn negative_origin_secondary_monitors_keep_screen_coords_consistent_with_listview_client() {
        let dual_left = [
            RECT { left: -1920, top: 0, right: 0, bottom: 1040 },
            RECT { left: 0, top: 0, right: 1920, bottom: 1040 },
        ];
        // When a 1920px secondary monitor sits LEFT of primary, `SysListView32` client (0,0) is
        // at virtual-screen (-1920, 0).
        let left_origin = IconPos { x: -1920, y: 0 };
        let primary_icon = IconPos { x: 33, y: 47 };
        let left_icon = IconPos { x: -400, y: 200 };

        let mut layout = HashMap::new();
        layout.insert("primary.lnk".into(), primary_icon);
        layout.insert("left.lnk".into(), left_icon);
        assert!(layout_fits_monitor_work_rects(&layout, &dual_left));
        assert_eq!(clamp_icon_pos_to_monitors(primary_icon, &dual_left), primary_icon);
        assert_eq!(clamp_icon_pos_to_monitors(left_icon, &dual_left), left_icon);

        // Sending to `LVM_SETITEMPOSITION` translates virtual-screen -> ListView client coords.
        let primary_client = screen_to_listview_client_pos(primary_icon, left_origin);
        let left_client = screen_to_listview_client_pos(left_icon, left_origin);
        assert_eq!(primary_client, IconPos { x: 1953, y: 47 });
        assert_eq!(left_client, IconPos { x: 1520, y: 200 });
        // Contrast: storing raw ListView client coord (1953, 47) would wrongly fail fit & clamp!
        let mut wrong_client_layout = HashMap::new();
        wrong_client_layout.insert("primary.lnk".into(), primary_client);
        assert!(!layout_fits_monitor_work_rects(&wrong_client_layout, &dual_left));
        assert_eq!(
            clamp_icon_pos_to_monitors(primary_client, &dual_left),
            IconPos { x: 1856, y: 47 }
        );

        // Pack & unpack translated client coords
        let lp = pack_lvm_position_lparam(primary_client.x, primary_client.y);
        let raw = lp.0 as usize as u32;
        assert_eq!((raw & 0xFFFF) as u16 as i16 as i32, 1953);
        assert_eq!(((raw >> 16) & 0xFFFF) as u16 as i16 as i32, 47);

        // Secondary monitor ABOVE primary: client (0, 0) is at virtual-screen (0, -1080).
        let dual_top = [
            RECT { left: 0, top: -1080, right: 1920, bottom: -40 },
            RECT { left: 0, top: 0, right: 1920, bottom: 1040 },
        ];
        let top_origin = IconPos { x: 0, y: -1080 };
        let top_icon = IconPos { x: 33, y: -900 };
        let mut top_layout = HashMap::new();
        top_layout.insert("primary.lnk".into(), primary_icon);
        top_layout.insert("top.lnk".into(), top_icon);
        assert!(layout_fits_monitor_work_rects(&top_layout, &dual_top));
        assert_eq!(
            screen_to_listview_client_pos(primary_icon, top_origin),
            IconPos { x: 33, y: 1127 }
        );
        assert_eq!(
            screen_to_listview_client_pos(top_icon, top_origin),
            IconPos { x: 33, y: 180 }
        );
    }

    #[test]
    fn finalize_listview_entries_rejects_total_msaa_failure_when_items_exist() {
        assert_eq!(finalize_listview_entries(0, Vec::new()), Some(Vec::new()));
        assert_eq!(
            finalize_listview_entries(5, Vec::new()),
            None,
            "count > 0 with empty MSAA output must return None instead of overwriting layout with empty map"
        );
        let sample = vec![(0usize, "this pc".to_string(), IconPos { x: 22, y: 32 })];
        assert_eq!(finalize_listview_entries(1, sample.clone()), Some(sample));
    }
}
