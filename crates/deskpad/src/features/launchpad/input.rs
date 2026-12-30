use super::*;

pub(super) fn should_ignore_recent_synthetic_esc(
    opened_elapsed_ms: Option<u64>,
    ms_since_synthetic_esc: u64,
    is_opening_or_open: bool,
    has_menu: bool,
    is_searching: bool,
) -> bool {
    if !is_opening_or_open || has_menu || is_searching {
        return false;
    }
    let just_opened = opened_elapsed_ms.map(|ms| ms < 320).unwrap_or(false);
    just_opened && ms_since_synthetic_esc < 80
}

impl LaunchpadAppInner {
    pub(super) fn hit_test_menu(&self, x: f32, y: f32) -> Option<usize> {
        let menu = self.menu.as_ref()?;
        let box_r = rect(menu.x, menu.y, menu.x + menu.width, menu.y + menu.visible_h);
        if !point_in_rect(x, y, box_r) {
            return None;
        }
        let row_h = 34.0;
        let pad_y = 6.0;
        let mut cy = menu.y + pad_y - menu.scroll_y;
        for (idx, entry) in menu.entries.iter().enumerate() {
            if entry.separator_before {
                cy += 9.0;
            }
            let item_r = rect(menu.x + 5.0, cy, menu.x + menu.width - 5.0, cy + row_h);
            if point_in_rect(x, y, item_r) {
                return Some(idx);
            }
            cy += row_h;
        }
        None
    }

    pub(super) fn hit_test_item(&self, x: f32, y: f32) -> Option<(usize, usize)> {
        let layout = self.compute_layout();

        for (pos, &item_idx) in self.filtered_indices.iter().enumerate() {
            let id = &self.items[item_idx].id;
            let (cx, cy) = if let Some(slot) = self.visuals.get(id) {
                (slot.x.pos, slot.y.pos)
            } else {
                self.slot_center(&layout, pos, self.page_offset.pos)
            };
            let geom = tile_geometry(cx, cy, &layout);
            if point_in_rect(x, y, geom.tile_r) {
                return Some((pos, item_idx));
            }
        }
        None
    }

    pub(super) fn hit_test_page_dot(&self, x: f32, y: f32, layout: &GridLayout) -> Option<usize> {
        let total = self.total_pages(layout);
        if total <= 1 {
            return None;
        }
        if (y - layout.dots_y).abs() > 14.0 {
            return None;
        }
        for (p, px) in visible_page_dots(total, self.current_page, self.renderer.width_dip()) {
            if (x - px).abs() <= 9.0 {
                return Some(p);
            }
        }
        None
    }

    pub(super) fn open_settings_menu(&mut self, anchor_x: f32, anchor_y: f32) {
        self.vault_state = VaultState::load();
        let collected = self.vault_state.collected;
        let auto_collect = self.vault_state.auto_collect_new;
        let pure_wallpaper = !desktop_icons::are_desktop_icons_visible();
        let auto_on = autostart::is_autostart_enabled();
        let (dock_on, top_bar_on, dock_auto_hide, dock_on_desk, win_key_lp, hide_native_tb) = self
            .dock
            .as_ref()
            .map(|d| {
                let c = d.config_snapshot();
                (
                    c.enabled,
                    c.top_bar_enabled,
                    c.auto_hide,
                    c.dock_always_on_desktop,
                    c.win_key_launchpad,
                    c.hide_native_taskbar,
                )
            })
            .unwrap_or((false, true, true, true, true, false));

        let mut entries = vec![
            MenuEntry {
                label: if collected {
                    "还原桌面应用图标（按原位置）".to_string()
                } else {
                    "收纳桌面应用到启动台".to_string()
                },
                checked: collected,
                separator_before: false,
                action: MenuAction::CollectOrRestoreApps,
            },
            MenuEntry {
                label: "自动收纳新装软件快捷方式".to_string(),
                checked: auto_collect,
                separator_before: false,
                action: MenuAction::ToggleAutoCollect,
            },
            MenuEntry {
                label: "临时隐藏全部桌面图标（纯壁纸）".to_string(),
                checked: pure_wallpaper,
                separator_before: true,
                action: MenuAction::TogglePureWallpaper,
            },
        ];

        if self.dock.is_some() {
            entries.push(MenuEntry {
                label: "启用液态玻璃 Dock 栏".to_string(),
                checked: dock_on,
                separator_before: true,
                action: MenuAction::ToggleDockEnabled,
            });
            entries.push(MenuEntry {
                label: "启用顶部 macOS 状态横条".to_string(),
                checked: top_bar_on,
                separator_before: false,
                action: MenuAction::ToggleTopBarEnabled,
            });
            entries.push(MenuEntry {
                label: "自动隐藏 Dock（触底呼出）".to_string(),
                checked: dock_auto_hide,
                separator_before: false,
                action: MenuAction::ToggleDockAutoHide,
            });
            entries.push(MenuEntry {
                label: "回到桌面时常驻 Dock".to_string(),
                checked: dock_on_desk,
                separator_before: false,
                action: MenuAction::ToggleDockOnDesktop,
            });
            entries.push(MenuEntry {
                label: "Win 键呼出启动台（屏蔽开始菜单）".to_string(),
                checked: win_key_lp,
                separator_before: false,
                action: MenuAction::ToggleWinKeyLaunchpad,
            });
            entries.push(MenuEntry {
                label: "屏蔽 Windows 自带任务栏".to_string(),
                checked: hide_native_tb,
                separator_before: false,
                action: MenuAction::ToggleHideNativeTaskbar,
            });
        }

        entries.extend([
            MenuEntry {
                label: "按同类相关性重新排序".to_string(),
                checked: !self.config.custom_order_enabled,
                separator_before: true,
                action: MenuAction::SortByAffinity,
            },
        ]);
        if !self.config.hidden_items.is_empty() {
            entries.push(MenuEntry {
                label: format!("恢复已隐藏图标（{}）", self.config.hidden_items.len()),
                checked: false,
                separator_before: false,
                action: MenuAction::RestoreHiddenItems,
            });
        }
        entries.extend([
            MenuEntry {
                label: "打开桌面文件夹".to_string(),
                checked: false,
                separator_before: true,
                action: MenuAction::OpenDesktopFolder,
            },
            MenuEntry {
                label: "开机无感自启动".to_string(),
                checked: auto_on,
                separator_before: false,
                action: MenuAction::ToggleAutostart,
            },
            MenuEntry {
                label: "刷新应用列表".to_string(),
                checked: false,
                separator_before: false,
                action: MenuAction::RefreshApps,
            },
            MenuEntry {
                label: "退出 DeskPad".to_string(),
                checked: false,
                separator_before: true,
                action: MenuAction::QuitApp,
            },
        ]);
        self.show_popup_menu(anchor_x, anchor_y, 276.0, entries);
    }

    pub(super) fn open_item_menu(&mut self, anchor_x: f32, anchor_y: f32, item_idx: usize) {
        let Some(item) = self.items.get(item_idx) else {
            return;
        };
        let target = item.target.clone();
        let can_admin = item.can_run_as_admin();
        let file_path = item.file_path().map(PathBuf::from);
        let is_af = item.is_apps_folder();
        let in_grid = item.in_main_grid;
        let id = item.id.clone();
        let item_name = item.name.clone();

        let mut entries = vec![MenuEntry {
            label: "打开".to_string(),
            checked: false,
            separator_before: false,
            action: MenuAction::LaunchItem(target.clone(), false),
        }];
        if can_admin {
            entries.push(MenuEntry {
                label: "以管理员身份运行".to_string(),
                checked: false,
                separator_before: false,
                action: MenuAction::LaunchItem(target.clone(), true),
            });
        }
        let dock_pin_path = file_path.clone().or_else(|| match &target {
            LaunchTarget::AppsFolder { aumid, .. }
                if !aumid.starts_with("::{") && !aumid.starts_with("deskpad.sys:") =>
            {
                Some(PathBuf::from(format!("shell:AppsFolder\\{}", aumid)))
            }
            _ => None,
        });
        if let Some(ref fp) = file_path {
            entries.push(MenuEntry {
                label: "打开文件所在位置".to_string(),
                checked: false,
                separator_before: true,
                action: MenuAction::RevealItem(fp.clone()),
            });
        }
        if let Some(ref pin_p) = dock_pin_path {
            if let Some(ref dock) = self.dock {
                if let Some(pinned_key) = dock.is_path_pinned(pin_p) {
                    entries.push(MenuEntry {
                        label: "从程序坞取消固定".to_string(),
                        checked: false,
                        separator_before: file_path.is_none(),
                        action: MenuAction::UnpinFromDock(pinned_key),
                    });
                } else {
                    entries.push(MenuEntry {
                        label: "固定到程序坞".to_string(),
                        checked: false,
                        separator_before: file_path.is_none(),
                        action: MenuAction::PinToDock(pin_p.clone(), item_name),
                    });
                }
            }
        }

        // Plan A curation actions: pin system/store search hits into main grid, unpin, or hide
        if is_af && !in_grid {
            entries.push(MenuEntry {
                label: "固定到启动台".to_string(),
                checked: false,
                separator_before: true,
                action: MenuAction::PinSystemApp(id),
            });
        } else if is_af && in_grid {
            entries.push(MenuEntry {
                label: "从启动台取消固定".to_string(),
                checked: false,
                separator_before: true,
                action: MenuAction::UnpinSystemApp(id),
            });
        } else if !is_af && in_grid {
            entries.push(MenuEntry {
                label: "从启动台隐藏".to_string(),
                checked: false,
                separator_before: true,
                action: MenuAction::HideItem(id),
            });
        } else if !is_af && !in_grid && self.config.is_item_hidden(&id) {
            entries.push(MenuEntry {
                label: "恢复显示到启动台".to_string(),
                checked: false,
                separator_before: true,
                action: MenuAction::UnhideItem(id),
            });
        }

        self.show_popup_menu(anchor_x, anchor_y, 214.0, entries);
    }

    pub(super) fn show_popup_menu(&mut self, anchor_x: f32, anchor_y: f32, width: f32, entries: Vec<MenuEntry>) {
        let mut content_h: f32 = 12.0;
        for e in &entries {
            if e.separator_before {
                content_h += 9.0;
            }
            content_h += 34.0;
        }
        let view_h = self.renderer.height_dip();
        let max_vis_h = (view_h - 24.0).max(120.0);
        let visible_h = content_h.min(max_vis_h);
        let max_x = (self.renderer.width_dip() - width - 12.0).max(12.0);
        let max_y = (view_h - visible_h - 12.0).max(12.0);
        self.menu = Some(ContextMenu {
            x: anchor_x.clamp(12.0, max_x),
            y: anchor_y.clamp(12.0, max_y),
            width,
            content_h,
            visible_h,
            scroll_y: 0.0,
            entries,
            hovered: None,
        });
        self.render_frame();
    }

    pub(super) fn execute_menu_action(&mut self, action: MenuAction) {
        self.menu = None;
        match action {
            MenuAction::CollectOrRestoreApps => {
                self.pending_vault_action = Some(!self.vault_state.collected);
                self.start_close(false);
            }
            MenuAction::ToggleAutoCollect => {
                let next = !self.vault_state.auto_collect_new;
                self.vault_state = app_vault::set_auto_collect_new(next);
            }
            MenuAction::TogglePureWallpaper => {
                let visible = desktop_icons::are_desktop_icons_visible();
                desktop_icons::set_desktop_icons_visible(!visible);
            }
            MenuAction::ToggleDockEnabled => {
                if let Some(ref mut dock) = self.dock {
                    let next = !dock.config_snapshot().enabled;
                    dock.set_enabled(next);
                }
            }
            MenuAction::ToggleTopBarEnabled => {
                if let Some(ref mut dock) = self.dock {
                    let next = !dock.config_snapshot().top_bar_enabled;
                    dock.set_top_bar_enabled(next);
                }
            }
            MenuAction::ToggleDockAutoHide => {
                if let Some(ref mut dock) = self.dock {
                    let next = !dock.config_snapshot().auto_hide;
                    dock.set_auto_hide(next);
                }
            }
            MenuAction::ToggleDockOnDesktop => {
                if let Some(ref mut dock) = self.dock {
                    let next = !dock.config_snapshot().dock_always_on_desktop;
                    dock.set_always_on_desktop(next);
                }
            }
            MenuAction::ToggleWinKeyLaunchpad => {
                if let Some(ref mut dock) = self.dock {
                    let next = !dock.config_snapshot().win_key_launchpad;
                    dock.set_win_key_launchpad(next);
                }
            }
            MenuAction::ToggleHideNativeTaskbar => {
                if let Some(ref mut dock) = self.dock {
                    let next = !dock.config_snapshot().hide_native_taskbar;
                    dock.set_hide_native_taskbar(next);
                }
            }
            MenuAction::OpenDesktopFolder => {
                self.pending_open_folder = true;
                self.start_close(false);
            }
            MenuAction::ToggleAutostart => {
                let on = autostart::is_autostart_enabled();
                autostart::set_autostart_enabled(!on);
            }
            MenuAction::SortByAffinity => {
                self.config.reset_to_affinity_sort();
                let mut main_slice: Vec<AppShortcut> =
                    self.items.drain(..self.main_grid_count).collect();
                self.config.apply_affinity_order(
                    &mut main_slice,
                    |it| it.id.as_str(),
                    |it| it.name.as_str(),
                    |it| it.affinity,
                );
                self.main_grid_count = main_slice.len();
                main_slice.extend(self.items.drain(..));
                self.items = main_slice;
                self.rebuild_filter();
                // Do NOT snap visual slots so icons fluidly spring-glide into category clusters!
                self.ensure_anim_timer();
            }
            MenuAction::RestoreHiddenItems => {
                self.config.clear_hidden_items();
                self.reload_shortcuts();
                self.ensure_anim_timer();
            }
            MenuAction::RefreshApps => {
                self.reload_shortcuts();
                self.snap_visual_slots();
                self.trigger_apps_folder_refresh();
            }
            MenuAction::QuitApp => {
                self.shutdown_for_quit();
                unsafe {
                    PostQuitMessage(0);
                }
                return;
            }
            MenuAction::LaunchItem(target, as_admin) => {
                self.pending_launch = Some((target, as_admin));
                self.start_close(false);
            }
            MenuAction::RevealItem(path) => {
                self.start_close(false);
                shortcuts::reveal_in_explorer(&path);
            }
            MenuAction::PinToDock(path, name) => {
                if let Some(ref mut dock) = self.dock {
                    dock.pin_path_from_launchpad(&path, &name);
                }
            }
            MenuAction::UnpinFromDock(match_key) => {
                if let Some(ref mut dock) = self.dock {
                    dock.unpin_by_match_key(&match_key);
                }
            }
            MenuAction::PinSystemApp(id) => {
                self.config.pin_system_app(&id);
                self.reload_shortcuts();
                self.ensure_anim_timer();
            }
            MenuAction::UnpinSystemApp(id) => {
                self.config.unpin_system_app(&id);
                self.reload_shortcuts();
                self.ensure_anim_timer();
            }
            MenuAction::HideItem(id) => {
                self.config.hide_item(&id);
                self.reload_shortcuts();
                self.ensure_anim_timer();
            }
            MenuAction::UnhideItem(id) => {
                self.config.unhide_item(&id);
                self.reload_shortcuts();
                self.ensure_anim_timer();
            }
        }
        self.render_frame();
    }

    pub(super) fn dip_from_lparam(&self, lparam: LPARAM) -> (f32, f32) {
        let px = (lparam.0 & 0xFFFF) as i16 as f32;
        let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
        let scale = 96.0 / self.renderer.dpi;
        (px * scale, py * scale)
    }

    pub(super) fn on_mouse_move(&mut self, x: f32, y: f32) {
        // Ignore the synthetic WM_MOUSEMOVE Windows emits on ShowWindow(SW_SHOW) when the cursor
        // hasn't physically moved yet -> guarantees ZERO D2D redraws during Launchpad's 220ms Opening!
        if !self.cursor_moved_since_open {
            let mut cur = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut cur);
            }
            let thresh = (4.0 * self.renderer.dpi / 96.0).round() as i32;
            if (cur.x - self.open_cursor_px.x).abs() < thresh
                && (cur.y - self.open_cursor_px.y).abs() < thresh
            {
                return;
            }
            self.cursor_moved_since_open = true;
        }

        self.mouse_x = x;
        self.mouse_y = y;

        // If popup menu is open, track menu item hover only
        if self.menu.is_some() {
            let hit = self.hit_test_menu(x, y);
            if let Some(ref mut m) = self.menu {
                if m.hovered != hit {
                    m.hovered = hit;
                    self.mark_full_redraw();
                    self.request_render();
                }
            }
            return;
        }

        // Handle active or pending drag-and-drop reordering
        let searching = self.is_searching();
        if let Some(ref mut drag) = self.drag {
            drag.cur_x = x;
            drag.cur_y = y;
            if !drag.active {
                let dist = ((x - drag.start_x).powi(2) + (y - drag.start_y).powi(2)).sqrt();
                if dist >= 6.0 && !searching {
                    drag.active = true;
                }
            }
            if drag.active {
                let item_id = drag.item_id.clone();
                self.reorder_dragged_item(&item_id, x, y);
                self.ensure_anim_timer();
                self.needs_render = true;
                return;
            }
        }

        let layout = self.compute_layout();
        let clear_rect = rect(
            layout.search_rect.right - 32.0,
            layout.search_rect.top,
            layout.search_rect.right,
            layout.search_rect.bottom,
        );

        let new_toolbar = if point_in_rect(x, y, layout.btn_folder) {
            Some(1)
        } else if point_in_rect(x, y, layout.btn_settings) {
            Some(2)
        } else if self.is_searching() && point_in_rect(x, y, clear_rect) {
            Some(3)
        } else {
            None
        };

        let new_web_btn = if new_toolbar.is_none() && self.is_searching() && self.filtered_indices.is_empty() {
            let (_, btn, pills) =
                self.web_search_card_rects(self.renderer.width_dip(), self.renderer.height_dip());
            if point_in_rect(x, y, btn) {
                Some(0)
            } else if point_in_rect(x, y, pills[0]) {
                Some(1)
            } else if point_in_rect(x, y, pills[1]) {
                Some(2)
            } else if point_in_rect(x, y, pills[2]) {
                Some(3)
            } else {
                None
            }
        } else {
            None
        };

        let new_hover_item = if new_toolbar.is_none() && new_web_btn.is_none() {
            self.hit_test_item(x, y)
                .map(|(_, idx)| self.items[idx].id.clone())
        } else {
            None
        };

        let toolbar_changed = new_toolbar != self.hover_toolbar || new_web_btn != self.hover_web_btn;
        let item_changed = new_hover_item != self.hover_item_id;
        if toolbar_changed || item_changed {
            let old_item = self.hover_item_id.take();
            self.hover_toolbar = new_toolbar;
            self.hover_item_id = new_hover_item;
            self.hover_web_btn = new_web_btn;
            if toolbar_changed {
                self.mark_full_redraw();
                self.request_render();
            } else {
                // Queue ONLY the old & new hovered tile slots for fast partial dirty-rect redraw!
                for target_id in [old_item.as_deref(), self.hover_item_id.as_deref()]
                    .into_iter()
                    .flatten()
                {
                    if let Some(pos) = self
                        .filtered_indices
                        .iter()
                        .position(|&idx| self.items[idx].id == target_id)
                    {
                        if !self.pending_dirty_tiles.contains(&pos) {
                            self.pending_dirty_tiles.push(pos);
                        }
                    }
                }
                self.ensure_anim_timer();
            }
        }
    }

    pub(super) fn reorder_dragged_item(&mut self, item_id: &str, x: f32, y: f32) {
        if self.is_searching() || self.main_grid_count == 0 {
            return;
        }
        let layout = self.compute_layout();
        let col = ((x - layout.grid_left) / layout.cell_w)
            .floor()
            .clamp(0.0, (layout.cols - 1) as f32) as usize;
        let row = ((y - layout.grid_top) / layout.cell_h)
            .floor()
            .clamp(0.0, (layout.rows - 1) as f32) as usize;
        let mut target_idx = self.current_page * layout.per_page + row * layout.cols + col;
        target_idx = target_idx.min(self.main_grid_count - 1);

        if let Some(cur_idx) = self.items[..self.main_grid_count]
            .iter()
            .position(|it| it.id == item_id)
        {
            if cur_idx != target_idx {
                let moved = self.items.remove(cur_idx);
                self.items.insert(target_idx, moved);
                self.filtered_indices = (0..self.main_grid_count).collect();
            }
        }
    }

    pub(super) fn on_lbutton_down(&mut self, x: f32, y: f32) {
        self.mouse_x = x;
        self.mouse_y = y;

        // Handle click inside/outside popup menu
        if self.menu.is_some() {
            if let Some(idx) = self.hit_test_menu(x, y) {
                let action = self.menu.as_ref().unwrap().entries[idx].action.clone();
                self.execute_menu_action(action);
            } else {
                self.menu = None;
                self.mark_full_redraw();
                self.render_frame();
            }
            return;
        }

        let layout = self.compute_layout();

        // Corner button: Open Desktop Folder
        if point_in_rect(x, y, layout.btn_folder) {
            self.pending_open_folder = true;
            self.start_close(false);
            return;
        }

        // Corner button: Settings popup
        if point_in_rect(x, y, layout.btn_settings) {
            self.open_settings_menu(layout.btn_settings.right - 266.0, layout.btn_settings.bottom + 8.0);
            return;
        }

        // Search bar click & clear button
        if point_in_rect(x, y, layout.search_rect) {
            if self.is_searching() && x >= layout.search_rect.right - 32.0 {
                self.query.clear();
                self.ime_comp.clear();
                self.rebuild_filter();
                self.render_frame();
            }
            return;
        }

        // Web Search / Direct URL action card when search matches 0 desktop apps
        if self.is_searching() && self.filtered_indices.is_empty() {
            let (card, btn, pills) =
                self.web_search_card_rects(self.renderer.width_dip(), self.renderer.height_dip());
            if point_in_rect(x, y, btn) {
                self.trigger_web_search();
                return;
            }
            const ENGINE_IDS: [&str; 3] = ["bing", "baidu", "google"];
            for (i, &pr) in pills.iter().enumerate() {
                if point_in_rect(x, y, pr) {
                    self.config.web_search_engine = ENGINE_IDS[i].to_string();
                    self.config.save();
                    self.request_render();
                    return;
                }
            }
            if point_in_rect(x, y, card) {
                return;
            }
        }

        // Page indicator dot click
        if let Some(page) = self.hit_test_page_dot(x, y, &layout) {
            self.set_current_page(page, true);
            return;
        }

        // App icon press (begins potential drag or click-to-launch)
        if let Some((pos, item_idx)) = self.hit_test_item(x, y) {
            let id = self.items[item_idx].id.clone();
            let (cx, cy) = self
                .visuals
                .get(&id)
                .map(|s| (s.x.pos, s.y.pos))
                .unwrap_or_else(|| self.slot_center(&layout, pos, self.page_offset.pos));
            self.drag = Some(DragState {
                item_id: id,
                start_x: x,
                start_y: y,
                cur_x: x,
                cur_y: y,
                grab_dx: x - cx,
                grab_dy: y - cy,
                active: false,
                edge_since: None,
            });
            unsafe {
                SetCapture(self.overlay_hwnd);
            }
            return;
        }

        // Clicked empty frosted background -> smoothly dismiss Launchpad!
        self.start_close(false);
    }

    pub(super) fn on_lbutton_up(&mut self, x: f32, y: f32) {
        self.mouse_x = x;
        self.mouse_y = y;

        let Some(drag) = self.drag.take() else {
            return;
        };
        unsafe {
            let _ = ReleaseCapture();
        }

        if drag.active {
            // Update visual slot to dropped position so it glides neatly into its new grid slot
            if let Some(slot) = self.visuals.get_mut(&drag.item_id) {
                slot.x.snap(drag.cur_x - drag.grab_dx);
                slot.y.snap(drag.cur_y - drag.grab_dy);
            }
            // Persist custom order for main-grid items immediately
            self.config.update_order_from_ids(
                self.items[..self.main_grid_count]
                    .iter()
                    .map(|it| it.id.clone()),
            );
            self.ensure_anim_timer();
            self.render_frame();
        } else {
            // Normal click -> launch app and smoothly close Launchpad!
            if let Some(item) = self.items.iter().find(|it| it.id == drag.item_id) {
                self.pending_launch = Some((item.target.clone(), false));
                self.start_close(false);
            }
        }
    }

    pub(super) fn on_rbutton_up(&mut self, x: f32, y: f32) {
        self.mouse_x = x;
        self.mouse_y = y;
        if let Some((_, item_idx)) = self.hit_test_item(x, y) {
            self.open_item_menu(x, y, item_idx);
        } else {
            self.open_settings_menu(x, y);
        }
    }

    pub(super) fn on_mouse_wheel(&mut self, delta: i16, horizontal: bool) {
        if delta == 0 {
            return;
        }
        // QA-09: When a popup menu overflows on compact/high-DPI screens, wheel scrolls the menu!
        if let Some(ref mut menu) = self.menu {
            if !horizontal && menu.content_h > menu.visible_h + 0.5 {
                let max_scroll = (menu.content_h - menu.visible_h).max(0.0);
                let step = -(delta as f32 / 120.0) * 44.0;
                let next = (menu.scroll_y + step).clamp(0.0, max_scroll);
                if (next - menu.scroll_y).abs() > 0.25 {
                    menu.scroll_y = next;
                    self.render_frame();
                }
            }
            return;
        }
        let layout = self.compute_layout();
        let total = self.total_pages(&layout);
        if total <= 1 {
            return;
        }
        // QA-04: Accumulate fine-grained wheel/touchpad deltas cleanly on both axes so
        // 4 x (-30) matches 1 x (-120) and 1 x (-240) matches 2 x (-120)!
        if self.last_wheel_at.elapsed() > Duration::from_millis(350) {
            self.wheel_accum_y = 0;
            self.wheel_accum_x = 0;
        }
        self.last_wheel_at = Instant::now();
        let d = delta as i32;
        let accum = if horizontal {
            &mut self.wheel_accum_x
        } else {
            &mut self.wheel_accum_y
        };
        if *accum != 0 && accum.signum() != d.signum() {
            *accum = 0;
        }
        *accum += d;
        let notches = *accum / 120;
        if notches == 0 {
            return;
        }
        *accum %= 120;

        // Vertical wheel down (negative) advances pages; horizontal right (positive) advances pages
        let page_delta = if horizontal { notches } else { -notches };
        let new_page = (self.current_page as isize + page_delta as isize)
            .clamp(0, total.saturating_sub(1) as isize) as usize;
        self.set_current_page(new_page, true);
    }

    pub(super) fn on_key_down(&mut self, vk: VIRTUAL_KEY) {
        if vk == VK_ESCAPE {
            if self.menu.is_some() {
                self.menu = None;
                self.render_frame();
            } else if self.is_searching() {
                self.query.clear();
                self.ime_comp.clear();
                self.rebuild_filter();
                self.render_frame();
            } else if !should_ignore_recent_synthetic_esc(
                self.opened_at.map(|t| t.elapsed().as_millis() as u64),
                system_status::ms_since_last_synthetic_start_menu_esc(),
                matches!(self.state, VisibilityState::Opening | VisibilityState::Open),
                false,
                false,
            ) {
                self.start_close(false);
            }
            return;
        }

        if self.menu.is_some() {
            self.menu = None;
            self.render_frame();
            return;
        }

        let ctrl_down = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
        if ctrl_down {
            match vk.0 {
                0x56 => {
                    // Ctrl+V paste into search bar
                    if let Some(pasted) = win32_util::read_clipboard_text_safe(256) {
                        if self.query_selected_all {
                            self.query.clear();
                            self.query_selected_all = false;
                        }
                        self.query.push_str(pasted.trim());
                        self.rebuild_filter();
                        self.ensure_anim_timer();
                        self.render_frame();
                    }
                    return;
                }
                0x41 => {
                    // Ctrl+A selects all text in search bar
                    if !self.query.is_empty() {
                        self.query_selected_all = true;
                        self.render_frame();
                    }
                    return;
                }
                _ => {}
            }
        }

        let layout = self.compute_layout();
        let total = self.total_pages(&layout);

        match vk {
            VK_BACK => {
                if self.ime_comp.is_empty() {
                    let changed = if self.query_selected_all || ctrl_down {
                        self.query_selected_all = false;
                        let had = !self.query.is_empty();
                        self.query.clear();
                        had
                    } else {
                        self.query.pop().is_some()
                    };
                    if changed {
                        self.rebuild_filter();
                        self.caret_visible = true;
                        self.request_render();
                    }
                }
            }
            VK_DELETE => {
                if !self.query.is_empty() {
                    self.query.clear();
                    self.query_selected_all = false;
                    self.rebuild_filter();
                    self.ensure_anim_timer();
                    self.render_frame();
                }
            }
            VK_RETURN => {
                if self.is_searching() && self.filtered_indices.is_empty() {
                    self.trigger_web_search();
                    return;
                }
                let page_start = self.current_page.saturating_mul(layout.per_page);
                let page_end = (page_start + layout.per_page).min(self.filtered_indices.len());
                // Ensure Enter ALWAYS launches an item on the currently visible page!
                let target_pos = self
                    .selected_idx
                    .filter(|&p| p >= page_start && p < page_end)
                    .or_else(|| {
                        if self.is_searching() && page_start < self.filtered_indices.len() {
                            Some(page_start)
                        } else {
                            None
                        }
                    });
                if let Some(pos) = target_pos {
                    if let Some(&item_idx) = self.filtered_indices.get(pos) {
                        self.pending_launch = Some((self.items[item_idx].target.clone(), false));
                        self.start_close(false);
                    }
                }
            }
            VK_PRIOR => {
                if self.current_page > 0 {
                    self.set_current_page(self.current_page - 1, true);
                }
            }
            VK_NEXT => {
                if self.current_page + 1 < total {
                    self.set_current_page(self.current_page + 1, true);
                }
            }
            VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END => {
                let count = self.filtered_indices.len();
                if count == 0 {
                    return;
                }
                // When not searching and nothing selected yet, Left/Right smoothly flips pages
                if !self.is_searching() && self.selected_idx.is_none() {
                    if vk == VK_LEFT && self.current_page > 0 {
                        self.current_page -= 1;
                        self.ensure_anim_timer();
                        self.render_frame();
                        return;
                    }
                    if vk == VK_RIGHT && self.current_page + 1 < total {
                        self.current_page += 1;
                        self.ensure_anim_timer();
                        self.render_frame();
                        return;
                    }
                }
                let cur = self
                    .selected_idx
                    .unwrap_or(self.current_page * layout.per_page)
                    .min(count - 1);
                let next = match vk {
                    VK_LEFT => cur.saturating_sub(1),
                    VK_RIGHT => (cur + 1).min(count - 1),
                    VK_UP => cur.saturating_sub(layout.cols),
                    VK_DOWN => (cur + layout.cols).min(count - 1),
                    VK_HOME => 0,
                    VK_END => count - 1,
                    _ => cur,
                };
                self.selected_idx = Some(next);
                let target_page = next / layout.per_page;
                let target_f = target_page as f32;
                if (target_f - self.page_offset.pos).abs() > 1.5 {
                    let start = if target_f > self.page_offset.pos {
                        target_f - 1.0
                    } else {
                        target_f + 1.0
                    };
                    self.page_offset.snap(start);
                }
                self.current_page = target_page;
                self.mark_full_redraw();
                if self.is_searching() {
                    self.ensure_visible_icons_loaded();
                }
                self.ensure_anim_timer();
                self.render_frame();
            }
            _ => {}
        }
    }

    pub(super) fn on_char(&mut self, ch_code: u32) {
        if ch_code < 0x20 || ch_code == 0x7F || ch_code == 0xFEFF {
            self.pending_high_surrogate = None;
            return;
        }
        // Ignore Ctrl+<key> control echoes (while keeping AltGr = Ctrl+Alt printable characters)
        let ctrl_down = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
        let alt_down = unsafe { (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 };
        if ctrl_down && !alt_down {
            self.pending_high_surrogate = None;
            return;
        }
        if let Some(ch) =
            crate::core::win32_util::decode_utf16_wm_char(&mut self.pending_high_surrogate, ch_code)
        {
            if ch.is_control() {
                return;
            }
            if self.menu.is_some() {
                self.menu = None;
            }
            if self.query_selected_all {
                self.query.clear();
                self.query_selected_all = false;
            }
            self.query.push(ch);
            self.caret_visible = true;
            self.rebuild_filter();
            self.request_render();
        }
    }

    pub(super) fn update_ime_candidate_pos(&self) {
        let layout = self.compute_layout();
        let scale = self.renderer.dpi / 96.0;
        let x = ((layout.search_rect.left + 44.0) * scale) as i32;
        let y = ((layout.search_rect.bottom + 4.0) * scale) as i32;
        unsafe {
            let himc = ImmGetContext(self.overlay_hwnd);
            if !himc.is_invalid() {
                let cf = COMPOSITIONFORM {
                    dwStyle: CFS_POINT,
                    ptCurrentPos: POINT { x, y },
                    rcArea: RECT::default(),
                };
                let _ = ImmSetCompositionWindow(himc, &cf);
                let _ = ImmReleaseContext(self.overlay_hwnd, himc);
            }
        }
    }

    pub(super) fn on_ime_composition(&mut self, lparam: LPARAM) {
        self.update_ime_candidate_pos();
        let flags = lparam.0 as u32;
        // lParam == 0 indicates the IME cancelled the active composition (e.g., user pressed Esc)
        if flags == 0 {
            if !self.ime_comp.is_empty() {
                self.ime_comp.clear();
                self.rebuild_filter();
                self.request_render();
            }
            return;
        }

        let mut changed = false;
        unsafe {
            let himc = ImmGetContext(self.overlay_hwnd);
            if himc.is_invalid() {
                return;
            }

            // IMPORTANT: Use TWO independent `if` checks (NOT `else if`!) because modern Win11 TSF IMEs
            // frequently set BOTH `GCS_RESULTSTR | GCS_COMPSTR` in the same WM_IME_COMPOSITION message!
            if (flags & GCS_RESULTSTR.0) != 0 {
                let bytes = ImmGetCompositionStringW(himc, GCS_RESULTSTR, None, 0);
                if bytes > 0 && bytes <= 65536 {
                    let u16_cap = (bytes as usize + 1) / 2;
                    let mut buf = vec![0u16; u16_cap];
                    let written = ImmGetCompositionStringW(
                        himc,
                        GCS_RESULTSTR,
                        Some(buf.as_mut_ptr() as *mut _),
                        (u16_cap * 2) as u32,
                    );
                    let valid_u16 = if written > 0 {
                        ((written as usize) / 2).min(buf.len())
                    } else {
                        0
                    };
                    // Strip trailing NULs & control chars that some IMEs (Sogou/WeType) append!
                    let committed =
                        search::sanitize_input_text(&String::from_utf16_lossy(&buf[..valid_u16]));
                    if self.menu.is_some() {
                        self.menu = None;
                    }
                    if !committed.is_empty() {
                        if self.query_selected_all {
                            self.query.clear();
                            self.query_selected_all = false;
                        }
                        self.query.push_str(&committed);
                    }
                    if (flags & GCS_COMPSTR.0) == 0 {
                        self.ime_comp.clear();
                    }
                    self.caret_visible = true;
                    changed = true;
                }
            }

            if (flags & GCS_COMPSTR.0) != 0 {
                let bytes = ImmGetCompositionStringW(himc, GCS_COMPSTR, None, 0);
                if bytes >= 0 && bytes <= 65536 {
                    let u16_cap = (bytes as usize + 1) / 2;
                    let mut buf = vec![0u16; u16_cap];
                    let valid_u16 = if bytes > 0 {
                        let written = ImmGetCompositionStringW(
                            himc,
                            GCS_COMPSTR,
                            Some(buf.as_mut_ptr() as *mut _),
                            (u16_cap * 2) as u32,
                        );
                        if written > 0 {
                            ((written as usize) / 2).min(buf.len())
                        } else {
                            0
                        }
                    } else {
                        0
                    };
                    let comp =
                        search::sanitize_input_text(&String::from_utf16_lossy(&buf[..valid_u16]));
                    if !comp.is_empty() && self.query_selected_all {
                        self.query.clear();
                        self.query_selected_all = false;
                    }
                    self.ime_comp = comp;
                    self.caret_visible = true;
                    changed = true;
                }
            }
            let _ = ImmReleaseContext(self.overlay_hwnd, himc);
        }

        if changed {
            self.rebuild_filter();
            self.request_render();
        }
    }

    pub(super) fn update_cursor(&self) {
        let layout = self.compute_layout();
        let cursor_id = if self.menu.is_some()
            || self.hover_item_id.is_some()
            || self.hover_toolbar.is_some()
            || self.hover_web_btn.is_some()
            || self
                .hit_test_page_dot(self.mouse_x, self.mouse_y, &layout)
                .is_some()
        {
            IDC_HAND
        } else if point_in_rect(self.mouse_x, self.mouse_y, layout.search_rect) {
            IDC_IBEAM
        } else {
            IDC_ARROW
        };
        unsafe {
            if let Ok(hcur) = LoadCursorW(None, cursor_id) {
                SetCursor(hcur);
            }
        }
    }
}
