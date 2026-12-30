use super::*;

#[test]
fn deduplicates_stub_launcher_exe_like_firefox_against_installed_runtime() {
    let pinned_ff = PinnedDockApp {
        match_key: r"c:\users\h1586\desktop\firefox.exe".to_string(),
        name: "Firefox".to_string(),
        launch_path: PathBuf::from(r"C:\Users\h1586\Desktop\Firefox.exe"),
        target_exe: Some(PathBuf::from(r"C:\Users\h1586\Desktop\Firefox.exe")),
        aumid: None,
        is_separator: false,
    };
    let mut remaining = HashMap::new();
    remaining.insert(
        r"c:\program files\mozilla firefox\firefox.exe".to_string(),
        RunningAppGroup {
            match_key: r"c:\program files\mozilla firefox\firefox.exe".to_string(),
            name: "firefox".to_string(),
            exe_path: Some(PathBuf::from(r"C:\Program Files\Mozilla Firefox\firefox.exe")),
            aumid: None,
            windows: Vec::new(),
            is_foreground: true,
        },
    );
    let matched = find_fallback_running_match(
        &pinned_ff,
        Path::new(r"C:\Users\h1586\AppData\Local\DeskPad\Vault\user\Firefox.exe"),
        Some(Path::new(r"C:\Users\h1586\AppData\Local\DeskPad\Vault\user\Firefox.exe")),
        None,
        &remaining,
    );
    assert_eq!(
        matched.as_deref(),
        Some(r"c:\program files\mozilla firefox\firefox.exe")
    );

    // Generic hosts like powershell.exe must NOT falsely merge across unrelated paths
    assert!(crate::features::dock::config::non_generic_exe_basename(Path::new(r"C:\Windows\System32\cmd.exe")).is_none());
    assert_eq!(
        crate::features::dock::config::non_generic_exe_basename(Path::new(r"C:\Users\h1586\Desktop\Firefox.exe")).as_deref(),
        Some("firefox.exe")
    );
}

#[test]
fn deduplicates_douyin_launcher_versioned_steam_discord_and_protects_office_and_pwas() {
    use crate::features::dock::config::{are_same_app_exes, canonical_app_root_dir};

    // 1. Douyin launcher -> versioned Douyin.exe (even with NO AUMID!)
    assert_eq!(
        canonical_app_root_dir(Path::new(r"C:\Program Files\ByteDance\douyin\douyin_launcher.exe")).as_deref(),
        Some(r"c:\program files\bytedance\douyin")
    );
    assert_eq!(
        canonical_app_root_dir(Path::new(r"C:\Program Files\ByteDance\douyin\4.8.0\douyin.exe")).as_deref(),
        Some(r"c:\program files\bytedance\douyin")
    );
    assert!(are_same_app_exes(
        Path::new(r"C:\Program Files\ByteDance\douyin\douyin_launcher.exe"),
        None,
        Path::new(r"C:\Program Files\ByteDance\douyin\4.8.0\douyin.exe"),
        None,
    ));
    // Even if launcher spawns a differently-named runtime exe inside the same Douyin root
    assert!(are_same_app_exes(
        Path::new(r"C:\Program Files\ByteDance\douyin\douyin_launcher.exe"),
        None,
        Path::new(r"C:\Program Files\ByteDance\douyin\4.8.0\AwemeDesktop.exe"),
        None,
    ));

    // 2. Steam.exe <-> bin\cef\cef.win64\steamwebhelper.exe & Discord Update.exe <-> app-1.0\Discord.exe
    assert!(are_same_app_exes(
        Path::new(r"D:\Program Files (x86)\Steam\Steam.exe"),
        None,
        Path::new(r"D:\Program Files (x86)\Steam\bin\cef\cef.win64\steamwebhelper.exe"),
        None,
    ));
    assert!(are_same_app_exes(
        Path::new(r"C:\Users\h1586\AppData\Local\Discord\Update.exe"),
        None,
        Path::new(r"C:\Users\h1586\AppData\Local\Discord\app-1.0.9275\Discord.exe"),
        None,
    ));

    // 3. Simultaneous Douyin launcher + main window inside WindowTracker merge into ONE group
    //    and promote main Douyin.exe over douyin_launcher.exe!
    let mut groups = Vec::new();
    window_tracker::insert_window_into_groups(
        &mut groups,
        TrackedWindow {
            hwnd: HWND(0x1001 as *mut _),
            title: "抖音".into(),
            minimized: false,
            is_foreground: false,
        },
        Some(PathBuf::from(r"C:\Program Files\ByteDance\douyin\douyin_launcher.exe")),
        None,
    );
    window_tracker::insert_window_into_groups(
        &mut groups,
        TrackedWindow {
            hwnd: HWND(0x1002 as *mut _),
            title: "抖音 - 记录美好生活".into(),
            minimized: false,
            is_foreground: true,
        },
        Some(PathBuf::from(r"C:\Program Files\ByteDance\douyin\4.8.0\douyin.exe")),
        None,
    );
    assert_eq!(groups.len(), 1, "Douyin launcher + main window must merge into 1 Dock icon");
    assert_eq!(groups[0].windows.len(), 2);
    assert!(groups[0].is_foreground);
    assert_eq!(
        groups[0].match_key,
        r"c:\program files\bytedance\douyin\4.8.0\douyin.exe"
    );

    // 4. Negative safety checks: NEVER falsely merge distinct apps!
    // Office Word vs Excel in shared Office16 folder
    assert!(!are_same_app_exes(
        Path::new(r"C:\Program Files\Microsoft Office\root\Office16\WINWORD.EXE"),
        None,
        Path::new(r"C:\Program Files\Microsoft Office\root\Office16\EXCEL.EXE"),
        None,
    ));
    // Chrome vs Chrome Douyin PWA (distinct AUMIDs!)
    assert!(!are_same_app_exes(
        Path::new(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
        Some("chrome"),
        Path::new(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
        Some("chrome._crx_douyin123"),
    ));
    // Same PWA AUMID between chrome_proxy.exe shortcut and running chrome.exe PWA window -> MATCHES!
    assert!(are_same_app_exes(
        Path::new(r"C:\Program Files\Google\Chrome\Application\chrome_proxy.exe"),
        Some("chrome._crx_douyin123"),
        Path::new(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
        Some("chrome._crx_douyin123"),
    ));
    // Two unrelated portable EXEs sitting directly on Desktop
    assert!(!are_same_app_exes(
        Path::new(r"C:\Users\h1586\Desktop\ToolA.exe"),
        None,
        Path::new(r"C:\Users\h1586\Desktop\ToolB.exe"),
        None,
    ));

    // Verify PROPVARIANT::default() (VT_EMPTY) formats as empty string (never fake AUMID)
    assert!(windows::core::PROPVARIANT::default().to_string().trim().is_empty());

    // 5. Sub-feature / timestamped shortcut AUMID fallback (e.g. Quark CloudDrive shortcut
    //    `QuarkClouddrive_1796461393645` -> running `7.7.0.1113\quark.exe` with AUMID `Quark`):
    //    matches unclaimed same-exe window while STILL protecting Chrome PWAs & Chrome profiles!
    let mut remaining = HashMap::new();
    remaining.insert(
        r"d:\users\h1586\appdata\local\programs\quark\7.7.0.1113\quark.exe".to_string(),
        RunningAppGroup {
            match_key: r"d:\users\h1586\appdata\local\programs\quark\7.7.0.1113\quark.exe"
                .to_string(),
            name: "quark".to_string(),
            exe_path: Some(PathBuf::from(
                r"D:\Users\h1586\AppData\Local\Programs\Quark\7.7.0.1113\quark.exe",
            )),
            aumid: Some("quark".to_string()),
            windows: Vec::new(),
            is_foreground: true,
        },
    );
    assert_eq!(
        find_unclaimed_same_exe_match(
            Path::new(r"C:\Users\h1586\AppData\Local\DeskPad\DockPins\夸克网盘.lnk"),
            Some(Path::new(r"D:\Users\h1586\AppData\Local\Programs\Quark\quark.exe")),
            Some("quarkclouddrive_1796461393645"),
            &remaining,
        )
        .as_deref(),
        Some(r"d:\users\h1586\appdata\local\programs\quark\7.7.0.1113\quark.exe")
    );

    // Chrome PWA (`_crx_`) & distinct Chrome profile (`.UserData.`) must NEVER cross-merge!
    let mut chrome_rem = HashMap::new();
    chrome_rem.insert(
        "aumid:chrome._crx_douyin123".to_string(),
        RunningAppGroup {
            match_key: "aumid:chrome._crx_douyin123".to_string(),
            name: "抖音".to_string(),
            exe_path: Some(PathBuf::from(
                r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            )),
            aumid: Some("chrome._crx_douyin123".to_string()),
            windows: Vec::new(),
            is_foreground: false,
        },
    );
    chrome_rem.insert(
        "profile2".to_string(),
        RunningAppGroup {
            match_key: "profile2".to_string(),
            name: "Chrome".to_string(),
            exe_path: Some(PathBuf::from(
                r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            )),
            aumid: Some("chrome.userdata.profile1".to_string()),
            windows: Vec::new(),
            is_foreground: false,
        },
    );
    assert!(
        find_unclaimed_same_exe_match(
            Path::new(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            Some(Path::new(r"C:\Program Files\Google\Chrome\Application\chrome.exe")),
            Some("chrome"),
            &chrome_rem,
        )
        .is_none()
    );
}

#[test]
fn trigger_strip_is_strict_subset_of_keep_alive_zone_preventing_oscillation() {
    let mon = RECT {
        left: 0,
        top: 0,
        right: 2560,
        bottom: 1600,
    };
    let dock_left = 1040;
    let dock_w = 480;
    let dpi = 144.0;
    let pill_h = 58.0;

    for x in [0, 50, 300, 700, 1040, 1280, 1520, 2000, 2559] {
        for y in [1596, 1597, 1598, 1599, 1600] {
            let pt = POINT { x, y };
            assert!(
                point_in_bottom_trigger_strip(pt, mon),
                "expected ({x},{y}) to be in trigger strip"
            );
            assert!(
                point_in_dock_keep_alive_zone(pt, mon, dock_left, dock_w, pill_h, dpi),
                "({x},{y}) triggered Dock without being in KeepAliveZone -> would oscillate!"
            );
        }
    }

    assert!(!point_in_dock_keep_alive_zone(
        POINT { x: 200, y: 1580 },
        mon,
        dock_left,
        dock_w,
        pill_h,
        dpi
    ));
    assert!(point_in_dock_keep_alive_zone(
        POINT { x: 1280, y: 1540 },
        mon,
        dock_left,
        dock_w,
        pill_h,
        dpi
    ));
}

#[test]
fn battery_saver_and_static_desktop_throttle_idle_poll_cadence() {
    assert_eq!(compute_idle_poll_interval_ms(true, true, Duration::from_millis(200)), 16);
    assert_eq!(compute_idle_poll_interval_ms(true, true, Duration::from_secs(2)), 50);
    assert_eq!(compute_idle_poll_interval_ms(false, true, Duration::from_millis(200)), 40);
    assert_eq!(compute_idle_poll_interval_ms(false, true, Duration::from_secs(2)), 100);
    // If user disables battery saver throttling, stays at AC cadence even on battery
    assert_eq!(compute_idle_poll_interval_ms(false, false, Duration::from_millis(200)), 16);
    assert_eq!(compute_idle_poll_interval_ms(false, false, Duration::from_secs(2)), 50);
}

#[test]
fn custom_dividers_support_multiple_bars_and_cross_divider_reordering() {
    let mut pinned = vec![
        PinnedDockApp {
            match_key: "a.exe".into(),
            name: "A".into(),
            launch_path: PathBuf::from("a.exe"),
            target_exe: Some(PathBuf::from("a.exe")),
            aumid: None,
            is_separator: false,
        },
        PinnedDockApp::new_divider(),
        PinnedDockApp {
            match_key: "b.exe".into(),
            name: "B".into(),
            launch_path: PathBuf::from("b.exe"),
            target_exe: Some(PathBuf::from("b.exe")),
            aumid: None,
            is_separator: false,
        },
        PinnedDockApp::new_divider(),
    ];
    assert!(pinned[1].is_divider());
    assert!(pinned[3].is_divider());
    assert_ne!(pinned[1].match_key, pinned[3].match_key);
    // Simulate dragging A across divider[1] to the right
    pinned.swap(0, 1);
    assert!(pinned[0].is_divider());
    assert_eq!(pinned[1].match_key, "a.exe");
    // Removing first divider leaves second divider intact
    let sep_key = pinned[0].match_key.clone();
    pinned.retain(|p| p.match_key != sep_key);
    assert_eq!(pinned.len(), 3);
    assert!(pinned[2].is_divider());
}

#[test]
fn running_divider_auto_appears_dedups_and_tracks_cross_drag() {
    // No unpinned apps -> hidden (0 extra width)
    assert_eq!(compute_running_divider_split(10, 0, false, false, false), None);
    // 0 left pinned apps -> hidden (no orphan divider)
    assert_eq!(compute_running_divider_split(0, 2, false, false, false), None);
    // 10 left pinned + 2 unpinned -> appears cleanly at index 10 (left of temp apps)
    assert_eq!(compute_running_divider_split(10, 2, false, false, false), Some(10));
    // Last left pinned slot is already a manual category divider -> deduplicated!
    assert_eq!(compute_running_divider_split(10, 2, true, false, false), None);
    // Dragging 1 of 2 unpinned apps left into Left Pinned Zone -> shifts to 11
    assert_eq!(compute_running_divider_split(10, 2, false, true, false), Some(11));
    // Dragging 1 of 2 unpinned apps right into Right Pinned Zone -> stays at 10 (1 temp app remains!)
    assert_eq!(compute_running_divider_split(10, 2, false, false, true), Some(10));
    // Dragging the ONLY unpinned app into Left OR Right Pinned Zone -> hides cleanly mid-drag!
    assert_eq!(compute_running_divider_split(10, 1, false, true, false), None);
    assert_eq!(compute_running_divider_split(10, 1, false, false, true), None);
}

#[test]
fn divider_based_left_right_pinned_zones_place_temp_apps_left_of_right_zone() {
    let mk_app = |k: &str| PinnedDockApp {
        match_key: k.into(),
        name: k.into(),
        launch_path: PathBuf::from(k),
        target_exe: Some(PathBuf::from(k)),
        aumid: None,
        is_separator: false,
    };

    // 1. User's exact layout: [Sep0, App1, App2, Sep3, Downloads] with show_launchpad_divider=false
    //    Temp running apps must be inserted at index 3 (strictly LEFT of Sep3 + Downloads!).
    let user_pinned = vec![
        PinnedDockApp::new_divider(),
        mk_app("chrome.exe"),
        mk_app("steam.exe"),
        PinnedDockApp::new_divider(),
        mk_app("downloads"),
    ];
    assert_eq!(compute_right_pinned_split(&user_pinned, false), 3);

    // 2. Multi-category left layout: [Sep0, Work1, Sep2, Chat1, Sep4, Downloads]
    //    Rightmost divider is Sep4 -> Left Zone=[0..4], Temp Apps inserted at 4, Right Zone=[Sep4, Downloads]!
    let multi_cat = vec![
        PinnedDockApp::new_divider(),
        mk_app("vscode.exe"),
        PinnedDockApp::new_divider(),
        mk_app("weixin.exe"),
        PinnedDockApp::new_divider(),
        mk_app("downloads"),
    ];
    assert_eq!(compute_right_pinned_split(&multi_cat, false), 4);

    // 3. Only a leading divider after Launchpad (show_launchpad_divider=false): [Sep0, App1, App2]
    //    Sep0 is NOT a right-zone divider -> falls back to len=3 (temp apps appear left of Trash).
    let leading_only = vec![
        PinnedDockApp::new_divider(),
        mk_app("chrome.exe"),
        mk_app("steam.exe"),
    ];
    assert_eq!(compute_right_pinned_split(&leading_only, false), 3);

    // 4. Built-in Launchpad divider enabled + custom divider at index 0 ([Sep0, Downloads]):
    //    Sep0 IS the right-zone divider (empty Left Zone, Temp Apps at 0, Right Zone=[Sep0, Downloads])!
    let right_only = vec![PinnedDockApp::new_divider(), mk_app("downloads")];
    assert_eq!(compute_right_pinned_split(&right_only, true), 0);

    // 5. No custom dividers at all -> falls back to len (left of Trash).
    let no_dividers = vec![mk_app("chrome.exe"), mk_app("steam.exe")];
    assert_eq!(compute_right_pinned_split(&no_dividers, true), 2);
    assert_eq!(compute_right_pinned_split(&no_dividers, false), 2);
}

#[test]
fn parses_taskband_favorites_pidl_stream_in_exact_order_and_rejects_corrupt_blobs() {
    use crate::features::dock::config::parse_taskband_favorites_pidls;

    // Valid minimal PIDL: 1 SHITEMID (cb=6, payload=[1,2,3,4]) + null terminator (0x0000) = 8 bytes
    let pidl1: [u8; 8] = [6, 0, 1, 2, 3, 4, 0, 0];
    let pidl2: [u8; 10] = [4, 0, 0xAA, 0xBB, 4, 0, 0xCC, 0xDD, 0, 0];

    let mut blob = Vec::new();
    blob.push(0x00);
    blob.extend_from_slice(&(pidl1.len() as u32).to_le_bytes());
    blob.extend_from_slice(&pidl1);
    blob.push(0x00);
    blob.extend_from_slice(&(pidl2.len() as u32).to_le_bytes());
    blob.extend_from_slice(&pidl2);
    blob.push(0xFF);

    let parsed = parse_taskband_favorites_pidls(&blob);
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0], &pidl1);
    assert_eq!(parsed[1], &pidl2);

    // Empty terminator-only blob (0 pinned taskbar items)
    assert!(parse_taskband_favorites_pidls(&[0xFF]).is_empty());
    assert!(parse_taskband_favorites_pidls(&[]).is_empty());

    // Truncated / malformed PIDL (missing 0x0000 terminator) must be rejected cleanly
    let bad_blob = [0x00, 4, 0, 0, 0, 10, 0, 1, 2, 0xFF];
    assert!(parse_taskband_favorites_pidls(&bad_blob).is_empty());
}

#[test]
fn clones_taskbar_shortcuts_into_isolated_backup_and_survives_source_deletion() {
    use crate::features::dock::config::{
        clone_windows_pinned_taskbar_into, extract_apps_folder_aumid,
        is_under_windows_taskbar_pins_dir, mirror_shortcut_into_dir,
    };

    let root = std::env::temp_dir().join(format!(
        "deskpad_pin_isolation_test_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let fake_tb = root
        .join("Microsoft")
        .join("Internet Explorer")
        .join("Quick Launch")
        .join("User Pinned")
        .join("TaskBar");
    let pins_dir = root.join("DockPins");
    std::fs::create_dir_all(&fake_tb).unwrap();

    let src_a = fake_tb.join("AppA.url");
    let src_b = fake_tb.join("AppA.url"); // same filename collision test via second dir
    let fake_tb2 = root.join("Other");
    std::fs::create_dir_all(&fake_tb2).unwrap();
    let src_b_other = fake_tb2.join("AppA.url");
    std::fs::write(&src_a, b"[InternetShortcut]\r\nURL=https://example.com/a\r\n").unwrap();
    std::fs::write(&src_b_other, b"[InternetShortcut]\r\nURL=https://example.com/b\r\n").unwrap();
    assert!(is_under_windows_taskbar_pins_dir(&src_a));
    assert!(!is_under_windows_taskbar_pins_dir(&pins_dir.join("AppA.url")));

    // 1. Mirror into DeskPad's isolated DockPins dir
    let mirrored_a = mirror_shortcut_into_dir(&src_a, &pins_dir, "AppA", "key:a");
    assert!(mirrored_a.starts_with(&pins_dir));
    assert!(mirrored_a.exists());

    // 2. Deleting original shortcut from native TaskBar must NOT break DeskPad's cloned copy!
    std::fs::remove_file(&src_a).unwrap();
    assert!(!src_b.exists());
    assert!(mirrored_a.exists());

    // 3. Different shortcut with identical filename gets deterministic hashed filename (zero clobber)
    let mirrored_b = mirror_shortcut_into_dir(&src_b_other, &pins_dir, "AppA", "key:b");
    assert!(mirrored_b.starts_with(&pins_dir));
    assert_ne!(mirrored_a, mirrored_b);
    assert!(mirrored_a.exists() && mirrored_b.exists());

    // 4. Snapshot backup save/load roundtrip + AppsFolder AUMID extraction
    let snap_path = root.join("dock_pins_backup.json");
    let uwp_path = PathBuf::from(r"shell:AppsFolder\Microsoft.WindowsTerminal_8wekyb3d8bbwe!App");
    assert_eq!(
        extract_apps_folder_aumid(&uwp_path).as_deref(),
        Some("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App")
    );
    let sample = vec![PinnedDockApp {
        match_key: "aumid:microsoft.windowsterminal_8wekyb3d8bbwe!app".to_string(),
        name: "终端".to_string(),
        launch_path: uwp_path,
        target_exe: None,
        aumid: Some("microsoft.windowsterminal_8wekyb3d8bbwe!app".to_string()),
        is_separator: false,
    }];
    DockConfig::save_snapshot(&snap_path, "test_backup", &sample);
    let loaded = DockConfig::load_snapshot(&snap_path).expect("snapshot loads cleanly");
    assert_eq!(loaded.source, "test_backup");
    assert_eq!(loaded.pinned.len(), 1);
    assert_eq!(loaded.pinned[0].name, "终端");

    // 5. Live read-only Windows Taskbar cloner smoke test (must never reference native TaskBar dir)
    let _com = ComGuard::init_sta();
    let live_cloned = clone_windows_pinned_taskbar_into(&pins_dir);
    for item in &live_cloned {
        assert!(
            !is_under_windows_taskbar_pins_dir(&item.launch_path),
            "cloned taskbar item {:?} must NEVER directly reference native User Pinned\\TaskBar!",
            item.launch_path
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn suppresses_ghost_dnd_during_fullscreen() {
    // 1. Transient Windows 11 auto-fullscreen Focus Assist (Launchpad / video / game)
    //    must NEVER flip DeskPad's DND indicator from false -> true!
    let (dnd, streak) = reconcile_do_not_disturb_state(false, 0, true, true);
    assert!(!dnd && streak == 0);
    let (dnd, streak) = reconcile_do_not_disturb_state(false, 1, true, true);
    assert!(!dnd && streak == 0);

    // 2. Single transient blip right as fullscreen exits also gets filtered (needs 2 normal ticks)
    let (dnd, streak) = reconcile_do_not_disturb_state(false, 0, true, false);
    assert!(!dnd && streak == 1);
    let (dnd, streak) = reconcile_do_not_disturb_state(false, streak, false, false);
    assert!(!dnd && streak == 0);

    // 3. Genuine persistent Windows Settings manual DND (2 consecutive non-fullscreen ticks) adopts true
    let (dnd, streak) = reconcile_do_not_disturb_state(false, 0, true, false);
    assert!(!dnd && streak == 1);
    let (dnd, streak) = reconcile_do_not_disturb_state(dnd, streak, true, false);
    assert!(dnd && streak == 2);

    // 4. Turning DND off turns off IMMEDIATELY (0 hysteresis)
    let (dnd, streak) = reconcile_do_not_disturb_state(true, 0, false, false);
    assert!(!dnd && streak == 0);
}

#[test]
fn tray_chevron_red_dot_ignores_pinned_tray_apps_and_flags_collapsed_ones() {
    let now = Instant::now();
    let make_tray = |hwnd_raw: isize, uid: u32, pin_key: &str, name: &str, exe: &str| TrayIconItem {
        id: TrayIconId { hwnd_raw, uid },
        pin_key: pin_key.into(),
        target_hwnd: HWND(hwnd_raw as *mut _),
        uid,
        callback_msg: 0,
        version: 4,
        guid: None,
        tooltip: name.into(),
        proc_name: name.into(),
        exe_path: Some(PathBuf::from(exe)),
        hidden: false,
        pixels: None,
        last_valid_pixels: None,
        blink_dimmed: false,
        icon_version: 1,
        order_seq: uid as u64,
    };
    let qq_tray = make_tray(0x1001, 1, "qq.exe#1", "QQ", r"C:\Program Files\Tencent\QQNT\QQ.exe");
    let feishu_tray = make_tray(
        0x2002,
        2,
        "feishu.exe#2",
        "飞书",
        r"C:\Users\u\AppData\Local\Feishu\Feishu.exe",
    );
    let qq_id = qq_tray.id;
    let feishu_id = feishu_tray.id;
    let all_trays = vec![qq_tray.clone(), feishu_tray.clone()];
    let pinned_trays = vec![qq_tray];

    // 1. Pinned QQ alerts -> QQ itself shows corner red dot + blink on TopBar, so `v` chevron stays clean!
    let qq_only = vec![AppMessageAlert {
        app_key: r"c:\program files\tencent\qqnt\qq.exe".into(),
        target_hwnd: None,
        tray_id: Some(qq_id),
        alerted_at: now,
        last_bounced_at: now,
        last_peeked_at: None,
    }];
    assert!(!has_collapsed_tray_alert(&qq_only, &all_trays, &pinned_trays));
    let qq_keys = collect_alerted_tray_keys(&qq_only, &all_trays);
    assert!(qq_keys.contains("qq.exe#1"));
    assert!(!qq_keys.contains("feishu.exe#2"));

    // 2. Unpinned Feishu inside `v` alerts -> `v` chevron red dot MUST light up AND Feishu key is marked!
    let with_feishu = vec![
        qq_only[0].clone(),
        AppMessageAlert {
            app_key: r"c:\users\u\appdata\local\feishu\feishu.exe".into(),
            target_hwnd: None,
            tray_id: Some(feishu_id),
            alerted_at: now,
            last_bounced_at: now,
            last_peeked_at: None,
        },
    ];
    assert!(has_collapsed_tray_alert(&with_feishu, &all_trays, &pinned_trays));
    let both_keys = collect_alerted_tray_keys(&with_feishu, &all_trays);
    assert!(both_keys.contains("qq.exe#1") && both_keys.contains("feishu.exe#2"));

    // 3. Non-activating alert peek guards (normal desktop -> peeks; fullscreen/DND/cooldown -> silent!)
    assert!(should_trigger_alert_peek(
        true,
        true,
        true,
        true,
        false,
        false,
        false,
        WindowFullscreenTier::Normal,
        true,
        true,
        None,
        None,
        now
    ));
    // Must NEVER interrupt fullscreen videos or games
    assert!(!should_trigger_alert_peek(
        true,
        true,
        true,
        true,
        false,
        false,
        false,
        WindowFullscreenTier::BorderlessFullscreen,
        true,
        true,
        None,
        None,
        now
    ));
    assert!(!should_trigger_alert_peek(
        true,
        true,
        true,
        true,
        false,
        false,
        false,
        WindowFullscreenTier::GameFullscreen,
        true,
        true,
        None,
        None,
        now
    ));
    // Fresh follow-up message (e.g. HSHELL_FLASH / unread count bump) peeks again cleanly after 2.5s!
    assert!(!should_trigger_alert_peek(
        true,
        true,
        true,
        true,
        false,
        false,
        false,
        WindowFullscreenTier::Normal,
        false,
        true,
        Some(now),
        Some(now),
        now + Duration::from_secs(2)
    ));
    assert!(should_trigger_alert_peek(
        true,
        true,
        true,
        true,
        false,
        false,
        false,
        WindowFullscreenTier::Normal,
        false,
        true,
        Some(now),
        Some(now),
        now + Duration::from_secs(3)
    ));
    // Continuous repetitive 400ms blink stays calm until 10s (zero 6s/10s deadlock!)
    assert!(!should_trigger_alert_peek(
        true,
        true,
        true,
        true,
        false,
        false,
        false,
        WindowFullscreenTier::Normal,
        false,
        false,
        Some(now),
        Some(now),
        now + Duration::from_secs(9)
    ));
    assert!(should_trigger_alert_peek(
        true,
        true,
        true,
        true,
        false,
        false,
        false,
        WindowFullscreenTier::Normal,
        false,
        false,
        Some(now),
        Some(now),
        now + Duration::from_secs(10)
    ));

    // 3. Dock icon exe-stem matching catches QQ even when pinned shortcut resolves to another subfolder
    let dock_qq = DockAppEntry {
        key: r"c:\users\u\desktop\qq.exe".into(),
        name: "QQ".into(),
        pinned: true,
        is_folder: false,
        is_separator: false,
        launch_path: None,
        target_exe: None,
        aumid: None,
        windows: Vec::new(),
        is_foreground: false,
        hover: Spring1D::new(0.0),
        bounce_t: 0.0,
        bounce_launch: false,
    };
    assert!(alert_key_matches_dock_entry(
        r"c:\program files\tencent\qqnt\qq.exe",
        &dock_qq
    ));
}

#[test]
fn matches_tray_apps_for_macos_wake_and_excludes_browsers_and_shell_hosts() {
    let make_tray = |uid: u32, exe: &str, callback_msg: u32, hidden: bool| TrayIconItem {
        id: TrayIconId {
            hwnd_raw: 0x3000 + uid as isize,
            uid,
        },
        pin_key: format!("tray#{}", uid),
        target_hwnd: HWND((0x3000 + uid as isize) as *mut _),
        uid,
        callback_msg,
        version: 4,
        guid: None,
        tooltip: "app".into(),
        proc_name: "app".into(),
        exe_path: Some(PathBuf::from(exe)),
        hidden,
        pixels: None,
        last_valid_pixels: None,
        blink_dimmed: false,
        icon_version: 1,
        order_seq: uid as u64,
    };
    let make_dock_app =
        |key: &str, launch: &str, target: Option<&str>, aumid: Option<&str>| DockAppEntry {
            key: key.into(),
            name: "app".into(),
            pinned: true,
            is_folder: false,
            is_separator: false,
            launch_path: Some(PathBuf::from(launch)),
            target_exe: target.map(PathBuf::from),
            aumid: aumid.map(str::to_string),
            windows: Vec::new(),
            is_foreground: false,
            hover: Spring1D::new(0.0),
            bounce_t: 0.0,
            bounce_launch: false,
        };

    // 1. WeChat 4.x (.lnk inside isolated DockPins -> target_exe matches live tray Weixin.exe!)
    let weixin_tray = make_tray(1, r"C:\Program Files\Tencent\Weixin\Weixin.exe", 0x0401, false);
    let weixin_dock = make_dock_app(
        r"c:\program files\tencent\weixin\weixin.exe",
        r"C:\Users\u\AppData\Local\DeskPad\DockPins\微信.lnk",
        Some(r"C:\Program Files\Tencent\Weixin\Weixin.exe"),
        None,
    );
    assert!(tray_item_matches_dock_entry(&weixin_tray, &weixin_dock));

    // 2. Discord Squirrel launcher (`Update.exe`) matches versioned runtime `app-1.0\Discord.exe` tray!
    let discord_tray = make_tray(
        2,
        r"C:\Users\u\AppData\Local\Discord\app-1.0.9275\Discord.exe",
        0x0401,
        false,
    );
    let discord_dock = make_dock_app(
        r"c:\users\u\appdata\local\discord\update.exe",
        r"C:\Users\u\AppData\Local\DeskPad\DockPins\Discord.lnk",
        Some(r"C:\Users\u\AppData\Local\Discord\Update.exe"),
        None,
    );
    assert!(tray_item_matches_dock_entry(&discord_tray, &discord_dock));

    // 3. Companion tray process (`LZTray.exe`) inside same install root matches `LegionZone.exe`!
    let lz_tray = make_tray(3, r"C:\Program Files\Lenovo\LegionZone\LZTray.exe", 0x0401, false);
    let lz_dock = make_dock_app(
        r"c:\program files\lenovo\legionzone\legionzone.exe",
        r"C:\Program Files\Lenovo\LegionZone\LegionZone.exe",
        Some(r"C:\Program Files\Lenovo\LegionZone\LegionZone.exe"),
        None,
    );
    assert!(tray_item_matches_dock_entry(&lz_tray, &lz_dock));

    // 4. Hidden tray icon or non-interactive callback_msg==0 must NEVER match
    let hidden_weixin = make_tray(4, r"C:\Program Files\Tencent\Weixin\Weixin.exe", 0x0401, true);
    let nocb_weixin = make_tray(5, r"C:\Program Files\Tencent\Weixin\Weixin.exe", 0, false);
    assert!(!tray_item_matches_dock_entry(&hidden_weixin, &weixin_dock));
    assert!(!tray_item_matches_dock_entry(&nocb_weixin, &weixin_dock));

    // 5. Browsers (Chrome) & Explorer must NEVER be diverted to tray-wake!
    let chrome_tray = make_tray(
        6,
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        0x0401,
        false,
    );
    let chrome_dock = make_dock_app(
        r"c:\program files\google\chrome\application\chrome.exe",
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
        None,
    );
    assert!(!tray_item_matches_dock_entry(&chrome_tray, &chrome_dock));

    // 6. Store / MSIX packaged app matches WindowsApps tray executable via PackageFamilyName!
    let store_tray = make_tray(
        7,
        r"C:\Program Files\WindowsApps\TencentWeChatLimited.forWindows10_3.9.12.0_x64__sdtnhv12ztn7p\WeChatApp.exe",
        0x0401,
        false,
    );
    let store_dock = make_dock_app(
        "aumid:tencentwechatlimited.forwindows10_sdtnhv12ztn7p!wechat",
        r"shell:AppsFolder\TencentWeChatLimited.forWindows10_sdtnhv12ztn7p!WeChat",
        None,
        Some("tencentwechatlimited.forwindows10_sdtnhv12ztn7p!wechat"),
    );
    assert!(tray_item_matches_dock_entry(&store_tray, &store_dock));
}

#[test]
fn builtin_finder_claims_explorer_running_groups_only() {
    let mk_group = |key: &str, exe: Option<&str>, aumid: Option<&str>| RunningAppGroup {
        match_key: key.to_string(),
        name: "app".to_string(),
        exe_path: exe.map(PathBuf::from),
        aumid: aumid.map(String::from),
        windows: Vec::new(),
        is_foreground: false,
    };
    assert!(is_explorer_running_group(&mk_group(
        r"c:\windows\explorer.exe",
        Some(r"C:\Windows\explorer.exe"),
        Some("microsoft.windows.explorer"),
    )));
    assert!(is_explorer_running_group(&mk_group(
        "aumid:microsoft.windows.explorer",
        None,
        Some("microsoft.windows.explorer"),
    )));
    assert!(is_explorer_running_group(&mk_group(
        r"d:\windows\explorer.exe",
        Some(r"D:\Windows\explorer.exe"),
        None,
    )));
    assert!(!is_explorer_running_group(&mk_group(
        r"c:\program files\google\chrome\application\chrome.exe",
        Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
        None,
    )));
}

#[test]
fn dock_cursor_proximity_ramps_smoothly_across_hwnd_margin_with_zero_jump() {
    let pill = rect(24.0, 48.0, 424.0, 108.0);
    let radius = 21.0;
    let cy = 78.0;

    // Inside the pill -> full 1.0 glow
    let (d_in, w_in) = dock_cursor_proximity((220.0, cy), pill, radius);
    assert_eq!(d_in, 0.0);
    assert!((w_in - 1.0).abs() < 1e-6);

    // Far outside (>= 136 DIP) -> completely 0.0
    let (_, w_far) = dock_cursor_proximity((pill.right + 140.0, cy), pill, radius);
    assert_eq!(w_far, 0.0);

    // Monotonic smooth increase approaching from 136 DIP -> 0 DIP
    let mut prev_w = 0.0f32;
    for step in (0..=136).rev().step_by(4) {
        let (_, w) = dock_cursor_proximity((pill.right + step as f32, cy), pill, radius);
        assert!(w >= prev_w - 1e-6, "proximity weight must increase monotonically");
        prev_w = w;
    }

    // Crossing the invisible 24 DIP Dock HWND boundary (25 DIP -> 24 DIP) must be near-zero delta!
    let (_, w_25) = dock_cursor_proximity((pill.right + 25.0, cy), pill, radius);
    let (_, w_24) = dock_cursor_proximity((pill.right + 24.0, cy), pill, radius);
    assert!(
        (w_24 - w_25).abs() < 0.015,
        "crossing HWND border must never jump (25px={}, 24px={})",
        w_25,
        w_24
    );
}

#[test]
fn qa11_crowded_dock_never_overlaps_icons_or_overflows_canvas() {
    let gpu = SharedGpuContext::new().expect("SharedGpuContext");
    let make_app = |i: usize| DockAppEntry {
        key: format!("app_{i}"),
        name: format!("App {i}"),
        pinned: true,
        is_folder: false,
        is_separator: false,
        launch_path: Some(PathBuf::from(format!("C:\\Apps\\App{i}.exe"))),
        target_exe: Some(PathBuf::from(format!("C:\\Apps\\App{i}.exe"))),
        aumid: None,
        windows: Vec::new(),
        is_foreground: false,
        hover: Spring1D::new(0.0),
        bounce_t: 0.0,
        bounce_launch: false,
    };

    // Case 1: 1920px @ 150% (1280 DIP) with 34 and 42 apps + Finder + Trash
    for app_count in [34usize, 42usize] {
        let cfg = DockConfig {
            enabled: false,
            top_bar_enabled: true,
            hide_native_taskbar: false,
            win_key_launchpad: false,
            dock_icon_size_dip: 40.0,
            show_dock_finder: true,
            show_dock_trash: true,
            show_launchpad_divider: true,
            show_trash_divider: true,
            load_failed_io: true,
            ..DockConfig::default()
        };
        let dock = LiquidGlassDock::create_with_config(HWND::default(), &gpu, cfg, false)
            .expect("dock create");
        let mut inner = dock.inner.borrow_mut();
        inner.mon_rect = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        inner.dpi = 144.0;
        inner.apps = (0..app_count).map(make_app).collect();
        let pill_w = inner.desired_pill_width_dip();
        let cw = pill_w + 48.0;
        let ch = inner.canvas_height_dip();
        let _ = inner.renderer.resize((cw * 1.5) as u32, (ch * 1.5) as u32, 144.0);
        let layout = inner.compute_layout(0.0);
        let trash = layout.trash.expect("trash visible");
        assert!(
            trash.right <= layout.pill.right + 0.5,
            "{app_count} apps: trash.right ({:.1}) overflows pill.right ({:.1})",
            trash.right,
            layout.pill.right
        );
        assert!(
            trash.right <= inner.renderer.width_dip() + 0.5,
            "{app_count} apps: trash.right ({:.1}) overflows canvas ({:.1})",
            trash.right,
            inner.renderer.width_dip()
        );
        let eff_icon = inner.effective_app_icon_size_dip(&layout);
        for pair in layout.apps.windows(2) {
            let c0 = (pair[0].left + pair[0].right) * 0.5;
            let c1 = (pair[1].left + pair[1].right) * 0.5;
            assert!(
                c1 - c0 + 0.5 >= eff_icon,
                "{app_count} apps: app center spacing ({:.1}) < drawn icon ({:.1})",
                c1 - c0,
                eff_icon
            );
        }
    }

    // Case 2: 1366px @ 125%, top_bar disabled (inline status), battery + 2 pinned trays + 24 apps
    let cfg = DockConfig {
        enabled: false,
        top_bar_enabled: false,
        hide_native_taskbar: false,
        win_key_launchpad: false,
        dock_icon_size_dip: 40.0,
        show_dock_finder: true,
        show_dock_trash: true,
        load_failed_io: true,
        ..DockConfig::default()
    };
    let dock = LiquidGlassDock::create_with_config(HWND::default(), &gpu, cfg, false)
        .expect("dock create inline");
    let mut inner = dock.inner.borrow_mut();
    inner.mon_rect = RECT { left: 0, top: 0, right: 1366, bottom: 768 };
    inner.dpi = 120.0;
    inner.status.has_battery = true;
    inner.pinned_tray_icons = (0..2)
        .map(|i| TrayIconItem {
            id: TrayIconId { hwnd_raw: 0x200 + i as isize, uid: i },
            pin_key: format!("t{i}"),
            target_hwnd: HWND::default(),
            uid: i,
            callback_msg: 0x0401,
            version: 4,
            guid: None,
            tooltip: format!("t{i}"),
            proc_name: format!("t{i}.exe"),
            exe_path: None,
            hidden: false,
            pixels: None,
            last_valid_pixels: None,
            blink_dimmed: false,
            icon_version: 1,
            order_seq: i as u64,
        })
        .collect();
    inner.apps = (0..24).map(make_app).collect();
    let pill_w = inner.desired_pill_width_dip();
    let cw = pill_w + 48.0;
    let ch = inner.canvas_height_dip();
    let _ = inner.renderer.resize((cw * 1.25) as u32, (ch * 1.25) as u32, 120.0);
    let layout = inner.compute_layout(0.0);
    assert!(
        layout.desktop_btn.right <= layout.pill.right + 0.5,
        "inline status desktop_btn.right ({:.1}) overflows pill.right ({:.1})",
        layout.desktop_btn.right,
        layout.pill.right
    );
}

#[test]
fn fs1_dock_evicts_closed_unpinned_icons_immediately_and_dedups_cpu_cache() {
    let gpu = SharedGpuContext::new().expect("SharedGpuContext");
    let cfg = DockConfig {
        enabled: false,
        top_bar_enabled: false,
        hide_native_taskbar: false,
        win_key_launchpad: false,
        spotlight_hotkey_enabled: false,
        clipboard_enabled: false,
        auto_update_enabled: false,
        load_failed_io: true,
        ..DockConfig::default()
    };
    let dock = LiquidGlassDock::create_with_config(HWND::default(), &gpu, cfg, false)
        .expect("isolated dock create");
    let mut inner = dock.inner.borrow_mut();

    // Only keep one live unpinned app; simulate 12 previously opened apps now closed.
    let fb = icon_loader::make_fallback_icon(32);
    inner.apps = vec![DockAppEntry {
        key: "live_app.exe".to_string(),
        name: "LiveApp".to_string(),
        pinned: false,
        is_folder: false,
        is_separator: false,
        launch_path: None,
        target_exe: None,
        aumid: None,
        windows: Vec::new(),
        is_foreground: false,
        hover: Spring1D::new(0.0),
        bounce_t: 0.0,
        bounce_launch: false,
    }];
    inner.renderer.ensure_icon("live_app.exe", &fb);
    inner.loaded_icon_keys.insert("live_app.exe".to_string());
    for i in 0..12usize {
        let k = format!("closed_{i}.exe");
        inner.renderer.ensure_icon(&k, &fb);
        inner.loaded_icon_keys.insert(k.clone());
        inner.placeholder_icon_keys.insert(k.clone());
        inner.loading_icon_keys.insert(k);
    }

    // Immediate GC MUST evict all 12 closed unpinned icons without waiting for +26 threshold!
    inner.gc_stale_app_icons();
    assert!(inner.loaded_icon_keys.contains("live_app.exe"));
    assert!(inner.renderer.get_icon("live_app.exe").is_some());
    for i in 0..12usize {
        let k = format!("closed_{i}.exe");
        assert!(
            !inner.loaded_icon_keys.contains(&k),
            "closed unpinned icon {k} must be evicted immediately"
        );
        assert!(
            !inner.placeholder_icon_keys.contains(&k),
            "closed placeholder {k} must be evicted immediately"
        );
        assert!(
            !inner.loading_icon_keys.contains(&k),
            "closed loading key {k} must be evicted immediately"
        );
        assert!(
            inner.renderer.get_icon(&k).is_none(),
            "closed GPU bitmap {k} must be evicted immediately"
        );
    }

    // TDR recovery reloads sys:launchpad from lightweight fallback pixels.
    let lp_fb = icon_loader::make_fallback_icon(32);
    inner.launchpad_icon_pixels = Some(lp_fb);
    inner.renderer.retain_icons(|_| false);
    assert!(inner.renderer.get_icon("sys:launchpad").is_none());
    inner.restore_icons_after_device_reset();
    assert!(
        inner.renderer.get_icon("sys:launchpad").is_some(),
        "TDR recovery must restore sys:launchpad from lightweight fallback pixels"
    );
}

#[test]
fn tray_sync_debounce_falls_back_immediately_when_set_timer_fails() {
    let mut pending = false;
    // SetTimer failure must NOT latch `tray_sync_pending = true` and must request immediate flush.
    assert!(begin_tray_sync_debounce(&mut pending, || false));
    assert!(!pending);
    // Subsequent update after failure must still be allowed to schedule normally.
    assert!(!begin_tray_sync_debounce(&mut pending, || true));
    assert!(pending);
    // While armed, burst updates coalesce without starting a second timer or flushing early.
    let mut called = false;
    assert!(!begin_tray_sync_debounce(&mut pending, || {
        called = true;
        true
    }));
    assert!(!called);
}
