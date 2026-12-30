use super::*;

impl StatusFlyoutInner {
    // ==================== PREFERENCES / SETTINGS PANEL ====================

    pub(super) fn settings_version_badge_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        rect(p.right - 84.0, p.top + 13.0, p.right - 16.0, p.top + 35.0)
    }

    pub(super) fn settings_tab_bar_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        rect(p.left + 16.0, p.top + 42.0, p.right - 16.0, p.top + 72.0)
    }

    pub(super) fn settings_tab_rects(&self, p: D2D_RECT_F) -> [(D2D_RECT_F, SettingsTab); 4] {
        let bar = self.settings_tab_bar_rect(p);
        let pad = 2.5;
        let gap = 2.0;
        let w = (bar.right - bar.left - pad * 2.0 - gap * 3.0) / 4.0;
        std::array::from_fn(|i| {
            let x0 = bar.left + pad + i as f32 * (w + gap);
            (
                rect(x0, bar.top + pad, x0 + w, bar.bottom - pad),
                SettingsTab::ALL[i],
            )
        })
    }

    pub(super) fn settings_appearance_card_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        rect(p.left + 16.0, p.top + 108.0, p.right - 16.0, p.top + 242.0)
    }

    pub(super) fn settings_theme_rects(&self, p: D2D_RECT_F) -> [(D2D_RECT_F, ThemeMode, &'static str); 3] {
        let card = self.settings_appearance_card_rect(p);
        let seg_r = rect(card.left + 74.0, card.top + 8.0, card.right - 10.0, card.top + 34.0);
        let w = (seg_r.right - seg_r.left - 8.0) / 3.0;
        [
            (
                rect(seg_r.left + 2.0, seg_r.top + 2.0, seg_r.left + 2.0 + w, seg_r.bottom - 2.0),
                ThemeMode::Auto,
                "自动自适应",
            ),
            (
                rect(seg_r.left + 4.0 + w, seg_r.top + 2.0, seg_r.left + 4.0 + w * 2.0, seg_r.bottom - 2.0),
                ThemeMode::Dark,
                "深色玻璃",
            ),
            (
                rect(seg_r.left + 6.0 + w * 2.0, seg_r.top + 2.0, seg_r.right - 2.0, seg_r.bottom - 2.0),
                ThemeMode::Light,
                "浅色珠光",
            ),
        ]
    }

    pub(super) fn settings_dock_theme_rects(&self, p: D2D_RECT_F) -> [(D2D_RECT_F, DockThemeMode, &'static str); 3] {
        let card = self.settings_appearance_card_rect(p);
        let seg_r = rect(card.left + 74.0, card.top + 40.0, card.right - 10.0, card.top + 66.0);
        let w = (seg_r.right - seg_r.left - 8.0) / 3.0;
        [
            (
                rect(seg_r.left + 2.0, seg_r.top + 2.0, seg_r.left + 2.0 + w, seg_r.bottom - 2.0),
                DockThemeMode::Auto,
                "跟随外观",
            ),
            (
                rect(seg_r.left + 4.0 + w, seg_r.top + 2.0, seg_r.left + 4.0 + w * 2.0, seg_r.bottom - 2.0),
                DockThemeMode::Light,
                "晶透原色",
            ),
            (
                rect(seg_r.left + 6.0 + w * 2.0, seg_r.top + 2.0, seg_r.right - 2.0, seg_r.bottom - 2.0),
                DockThemeMode::Dark,
                "暗色玻璃",
            ),
        ]
    }

    pub(super) fn settings_icon_slider_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        let card = self.settings_appearance_card_rect(p);
        rect(card.left + 10.0, card.top + 104.0, card.right - 10.0, card.top + 122.0)
    }

    pub(super) fn settings_dock_card_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        rect(p.left + 16.0, p.top + 268.0, p.right - 16.0, p.top + 408.0)
    }

    pub(super) fn settings_taskbar_clone_rects(&self, p: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F, Option<D2D_RECT_F>) {
        let card = rect(p.left + 16.0, p.top + 434.0, p.right - 16.0, p.top + 474.0);
        if DockConfig::has_pre_clone_backup() {
            let clone_btn = rect(card.right - 78.0, card.top + 6.0, card.right - 8.0, card.bottom - 6.0);
            let restore_btn = rect(clone_btn.left - 68.0, card.top + 6.0, clone_btn.left - 6.0, card.bottom - 6.0);
            (card, clone_btn, Some(restore_btn))
        } else {
            let clone_btn = rect(card.right - 88.0, card.top + 6.0, card.right - 8.0, card.bottom - 6.0);
            (card, clone_btn, None)
        }
    }

    pub(super) fn settings_topbar_card_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        rect(p.left + 16.0, p.top + 108.0, p.right - 16.0, p.top + 198.0)
    }

    pub(super) fn settings_multimon_card_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        rect(p.left + 16.0, p.top + 228.0, p.right - 16.0, p.top + 288.0)
    }

    pub(super) fn settings_hot_corner_card_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        rect(p.left + 16.0, p.top + 318.0, p.right - 16.0, p.top + 402.0)
    }

    pub(super) fn settings_hot_corner_rects(&self, p: D2D_RECT_F) -> [(D2D_RECT_F, u8, &'static str, &'static str, bool); 4] {
        let hc = &self.settings_cfg.hot_corners;
        let card = self.settings_hot_corner_card_rect(p);
        let pad = 10.0;
        let gap = 8.0;
        let cw = (card.right - card.left - pad * 2.0 - gap) * 0.5;
        let x0 = card.left + pad;
        let x1 = x0 + cw + gap;
        let y0 = card.top + 10.0;
        let y1 = y0 + 36.0;
        [
            (rect(x0, y0, x0 + cw, y0 + 28.0), 0, "左上", hc.top_left.label(), hc.top_left != crate::features::dock::config::HotCornerAction::Off),
            (rect(x1, y0, x1 + cw, y0 + 28.0), 1, "右上", hc.top_right.label(), hc.top_right != crate::features::dock::config::HotCornerAction::Off),
            (rect(x0, y1, x0 + cw, y1 + 28.0), 2, "左下", hc.bottom_left.label(), hc.bottom_left != crate::features::dock::config::HotCornerAction::Off),
            (rect(x1, y1, x1 + cw, y1 + 28.0), 3, "右下", hc.bottom_right.label(), hc.bottom_right != crate::features::dock::config::HotCornerAction::Off),
        ]
    }

    pub(super) fn settings_quick_toggle_card_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        rect(p.left + 16.0, p.top + 108.0, p.right - 16.0, p.top + 198.0)
    }

    pub(super) fn settings_hotkey_card_rects(
        &self,
        p: D2D_RECT_F,
    ) -> (
        D2D_RECT_F,
        D2D_RECT_F,
        D2D_RECT_F,
        D2D_RECT_F,
        D2D_RECT_F,
        D2D_RECT_F,
        D2D_RECT_F,
    ) {
        let card = rect(p.left + 16.0, p.top + 228.0, p.right - 16.0, p.top + 368.0);
        let row1_y = card.top + 8.0;
        let row2_y = card.top + 42.0;
        let row3_y = card.top + 76.0;
        let btn_h = 28.0;
        let act_w = 54.0;
        let rec_w = 158.0;
        let ss_act = rect(card.right - act_w - 8.0, row1_y, card.right - 8.0, row1_y + btn_h);
        let ss_rec = rect(ss_act.left - rec_w - 6.0, row1_y, ss_act.left - 6.0, row1_y + btn_h);
        let cb_act = rect(card.right - act_w - 8.0, row2_y, card.right - 8.0, row2_y + btn_h);
        let cb_rec = rect(cb_act.left - rec_w - 6.0, row2_y, cb_act.left - 6.0, row2_y + btn_h);
        let ret_note = rect(card.right - act_w - 8.0, row3_y, card.right - 8.0, row3_y + btn_h);
        let ret_btn = rect(ret_note.left - rec_w - 6.0, row3_y, ret_note.left - 6.0, row3_y + btn_h);
        (card, ss_rec, ss_act, cb_rec, cb_act, ret_btn, ret_note)
    }

    pub(super) fn settings_update_card_rects(&self, p: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F, D2D_RECT_F) {
        let card = rect(p.left + 16.0, p.top + 106.0, p.right - 16.0, p.top + 188.0);
        let toggle_row = rect(card.left, card.top, card.right, card.top + 30.0);
        let btn = rect(card.right - 92.0, card.top + 40.0, card.right - 10.0, card.top + 68.0);
        (card, toggle_row, btn)
    }

    pub(super) fn settings_power_logs_rects(&self, p: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F, D2D_RECT_F) {
        let card = rect(p.left + 16.0, p.top + 212.0, p.right - 16.0, p.top + 294.0);
        let pwr_row = rect(card.left, card.top, card.right, card.top + 30.0);
        let logs_btn = rect(card.right - 92.0, card.top + 42.0, card.right - 10.0, card.top + 70.0);
        (card, pwr_row, logs_btn)
    }

    pub(super) fn settings_game_card_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        let count = self.settings_cfg.game_fullscreen_blacklist.len();
        let h = if count == 0 {
            54.0
        } else {
            28.0 + count.div_ceil(2) as f32 * 26.0 + 6.0
        };
        rect(p.left + 16.0, p.top + 318.0, p.right - 16.0, p.top + 318.0 + h)
    }

    pub(super) fn settings_game_chip_rects(&self, p: D2D_RECT_F) -> Vec<(D2D_RECT_F, usize)> {
        let count = self.settings_cfg.game_fullscreen_blacklist.len();
        if count == 0 {
            return Vec::new();
        }
        let card = self.settings_game_card_rect(p);
        let pad = 10.0;
        let gap = 8.0;
        let cw = (card.right - card.left - pad * 2.0 - gap) * 0.5;
        let chip_top = card.top + 26.0;
        (0..count)
            .map(|i| {
                let col = (i % 2) as f32;
                let row = (i / 2) as f32;
                let x0 = card.left + pad + col * (cw + gap);
                let y0 = chip_top + row * 26.0;
                (rect(x0, y0, x0 + cw, y0 + 22.0), i)
            })
            .collect()
    }

    pub(super) fn settings_toggle_value(&self, id: SettingsToggleId) -> bool {
        let c = &self.settings_cfg;
        match id {
            SettingsToggleId::TopBarEnabled => c.top_bar_enabled,
            SettingsToggleId::MultiMonitorTopBar => c.multi_monitor_top_bar,
            SettingsToggleId::TopBarAutoHideFullscreen => c.top_bar_auto_hide_in_fullscreen,
            SettingsToggleId::TopBarPerfMonitor => c.top_bar_show_perf_monitor,
            SettingsToggleId::DockAutoHide => c.auto_hide,
            SettingsToggleId::DockFollowCursorMonitor => c.dock_follow_cursor_monitor,
            SettingsToggleId::DockAlwaysOnDesktop => c.dock_always_on_desktop,
            SettingsToggleId::BatterySaverFps => c.battery_saver_dock_fps,
            SettingsToggleId::WinKeyLaunchpad => c.win_key_launchpad,
            SettingsToggleId::HideNativeTaskbar => c.hide_native_taskbar,
            SettingsToggleId::ShowDockFinder => c.show_dock_finder,
            SettingsToggleId::ShowDockTrash => c.show_dock_trash,
            SettingsToggleId::SpotlightHotkey => c.spotlight_hotkey_enabled,
            SettingsToggleId::ClipboardEnabled => c.clipboard_enabled,
            SettingsToggleId::AutoUpdate => c.auto_update_enabled,
        }
    }

    pub(super) fn settings_card_toggle_rows(
        &self,
        card: D2D_RECT_F,
        row_h: f32,
        items: &[(SettingsToggleId, &'static str)],
    ) -> Vec<(D2D_RECT_F, SettingsToggleId, &'static str)> {
        items
            .iter()
            .enumerate()
            .map(|(idx, &(id, label))| {
                let y0 = card.top + idx as f32 * row_h;
                (rect(card.left, y0, card.right, y0 + row_h), id, label)
            })
            .collect()
    }

    pub(super) fn draw_settings_section_title(&self, p: D2D_RECT_F, y: f32, title: &str, alpha: f32) {
        self.renderer.draw_text(
            title,
            &self.renderer.fmt_small,
            rect(p.left + 20.0, y, p.right - 20.0, y + 16.0),
            self.ink(0.56 * alpha),
        );
    }

    pub(super) fn draw_settings_card(&self, r: D2D_RECT_F, alpha: f32) {
        self.renderer
            .fill_rr(r, 10.0, self.surface(0.068, 0.048, alpha));
        self.renderer
            .stroke_rr(r, 10.0, 1.0, self.surface(0.115, 0.095, alpha));
    }

    pub(super) fn draw_settings_toggle_row(
        &self,
        rr: D2D_RECT_F,
        label: &str,
        id: SettingsToggleId,
        show_divider: bool,
        alpha: f32,
    ) {
        let hov = self.hovered == Some(FlyoutHit::SettingsToggle(id));
        if hov {
            self.renderer.fill_rr(
                rect(rr.left + 3.0, rr.top + 2.0, rr.right - 3.0, rr.bottom - 2.0),
                7.0,
                self.surface(0.09, 0.065, alpha),
            );
        }
        self.renderer.draw_text(
            label,
            &self.renderer.fmt_body,
            rect(rr.left + 12.0, rr.top, rr.right - 56.0, rr.bottom),
            self.ink(0.90 * alpha),
        );
        let sw_h = 17.0;
        let sw_y = (rr.top + rr.bottom - sw_h) * 0.5;
        let sw = rect(rr.right - 46.0, sw_y, rr.right - 12.0, sw_y + sw_h);
        let on = self.settings_toggle_value(id);
        self.draw_toggle_pill(sw, if on { 1.0 } else { 0.0 }, hov, alpha);
        if show_divider {
            self.renderer.draw_line(
                rr.left + 12.0,
                rr.bottom,
                rr.right - 12.0,
                rr.bottom,
                1.0,
                self.surface(0.075, 0.075, alpha),
            );
        }
    }

    pub(super) fn draw_settings_panel(&self, p_orig: D2D_RECT_F, alpha: f32) {
        let pal = self.pal();
        let has_update_badge = matches!(
            self.update_snap.phase,
            UpdatePhase::Available { .. } | UpdatePhase::ReadyToInstall { .. }
        );
        let update_ready = matches!(self.update_snap.phase, UpdatePhase::ReadyToInstall { .. });

        // ==================== STICKY HEADER (NEVER SCROLLS) ====================
        self.renderer.draw_text(
            "DeskPad 偏好设置",
            &self.renderer.fmt_title,
            rect(p_orig.left + 18.0, p_orig.top + 12.0, p_orig.right - 94.0, p_orig.top + 36.0),
            self.ink(0.96 * alpha),
        );

        let ver_r = self.settings_version_badge_rect(p_orig);
        let ver_hov = self.hovered == Some(FlyoutHit::SettingsVersionBadge);
        self.renderer.fill_rr(
            ver_r,
            11.0,
            if has_update_badge {
                rgba(pal.accent.r, pal.accent.g, pal.accent.b, (if ver_hov { 0.28 } else { 0.18 }) * alpha)
            } else {
                self.surface(if ver_hov { 0.15 } else { 0.085 }, if ver_hov { 0.11 } else { 0.065 }, alpha)
            },
        );
        if has_update_badge {
            let dot_col = if update_ready {
                rgba(pal.green.r, pal.green.g, pal.green.b, 0.98 * alpha)
            } else {
                rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.98 * alpha)
            };
            self.renderer
                .fill_circle(ver_r.left + 9.5, (ver_r.top + ver_r.bottom) * 0.5, 3.0, dot_col);
        }
        self.renderer.draw_text(
            &format!("v{}", crate::features::updater::CURRENT_VERSION),
            &self.renderer.fmt_small_center,
            if has_update_badge {
                rect(ver_r.left + 8.0, ver_r.top, ver_r.right - 2.0, ver_r.bottom)
            } else {
                ver_r
            },
            self.accent_col(0.94 * alpha),
        );

        // 4-Tab Segmented Navigation Pill Bar
        let tab_bar = self.settings_tab_bar_rect(p_orig);
        self.renderer
            .fill_rr(tab_bar, 9.5, self.surface(0.08, 0.06, alpha));
        self.renderer
            .stroke_rr(tab_bar, 9.5, 1.0, self.surface(0.10, 0.08, alpha));
        for (tr, tab) in self.settings_tab_rects(p_orig) {
            let active = self.settings_tab == tab;
            let hov = self.hovered == Some(FlyoutHit::SettingsTab(tab));
            if active {
                let active_fill = if self.is_light {
                    rgba(1.0, 1.0, 1.0, 0.90 * alpha)
                } else {
                    rgba(1.0, 1.0, 1.0, 0.17 * alpha)
                };
                let active_stroke = if self.is_light {
                    rgba(0.0, 0.0, 0.0, 0.09 * alpha)
                } else {
                    rgba(1.0, 1.0, 1.0, 0.22 * alpha)
                };
                self.renderer.fill_rr(tr, 7.2, active_fill);
                self.renderer.stroke_rr(tr, 7.2, 1.0, active_stroke);
                let cx = (tr.left + tr.right) * 0.5;
                self.renderer.fill_rr(
                    rect(cx - 10.0, tr.bottom - 2.8, cx + 10.0, tr.bottom - 0.6),
                    1.1,
                    rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.94 * alpha),
                );
            } else if hov {
                self.renderer
                    .fill_rr(tr, 7.2, self.surface(0.11, 0.075, alpha));
            }
            self.renderer.draw_text(
                tab.label(),
                &self.renderer.fmt_small_center,
                rect(tr.left, tr.top, tr.right, tr.bottom - if active { 1.5 } else { 0.0 }),
                if active {
                    self.ink(0.98 * alpha)
                } else {
                    self.ink(0.74 * alpha)
                },
            );
            if tab == SettingsTab::System && has_update_badge {
                let dot_col = if update_ready {
                    rgba(pal.green.r, pal.green.g, pal.green.b, 0.98 * alpha)
                } else {
                    rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.98 * alpha)
                };
                self.renderer
                    .fill_circle(tr.right - 8.5, tr.top + 7.5, 2.8, dot_col);
            }
        }

        // Subtle divider below sticky header
        self.renderer.draw_line(
            p_orig.left + 16.0,
            p_orig.top + 81.0,
            p_orig.right - 16.0,
            p_orig.top + 81.0,
            1.0,
            self.surface(0.11, 0.11, alpha),
        );

        // ==================== TAB BODY VIEWPORT ====================
        let max_scroll = self.settings_max_scroll();
        let scroll = self.settings_scroll_y.clamp(0.0, max_scroll);
        let body_clip = rect(
            p_orig.left,
            p_orig.top + SETTINGS_HEADER_H_DIP,
            p_orig.right,
            p_orig.bottom - 4.0,
        );
        self.renderer.push_clip(body_clip);
        let p = rect(p_orig.left, p_orig.top - scroll, p_orig.right, p_orig.bottom - scroll);

        match self.settings_tab {
            SettingsTab::AppearanceDock => self.draw_settings_tab_appearance_dock(p, alpha),
            SettingsTab::TopBarScreen => self.draw_settings_tab_topbar_screen(p, alpha),
            SettingsTab::Shortcuts => self.draw_settings_tab_shortcuts(p, alpha),
            SettingsTab::System => self.draw_settings_tab_system(p, alpha),
        }

        self.renderer.pop_clip();

        // Compact scrollbar inside body viewport ONLY when monitor height is tiny or content overflows
        if max_scroll > 1.0 {
            let track_top = body_clip.top + 4.0;
            let track_h = (body_clip.bottom - body_clip.top - 8.0).max(24.0);
            let viewport_h = (self.panel_h_dip - SETTINGS_HEADER_H_DIP).max(1.0);
            let content_h = (self.settings_full_height_dip() - SETTINGS_HEADER_H_DIP).max(1.0);
            let thumb_h = (track_h * (viewport_h / content_h)).clamp(24.0, track_h);
            let thumb_y = track_top + (track_h - thumb_h) * (scroll / max_scroll);
            self.renderer.fill_rr(
                rect(
                    p_orig.right - 6.0,
                    thumb_y,
                    p_orig.right - 2.5,
                    thumb_y + thumb_h,
                ),
                1.75,
                self.ink(0.32 * alpha),
            );
        }
    }

    pub(super) fn draw_settings_tab_appearance_dock(&self, p: D2D_RECT_F, alpha: f32) {
        let pal = self.pal();

        // Card 1: Global Theme + Dock Theme + Dock Icon Size
        self.draw_settings_section_title(p, p.top + 90.0, "外观与软件坞主题", alpha);
        let app_card = self.settings_appearance_card_rect(p);
        self.draw_settings_card(app_card, alpha);

        self.renderer.draw_text(
            "全局外观",
            &self.renderer.fmt_small,
            rect(app_card.left + 12.0, app_card.top + 8.0, app_card.left + 70.0, app_card.top + 34.0),
            self.ink(0.76 * alpha),
        );
        let seg_bg = rect(
            app_card.left + 74.0,
            app_card.top + 8.0,
            app_card.right - 10.0,
            app_card.top + 34.0,
        );
        self.renderer
            .fill_rr(seg_bg, 8.0, self.surface(0.08, 0.065, alpha));
        for (sr, mode, lbl) in self.settings_theme_rects(p) {
            let active = self.settings_cfg.theme_mode == mode;
            let hov = self.hovered == Some(FlyoutHit::SettingsTheme(mode));
            if active {
                self.renderer.fill_rr(
                    sr,
                    6.4,
                    rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.90 * alpha),
                );
            } else if hov {
                self.renderer
                    .fill_rr(sr, 6.4, self.surface(0.12, 0.08, alpha));
            }
            self.renderer.draw_text(
                lbl,
                &self.renderer.fmt_small_center,
                sr,
                if active {
                    rgba(1.0, 1.0, 1.0, 0.98 * alpha)
                } else {
                    self.ink(0.84 * alpha)
                },
            );
        }

        self.renderer.draw_text(
            "软件坞",
            &self.renderer.fmt_small,
            rect(app_card.left + 12.0, app_card.top + 40.0, app_card.left + 70.0, app_card.top + 66.0),
            self.ink(0.76 * alpha),
        );
        let dock_seg_bg = rect(
            app_card.left + 74.0,
            app_card.top + 40.0,
            app_card.right - 10.0,
            app_card.top + 66.0,
        );
        self.renderer
            .fill_rr(dock_seg_bg, 8.0, self.surface(0.08, 0.065, alpha));
        for (sr, mode, lbl) in self.settings_dock_theme_rects(p) {
            let active = self.settings_cfg.dock_theme_mode == mode;
            let hov = self.hovered == Some(FlyoutHit::SettingsDockTheme(mode));
            if active {
                self.renderer.fill_rr(
                    sr,
                    6.4,
                    rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.90 * alpha),
                );
            } else if hov {
                self.renderer
                    .fill_rr(sr, 6.4, self.surface(0.12, 0.08, alpha));
            }
            self.renderer.draw_text(
                lbl,
                &self.renderer.fmt_small_center,
                sr,
                if active {
                    rgba(1.0, 1.0, 1.0, 0.98 * alpha)
                } else {
                    self.ink(0.84 * alpha)
                },
            );
        }

        self.renderer.draw_line(
            app_card.left + 12.0,
            app_card.top + 75.0,
            app_card.right - 12.0,
            app_card.top + 75.0,
            1.0,
            self.surface(0.08, 0.08, alpha),
        );

        let sz = self.settings_cfg.dock_icon_size_dip.clamp(30.0, 50.0);
        self.renderer.draw_text(
            "底部软件坞图标大小",
            &self.renderer.fmt_small,
            rect(app_card.left + 12.0, app_card.top + 82.0, app_card.right - 72.0, app_card.top + 98.0),
            self.ink(0.76 * alpha),
        );
        self.renderer.draw_text(
            &format!("{} px", sz.round() as i32),
            &self.renderer.fmt_body_right,
            rect(app_card.right - 72.0, app_card.top + 80.0, app_card.right - 12.0, app_card.top + 98.0),
            self.accent_col(0.95 * alpha),
        );
        self.draw_glass_slider(self.settings_icon_slider_rect(p), (sz - 30.0) / 20.0, alpha);

        // Card 2: Dock Behavior & Built-in Slots (5 rows)
        self.draw_settings_section_title(p, p.top + 250.0, "底部软件坞", alpha);
        let dock_card = self.settings_dock_card_rect(p);
        self.draw_settings_card(dock_card, alpha);
        let rows = self.settings_card_toggle_rows(dock_card, 28.0, SETTINGS_DOCK_TOGGLES);
        let last = rows.len().saturating_sub(1);
        for (idx, (rr, id, label)) in rows.into_iter().enumerate() {
            self.draw_settings_toggle_row(rr, label, id, idx < last, alpha);
        }

        // Card 3: Independent Dock Pin Backup & Windows Taskbar Clone
        self.draw_settings_section_title(p, p.top + 416.0, "任务栏导入与备份", alpha);
        let (pin_card, clone_btn, restore_btn) = self.settings_taskbar_clone_rects(p);
        self.draw_settings_card(pin_card, alpha);
        let text_right = restore_btn
            .map(|r| r.left - 8.0)
            .unwrap_or(clone_btn.left - 8.0);
        let (pin_txt, pin_col) = match &self.pin_clone_notice {
            Some((msg, true)) => (
                msg.as_str(),
                rgba(pal.danger.r, pal.danger.g, pal.danger.b, 0.92 * alpha),
            ),
            Some((msg, false)) => (msg.as_str(), self.accent_col(0.96 * alpha)),
            None => ("独立备份 · 增量导入且保留已有图标", self.ink(0.74 * alpha)),
        };
        self.renderer.draw_text(
            pin_txt,
            &self.renderer.fmt_small,
            rect(pin_card.left + 12.0, pin_card.top + 2.0, text_right, pin_card.bottom - 2.0),
            pin_col,
        );
        if let Some(rb) = restore_btn {
            let r_hov = self.hovered == Some(FlyoutHit::SettingsRestorePinBackup);
            self.renderer.fill_rr(
                rb,
                7.0,
                self.surface(
                    if r_hov { 0.18 } else { 0.10 },
                    if r_hov { 0.13 } else { 0.07 },
                    alpha,
                ),
            );
            self.renderer.draw_text(
                "还原备份",
                &self.renderer.fmt_small_center,
                rb,
                self.ink(0.88 * alpha),
            );
        }
        let c_hov = self.hovered == Some(FlyoutHit::SettingsCloneTaskbar);
        self.renderer.fill_rr(
            clone_btn,
            7.0,
            self.surface(
                if c_hov { 0.18 } else { 0.10 },
                if c_hov { 0.13 } else { 0.07 },
                alpha,
            ),
        );
        self.renderer.draw_text(
            "克隆任务栏",
            &self.renderer.fmt_small_center,
            clone_btn,
            self.ink(0.92 * alpha),
        );
    }

    pub(super) fn draw_settings_tab_topbar_screen(&self, p: D2D_RECT_F, alpha: f32) {
        let pal = self.pal();

        // Card 1: Top Menu Bar (3 rows)
        self.draw_settings_section_title(p, p.top + 90.0, "顶部 macOS 状态横条", alpha);
        let tb_card = self.settings_topbar_card_rect(p);
        self.draw_settings_card(tb_card, alpha);
        let tb_rows = self.settings_card_toggle_rows(tb_card, 30.0, SETTINGS_TOPBAR_TOGGLES);
        let tb_last = tb_rows.len().saturating_sub(1);
        for (idx, (rr, id, label)) in tb_rows.into_iter().enumerate() {
            self.draw_settings_toggle_row(rr, label, id, idx < tb_last, alpha);
        }

        // Card 2: Multi-Monitor Coordination (2 rows)
        self.draw_settings_section_title(p, p.top + 210.0, "多显示器协同", alpha);
        let mm_card = self.settings_multimon_card_rect(p);
        self.draw_settings_card(mm_card, alpha);
        let mm_rows = self.settings_card_toggle_rows(mm_card, 30.0, SETTINGS_MULTIMON_TOGGLES);
        let mm_last = mm_rows.len().saturating_sub(1);
        for (idx, (rr, id, label)) in mm_rows.into_iter().enumerate() {
            self.draw_settings_toggle_row(rr, label, id, idx < mm_last, alpha);
        }

        // Card 3: Hot Corners 2x2 Grid
        self.draw_settings_section_title(
            p,
            p.top + 300.0,
            "屏幕触发角（点击切换 · 全屏游戏自动静音）",
            alpha,
        );
        let hc_card = self.settings_hot_corner_card_rect(p);
        self.draw_settings_card(hc_card, alpha);
        for (cr, corner_id, pos_lbl, act_lbl, active) in self.settings_hot_corner_rects(p) {
            let hov = self.hovered == Some(FlyoutHit::SettingsHotCorner(corner_id));
            if active {
                self.renderer.fill_rr(
                    cr,
                    7.5,
                    rgba(
                        pal.row_active_bg.r,
                        pal.row_active_bg.g,
                        pal.row_active_bg.b,
                        (pal.row_active_bg.a + if hov { 0.08 } else { 0.0 }) * alpha,
                    ),
                );
                self.renderer.stroke_rr(
                    cr,
                    7.5,
                    1.0,
                    rgba(
                        pal.row_active_border.r,
                        pal.row_active_border.g,
                        pal.row_active_border.b,
                        pal.row_active_border.a * alpha,
                    ),
                );
            } else {
                self.renderer.fill_rr(
                    cr,
                    7.5,
                    self.surface(
                        if hov { 0.15 } else { 0.085 },
                        if hov { 0.11 } else { 0.065 },
                        alpha,
                    ),
                );
            }
            self.renderer.draw_text(
                &format!("{}：{}", pos_lbl, act_lbl),
                &self.renderer.fmt_small_center,
                cr,
                if active {
                    self.accent_col(0.98 * alpha)
                } else {
                    self.ink(0.80 * alpha)
                },
            );
        }
    }

    pub(super) fn draw_settings_tab_shortcuts(&self, p: D2D_RECT_F, alpha: f32) {
        let pal = self.pal();

        // Card 1: Launchpad, Spotlight & Clipboard toggles (3 rows)
        self.draw_settings_section_title(p, p.top + 90.0, "快速唤起与剪贴板", alpha);
        let qt_card = self.settings_quick_toggle_card_rect(p);
        self.draw_settings_card(qt_card, alpha);
        let qt_rows = self.settings_card_toggle_rows(qt_card, 30.0, SETTINGS_SHORTCUT_TOGGLES);
        let qt_last = qt_rows.len().saturating_sub(1);
        for (idx, (rr, id, label)) in qt_rows.into_iter().enumerate() {
            self.draw_settings_toggle_row(rr, label, id, idx < qt_last, alpha);
        }

        // Card 2: Customizable Hotkey Recorders + Clipboard Retention
        self.draw_settings_section_title(p, p.top + 210.0, "自定义快捷键与保存周期", alpha);
        let (hk_card, ss_rec, ss_act, cb_rec, cb_act, ret_btn, ret_note) =
            self.settings_hotkey_card_rects(p);
        self.draw_settings_card(hk_card, alpha);

        let rows = [
            (
                HotkeyTarget::Screenshot,
                "截图快捷键",
                self.settings_cfg.screenshot_hotkey,
                self.screenshot_hotkey_conflict,
                ss_rec,
                ss_act,
                FlyoutHit::SettingsQuickScreenshot,
                "截图",
            ),
            (
                HotkeyTarget::Clipboard,
                "剪贴板快捷键",
                self.settings_cfg.clipboard_hotkey,
                self.clipboard_hotkey_conflict,
                cb_rec,
                cb_act,
                FlyoutHit::SettingsQuickClipboard,
                "打开",
            ),
        ];
        for (target, title, spec, conflict, rec_r, act_r, act_hit, act_lbl) in rows {
            self.renderer.draw_text(
                title,
                &self.renderer.fmt_body,
                rect(hk_card.left + 12.0, rec_r.top, rec_r.left - 6.0, rec_r.bottom),
                self.ink(0.88 * alpha),
            );
            let is_rec = self.recording_hotkey == Some(target);
            let rec_hov = self.hovered == Some(FlyoutHit::SettingsRecordHotkey(target));
            let rec_txt = if is_rec {
                "请按键 (退格清除)".to_string()
            } else if conflict && spec.is_valid() {
                format!("{} (被占用)", spec.display_label())
            } else {
                spec.display_label()
            };
            let (r_bg, r_bd, r_col) = if is_rec {
                (
                    rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.28 * alpha),
                    rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.90 * alpha),
                    self.accent_col(0.99 * alpha),
                )
            } else if conflict && spec.is_valid() {
                (
                    rgba(0.92, 0.56, 0.14, 0.22 * alpha),
                    rgba(0.96, 0.66, 0.22, 0.72 * alpha),
                    rgba(1.0, 0.78, 0.36, 0.98 * alpha),
                )
            } else {
                (
                    self.surface(
                        if rec_hov { 0.18 } else { 0.11 },
                        if rec_hov { 0.13 } else { 0.08 },
                        alpha,
                    ),
                    self.surface(
                        if rec_hov { 0.26 } else { 0.16 },
                        if rec_hov { 0.20 } else { 0.14 },
                        alpha,
                    ),
                    self.ink(0.92 * alpha),
                )
            };
            self.renderer.fill_rr(rec_r, 7.0, r_bg);
            self.renderer.stroke_rr(rec_r, 7.0, 1.0, r_bd);
            self.renderer
                .draw_text(&rec_txt, &self.renderer.fmt_small_center, rec_r, r_col);

            let act_hov = self.hovered.as_ref() == Some(&act_hit);
            self.renderer.fill_rr(
                act_r,
                7.0,
                self.surface(
                    if act_hov { 0.20 } else { 0.10 },
                    if act_hov { 0.14 } else { 0.07 },
                    alpha,
                ),
            );
            self.renderer.draw_text(
                act_lbl,
                &self.renderer.fmt_small_center,
                act_r,
                self.accent_col(0.95 * alpha),
            );
        }

        // Row 3: Clipboard History Retention Duration cycle pill
        self.renderer.draw_text(
            "剪贴板保存时间",
            &self.renderer.fmt_body,
            rect(hk_card.left + 12.0, ret_btn.top, ret_btn.left - 6.0, ret_btn.bottom),
            self.ink(0.88 * alpha),
        );
        let ret_hov = self.hovered == Some(FlyoutHit::SettingsCycleClipboardRetention);
        let ret_days = self.settings_cfg.clipboard_retention_days;
        let ret_lbl = crate::features::dock::config::clipboard_retention_label(ret_days);
        let ret_pill_txt = if ret_days == 0 {
            format!("{}保存 (点击切换)", ret_lbl)
        } else {
            format!("保留 {} (点击切换)", ret_lbl)
        };
        self.renderer.fill_rr(
            ret_btn,
            7.0,
            self.surface(
                if ret_hov { 0.18 } else { 0.11 },
                if ret_hov { 0.13 } else { 0.08 },
                alpha,
            ),
        );
        self.renderer.stroke_rr(
            ret_btn,
            7.0,
            1.0,
            self.surface(
                if ret_hov { 0.26 } else { 0.16 },
                if ret_hov { 0.20 } else { 0.14 },
                alpha,
            ),
        );
        self.renderer.draw_text(
            &ret_pill_txt,
            &self.renderer.fmt_small_center,
            ret_btn,
            self.accent_col(0.95 * alpha),
        );
        self.renderer.draw_text(
            "收藏永存",
            &self.renderer.fmt_small_center,
            ret_note,
            self.ink(0.50 * alpha),
        );

        // Footer hint inside card
        self.renderer.draw_line(
            hk_card.left + 12.0,
            hk_card.top + 112.0,
            hk_card.right - 12.0,
            hk_card.top + 112.0,
            1.0,
            self.surface(0.075, 0.075, alpha),
        );
        self.renderer.draw_text(
            "点击快捷键框后直接按组合键录入 · 按 Backspace / Delete 清除",
            &self.renderer.fmt_small,
            rect(hk_card.left + 12.0, hk_card.top + 116.0, hk_card.right - 12.0, hk_card.bottom - 4.0),
            self.ink(0.48 * alpha),
        );
    }

    pub(super) fn draw_settings_tab_system(&self, p: D2D_RECT_F, alpha: f32) {
        let pal = self.pal();

        // Card 1: Auto-update toggle + Update status, progress & action
        self.draw_settings_section_title(p, p.top + 90.0, "软件更新", alpha);
        let (upd_card, upd_toggle_row, upd_btn) = self.settings_update_card_rects(p);
        self.draw_settings_card(upd_card, alpha);
        self.draw_settings_toggle_row(
            upd_toggle_row,
            "自动检查更新（国内加速节点）",
            SettingsToggleId::AutoUpdate,
            true,
            alpha,
        );

        let status_txt = self.update_snap.status_text();
        let status_col = match &self.update_snap.phase {
            UpdatePhase::Available { .. } | UpdatePhase::ReadyToInstall { .. } => {
                self.accent_col(0.96 * alpha)
            }
            UpdatePhase::Error(_) => rgba(pal.danger.r, pal.danger.g, pal.danger.b, 0.92 * alpha),
            _ => self.ink(0.76 * alpha),
        };
        self.renderer.draw_text(
            &status_txt,
            &self.renderer.fmt_small,
            rect(upd_card.left + 12.0, upd_card.top + 38.0, upd_btn.left - 8.0, upd_card.bottom - 10.0),
            status_col,
        );

        if let Some(frac) = self.update_snap.download_fraction() {
            let track = rect(
                upd_card.left + 12.0,
                upd_card.bottom - 6.5,
                upd_btn.left - 10.0,
                upd_card.bottom - 4.0,
            );
            self.renderer
                .fill_rr(track, 1.25, self.surface(0.16, 0.14, alpha));
            let fill_w = ((track.right - track.left) * frac).max(3.0);
            self.renderer.fill_rr(
                rect(track.left, track.top, track.left + fill_w, track.bottom),
                1.25,
                rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.96 * alpha),
            );
        }

        let upd_hov = self.hovered == Some(FlyoutHit::SettingsUpdateAction);
        let (btn_lbl, btn_accent, btn_green, btn_busy) = match &self.update_snap.phase {
            UpdatePhase::Checking => ("检查中...", false, false, true),
            UpdatePhase::Available { .. } => ("立即更新", true, false, false),
            UpdatePhase::Downloading { .. } => ("下载中...", false, false, true),
            UpdatePhase::ReadyToInstall { .. } => ("安装更新", false, true, false),
            UpdatePhase::Installing { .. } => ("安装中...", false, true, true),
            UpdatePhase::Idle | UpdatePhase::UpToDate | UpdatePhase::Error(_) => {
                ("检查更新", false, false, false)
            }
        };
        if btn_accent {
            self.renderer.fill_rr(
                upd_btn,
                7.0,
                rgba(
                    pal.accent.r,
                    pal.accent.g,
                    pal.accent.b,
                    (if upd_hov { 0.96 } else { 0.84 }) * alpha,
                ),
            );
            self.renderer.draw_text(
                btn_lbl,
                &self.renderer.fmt_small_center,
                upd_btn,
                rgba(1.0, 1.0, 1.0, 0.98 * alpha),
            );
        } else if btn_green {
            self.renderer.fill_rr(
                upd_btn,
                7.0,
                rgba(
                    pal.green.r,
                    pal.green.g,
                    pal.green.b,
                    (if upd_hov { 0.94 } else { 0.82 }) * alpha,
                ),
            );
            self.renderer.draw_text(
                btn_lbl,
                &self.renderer.fmt_small_center,
                upd_btn,
                rgba(1.0, 1.0, 1.0, 0.98 * alpha),
            );
        } else {
            self.renderer.fill_rr(
                upd_btn,
                7.0,
                self.surface(
                    if upd_hov && !btn_busy { 0.18 } else { 0.10 },
                    if upd_hov && !btn_busy { 0.13 } else { 0.07 },
                    alpha,
                ),
            );
            self.renderer.draw_text(
                btn_lbl,
                &self.renderer.fmt_small_center,
                upd_btn,
                self.ink((if btn_busy { 0.54 } else { 0.90 }) * alpha),
            );
        }

        // Card 2: Battery Saver & Local Runtime/Crash Diagnostics Logs
        self.draw_settings_section_title(p, p.top + 195.0, "节能与诊断日志", alpha);
        let (pwr_card, pwr_row, logs_btn) = self.settings_power_logs_rects(p);
        self.draw_settings_card(pwr_card, alpha);
        self.draw_settings_toggle_row(
            pwr_row,
            "离电省电（降帧 + 免全屏显存镜像）",
            SettingsToggleId::BatterySaverFps,
            true,
            alpha,
        );
        self.renderer.draw_text(
            "运行与崩溃日志",
            &self.renderer.fmt_body,
            rect(pwr_card.left + 12.0, pwr_card.top + 36.0, logs_btn.left - 8.0, pwr_card.top + 56.0),
            self.ink(0.90 * alpha),
        );
        let log_sub = if self.logs_total_bytes > 0 {
            format!(
                "已用 {} · 自动轮转 · 异常记录堆栈",
                system_status::format_bytes_human(self.logs_total_bytes)
            )
        } else {
            "仅存本地 · 自动轮转 · 异常记录堆栈".to_string()
        };
        self.renderer.draw_text(
            &log_sub,
            &self.renderer.fmt_small,
            rect(pwr_card.left + 12.0, pwr_card.top + 56.0, logs_btn.left - 8.0, pwr_card.bottom - 6.0),
            self.ink(0.50 * alpha),
        );
        let log_hov = self.hovered == Some(FlyoutHit::SettingsOpenLogs);
        self.renderer.fill_rr(
            logs_btn,
            7.0,
            self.surface(
                if log_hov { 0.18 } else { 0.10 },
                if log_hov { 0.13 } else { 0.07 },
                alpha,
            ),
        );
        self.renderer.draw_text(
            "打开日志",
            &self.renderer.fmt_small_center,
            logs_btn,
            self.ink(0.92 * alpha),
        );

        // Card 3: Fullscreen Game Blacklist (always visible with clear empty state!)
        self.draw_settings_section_title(p, p.top + 301.0, "全屏游戏免打扰名单", alpha);
        let game_card = self.settings_game_card_rect(p);
        self.draw_settings_card(game_card, alpha);
        if self.settings_cfg.game_fullscreen_blacklist.is_empty() {
            self.renderer.draw_text(
                "暂无手动添加的游戏程序",
                &self.renderer.fmt_small,
                rect(game_card.left + 12.0, game_card.top + 10.0, game_card.right - 12.0, game_card.top + 28.0),
                self.ink(0.70 * alpha),
            );
            self.renderer.draw_text(
                "游戏全屏运行时右键软件坞或顶栏，可一键将其加入免打扰名单",
                &self.renderer.fmt_small,
                rect(game_card.left + 12.0, game_card.top + 29.0, game_card.right - 12.0, game_card.bottom - 8.0),
                self.ink(0.46 * alpha),
            );
        } else {
            self.renderer.draw_text(
                "点击下方程序标签可将其移出免打扰名单",
                &self.renderer.fmt_small,
                rect(game_card.left + 12.0, game_card.top + 7.0, game_card.right - 12.0, game_card.top + 23.0),
                self.ink(0.54 * alpha),
            );
            for (cr, i) in self.settings_game_chip_rects(p) {
                if let Some(exe) = self.settings_cfg.game_fullscreen_blacklist.get(i) {
                    let hov = self.hovered == Some(FlyoutHit::SettingsRemoveGame(i));
                    self.renderer.fill_rr(
                        cr,
                        7.0,
                        if hov {
                            rgba(
                                pal.danger_bg.r,
                                pal.danger_bg.g,
                                pal.danger_bg.b,
                                pal.danger_bg.a * alpha,
                            )
                        } else {
                            self.surface(0.095, 0.075, alpha)
                        },
                    );
                    self.renderer.draw_text(
                        &format!("× {}", exe),
                        &self.renderer.fmt_small_center,
                        cr,
                        if hov {
                            rgba(pal.danger.r, pal.danger.g, pal.danger.b, pal.danger.a * alpha)
                        } else {
                            self.ink(0.84 * alpha)
                        },
                    );
                }
            }
        }
    }
}

pub(super) const SETTINGS_DOCK_TOGGLES: &[(SettingsToggleId, &str)] = &[
    (SettingsToggleId::DockAutoHide, "自动隐藏底部软件坞"),
    (SettingsToggleId::DockAlwaysOnDesktop, "回到桌面时常驻底部软件坞"),
    (SettingsToggleId::HideNativeTaskbar, "屏蔽 Windows 原生任务栏"),
    (SettingsToggleId::ShowDockFinder, "垃圾桶左侧固定显示访达"),
    (SettingsToggleId::ShowDockTrash, "软件坞右侧显示废纸篓"),
];

pub(super) const SETTINGS_TOPBAR_TOGGLES: &[(SettingsToggleId, &str)] = &[
    (SettingsToggleId::TopBarEnabled, "启用顶部 macOS 状态横条"),
    (SettingsToggleId::TopBarAutoHideFullscreen, "全屏视频 / F11 触顶滑出顶栏"),
    (SettingsToggleId::TopBarPerfMonitor, "顶栏显示 CPU / 内存 / GPU 占用"),
];

pub(super) const SETTINGS_MULTIMON_TOGGLES: &[(SettingsToggleId, &str)] = &[
    (SettingsToggleId::MultiMonitorTopBar, "多屏同步显示顶部状态横条"),
    (SettingsToggleId::DockFollowCursorMonitor, "多屏时软件坞跟随光标屏幕"),
];

pub(super) const SETTINGS_SHORTCUT_TOGGLES: &[(SettingsToggleId, &str)] = &[
    (SettingsToggleId::WinKeyLaunchpad, "Win 键呼出启动台（屏蔽开始菜单）"),
    (SettingsToggleId::SpotlightHotkey, "Alt + Space 呼出 Spotlight 搜索"),
    (SettingsToggleId::ClipboardEnabled, "记录剪贴板历史（自动过滤密码）"),
];

pub(super) fn settings_tab_content_height_dip(tab: SettingsTab, game_blacklist_len: usize) -> f32 {
    match tab {
        SettingsTab::AppearanceDock => 488.0,
        SettingsTab::TopBarScreen => 418.0,
        SettingsTab::Shortcuts => 384.0,
        SettingsTab::System => {
            let count = game_blacklist_len;
            let game_h = if count == 0 {
                54.0
            } else {
                28.0 + count.div_ceil(2) as f32 * 26.0 + 6.0
            };
            318.0 + game_h + 14.0
        }
    }
}
