use super::*;

#[test]
fn places_lyrics_in_exact_center_without_colliding_with_left_or_tray() {
    let mp = place_center_lyrics(1707.0, 4.0, 26.0, 420.0, 1260.0, Some(300.0))
        .expect("lyrics visible");
    let center_x = (mp.left + mp.right) * 0.5;
    assert!((center_x - 853.5).abs() < 0.5);
    assert!(mp.left >= 434.0);
    assert!(mp.right <= 1250.0);
}

#[test]
fn top_trigger_strip_is_strict_subset_of_keep_alive_zone() {
    let mon = RECT {
        left: 0,
        top: 0,
        right: 2560,
        bottom: 1600,
    };
    let bar_h = 45;
    let dpi = 144.0;
    for x in [0, 100, 640, 1280, 2000, 2559] {
        for y in [0, 1, 2] {
            let pt = POINT { x, y };
            assert!(point_in_top_trigger_strip(pt, mon));
            assert!(point_in_top_keep_alive_zone(pt, mon, bar_h, dpi));
        }
    }
    assert!(point_in_top_keep_alive_zone(POINT { x: 1280, y: 60 }, mon, bar_h, dpi));
    assert!(!point_in_top_keep_alive_zone(POINT { x: 1280, y: 120 }, mon, bar_h, dpi));
}

#[test]
fn update_pill_spec_tracks_phases_and_respects_version_dismissal() {
    let mut snap = UpdateSnapshot::default();
    assert!(update_pill_spec_for(&snap, None).is_none());

    snap.phase = UpdatePhase::Available {
        version: "4.11.0".into(),
        asset_name: "DeskPad-Setup-4.11.0.exe".into(),
        download_url: "https://github.com/LukeNcCode/DeskPad/releases/download/v4.11.0/DeskPad-Setup-4.11.0.exe".into(),
        size_bytes: 3_300_000,
        via_node: "GitHub 直连".into(),
        sha256: None,
    };
    assert_eq!(
        update_pill_spec_for(&snap, None),
        Some(("新版本 v4.11.0".to_string(), false, None))
    );
    // Right-clicking dismisses only the dismissed version, never a newer release!
    assert!(update_pill_spec_for(&snap, Some("4.11.0")).is_none());
    assert!(update_pill_spec_for(&snap, Some("4.10.0")).is_some());

    // Downloading / ReadyToInstall always display even if Available was dismissed earlier
    snap.phase = UpdatePhase::Downloading {
        version: "4.11.0".into(),
        downloaded: 500,
        total: 1000,
        via_node: "GH-Proxy".into(),
    };
    let (lbl, is_green, frac) = update_pill_spec_for(&snap, Some("4.11.0")).unwrap();
    assert_eq!(lbl, "更新 50%");
    assert!(!is_green);
    assert!((frac.unwrap() - 0.5).abs() < 0.001);

    snap.phase = UpdatePhase::ReadyToInstall {
        version: "4.11.0".into(),
        installer_path: std::path::PathBuf::from("DeskPad-Setup-4.11.0.exe"),
        sha256: "a".repeat(64),
    };
    assert_eq!(
        update_pill_spec_for(&snap, Some("4.11.0")),
        Some(("安装 v4.11.0".to_string(), true, None))
    );
}

#[test]
fn qa12_narrow_high_dpi_topbar_never_overlaps_app_name_and_tray() {
    let gpu = SharedGpuContext::new().expect("SharedGpuContext");
    for (mon_w, dpi) in [(1366, 192.0f32), (1280, 192.0f32)] {
        let mon = RECT {
            left: 0,
            top: 0,
            right: mon_w,
            bottom: 768,
        };
        let tb = TopMenuBar::create(&gpu, HWND::default(), mon, dpi, false, false, true, false)
            .expect("TopMenuBar::create");
        let mut inner = tb.inner.borrow_mut();
        inner.active_app_label = "Visual Studio Code".to_string();
        inner.status.has_battery = true;
        inner.status.battery_percent = 88;
        inner.brightness_available = true;
        inner.do_not_disturb = true;
        inner.keep_awake = true;
        inner.pinned_tray_icons = (0..6)
            .map(|i| TrayIconItem {
                id: crate::platform::tray_proxy::TrayIconId {
                    hwnd_raw: 0x100 + i as isize,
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

        let layout = inner.compute_layout();
        assert!(
            layout.app_name.right <= layout.tray_btn.left + 0.1,
            "{mon_w}@{dpi}: app_name.right ({:.1}) overlaps tray_btn.left ({:.1})",
            layout.app_name.right,
            layout.tray_btn.left
        );
        assert!(
            layout.tray_btn.left >= layout.logo.right,
            "{mon_w}@{dpi}: tray_btn.left ({:.1}) overlaps logo.right ({:.1})",
            layout.tray_btn.left,
            layout.logo.right
        );
        if let Some(first_pin) = layout.pinned_trays.first() {
            assert!(
                layout.tray_btn.right <= first_pin.left + 0.1,
                "{mon_w}@{dpi}: tray_btn overlaps first pinned tray"
            );
        }
    }
}
