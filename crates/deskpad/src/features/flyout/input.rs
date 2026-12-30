use super::*;

impl StatusFlyoutInner {
    // ==================== HIT TESTING & INPUT ====================

    pub(super) fn hit_test(&self, x: f32, y: f32) -> Option<FlyoutHit> {
        let p = self.panel_rect_dip();
        match self.kind {
            FlyoutKind::Tray => {
                let cols = self.tray_cols();
                let max_show = cols * 5;
                let scroll_row = self.tray_scroll_row.min(self.tray_max_scroll_row());
                let start_idx = scroll_row * cols;
                let vis_count = self.tray_icons.len().saturating_sub(start_idx).min(max_show);
                for vis_slot in 0..vis_count {
                    let i = start_idx + vis_slot;
                    let cell = self.tray_cell_rect(p, vis_slot);
                    if point_in_rect(x, y, cell) {
                        let pin_r = self.tray_pin_rect(cell);
                        if point_in_rect(x, y, pin_r) {
                            return Some(FlyoutHit::TrayPinBtn(i));
                        }
                        return Some(FlyoutHit::TrayIcon(i));
                    }
                }
                None
            }
            FlyoutKind::Bluetooth => {
                if self.connectivity.summary.bt_available
                    && point_in_rect(x, y, self.bt_toggle_rect(p))
                {
                    return Some(FlyoutHit::BtToggle);
                }
                let list_top = p.top + 98.0;
                for i in 0..self.connectivity.bt_devices.len().min(6) {
                    let ry = list_top + i as f32 * 38.0;
                    if point_in_rect(x, y, rect(p.left + 12.0, ry, p.right - 12.0, ry + 34.0)) {
                        return Some(FlyoutHit::BtDevice(i));
                    }
                }
                let (btn_l, btn_r) = self.footer_two_btn_rects(p);
                if point_in_rect(x, y, btn_l) {
                    return Some(FlyoutHit::BtRefresh);
                }
                if point_in_rect(x, y, btn_r) {
                    return Some(FlyoutHit::BtSettings);
                }
                None
            }
            FlyoutKind::Network => {
                if self.connectivity.summary.wifi_available
                    && point_in_rect(x, y, self.wifi_toggle_rect(p))
                {
                    return Some(FlyoutHit::WifiToggle);
                }
                if self.connectivity.summary.wifi_connected
                    && point_in_rect(x, y, self.wifi_disconnect_rect(p))
                {
                    return Some(FlyoutHit::WifiDisconnect);
                }
                if self.wifi_pwd_target.is_some() {
                    let (_, input_r, eye_r, submit_r, cancel_r) = self.wifi_pwd_rects(p);
                    if point_in_rect(x, y, eye_r) {
                        return Some(FlyoutHit::WifiPwdReveal);
                    }
                    if point_in_rect(x, y, input_r) {
                        return Some(FlyoutHit::WifiPwdBox);
                    }
                    if point_in_rect(x, y, submit_r) {
                        return Some(FlyoutHit::WifiPwdSubmit);
                    }
                    if point_in_rect(x, y, cancel_r) {
                        return Some(FlyoutHit::WifiPwdCancel);
                    }
                }
                if self.connectivity.summary.wifi_enabled {
                    let list_top = self.wifi_list_top(p);
                    for i in 0..self.connectivity.wifi_networks.len().min(6) {
                        let ry = list_top + i as f32 * 36.0;
                        if point_in_rect(x, y, rect(p.left + 12.0, ry, p.right - 12.0, ry + 32.0)) {
                            return Some(FlyoutHit::WifiNetwork(i));
                        }
                    }
                }
                let (btn_l, btn_r) = self.footer_two_btn_rects(p);
                if point_in_rect(x, y, btn_l) {
                    return Some(FlyoutHit::WifiScan);
                }
                if point_in_rect(x, y, btn_r) {
                    return Some(FlyoutHit::NetSettings);
                }
                None
            }
            FlyoutKind::Brightness => {
                let mr = self.bright_master_slider_rect(p);
                if point_in_rect(x, y, rect(mr.left - 4.0, mr.top - 4.0, mr.right + 4.0, mr.bottom + 4.0)) {
                    return Some(FlyoutHit::BrightSlider(None));
                }
                for (pr, pct) in self.bright_preset_rects(p) {
                    if point_in_rect(x, y, pr) {
                        return Some(FlyoutHit::BrightPreset(pct));
                    }
                }
                if self.brightness.monitors.len() > 1 {
                    let sec_y = p.top + 130.0;
                    for i in 0..self.brightness.monitors.len().min(3) {
                        let sy = sec_y + 26.0 + i as f32 * 44.0 + 18.0;
                        if point_in_rect(x, y, rect(p.left + 12.0, sy, p.right - 12.0, sy + 20.0)) {
                            return Some(FlyoutHit::BrightSlider(Some(i)));
                        }
                    }
                }
                if point_in_rect(x, y, rect(p.left + 14.0, p.bottom - 38.0, p.right - 14.0, p.bottom - 12.0)) {
                    return Some(FlyoutHit::DisplaySettings);
                }
                None
            }
            FlyoutKind::Media => {
                let (prev_r, play_r, next_r) = self.media_btn_rects(p);
                if point_in_rect(x, y, play_r) {
                    return Some(FlyoutHit::MediaPlayPause);
                }
                if point_in_rect(x, y, prev_r) {
                    return Some(FlyoutHit::MediaPrev);
                }
                if point_in_rect(x, y, next_r) {
                    return Some(FlyoutHit::MediaNext);
                }
                None
            }
            FlyoutKind::Settings => {
                // Sticky header controls (unscrolled coordinates)
                if point_in_rect(x, y, self.settings_version_badge_rect(p)) {
                    return Some(FlyoutHit::SettingsVersionBadge);
                }
                for (tr, tab) in self.settings_tab_rects(p) {
                    if point_in_rect(x, y, tr) {
                        return Some(FlyoutHit::SettingsTab(tab));
                    }
                }
                if y < p.top + SETTINGS_HEADER_H_DIP {
                    return None;
                }
                let sy = y + self.settings_scroll_y.clamp(0.0, self.settings_max_scroll());
                match self.settings_tab {
                    SettingsTab::AppearanceDock => {
                        for (sr, mode, _) in self.settings_theme_rects(p) {
                            if point_in_rect(x, sy, sr) {
                                return Some(FlyoutHit::SettingsTheme(mode));
                            }
                        }
                        for (sr, mode, _) in self.settings_dock_theme_rects(p) {
                            if point_in_rect(x, sy, sr) {
                                return Some(FlyoutHit::SettingsDockTheme(mode));
                            }
                        }
                        let isr = self.settings_icon_slider_rect(p);
                        if point_in_rect(
                            x,
                            sy,
                            rect(isr.left - 4.0, isr.top - 4.0, isr.right + 4.0, isr.bottom + 4.0),
                        ) {
                            return Some(FlyoutHit::SettingsIconSlider);
                        }
                        let dock_card = self.settings_dock_card_rect(p);
                        for (rr, id, _) in
                            self.settings_card_toggle_rows(dock_card, 28.0, SETTINGS_DOCK_TOGGLES)
                        {
                            if point_in_rect(x, sy, rr) {
                                return Some(FlyoutHit::SettingsToggle(id));
                            }
                        }
                        let (_, clone_btn, restore_btn) = self.settings_taskbar_clone_rects(p);
                        if point_in_rect(x, sy, clone_btn) {
                            return Some(FlyoutHit::SettingsCloneTaskbar);
                        }
                        if let Some(rb) = restore_btn {
                            if point_in_rect(x, sy, rb) {
                                return Some(FlyoutHit::SettingsRestorePinBackup);
                            }
                        }
                    }
                    SettingsTab::TopBarScreen => {
                        let tb_card = self.settings_topbar_card_rect(p);
                        for (rr, id, _) in
                            self.settings_card_toggle_rows(tb_card, 30.0, SETTINGS_TOPBAR_TOGGLES)
                        {
                            if point_in_rect(x, sy, rr) {
                                return Some(FlyoutHit::SettingsToggle(id));
                            }
                        }
                        let mm_card = self.settings_multimon_card_rect(p);
                        for (rr, id, _) in
                            self.settings_card_toggle_rows(mm_card, 30.0, SETTINGS_MULTIMON_TOGGLES)
                        {
                            if point_in_rect(x, sy, rr) {
                                return Some(FlyoutHit::SettingsToggle(id));
                            }
                        }
                        for (cr, corner_id, _, _, _) in self.settings_hot_corner_rects(p) {
                            if point_in_rect(x, sy, cr) {
                                return Some(FlyoutHit::SettingsHotCorner(corner_id));
                            }
                        }
                    }
                    SettingsTab::Shortcuts => {
                        let qt_card = self.settings_quick_toggle_card_rect(p);
                        for (rr, id, _) in
                            self.settings_card_toggle_rows(qt_card, 30.0, SETTINGS_SHORTCUT_TOGGLES)
                        {
                            if point_in_rect(x, sy, rr) {
                                return Some(FlyoutHit::SettingsToggle(id));
                            }
                        }
                        let (_, ss_rec, ss_act, cb_rec, cb_act, ret_btn, _) =
                            self.settings_hotkey_card_rects(p);
                        if point_in_rect(x, sy, ss_rec) {
                            return Some(FlyoutHit::SettingsRecordHotkey(HotkeyTarget::Screenshot));
                        }
                        if point_in_rect(x, sy, ss_act) {
                            return Some(FlyoutHit::SettingsQuickScreenshot);
                        }
                        if point_in_rect(x, sy, cb_rec) {
                            return Some(FlyoutHit::SettingsRecordHotkey(HotkeyTarget::Clipboard));
                        }
                        if point_in_rect(x, sy, cb_act) {
                            return Some(FlyoutHit::SettingsQuickClipboard);
                        }
                        if point_in_rect(x, sy, ret_btn) {
                            return Some(FlyoutHit::SettingsCycleClipboardRetention);
                        }
                    }
                    SettingsTab::System => {
                        let (_, upd_toggle_row, upd_btn) = self.settings_update_card_rects(p);
                        if point_in_rect(x, sy, upd_toggle_row) {
                            return Some(FlyoutHit::SettingsToggle(SettingsToggleId::AutoUpdate));
                        }
                        if point_in_rect(x, sy, upd_btn) {
                            return Some(FlyoutHit::SettingsUpdateAction);
                        }
                        let (_, pwr_row, logs_btn) = self.settings_power_logs_rects(p);
                        if point_in_rect(x, sy, pwr_row) {
                            return Some(FlyoutHit::SettingsToggle(SettingsToggleId::BatterySaverFps));
                        }
                        if point_in_rect(x, sy, logs_btn) {
                            return Some(FlyoutHit::SettingsOpenLogs);
                        }
                        for (cr, i) in self.settings_game_chip_rects(p) {
                            if point_in_rect(x, sy, cr) {
                                return Some(FlyoutHit::SettingsRemoveGame(i));
                            }
                        }
                    }
                }
                None
            }
            FlyoutKind::Volume => {
                let (mute_r, track_r) = self.volume_slider_rects(p);
                if point_in_rect(x, y, mute_r) {
                    return Some(FlyoutHit::MuteBtn);
                }
                if point_in_rect(
                    x,
                    y,
                    rect(track_r.left - 4.0, track_r.top - 4.0, track_r.right + 4.0, track_r.bottom + 4.0),
                ) {
                    return Some(FlyoutHit::VolumeSlider);
                }
                let list_top = p.top + 126.0;
                let max_off = self.audio_devices.len().saturating_sub(5);
                let off = self.audio_scroll_offset.min(max_off);
                let vis_count = self.audio_devices.len().saturating_sub(off).min(5);
                for vis_slot in 0..vis_count {
                    let i = off + vis_slot;
                    let ry = list_top + vis_slot as f32 * 36.0;
                    if point_in_rect(x, y, rect(p.left + 12.0, ry, p.right - 12.0, ry + 32.0)) {
                        return Some(FlyoutHit::AudioDevice(i));
                    }
                }
                if point_in_rect(x, y, rect(p.left + 14.0, p.bottom - 38.0, p.right - 14.0, p.bottom - 12.0)) {
                    return Some(FlyoutHit::SoundSettings);
                }
                None
            }
            FlyoutKind::Battery => {
                let list_top = p.top + 126.0;
                let max_off = self.power_plans.len().saturating_sub(5);
                let off = self.power_scroll_offset.min(max_off);
                let vis_count = self.power_plans.len().saturating_sub(off).min(5);
                for vis_slot in 0..vis_count {
                    let i = off + vis_slot;
                    let ry = list_top + vis_slot as f32 * 36.0;
                    if point_in_rect(x, y, rect(p.left + 12.0, ry, p.right - 12.0, ry + 32.0)) {
                        return Some(FlyoutHit::PowerPlan(i));
                    }
                }
                let row0_y = p.bottom - 140.0;
                let row1_y = p.bottom - 102.0;
                let row2_y = p.bottom - 66.0;
                let btn_h = 28.0;
                let gap = 8.0;
                let bw = (p.right - p.left - 28.0 - gap) * 0.5;
                let x1 = p.left + 14.0;
                let x2 = x1 + bw + gap;
                for (r, hit) in [
                    (rect(x1, row0_y, x1 + bw, row0_y + 30.0), FlyoutHit::ActionKeepAwake),
                    (rect(x2, row0_y, x2 + bw, row0_y + 30.0), FlyoutHit::ActionDoNotDisturb),
                    (rect(x1, row1_y, x1 + bw, row1_y + btn_h), FlyoutHit::ActionSleep),
                    (rect(x2, row1_y, x2 + bw, row1_y + btn_h), FlyoutHit::ActionLock),
                    (rect(x1, row2_y, x1 + bw, row2_y + btn_h), FlyoutHit::ActionRestart),
                    (rect(x2, row2_y, x2 + bw, row2_y + btn_h), FlyoutHit::ActionShutdown),
                ] {
                    if point_in_rect(x, y, r) {
                        return Some(hit);
                    }
                }
                if point_in_rect(x, y, rect(p.left + 14.0, p.bottom - 32.0, p.right - 14.0, p.bottom - 10.0)) {
                    return Some(FlyoutHit::PowerSettings);
                }
                None
            }
            FlyoutKind::Clock => {
                let (prev_r, next_r, today_r) = self.calendar_nav_rects(p);
                if point_in_rect(x, y, prev_r) {
                    return Some(FlyoutHit::CalPrev);
                }
                if point_in_rect(x, y, next_r) {
                    return Some(FlyoutHit::CalNext);
                }
                let is_cur = self.cal_year == self.status.year && self.cal_month == self.status.month;
                if !is_cur && point_in_rect(x, y, today_r) {
                    return Some(FlyoutHit::CalToday);
                }
                if point_in_rect(x, y, rect(p.left + 14.0, p.bottom - 36.0, p.right - 14.0, p.bottom - 12.0)) {
                    return Some(FlyoutHit::DateSettings);
                }
                None
            }
        }
    }

    pub(super) fn apply_volume_from_x(&mut self, x: f32) {
        let p = self.panel_rect_dip();
        let (_, track_r) = self.volume_slider_rects(p);
        let frac = ((x - track_r.left) / (track_r.right - track_r.left).max(1.0)).clamp(0.0, 1.0);
        let pct = (frac * 100.0).round() as i32;
        system_status::set_master_volume_percent(pct);
        self.status = system_status::query_system_status();
        self.vol_spring.snap(if self.status.muted {
            0.0
        } else {
            self.status.volume_percent as f32 / 100.0
        });
        self.notify_dock();
        self.render_frame();
    }

    pub(super) fn notify_dock(&self) {
        unsafe {
            let _ = PostMessageW(self.dock_hwnd, WM_FLYOUT_STATUS_CHANGED, WPARAM(0), LPARAM(0));
        }
    }

    pub(super) fn step_calendar_month(&mut self, delta: i32) {
        let mut m = self.cal_month as i32 + delta;
        let mut y = self.cal_year;
        while m < 1 {
            m += 12;
            y -= 1;
        }
        while m > 12 {
            m -= 12;
            y += 1;
        }
        self.cal_year = y.clamp(1970, 2100);
        self.cal_month = m as u32;
        self.render_frame();
    }

    pub(super) fn apply_brightness_from_x(&mut self, target_idx: Option<usize>, x: f32) {
        let p = self.panel_rect_dip();
        let track_r = if target_idx.is_none() {
            self.bright_master_slider_rect(p)
        } else {
            rect(p.left + 16.0, 0.0, p.right - 16.0, 0.0)
        };
        let frac = ((x - track_r.left) / (track_r.right - track_r.left).max(1.0)).clamp(0.0, 1.0);
        let pct = (frac * 100.0).round() as u8;
        self.brightness = brightness::optimistic_update(target_idx, pct);
        if target_idx.is_none() || target_idx == Some(0) {
            self.bright_spring.snap(pct as f32 / 100.0);
        }
        brightness::set_brightness_async(target_idx, pct, self.dock_hwnd);
        self.render_frame();
    }

    pub(super) fn apply_icon_size_from_x(&mut self, x: f32) {
        let p = self.panel_rect_dip();
        let sr = self.settings_icon_slider_rect(p);
        let frac = ((x - sr.left) / (sr.right - sr.left).max(1.0)).clamp(0.0, 1.0);
        let sz = (30.0 + frac * 20.0).round();
        if (self.settings_cfg.dock_icon_size_dip - sz).abs() >= 0.5 {
            self.settings_cfg.dock_icon_size_dip = sz;
            self.push_settings_action(SettingsAction::SetDockIconSize(sz));
            self.render_frame();
        }
    }

    pub(super) fn submit_wifi_password(&mut self) {
        let Some(net) = self.wifi_pwd_target.take() else {
            return;
        };
        let pwd = std::mem::take(&mut self.wifi_pwd_text);
        self.wifi_pwd_reveal = false;
        self.set_keyboard_focus_mode(false);
        self.reposition_if_size_changed();
        if pwd.is_empty() && net.secured {
            self.connectivity.busy_notice = Some("密码不能为空".to_string());
            self.render_frame();
            return;
        }
        self.connectivity.busy_notice = Some(format!("正在连接 {}...", net.ssid));
        self.render_frame();
        connectivity::connect_wifi_with_password_async(
            net.ssid,
            pwd,
            net.secured,
            net.auth_algo,
            net.cipher_algo,
            self.dock_hwnd,
        );
    }

    pub(super) fn on_mouse_move(&mut self, x: f32, y: f32) {
        self.mouse_dip = (x, y);
        if self.dragging_volume {
            self.apply_volume_from_x(x);
            return;
        }
        if let Some(target) = self.dragging_brightness {
            self.apply_brightness_from_x(target, x);
            return;
        }
        if self.dragging_icon_size {
            self.apply_icon_size_from_x(x);
            return;
        }
        let next = self.hit_test(x, y);
        if next != self.hovered {
            self.hovered = next;
            self.request_render();
        }
    }

    pub(super) fn on_lbutton_down(&mut self, x: f32, y: f32) {
        self.mouse_dip = (x, y);
        if self.kind == FlyoutKind::Volume && self.hit_test(x, y) == Some(FlyoutHit::VolumeSlider) {
            self.dragging_volume = true;
            unsafe {
                SetCapture(self.hwnd);
            }
            self.apply_volume_from_x(x);
        } else if self.kind == FlyoutKind::Brightness {
            if let Some(FlyoutHit::BrightSlider(target)) = self.hit_test(x, y) {
                self.dragging_brightness = Some(target);
                unsafe {
                    SetCapture(self.hwnd);
                }
                self.apply_brightness_from_x(target, x);
            }
        } else if self.kind == FlyoutKind::Settings
            && self.hit_test(x, y) == Some(FlyoutHit::SettingsIconSlider)
        {
            self.dragging_icon_size = true;
            unsafe {
                SetCapture(self.hwnd);
            }
            self.apply_icon_size_from_x(x);
        } else if self.kind == FlyoutKind::Tray {
            if let Some(FlyoutHit::TrayIcon(i)) = self.hit_test(x, y) {
                if let Some(item) = self.tray_icons.get(i).cloned() {
                    let is_dbl = self
                        .last_tray_click
                        .map(|(prev_id, t)| prev_id == item.id && t.elapsed().as_millis() <= 420)
                        .unwrap_or(false);
                    self.last_tray_click = if is_dbl {
                        None
                    } else {
                        Some((item.id, Instant::now()))
                    };
                    let anchor = self.tray_cell_screen_rect(i);
                    self.record_tray_interaction(item.target_hwnd);
                    self.push_tray_action(TrayFlyoutAction::MouseEvent {
                        id: item.id,
                        ev: if is_dbl {
                            TrayMouseEvent::LeftDoubleClick
                        } else {
                            TrayMouseEvent::LeftDown
                        },
                        anchor,
                    });
                }
            }
        }
    }

    pub(super) fn record_tray_interaction(&mut self, target_hwnd: HWND) {
        self.tray_rclick_at = Some(Instant::now());
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(target_hwnd, Some(&mut pid));
        }
        self.tray_target_pid = if pid != 0 { Some(pid) } else { None };
    }

    pub(super) fn on_lbutton_up(&mut self, x: f32, y: f32) {
        self.mouse_dip = (x, y);
        if self.dragging_volume || self.dragging_brightness.is_some() || self.dragging_icon_size {
            self.dragging_volume = false;
            self.dragging_brightness = None;
            self.dragging_icon_size = false;
            unsafe {
                let _ = ReleaseCapture();
            }
            return;
        }
        let Some(hit) = self.hit_test(x, y) else {
            return;
        };
        match hit {
            FlyoutHit::TrayIcon(i) => {
                if let Some(item) = self.tray_icons.get(i).cloned() {
                    let anchor = self.tray_cell_screen_rect(i);
                    self.record_tray_interaction(item.target_hwnd);
                    self.push_tray_action(TrayFlyoutAction::MouseEvent {
                        id: item.id,
                        ev: TrayMouseEvent::LeftUp,
                        anchor,
                    });
                }
            }
            FlyoutHit::TrayPinBtn(i) => {
                self.toggle_tray_pin_at(i);
            }
            FlyoutHit::BtToggle => {
                let next_on = !self.connectivity.summary.bt_enabled;
                self.connectivity.summary.bt_enabled = next_on;
                self.connectivity.busy_notice = Some(if next_on {
                    "正在开启蓝牙...".to_string()
                } else {
                    "正在关闭蓝牙...".to_string()
                });
                self.start_anim_timer();
                self.request_render();
                connectivity::toggle_bluetooth_async(next_on, self.dock_hwnd);
            }
            FlyoutHit::BtDevice(i) => {
                if let Some(dev) = self.connectivity.bt_devices.get(i).cloned() {
                    let want_connect = !dev.connected;
                    self.connectivity.busy_notice = Some(if want_connect {
                        format!("正在连接 {}...", dev.name)
                    } else {
                        format!("正在断开 {}...", dev.name)
                    });
                    self.request_render();
                    connectivity::toggle_bt_device_async(dev, want_connect, self.dock_hwnd);
                }
            }
            FlyoutHit::BtRefresh => {
                self.connectivity.busy_notice = Some("正在刷新蓝牙设备...".to_string());
                self.request_render();
                connectivity::request_async_refresh(self.dock_hwnd, true);
            }
            FlyoutHit::BtSettings => {
                self.hide_immediately();
                system_status::open_uri("ms-settings:bluetooth");
            }
            FlyoutHit::WifiToggle => {
                let next_on = !self.connectivity.summary.wifi_enabled;
                self.connectivity.summary.wifi_enabled = next_on;
                self.connectivity.busy_notice = Some(if next_on {
                    "正在开启 Wi-Fi...".to_string()
                } else {
                    "正在关闭 Wi-Fi...".to_string()
                });
                self.start_anim_timer();
                self.request_render();
                connectivity::toggle_wifi_async(next_on, self.dock_hwnd);
            }
            FlyoutHit::WifiDisconnect => {
                self.connectivity.busy_notice = Some("正在断开 Wi-Fi...".to_string());
                self.request_render();
                connectivity::disconnect_wifi_async(self.dock_hwnd);
            }
            FlyoutHit::WifiNetwork(i) => {
                if let Some(net) = self.connectivity.wifi_networks.get(i).cloned() {
                    if net.connected {
                        // Already connected: no-op
                    } else if !net.profile_name.is_empty() {
                        self.wifi_pwd_target = None;
                        self.wifi_pwd_text.clear();
                        self.reposition_if_size_changed();
                        self.connectivity.busy_notice = Some(format!("正在连接 {}...", net.ssid));
                        self.request_render();
                        connectivity::connect_wifi_profile_async(net.profile_name, self.dock_hwnd);
                    } else if !net.secured {
                        self.wifi_pwd_target = None;
                        self.wifi_pwd_text.clear();
                        self.reposition_if_size_changed();
                        self.connectivity.busy_notice = Some(format!("正在连接 {}...", net.ssid));
                        self.request_render();
                        connectivity::connect_wifi_with_password_async(
                            net.ssid,
                            String::new(),
                            false,
                            net.auth_algo,
                            net.cipher_algo,
                            self.dock_hwnd,
                        );
                    } else {
                        self.wifi_pwd_target = Some(net);
                        self.wifi_pwd_text.clear();
                        self.wifi_pwd_reveal = false;
                        self.reposition_if_size_changed();
                        self.set_keyboard_focus_mode(true);
                        self.render_frame();
                    }
                }
            }
            FlyoutHit::WifiPwdBox => {
                self.set_keyboard_focus_mode(true);
            }
            FlyoutHit::WifiPwdReveal => {
                self.wifi_pwd_reveal = !self.wifi_pwd_reveal;
                self.render_frame();
            }
            FlyoutHit::WifiPwdSubmit => {
                self.submit_wifi_password();
            }
            FlyoutHit::WifiPwdCancel => {
                self.wifi_pwd_target = None;
                self.wifi_pwd_text.clear();
                self.wifi_pwd_reveal = false;
                self.set_keyboard_focus_mode(false);
                self.reposition_if_size_changed();
                self.render_frame();
            }
            FlyoutHit::BrightSlider(target) => {
                self.apply_brightness_from_x(target, x);
            }
            FlyoutHit::BrightPreset(pct) => {
                self.brightness = brightness::optimistic_update(None, pct);
                self.start_anim_timer();
                brightness::set_brightness_async(None, pct, self.dock_hwnd);
                self.request_render();
            }
            FlyoutHit::DisplaySettings => {
                self.hide_immediately();
                system_status::open_uri("ms-settings:display");
            }
            FlyoutHit::MediaPrev => {
                media_control::send_command_async(MediaCommand::Previous, self.dock_hwnd);
            }
            FlyoutHit::MediaPlayPause => {
                self.media.playing = !self.media.playing;
                self.render_frame();
                media_control::send_command_async(MediaCommand::TogglePlayPause, self.dock_hwnd);
            }
            FlyoutHit::MediaNext => {
                media_control::send_command_async(MediaCommand::Next, self.dock_hwnd);
            }
            FlyoutHit::SettingsTab(tab) => {
                if self.settings_tab != tab {
                    self.settings_tab = tab;
                    self.settings_scroll_y = 0.0;
                    if tab == SettingsTab::System {
                        self.logs_total_bytes = crate::core::logger::total_logs_bytes();
                    }
                    if self.recording_hotkey.take().is_some() {
                        self.set_keyboard_focus_mode(false);
                        self.push_settings_action(SettingsAction::SetHotkeyRecording(false));
                    }
                    self.hovered = self.hit_test(self.mouse_dip.0, self.mouse_dip.1);
                    self.render_frame();
                }
            }
            FlyoutHit::SettingsVersionBadge => {
                if self.settings_tab != SettingsTab::System {
                    self.settings_tab = SettingsTab::System;
                    self.settings_scroll_y = 0.0;
                    self.logs_total_bytes = crate::core::logger::total_logs_bytes();
                    if self.recording_hotkey.take().is_some() {
                        self.set_keyboard_focus_mode(false);
                        self.push_settings_action(SettingsAction::SetHotkeyRecording(false));
                    }
                    self.hovered = self.hit_test(self.mouse_dip.0, self.mouse_dip.1);
                    self.render_frame();
                }
            }
            FlyoutHit::SettingsTheme(mode) => {
                self.settings_cfg.theme_mode = mode;
                self.push_settings_action(SettingsAction::SetThemeMode(mode));
                self.render_frame();
            }
            FlyoutHit::SettingsDockTheme(mode) => {
                self.settings_cfg.dock_theme_mode = mode;
                self.push_settings_action(SettingsAction::SetDockThemeMode(mode));
                self.render_frame();
            }
            FlyoutHit::SettingsIconSlider => {
                self.apply_icon_size_from_x(x);
            }
            FlyoutHit::SettingsToggle(id) => {
                let act = match id {
                    SettingsToggleId::TopBarEnabled => {
                        self.settings_cfg.top_bar_enabled = !self.settings_cfg.top_bar_enabled;
                        SettingsAction::ToggleTopBar
                    }
                    SettingsToggleId::MultiMonitorTopBar => {
                        self.settings_cfg.multi_monitor_top_bar =
                            !self.settings_cfg.multi_monitor_top_bar;
                        SettingsAction::ToggleMultiMonitorTopBar
                    }
                    SettingsToggleId::TopBarAutoHideFullscreen => {
                        self.settings_cfg.top_bar_auto_hide_in_fullscreen =
                            !self.settings_cfg.top_bar_auto_hide_in_fullscreen;
                        SettingsAction::ToggleTopBarAutoHideFullscreen
                    }
                    SettingsToggleId::TopBarPerfMonitor => {
                        self.settings_cfg.top_bar_show_perf_monitor =
                            !self.settings_cfg.top_bar_show_perf_monitor;
                        SettingsAction::ToggleTopBarPerfMonitor
                    }
                    SettingsToggleId::DockAutoHide => {
                        self.settings_cfg.auto_hide = !self.settings_cfg.auto_hide;
                        SettingsAction::ToggleDockAutoHide
                    }
                    SettingsToggleId::DockFollowCursorMonitor => {
                        self.settings_cfg.dock_follow_cursor_monitor =
                            !self.settings_cfg.dock_follow_cursor_monitor;
                        SettingsAction::ToggleDockFollowCursorMonitor
                    }
                    SettingsToggleId::DockAlwaysOnDesktop => {
                        self.settings_cfg.dock_always_on_desktop =
                            !self.settings_cfg.dock_always_on_desktop;
                        SettingsAction::ToggleDockAlwaysOnDesktop
                    }
                    SettingsToggleId::BatterySaverFps => {
                        self.settings_cfg.battery_saver_dock_fps =
                            !self.settings_cfg.battery_saver_dock_fps;
                        SettingsAction::ToggleBatterySaverFps
                    }
                    SettingsToggleId::WinKeyLaunchpad => {
                        self.settings_cfg.win_key_launchpad = !self.settings_cfg.win_key_launchpad;
                        SettingsAction::ToggleWinKeyLaunchpad
                    }
                    SettingsToggleId::HideNativeTaskbar => {
                        self.settings_cfg.hide_native_taskbar =
                            !self.settings_cfg.hide_native_taskbar;
                        SettingsAction::ToggleHideNativeTaskbar
                    }
                    SettingsToggleId::ShowDockFinder => {
                        self.settings_cfg.show_dock_finder = !self.settings_cfg.show_dock_finder;
                        SettingsAction::ToggleShowDockFinder
                    }
                    SettingsToggleId::ShowDockTrash => {
                        self.settings_cfg.show_dock_trash = !self.settings_cfg.show_dock_trash;
                        SettingsAction::ToggleShowDockTrash
                    }
                    SettingsToggleId::SpotlightHotkey => {
                        self.settings_cfg.spotlight_hotkey_enabled =
                            !self.settings_cfg.spotlight_hotkey_enabled;
                        SettingsAction::ToggleSpotlightHotkey
                    }
                    SettingsToggleId::ClipboardEnabled => {
                        self.settings_cfg.clipboard_enabled = !self.settings_cfg.clipboard_enabled;
                        SettingsAction::ToggleClipboardEnabled
                    }
                    SettingsToggleId::AutoUpdate => {
                        self.settings_cfg.auto_update_enabled =
                            !self.settings_cfg.auto_update_enabled;
                        SettingsAction::ToggleAutoUpdate
                    }
                };
                self.push_settings_action(act);
                self.render_frame();
            }
            FlyoutHit::SettingsRecordHotkey(target) => {
                if self.recording_hotkey == Some(target) {
                    self.recording_hotkey = None;
                    self.set_keyboard_focus_mode(false);
                    self.push_settings_action(SettingsAction::SetHotkeyRecording(false));
                } else {
                    self.recording_hotkey = Some(target);
                    self.push_settings_action(SettingsAction::SetHotkeyRecording(true));
                    self.set_keyboard_focus_mode(true);
                }
                self.render_frame();
            }
            FlyoutHit::SettingsCycleClipboardRetention => {
                self.settings_cfg.clipboard_retention_days =
                    crate::features::dock::config::next_clipboard_retention_days(
                        self.settings_cfg.clipboard_retention_days,
                    );
                self.push_settings_action(SettingsAction::CycleClipboardRetention);
                self.render_frame();
            }
            FlyoutHit::SettingsQuickScreenshot => {
                self.hide_immediately();
                self.push_settings_action(SettingsAction::LaunchScreenshotNow);
            }
            FlyoutHit::SettingsQuickClipboard => {
                self.hide_immediately();
                self.push_settings_action(SettingsAction::OpenClipboardNow);
            }
            FlyoutHit::SettingsUpdateAction => {
                if !matches!(
                    self.update_snap.phase,
                    UpdatePhase::Checking
                        | UpdatePhase::Downloading { .. }
                        | UpdatePhase::Installing { .. }
                ) {
                    self.push_settings_action(SettingsAction::TriggerUpdateAction);
                    self.render_frame();
                }
            }
            FlyoutHit::SettingsOpenLogs => {
                self.hide_immediately();
                self.push_settings_action(SettingsAction::OpenLogsFolder);
            }
            FlyoutHit::SettingsCloneTaskbar => {
                self.push_settings_action(SettingsAction::CloneWindowsTaskbar);
                self.render_frame();
            }
            FlyoutHit::SettingsRestorePinBackup => {
                self.push_settings_action(SettingsAction::RestoreDockPinBackup);
                self.render_frame();
            }
            FlyoutHit::SettingsHotCorner(corner_id) => {
                match corner_id {
                    0 => self.settings_cfg.hot_corners.top_left = self.settings_cfg.hot_corners.top_left.next(),
                    1 => self.settings_cfg.hot_corners.top_right = self.settings_cfg.hot_corners.top_right.next(),
                    2 => self.settings_cfg.hot_corners.bottom_left = self.settings_cfg.hot_corners.bottom_left.next(),
                    _ => self.settings_cfg.hot_corners.bottom_right = self.settings_cfg.hot_corners.bottom_right.next(),
                }
                self.push_settings_action(SettingsAction::CycleHotCorner(corner_id));
                self.render_frame();
            }
            FlyoutHit::SettingsRemoveGame(i) => {
                if i < self.settings_cfg.game_fullscreen_blacklist.len() {
                    let exe = self.settings_cfg.game_fullscreen_blacklist.remove(i);
                    self.push_settings_action(SettingsAction::RemoveGameBlacklist(exe));
                    self.reposition_if_size_changed();
                    self.render_frame();
                }
            }
            FlyoutHit::WifiScan => {
                self.connectivity.busy_notice = Some("正在扫描附近 Wi-Fi...".to_string());
                self.request_render();
                connectivity::scan_wifi_async(self.dock_hwnd);
            }
            FlyoutHit::NetSettings => {
                self.hide_immediately();
                system_status::open_uri("ms-settings:network");
            }
            FlyoutHit::MuteBtn => {
                system_status::toggle_master_mute();
                self.status = system_status::query_system_status();
                self.notify_dock();
                self.start_anim_timer();
                self.request_render();
            }
            FlyoutHit::VolumeSlider => {
                self.apply_volume_from_x(x);
            }
            FlyoutHit::AudioDevice(i) => {
                if let Some(dev) = self.audio_devices.get(i).cloned() {
                    if system_status::set_default_audio_device(&dev.id) {
                        for d in &mut self.audio_devices {
                            d.is_default = d.id == dev.id;
                        }
                        self.status = system_status::query_system_status();
                        self.notify_dock();
                        self.render_frame();
                        self.spawn_audio_devices_refresh();
                    }
                }
            }
            FlyoutHit::SoundSettings => {
                self.hide_immediately();
                system_status::open_uri("ms-settings:sound");
            }
            FlyoutHit::PowerPlan(i) => {
                if let Some(plan) = self.power_plans.get(i).cloned() {
                    if system_status::set_active_power_plan(plan.guid) {
                        for p in &mut self.power_plans {
                            p.active = p.guid == plan.guid;
                        }
                        self.render_frame();
                        self.spawn_power_plans_refresh();
                    }
                }
            }
            FlyoutHit::ActionKeepAwake => {
                self.keep_awake = !self.keep_awake;
                self.push_settings_action(SettingsAction::ToggleKeepAwake);
                self.render_frame();
            }
            FlyoutHit::ActionDoNotDisturb => {
                self.do_not_disturb = !self.do_not_disturb;
                self.push_settings_action(SettingsAction::ToggleDoNotDisturb);
                self.render_frame();
            }
            FlyoutHit::ActionSleep => {
                self.hide_immediately();
                system_status::sleep_pc();
            }
            FlyoutHit::ActionLock => {
                self.hide_immediately();
                system_status::lock_pc();
            }
            FlyoutHit::ActionRestart => {
                let confirmed = self
                    .power_confirm
                    .map(|(k, t)| k == PowerConfirmKind::Restart && t.elapsed().as_millis() < 3500)
                    .unwrap_or(false);
                if confirmed {
                    self.hide_immediately();
                    system_status::restart_pc();
                } else {
                    self.power_confirm = Some((PowerConfirmKind::Restart, Instant::now()));
                    self.render_frame();
                }
            }
            FlyoutHit::ActionShutdown => {
                let confirmed = self
                    .power_confirm
                    .map(|(k, t)| k == PowerConfirmKind::Shutdown && t.elapsed().as_millis() < 3500)
                    .unwrap_or(false);
                if confirmed {
                    self.hide_immediately();
                    system_status::shutdown_pc();
                } else {
                    self.power_confirm = Some((PowerConfirmKind::Shutdown, Instant::now()));
                    self.render_frame();
                }
            }
            FlyoutHit::PowerSettings => {
                self.hide_immediately();
                system_status::open_uri("ms-settings:powersleep");
            }
            FlyoutHit::CalPrev => self.step_calendar_month(-1),
            FlyoutHit::CalNext => self.step_calendar_month(1),
            FlyoutHit::CalToday => {
                self.cal_year = self.status.year;
                self.cal_month = self.status.month;
                self.render_frame();
            }
            FlyoutHit::DateSettings => {
                self.hide_immediately();
                system_status::open_uri("ms-settings:dateandtime");
            }
        }
    }

    pub(super) fn on_mouse_wheel(&mut self, delta: i16) {
        if delta == 0 {
            return;
        }
        match self.kind {
            FlyoutKind::Volume => {
                let p = self.panel_rect_dip();
                let over_device_list = self.audio_devices.len() > 5
                    && self.mouse_dip.1 >= p.top + 118.0
                    && self.mouse_dip.1 <= p.bottom - 42.0;
                if over_device_list {
                    let max_off = self.audio_devices.len().saturating_sub(5);
                    let next = if delta < 0 {
                        (self.audio_scroll_offset + 1).min(max_off)
                    } else {
                        self.audio_scroll_offset.saturating_sub(1)
                    };
                    if next != self.audio_scroll_offset {
                        self.audio_scroll_offset = next;
                        self.hovered = self.hit_test(self.mouse_dip.0, self.mouse_dip.1);
                        self.request_render();
                    }
                } else {
                    let step = if delta > 0 { 4 } else { -4 };
                    system_status::adjust_master_volume(step);
                    self.status = system_status::query_system_status();
                    self.notify_dock();
                    self.start_anim_timer();
                    self.request_render();
                }
            }
            FlyoutKind::Battery => {
                let max_off = self.power_plans.len().saturating_sub(5);
                if max_off > 0 {
                    let next = if delta < 0 {
                        (self.power_scroll_offset + 1).min(max_off)
                    } else {
                        self.power_scroll_offset.saturating_sub(1)
                    };
                    if next != self.power_scroll_offset {
                        self.power_scroll_offset = next;
                        self.hovered = self.hit_test(self.mouse_dip.0, self.mouse_dip.1);
                        self.request_render();
                    }
                }
            }
            FlyoutKind::Tray => {
                let max_row = self.tray_max_scroll_row();
                if max_row > 0 {
                    let next = if delta < 0 {
                        (self.tray_scroll_row + 1).min(max_row)
                    } else {
                        self.tray_scroll_row.saturating_sub(1)
                    };
                    if next != self.tray_scroll_row {
                        self.tray_scroll_row = next;
                        self.hovered = self.hit_test(self.mouse_dip.0, self.mouse_dip.1);
                        self.request_render();
                    }
                }
            }
            FlyoutKind::Brightness => {
                let delta_pct: i32 = if delta > 0 { 5 } else { -5 };
                let next = (self.brightness.percent as i32 + delta_pct).clamp(5, 100) as u8;
                self.brightness = brightness::optimistic_update(None, next);
                brightness::set_brightness_async(None, next, self.dock_hwnd);
                self.start_anim_timer();
                self.request_render();
            }
            FlyoutKind::Clock => {
                self.step_calendar_month(if delta > 0 { -1 } else { 1 });
            }
            FlyoutKind::Settings => {
                let max_scroll = self.settings_max_scroll();
                if max_scroll > 0.5 {
                    let step = -(delta as f32 / 120.0) * 48.0;
                    let next = (self.settings_scroll_y + step).clamp(0.0, max_scroll);
                    if (next - self.settings_scroll_y).abs() > 0.25 {
                        self.settings_scroll_y = next;
                        self.hovered = self.hit_test(self.mouse_dip.0, self.mouse_dip.1);
                        self.request_render();
                    }
                }
            }
            FlyoutKind::Bluetooth
            | FlyoutKind::Network
            | FlyoutKind::Media => {}
        }
    }

    pub(super) fn on_key_down(&mut self, vk: VIRTUAL_KEY) {
        if self.kind == FlyoutKind::Settings {
            if let Some(target) = self.recording_hotkey {
                if vk == VK_ESCAPE {
                    self.recording_hotkey = None;
                    self.set_keyboard_focus_mode(false);
                    self.push_settings_action(SettingsAction::SetHotkeyRecording(false));
                    self.render_frame();
                    return;
                }
                let ctrl = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
                let alt = unsafe { (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 };
                let shift = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
                let win = unsafe {
                    ((GetKeyState(VK_LWIN.0 as i32) as u16 & 0x8000) != 0)
                        || ((GetKeyState(VK_RWIN.0 as i32) as u16 & 0x8000) != 0)
                };
                if (vk == VK_BACK || vk == VK_DELETE) && !ctrl && !alt && !shift && !win {
                    let cleared = HotkeySpec::disabled();
                    self.recording_hotkey = None;
                    self.set_keyboard_focus_mode(false);
                    match target {
                        HotkeyTarget::Screenshot => {
                            self.settings_cfg.screenshot_hotkey = cleared;
                            self.screenshot_hotkey_conflict = false;
                            self.push_settings_action(SettingsAction::SetScreenshotHotkey(cleared));
                        }
                        HotkeyTarget::Clipboard => {
                            self.settings_cfg.clipboard_hotkey = cleared;
                            self.clipboard_hotkey_conflict = false;
                            self.push_settings_action(SettingsAction::SetClipboardHotkey(cleared));
                        }
                    }
                    self.push_settings_action(SettingsAction::SetHotkeyRecording(false));
                    self.render_frame();
                    return;
                }
                if let Some(spec) =
                    HotkeySpec::from_recorded_key(vk.0 as u32, ctrl, alt, shift, win)
                {
                    self.recording_hotkey = None;
                    self.set_keyboard_focus_mode(false);
                    match target {
                        HotkeyTarget::Screenshot => {
                            self.settings_cfg.screenshot_hotkey = spec;
                            self.push_settings_action(SettingsAction::SetScreenshotHotkey(spec));
                        }
                        HotkeyTarget::Clipboard => {
                            self.settings_cfg.clipboard_hotkey = spec;
                            self.push_settings_action(SettingsAction::SetClipboardHotkey(spec));
                        }
                    }
                    self.push_settings_action(SettingsAction::SetHotkeyRecording(false));
                    self.render_frame();
                }
                return;
            }
        }
        if self.kind == FlyoutKind::Network && self.wifi_pwd_target.is_some() {
            match vk {
                VK_ESCAPE => {
                    self.wifi_pwd_target = None;
                    self.wifi_pwd_text.clear();
                    self.wifi_pwd_reveal = false;
                    self.set_keyboard_focus_mode(false);
                    self.reposition_if_size_changed();
                    self.render_frame();
                    return;
                }
                VK_RETURN => {
                    self.submit_wifi_password();
                    return;
                }
                VK_BACK => {
                    self.wifi_pwd_text.pop();
                    self.render_frame();
                    return;
                }
                VK_V => {
                    let ctrl = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
                    if ctrl {
                        if let Some(clip) = win32_util::read_clipboard_text_safe(256) {
                            for ch in clip.chars() {
                                if !ch.is_control() && self.wifi_pwd_text.chars().count() < 63 {
                                    self.wifi_pwd_text.push(ch);
                                }
                            }
                            self.render_frame();
                        }
                        return;
                    }
                }
                _ => return,
            }
        }
        if vk == VK_ESCAPE {
            self.start_close();
        }
    }

    pub(super) fn on_char(&mut self, ch_code: u32) {
        if self.kind != FlyoutKind::Network || self.wifi_pwd_target.is_none() {
            return;
        }
        if let Some(ch) = char::from_u32(ch_code) {
            if !ch.is_control() && self.wifi_pwd_text.chars().count() < 63 {
                self.wifi_pwd_text.push(ch);
                self.render_frame();
            }
        }
    }

    pub(super) fn tray_cell_screen_rect(&self, idx: usize) -> RECT {
        let p = self.panel_rect_dip();
        let start_idx = self.tray_scroll_row.min(self.tray_max_scroll_row()) * self.tray_cols();
        let vis_slot = idx.saturating_sub(start_idx);
        let c = self.tray_cell_rect(p, vis_slot);
        let s = self.dpi / 96.0;
        RECT {
            left: self.win_left_px + (c.left * s).round() as i32,
            top: self.win_top_px + (c.top * s).round() as i32,
            right: self.win_left_px + (c.right * s).round() as i32,
            bottom: self.win_top_px + (c.bottom * s).round() as i32,
        }
    }

    pub(super) fn toggle_tray_pin_at(&mut self, idx: usize) {
        let Some(pin_key) = self.tray_icons.get(idx).map(|it| it.pin_key.clone()) else {
            return;
        };
        if let Some(pos) = self.tray_pinned_keys.iter().position(|k| k == &pin_key) {
            self.tray_pinned_keys.remove(pos);
        } else if self.tray_pinned_keys.len() >= crate::features::dock::config::MAX_PINNED_TRAY_ICONS {
            self.tray_notice = Some((
                "最多置顶 6 个，取消一个后可替换".to_string(),
                Instant::now(),
            ));
            self.render_frame();
            return;
        } else {
            self.tray_pinned_keys.push(pin_key.clone());
        }
        self.push_tray_action(TrayFlyoutAction::TogglePin { pin_key });
        self.render_frame();
    }

    pub(super) fn on_rbutton_down(&mut self, x: f32, y: f32) {
        self.mouse_dip = (x, y);
        if self.kind != FlyoutKind::Tray {
            return;
        }
        let idx = match self.hit_test(x, y) {
            Some(FlyoutHit::TrayIcon(i)) | Some(FlyoutHit::TrayPinBtn(i)) => i,
            _ => return,
        };
        if let Some(item) = self.tray_icons.get(idx).cloned() {
            let anchor = self.tray_cell_screen_rect(idx);
            self.record_tray_interaction(item.target_hwnd);
            self.push_tray_action(TrayFlyoutAction::MouseEvent {
                id: item.id,
                ev: TrayMouseEvent::RightDown,
                anchor,
            });
        }
    }

    pub(super) fn on_rbutton_up(&mut self, x: f32, y: f32) {
        self.mouse_dip = (x, y);
        if self.kind != FlyoutKind::Tray {
            return;
        }
        let idx = match self.hit_test(x, y) {
            Some(FlyoutHit::TrayIcon(i)) | Some(FlyoutHit::TrayPinBtn(i)) => i,
            _ => return,
        };
        if let Some(item) = self.tray_icons.get(idx).cloned() {
            let anchor = self.tray_cell_screen_rect(idx);
            self.record_tray_interaction(item.target_hwnd);
            self.push_tray_action(TrayFlyoutAction::MouseEvent {
                id: item.id,
                ev: TrayMouseEvent::RightUp,
                anchor,
            });
        }
    }

    /// Universal 20ms outside-click dismissal watcher:
    /// - Catches even ultra-fast 30ms clicks (`0x8000` live press OR `0x0001` press-since-last-tick)
    /// - Keeps the Tray Flyout open when left/right-clicking icons INSIDE the Tray Flyout, OR when
    ///   clicking an active context menu (`#32768`) / small tray popup of the just-clicked tray app
    /// - Immediately dismisses on the very first click ANYWHERE ELSE (Desktop, other apps, TopBar, etc.),
    ///   even when an Admin window or prior tray menu prevented a second `WM_ACTIVATE(WA_INACTIVE)`!
    pub(super) fn tick_outside_click_watch(&mut self) {
        if self.vis == FlyoutVis::Hidden {
            unsafe {
                let _ = KillTimer(self.hwnd, FLYOUT_MENU_WATCH_TIMER);
            }
            return;
        }
        unsafe {
            // Dismiss cleanly on Esc even when flyout is non-activating (unless typing Wi-Fi password or recording hotkey)
            if self.wifi_pwd_target.is_none()
                && self.recording_hotkey.is_none()
                && self.click_watch_armed
            {
                let esc = GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16;
                if (esc & 0x0001) != 0 {
                    self.start_close();
                    return;
                }
            }
            let l_state = GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16;
            let r_state = GetAsyncKeyState(VK_RBUTTON.0 as i32) as u16;
            let down_now = (l_state & 0x8000) != 0 || (r_state & 0x8000) != 0;
            let tapped = (l_state & 0x0001) != 0 || (r_state & 0x0001) != 0;

            if !self.click_watch_armed {
                if !down_now && self.opened_at.elapsed() >= Duration::from_millis(80) {
                    self.click_watch_armed = true;
                    self.prev_mouse_down = false;
                }
                return;
            }

            let new_click = (down_now && !self.prev_mouse_down) || (!down_now && tapped);
            self.prev_mouse_down = down_now;
            if !new_click
                || self.dragging_volume
                || self.dragging_brightness.is_some()
                || self.dragging_icon_size
            {
                return;
            }

            let mut pt = POINT::default();
            if GetCursorPos(&mut pt).is_err() {
                return;
            }
            let s = self.dpi / 96.0;
            let left = self.win_left_px + (PAD_SHADOW_DIP * s) as i32;
            let top = self.win_top_px + (PAD_SHADOW_DIP * s) as i32;
            let right = left + (self.panel_w_dip * s) as i32;
            let bottom = top + (self.panel_h_dip * s) as i32;
            let inside_flyout = pt.x >= left && pt.x <= right && pt.y >= top && pt.y <= bottom;
            if inside_flyout {
                return;
            }

            // Clicking outside our flyout: for Tray, allow clicks landing directly inside an active
            // tray context menu (`#32768`) or small tray popup owned by the app we just interacted with;
            // ANY click anywhere else immediately closes the Tray Flyout!
            if self.kind == FlyoutKind::Tray {
                let recent_tray_interact = self
                    .tray_rclick_at
                    .map(|t| t.elapsed() < Duration::from_secs(12))
                    .unwrap_or(false);
                if recent_tray_interact {
                    let clicked = WindowFromPoint(pt);
                    if !clicked.is_invalid() && clicked != self.hwnd {
                        let root = GetAncestor(clicked, GA_ROOT);
                        let target = if !root.is_invalid() { root } else { clicked };
                        let mut cls_buf = [0u16; 64];
                        let cls_len = GetClassNameW(target, &mut cls_buf) as usize;
                        let cls = String::from_utf16_lossy(&cls_buf[..cls_len]);
                        if cls == "#32768" {
                            return;
                        }
                        if let Some(tpid) = self.tray_target_pid {
                            let mut cpid = 0u32;
                            GetWindowThreadProcessId(target, Some(&mut cpid));
                            if cpid == tpid {
                                let mut rc = RECT::default();
                                if GetWindowRect(target, &mut rc).is_ok() {
                                    let w = rc.right - rc.left;
                                    let h = rc.bottom - rc.top;
                                    let max_w = (520.0 * s) as i32;
                                    let max_h = (580.0 * s) as i32;
                                    if w > 0 && h > 0 && w <= max_w && h <= max_h {
                                        return;
                                    }
                                }
                            }
                        }
                    }
                }
            }

            self.start_close();
        }
    }

    pub(super) fn on_mbutton_up(&mut self, x: f32, y: f32) {
        self.mouse_dip = (x, y);
        if self.kind != FlyoutKind::Tray {
            return;
        }
        if let Some(FlyoutHit::TrayIcon(i)) | Some(FlyoutHit::TrayPinBtn(i)) = self.hit_test(x, y) {
            self.toggle_tray_pin_at(i);
        }
    }

    pub(super) fn dip_from_lparam(&self, lparam: LPARAM) -> (f32, f32) {
        let px = (lparam.0 & 0xFFFF) as i16 as f32;
        let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
        let scale = 96.0 / self.dpi;
        (px * scale, py * scale)
    }
    pub(super) fn tick_periodic(&mut self) {
        if self.vis != FlyoutVis::Open {
            return;
        }
        match self.kind {
            FlyoutKind::Clock => {
                let next = system_status::query_system_status();
                let changed = next.time_sec_str != self.status.time_sec_str
                    || next.date_full_str != self.status.date_full_str;
                self.status = next;
                if changed {
                    self.render_frame();
                }
            }
            FlyoutKind::Battery => {
                let next = system_status::query_system_status();
                let mut changed = next.battery_percent != self.status.battery_percent
                    || next.charging != self.status.charging
                    || next.plugged_in != self.status.plugged_in
                    || next.remaining_secs != self.status.remaining_secs
                    || next.battery_saver != self.status.battery_saver;
                self.status = next;
                if let Some((_, t)) = self.power_confirm {
                    if t.elapsed().as_millis() >= 3500 {
                        self.power_confirm = None;
                        changed = true;
                    }
                }
                self.spawn_power_plans_refresh();
                if changed {
                    self.render_frame();
                }
            }
            FlyoutKind::Volume => {
                let next = system_status::query_system_status();
                let changed = next.volume_percent != self.status.volume_percent
                    || next.muted != self.status.muted;
                self.status = next;
                if changed {
                    self.start_anim_timer();
                    self.request_render();
                }
            }
            FlyoutKind::Media => {
                media_control::request_async_refresh(self.dock_hwnd);
            }
            FlyoutKind::Tray => {
                if let Some((_, since)) = self.tray_notice {
                    if since.elapsed().as_secs() >= 6 {
                        self.tray_notice = None;
                        self.render_frame();
                    }
                }
            }
            FlyoutKind::Bluetooth
            | FlyoutKind::Network
            | FlyoutKind::Brightness
            | FlyoutKind::Settings => {}
        }
    }
}
