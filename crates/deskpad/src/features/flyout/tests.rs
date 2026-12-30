use super::*;

#[test]
fn settings_tabs_cover_all_toggles_and_fit_compact_panel_without_scrolling() {
    // Every single one of the 15 SettingsToggleId options must appear exactly once across the 4 tabs
    let mut all_ids = Vec::new();
    all_ids.extend(SETTINGS_DOCK_TOGGLES.iter().map(|&(id, _)| id));
    all_ids.extend(SETTINGS_TOPBAR_TOGGLES.iter().map(|&(id, _)| id));
    all_ids.extend(SETTINGS_MULTIMON_TOGGLES.iter().map(|&(id, _)| id));
    all_ids.extend(SETTINGS_SHORTCUT_TOGGLES.iter().map(|&(id, _)| id));
    all_ids.push(SettingsToggleId::AutoUpdate);
    all_ids.push(SettingsToggleId::BatterySaverFps);

    assert_eq!(all_ids.len(), 15, "all 15 toggle preferences must be mapped");
    for (i, &id) in all_ids.iter().enumerate() {
        assert!(
            !all_ids[i + 1..].contains(&id),
            "duplicate toggle {:?} across settings tabs",
            id
        );
    }

    // All 4 tabs (even with 6 fullscreen game blacklist chips) fit inside the compact fixed panel height!
    for tab in SettingsTab::ALL {
        let h_empty = settings_tab_content_height_dip(tab, 0);
        let h_full = settings_tab_content_height_dip(tab, 6);
        assert!(
            h_empty <= SETTINGS_PANEL_H_DIP && h_full <= SETTINGS_PANEL_H_DIP,
            "tab {:?} height ({} / {}) should fit within compact {} DIP panel",
            tab,
            h_empty,
            h_full,
            SETTINGS_PANEL_H_DIP
        );
    }
}

#[test]
fn qa14_tray_flyout_scrolls_to_access_beyond_25_icons() {
    let gpu = SharedGpuContext::new().expect("SharedGpuContext");
    let flyout = StatusFlyout::create(&gpu, HWND::default(), 96.0, SystemStatus::default())
        .expect("StatusFlyout::create");
    let mut inner = flyout.inner.borrow_mut();
    inner.kind = FlyoutKind::Tray;
    inner.tray_icons = (0..36)
        .map(|i| TrayIconItem {
            id: crate::platform::tray_proxy::TrayIconId {
                hwnd_raw: 0x400 + i as isize,
                uid: i,
            },
            pin_key: format!("tray_{i}"),
            target_hwnd: HWND::default(),
            uid: i,
            callback_msg: 0x0401,
            version: 4,
            guid: None,
            tooltip: format!("Tray {i}"),
            proc_name: format!("tray{i}.exe"),
            exe_path: None,
            hidden: false,
            pixels: None,
            last_valid_pixels: None,
            blink_dimmed: false,
            icon_version: 1,
            order_seq: i as u64,
        })
        .collect();
    let (pw, ph) = inner.compute_panel_size_dip();
    inner.panel_w_dip = pw;
    inner.panel_h_dip = ph;
    let _ = inner.renderer.resize((pw + 32.0) as u32, (ph + 32.0) as u32, 96.0);

    let mut reached = std::collections::HashSet::new();
    for _step in 0..8 {
        let p = inner.panel_rect_dip();
        let cols = inner.tray_cols();
        for vis in 0..(cols * 5) {
            let c = inner.tray_cell_rect(p, vis);
            if let Some(FlyoutHit::TrayIcon(idx)) =
                inner.hit_test((c.left + c.right) * 0.5, (c.top + c.bottom) * 0.5)
            {
                reached.insert(idx);
            }
        }
        inner.on_mouse_wheel(-120);
    }
    assert_eq!(
        reached.len(),
        36,
        "scrolling tray flyout must reach all 36 icons, only reached {}",
        reached.len()
    );
}

#[test]
fn qa16_volume_and_battery_flyouts_scroll_to_reach_all_items_and_active_item() {
    let gpu = SharedGpuContext::new().expect("SharedGpuContext");
    let flyout = StatusFlyout::create(&gpu, HWND::default(), 96.0, SystemStatus::default())
        .expect("StatusFlyout::create");
    let mut inner = flyout.inner.borrow_mut();

    // 1. Volume: 10 audio devices with #9 as default
    inner.kind = FlyoutKind::Volume;
    *inner.pending_audio_devices.lock().unwrap() = Some(
        (0..10)
            .map(|i| AudioDeviceInfo {
                id: format!("dev_{i}"),
                name: format!("Speaker {i}"),
                is_default: i == 9,
            })
            .collect(),
    );
    inner.consume_async_data();
    let (pw, ph) = inner.compute_panel_size_dip();
    inner.panel_w_dip = pw;
    inner.panel_h_dip = ph;
    let _ = inner.renderer.resize((pw + 32.0) as u32, (ph + 32.0) as u32, 96.0);
    let p = inner.panel_rect_dip();
    // Default device (#9) must be directly reachable right after data arrives!
    let mut reached_vol = std::collections::HashSet::new();
    let list_mid_x = (p.left + p.right) * 0.5;
    let list_mid_y = p.top + 128.0 + 36.0;
    inner.mouse_dip = (list_mid_x, list_mid_y);
    let mut saw_default_immediately = false;
    for row in 0..5 {
        let y = p.top + 128.0 + row as f32 * 36.0 + 18.0;
        if let Some(FlyoutHit::AudioDevice(idx)) = inner.hit_test(list_mid_x, y) {
            if idx == 9 {
                saw_default_immediately = true;
            }
            reached_vol.insert(idx);
        }
    }
    assert!(saw_default_immediately, "default audio device #9 should be visible on open");
    for _ in 0..10 {
        inner.on_mouse_wheel(120);
        for row in 0..5 {
            let y = p.top + 128.0 + row as f32 * 36.0 + 18.0;
            if let Some(FlyoutHit::AudioDevice(idx)) = inner.hit_test(list_mid_x, y) {
                reached_vol.insert(idx);
            }
        }
    }
    assert_eq!(reached_vol.len(), 10, "all 10 audio devices must be reachable via scroll");

    // 2. Battery: 10 power plans with #9 active
    inner.kind = FlyoutKind::Battery;
    *inner.pending_power_plans.lock().unwrap() = Some(
        (0..10)
            .map(|i| PowerPlanInfo {
                guid: windows::core::GUID::from_u128(i as u128 + 1),
                name: format!("Plan {i}"),
                active: i == 9,
            })
            .collect(),
    );
    inner.consume_async_data();
    let (pw, ph) = inner.compute_panel_size_dip();
    inner.panel_w_dip = pw;
    inner.panel_h_dip = ph;
    let _ = inner.renderer.resize((pw + 32.0) as u32, (ph + 32.0) as u32, 96.0);
    let p = inner.panel_rect_dip();
    let mut reached_bat = std::collections::HashSet::new();
    let mut saw_active_immediately = false;
    for row in 0..5 {
        let y = p.top + 126.0 + row as f32 * 36.0 + 18.0;
        if let Some(FlyoutHit::PowerPlan(idx)) = inner.hit_test((p.left + p.right) * 0.5, y) {
            if idx == 9 {
                saw_active_immediately = true;
            }
            reached_bat.insert(idx);
        }
    }
    assert!(saw_active_immediately, "active power plan #9 should be visible on open");
    for _ in 0..10 {
        inner.on_mouse_wheel(120);
        for row in 0..5 {
            let y = p.top + 126.0 + row as f32 * 36.0 + 18.0;
            if let Some(FlyoutHit::PowerPlan(idx)) = inner.hit_test((p.left + p.right) * 0.5, y) {
                reached_bat.insert(idx);
            }
        }
    }
    assert_eq!(reached_bat.len(), 10, "all 10 power plans must be reachable via scroll");
}

#[test]
fn qa17_game_blacklist_beyond_6_items_all_reachable_and_removable() {
    let h6 = settings_tab_content_height_dip(SettingsTab::System, 6);
    let h10 = settings_tab_content_height_dip(SettingsTab::System, 10);
    assert!(
        h10 > h6,
        "content height for 10 game blacklist entries ({h10}) MUST exceed 6 entries ({h6})"
    );

    let gpu = SharedGpuContext::new().expect("SharedGpuContext");
    let flyout = StatusFlyout::create(&gpu, HWND::default(), 96.0, SystemStatus::default())
        .expect("StatusFlyout::create");
    let mut inner = flyout.inner.borrow_mut();
    inner.kind = FlyoutKind::Settings;
    inner.settings_tab = SettingsTab::System;
    inner.settings_cfg.game_fullscreen_blacklist =
        (0..10).map(|i| format!("game_{i}.exe")).collect();
    let (pw, ph) = inner.compute_panel_size_dip();
    inner.panel_w_dip = pw;
    inner.panel_h_dip = ph;
    assert!(inner.settings_max_scroll() > 0.0, "10 game chips must enable scrolling");
    let p = inner.panel_rect_dip();
    let chips = inner.settings_game_chip_rects(p);
    assert_eq!(
        chips.len(),
        10,
        "all 10 game blacklist entries must have removable chip rects (not capped at 6)"
    );
}

#[test]
fn settings_appearance_tab_exposes_non_overlapping_dock_theme_controls() {
    let gpu = SharedGpuContext::new().expect("SharedGpuContext");
    let flyout = StatusFlyout::create(&gpu, HWND::default(), 96.0, SystemStatus::default())
        .expect("StatusFlyout::create");
    let mut inner = flyout.inner.borrow_mut();
    inner.kind = FlyoutKind::Settings;
    inner.settings_tab = SettingsTab::AppearanceDock;
    let (pw, ph) = inner.compute_panel_size_dip();
    inner.panel_w_dip = pw;
    inner.panel_h_dip = ph;
    let _ = inner.renderer.resize((pw + 32.0) as u32, (ph + 32.0) as u32, 96.0);

    let p = inner.panel_rect_dip();
    let global_rects = inner.settings_theme_rects(p);
    let dock_rects = inner.settings_dock_theme_rects(p);
    let slider_r = inner.settings_icon_slider_rect(p);

    // Strictly ordered vertically with zero overlap: global theme -> dock theme -> icon slider
    assert!(
        global_rects[0].0.bottom < dock_rects[0].0.top,
        "global theme row must sit cleanly above dock theme row"
    );
    assert!(
        dock_rects[0].0.bottom < slider_r.top,
        "dock theme row must sit cleanly above icon size slider"
    );

    // Clicking each Dock theme segment hits SettingsDockTheme and emits SetDockThemeMode
    for (r, mode, _) in dock_rects {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        assert_eq!(inner.hit_test(cx, cy), Some(FlyoutHit::SettingsDockTheme(mode)));
        inner.on_lbutton_up(cx, cy);
        assert_eq!(inner.settings_cfg.dock_theme_mode, mode);
    }

    let emitted = inner.pending_settings_actions.lock().unwrap().clone();
    assert_eq!(emitted.len(), 3);
    assert!(matches!(emitted[0], SettingsAction::SetDockThemeMode(DockThemeMode::Auto)));
    assert!(matches!(emitted[1], SettingsAction::SetDockThemeMode(DockThemeMode::Light)));
    assert!(matches!(emitted[2], SettingsAction::SetDockThemeMode(DockThemeMode::Dark)));
}
