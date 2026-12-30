use std::collections::{HashMap, HashSet};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::core::{Interface, VARIANT};
use windows::Win32::Foundation::{BOOL, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows::Win32::System::Com::{
    CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, IServiceProvider,
};
use windows::Win32::UI::Shell::Common::{ITEMIDLIST, STRRET};
use windows::Win32::UI::Shell::{
    FWF_AUTOARRANGE, IFolderView, IFolderView2, IShellBrowser, IShellFolder, IShellView,
    IShellWindows, SHCNE_UPDATEDIR, SHCNF_FLUSH, SHCNF_PATHW, SHChangeNotify, SHGDNF,
    SHGDN_FORPARSING, SHGDN_INFOLDER, SID_STopLevelBrowser, SVGIO_ALLVIEW, SVSI_POSITIONITEM,
    SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows, StrRetToBufW,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_COMMAND};

use crate::platform::desktop_icons;
use crate::platform::shortcuts;

const REFRESH_DESKTOP_CMD: usize = 0x7103;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct IconPos {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DesktopLayout {
    #[serde(default)]
    pub items: HashMap<String, IconPos>,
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

    /// Merges freshly captured icon coordinates into an existing layout map so previously
    /// collected shortcuts keep their remembered coordinates alongside newly collected ones.
    pub fn merge_from(&mut self, live: &DesktopLayout) {
        for (k, v) in &live.items {
            self.items.insert(k.clone(), *v);
        }
    }

    /// Merges only specific lowercase item keys from `live` into `self` (used when stashing
    /// newly installed shortcuts during Clean mode so Original Desktop's folder positions stay untouched!).
    pub fn merge_only_keys(&mut self, live: &DesktopLayout, keys: &[String]) {
        for raw in keys {
            let k = raw.to_lowercase();
            if let Some(pos) = live.items.get(&k) {
                self.items.insert(k, *pos);
            }
        }
    }
}

fn get_desktop_views() -> Option<(IShellView, IFolderView, IShellFolder)> {
    unsafe {
        let shell_windows: IShellWindows =
            CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).ok()?;
        let empty = VARIANT::default();
        let mut hwnd: i32 = 0;
        let disp = shell_windows
            .FindWindowSW(&empty, &empty, SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)
            .ok()?;
        let sp: IServiceProvider = disp.cast().ok()?;
        let browser: IShellBrowser = sp.QueryService(&SID_STopLevelBrowser).ok()?;
        let shell_view = browser.QueryActiveShellView().ok()?;
        let folder_view: IFolderView = shell_view.cast().ok()?;
        let shell_folder: IShellFolder = folder_view.GetFolder().ok()?;
        Some((shell_view, folder_view, shell_folder))
    }
}

fn pidl_key(folder: &IShellFolder, pidl: *const ITEMIDLIST) -> Option<String> {
    unsafe {
        let mut strret = STRRET::default();
        folder
            .GetDisplayNameOf(
                pidl,
                SHGDNF(SHGDN_INFOLDER.0 | SHGDN_FORPARSING.0),
                &mut strret,
            )
            .ok()?;
        let mut buf = [0u16; 520];
        StrRetToBufW(&mut strret, Some(pidl), &mut buf).ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        if len == 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..len]).to_lowercase())
    }
}

/// Captures exact `(x, y)` coordinates of every icon currently on the Windows Desktop
/// using Explorer's documented `IFolderView` COM interface (zero process injection).
pub fn capture_desktop_layout() -> Option<DesktopLayout> {
    let (_, view, folder) = get_desktop_views()?;
    unsafe {
        let count = view.ItemCount(SVGIO_ALLVIEW).ok()?;
        if count <= 0 {
            return Some(DesktopLayout::default());
        }
        let mut items = HashMap::with_capacity((count as usize).min(4096));

        for idx in 0..count {
            if let Ok(pidl) = view.Item(idx) {
                if !pidl.is_null() {
                    if let (Some(key), Ok(pt)) = (pidl_key(&folder, pidl), view.GetItemPosition(pidl))
                    {
                        items.insert(key, IconPos { x: pt.x, y: pt.y });
                    }
                    CoTaskMemFree(Some(pidl as *const _));
                }
            }
        }
        Some(DesktopLayout {
            items,
            load_failed_io: false,
        })
    }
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
        // Give Explorer a moment to finish removing vaulted shortcuts before positioning remaining icons
        thread::sleep(Duration::from_millis(160));
    }

    apply_positions_once(layout, None);
    thread::sleep(Duration::from_millis(180));
    apply_positions_once(layout, None);
}

fn wait_until_present(targets: &HashSet<String>) {
    let deadline = Instant::now() + Duration::from_millis(1600);
    let mut last_matched = 0usize;
    let mut stable_ticks = 0u32;

    while Instant::now() < deadline {
        if let Some((_, view, folder)) = get_desktop_views() {
            let matched = count_matching(&view, &folder, targets);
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

fn active_monitor_work_rects() -> Vec<RECT> {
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

/// Ensures a saved desktop icon coordinate stays visible when restoring onto a different display
/// topology (e.g. external monitor only, lower resolution, or unplugged secondary monitor):
/// - Leaves any coordinate already inside ANY active monitor's work area 100% untouched.
/// - Clamps coordinates from disconnected/shrunk screens safely onto the nearest active monitor.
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

fn apply_positions_once(layout: &DesktopLayout, only_keys: Option<&HashSet<String>>) {
    let Some((_, view, folder)) = get_desktop_views() else {
        return;
    };
    let work_rects = active_monitor_work_rects();
    unsafe {
        // Respect Windows Auto-Arrange if enabled
        if let Ok(v2) = view.cast::<IFolderView2>() {
            if let Ok(flags) = v2.GetCurrentFolderFlags() {
                if (flags & FWF_AUTOARRANGE.0 as u32) != 0 {
                    return;
                }
            }
        }

        let Ok(count) = view.ItemCount(SVGIO_ALLVIEW) else {
            return;
        };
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
    }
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
}
