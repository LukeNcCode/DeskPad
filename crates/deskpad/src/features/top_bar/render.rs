use super::*;

impl TopMenuBarInner {
    pub fn render_frame(&mut self) {
        self.render_frame_inner(true);
    }

    pub(super) fn render_frame_inner(&mut self, allow_recover_retry: bool) {
        if !self.visible {
            return;
        }
        self.last_render = Instant::now();
        let w = self.renderer.width_dip();
        let h = self.renderer.height_dip();
        let layout = self.compute_layout();

        self.renderer.begin_transparent_overlay_frame();

        // Delicate 1px bottom glass specular hairline separating Menu Bar from window content
        self.renderer.draw_line(
            0.0,
            h - 0.5,
            w,
            h - 0.5,
            1.0,
            self.hover_surface(0.14),
        );

        let ha = self.hover_alpha.pos.clamp(0.0, 1.0);
        let suppress_outer_hover = matches!(self.hover, Some(TopHit::Media | TopHit::Update));
        if self.hover_pill_ready
            && !suppress_outer_hover
            && ha > 0.01
            && self.hover_right.pos > self.hover_left.pos + 4.0
        {
            let pill_r = rect(
                self.hover_left.pos,
                3.0,
                self.hover_right.pos,
                (h - 3.0).max(21.0),
            );
            self.renderer
                .fill_rr(pill_r, 6.0, self.hover_surface(0.16 * ha));
            self.renderer
                .stroke_rr(pill_r, 6.0, 0.85, self.hover_surface(0.16 * ha));
        }

        // 1. Left: Crisp vector Windows 11 4-pane logo (left-click -> Windows Settings)
        self.draw_windows_logo_btn(layout.logo, self.hover == Some(TopHit::Logo));

        // 2. Left: Borderless active foreground app title (adaptive dark/light ink!)
        let name_r = rect(
            layout.app_name.left + 8.0,
            layout.app_name.top,
            layout.app_name.right - 6.0,
            layout.app_name.bottom,
        );
        let shadow_a = 0.42 * (1.0 - self.light_t.pos).clamp(0.0, 1.0);
        if shadow_a > 0.02 {
            self.renderer.draw_text(
                &self.active_app_label,
                &self.renderer.fmt_body,
                rect(name_r.left, name_r.top + 0.8, name_r.right, name_r.bottom + 0.8),
                rgba(0.0, 0.0, 0.0, shadow_a),
            );
        }
        self.renderer.draw_text(
            &self.active_app_label,
            &self.renderer.fmt_body,
            name_r,
            self.ink(0.96),
        );

        // 2.2 Left-mid: Optional live CPU / Memory / GPU usage capsule (click -> Task Manager)
        if let Some(pr) = layout.perf_btn {
            let div_x = layout.app_name.right + 4.5;
            let cy = (pr.top + pr.bottom) * 0.5;
            self.renderer.draw_line(
                div_x,
                cy - 6.0,
                div_x,
                cy + 6.0,
                1.0,
                self.hover_surface(0.22),
            );
            self.draw_perf_monitor_btn(pr, self.hover == Some(TopHit::PerfMonitor));
        }

        // 2.4 Center: Now Playing SMTC Media Capsule (click -> Media Flyout, right/middle-click -> Play/Pause)
        if let Some(mr) = layout.media_pill {
            let hovered = self.hover == Some(TopHit::Media);
            let rad = ((mr.bottom - mr.top) * 0.5).max(8.0);
            let fill = lerp_rgba(
                rgba(0.08, 0.12, 0.20, if hovered { 0.44 } else { 0.30 }),
                rgba(0.06, 0.10, 0.18, if hovered { 0.14 } else { 0.08 }),
                self.light_t.pos,
            );
            let rim = lerp_rgba(
                rgba(0.66, 0.86, 1.0, if hovered { 0.42 } else { 0.24 }),
                rgba(0.08, 0.46, 0.94, if hovered { 0.38 } else { 0.20 }),
                self.light_t.pos,
            );
            self.renderer.fill_rr(mr, rad, fill);
            self.renderer.stroke_rr(mr, rad, 0.85, rim);

            // Center the entire [equalizer icon + gap + text] group horizontally & vertically inside the pill!
            let txt = self.media_capsule_text();
            let icon_w = 8.0;
            let icon_gap = 6.0;
            let pad_x = 10.0;
            let avail_text_w = ((mr.right - mr.left) - pad_x * 2.0 - icon_w - icon_gap).max(16.0);
            let text_w = self
                .renderer
                .measure_text_width(&txt, &self.renderer.fmt_small, avail_text_w)
                .min(avail_text_w);
            let group_w = icon_w + icon_gap + text_w;
            let group_left = (mr.left + mr.right) * 0.5 - group_w * 0.5;

            let gx = group_left + icon_w * 0.5;
            let cy = (mr.top + mr.bottom) * 0.5;
            let bar_col = if self.media.playing {
                self.accent(0.96)
            } else {
                self.ink(0.55)
            };
            if self.media.playing {
                // Symmetric vertically centered 3-bar equalizer glyph
                self.renderer.fill_rr(rect(gx - 4.0, cy - 1.4, gx - 2.2, cy + 4.2), 0.9, bar_col);
                self.renderer.fill_rr(rect(gx - 0.9, cy - 4.2, gx + 0.9, cy + 4.2), 0.9, bar_col);
                self.renderer.fill_rr(rect(gx + 2.2, cy - 2.8, gx + 4.0, cy + 4.2), 0.9, bar_col);
            } else {
                self.renderer.fill_rr(rect(gx - 3.2, cy - 3.8, gx - 1.0, cy + 3.8), 0.8, bar_col);
                self.renderer.fill_rr(rect(gx + 1.0, cy - 3.8, gx + 3.2, cy + 3.8), 0.8, bar_col);
            }

            let text_left = group_left + icon_w + icon_gap;
            self.renderer.draw_text(
                &txt,
                &self.renderer.fmt_small,
                rect(text_left, mr.top, (text_left + text_w + 2.0).min(mr.right - pad_x + 2.0), mr.bottom),
                self.ink(0.92),
            );
        }

        // 2.8 Right-leading: Optional New Version / Live Update Progress Capsule
        if let (Some(ur), Some((label, is_green, progress))) =
            (layout.update_btn, self.update_pill_spec())
        {
            self.draw_update_pill(
                ur,
                &label,
                is_green,
                progress,
                self.hover == Some(TopHit::Update),
            );
        }

        // 3. Right: Tray expand chevron (`v`) — shows subtle red dot ONLY when a hidden tray app alerts!
        self.draw_tray_chevron(layout.tray_btn, self.hover == Some(TopHit::TrayToggle));

        // 4. Right: Pinned live tray icons (with real-time blank/null-HICON blink pulse + unread dot!)
        for (item, &btn_r) in self
            .pinned_tray_icons
            .iter()
            .zip(layout.pinned_trays.iter())
        {
            let cx = (btn_r.left + btn_r.right) * 0.5;
            let cy = (btn_r.top + btn_r.bottom) * 0.5;
            let icon_alpha = if item.blink_dimmed { 0.16 } else { 0.98 };
            if let Some(bmp) = self.renderer.get_icon(&item.bitmap_key()) {
                self.renderer
                    .draw_bitmap(bmp, rect(cx - 8.0, cy - 8.0, cx + 8.0, cy + 8.0), icon_alpha);
            }
            if self.alerted_tray_keys.contains(&item.pin_key) {
                let dx = cx + 7.2;
                let dy = cy - 6.0;
                self.renderer
                    .fill_circle(dx, dy, 3.6, rgba(1.0, 0.30, 0.28, 0.30));
                self.renderer
                    .fill_circle(dx, dy, 2.2, rgba(1.0, 0.26, 0.24, 0.98));
            }
        }

        // 4.5 Right: Optional active Keep-Awake (coffee cup) & Do-Not-Disturb (crescent moon) badges
        if let Some(ar) = layout.awake_btn {
            self.draw_keep_awake_btn(ar, self.hover == Some(TopHit::KeepAwake));
        }
        if let Some(dr) = layout.dnd_btn {
            self.draw_dnd_btn(dr, self.hover == Some(TopHit::DoNotDisturb));
        }

        // 5. Right: Bluetooth status rune
        self.draw_bluetooth_btn(layout.bt_btn, self.hover == Some(TopHit::Bluetooth));

        // 6. Right: Network / Wi-Fi status icon
        self.draw_network_btn(layout.net_btn, self.hover == Some(TopHit::Network));

        // 6.5 Right: Screen Brightness Sun icon (laptop WMI + external DDC/CI)
        if let Some(br) = layout.bright_btn {
            self.draw_brightness_btn(br, self.hover == Some(TopHit::Brightness));
        }

        // 7. Right: Volume icon
        self.draw_volume_btn(layout.vol_btn, self.hover == Some(TopHit::Volume));

        // 8. Right: Battery + percentage (or Power glyph on desktop PCs)
        self.draw_battery_or_power_btn(layout.bat_btn, self.hover == Some(TopHit::Battery));

        // 9. Right: Date + Time
        self.draw_clock_btn(layout.clock_btn);

        // 10. Far right: Show Desktop icon
        self.draw_show_desktop_btn(layout.desktop_btn, self.hover == Some(TopHit::ShowDesktop));

        // Bounded GPU device-lost auto-recovery (at most 1 retry — never unbounded recursion!)
        if self.renderer.end_frame() {
            for it in &self.pinned_tray_icons {
                if let Some(ref px) = it.pixels {
                    self.renderer.set_icon(&it.bitmap_key(), px);
                }
            }
            apply_dwm_topbar_glass(self.hwnd, self.light_theme);
            if allow_recover_retry {
                self.render_frame_inner(false);
            }
        }
    }

    /// Live CPU / Memory / GPU telemetry capsule with fixed non-jittering slots & load micro-bars.
    pub(super) fn draw_perf_monitor_btn(&self, r: D2D_RECT_F, hovered: bool) {
        let pad_x = 6.0;
        let gap = 5.0;
        let slot_w = ((r.right - r.left - pad_x * 2.0 - gap * 2.0) / 3.0).max(40.0);

        let cpu_val = if self.perf.ready {
            Some(self.perf.cpu_percent)
        } else {
            None
        };
        let mem_val = if self.perf.ready {
            Some(self.perf.mem_percent)
        } else {
            None
        };
        let gpu_val = if self.perf.ready {
            self.perf.gpu_percent
        } else {
            None
        };

        let metrics = [
            (
                "CPU",
                cpu_val,
                rgba(0.36, 0.78, 1.0, 0.92),
                rgba(0.06, 0.48, 0.94, 0.88),
            ),
            (
                "内存",
                mem_val,
                rgba(0.32, 0.88, 0.64, 0.92),
                rgba(0.06, 0.62, 0.38, 0.88),
            ),
            (
                "GPU",
                gpu_val,
                rgba(0.74, 0.58, 1.0, 0.92),
                rgba(0.48, 0.28, 0.90, 0.88),
            ),
        ];

        let text_top = r.top;
        let text_bot = (r.bottom - 3.6).max(text_top + 14.0);
        let bar_top = (r.bottom - 3.0).max(text_bot);
        let bar_bot = (r.bottom - 1.2).max(bar_top + 1.4);
        let bar_rad = (bar_bot - bar_top) * 0.5;

        for (i, (label, val_opt, dark_col, light_col)) in metrics.iter().enumerate() {
            let sx0 = r.left + pad_x + i as f32 * (slot_w + gap);
            let sx1 = sx0 + slot_w;
            let val_txt = match val_opt {
                Some(v) => format!("{}%", v),
                None => "--".to_string(),
            };

            let lbl_w = self
                .renderer
                .measure_text_width(label, &self.renderer.fmt_small, slot_w)
                .min(slot_w * 0.55);
            let val_w = self
                .renderer
                .measure_text_width(&val_txt, &self.renderer.fmt_small, slot_w)
                .min(slot_w * 0.55);
            let inner_gap = 2.5;
            let total_w = (lbl_w + inner_gap + val_w).min(slot_w);
            let tx0 = (sx0 + sx1) * 0.5 - total_w * 0.5;

            let (val_col, bar_col) = match val_opt {
                Some(v) if *v >= 85 => {
                    let c = lerp_rgba(
                        rgba(1.0, 0.40, 0.38, 0.98),
                        rgba(0.84, 0.16, 0.16, 0.98),
                        self.light_t.pos,
                    );
                    (c, c)
                }
                Some(v) if *v >= 65 => {
                    let c = lerp_rgba(
                        rgba(1.0, 0.76, 0.28, 0.98),
                        rgba(0.82, 0.44, 0.02, 0.98),
                        self.light_t.pos,
                    );
                    (c, c)
                }
                _ => (
                    self.ink(if hovered { 0.98 } else { 0.92 }),
                    lerp_rgba(*dark_col, *light_col, self.light_t.pos),
                ),
            };

            self.renderer.draw_text(
                label,
                &self.renderer.fmt_small,
                rect(tx0, text_top, tx0 + lbl_w + 1.5, text_bot),
                self.ink(if hovered { 0.72 } else { 0.56 }),
            );
            self.renderer.draw_text(
                &val_txt,
                &self.renderer.fmt_small,
                rect(tx0 + lbl_w + inner_gap, text_top, sx1 + 1.5, text_bot),
                val_col,
            );

            // Delicate bottom micro-progress bar showing utilization at a glance
            let bx0 = sx0 + 4.0;
            let bx1 = (sx1 - 4.0).max(bx0 + 8.0);
            self.renderer
                .fill_rr(rect(bx0, bar_top, bx1, bar_bot), bar_rad, self.hover_surface(0.15));
            if let Some(v) = val_opt {
                if *v > 0 {
                    let fill_w = ((bx1 - bx0) * (*v as f32 / 100.0)).clamp(2.4, bx1 - bx0);
                    self.renderer
                        .fill_rr(rect(bx0, bar_top, bx0 + fill_w, bar_bot), bar_rad, bar_col);
                }
            }
        }
    }

    /// Crisp vector Windows 11 4-pane logo centered cleanly inside the left button.
    pub(super) fn draw_windows_logo_btn(&self, r: D2D_RECT_F, hovered: bool) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let tile = 5.7;
        let gap = 1.6;
        let half = tile + gap * 0.5;

        let (c_tl, c_tr, c_bl, c_br) = if hovered {
            (
                rgba(0.28, 0.68, 1.0, 0.99),
                rgba(0.18, 0.58, 0.98, 0.99),
                rgba(0.16, 0.54, 0.96, 0.99),
                rgba(0.10, 0.46, 0.94, 0.99),
            )
        } else {
            let w = self.ink(0.93);
            (w, w, w, w)
        };

        self.renderer
            .fill_rr(rect(cx - half, cy - half, cx - gap * 0.5, cy - gap * 0.5), 1.1, c_tl);
        self.renderer
            .fill_rr(rect(cx + gap * 0.5, cy - half, cx + half, cy - gap * 0.5), 1.1, c_tr);
        self.renderer
            .fill_rr(rect(cx - half, cy + gap * 0.5, cx - gap * 0.5, cy + half), 1.1, c_bl);
        self.renderer
            .fill_rr(rect(cx + gap * 0.5, cy + gap * 0.5, cx + half, cy + half), 1.1, c_br);
    }

    pub(super) fn draw_update_pill(
        &self,
        r: D2D_RECT_F,
        label: &str,
        is_green: bool,
        progress: Option<f32>,
        hovered: bool,
    ) {
        let rad = ((r.bottom - r.top) * 0.5).max(8.0);
        let (fill_dark, fill_light, rim_dark, rim_light, accent_dark, accent_light) = if is_green {
            (
                rgba(0.14, 0.72, 0.44, if hovered { 0.36 } else { 0.24 }),
                rgba(0.08, 0.58, 0.34, if hovered { 0.22 } else { 0.14 }),
                rgba(0.36, 0.94, 0.64, if hovered { 0.78 } else { 0.50 }),
                rgba(0.06, 0.54, 0.30, if hovered { 0.58 } else { 0.34 }),
                rgba(0.46, 0.96, 0.68, 0.98),
                rgba(0.04, 0.48, 0.26, 0.98),
            )
        } else {
            (
                rgba(0.18, 0.54, 1.0, if hovered { 0.36 } else { 0.24 }),
                rgba(0.06, 0.46, 0.94, if hovered { 0.20 } else { 0.12 }),
                rgba(0.46, 0.78, 1.0, if hovered { 0.78 } else { 0.50 }),
                rgba(0.06, 0.46, 0.94, if hovered { 0.58 } else { 0.34 }),
                rgba(0.56, 0.84, 1.0, 0.98),
                rgba(0.04, 0.40, 0.88, 0.98),
            )
        };
        let fill = lerp_rgba(fill_dark, fill_light, self.light_t.pos);
        let rim = lerp_rgba(rim_dark, rim_light, self.light_t.pos);
        let accent = lerp_rgba(accent_dark, accent_light, self.light_t.pos);
        let txt_col = lerp_rgba(
            rgba(0.96, 0.98, 1.0, if hovered { 1.0 } else { 0.94 }),
            accent_light,
            self.light_t.pos,
        );

        self.renderer.fill_rr(r, rad, fill);
        if let Some(frac) = progress {
            let prog_w = ((r.right - r.left) * frac.clamp(0.0, 1.0)).max(rad);
            let prog_col = lerp_rgba(
                rgba(0.28, 0.66, 1.0, 0.32),
                rgba(0.06, 0.46, 0.94, 0.20),
                self.light_t.pos,
            );
            self.renderer.push_clip(rect(r.left, r.top, (r.left + prog_w).min(r.right), r.bottom));
            self.renderer.fill_rr(r, rad, prog_col);
            self.renderer.pop_clip();
        }
        self.renderer.stroke_rr(r, rad, 0.9, rim);

        // Crisp downward download arrow (available/downloading) or upward install arrow (ready)
        let cy = (r.top + r.bottom) * 0.5;
        let ix = r.left + 13.0;
        if is_green {
            self.renderer.draw_line(ix, cy + 4.0, ix, cy - 3.6, 1.45, accent);
            self.renderer.draw_line(ix - 3.0, cy - 0.8, ix, cy - 3.8, 1.45, accent);
            self.renderer.draw_line(ix + 3.0, cy - 0.8, ix, cy - 3.8, 1.45, accent);
        } else {
            self.renderer.draw_line(ix, cy - 4.0, ix, cy + 2.8, 1.45, accent);
            self.renderer.draw_line(ix - 2.9, cy + 0.1, ix, cy + 3.0, 1.45, accent);
            self.renderer.draw_line(ix + 2.9, cy + 0.1, ix, cy + 3.0, 1.45, accent);
            self.renderer.draw_line(ix - 3.6, cy + 4.8, ix + 3.6, cy + 4.8, 1.25, accent);
        }

        self.renderer.draw_text(
            label,
            &self.renderer.fmt_small,
            rect(ix + 7.5, r.top, r.right - 7.0, r.bottom),
            txt_col,
        );
    }

    pub(super) fn draw_tray_chevron(&self, r: D2D_RECT_F, hovered: bool) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let col = self.ink(if hovered { 0.98 } else { 0.80 });
        self.renderer
            .draw_line(cx - 4.0, cy - 2.0, cx, cy + 2.0, 1.5, col);
        self.renderer
            .draw_line(cx, cy + 2.0, cx + 4.0, cy - 2.0, 1.5, col);
        if self.tray_has_hidden_alert {
            // Subtle macOS coral-red indicator dot signaling an unread message inside the collapsed tray
            let dx = cx + 6.0;
            let dy = cy - 4.4;
            self.renderer
                .fill_circle(dx, dy, 4.0, rgba(1.0, 0.32, 0.30, 0.28));
            self.renderer
                .fill_circle(dx, dy, 2.4, rgba(1.0, 0.30, 0.28, 0.98));
        } else if self.tray_count > 0 && !hovered {
            self.renderer
                .fill_circle(cx, r.bottom - 2.5, 1.2, self.accent(0.76));
        }
    }

    pub(super) fn draw_keep_awake_btn(&self, r: D2D_RECT_F, hovered: bool) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5 + 1.0;
        let col = if self.light_theme {
            rgba(0.80, 0.44, 0.04, if hovered { 1.0 } else { 0.92 })
        } else {
            rgba(1.0, 0.78, 0.34, if hovered { 1.0 } else { 0.94 })
        };
        // Minimalist coffee cup + handle + rising steam wisps
        self.renderer
            .stroke_rr(rect(cx - 5.2, cy - 3.0, cx + 3.2, cy + 4.8), 2.2, 1.35, col);
        self.renderer
            .draw_arc(cx + 3.4, cy + 0.8, 2.3, -90.0, 90.0, 1.3, col);
        self.renderer
            .draw_line(cx - 2.4, cy - 5.2, cx - 2.4, cy - 7.4, 1.2, col);
        self.renderer
            .draw_line(cx + 0.6, cy - 5.2, cx + 0.6, cy - 7.4, 1.2, col);
    }

    pub(super) fn draw_dnd_btn(&self, r: D2D_RECT_F, hovered: bool) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let col = if self.light_theme {
            rgba(0.38, 0.24, 0.84, if hovered { 1.0 } else { 0.92 })
        } else {
            rgba(0.76, 0.66, 1.0, if hovered { 1.0 } else { 0.94 })
        };
        // Crisp crescent moon glyph
        self.renderer.draw_arc(cx, cy, 5.4, 35.0, 295.0, 1.55, col);
        self.renderer.draw_arc(cx + 2.4, cy - 1.6, 3.8, 70.0, 255.0, 1.45, col);
    }

    pub(super) fn draw_bluetooth_btn(&self, r: D2D_RECT_F, hovered: bool) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let enabled = self.conn.bt_enabled;
        let col = if enabled {
            self.ink(if hovered { 0.99 } else { 0.90 })
        } else {
            self.ink(if hovered { 0.72 } else { 0.42 })
        };

        let x0 = cx - 0.5;
        let w = 4.2;
        let h = 6.2;
        self.renderer.draw_line(x0, cy - h, x0, cy + h, 1.35, col);
        self.renderer
            .draw_line(x0, cy - h, x0 + w, cy - h * 0.48, 1.35, col);
        self.renderer
            .draw_line(x0 + w, cy - h * 0.48, x0 - w * 0.82, cy + h * 0.48, 1.35, col);
        self.renderer
            .draw_line(x0, cy + h, x0 + w, cy + h * 0.48, 1.35, col);
        self.renderer
            .draw_line(x0 + w, cy + h * 0.48, x0 - w * 0.82, cy - h * 0.48, 1.35, col);

        if enabled && self.conn.bt_connected_count > 0 {
            self.renderer
                .fill_circle(cx + 5.8, cy + 4.4, 2.0, self.accent(0.98));
        }
    }

    pub(super) fn draw_network_btn(&self, r: D2D_RECT_F, hovered: bool) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;

        if self.conn.ethernet_connected && !self.conn.wifi_connected {
            let col = self.ink(if hovered { 0.99 } else { 0.90 });
            self.renderer
                .stroke_rr(rect(cx - 6.2, cy - 5.2, cx + 6.2, cy + 2.6), 1.8, 1.3, col);
            self.renderer
                .draw_line(cx, cy + 2.6, cx, cy + 5.4, 1.35, col);
            self.renderer
                .draw_line(cx - 4.2, cy + 5.4, cx + 4.2, cy + 5.4, 1.35, col);
            return;
        }

        let origin_y = cy + 4.6;
        let active_col = self.ink(if hovered { 0.99 } else { 0.90 });
        let dim_col = self.ink(if hovered { 0.44 } else { 0.28 });

        let bars: u8 = if self.conn.wifi_connected {
            if self.conn.wifi_signal >= 66 {
                3
            } else if self.conn.wifi_signal >= 32 {
                2
            } else {
                1
            }
        } else {
            0
        };

        self.renderer
            .fill_circle(cx, origin_y - 0.5, 1.35, if bars >= 1 { active_col } else { dim_col });
        self.renderer.draw_arc(
            cx,
            origin_y,
            4.2,
            -132.0,
            -48.0,
            1.35,
            if bars >= 1 { active_col } else { dim_col },
        );
        self.renderer.draw_arc(
            cx,
            origin_y,
            7.4,
            -134.0,
            -46.0,
            1.35,
            if bars >= 2 { active_col } else { dim_col },
        );
        self.renderer.draw_arc(
            cx,
            origin_y,
            10.6,
            -136.0,
            -44.0,
            1.35,
            if bars >= 3 { active_col } else { dim_col },
        );

        if !self.conn.wifi_enabled && !self.conn.wifi_connected {
            self.renderer.draw_line(
                cx - 6.0,
                cy - 5.2,
                cx + 6.0,
                cy + 5.2,
                1.4,
                rgba(0.95, 0.34, 0.36, 0.92),
            );
        }
    }

    pub(super) fn draw_brightness_btn(&self, r: D2D_RECT_F, hovered: bool) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let col = self.ink(if hovered { 0.99 } else { 0.88 });
        self.renderer.fill_circle(cx, cy, 2.7, col);
        let ray_len = 1.6 + (self.brightness_percent as f32 / 100.0) * 1.0;
        for k in 0..8 {
            let ang = (k as f32) * std::f32::consts::FRAC_PI_4;
            let (s, c) = ang.sin_cos();
            self.renderer.draw_line(
                cx + c * 4.5,
                cy + s * 4.5,
                cx + c * (4.5 + ray_len),
                cy + s * (4.5 + ray_len),
                1.25,
                col,
            );
        }
    }

    pub(super) fn draw_volume_btn(&self, r: D2D_RECT_F, hovered: bool) {
        // Optically center the full drawn speaker + active sound waves (or mute X) inside `r`
        let right_extent = if self.status.muted || self.status.volume_percent == 0 {
            8.5
        } else if self.status.volume_percent > 45 {
            7.2
        } else {
            4.5
        };
        let left_extent = -5.5;
        let cx = (r.left + r.right) * 0.5 - (left_extent + right_extent) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let col = self.ink(if hovered { 0.98 } else { 0.88 });
        self.renderer
            .fill_rr(rect(cx - 5.5, cy - 2.5, cx - 2.0, cy + 2.5), 0.8, col);
        self.renderer
            .draw_line(cx - 2.0, cy - 2.5, cx + 1.5, cy - 5.2, 1.5, col);
        self.renderer
            .draw_line(cx + 1.5, cy - 5.2, cx + 1.5, cy + 5.2, 1.5, col);
        self.renderer
            .draw_line(cx + 1.5, cy + 5.2, cx - 2.0, cy + 2.5, 1.5, col);

        if self.status.muted || self.status.volume_percent == 0 {
            let red = rgba(0.95, 0.34, 0.36, 0.95);
            self.renderer
                .draw_line(cx + 4.0, cy - 2.8, cx + 8.5, cy + 2.8, 1.5, red);
            self.renderer
                .draw_line(cx + 8.5, cy - 2.8, cx + 4.0, cy + 2.8, 1.5, red);
        } else {
            self.renderer
                .draw_line(cx + 4.5, cy - 2.2, cx + 4.5, cy + 2.2, 1.4, col);
            if self.status.volume_percent > 45 {
                self.renderer
                    .draw_line(cx + 7.2, cy - 4.0, cx + 7.2, cy + 4.0, 1.4, col);
            }
        }
    }

    pub(super) fn draw_battery_or_power_btn(&self, r: D2D_RECT_F, hovered: bool) {
        let col = self.ink(if hovered { 0.98 } else { 0.88 });
        if self.status.has_battery {
            let pct_txt = format!("{}%", self.status.battery_percent);
            let pct_w = self
                .renderer
                .measure_text_width(&pct_txt, &self.renderer.fmt_small_center, 44.0);
            let gap = 5.0;
            let icon_w = 17.5; // body (15.0) + nub gap (0.5) + nub (2.0)
            let group_w = pct_w + gap + icon_w;
            let group_left = (r.left + r.right) * 0.5 - group_w * 0.5;

            let txt_r = rect(group_left, r.top, group_left + pct_w, r.bottom);
            self.renderer.draw_text(
                &pct_txt,
                &self.renderer.fmt_small_center,
                txt_r,
                self.ink(0.92),
            );
            let body_left = group_left + pct_w + gap;
            let cy = (r.top + r.bottom) * 0.5;
            let body = rect(body_left, cy - 4.5, body_left + 15.0, cy + 4.5);
            self.renderer.stroke_rr(body, 2.0, 1.25, col);
            self.renderer
                .fill_rr(rect(body.right + 0.5, cy - 1.8, body.right + 2.3, cy + 1.8), 0.7, col);
            let fill_w = (11.5 * (self.status.battery_percent as f32 / 100.0)).max(1.5);
            let fill_col = if self.status.charging {
                lerp_rgba(
                    rgba(0.40, 0.95, 0.58, 0.96),
                    rgba(0.10, 0.68, 0.34, 0.96),
                    self.light_t.pos,
                )
            } else if self.status.battery_percent <= 20 {
                rgba(0.96, 0.32, 0.34, 0.96)
            } else {
                col
            };
            self.renderer.fill_rr(
                rect(body.left + 1.7, cy - 2.6, body.left + 1.7 + fill_w, cy + 2.6),
                0.8,
                fill_col,
            );
        } else {
            let cx = (r.left + r.right) * 0.5;
            let cy = (r.top + r.bottom) * 0.5;
            self.renderer
                .stroke_rr(rect(cx - 5.5, cy - 5.5, cx + 5.5, cy + 5.5), 5.5, 1.4, col);
            self.renderer
                .draw_line(cx, cy - 6.5, cx, cy - 1.0, 1.6, col);
        }
    }

    pub(super) fn draw_clock_btn(&self, r: D2D_RECT_F) {
        let text = format!("{}  {}", self.status.date_str, self.status.time_str);
        let shadow_a = 0.40 * (1.0 - self.light_t.pos).clamp(0.0, 1.0);
        if shadow_a > 0.02 {
            self.renderer.draw_text(
                &text,
                &self.renderer.fmt_small_center,
                rect(r.left, r.top + 0.8, r.right, r.bottom + 0.8),
                rgba(0.0, 0.0, 0.0, shadow_a),
            );
        }
        self.renderer.draw_text(
            &text,
            &self.renderer.fmt_small_center,
            r,
            self.ink(0.96),
        );
    }

    pub(super) fn draw_show_desktop_btn(&self, r: D2D_RECT_F, hovered: bool) {
        let cy = (r.top + r.bottom) * 0.5;
        self.renderer.draw_line(
            r.left - 4.0,
            cy - 6.0,
            r.left - 4.0,
            cy + 6.0,
            1.0,
            self.ink(0.20),
        );
        let cx = (r.left + r.right) * 0.5;
        let col = self.ink(if hovered { 0.98 } else { 0.86 });
        self.renderer
            .stroke_rr(rect(cx - 6.5, cy - 4.6, cx + 6.5, cy + 4.6), 2.0, 1.25, col);
        self.renderer
            .draw_line(cx - 3.5, cy + 2.0, cx + 3.5, cy + 2.0, 1.35, col);
    }
}
