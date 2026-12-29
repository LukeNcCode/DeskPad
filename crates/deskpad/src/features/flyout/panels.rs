use super::*;

impl StatusFlyoutInner {
    // ==================== LIQUID GLASS SYSTEM TRAY PANEL (COMPACT) ====================

    pub(super) fn tray_max_scroll_row(&self) -> usize {
        let cols = self.tray_cols().max(1);
        let total_rows = self.tray_icons.len().div_ceil(cols);
        total_rows.saturating_sub(5)
    }

    pub(super) fn clamp_tray_scroll(&mut self) {
        let max_row = self.tray_max_scroll_row();
        if self.tray_scroll_row > max_row {
            self.tray_scroll_row = max_row;
        }
    }

    pub(super) fn sync_audio_scroll_to_default(&mut self) {
        let max_off = self.audio_devices.len().saturating_sub(5);
        self.audio_scroll_offset = self.audio_scroll_offset.min(max_off);
        if let Some(def_idx) = self.audio_devices.iter().position(|d| d.is_default) {
            if def_idx < self.audio_scroll_offset {
                self.audio_scroll_offset = def_idx;
            } else if def_idx >= self.audio_scroll_offset + 5 {
                self.audio_scroll_offset = (def_idx + 1 - 5).min(max_off);
            }
        }
    }

    pub(super) fn sync_power_scroll_to_active(&mut self) {
        let max_off = self.power_plans.len().saturating_sub(5);
        self.power_scroll_offset = self.power_scroll_offset.min(max_off);
        if let Some(act_idx) = self.power_plans.iter().position(|p| p.active) {
            if act_idx < self.power_scroll_offset {
                self.power_scroll_offset = act_idx;
            } else if act_idx >= self.power_scroll_offset + 5 {
                self.power_scroll_offset = (act_idx + 1 - 5).min(max_off);
            }
        }
    }

    pub(super) fn tray_cell_rect(&self, p: D2D_RECT_F, idx: usize) -> D2D_RECT_F {
        let cols = self.tray_cols();
        let grid_left = p.left + 12.0;
        let grid_top = p.top + 32.0;
        let col = (idx % cols) as f32;
        let row = (idx / cols) as f32;
        let x = grid_left + col * TRAY_CELL_W;
        let y = grid_top + row * TRAY_CELL_H;
        rect(x + 2.0, y + 2.0, x + TRAY_CELL_W - 2.0, y + TRAY_CELL_H - 2.0)
    }

    pub(super) fn tray_pin_rect(&self, cell: D2D_RECT_F) -> D2D_RECT_F {
        rect(cell.right - 13.0, cell.top + 1.0, cell.right - 1.0, cell.top + 13.0)
    }

    pub(super) fn draw_tray_panel(&self, p: D2D_RECT_F, alpha: f32) {
        let (header_text, header_col) = match self.hovered {
            Some(FlyoutHit::TrayPinBtn(i)) => {
                let pinned = self
                    .tray_icons
                    .get(i)
                    .map(|it| self.tray_pinned_keys.iter().any(|k| k == &it.pin_key))
                    .unwrap_or(false);
                (
                    if pinned { "取消置顶" } else { "置顶到顶栏" }.to_string(),
                    self.accent_col(0.94 * alpha),
                )
            }
            Some(FlyoutHit::TrayIcon(i)) => (
                self.tray_icons
                    .get(i)
                    .map(|it| it.display_label())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "托盘".to_string()),
                self.ink(0.94 * alpha),
            ),
            _ => {
                if let Some((ref msg, since)) = self.tray_notice {
                    if since.elapsed().as_secs() < 6 {
                        (msg.clone(), self.pal().amber)
                    } else {
                        ("托盘".to_string(), self.ink(0.94 * alpha))
                    }
                } else {
                    ("托盘".to_string(), self.ink(0.94 * alpha))
                }
            }
        };
        self.renderer.draw_text(
            &header_text,
            &self.renderer.fmt_body,
            rect(p.left + 14.0, p.top + 8.0, p.right - 38.0, p.top + 28.0),
            header_col,
        );
        let badge = format!("{}", self.tray_icons.len());
        self.renderer.draw_text(
            &badge,
            &self.renderer.fmt_body_right,
            rect(p.right - 38.0, p.top + 8.0, p.right - 14.0, p.top + 28.0),
            self.ink(0.62 * alpha),
        );

        let cols = self.tray_cols();
        let max_show = cols * 5;
        let max_scroll_row = self.tray_max_scroll_row();
        let scroll_row = self.tray_scroll_row.min(max_scroll_row);
        let start_idx = scroll_row * cols;
        if self.tray_icons.is_empty() {
            self.renderer.draw_text(
                "暂无托盘图标",
                &self.renderer.fmt_small_center,
                rect(p.left + 12.0, p.top + 36.0, p.right - 12.0, p.top + 68.0),
                self.ink(0.56 * alpha),
            );
        } else {
            for (vis_slot, item) in self
                .tray_icons
                .iter()
                .skip(start_idx)
                .take(max_show)
                .enumerate()
            {
                let i = start_idx + vis_slot;
                let cell = self.tray_cell_rect(p, vis_slot);
                let pin_r = self.tray_pin_rect(cell);
                let is_pinned = self.tray_pinned_keys.iter().any(|k| k == &item.pin_key);
                let cell_hov = self.hovered == Some(FlyoutHit::TrayIcon(i))
                    || self.hovered == Some(FlyoutHit::TrayPinBtn(i));
                let pin_hov = self.hovered == Some(FlyoutHit::TrayPinBtn(i));

                if cell_hov {
                    self.renderer
                        .fill_rr(cell, 9.0, self.surface(0.17, 0.10, alpha));
                    self.renderer
                        .stroke_rr(cell, 9.0, 1.0, self.surface(0.28, 0.18, alpha));
                }

                let cx = (cell.left + cell.right) * 0.5;
                let cy = (cell.top + cell.bottom) * 0.5;
                let lift = if cell_hov { -1.0 } else { 0.0 };
                let icon_r = rect(cx - 10.0, cy - 10.0 + lift, cx + 10.0, cy + 10.0 + lift);
                let icon_alpha = if item.blink_dimmed { alpha * 0.20 } else { alpha };
                if let Some(bmp) = self.renderer.get_icon(&item.bitmap_key()) {
                    self.renderer.draw_bitmap(bmp, icon_r, icon_alpha);
                }
                if self.tray_alerted_keys.contains(&item.pin_key) {
                    let dx = cell.left + 7.5;
                    let dy = cell.top + 7.5;
                    self.renderer
                        .fill_circle(dx, dy, 4.0, rgba(1.0, 0.30, 0.28, 0.28 * alpha));
                    self.renderer
                        .fill_circle(dx, dy, 2.5, rgba(1.0, 0.26, 0.24, 0.98 * alpha));
                }

                if is_pinned || cell_hov {
                    let px = (pin_r.left + pin_r.right) * 0.5;
                    let py = (pin_r.top + pin_r.bottom) * 0.5;
                    if pin_hov {
                        self.renderer
                            .fill_circle(px, py, 5.2, self.surface(0.24, 0.16, alpha));
                    }
                    let dot_col = if is_pinned {
                        self.accent_col(0.96 * alpha)
                    } else if pin_hov {
                        self.ink(0.90 * alpha)
                    } else {
                        self.ink(0.38 * alpha)
                    };
                    self.renderer
                        .fill_circle(px, py, if is_pinned { 2.8 } else { 2.2 }, dot_col);
                }
            }
        }
    }

    // ==================== BLUETOOTH PANEL ====================

    pub(super) fn bt_toggle_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        rect(p.right - 58.0, p.top + 15.0, p.right - 16.0, p.top + 37.0)
    }

    pub(super) fn draw_bluetooth_panel(&self, p: D2D_RECT_F, alpha: f32) {
        let sum = &self.connectivity.summary;
        let pal = self.pal();

        self.renderer.draw_text(
            "蓝牙",
            &self.renderer.fmt_title,
            rect(p.left + 18.0, p.top + 14.0, p.right - 72.0, p.top + 38.0),
            self.ink(0.96 * alpha),
        );
        if sum.bt_available {
            self.draw_toggle_pill(
                self.bt_toggle_rect(p),
                self.bt_switch_spring.pos,
                self.hovered == Some(FlyoutHit::BtToggle),
                alpha,
            );
        }

        let status_txt = if let Some(ref busy) = self.connectivity.busy_notice {
            busy.clone()
        } else if !self.connectivity.initialized {
            "正在读取蓝牙状态...".to_string()
        } else if !sum.bt_available {
            "未检测到可用的蓝牙适配器".to_string()
        } else if sum.bt_enabled {
            if sum.bt_connected_count > 0 {
                format!("已开启 · {} 台设备已连接（点击设备直连/断开）", sum.bt_connected_count)
            } else {
                "已开启 · 点击下方设备尝试直接连接".to_string()
            }
        } else {
            "蓝牙已关闭 · 点击右上角开关开启".to_string()
        };
        self.renderer.draw_text(
            &status_txt,
            &self.renderer.fmt_small,
            rect(p.left + 18.0, p.top + 42.0, p.right - 18.0, p.top + 60.0),
            if sum.bt_enabled && sum.bt_connected_count > 0 {
                self.accent_col(0.92 * alpha)
            } else {
                self.ink(0.64 * alpha)
            },
        );

        let sec_y = p.top + 68.0;
        self.renderer.draw_line(
            p.left + 16.0,
            sec_y,
            p.right - 16.0,
            sec_y,
            1.0,
            self.surface(0.12, 0.12, alpha),
        );
        self.renderer.draw_text(
            "已配对设备",
            &self.renderer.fmt_small,
            rect(p.left + 18.0, sec_y + 8.0, p.right - 18.0, sec_y + 26.0),
            self.ink(0.58 * alpha),
        );

        let list_top = sec_y + 30.0;
        if self.connectivity.bt_devices.is_empty() {
            let empty_msg = if !self.connectivity.initialized {
                "正在扫描已配对蓝牙设备..."
            } else {
                "暂无已配对蓝牙设备"
            };
            self.renderer.draw_text(
                empty_msg,
                &self.renderer.fmt_small,
                rect(p.left + 18.0, list_top, p.right - 18.0, list_top + 34.0),
                self.ink(0.54 * alpha),
            );
        } else {
            for (i, dev) in self.connectivity.bt_devices.iter().take(6).enumerate() {
                let ry = list_top + i as f32 * 38.0;
                let rr = rect(p.left + 12.0, ry, p.right - 12.0, ry + 34.0);
                let hov = self.hovered == Some(FlyoutHit::BtDevice(i));

                if dev.connected {
                    self.renderer.fill_rr(
                        rr,
                        10.0,
                        rgba(
                            pal.row_active_bg.r,
                            pal.row_active_bg.g,
                            pal.row_active_bg.b,
                            (pal.row_active_bg.a + if hov { 0.08 } else { 0.0 }) * alpha,
                        ),
                    );
                    self.renderer.stroke_rr(
                        rr,
                        10.0,
                        1.0,
                        rgba(
                            pal.row_active_border.r,
                            pal.row_active_border.g,
                            pal.row_active_border.b,
                            pal.row_active_border.a * alpha,
                        ),
                    );
                } else if hov {
                    self.renderer
                        .fill_rr(rr, 10.0, self.surface(0.11, 0.08, alpha));
                }

                let bx = rr.left + 17.0;
                let by = (rr.top + rr.bottom) * 0.5;
                self.renderer.fill_circle(
                    bx,
                    by,
                    10.5,
                    if dev.connected {
                        rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.34 * alpha)
                    } else {
                        self.surface(0.10, 0.08, alpha)
                    },
                );
                self.draw_bt_rune_small(
                    bx,
                    by,
                    if dev.connected {
                        self.accent_col(0.98 * alpha)
                    } else {
                        self.ink(0.74 * alpha)
                    },
                );

                self.renderer.draw_text(
                    &dev.name,
                    &self.renderer.fmt_body,
                    rect(rr.left + 34.0, rr.top, rr.right - 68.0, rr.bottom),
                    self.ink((if dev.connected { 0.98 } else { 0.86 }) * alpha),
                );

                let tag = if hov {
                    if dev.connected { "断开" } else { "连接" }
                } else if dev.connected {
                    "已连接"
                } else if dev.is_ble {
                    "低功耗"
                } else {
                    "已配对"
                };
                self.renderer.draw_text(
                    tag,
                    &self.renderer.fmt_body_right,
                    rect(rr.right - 64.0, rr.top, rr.right - 12.0, rr.bottom),
                    if dev.connected || hov {
                        self.accent_col(0.96 * alpha)
                    } else {
                        self.ink(0.46 * alpha)
                    },
                );
            }
        }

        let (btn_l, btn_r) = self.footer_two_btn_rects(p);
        self.draw_footer_btn(btn_l, "刷新列表", self.hovered == Some(FlyoutHit::BtRefresh), alpha);
        self.draw_footer_btn(btn_r, "系统蓝牙设置", self.hovered == Some(FlyoutHit::BtSettings), alpha);
    }

    // ==================== NETWORK & WI-FI PANEL ====================

    pub(super) fn wifi_toggle_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        rect(p.right - 58.0, p.top + 15.0, p.right - 16.0, p.top + 37.0)
    }

    pub(super) fn wifi_disconnect_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        let card_top = p.top + 46.0 + if self.connectivity.summary.ethernet_connected { 38.0 } else { 0.0 };
        rect(p.right - 74.0, card_top + 14.0, p.right - 22.0, card_top + 38.0)
    }

    pub(super) fn wifi_pwd_rects(&self, p: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F, D2D_RECT_F, D2D_RECT_F, D2D_RECT_F) {
        let eth_extra = if self.connectivity.summary.ethernet_connected { 38.0 } else { 0.0 };
        let card_top = p.top + 106.0 + eth_extra;
        let container = rect(p.left + 14.0, card_top, p.right - 14.0, card_top + 68.0);
        let input_r = rect(container.left + 10.0, container.top + 28.0, container.right - 102.0, container.top + 56.0);
        let eye_r = rect(input_r.right - 26.0, input_r.top + 2.0, input_r.right - 2.0, input_r.bottom - 2.0);
        let submit_r = rect(input_r.right + 6.0, input_r.top, container.right - 50.0, input_r.bottom);
        let cancel_r = rect(submit_r.right + 4.0, input_r.top, container.right - 8.0, input_r.bottom);
        (container, input_r, eye_r, submit_r, cancel_r)
    }

    pub(super) fn wifi_list_top(&self, p: D2D_RECT_F) -> f32 {
        let eth_extra = if self.connectivity.summary.ethernet_connected { 38.0 } else { 0.0 };
        let pwd_extra = if self.wifi_pwd_target.is_some() { 76.0 } else { 0.0 };
        p.top + 140.0 + eth_extra + pwd_extra
    }

    pub(super) fn draw_network_panel(&self, p: D2D_RECT_F, alpha: f32) {
        let sum = &self.connectivity.summary;
        let pal = self.pal();

        self.renderer.draw_text(
            "网络与 Wi-Fi",
            &self.renderer.fmt_title,
            rect(p.left + 18.0, p.top + 14.0, p.right - 72.0, p.top + 38.0),
            self.ink(0.96 * alpha),
        );
        if sum.wifi_available {
            self.draw_toggle_pill(
                self.wifi_toggle_rect(p),
                self.wifi_switch_spring.pos,
                self.hovered == Some(FlyoutHit::WifiToggle),
                alpha,
            );
        }

        let mut cur_y = p.top + 46.0;

        if sum.ethernet_connected {
            let eth_r = rect(p.left + 14.0, cur_y, p.right - 14.0, cur_y + 30.0);
            self.renderer
                .fill_rr(eth_r, 9.0, rgba(pal.green_soft.r, pal.green_soft.g, pal.green_soft.b, pal.green_soft.a * alpha));
            self.renderer
                .stroke_rr(eth_r, 9.0, 1.0, rgba(pal.green.r, pal.green.g, pal.green.b, 0.36 * alpha));
            let label = if sum.local_ip.is_empty() {
                format!("有线连接 · {}", sum.ethernet_name)
            } else {
                format!("有线连接 · {}", sum.local_ip)
            };
            self.renderer.draw_text(
                &label,
                &self.renderer.fmt_small,
                rect(eth_r.left + 12.0, eth_r.top, eth_r.right - 12.0, eth_r.bottom),
                rgba(pal.green.r, pal.green.g, pal.green.b, 0.96 * alpha),
            );
            cur_y += 38.0;
        }

        let card_r = rect(p.left + 14.0, cur_y, p.right - 14.0, cur_y + 52.0);
        let card_bg = if sum.wifi_connected {
            rgba(pal.row_active_bg.r, pal.row_active_bg.g, pal.row_active_bg.b, pal.row_active_bg.a * alpha)
        } else {
            self.surface(0.08, 0.06, alpha)
        };
        let card_rim = if sum.wifi_connected {
            rgba(pal.row_active_border.r, pal.row_active_border.g, pal.row_active_border.b, pal.row_active_border.a * alpha)
        } else {
            self.surface(0.14, 0.12, alpha)
        };
        self.renderer.fill_rr(card_r, 11.0, card_bg);
        self.renderer.stroke_rr(card_r, 11.0, 1.0, card_rim);

        let icon_cx = card_r.left + 22.0;
        let icon_cy = (card_r.top + card_r.bottom) * 0.5;
        self.draw_wifi_signal_glyph(
            icon_cx,
            icon_cy,
            if sum.wifi_connected { sum.wifi_signal } else { 0 },
            sum.wifi_enabled || sum.wifi_connected,
            alpha,
        );

        let primary_title = if let Some(ref busy) = self.connectivity.busy_notice {
            busy.clone()
        } else if !self.connectivity.initialized {
            "正在获取网络状态...".to_string()
        } else if sum.wifi_connected {
            sum.wifi_ssid.clone()
        } else if sum.wifi_enabled {
            "Wi-Fi 已开启 · 未连接".to_string()
        } else if sum.wifi_available {
            "Wi-Fi 已关闭".to_string()
        } else {
            "未检测到无线网卡".to_string()
        };
        let right_pad = if sum.wifi_connected { 74.0 } else { 14.0 };
        self.renderer.draw_text(
            &primary_title,
            &self.renderer.fmt_body,
            rect(card_r.left + 40.0, card_r.top + 6.0, card_r.right - right_pad, card_r.top + 27.0),
            self.ink(0.96 * alpha),
        );

        let sub_txt = if sum.wifi_connected {
            if sum.local_ip.is_empty() {
                format!("已连接 · 信号强度 {}%", sum.wifi_signal)
            } else {
                format!("信号 {}% · {}", sum.wifi_signal, sum.local_ip)
            }
        } else if sum.ethernet_connected {
            "当前正在使用有线以太网".to_string()
        } else if sum.wifi_enabled {
            "点击任意网络即可连接（新网络支持输密码）".to_string()
        } else {
            "点击右上角开关即可重新启用".to_string()
        };
        self.renderer.draw_text(
            &sub_txt,
            &self.renderer.fmt_small,
            rect(card_r.left + 40.0, card_r.top + 26.0, card_r.right - right_pad, card_r.bottom - 5.0),
            self.ink(0.64 * alpha),
        );

        if sum.wifi_connected {
            let disc_r = self.wifi_disconnect_rect(p);
            let dhov = self.hovered == Some(FlyoutHit::WifiDisconnect);
            self.renderer.fill_rr(
                disc_r,
                8.0,
                self.surface(if dhov { 0.24 } else { 0.13 }, if dhov { 0.14 } else { 0.08 }, alpha),
            );
            self.renderer.draw_text(
                "断开",
                &self.renderer.fmt_small_center,
                disc_r,
                self.ink(0.94 * alpha),
            );
        }

        // Inline Password Prompt Card when connecting to an unsaved secured Wi-Fi
        let mut sec_y = card_r.bottom + 10.0;
        if let Some(ref target) = self.wifi_pwd_target {
            let (box_r, input_r, eye_r, submit_r, cancel_r) = self.wifi_pwd_rects(p);
            self.renderer.fill_rr(
                box_r,
                10.0,
                rgba(pal.row_active_bg.r, pal.row_active_bg.g, pal.row_active_bg.b, pal.row_active_bg.a * alpha),
            );
            self.renderer.stroke_rr(
                box_r,
                10.0,
                1.0,
                rgba(pal.input_border.r, pal.input_border.g, pal.input_border.b, pal.input_border.a * alpha),
            );
            let prompt_lbl = format!("输入「{}」的密码（Enter 连接 / Ctrl+V 粘贴）", target.ssid);
            self.renderer.draw_text(
                &prompt_lbl,
                &self.renderer.fmt_small,
                rect(box_r.left + 10.0, box_r.top + 5.0, box_r.right - 10.0, box_r.top + 23.0),
                self.ink(0.90 * alpha),
            );
            self.renderer.fill_rr(
                input_r,
                7.0,
                rgba(pal.input_bg.r, pal.input_bg.g, pal.input_bg.b, pal.input_bg.a * alpha),
            );
            self.renderer.stroke_rr(
                input_r,
                7.0,
                1.0,
                rgba(pal.input_border.r, pal.input_border.g, pal.input_border.b, 0.72 * alpha),
            );
            let display_pwd = if self.wifi_pwd_text.is_empty() {
                "请输入密码...".to_string()
            } else if self.wifi_pwd_reveal {
                format!("{}|", self.wifi_pwd_text)
            } else {
                format!("{}|", "•".repeat(self.wifi_pwd_text.chars().count()))
            };
            self.renderer.draw_text(
                &display_pwd,
                &self.renderer.fmt_small,
                rect(input_r.left + 8.0, input_r.top, eye_r.left - 2.0, input_r.bottom),
                if self.wifi_pwd_text.is_empty() {
                    self.ink(0.45 * alpha)
                } else {
                    self.ink(0.96 * alpha)
                },
            );
            // Eye show/hide button
            self.renderer.draw_text(
                if self.wifi_pwd_reveal { "隐" } else { "显" },
                &self.renderer.fmt_small_center,
                eye_r,
                if self.hovered == Some(FlyoutHit::WifiPwdReveal) {
                    self.accent_col(0.98 * alpha)
                } else {
                    self.ink(0.62 * alpha)
                },
            );

            let sub_hov = self.hovered == Some(FlyoutHit::WifiPwdSubmit);
            self.renderer.fill_rr(
                submit_r,
                7.0,
                rgba(pal.accent.r, pal.accent.g, pal.accent.b, (if sub_hov { 0.98 } else { 0.84 }) * alpha),
            );
            self.renderer.draw_text(
                "连接",
                &self.renderer.fmt_small_center,
                submit_r,
                rgba(1.0, 1.0, 1.0, 0.98 * alpha),
            );

            let can_hov = self.hovered == Some(FlyoutHit::WifiPwdCancel);
            self.renderer.fill_rr(
                cancel_r,
                7.0,
                self.surface(if can_hov { 0.22 } else { 0.12 }, if can_hov { 0.14 } else { 0.08 }, alpha),
            );
            self.renderer.draw_text(
                "取消",
                &self.renderer.fmt_small_center,
                cancel_r,
                self.ink(0.88 * alpha),
            );
            sec_y = box_r.bottom + 8.0;
        }

        self.renderer.draw_line(
            p.left + 16.0,
            sec_y,
            p.right - 16.0,
            sec_y,
            1.0,
            self.surface(0.12, 0.12, alpha),
        );
        self.renderer.draw_text(
            "附近 WLAN 网络",
            &self.renderer.fmt_small,
            rect(p.left + 18.0, sec_y + 8.0, p.right - 18.0, sec_y + 26.0),
            self.ink(0.58 * alpha),
        );

        let list_top = self.wifi_list_top(p);
        if !sum.wifi_enabled {
            self.renderer.draw_text(
                "开启 Wi-Fi 后将自动显示附近可用网络",
                &self.renderer.fmt_small,
                rect(p.left + 18.0, list_top, p.right - 18.0, list_top + 32.0),
                self.ink(0.52 * alpha),
            );
        } else if self.connectivity.wifi_networks.is_empty() {
            self.renderer.draw_text(
                "暂未发现附近 Wi-Fi（可点击重新扫描）",
                &self.renderer.fmt_small,
                rect(p.left + 18.0, list_top, p.right - 18.0, list_top + 32.0),
                self.ink(0.56 * alpha),
            );
        } else {
            for (i, net) in self.connectivity.wifi_networks.iter().take(6).enumerate() {
                let ry = list_top + i as f32 * 36.0;
                let rr = rect(p.left + 12.0, ry, p.right - 12.0, ry + 32.0);
                let hov = self.hovered == Some(FlyoutHit::WifiNetwork(i));

                if net.connected {
                    self.renderer.fill_rr(
                        rr,
                        10.0,
                        rgba(
                            pal.row_active_bg.r,
                            pal.row_active_bg.g,
                            pal.row_active_bg.b,
                            (pal.row_active_bg.a + if hov { 0.08 } else { 0.0 }) * alpha,
                        ),
                    );
                    self.renderer.stroke_rr(
                        rr,
                        10.0,
                        1.0,
                        rgba(
                            pal.row_active_border.r,
                            pal.row_active_border.g,
                            pal.row_active_border.b,
                            pal.row_active_border.a * alpha,
                        ),
                    );
                } else if hov {
                    self.renderer
                        .fill_rr(rr, 10.0, self.surface(0.11, 0.08, alpha));
                }

                self.draw_wifi_signal_glyph(
                    rr.left + 17.0,
                    (rr.top + rr.bottom) * 0.5,
                    net.signal,
                    true,
                    alpha,
                );

                self.renderer.draw_text(
                    &net.ssid,
                    &self.renderer.fmt_body,
                    rect(rr.left + 34.0, rr.top, rr.right - 68.0, rr.bottom),
                    self.ink((if net.connected { 0.98 } else { 0.86 }) * alpha),
                );

                let badge = if net.connected {
                    "已连接"
                } else if !net.profile_name.is_empty() {
                    "已保存"
                } else if net.secured {
                    "需密码"
                } else {
                    "开放"
                };
                self.renderer.draw_text(
                    badge,
                    &self.renderer.fmt_body_right,
                    rect(rr.right - 66.0, rr.top, rr.right - 12.0, rr.bottom),
                    if net.connected {
                        self.accent_col(0.96 * alpha)
                    } else if !net.profile_name.is_empty() {
                        self.ink(0.72 * alpha)
                    } else {
                        self.ink(0.46 * alpha)
                    },
                );
            }
        }

        let (btn_l, btn_r) = self.footer_two_btn_rects(p);
        self.draw_footer_btn(btn_l, "重新扫描", self.hovered == Some(FlyoutHit::WifiScan), alpha);
        self.draw_footer_btn(btn_r, "系统网络设置", self.hovered == Some(FlyoutHit::NetSettings), alpha);
    }

    // ==================== BRIGHTNESS PANEL ====================

    pub(super) fn bright_master_slider_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        rect(p.left + 52.0, p.top + 54.0, p.right - 16.0, p.top + 78.0)
    }

    pub(super) fn bright_preset_rects(&self, p: D2D_RECT_F) -> [(D2D_RECT_F, u8); 4] {
        let gap = 7.0;
        let bw = (p.right - p.left - 32.0 - gap * 3.0) / 4.0;
        let top = p.top + 92.0;
        let bot = top + 26.0;
        [
            (rect(p.left + 16.0, top, p.left + 16.0 + bw, bot), 25),
            (rect(p.left + 16.0 + (bw + gap), top, p.left + 16.0 + bw * 2.0 + gap, bot), 50),
            (rect(p.left + 16.0 + (bw + gap) * 2.0, top, p.left + 16.0 + bw * 3.0 + gap * 2.0, bot), 75),
            (rect(p.left + 16.0 + (bw + gap) * 3.0, top, p.right - 16.0, bot), 100),
        ]
    }

    pub(super) fn draw_brightness_panel(&self, p: D2D_RECT_F, alpha: f32) {
        let pal = self.pal();
        self.renderer.draw_text(
            "屏幕亮度",
            &self.renderer.fmt_title,
            rect(p.left + 18.0, p.top + 14.0, p.right - 88.0, p.top + 38.0),
            self.ink(0.96 * alpha),
        );
        let pct_s = if self.brightness.available {
            format!("{}%", self.brightness.percent)
        } else {
            "不可用".to_string()
        };
        self.renderer.draw_text(
            &pct_s,
            &self.renderer.fmt_body_right,
            rect(p.right - 88.0, p.top + 14.0, p.right - 18.0, p.top + 38.0),
            self.accent_col(0.94 * alpha),
        );

        // Sun badge + main brightness slider
        let sun_r = rect(p.left + 16.0, p.top + 50.0, p.left + 46.0, p.top + 80.0);
        self.renderer.fill_rr(sun_r, 10.0, self.surface(0.09, 0.07, alpha));
        self.draw_sun_glyph(
            (sun_r.left + sun_r.right) * 0.5,
            (sun_r.top + sun_r.bottom) * 0.5,
            self.ink(0.92 * alpha),
        );

        let track_r = self.bright_master_slider_rect(p);
        self.draw_glass_slider(track_r, self.bright_spring.pos, alpha);

        // Quick preset chips
        for (pr, pct) in self.bright_preset_rects(p) {
            let active = self.brightness.available && (self.brightness.percent as i32 - pct as i32).abs() <= 2;
            let hov = self.hovered == Some(FlyoutHit::BrightPreset(pct));
            if active {
                self.renderer.fill_rr(pr, 8.0, rgba(pal.row_active_bg.r, pal.row_active_bg.g, pal.row_active_bg.b, pal.row_active_bg.a * alpha));
                self.renderer.stroke_rr(pr, 8.0, 1.0, rgba(pal.row_active_border.r, pal.row_active_border.g, pal.row_active_border.b, pal.row_active_border.a * alpha));
            } else {
                self.renderer.fill_rr(pr, 8.0, self.surface(if hov { 0.16 } else { 0.08 }, if hov { 0.12 } else { 0.06 }, alpha));
            }
            self.renderer.draw_text(
                &format!("{}%", pct),
                &self.renderer.fmt_small_center,
                pr,
                if active { self.accent_col(0.98 * alpha) } else { self.ink(0.84 * alpha) },
            );
        }

        // Individual monitor sliders if both internal + external displays are present
        if self.brightness.monitors.len() > 1 {
            let sec_y = p.top + 130.0;
            self.renderer.draw_line(
                p.left + 16.0,
                sec_y,
                p.right - 16.0,
                sec_y,
                1.0,
                self.surface(0.12, 0.12, alpha),
            );
            self.renderer.draw_text(
                "分屏亮度调节",
                &self.renderer.fmt_small,
                rect(p.left + 18.0, sec_y + 6.0, p.right - 18.0, sec_y + 22.0),
                self.ink(0.58 * alpha),
            );
            for (i, mon) in self.brightness.monitors.iter().take(3).enumerate() {
                let y = sec_y + 26.0 + i as f32 * 44.0;
                self.renderer.draw_text(
                    &mon.label,
                    &self.renderer.fmt_small,
                    rect(p.left + 18.0, y, p.right - 64.0, y + 18.0),
                    self.ink(0.84 * alpha),
                );
                self.renderer.draw_text(
                    &format!("{}%", mon.percent),
                    &self.renderer.fmt_body_right,
                    rect(p.right - 64.0, y, p.right - 18.0, y + 18.0),
                    self.ink(0.68 * alpha),
                );
                let sr = rect(p.left + 16.0, y + 20.0, p.right - 16.0, y + 36.0);
                self.draw_glass_slider(sr, mon.percent as f32 / 100.0, alpha);
            }
        }

        let foot_r = rect(p.left + 14.0, p.bottom - 38.0, p.right - 14.0, p.bottom - 12.0);
        self.draw_footer_btn(foot_r, "打开系统显示设置", self.hovered == Some(FlyoutHit::DisplaySettings), alpha);
    }

    pub(super) fn draw_sun_glyph(&self, cx: f32, cy: f32, col: D2D1_COLOR_F) {
        self.renderer.fill_circle(cx, cy, 3.6, col);
        for k in 0..8 {
            let ang = (k as f32) * std::f32::consts::FRAC_PI_4;
            let (s, c) = ang.sin_cos();
            self.renderer.draw_line(
                cx + c * 5.6,
                cy + s * 5.6,
                cx + c * 8.0,
                cy + s * 8.0,
                1.4,
                col,
            );
        }
    }

    pub(super) fn draw_glass_slider(&self, track_r: D2D_RECT_F, frac_raw: f32, alpha: f32) {
        let h = track_r.bottom - track_r.top;
        let rad = h * 0.5;
        let pal = self.pal();
        self.renderer
            .fill_rr(track_r, rad, self.surface(0.12, 0.11, alpha));
        self.renderer
            .stroke_rr(track_r, rad, 1.0, self.surface(0.16, 0.14, alpha));

        let frac = frac_raw.clamp(0.0, 1.0);
        let track_w = track_r.right - track_r.left;
        let fill_w = (track_w * frac).max(if frac > 0.0 { h.max(18.0) } else { 0.0 });
        if fill_w > 0.5 {
            let fill_col = if self.is_light {
                rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.86 * alpha)
            } else {
                rgba(0.95, 0.98, 1.0, 0.88 * alpha)
            };
            self.renderer.fill_rr(
                rect(track_r.left, track_r.top, track_r.left + fill_w, track_r.bottom),
                rad,
                fill_col,
            );
            let knob_r = (h * 0.34).clamp(4.5, 7.5);
            let knob_x = (track_r.left + fill_w - h * 0.46).max(track_r.left + h * 0.46);
            let knob_y = (track_r.top + track_r.bottom) * 0.5;
            self.renderer
                .fill_circle(knob_x, knob_y, knob_r, rgba(1.0, 1.0, 1.0, 0.98 * alpha));
        }
    }

    // ==================== NOW PLAYING MEDIA PANEL ====================

    pub(super) fn media_btn_rects(&self, p: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F, D2D_RECT_F) {
        let cy = p.bottom - 30.0;
        let cx = (p.left + p.right) * 0.5;
        let play_r = rect(cx - 20.0, cy - 20.0, cx + 20.0, cy + 20.0);
        let prev_r = rect(cx - 70.0, cy - 16.0, cx - 36.0, cy + 16.0);
        let next_r = rect(cx + 36.0, cy - 16.0, cx + 70.0, cy + 16.0);
        (prev_r, play_r, next_r)
    }

    pub(super) fn draw_media_panel(&self, p: D2D_RECT_F, alpha: f32) {
        let pal = self.pal();
        // Left: Album cover thumbnail (64x64)
        let cover_r = rect(p.left + 16.0, p.top + 16.0, p.left + 80.0, p.top + 80.0);
        self.renderer
            .fill_rr(cover_r, 12.0, self.surface(0.10, 0.08, alpha));
        if let Some(bmp) = self.renderer.get_icon("media:cover") {
            self.renderer.draw_bitmap(bmp, cover_r, alpha);
        } else {
            let cx = (cover_r.left + cover_r.right) * 0.5;
            let cy = (cover_r.top + cover_r.bottom) * 0.5;
            self.renderer.fill_circle(cx - 4.0, cy + 7.0, 4.0, self.accent_col(0.88 * alpha));
            self.renderer.draw_line(cx, cy + 7.0, cx, cy - 8.0, 2.0, self.accent_col(0.88 * alpha));
            self.renderer.draw_line(cx, cy - 8.0, cx + 8.0, cy - 10.0, 2.2, self.accent_col(0.88 * alpha));
        }
        self.renderer
            .stroke_rr(cover_r, 12.0, 1.0, self.surface(0.20, 0.14, alpha));

        // Right: Source app + Title + Artist
        let text_l = cover_r.right + 14.0;
        let src_lbl = if self.media.source_app.is_empty() {
            if self.media.playing { "正在播放" } else { "已暂停" }
        } else {
            &self.media.source_app
        };
        self.renderer.draw_text(
            src_lbl,
            &self.renderer.fmt_small,
            rect(text_l, p.top + 16.0, p.right - 16.0, p.top + 32.0),
            self.accent_col(0.92 * alpha),
        );
        self.renderer.draw_text(
            if self.media.title.is_empty() { "未在播放媒体" } else { &self.media.title },
            &self.renderer.fmt_title,
            rect(text_l, p.top + 34.0, p.right - 16.0, p.top + 58.0),
            self.ink(0.96 * alpha),
        );
        let sub = if !self.media.artist.is_empty() {
            self.media.artist.as_str()
        } else if !self.media.album.is_empty() {
            self.media.album.as_str()
        } else {
            ""
        };
        self.renderer.draw_text(
            sub,
            &self.renderer.fmt_small,
            rect(text_l, p.top + 60.0, p.right - 16.0, p.top + 78.0),
            self.ink(0.64 * alpha),
        );

        let lyric_offset = if !self.media.current_lyric.is_empty() {
            self.renderer.draw_text(
                &self.media.current_lyric,
                &self.renderer.fmt_small,
                rect(p.left + 16.0, p.top + 88.0, p.right - 16.0, p.top + 108.0),
                self.accent_col(0.94 * alpha),
            );
            22.0
        } else {
            0.0
        };

        // Progress timeline bar
        let bar_y = p.top + 96.0 + lyric_offset;
        let bar_r = rect(p.left + 16.0, bar_y, p.right - 16.0, bar_y + 4.5);
        self.renderer.fill_rr(bar_r, 2.2, self.surface(0.14, 0.12, alpha));
        if self.media.duration_secs > 1.0 {
            let frac = (self.media.position_secs / self.media.duration_secs).clamp(0.0, 1.0) as f32;
            let fw = (bar_r.right - bar_r.left) * frac;
            if fw > 1.0 {
                self.renderer.fill_rr(
                    rect(bar_r.left, bar_r.top, bar_r.left + fw, bar_r.bottom),
                    2.2,
                    rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.92 * alpha),
                );
            }
            let pos_s = format_mm_ss(self.media.position_secs);
            let dur_s = format_mm_ss(self.media.duration_secs);
            self.renderer.draw_text(
                &pos_s,
                &self.renderer.fmt_small,
                rect(p.left + 16.0, bar_y + 6.0, p.left + 90.0, bar_y + 22.0),
                self.ink(0.52 * alpha),
            );
            self.renderer.draw_text(
                &dur_s,
                &self.renderer.fmt_body_right,
                rect(p.right - 90.0, bar_y + 6.0, p.right - 16.0, bar_y + 22.0),
                self.ink(0.52 * alpha),
            );
        }

        // Media transport buttons: Prev / Play-Pause / Next
        let (prev_r, play_r, next_r) = self.media_btn_rects(p);
        let prev_hov = self.hovered == Some(FlyoutHit::MediaPrev);
        let play_hov = self.hovered == Some(FlyoutHit::MediaPlayPause);
        let next_hov = self.hovered == Some(FlyoutHit::MediaNext);

        if prev_hov {
            self.renderer.fill_rr(prev_r, 16.0, self.surface(0.15, 0.10, alpha));
        }
        let pcx = (prev_r.left + prev_r.right) * 0.5;
        let pcy = (prev_r.top + prev_r.bottom) * 0.5;
        let prev_col = self.ink((if self.media.can_prev { 0.90 } else { 0.36 }) * alpha);
        self.renderer.draw_line(pcx - 5.0, pcy - 5.0, pcx - 5.0, pcy + 5.0, 1.8, prev_col);
        self.renderer.draw_line(pcx + 4.5, pcy - 5.0, pcx - 3.0, pcy, 1.8, prev_col);
        self.renderer.draw_line(pcx - 3.0, pcy, pcx + 4.5, pcy + 5.0, 1.8, prev_col);

        self.renderer.fill_rr(
            play_r,
            20.0,
            rgba(pal.accent.r, pal.accent.g, pal.accent.b, (if play_hov { 0.98 } else { 0.86 }) * alpha),
        );
        let mcx = (play_r.left + play_r.right) * 0.5;
        let mcy = (play_r.top + play_r.bottom) * 0.5;
        let white = rgba(1.0, 1.0, 1.0, 0.98 * alpha);
        if self.media.playing {
            self.renderer.fill_rr(rect(mcx - 5.0, mcy - 6.5, mcx - 1.5, mcy + 6.5), 1.2, white);
            self.renderer.fill_rr(rect(mcx + 1.5, mcy - 6.5, mcx + 5.0, mcy + 6.5), 1.2, white);
        } else {
            self.renderer.draw_line(mcx - 3.5, mcy - 6.5, mcx - 3.5, mcy + 6.5, 2.2, white);
            self.renderer.draw_line(mcx - 3.5, mcy - 6.5, mcx + 6.5, mcy, 2.2, white);
            self.renderer.draw_line(mcx + 6.5, mcy, mcx - 3.5, mcy + 6.5, 2.2, white);
        }

        if next_hov {
            self.renderer.fill_rr(next_r, 16.0, self.surface(0.15, 0.10, alpha));
        }
        let ncx = (next_r.left + next_r.right) * 0.5;
        let ncy = (next_r.top + next_r.bottom) * 0.5;
        let next_col = self.ink((if self.media.can_next { 0.90 } else { 0.36 }) * alpha);
        self.renderer.draw_line(ncx + 5.0, ncy - 5.0, ncx + 5.0, ncy + 5.0, 1.8, next_col);
        self.renderer.draw_line(ncx - 4.5, ncy - 5.0, ncx + 3.0, ncy, 1.8, next_col);
        self.renderer.draw_line(ncx + 3.0, ncy, ncx - 4.5, ncy + 5.0, 1.8, next_col);
    }

    pub(super) fn footer_two_btn_rects(&self, p: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F) {
        let gap = 8.0;
        let bw = (p.right - p.left - 28.0 - gap) * 0.5;
        let top = p.bottom - 38.0;
        let bot = p.bottom - 12.0;
        (
            rect(p.left + 14.0, top, p.left + 14.0 + bw, bot),
            rect(p.left + 14.0 + bw + gap, top, p.right - 14.0, bot),
        )
    }

    pub(super) fn draw_footer_btn(&self, r: D2D_RECT_F, label: &str, hovered: bool, alpha: f32) {
        self.renderer.fill_rr(
            r,
            9.0,
            self.surface(if hovered { 0.17 } else { 0.08 }, if hovered { 0.12 } else { 0.06 }, alpha),
        );
        self.renderer.stroke_rr(
            r,
            9.0,
            1.0,
            self.surface(if hovered { 0.24 } else { 0.12 }, if hovered { 0.18 } else { 0.11 }, alpha),
        );
        self.renderer.draw_text(
            label,
            &self.renderer.fmt_small_center,
            r,
            self.ink(0.88 * alpha),
        );
    }

    /// macOS / iOS-style tactile pill switch with spring-animated sliding thumb.
    pub(super) fn draw_toggle_pill(&self, r: D2D_RECT_F, t_raw: f32, hovered: bool, alpha: f32) {
        let t = t_raw.clamp(0.0, 1.0);
        let h = r.bottom - r.top;
        let rad = h * 0.5;
        let pal = self.pal();
        let bg = if t > 0.05 {
            rgba(
                pal.toggle_off_bg.r + (pal.accent.r - pal.toggle_off_bg.r) * t,
                pal.toggle_off_bg.g + (pal.accent.g - pal.toggle_off_bg.g) * t,
                pal.toggle_off_bg.b + (pal.accent.b - pal.toggle_off_bg.b) * t,
                (0.55 + 0.40 * t + if hovered { 0.05 } else { 0.0 }).min(0.98) * alpha,
            )
        } else {
            self.surface(if hovered { 0.28 } else { 0.20 }, if hovered { 0.26 } else { 0.18 }, alpha)
        };
        self.renderer.fill_rr(r, rad, bg);
        self.renderer.stroke_rr(
            r,
            rad,
            1.0,
            self.surface(0.18 + 0.16 * t, 0.14 + 0.12 * t, alpha),
        );
        let knob_r = h * 0.5 - 2.6;
        let kx_min = r.left + h * 0.5;
        let kx_max = r.right - h * 0.5;
        let kx = kx_min + (kx_max - kx_min) * t;
        let ky = (r.top + r.bottom) * 0.5;
        self.renderer
            .fill_circle(kx, ky, knob_r, rgba(1.0, 1.0, 1.0, 0.98 * alpha));
    }

    pub(super) fn draw_bt_rune_small(
        &self,
        cx: f32,
        cy: f32,
        col: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F,
    ) {
        let x0 = cx - 0.4;
        let w = 3.2;
        let h = 4.8;
        self.renderer.draw_line(x0, cy - h, x0, cy + h, 1.2, col);
        self.renderer
            .draw_line(x0, cy - h, x0 + w, cy - h * 0.48, 1.2, col);
        self.renderer
            .draw_line(x0 + w, cy - h * 0.48, x0 - w * 0.78, cy + h * 0.48, 1.2, col);
        self.renderer
            .draw_line(x0, cy + h, x0 + w, cy + h * 0.48, 1.2, col);
        self.renderer
            .draw_line(x0 + w, cy + h * 0.48, x0 - w * 0.78, cy - h * 0.48, 1.2, col);
    }

    pub(super) fn draw_wifi_signal_glyph(&self, cx: f32, cy: f32, signal: u8, enabled: bool, alpha: f32) {
        let oy = cy + 4.4;
        let active_col = self.ink(0.94 * alpha);
        let dim_col = self.ink(0.24 * alpha);
        let bars = if !enabled || signal == 0 {
            0
        } else if signal >= 66 {
            3
        } else if signal >= 32 {
            2
        } else {
            1
        };
        self.renderer
            .fill_circle(cx, oy - 0.5, 1.25, if bars >= 1 { active_col } else { dim_col });
        self.renderer
            .draw_arc(cx, oy, 3.8, -132.0, -48.0, 1.3, if bars >= 1 { active_col } else { dim_col });
        self.renderer
            .draw_arc(cx, oy, 6.8, -134.0, -46.0, 1.3, if bars >= 2 { active_col } else { dim_col });
        self.renderer
            .draw_arc(cx, oy, 9.8, -136.0, -44.0, 1.3, if bars >= 3 { active_col } else { dim_col });
        if !enabled {
            let d = self.pal().danger;
            self.renderer.draw_line(
                cx - 5.5,
                cy - 4.8,
                cx + 5.5,
                cy + 4.8,
                1.35,
                rgba(d.r, d.g, d.b, 0.90 * alpha),
            );
        }
    }

    // ==================== VOLUME PANEL ====================

    pub(super) fn volume_slider_rects(&self, p: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F) {
        let mute_r = rect(p.left + 16.0, p.top + 52.0, p.left + 48.0, p.top + 84.0);
        let track_r = rect(p.left + 56.0, p.top + 56.0, p.right - 16.0, p.top + 80.0);
        (mute_r, track_r)
    }

    pub(super) fn draw_volume_panel(&self, p: D2D_RECT_F, alpha: f32) {
        let pal = self.pal();
        self.renderer.draw_text(
            "声音与输出",
            &self.renderer.fmt_title,
            rect(p.left + 18.0, p.top + 14.0, p.right - 90.0, p.top + 38.0),
            self.ink(0.96 * alpha),
        );
        let vol_badge = if self.status.muted {
            "已静音".to_string()
        } else {
            format!("{}%", self.status.volume_percent)
        };
        self.renderer.draw_text(
            &vol_badge,
            &self.renderer.fmt_body_right,
            rect(p.right - 90.0, p.top + 14.0, p.right - 18.0, p.top + 38.0),
            if self.status.muted {
                rgba(pal.danger.r, pal.danger.g, pal.danger.b, 0.95 * alpha)
            } else {
                self.accent_col(0.92 * alpha)
            },
        );

        let (mute_r, track_r) = self.volume_slider_rects(p);
        let mute_bg = self.surface(
            if self.hovered == Some(FlyoutHit::MuteBtn) { 0.18 } else { 0.09 },
            if self.hovered == Some(FlyoutHit::MuteBtn) { 0.12 } else { 0.07 },
            alpha,
        );
        self.renderer.fill_rr(mute_r, 10.0, mute_bg);
        self.draw_speaker_glyph(
            (mute_r.left + mute_r.right) * 0.5,
            (mute_r.top + mute_r.bottom) * 0.5,
            self.status.muted || self.status.volume_percent == 0,
            self.status.volume_percent,
            alpha,
        );

        self.draw_glass_slider(track_r, self.vol_spring.pos, alpha);

        let sec_y = p.top + 96.0;
        self.renderer.draw_line(
            p.left + 16.0,
            sec_y,
            p.right - 16.0,
            sec_y,
            1.0,
            self.surface(0.12, 0.12, alpha),
        );
        self.renderer.draw_text(
            "输出设备",
            &self.renderer.fmt_small,
            rect(p.left + 18.0, sec_y + 8.0, p.right - 18.0, sec_y + 26.0),
            self.ink(0.58 * alpha),
        );

        let list_top = sec_y + 30.0;
        if self.audio_devices.is_empty() {
            self.renderer.draw_text(
                "未检测到活跃音频输出设备",
                &self.renderer.fmt_small,
                rect(p.left + 18.0, list_top, p.right - 18.0, list_top + 32.0),
                self.ink(0.54 * alpha),
            );
        } else {
            let max_off = self.audio_devices.len().saturating_sub(5);
            let off = self.audio_scroll_offset.min(max_off);
            for (vis_slot, dev) in self.audio_devices.iter().skip(off).take(5).enumerate() {
                let i = off + vis_slot;
                let row_y = list_top + vis_slot as f32 * 36.0;
                let row_r = rect(p.left + 12.0, row_y, p.right - 12.0, row_y + 32.0);
                let hov = self.hovered == Some(FlyoutHit::AudioDevice(i));
                if dev.is_default {
                    self.renderer.fill_rr(
                        row_r,
                        10.0,
                        rgba(
                            pal.row_active_bg.r,
                            pal.row_active_bg.g,
                            pal.row_active_bg.b,
                            (pal.row_active_bg.a + if hov { 0.08 } else { 0.0 }) * alpha,
                        ),
                    );
                    self.renderer.stroke_rr(
                        row_r,
                        10.0,
                        1.0,
                        rgba(pal.row_active_border.r, pal.row_active_border.g, pal.row_active_border.b, pal.row_active_border.a * alpha),
                    );
                } else if hov {
                    self.renderer
                        .fill_rr(row_r, 10.0, self.surface(0.11, 0.08, alpha));
                }

                let dot_x = row_r.left + 14.0;
                let dot_y = (row_r.top + row_r.bottom) * 0.5;
                if dev.is_default {
                    self.renderer
                        .fill_circle(dot_x, dot_y, 4.0, self.accent_col(0.98 * alpha));
                } else {
                    self.renderer
                        .fill_circle(dot_x, dot_y, 3.0, self.ink(0.28 * alpha));
                }

                self.renderer.draw_text(
                    &dev.name,
                    &self.renderer.fmt_body,
                    rect(row_r.left + 28.0, row_r.top, row_r.right - 12.0, row_r.bottom),
                    self.ink((if dev.is_default { 0.98 } else { 0.84 }) * alpha),
                );
            }
        }

        let foot_r = rect(p.left + 14.0, p.bottom - 38.0, p.right - 14.0, p.bottom - 12.0);
        self.draw_footer_btn(foot_r, "打开系统声音设置", self.hovered == Some(FlyoutHit::SoundSettings), alpha);
    }

    // ==================== BATTERY / POWER PANEL ====================

    pub(super) fn draw_battery_panel(&self, p: D2D_RECT_F, alpha: f32) {
        let pal = self.pal();
        self.renderer.draw_text(
            "电源与性能",
            &self.renderer.fmt_title,
            rect(p.left + 18.0, p.top + 14.0, p.right - 18.0, p.top + 38.0),
            self.ink(0.96 * alpha),
        );

        // Read-only Battery Telemetry Card with unmistakable battery cell silhouette + positive terminal nub
        // (distinct from interactive Volume / Brightness sliders!)
        let card_r = rect(p.left + 14.0, p.top + 44.0, p.right - 14.0, p.top + 90.0);
        self.renderer
            .fill_rr(card_r, 11.0, self.surface(0.075, 0.055, alpha));
        self.renderer
            .stroke_rr(card_r, 11.0, 1.0, self.surface(0.13, 0.11, alpha));

        // Left: Crisp macOS battery icon silhouette (frame + positive terminal nub + colored inner charge cell)
        let bx = card_r.left + 12.0;
        let by = (card_r.top + card_r.bottom) * 0.5;
        let bw = 38.0;
        let bh = 20.0;
        let body_r = rect(bx, by - bh * 0.5, bx + bw, by + bh * 0.5);
        let nub_r = rect(bx + bw + 1.5, by - 4.0, bx + bw + 4.2, by + 4.0);
        let outline_col = self.ink(0.55 * alpha);
        self.renderer.stroke_rr(body_r, 4.5, 1.4, outline_col);
        self.renderer.fill_rr(nub_r, 1.2, outline_col);

        let frac = if self.status.has_battery {
            (self.status.battery_percent as f32 / 100.0).clamp(0.06, 1.0)
        } else {
            1.0
        };
        let cell_col = if self.status.has_battery && self.status.battery_percent <= 20 && !self.status.charging {
            rgba(pal.danger.r, pal.danger.g, pal.danger.b, 0.94 * alpha)
        } else if self.status.has_battery && self.status.battery_percent <= 35 && !self.status.plugged_in {
            rgba(pal.amber.r, pal.amber.g, pal.amber.b, 0.94 * alpha)
        } else {
            rgba(pal.green.r, pal.green.g, pal.green.b, 0.90 * alpha)
        };
        let pad = 2.6;
        let inner_w = (bw - pad * 2.0) * frac;
        self.renderer.fill_rr(
            rect(body_r.left + pad, body_r.top + pad, body_r.left + pad + inner_w, body_r.bottom - pad),
            2.4,
            cell_col,
        );
        // Subtle lightning bolt inside battery icon when plugged in / charging
        if self.status.charging || self.status.plugged_in {
            let lcx = bx + bw * 0.5;
            let lcy = by;
            let bolt_col = rgba(1.0, 1.0, 1.0, 0.96 * alpha);
            self.renderer.draw_line(lcx + 1.5, lcy - 5.2, lcx - 2.2, lcy + 0.4, 1.6, bolt_col);
            self.renderer.draw_line(lcx - 2.2, lcy + 0.4, lcx + 1.8, lcy + 0.4, 1.6, bolt_col);
            self.renderer.draw_line(lcx + 1.8, lcy + 0.4, lcx - 1.5, lcy + 5.2, 1.6, bolt_col);
        }

        // Right: Two-line battery percentage + status readout
        let text_left = bx + bw + 14.0;
        let headline = if !self.status.has_battery {
            "交流电源".to_string()
        } else if self.status.plugged_in {
            if self.status.battery_percent >= 100 {
                format!("{}% · 已充满", self.status.battery_percent)
            } else {
                format!("{}% · 充电中", self.status.battery_percent)
            }
        } else {
            format!("{}% · 使用电池", self.status.battery_percent)
        };
        self.renderer.draw_text(
            &headline,
            &self.renderer.fmt_body,
            rect(text_left, card_r.top + 6.0, card_r.right - 10.0, card_r.top + 25.0),
            self.ink(0.96 * alpha),
        );

        let sub = if !self.status.has_battery {
            "已接通外接交流电源".to_string()
        } else if self.status.plugged_in {
            "已接通外接电源".to_string()
        } else if let Some(secs) = self.status.remaining_secs {
            let h = secs / 3600;
            let m = (secs % 3600) / 60;
            if h > 0 {
                format!("预计剩余 {} 小时 {} 分钟", h, m)
            } else {
                format!("预计剩余 {} 分钟", m.max(1))
            }
        } else if self.status.battery_saver {
            "节电模式已开启".to_string()
        } else {
            "正在估算剩余续航...".to_string()
        };
        self.renderer.draw_text(
            &sub,
            &self.renderer.fmt_small,
            rect(text_left, card_r.top + 24.0, card_r.right - 10.0, card_r.bottom - 5.0),
            self.ink(0.64 * alpha),
        );

        let sec_y = p.top + 98.0;
        self.renderer.draw_line(
            p.left + 16.0,
            sec_y,
            p.right - 16.0,
            sec_y,
            1.0,
            self.surface(0.12, 0.12, alpha),
        );
        self.renderer.draw_text(
            "电源方案",
            &self.renderer.fmt_small,
            rect(p.left + 18.0, sec_y + 8.0, p.right - 18.0, sec_y + 24.0),
            self.ink(0.58 * alpha),
        );

        let list_top = sec_y + 28.0;
        let max_off = self.power_plans.len().saturating_sub(5);
        let off = self.power_scroll_offset.min(max_off);
        for (vis_slot, plan) in self.power_plans.iter().skip(off).take(5).enumerate() {
            let i = off + vis_slot;
            let ry = list_top + vis_slot as f32 * 36.0;
            let rr = rect(p.left + 12.0, ry, p.right - 12.0, ry + 32.0);
            let hov = self.hovered == Some(FlyoutHit::PowerPlan(i));
            if plan.active {
                self.renderer.fill_rr(
                    rr,
                    10.0,
                    rgba(
                        pal.row_active_bg.r,
                        pal.row_active_bg.g,
                        pal.row_active_bg.b,
                        (pal.row_active_bg.a + if hov { 0.08 } else { 0.0 }) * alpha,
                    ),
                );
                self.renderer.stroke_rr(
                    rr,
                    10.0,
                    1.0,
                    rgba(pal.row_active_border.r, pal.row_active_border.g, pal.row_active_border.b, pal.row_active_border.a * alpha),
                );
            } else if hov {
                self.renderer
                    .fill_rr(rr, 10.0, self.surface(0.11, 0.08, alpha));
            }

            let dot_x = rr.left + 14.0;
            let dot_y = (rr.top + rr.bottom) * 0.5;
            if plan.active {
                self.renderer
                    .fill_circle(dot_x, dot_y, 4.0, self.accent_col(0.98 * alpha));
            } else {
                self.renderer
                    .fill_circle(dot_x, dot_y, 3.0, self.ink(0.28 * alpha));
            }

            self.renderer.draw_text(
                &plan.name,
                &self.renderer.fmt_body,
                rect(rr.left + 28.0, rr.top, rr.right - 12.0, rr.bottom),
                self.ink((if plan.active { 0.98 } else { 0.84 }) * alpha),
            );
        }

        // Control Center Quick Toggles: Keep Awake (Caffeine) & Do Not Disturb
        let row0_y = p.bottom - 140.0;
        let row1_y = p.bottom - 102.0;
        let row2_y = p.bottom - 66.0;
        let btn_h = 28.0;
        let gap = 8.0;
        let bw = (p.right - p.left - 28.0 - gap) * 0.5;
        let x1 = p.left + 14.0;
        let x2 = x1 + bw + gap;

        let ctrl_tiles = [
            (
                rect(x1, row0_y, x1 + bw, row0_y + 30.0),
                FlyoutHit::ActionKeepAwake,
                if self.keep_awake { "防息屏 · 已开启" } else { "防息屏" },
                self.keep_awake,
                rgba(0.92, 0.58, 0.14, 0.86 * alpha),
                rgba(1.0, 0.78, 0.36, 0.72 * alpha),
            ),
            (
                rect(x2, row0_y, x2 + bw, row0_y + 30.0),
                FlyoutHit::ActionDoNotDisturb,
                if self.do_not_disturb { "免打扰 · 已开启" } else { "免打扰" },
                self.do_not_disturb,
                rgba(0.48, 0.34, 0.88, 0.86 * alpha),
                rgba(0.76, 0.64, 1.0, 0.72 * alpha),
            ),
        ];
        for (tr, hit, lbl, active, act_bg, act_bd) in ctrl_tiles {
            let hov = self.hovered.as_ref() == Some(&hit);
            if active {
                self.renderer.fill_rr(tr, 9.0, act_bg);
                self.renderer.stroke_rr(tr, 9.0, 1.0, act_bd);
                self.renderer.draw_text(
                    lbl,
                    &self.renderer.fmt_small_center,
                    tr,
                    rgba(1.0, 1.0, 1.0, 0.98 * alpha),
                );
            } else {
                self.renderer.fill_rr(
                    tr,
                    9.0,
                    self.surface(if hov { 0.18 } else { 0.09 }, if hov { 0.12 } else { 0.06 }, alpha),
                );
                self.renderer
                    .stroke_rr(tr, 9.0, 1.0, self.surface(0.14, 0.12, alpha));
                self.renderer
                    .draw_text(lbl, &self.renderer.fmt_small_center, tr, self.ink(0.90 * alpha));
            }
        }

        let confirm_active = self.power_confirm.and_then(|(k, t)| {
            if t.elapsed().as_millis() < 3500 { Some(k) } else { None }
        });

        let restart_armed = confirm_active == Some(PowerConfirmKind::Restart);
        let shutdown_armed = confirm_active == Some(PowerConfirmKind::Shutdown);

        let buttons = [
            (rect(x1, row1_y, x1 + bw, row1_y + btn_h), FlyoutHit::ActionSleep, "睡眠", false, false),
            (rect(x2, row1_y, x2 + bw, row1_y + btn_h), FlyoutHit::ActionLock, "锁屏", false, false),
            (
                rect(x1, row2_y, x1 + bw, row2_y + btn_h),
                FlyoutHit::ActionRestart,
                if restart_armed { "确认重启?" } else { "重启" },
                restart_armed,
                false,
            ),
            (
                rect(x2, row2_y, x2 + bw, row2_y + btn_h),
                FlyoutHit::ActionShutdown,
                if shutdown_armed { "确认关机?" } else { "关机" },
                false,
                shutdown_armed,
            ),
        ];
        for (br, hit, label, is_amber, is_red) in buttons {
            let hov = self.hovered.as_ref() == Some(&hit);
            let (bg, border, txt) = if is_red {
                (
                    rgba(0.92, 0.24, 0.28, (if hov { 0.90 } else { 0.78 }) * alpha),
                    rgba(1.0, 0.56, 0.58, 0.85 * alpha),
                    rgba(1.0, 1.0, 1.0, 0.99 * alpha),
                )
            } else if is_amber {
                (
                    rgba(0.90, 0.56, 0.16, (if hov { 0.88 } else { 0.76 }) * alpha),
                    rgba(1.0, 0.78, 0.42, 0.85 * alpha),
                    rgba(1.0, 1.0, 1.0, 0.99 * alpha),
                )
            } else {
                let is_danger_idle = hit == FlyoutHit::ActionShutdown;
                (
                    self.surface(if hov { 0.18 } else { 0.09 }, if hov { 0.12 } else { 0.06 }, alpha),
                    self.surface(0.14, 0.12, alpha),
                    if is_danger_idle {
                        rgba(pal.danger.r, pal.danger.g, pal.danger.b, 0.95 * alpha)
                    } else {
                        self.ink(0.92 * alpha)
                    },
                )
            };
            self.renderer.fill_rr(br, 9.0, bg);
            self.renderer.stroke_rr(br, 9.0, 1.0, border);
            self.renderer
                .draw_text(label, &self.renderer.fmt_small_center, br, txt);
        }

        let foot_r = rect(p.left + 14.0, p.bottom - 32.0, p.right - 14.0, p.bottom - 10.0);
        self.draw_footer_btn(foot_r, "系统电源设置", self.hovered == Some(FlyoutHit::PowerSettings), alpha);
    }

    // ==================== COUNTDOWN TIMER PANEL (MINIMALIST CHRONOMETER) ====================

    // ==================== CLOCK & CALENDAR PANEL ====================

    pub(super) fn draw_clock_panel(&self, p: D2D_RECT_F, alpha: f32) {
        let pal = self.pal();
        self.renderer.draw_text(
            &self.status.time_sec_str,
            &self.renderer.fmt_hero_clock,
            rect(p.left + 16.0, p.top + 14.0, p.right - 16.0, p.top + 56.0),
            self.ink(0.98 * alpha),
        );
        self.renderer.draw_text(
            &self.status.date_full_str,
            &self.renderer.fmt_tip,
            rect(p.left + 16.0, p.top + 56.0, p.right - 16.0, p.top + 76.0),
            self.ink(0.72 * alpha),
        );

        let div_y = p.top + 84.0;
        self.renderer.draw_line(
            p.left + 16.0,
            div_y,
            p.right - 16.0,
            div_y,
            1.0,
            self.surface(0.12, 0.12, alpha),
        );

        let nav_y = div_y + 10.0;
        let month_title = format!("{}年{}月", self.cal_year, self.cal_month);
        self.renderer.draw_text(
            &month_title,
            &self.renderer.fmt_title,
            rect(p.left + 18.0, nav_y, p.left + 150.0, nav_y + 28.0),
            self.ink(0.94 * alpha),
        );

        let (prev_r, next_r, today_r) = self.calendar_nav_rects(p);
        let is_current_month =
            self.cal_year == self.status.year && self.cal_month == self.status.month;
        if !is_current_month {
            let hov = self.hovered == Some(FlyoutHit::CalToday);
            self.renderer.fill_rr(
                today_r,
                8.0,
                rgba(pal.accent.r, pal.accent.g, pal.accent.b, (if hov { 0.34 } else { 0.22 }) * alpha),
            );
            self.renderer.draw_text(
                "今天",
                &self.renderer.fmt_small_center,
                today_r,
                self.accent_col(0.96 * alpha),
            );
        }

        for (r, hit, sym) in [
            (prev_r, FlyoutHit::CalPrev, "‹"),
            (next_r, FlyoutHit::CalNext, "›"),
        ] {
            let hov = self.hovered.as_ref() == Some(&hit);
            self.renderer.fill_rr(
                r,
                8.0,
                self.surface(if hov { 0.18 } else { 0.08 }, if hov { 0.12 } else { 0.06 }, alpha),
            );
            self.renderer.draw_text(
                sym,
                &self.renderer.fmt_clock,
                r,
                self.ink(0.92 * alpha),
            );
        }

        let grid_left = p.left + 14.0;
        let cell_w = (p.right - p.left - 28.0) / 7.0;
        let wd_y = nav_y + 34.0;
        let weekdays = ["一", "二", "三", "四", "五", "六", "日"];
        for (i, w) in weekdays.iter().enumerate() {
            let cr = rect(
                grid_left + i as f32 * cell_w,
                wd_y,
                grid_left + (i + 1) as f32 * cell_w,
                wd_y + 22.0,
            );
            let col = if i >= 5 {
                self.accent_col(0.76 * alpha)
            } else {
                self.ink(0.56 * alpha)
            };
            self.renderer
                .draw_text(w, &self.renderer.fmt_small_center, cr, col);
        }

        let grid_top = wd_y + 24.0;
        let cell_h = 28.5;
        let first_wd = system_status::weekday_monday_first(self.cal_year, self.cal_month, 1);
        let days_cur = system_status::days_in_month(self.cal_year, self.cal_month);
        let (prev_y, prev_m) = if self.cal_month == 1 {
            (self.cal_year - 1, 12)
        } else {
            (self.cal_year, self.cal_month - 1)
        };
        let days_prev = system_status::days_in_month(prev_y, prev_m);

        for slot in 0..42u32 {
            let row = slot / 7;
            let col = slot % 7;
            let cx = grid_left + col as f32 * cell_w;
            let cy = grid_top + row as f32 * cell_h;
            let cr = rect(cx, cy, cx + cell_w, cy + cell_h);

            let (day_num, in_month) = if slot < first_wd {
                (days_prev - (first_wd - 1 - slot), false)
            } else if slot - first_wd < days_cur {
                (slot - first_wd + 1, true)
            } else {
                (slot - first_wd - days_cur + 1, false)
            };

            let is_today = in_month
                && self.cal_year == self.status.year
                && self.cal_month == self.status.month
                && day_num == self.status.day;

            if is_today {
                let pill = rect(cx + 5.0, cy + 2.0, cx + cell_w - 5.0, cy + cell_h - 2.0);
                self.renderer
                    .fill_rr(pill, 12.0, rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.90 * alpha));
            }

            let txt_col = if is_today {
                rgba(1.0, 1.0, 1.0, 0.99 * alpha)
            } else if in_month {
                if col >= 5 {
                    self.accent_col(0.90 * alpha)
                } else {
                    self.ink(0.90 * alpha)
                }
            } else {
                self.ink(0.28 * alpha)
            };

            let num_s = day_num.to_string();
            self.renderer
                .draw_text(&num_s, &self.renderer.fmt_small_center, cr, txt_col);
        }

        let foot_r = rect(p.left + 14.0, p.bottom - 36.0, p.right - 14.0, p.bottom - 12.0);
        self.draw_footer_btn(foot_r, "日期和时间设置", self.hovered == Some(FlyoutHit::DateSettings), alpha);
    }

    pub(super) fn calendar_nav_rects(&self, p: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F, D2D_RECT_F) {
        let nav_y = p.top + 94.0;
        let next_r = rect(p.right - 42.0, nav_y, p.right - 16.0, nav_y + 26.0);
        let prev_r = rect(next_r.left - 32.0, nav_y, next_r.left - 6.0, nav_y + 26.0);
        let today_r = rect(prev_r.left - 48.0, nav_y, prev_r.left - 8.0, nav_y + 26.0);
        (prev_r, next_r, today_r)
    }

    pub(super) fn draw_speaker_glyph(&self, cx: f32, cy: f32, muted: bool, vol: i32, alpha: f32) {
        let col = self.ink(0.92 * alpha);
        self.renderer
            .fill_rr(rect(cx - 7.0, cy - 3.0, cx - 3.0, cy + 3.0), 1.0, col);
        self.renderer
            .draw_line(cx - 3.0, cy - 3.0, cx + 1.0, cy - 6.0, 1.6, col);
        self.renderer
            .draw_line(cx + 1.0, cy - 6.0, cx + 1.0, cy + 6.0, 1.6, col);
        self.renderer
            .draw_line(cx + 1.0, cy + 6.0, cx - 3.0, cy + 3.0, 1.6, col);
        if muted {
            let d = self.pal().danger;
            let red = rgba(d.r, d.g, d.b, 0.96 * alpha);
            self.renderer
                .draw_line(cx + 3.5, cy - 3.0, cx + 8.5, cy + 3.0, 1.6, red);
            self.renderer
                .draw_line(cx + 8.5, cy - 3.0, cx + 3.5, cy + 3.0, 1.6, red);
        } else {
            self.renderer
                .draw_line(cx + 4.0, cy - 2.5, cx + 4.0, cy + 2.5, 1.5, col);
            if vol > 45 {
                self.renderer
                    .draw_line(cx + 7.0, cy - 4.5, cx + 7.0, cy + 4.5, 1.5, col);
            }
        }
    }
}
