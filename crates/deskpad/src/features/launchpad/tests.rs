use super::*;

#[test]
fn merges_overlapping_dirty_rects_into_disjoint_regions() {
    let mut rects = vec![
        RECT { left: 10, top: 10, right: 110, bottom: 110 },
        RECT { left: 100, top: 20, right: 200, bottom: 120 },
        RECT { left: 500, top: 300, right: 620, bottom: 420 },
    ];
    merge_overlapping_rects(&mut rects);
    assert_eq!(rects.len(), 2);
    assert_eq!(rects[0], RECT { left: 10, top: 10, right: 200, bottom: 120 });
    assert_eq!(rects[1], RECT { left: 500, top: 300, right: 620, bottom: 420 });
}

#[test]
fn builds_web_search_and_direct_urls_accurately() {
    assert_eq!(
        build_web_search_url("rust win32", "bing"),
        "https://www.bing.com/search?q=rust%20win32"
    );
    assert_eq!(
        build_web_search_url("必应搜索", "baidu"),
        "https://www.baidu.com/s?wd=%E5%BF%85%E5%BA%94%E6%90%9C%E7%B4%A2"
    );
    assert_eq!(
        build_web_search_url("a+b&c=1", "google"),
        "https://www.google.com/search?q=a%2Bb%26c%3D1"
    );
    assert_eq!(
        build_web_search_url("bilibili.com", "bing"),
        "https://bilibili.com"
    );
    assert_eq!(
        build_web_search_url("https://github.com/rust-lang/rust", "bing"),
        "https://github.com/rust-lang/rust"
    );
    assert_eq!(
        build_web_search_url("localhost:3000/app", "bing"),
        "http://localhost:3000/app"
    );
    // Version strings like "v3.4" must NOT be mistaken for direct URLs
    assert!(detect_direct_url("v3.4").is_none());
    assert!(detect_direct_url("foo bar.com").is_none());
}

fn create_headless_launchpad() -> Box<LaunchpadApp> {
    let cfg = crate::features::dock::config::DockConfig {
        enabled: false,
        top_bar_enabled: false,
        hide_native_taskbar: false,
        win_key_launchpad: false,
        spotlight_hotkey_enabled: false,
        clipboard_enabled: false,
        auto_update_enabled: false,
        load_failed_io: true,
        ..crate::features::dock::config::DockConfig::default()
    };
    LaunchpadApp::create_for_test(cfg, true).expect("headless LaunchpadApp")
}

fn mk_lp_item(id: &str, name: &str, in_main_grid: bool) -> AppShortcut {
    AppShortcut {
        id: id.to_string(),
        name: name.to_string(),
        target: LaunchTarget::AppsFolder {
            aumid: format!("Test.{}!App", id),
            target_path: None,
        },
        icon_source: shortcuts::IconSource::AppsFolder(format!("Test.{}!App", id)),
        affinity: crate::platform::app_catalog::AffinityRank {
            category: crate::platform::app_catalog::AppCategory::Other,
            sub_rank: 0,
        },
        in_main_grid,
        search: crate::features::launchpad::search::SearchIndex::build_with_aliases(name, &[]),
    }
}

#[test]
fn issue1_3_launchpad_page_flip_updates_enter_target() {
    let app = create_headless_launchpad();
    let mut inner = app.inner.borrow_mut();
    let _ = inner.renderer.resize(1024, 768, 96.0);
    inner.state = VisibilityState::Open;
    inner.items = (0..27)
        .map(|i| mk_lp_item(&format!("ex_{i:04}"), &format!("Example{i:04}"), true))
        .collect();
    inner.main_grid_count = 27;
    inner.query = "Example".to_string();
    inner.rebuild_filter();
    assert_eq!(inner.selected_idx, Some(0));

    // PageDown -> page 2 (items 24..26)
    inner.on_key_down(VK_NEXT);
    assert_eq!(inner.current_page, 1);
    assert_eq!(inner.selected_idx, Some(24), "PageDown must advance selected_idx to page 2");

    // PageUp -> back to page 1, then mouse wheel down -> page 2
    inner.on_key_down(VK_PRIOR);
    assert_eq!(inner.current_page, 0);
    inner.on_mouse_wheel(-120, false);
    assert_eq!(inner.current_page, 1);
    assert_eq!(inner.selected_idx, Some(24), "Wheel page flip must advance selected_idx to page 2");

    inner.on_key_down(VK_RETURN);
    let launched = inner.pending_launch.as_ref().expect("Enter must queue launch");
    assert!(
        matches!(&launched.0, LaunchTarget::AppsFolder { aumid, .. } if aumid.contains("ex_0024")),
        "Enter on page 2 MUST launch page 2 item (ex_0024), got {:?}",
        launched.0
    );
}

#[test]
fn qa01_and_qa02_launchpad_jump_and_filter_keep_icons_and_frame1_visible() {
    let app = create_headless_launchpad();
    let mut inner = app.inner.borrow_mut();
    let _ = inner.renderer.resize(1024, 768, 96.0);
    inner.state = VisibilityState::Open;
    inner.items = (0..144)
        .map(|i| mk_lp_item(&format!("app_{i:03}"), &format!("QAApp{i:03}"), false))
        .collect();
    inner.main_grid_count = 0;
    inner.query = "QAApp".to_string();
    inner.rebuild_filter();
    inner.snap_visual_slots();

    // QA-01: Jump straight from page 1 to last page (page 6) via End -> every visible item
    // during animation must have either a real icon or shared placeholder bitmap (0 missing!)
    inner.on_key_down(VK_END);
    assert_eq!(inner.current_page, 5);
    let layout = inner.compute_layout();
    let w = inner.renderer.width_dip();
    let mut missing_steps = 0usize;
    for _step in 0..30 {
        inner.last_frame = Instant::now() - Duration::from_millis(16);
        let _ = inner.tick_animation();
        for (pos, &item_idx) in inner.filtered_indices.iter().enumerate() {
            let id = &inner.items[item_idx].id;
            let sx = inner
                .visuals
                .get(id)
                .map(|s| s.x.pos)
                .unwrap_or_else(|| inner.slot_center(&layout, pos, inner.page_offset.pos).0);
            if sx + layout.cell_w >= -40.0 && sx - layout.cell_w <= w + 40.0 {
                if inner.tile_bitmap_for(id).is_none() {
                    missing_steps += 1;
                }
            }
        }
    }
    assert_eq!(missing_steps, 0, "QA-01: no visible tile during page jump may miss a bitmap");

    // QA-02: Narrow filter directly to the last item (`QAApp143`, previously at page 6 ~5977 DIP)
    inner.query = "QAApp143".to_string();
    inner.rebuild_filter();
    let x1 = inner
        .visuals
        .get("app_143")
        .map(|s| s.x.pos)
        .unwrap_or(-9999.0);
    assert!(
        x1 >= 0.0 && x1 <= w,
        "QA-02: single filtered result from page 6 MUST be on-screen on frame 1 (got x={x1:.1}, w={w:.1})"
    );
}

#[test]
fn qa03_long_search_query_scrolls_text_so_caret_tail_stays_visible() {
    let app = create_headless_launchpad();
    let mut inner = app.inner.borrow_mut();
    let _ = inner.renderer.resize(1024, 768, 96.0);
    let long_q = "asample-qa-long-query-for-deskpad-search-2026-end-98765";
    inner.query = long_q.to_string();
    let layout = inner.compute_layout();
    let text_left = layout.search_rect.left + 38.0;
    let text_right = layout.search_rect.right - 34.0;
    let avail_w = text_right - text_left;
    let (full_w, scroll_x, caret_x) = inner.search_text_scroll_metrics(long_q, avail_w);
    assert!(full_w > avail_w, "test query must overflow search box width");
    assert!(
        scroll_x > 100.0,
        "QA-03: long search query must scroll horizontally (scroll_x={scroll_x:.1})"
    );
    assert!(
        caret_x >= 0.0 && caret_x <= avail_w,
        "QA-03: caret ({caret_x:.1}) must remain inside visible box [0, {avail_w:.1}]"
    );
}

#[test]
fn qa04_wheel_accumulation_matches_equivalent_total_delta() {
    let app = create_headless_launchpad();
    let mut inner = app.inner.borrow_mut();
    let _ = inner.renderer.resize(1024, 768, 96.0);
    inner.state = VisibilityState::Open;
    inner.items = (0..192)
        .map(|i| mk_lp_item(&format!("w_{i:03}"), &format!("Wheel{i:03}"), true))
        .collect();
    inner.main_grid_count = 192;
    inner.rebuild_filter();

    // 1x -120 vs 4x -30 -> both land on page 1
    inner.current_page = 0;
    inner.on_mouse_wheel(-120, false);
    let p_single = inner.current_page;
    inner.current_page = 0;
    for _ in 0..4 {
        inner.on_mouse_wheel(-30, false);
    }
    assert_eq!(p_single, 1);
    assert_eq!(inner.current_page, p_single, "4x -30 must match 1x -120");

    // 1x -240 vs 2x -120 -> both land on page 2
    inner.current_page = 0;
    inner.on_mouse_wheel(-240, false);
    let p_double = inner.current_page;
    inner.current_page = 0;
    inner.on_mouse_wheel(-120, false);
    inner.on_mouse_wheel(-120, false);
    assert_eq!(p_double, 2);
    assert_eq!(inner.current_page, p_double, "1x -240 must match 2x -120");

    // Horizontal: 1x +120 vs 4x +30 -> both land on page 1
    inner.current_page = 0;
    inner.on_mouse_wheel(120, true);
    let h_single = inner.current_page;
    inner.current_page = 0;
    for _ in 0..4 {
        inner.on_mouse_wheel(30, true);
    }
    assert_eq!(h_single, 1);
    assert_eq!(inner.current_page, h_single, "horizontal 4x +30 must match 1x +120");
}

#[test]
fn qa05_unrelated_reload_preserves_page_and_selected_item() {
    let app = create_headless_launchpad();
    let mut inner = app.inner.borrow_mut();
    let _ = inner.renderer.resize(1024, 768, 96.0);
    inner.state = VisibilityState::Open;
    inner.items = (0..72)
        .map(|i| mk_lp_item(&format!("rld_{i:02}"), &format!("RldTest{i:02}"), true))
        .collect();
    inner.main_grid_count = 72;
    inner.query = "RldTest".to_string();
    inner.rebuild_filter();
    inner.on_key_down(VK_END);
    assert_eq!(inner.current_page, 2);
    assert_eq!(inner.selected_idx, Some(71));

    // Simulate adding an unrelated shortcut and reloading catalog filter preserving selection
    inner.items.push(mk_lp_item("unrelated", "ZzzOther", true));
    inner.main_grid_count = 73;
    inner.rebuild_filter_preserving_selection();
    assert_eq!(inner.current_page, 2, "QA-05: unrelated refresh must keep page 3 (idx 2)");
    let sel_pos = inner.selected_idx.expect("selection preserved");
    assert_eq!(
        inner.items[inner.filtered_indices[sel_pos]].id, "rld_71",
        "QA-05: unrelated refresh must preserve RldTest71 selection"
    );
}

#[test]
fn qa06_launchpad_wm_char_preserves_utf16_surrogate_pairs() {
    let app = create_headless_launchpad();
    let mut inner = app.inner.borrow_mut();
    for unit in "甲𠮷乙🚀".encode_utf16() {
        inner.on_char(unit as u32);
    }
    assert_eq!(
        inner.query, "甲𠮷乙🚀",
        "Launchpad WM_CHAR must combine UTF-16 surrogate pairs cleanly"
    );
}

#[test]
fn qa08_high_dpi_small_screen_tile_geometry_and_hit_test_aligned() {
    let app = create_headless_launchpad();
    let mut inner = app.inner.borrow_mut();
    inner.items = (0..24)
        .map(|i| mk_lp_item(&format!("hi_{i:02}"), &format!("Two Line App Name {i:02}"), true))
        .collect();
    inner.main_grid_count = 24;
    inner.rebuild_filter();

    for dpi in [144.0f32, 192.0f32] {
        let _ = inner.renderer.resize(1280, 720, dpi);
        inner.snap_visual_slots();
        let layout = inner.compute_layout();
        let (cx, cy) = inner.slot_center(&layout, 0, 0.0);
        let geom = tile_geometry(cx, cy, &layout);
        // Icon top + 4 DIP and label bottom - 2 DIP must BOTH hit item 0 (never miss or hit row 2!)
        assert_eq!(
            inner.hit_test_item(cx, geom.icon_r.top + 4.0).map(|(p, _)| p),
            Some(0),
            "dpi={dpi}: icon top edge missed item 0"
        );
        assert_eq!(
            inner.hit_test_item(cx, geom.label_r.bottom - 2.0).map(|(p, _)| p),
            Some(0),
            "dpi={dpi}: 2-line label bottom edge missed item 0 or hit next row"
        );
        assert!(
            geom.label_r.bottom <= geom.tile_r.bottom + 0.5,
            "dpi={dpi}: label spills out of tile_r"
        );
    }
}

#[test]
fn qa09_settings_menu_fits_viewport_and_scrolls_to_bottom_items() {
    let app = create_headless_launchpad();
    let mut inner = app.inner.borrow_mut();
    let _ = inner.renderer.resize(1280, 720, 144.0); // 853.3 x 480 DIP
    inner.state = VisibilityState::Open;
    let layout = inner.compute_layout();
    inner.open_settings_menu(layout.btn_settings.left, layout.btn_settings.bottom + 6.0);
    let menu = inner.menu.as_ref().expect("settings menu open");
    let h_dip = inner.renderer.height_dip();
    let menu_bottom = menu.y + inner.menu_visible_height(menu);
    assert!(
        menu_bottom <= h_dip - 4.0,
        "QA-09: menu bottom ({menu_bottom:.1}) overflows viewport ({h_dip:.1})"
    );
    // Scroll to bottom and verify both "刷新应用列表" and "退出 DeskPad" are hittable!
    for _ in 0..20 {
        inner.on_mouse_wheel(-120, false);
    }
    let menu = inner.menu.as_ref().unwrap();
    let vis_h = inner.menu_visible_height(menu);
    let mx = menu.x + menu.width * 0.5;
    let mut hit_labels = Vec::new();
    let mut y = menu.y + 8.0;
    while y < menu.y + vis_h - 4.0 {
        if let Some(idx) = inner.hit_test_menu(mx, y) {
            let lbl = menu.entries[idx].label.clone();
            if !hit_labels.contains(&lbl) {
                hit_labels.push(lbl);
            }
        }
        y += 12.0;
    }
    assert!(
        hit_labels.iter().any(|l| l.contains("刷新应用列表")),
        "QA-09: 刷新应用列表 must be reachable via scroll, saw {:?}",
        hit_labels
    );
    assert!(
        hit_labels.iter().any(|l| l.contains("退出 DeskPad")),
        "QA-09: 退出 DeskPad must be reachable via scroll, saw {:?}",
        hit_labels
    );
}

#[test]
fn qa13_many_pages_page_dots_stay_within_viewport_with_first_last_reachable() {
    let app = create_headless_launchpad();
    let mut inner = app.inner.borrow_mut();
    let _ = inner.renderer.resize(1024, 768, 96.0);
    for total_items in [1440usize, 2000usize] {
        inner.items = (0..total_items)
            .map(|i| mk_lp_item(&format!("p_{i:04}"), &format!("PageApp{i:04}"), true))
            .collect();
        inner.main_grid_count = total_items;
        inner.rebuild_filter();
        let layout = inner.compute_layout();
        let total_pages = inner.total_pages(&layout);
        inner.current_page = total_pages / 2;
        let dots = visible_page_dots(total_pages, inner.current_page, inner.renderer.width_dip());
        assert!(
            dots.iter().all(|&(_, x)| x >= 12.0 && x <= 1012.0),
            "QA-13: all dots must stay inside viewport [12, 1012]"
        );
        assert!(dots.iter().any(|&(p, _)| p == 0), "first page dot must be reachable");
        assert!(
            dots.iter().any(|&(p, _)| p == total_pages - 1),
            "last page dot must be reachable"
        );
        assert!(
            dots.iter().any(|&(p, _)| p == inner.current_page),
            "current page dot must be reachable"
        );
        // Verify hit_test_page_dot matches first and last page dots
        let first_x = dots.iter().find(|&&(p, _)| p == 0).unwrap().1;
        let last_x = dots.iter().find(|&&(p, _)| p == total_pages - 1).unwrap().1;
        assert_eq!(inner.hit_test_page_dot(first_x, layout.dots_y, &layout), Some(0));
        assert_eq!(
            inner.hit_test_page_dot(last_x, layout.dots_y, &layout),
            Some(total_pages - 1)
        );
    }
}

#[test]
fn qa18_closed_launchpad_rejects_late_search_only_icon_callbacks() {
    let app = create_headless_launchpad();
    let mut inner = app.inner.borrow_mut();
    inner.state = VisibilityState::Open;
    inner.items = (0..24)
        .map(|i| mk_lp_item(&format!("so_{i:02}"), &format!("SearchOnly{i:02}"), false))
        .collect();
    inner.main_grid_count = 0;

    // Simulate 24 search-only icons queued and then Launchpad closes & evicts before worker returns
    for i in 0..24 {
        let id = format!("so_{i:02}");
        let fb = icon_loader::make_fallback_icon(32);
        let _ = inner.renderer.ensure_icon(&id, &fb);
        inner.loaded_icon_ids.insert(id.clone());
        inner.search_only_icon_ids.insert(id.clone());
        inner.loading_search_icon_ids.insert(id);
    }
    inner.state = VisibilityState::Hidden;
    inner.evict_search_only_icons();
    assert_eq!(inner.loaded_icon_ids.len(), 0);

    // Late worker results arrive while Hidden (from the evicted previous session_gen!)
    let stale_gen = inner.icon_session_gen.saturating_sub(1);
    {
        let mut q = inner.pending_search_icons.lock().unwrap();
        for i in 0..24 {
            q.push((stale_gen, format!("so_{i:02}"), Some(icon_loader::make_fallback_icon(32))));
        }
    }
    inner.consume_async_search_icons();
    assert_eq!(
        inner.loaded_icon_ids.len(),
        0,
        "QA-18: late search-only icon callbacks after close MUST NOT re-populate loaded_icon_ids"
    );
    assert!(
        inner.renderer.get_icon("so_00").is_none(),
        "QA-18: late search-only icon callbacks after close MUST NOT re-populate renderer bitmaps"
    );
}

#[test]
fn qa19_display_change_preserves_selected_page_loads_icons_and_clears_offscreen_menu() {
    let app = create_headless_launchpad();
    let mut inner = app.inner.borrow_mut();
    let _ = inner.renderer.resize(2560, 1600, 144.0); // 1706 x 1066 DIP -> 7x5 = 35/page
    inner.state = VisibilityState::Open;
    inner.items = (0..140)
        .map(|i| mk_lp_item(&format!("swap_{i:03}"), &format!("SwapX{i:03}"), false))
        .collect();
    inner.main_grid_count = 0;
    inner.query = "SwapX".to_string();
    inner.rebuild_filter();
    inner.on_key_down(VK_END);
    assert_eq!(inner.selected_idx, Some(139));
    let layout_big = inner.compute_layout();
    inner.open_settings_menu(layout_big.btn_settings.left, layout_big.btn_settings.bottom + 6.0);
    assert!(inner.menu.is_some());

    // Switch to 1024x600 @ 96 DPI (smaller capacity per page -> item 139 moves to a later page!)
    inner.on_display_geometry_changed(1024, 600, 96.0);
    assert!(inner.menu.is_none(), "QA-19: display change must dismiss off-screen menu");
    let layout_small = inner.compute_layout();
    let expected_page = 139 / layout_small.per_page;
    assert_eq!(
        inner.current_page, expected_page,
        "QA-19: display change must keep selected item 139 on current_page"
    );
    assert_eq!(inner.selected_idx, Some(139));
    // Visible page items must have icons/placeholders ready immediately
    let page_start = inner.current_page * layout_small.per_page;
    let sample_id = &inner.items[inner.filtered_indices[page_start]].id;
    assert!(
        inner.loaded_icon_ids.contains(sample_id)
            || inner.loading_search_icon_ids.contains(sample_id),
        "QA-19: newly visible page after display change must trigger icon loading"
    );
    assert!(
        inner.tile_bitmap_for(sample_id).is_some(),
        "QA-19: newly visible page after display change must stay renderable via placeholder"
    );
}

#[test]
fn fs1_launchpad_finish_close_releases_idle_resources_and_rebuilds_cleanly() {
    let app = create_headless_launchpad();
    let mut inner = app.inner.borrow_mut();
    let _ = inner.renderer.resize(640, 400, 96.0);
    let wp = wallpaper::synthesize_gradient_wallpaper(160, 100, 0x0024_1812);
    inner
        .renderer
        .set_blurred_wallpaper_from_bgra(wp.width, wp.height, &wp.bgra)
        .expect("wallpaper upload");
    assert!(inner.renderer.has_wallpaper_surface());
    assert!(inner.renderer.has_swapchain());
    assert!(inner
        .renderer
        .get_or_create_label_layout("lbl_1", "DeskPad App", 100.0, 34.0)
        .is_some());
    assert_eq!(inner.renderer.label_layout_count(), 1);

    inner.state = VisibilityState::Open;
    inner.items = vec![
        mk_lp_item("main_0", "MainZero", true),
        mk_lp_item("so_0", "SearchOnlyZero", false),
    ];
    inner.main_grid_count = 1;
    let fb = icon_loader::make_fallback_icon(32);
    let _ = inner.renderer.ensure_icon("main_0", &fb);
    let _ = inner.renderer.ensure_icon("so_0", &fb);
    inner.loaded_icon_ids.insert("main_0".to_string());
    inner.loaded_icon_ids.insert("so_0".to_string());
    inner.search_only_icon_ids.insert("so_0".to_string());

    inner.finish_close();

    assert_eq!(inner.state, VisibilityState::Hidden);
    assert!(
        !inner.renderer.has_swapchain(),
        "finish_close must release idle fullscreen swapchain"
    );
    assert_eq!(
        inner.renderer.label_layout_count(),
        0,
        "finish_close must clear cached DirectWrite label_layouts"
    );
    assert!(
        inner.renderer.has_wallpaper_surface(),
        "finish_close must keep the ~1 MiB 1/4-res wallpaper_surface warm for instant reopen"
    );
    assert!(
        !inner.loaded_icon_ids.contains("so_0") && inner.renderer.get_icon("so_0").is_none(),
        "finish_close must evict search-only icons"
    );
    assert!(
        inner.loaded_icon_ids.contains("main_0") && inner.renderer.get_icon("main_0").is_some(),
        "finish_close keeps main-grid GPU bitmaps warm without duplicating CPU BGRA buffers"
    );

    // Reopening / resizing recreates the fullscreen swapchain and renders cleanly.
    inner.renderer.resize(640, 400, 96.0).expect("swapchain rebuild");
    assert!(inner.renderer.has_swapchain());
    assert!(inner.renderer.has_wallpaper_surface());
    inner.state = VisibilityState::Open;
    inner.render_frame();

    // Simulating TDR device reset clears GPU bitmaps; on-demand recovery reloads placeholder + main grid.
    inner.renderer.retain_icons(|_| false);
    inner.restore_icons_after_device_reset();
    assert!(
        inner.renderer.get_icon(SHARED_PLACEHOLDER_KEY).is_some(),
        "TDR recovery must restore shared placeholder icon"
    );
    assert!(
        inner.loaded_icon_ids.contains("main_0") && inner.renderer.get_icon("main_0").is_some(),
        "TDR recovery must reload main-grid icons on demand from target/icon_source"
    );
}

#[test]
fn open_while_closing_smoothly_reverses_from_current_alpha() {
    let app = create_headless_launchpad();
    let mut inner = app.inner.borrow_mut();
    let _ = inner.renderer.resize(640, 400, 96.0);
    inner.state = VisibilityState::Closing;
    inner.phase_from_alpha = 0.9;
    inner.phase_started_at = Instant::now() - Duration::from_millis(40);
    let expected_alpha = inner.current_presentation_alpha();
    assert!(expected_alpha > 0.2 && expected_alpha < 0.95);

    inner.open();

    assert_eq!(inner.state, VisibilityState::Opening);
    assert!(
        inner.phase_from_alpha > 0.2,
        "open() while Closing must reverse smoothly from current alpha instead of resetting to 0.0, got {}",
        inner.phase_from_alpha
    );
}

#[test]
fn recent_synthetic_start_menu_esc_is_ignored_only_right_after_open() {
    use super::input::should_ignore_recent_synthetic_esc;

    // Freshly opened with a synthetic Start Menu Esc seconds ago (<=80ms) -> ignored!
    assert!(should_ignore_recent_synthetic_esc(Some(40), 15, true, false, false));
    assert!(should_ignore_recent_synthetic_esc(Some(250), 79, true, false, false));

    // Past the synthetic Esc guard window or past initial open window -> closes normally.
    assert!(!should_ignore_recent_synthetic_esc(Some(40), 80, true, false, false));
    assert!(!should_ignore_recent_synthetic_esc(Some(320), 10, true, false, false));
    assert!(!should_ignore_recent_synthetic_esc(None, 10, true, false, false));

    // Menu/search/hidden/closing states are never suppressed.
    assert!(!should_ignore_recent_synthetic_esc(Some(40), 10, true, true, false));
    assert!(!should_ignore_recent_synthetic_esc(Some(40), 10, true, false, true));
    assert!(!should_ignore_recent_synthetic_esc(Some(40), 10, false, false, false));
}

#[test]
fn wm_activate_deactivate_action_bounds_retries_cooldown_and_search_safety() {
    // 1. Opening + Start/Search FG + fresh attempts + cooldown elapsed -> dismiss and reactivate.
    assert_eq!(
        classify_deactivate_action(150, true, false, false, true, false, 0, u64::MAX, u64::MAX),
        DeactivateAction::DismissStartMenuAndReactivate
    );

    // 2. Cooldown active (local or shared synthetic Esc from open()/watchdog) -> reactivate only, no concurrent Esc.
    assert_eq!(
        classify_deactivate_action(150, true, false, false, true, true, 1, 20, u64::MAX),
        DeactivateAction::ReactivateOnly
    );
    assert_eq!(
        classify_deactivate_action(150, true, false, false, true, true, 0, u64::MAX, 25),
        DeactivateAction::ReactivateOnly
    );

    // 3. Max retries exhausted -> stops retrying Esc; falls back to ReactivateOnly only inside 120ms Opening bounce.
    assert_eq!(
        classify_deactivate_action(200, true, false, false, true, true, START_MENU_DEACTIVATE_MAX_DISMISSES, 100, 100),
        DeactivateAction::Close
    );
    assert_eq!(
        classify_deactivate_action(80, true, false, false, true, true, START_MENU_DEACTIVATE_MAX_DISMISSES, 100, 100),
        DeactivateAction::ReactivateOnly
    );

    // 4. Open state (220..320ms): only elevated takeover recovers Start/Search focus; normal Win/Dock open closes cleanly.
    assert_eq!(
        classify_deactivate_action(250, false, true, false, true, true, 0, u64::MAX, 100),
        DeactivateAction::DismissStartMenuAndReactivate
    );
    assert_eq!(
        classify_deactivate_action(250, false, true, false, true, false, 0, u64::MAX, 100),
        DeactivateAction::Close
    );

    // 5. Active search query never triggers synthetic Esc (prevents clearing input or fighting intentional Win+S).
    assert_eq!(
        classify_deactivate_action(250, false, true, true, true, true, 0, u64::MAX, u64::MAX),
        DeactivateAction::Close
    );
    assert_eq!(
        classify_deactivate_action(80, true, false, true, true, true, 0, u64::MAX, u64::MAX),
        DeactivateAction::ReactivateOnly
    );

    // 6. Past 320ms guard or non-Start/Search FG behaves like standard deactivate handling.
    assert_eq!(
        classify_deactivate_action(320, false, true, false, true, true, 0, u64::MAX, u64::MAX),
        DeactivateAction::Close
    );
    assert_eq!(
        classify_deactivate_action(80, true, false, false, false, false, 0, u64::MAX, u64::MAX),
        DeactivateAction::ReactivateOnly
    );
    assert_eq!(
        classify_deactivate_action(120, true, false, false, false, false, 0, u64::MAX, u64::MAX),
        DeactivateAction::Close
    );
}
