#![windows_subsystem = "windows"]

mod core;
mod features;
mod graphics;
mod platform;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, TranslateMessage,
};

use crate::core::ipc::{
    SingleInstanceGuard, WM_DESKPAD_COLLECT, WM_DESKPAD_QUIT, WM_DESKPAD_RESTORE, WM_DESKPAD_SHOW,
    WM_DESKPAD_TOGGLE,
};
use crate::core::{anim, ipc, logger, win32_util};
use crate::features::launchpad;
use crate::features::spotlight::ntfs_index;
use crate::platform::{app_vault, desktop_icons, shortcuts, taskbar_guard};

#[derive(Debug, Clone, PartialEq, Eq)]
enum LaunchMode {
    /// Default launch (e.g. clicking pinned Taskbar icon): toggle if running, or start & show.
    Toggle,
    /// Silent background start (e.g. Windows startup `--silent`).
    Silent,
    /// Collect ONLY app shortcuts from Desktop into Launchpad Vault (documents/folders stay untouched!).
    Collect,
    /// Restore all vaulted app shortcuts back to Desktop at their exact remembered `(x, y)` coordinates.
    Restore,
    /// Called by uninstaller: restore all vaulted shortcuts + native taskbar + native desktop icons cleanly.
    UninstallRestore,
    /// Emergency one-shot native Windows 11 taskbar restore.
    RestoreTaskbar,
    /// Force show Launchpad.
    Show,
    /// Cleanly exit running background daemon.
    Quit,
    /// One-shot elevated helpers for Public Desktop app shortcuts only.
    MoveShortcuts(PathBuf, PathBuf),
    MoveDir(PathBuf, PathBuf),
    MoveFile(PathBuf, PathBuf),
    /// Short-lived out-of-process NTFS MFT/USN index builder so resident deskpad.exe never fragments its heap.
    IndexSync(PathBuf, PathBuf),
}

fn parse_mode() -> LaunchMode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return LaunchMode::Toggle;
    }
    match args[0].to_ascii_lowercase().as_str() {
        "--silent" | "-s" => LaunchMode::Silent,
        "--collect" => LaunchMode::Collect,
        "--restore" => LaunchMode::Restore,
        "--uninstall-restore" => LaunchMode::UninstallRestore,
        "--restore-taskbar" => LaunchMode::RestoreTaskbar,
        "--show" => LaunchMode::Show,
        "--quit" | "--exit" => LaunchMode::Quit,
        "--move-shortcuts" if args.len() >= 3 => {
            LaunchMode::MoveShortcuts(PathBuf::from(&args[1]), PathBuf::from(&args[2]))
        }
        "--move-dir" if args.len() >= 3 => {
            LaunchMode::MoveDir(PathBuf::from(&args[1]), PathBuf::from(&args[2]))
        }
        "--move-file" if args.len() >= 3 => {
            LaunchMode::MoveFile(PathBuf::from(&args[1]), PathBuf::from(&args[2]))
        }
        "--index-sync" if args.len() >= 3 => {
            LaunchMode::IndexSync(PathBuf::from(&args[1]), PathBuf::from(&args[2]))
        }
        _ => LaunchMode::Toggle,
    }
}

static PANIC_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
static PANIC_RESTORE_ARMED: AtomicBool = AtomicBool::new(false);

fn install_panic_safety_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if PANIC_IN_PROGRESS.swap(true, Ordering::AcqRel) {
            return;
        }
        // Under `panic = "abort"`, Drop never runs — restore the native Windows 11 taskbar and
        // desktop icons FIRST using lock-free cached state (only when this process is the primary
        // daemon), THEN persist full panic + backtrace to `crash.log`!
        if PANIC_RESTORE_ARMED.load(Ordering::Acquire) {
            taskbar_guard::restore_native_taskbar_lock_free();
            desktop_icons::set_desktop_icons_visible(true);
        }
        logger::log_panic(info);
        prev(info);
    }));
}

/// Safely removes DeskPad's local user-scoped transient folders (`Clipboard`, `Logs`) during
/// uninstall without EVER traversing directory junctions / reparse points.
fn cleanup_user_uninstall_dirs() {
    let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) else {
        return;
    };
    let root = local.join("DeskPad");
    if win32_util::has_reparse_point_in_ancestors(&root) {
        return;
    }
    for sub in ["Clipboard", "Logs"] {
        let dir = root.join(sub);
        remove_dir_non_reparse(&root, &dir, 0);
    }
}

fn remove_dir_non_reparse(base: &Path, dir: &Path, depth: u32) {
    if depth > 6 || !dir.exists() || win32_util::has_reparse_point_under(base, dir) {
        return;
    }
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if win32_util::has_reparse_point_under(base, &p) {
                continue;
            }
            if p.is_dir() {
                remove_dir_non_reparse(base, &p, depth + 1);
            } else {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
    let _ = std::fs::remove_dir(dir);
}

fn main() {
    install_panic_safety_hook();
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let _com_guard = win32_util::ComGuard::init_sta();

    let mode = parse_mode();

    // One-shot elevated utility commands exit immediately without touching IPC
    match &mode {
        LaunchMode::MoveShortcuts(src, dst) => {
            app_vault::run_move_shortcuts_command(src, dst);
            return;
        }
        LaunchMode::MoveDir(src, dst) => {
            app_vault::run_move_dir_command(src, dst);
            return;
        }
        LaunchMode::MoveFile(src, dst) => {
            app_vault::run_move_file_command(src, dst);
            return;
        }
        LaunchMode::IndexSync(cache, staging) => {
            let code = ntfs_index::run_index_sync_command(cache, staging);
            drop(_com_guard);
            std::process::exit(code);
        }
        LaunchMode::UninstallRestore => {
            let _ = ipc::notify_existing_instance(WM_DESKPAD_QUIT);
            // Wait cleanly for any running daemon instance to release its single-instance mutex
            // (up to 3s) instead of a blind fixed sleep that races with `restore_on_exit()`.
            let wait_start = std::time::Instant::now();
            let mut _held_guard = None;
            while wait_start.elapsed() < std::time::Duration::from_secs(3) {
                if let Ok(Some(g)) = SingleInstanceGuard::try_acquire() {
                    _held_guard = Some(g);
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(80));
            }
            taskbar_guard::restore_native_taskbar_from_saved_config();
            app_vault::prepare_uninstall_restore();
            cleanup_user_uninstall_dirs();
            return;
        }
        LaunchMode::RestoreTaskbar => {
            taskbar_guard::restore_native_taskbar_from_saved_config();
            return;
        }
        _ => {}
    }

    let forward_msg = match mode {
        LaunchMode::Silent => None,
        LaunchMode::Toggle => Some(WM_DESKPAD_TOGGLE),
        LaunchMode::Show => Some(WM_DESKPAD_SHOW),
        LaunchMode::Collect => Some(WM_DESKPAD_COLLECT),
        LaunchMode::Restore => Some(WM_DESKPAD_RESTORE),
        LaunchMode::Quit => Some(WM_DESKPAD_QUIT),
        LaunchMode::UninstallRestore
        | LaunchMode::RestoreTaskbar
        | LaunchMode::MoveShortcuts(_, _)
        | LaunchMode::MoveDir(_, _)
        | LaunchMode::MoveFile(_, _)
        | LaunchMode::IndexSync(_, _) => None,
    };

    if let Some(msg) = forward_msg {
        if ipc::notify_existing_instance(msg) {
            return;
        }
    }

    let _guard = match SingleInstanceGuard::try_acquire() {
        Ok(Some(g)) => g,
        Ok(None) | Err(_) => {
            if let Some(msg) = forward_msg {
                // Retry briefly in case Instance A is still finishing logon/GPU init before creating IPC HWND
                for _ in 0..12 {
                    if ipc::notify_existing_instance(msg) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            }
            return;
        }
    };

    if mode == LaunchMode::Quit {
        return;
    }

    PANIC_RESTORE_ARMED.store(true, Ordering::Release);
    logger::arm_crash_taskbar_restore();
    logger::init(&format!("{:?}", mode));

    // During logon boot (--silent), wait passively until Explorer finishes dismissing the Welcome
    // screen (returns in 0ms whenever Explorer is already running).
    if mode == LaunchMode::Silent {
        taskbar_guard::wait_for_explorer_shell(std::time::Duration::from_secs(10));
    } else {
        // Ensure native Windows Desktop icons layer is enabled when migrating from v2.0.0
        desktop_icons::set_desktop_icons_visible(true);
    }

    let defer_launchpad_load = mode == LaunchMode::Silent;
    let mut app = match launchpad::LaunchpadApp::create(defer_launchpad_load) {
        Ok(app) => {
            logger::log_info("app", "LaunchpadApp initialized cleanly");
            app
        }
        Err(e) => {
            logger::log_error("app", &format!("LaunchpadApp::create failed: {:?}", e));
            logger::flush();
            return;
        }
    };

    let stop_watchers = Arc::new(AtomicBool::new(false));
    shortcuts::spawn_desktop_watchers(app.ipc_hwnd, Arc::clone(&stop_watchers));

    match mode {
        LaunchMode::Silent => {
            // Keep TopBar & Dock working-set hot on boot; Launchpad warmup runs after 800ms.
        }
        LaunchMode::Collect => {
            app.handle_collect_apps();
        }
        LaunchMode::Restore => {
            app.handle_restore_apps();
        }
        LaunchMode::Toggle | LaunchMode::Show => {
            app.open();
        }
        LaunchMode::Quit
        | LaunchMode::UninstallRestore
        | LaunchMode::RestoreTaskbar
        | LaunchMode::MoveShortcuts(_, _)
        | LaunchMode::MoveDir(_, _)
        | LaunchMode::MoveFile(_, _)
        | LaunchMode::IndexSync(_, _) => {}
    }

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    stop_watchers.store(true, Ordering::Relaxed);
    drop(app);
    anim::shutdown_vsync_hub();
    logger::log_info("app", "DeskPad exited cleanly");
    logger::flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{config, layout_store};
    use crate::features::dock::config as dock_config;
    use crate::features::spotlight;
    use crate::graphics::{icon_loader, liquid_glass};
    use crate::platform::{system_status, window_tracker};

    #[test]
    fn verifies_win11_route1_layout_and_gpu_pipeline() {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        let _com_guard = win32_util::ComGuard::init_sta();

        assert!(
            desktop_icons::find_desktop_defview().is_some(),
            "Failed to locate Windows Desktop SHELLDLL_DefView"
        );

        let layout = layout_store::capture_desktop_layout();
        assert!(layout.is_some(), "Failed to capture desktop icon layout");
        let layout = layout.unwrap();
        let profile_key = layout_store::current_display_profile_key();
        assert!(!profile_key.is_empty());
        let mut keys: Vec<String> = layout
            .items
            .iter()
            .map(|(k, p)| format!("{}@({},{})", k, p.x, p.y))
            .collect();
        keys.sort();
        println!(
            "Captured {} desktop icon coordinates [profile={}]: {}",
            layout.items.len(),
            profile_key,
            keys.join(" | ")
        );

        let mut items = shortcuts::scan_launchpad_catalog(&[], &[]);
        let mut desktop_only: Vec<_> = items.iter().filter(|it| it.in_main_grid).cloned().collect();
        config::AppConfig::default().apply_affinity_order(
            &mut desktop_only,
            |it| it.id.as_str(),
            |it| it.name.as_str(),
            |it| it.affinity,
        );
        let grouped: Vec<String> = desktop_only
            .iter()
            .map(|it| format!("[{:?}] {}", it.affinity.category, it.name))
            .collect();
        println!("Affinity-sorted desktop ({} apps): {}", desktop_only.len(), grouped.join(" | "));
        for item in items.iter().take(8) {
            let px = icon_loader::load_app_icon(&item.target, &item.icon_source);
            assert!(px.width > 0 && px.height > 0);
            assert_eq!(px.bgra.len(), (px.width * px.height * 4) as usize);
        }
        // Also verify on-demand icon loading for a real shell:AppsFolder UWP/Store app
        if let Some(af_item) = items.iter().find(|it| it.is_apps_folder()) {
            let px = icon_loader::load_app_icon(&af_item.target, &af_item.icon_source);
            println!(
                "Loaded AppsFolder icon for '{}' ({}x{})",
                af_item.name, px.width, px.height
            );
            assert!(px.width > 0 && px.height > 0);
            assert_eq!(px.bgra.len(), (px.width * px.height * 4) as usize);
        }
        // Verify "此电脑" virtual CLSID entry is indexed, searchable (CN/Pinyin/EN), and loads a crisp native icon
        let this_pc = items
            .iter()
            .find(|it| it.name == "此电脑")
            .expect("Built-in '此电脑' entry must exist in Launchpad catalog");
        assert!(this_pc.search.match_score("此电脑").is_some());
        assert!(this_pc.search.match_score("cdn").is_some());
        assert!(this_pc.search.match_score("我的电脑").is_some());
        assert!(this_pc.search.match_score("this pc").is_some());
        let pc_px = icon_loader::load_app_icon(&this_pc.target, &this_pc.icon_source);
        let non_empty_px = pc_px.bgra.chunks_exact(4).filter(|p| p[3] > 0).count();
        println!(
            "Loaded '此电脑' native icon ({}x{}, opaque_pixels={})",
            pc_px.width, pc_px.height, non_empty_px
        );
        assert!(pc_px.width >= 64 && non_empty_px > 100);
        items.clear();

        // Test full Launchpad + Liquid Glass Dock + Top Menu Bar GPU pipeline WITHOUT touching the live taskbar/AppBar
        let test_dock_cfg = dock_config::DockConfig {
            enabled: true,
            hide_native_taskbar: false,
            auto_hide: true,
            dock_always_on_desktop: false,
            win_key_launchpad: false,
            top_bar_enabled: true,
            top_bar_auto_hide_in_fullscreen: true,
            top_bar_show_perf_monitor: true,
            multi_monitor_top_bar: true,
            dock_follow_cursor_monitor: true,
            theme_mode: dock_config::ThemeMode::Auto,
            dock_theme_mode: dock_config::DockThemeMode::Auto,
            dock_icon_size_dip: 36.0,
            battery_saver_dock_fps: true,
            game_fullscreen_blacklist: Vec::new(),
            show_dock_finder: true,
            show_dock_trash: true,
            show_launchpad_divider: true,
            show_trash_divider: true,
            spotlight_hotkey_enabled: false,
            screenshot_hotkey: dock_config::HotkeySpec::disabled(),
            clipboard_hotkey: dock_config::HotkeySpec::disabled(),
            clipboard_enabled: false,
            clipboard_retention_days: 7,
            auto_update_enabled: false,
            hot_corners: dock_config::HotCornersConfig::default(),
            original_taskbar_autohide: None,
            pinned: Vec::new(),
            pinned_tray_keys: Vec::new(),
            load_failed_io: false,
        };
        let t_silent = std::time::Instant::now();
        let app = launchpad::LaunchpadApp::create_for_test(test_dock_cfg, true)
            .expect("LaunchpadApp::create_for_test failed");
        println!(
            "Silent boot (SharedGpuContext + TopBar + Dock + Flyout + Menu + Launchpad shell) initialized in {:.0}ms",
            t_silent.elapsed().as_secs_f32() * 1000.0
        );
        assert!(!app.ipc_hwnd.is_invalid());
        assert!(!app.overlay_hwnd.is_invalid());
        let (has_flyout, has_top_bar, has_context_menu) = app.with_dock(|dock_opt| {
            let dock = dock_opt
                .expect("LiquidGlassDock should initialize cleanly (HLSL shader + D3D11 + D2D)");
            assert!(!dock.dock_hwnd.is_invalid());
            assert!(!dock.sentinel_hwnd.is_invalid());
            assert!(dock.has_system_icon("sys:launchpad"), "Launchpad icon must be uploaded on startup");
            assert!(dock.has_system_icon("sys:finder"), "Built-in Finder icon must be uploaded on startup");
            assert!(dock.has_system_icon("sys:trash_empty"), "Empty Trash icon must be uploaded on startup");
            assert!(dock.has_system_icon("sys:trash_full"), "Full Trash icon must be uploaded on startup");
            (dock.has_flyout(), dock.has_top_bar(), dock.has_context_menu())
        });

        let running = window_tracker::enumerate_running_apps(std::process::id());
        println!("WindowTracker enumerated {} running app groups", running.len());

        let status = system_status::query_system_status();
        assert!(!status.time_str.is_empty());
        assert!(!status.time_sec_str.is_empty());
        println!(
            "SystemStatus: {} ({}) | vol={}% muted={} | battery={}",
            status.time_sec_str,
            status.date_full_str,
            status.volume_percent,
            status.muted,
            status.has_battery
        );

        let audio_devs = system_status::list_audio_output_devices();
        println!("Audio outputs ({}): {:?}", audio_devs.len(), audio_devs.iter().map(|d| &d.name).collect::<Vec<_>>());

        let power_plans = system_status::list_power_plans();
        assert!(!power_plans.is_empty(), "Expected at least one Windows power plan");
        println!("Power plans ({}): {:?}", power_plans.len(), power_plans.iter().map(|p| (&p.name, p.active)).collect::<Vec<_>>());

        assert!(has_flyout, "Custom DWM Acrylic StatusFlyout should initialize cleanly");
        assert!(has_top_bar, "macOS-style DWM Acrylic TopMenuBar should initialize cleanly");
        assert!(has_context_menu, "Custom DWM Acrylic ContextMenu should initialize cleanly");
        let strip_luma = system_status::sample_screen_strip_luma(
            windows::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            48,
        );
        assert!(strip_luma.is_some(), "Top-strip screen luminance sampler should succeed");
        println!(
            "Theme probe: sys_light={} top_strip_luma={:.3}",
            system_status::is_system_light_theme(),
            strip_luma.unwrap()
        );
        assert_eq!(system_status::weekday_monday_first(2026, 12, 25), 4); // Friday
        assert_eq!(system_status::days_in_month(2024, 2), 29);
        assert_eq!(system_status::days_in_month(2026, 2), 28);

        let rb = system_status::query_recycle_bin();
        let rb_empty_px = icon_loader::load_recycle_bin_icon(false);
        let rb_full_px = icon_loader::load_recycle_bin_icon(true);
        assert!(rb_empty_px.width >= 32 && rb_full_px.width >= 32);
        // Verify lazy SpotlightBar Acrylic + SharedGpuContext creation without showing any window
        let test_gpu = liquid_glass::SharedGpuContext::new().expect("SharedGpuContext init");
        let sp = spotlight::SpotlightBar::create(&test_gpu, app.ipc_hwnd, false)
            .expect("SpotlightBar DWM Acrylic window init should succeed");
        assert!(!sp.hwnd.is_invalid() && !sp.is_open());
        drop(sp);
        println!(
            "RecycleBin: {} items ({}) | icons={}x{} & {}x{} | DND={} | Spotlight Acrylic OK",
            rb.item_count,
            system_status::format_bytes_human(rb.total_bytes),
            rb_empty_px.width,
            rb_empty_px.height,
            rb_full_px.width,
            rb_full_px.height,
            system_status::query_do_not_disturb()
        );

        drop(app);
    }
}
