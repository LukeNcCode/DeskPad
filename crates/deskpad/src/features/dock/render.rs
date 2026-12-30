use super::*;

impl LiquidGlassDockInner {
    pub(super) fn sync_cursor_sweep_from_point(&mut self, pt: POINT) -> bool {
        let scale = (self.dpi / 96.0).max(0.5);
        let cx = (pt.x - self.win_left_px) as f32 / scale;
        let cy = (pt.y - self.win_top_px) as f32 / scale;
        let layout = self.compute_layout(0.0);
        let (_, target) = dock_cursor_proximity((cx, cy), layout.pill, self.pill_radius_dip());

        let prev_pos = self.mouse_dip;
        let moved = (cx - prev_pos.0).hypot(cy - prev_pos.1) > 0.75;
        if target > 0.0025 {
            if self.mouse_glow <= 0.003 {
                // Waking from zero: place the light right at the cursor so it blooms in place
                self.mouse_glow_pos = (cx, cy);
            }
            self.mouse_dip = (cx, cy);
            self.mouse_glow_target = target;
            if moved {
                self.mouse_sweep_active_until = Some(Instant::now() + Duration::from_millis(180));
            }
            moved
                || (self.mouse_glow_target - self.mouse_glow).abs() > 0.003
                || (self.mouse_dip.0 - self.mouse_glow_pos.0)
                    .hypot(self.mouse_dip.1 - self.mouse_glow_pos.1)
                    > 0.5
        } else {
            // Keep `mouse_glow_pos` in place so fade-out dissolves smoothly without jumping!
            self.mouse_glow_target = 0.0;
            self.mouse_glow > 0.0025
        }
    }

    pub(super) fn render_frame(&mut self) {
        if self.vis == DockVisibility::Hidden || self.vis == DockVisibility::Arming {
            return;
        }
        self.needs_render = false;
        self.last_render = Instant::now();
        // Belt-and-suspenders: guarantee built-in Finder & Trash GPU bitmaps exist BEFORE BeginDraw
        if self.config.show_dock_finder {
            self.ensure_finder_icon_loaded();
        }
        if self.config.show_dock_trash {
            self.ensure_trash_icons_loaded();
        }
        // Always draw resting Dock at slide_y=0, alpha=1; hardware DComp handles slide-in/out!
        let alpha = 1.0f32;
        let layout = self.compute_layout(0.0);

        // Pass 1: Real-time HLSL Liquid Glass Refraction + Dispersion + Specular capsule
        // (Smoothly blends between Crystal Clear and Obsidian Smoked Dark Glass via `dock_dark_t`)
        let dark_t = self.dock_dark_t.pos.clamp(0.0, 1.0);
        self.renderer.begin_liquid_glass_frame_with_glow_and_dark(
            layout.pill,
            self.pill_radius_dip(),
            alpha,
            self.mouse_glow_pos,
            self.mouse_glow,
            dark_t,
        );

        // Pass 2: Direct2D foreground icons, indicators & minimalist status zone
        // 1. Leftmost DeskPad Launchpad icon
        self.draw_dock_icon(
            "sys:launchpad",
            layout.launchpad,
            self.launchpad_hover.pos.clamp(0.0, 1.15),
            0.0,
            false,
            false,
            false,
            false,
            alpha,
            1.0,
        );

        // 1.5 Built-in divider after Launchpad (hoverable, right-click removable, draggable into apps or upward to delete!)
        let mut cue_badge: Option<(f32, f32, &'static str, bool)> = None; // (cx, y, label, is_danger)
        if let Some(lp_div) = layout.launchpad_divider {
            let mut draw_r = lp_div;
            let mut div_alpha = alpha;
            if let Some(ref drag) = self.drag {
                if drag.active && drag.kind == (DockDragKind::BuiltinDivider { is_launchpad: true }) {
                    let dx = drag.cur_x - drag.start_x;
                    draw_r.left += dx;
                    draw_r.right += dx;
                    if drag.detaching {
                        let lift = (drag.start_y - drag.cur_y).clamp(24.0, 48.0);
                        draw_r.top -= lift * 0.62;
                        draw_r.bottom -= lift * 0.62;
                        div_alpha = alpha * 0.56;
                        cue_badge = Some((
                            (draw_r.left + draw_r.right) * 0.5,
                            (draw_r.top - 6.0).max(16.0),
                            "松手删除竖条",
                            true,
                        ));
                    }
                }
            }
            self.draw_custom_divider(
                draw_r,
                layout.pill,
                self.launchpad_div_hover.pos.clamp(0.0, 1.15),
                div_alpha,
            );
        }

        // 2. Pinned & Running Apps + Custom Category Dividers (all draggable, including unpinned running apps!)
        for (idx, (app, &slot)) in self.apps.iter().zip(layout.apps.iter()).enumerate() {
            let mut draw_slot = slot;
            let mut icon_alpha = alpha;
            let mut icon_scale = 1.0f32;
            if let Some(ref drag) = self.drag {
                if drag.active
                    && matches!(drag.kind, DockDragKind::PinnedSlot | DockDragKind::UnpinnedApp)
                    && drag.slot_idx == idx
                {
                    let dx = drag.cur_x - drag.start_x;
                    draw_slot.left += dx;
                    draw_slot.right += dx;
                    if drag.kind == DockDragKind::PinnedSlot && drag.detaching {
                        let lift = (drag.start_y - drag.cur_y).clamp(24.0, 48.0);
                        draw_slot.top -= lift * 0.62;
                        draw_slot.bottom -= lift * 0.62;
                        icon_alpha = alpha * 0.56;
                        icon_scale = 0.84;
                        cue_badge = Some((
                            (draw_slot.left + draw_slot.right) * 0.5,
                            (draw_slot.top - 6.0).max(16.0),
                            if app.is_separator { "松手删除竖条" } else { "松手取消固定" },
                            true,
                        ));
                    } else if drag.kind == DockDragKind::UnpinnedApp
                        && self.is_unpinned_drag_pinning(drag)
                    {
                        cue_badge = Some((
                            (draw_slot.left + draw_slot.right) * 0.5,
                            (draw_slot.top - 6.0).max(16.0),
                            "松手固定到此位置",
                            false,
                        ));
                    }
                }
            }
            if app.is_separator {
                self.draw_custom_divider(
                    draw_slot,
                    layout.pill,
                    app.hover.pos.clamp(0.0, 1.15),
                    icon_alpha,
                );
            } else {
                let is_running =
                    !app.windows.is_empty() || self.find_matching_tray_icon(app).is_some();
                self.draw_dock_icon(
                    &app.key,
                    draw_slot,
                    app.hover.pos.clamp(0.0, 1.15),
                    app.bounce_t,
                    app.bounce_launch,
                    is_running,
                    app.is_foreground,
                    self.app_has_unread_alert(app),
                    icon_alpha,
                    icon_scale,
                );
            }
        }

        // 2.2 Auto-appearing macOS Transient Running Apps Divider (separates pinned groups from temp running apps!)
        if let Some(rd) = layout.running_divider {
            self.draw_running_divider(
                rd,
                layout.pill,
                self.running_div_hover.pos.clamp(0.0, 1.15),
                alpha,
            );
        }

        // 2.5 Rightmost macOS Recycle Bin (Trash) + optional interactive built-in divider
        if let Some(td) = layout.trash_divider {
            let mut draw_r = td;
            let mut div_alpha = alpha;
            if let Some(ref drag) = self.drag {
                if drag.active && drag.kind == (DockDragKind::BuiltinDivider { is_launchpad: false }) {
                    let dx = drag.cur_x - drag.start_x;
                    draw_r.left += dx;
                    draw_r.right += dx;
                    if drag.detaching {
                        let lift = (drag.start_y - drag.cur_y).clamp(24.0, 48.0);
                        draw_r.top -= lift * 0.62;
                        draw_r.bottom -= lift * 0.62;
                        div_alpha = alpha * 0.56;
                        cue_badge = Some((
                            (draw_r.left + draw_r.right) * 0.5,
                            (draw_r.top - 6.0).max(16.0),
                            "松手删除竖条",
                            true,
                        ));
                    }
                }
            }
            self.draw_custom_divider(
                draw_r,
                layout.pill,
                self.trash_div_hover.pos.clamp(0.0, 1.15),
                div_alpha,
            );
        }
        if let Some(fr) = layout.finder {
            self.draw_dock_icon(
                "sys:finder",
                fr,
                self.finder_hover.pos.clamp(0.0, 1.15),
                self.finder_bounce_t,
                self.finder_bounce_launch,
                !self.finder_windows.is_empty(),
                self.finder_is_foreground,
                false,
                alpha,
                1.0,
            );
        }
        if let Some(tr) = layout.trash {
            let trash_key = if self.trash_status.is_empty() {
                "sys:trash_empty"
            } else {
                "sys:trash_full"
            };
            self.draw_dock_icon(
                trash_key,
                tr,
                self.trash_hover.pos.clamp(0.0, 1.15),
                self.trash_bounce_t,
                false,
                false,
                false,
                false,
                alpha,
                1.0,
            );
        }

        // 3. Inline System Status Zone (ONLY rendered when Top Menu Bar is disabled; otherwise Dock is a pure macOS App Dock!)
        if self.shows_inline_status() {
            self.draw_divider(layout.divider2_x, layout.pill, alpha);
            self.draw_tray_button(layout.tray_btn, self.hover == Some(HitZone::TrayPeek), alpha);
            for (i, (item, &btn_r)) in self
                .pinned_tray_icons
                .iter()
                .zip(layout.pinned_tray_btns.iter())
                .enumerate()
            {
                self.draw_pinned_tray_button(
                    item,
                    btn_r,
                    self.hover == Some(HitZone::PinnedTray(i)),
                    alpha,
                );
            }
            self.draw_volume_button(layout.vol_btn, self.hover == Some(HitZone::Volume), alpha);
            if let Some(bat_r) = layout.bat_btn {
                self.draw_battery_button(bat_r, self.hover == Some(HitZone::Battery), alpha);
            }
            self.draw_clock_button(layout.clock_btn, self.hover == Some(HitZone::Clock), alpha);
            self.draw_show_desktop_button(
                layout.desktop_btn,
                self.hover == Some(HitZone::ShowDesktop),
                alpha,
            );
        }

        // 3.5 Drag cue badge ("松手取消固定" / "松手删除竖条" / "松手固定到此位置")
        if let Some((bx, by, badge_txt, is_danger)) = cue_badge {
            let bw = if is_danger { 104.0 } else { 118.0 };
            let bh = 23.0;
            let cw = self.renderer.width_dip();
            let left = (bx - bw * 0.5).clamp(6.0, (cw - bw - 6.0).max(6.0));
            let top = (by - bh).max(3.0);
            let br = rect(left, top, left + bw, top + bh);
            let (bg, rim) = if is_danger {
                (
                    rgba(0.86, 0.20, 0.24, 0.88 * alpha),
                    rgba(1.0, 0.64, 0.66, 0.62 * alpha),
                )
            } else {
                (
                    rgba(0.14, 0.48, 0.92, 0.90 * alpha),
                    rgba(0.62, 0.84, 1.0, 0.68 * alpha),
                )
            };
            self.renderer.fill_rr(br, 11.5, bg);
            self.renderer.stroke_rr(br, 11.5, 1.0, rim);
            self.renderer.draw_text(
                badge_txt,
                &self.renderer.fmt_small_center,
                br,
                rgba(1.0, 1.0, 1.0, 0.98 * alpha),
            );
        }

        // 4. Floating glass tooltip pill above hovered item (when preview, menu, drag & flyout aren't open)
        if !self.preview.visible
            && !self.is_context_menu_open()
            && !self.is_flyout_open()
            && self.drag.is_none()
        {
            if let Some(zone) = self.hover {
                let (cx, text) = match zone {
                    HitZone::Launchpad => (
                        (layout.launchpad.left + layout.launchpad.right) * 0.5,
                        "DeskPad 启动台".to_string(),
                    ),
                    HitZone::LaunchpadDivider => {
                        if let Some(r) = layout.launchpad_divider {
                            ((r.left + r.right) * 0.5, "分隔竖条（拖动调整 · 右键删除）".to_string())
                        } else {
                            (0.0, String::new())
                        }
                    }
                    HitZone::RunningDivider => {
                        if let Some(r) = layout.running_divider {
                            (
                                (r.left + r.right) * 0.5,
                                "临时运行区 · 拖入左右固定区可固定".to_string(),
                            )
                        } else {
                            (0.0, String::new())
                        }
                    }
                    HitZone::TrashDivider => {
                        if let Some(r) = layout.trash_divider {
                            ((r.left + r.right) * 0.5, "分隔竖条（拖动调整 · 右键删除）".to_string())
                        } else {
                            (0.0, String::new())
                        }
                    }
                    HitZone::App(i) => {
                        if let (Some(app), Some(&r)) = (self.apps.get(i), layout.apps.get(i)) {
                            let label = if app.is_separator {
                                "分类竖条（拖动调整 · 右键删除）".to_string()
                            } else {
                                app.name.clone()
                            };
                            ((r.left + r.right) * 0.5, label)
                        } else {
                            (0.0, String::new())
                        }
                    }
                    HitZone::Finder => {
                        if let Some(fr) = layout.finder {
                            let label = if self.finder_windows.is_empty() {
                                "访达 · 文件资源管理器".to_string()
                            } else {
                                format!(
                                    "访达 · 文件资源管理器（{} 个窗口）",
                                    self.finder_windows.len()
                                )
                            };
                            ((fr.left + fr.right) * 0.5, label)
                        } else {
                            (0.0, String::new())
                        }
                    }
                    HitZone::Trash => {
                        if let Some(tr) = layout.trash {
                            let label = if self.trash_status.is_empty() {
                                "废纸篓（空）".to_string()
                            } else {
                                format!(
                                    "废纸篓（{} 项 · {}）",
                                    self.trash_status.item_count,
                                    system_status::format_bytes_human(self.trash_status.total_bytes)
                                )
                            };
                            ((tr.left + tr.right) * 0.5, label)
                        } else {
                            (0.0, String::new())
                        }
                    }
                    HitZone::TrayPeek => (
                        (layout.tray_btn.left + layout.tray_btn.right) * 0.5,
                        if self.tray_icons.is_empty() {
                            "系统托盘（点击展开）".to_string()
                        } else {
                            format!("系统托盘（{} 个后台图标）", self.tray_icons.len())
                        },
                    ),
                    HitZone::PinnedTray(i) => {
                        if let (Some(it), Some(&r)) = (
                            self.pinned_tray_icons.get(i),
                            layout.pinned_tray_btns.get(i),
                        ) {
                            ((r.left + r.right) * 0.5, it.display_label())
                        } else {
                            (0.0, String::new())
                        }
                    }
                    HitZone::Volume => (
                        (layout.vol_btn.left + layout.vol_btn.right) * 0.5,
                        if self.status.muted {
                            "已静音（点击展开 / 滚轮调节）".to_string()
                        } else {
                            format!("音量 {}%（点击展开 / 滚轮调节）", self.status.volume_percent)
                        },
                    ),
                    HitZone::Battery => {
                        let cx = layout
                            .bat_btn
                            .map(|r| (r.left + r.right) * 0.5)
                            .unwrap_or(0.0);
                        let chg = if self.status.charging { " 充电中" } else { "" };
                        (cx, format!("电量 {}%{}（点击展开）", self.status.battery_percent, chg))
                    }
                    HitZone::Clock => (
                        (layout.clock_btn.left + layout.clock_btn.right) * 0.5,
                        format!("{}（点击看日历）", self.status.date_str),
                    ),
                    HitZone::ShowDesktop => (
                        (layout.desktop_btn.left + layout.desktop_btn.right) * 0.5,
                        "显示桌面".to_string(),
                    ),
                };
                if !text.is_empty() {
                    self.draw_tooltip_pill(cx, layout.pill.top - 8.0, &text, alpha);
                }
            }
        }

        // Auto-recover from GPU device reset / D2DERR_RECREATE_TARGET (e.g. sleep/wake, 3D game exit, GPU switch)
        if self.renderer.end_frame() {
            unsafe {
                let _ = SetWindowDisplayAffinity(self.dock_hwnd, WDA_NONE);
                let _ = SetWindowDisplayAffinity(self.dock_hwnd, WDA_EXCLUDEFROMCAPTURE);
            }
            self.restore_icons_after_device_reset();
            for it in &self.pinned_tray_icons {
                if let Some(ref px) = it.pixels {
                    self.renderer.set_icon(&it.bitmap_key(), px);
                }
            }
            self.renderer
                .begin_capture_session(self.win_left_px, self.win_top_px, false);
            self.needs_render = true;
            self.start_anim_timer();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_dock_icon(
        &self,
        key: &str,
        slot: D2D_RECT_F,
        hover_t: f32,
        bounce_t: f32,
        bounce_launch: bool,
        is_running: bool,
        is_foreground: bool,
        has_alert: bool,
        alpha: f32,
        scale_mul: f32,
    ) {
        let cx = (slot.left + slot.right) * 0.5;
        let cy = (slot.top + slot.bottom) * 0.5 - 1.5;
        let slot_w = (slot.right - slot.left).max(8.0);
        // Scale icon cleanly to fit compressed slots when Dock is crowded so adjacent icons NEVER overlap!
        let base_s = self.slot_icon_size_dip(slot_w);

        let dark_t = self.dock_dark_t.pos.clamp(0.0, 1.0);

        // Subtle glass highlight halo on hover ("轻微上浮高亮" — no neighbor magnification)
        if hover_t > 0.01 && scale_mul >= 0.99 {
            let halo_half = base_s * 0.58;
            let hr = rect(cx - halo_half, cy - halo_half, cx + halo_half, cy + halo_half);
            let halo_fill = theme::lerp_rgba(
                rgba(1.0, 1.0, 1.0, 0.16 * hover_t * alpha),
                rgba(0.84, 0.91, 1.0, 0.13 * hover_t * alpha),
                dark_t,
            );
            let halo_rim = theme::lerp_rgba(
                rgba(1.0, 1.0, 1.0, 0.26 * hover_t * alpha),
                rgba(0.88, 0.94, 1.0, 0.24 * hover_t * alpha),
                dark_t,
            );
            self.renderer.fill_rr(hr, 11.0, halo_fill);
            self.renderer.stroke_rr(hr, 11.0, 1.0, halo_rim);
        }

        let bounce_y = if bounce_t > 0.0 {
            if bounce_launch {
                // Authentic macOS 2-hop damped launch bounce (~0.85s)
                let p = 1.0 - bounce_t;
                -((p * 2.0 * std::f32::consts::PI).sin().abs()) * (-1.45 * p).exp() * 14.0
            } else {
                // Crisp single-hop feedback on drop / click / new message alert
                -(bounce_t * std::f32::consts::PI).sin().powi(2) * 8.5 * bounce_t.sqrt()
            }
        } else {
            0.0
        };
        let lift_y = -4.2 * hover_t + bounce_y;
        let s = base_s * (1.0 + 0.08 * hover_t) * scale_mul;
        let icon_r = rect(cx - s * 0.5, cy - s * 0.5 + lift_y, cx + s * 0.5, cy + s * 0.5 + lift_y);

        if let Some(bmp) = self.renderer.get_icon(key) {
            self.renderer.draw_bitmap(bmp, icon_r, alpha);
        }

        // Authentic macOS unread message red badge dot on top-right corner of the Dock app icon
        if has_alert {
            let bx = icon_r.right - s * 0.08;
            let by = icon_r.top + s * 0.08;
            let br = (s * 0.145).clamp(4.4, 6.2);
            self.renderer
                .fill_circle(bx, by + 0.9, br + 0.9, rgba(0.0, 0.0, 0.0, 0.36 * alpha));
            self.renderer
                .fill_circle(bx, by, br + 0.85, rgba(1.0, 1.0, 1.0, 0.86 * alpha));
            self.renderer
                .fill_circle(bx, by, br, rgba(1.0, 0.24, 0.23, 0.98 * alpha));
        }

        // Sleek macOS/Win11 active indicator dot/pill beneath running apps
        if is_running {
            let dot_y = slot.bottom - 1.0;
            if is_foreground {
                if dark_t > 0.02 {
                    self.renderer.fill_rr(
                        rect(cx - 8.2, dot_y - 2.3, cx + 8.2, dot_y + 2.3),
                        2.3,
                        rgba(0.66, 0.84, 1.0, 0.20 * dark_t * alpha),
                    );
                }
                let fg_col = theme::lerp_rgba(
                    rgba(1.0, 1.0, 1.0, 0.96 * alpha),
                    rgba(0.92, 0.96, 1.0, 0.96 * alpha),
                    dark_t,
                );
                self.renderer.fill_rr(
                    rect(cx - 7.0, dot_y - 1.5, cx + 7.0, dot_y + 1.5),
                    1.5,
                    fg_col,
                );
            } else {
                let bg_col = theme::lerp_rgba(
                    rgba(1.0, 1.0, 1.0, 0.68 * alpha),
                    rgba(0.84, 0.90, 0.98, 0.72 * alpha),
                    dark_t,
                );
                self.renderer.fill_circle(cx, dot_y, 2.0, bg_col);
            }
        }
    }

    pub(super) fn draw_divider(&self, x: f32, pill: D2D_RECT_F, alpha: f32) {
        let dark_t = self.dock_dark_t.pos.clamp(0.0, 1.0);
        let col = theme::lerp_rgba(
            rgba(1.0, 1.0, 1.0, 0.24 * alpha),
            rgba(0.86, 0.92, 1.0, 0.20 * alpha),
            dark_t,
        );
        self.renderer
            .draw_line(x, pill.top + 14.0, x, pill.bottom - 14.0, 1.0, col);
    }

    pub(super) fn draw_custom_divider(&self, slot: D2D_RECT_F, pill: D2D_RECT_F, hover_t: f32, alpha: f32) {
        let dark_t = self.dock_dark_t.pos.clamp(0.0, 1.0);
        let cx = (slot.left + slot.right) * 0.5;
        let top = (slot.top + 10.0).min(pill.top + 14.0);
        let bot = (slot.bottom - 10.0).max(top + 12.0);
        if hover_t > 0.01 {
            let hr = rect(cx - 5.5, top - 3.0, cx + 5.5, bot + 3.0);
            self.renderer.fill_rr(
                hr,
                5.5,
                theme::lerp_rgba(
                    rgba(1.0, 1.0, 1.0, 0.14 * hover_t * alpha),
                    rgba(0.84, 0.91, 1.0, 0.12 * hover_t * alpha),
                    dark_t,
                ),
            );
            self.renderer.stroke_rr(
                hr,
                5.5,
                0.9,
                theme::lerp_rgba(
                    rgba(1.0, 1.0, 1.0, 0.24 * hover_t * alpha),
                    rgba(0.86, 0.92, 1.0, 0.22 * hover_t * alpha),
                    dark_t,
                ),
            );
        }
        let line_w = 1.2 + 0.6 * hover_t;
        let line_a = (0.30 + 0.55 * hover_t).min(0.92) * alpha;
        let line_col = theme::lerp_rgba(
            rgba(1.0, 1.0, 1.0, line_a),
            rgba(0.86, 0.92, 1.0, line_a * 0.86),
            dark_t,
        );
        self.renderer.draw_line(cx, top, cx, bot, line_w, line_col);
    }

    /// Subtle auto-appearing divider between permanent pinned groups and transient unpinned running apps:
    /// a refined glass hairline paired with a tiny centered indicator dot at the baseline.
    pub(super) fn draw_running_divider(&self, slot: D2D_RECT_F, pill: D2D_RECT_F, hover_t: f32, alpha: f32) {
        let dark_t = self.dock_dark_t.pos.clamp(0.0, 1.0);
        let cx = (slot.left + slot.right) * 0.5;
        let top = (slot.top + 10.0).min(pill.top + 14.0);
        let bot = (slot.bottom - 13.0).max(top + 10.0);
        if hover_t > 0.01 {
            let hr = rect(cx - 5.5, top - 3.0, cx + 5.5, slot.bottom - 5.0);
            self.renderer.fill_rr(
                hr,
                5.5,
                theme::lerp_rgba(
                    rgba(1.0, 1.0, 1.0, 0.12 * hover_t * alpha),
                    rgba(0.84, 0.91, 1.0, 0.11 * hover_t * alpha),
                    dark_t,
                ),
            );
        }
        let line_a = (0.24 + 0.36 * hover_t).min(0.75) * alpha;
        let line_col = theme::lerp_rgba(
            rgba(1.0, 1.0, 1.0, line_a),
            rgba(0.86, 0.92, 1.0, line_a * 0.86),
            dark_t,
        );
        self.renderer.draw_line(cx, top, cx, bot, 1.1, line_col);
        // Subtle baseline micro-dot hinting "transient running apps to the right"
        let dot_y = (slot.bottom - 5.5).max(bot + 3.5);
        self.renderer.fill_circle(
            cx,
            dot_y,
            1.45,
            rgba(0.62, 0.84, 1.0, (0.52 + 0.38 * hover_t) * alpha),
        );
    }

    pub(super) fn draw_tray_button(&self, r: D2D_RECT_F, hovered: bool, alpha: f32) {
        if hovered {
            self.renderer.fill_rr(r, 9.0, rgba(1.0, 1.0, 1.0, 0.16 * alpha));
        }
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let col = rgba(1.0, 1.0, 1.0, (if hovered { 0.98 } else { 0.78 }) * alpha);
        self.renderer.draw_line(cx - 4.5, cy + 2.0, cx, cy - 2.5, 1.6, col);
        self.renderer.draw_line(cx, cy - 2.5, cx + 4.5, cy + 2.0, 1.6, col);
    }

    pub(super) fn draw_pinned_tray_button(
        &self,
        item: &TrayIconItem,
        r: D2D_RECT_F,
        hovered: bool,
        alpha: f32,
    ) {
        if hovered {
            self.renderer
                .fill_rr(r, 9.0, rgba(1.0, 1.0, 1.0, 0.16 * alpha));
        }
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5 + (if hovered { -1.2 } else { 0.0 });
        let icon_r = rect(cx - 9.5, cy - 9.5, cx + 9.5, cy + 9.5);
        let icon_alpha = if item.blink_dimmed { alpha * 0.18 } else { alpha };
        if let Some(bmp) = self.renderer.get_icon(&item.bitmap_key()) {
            self.renderer.draw_bitmap(bmp, icon_r, icon_alpha);
        }
        if self
            .message_alerts
            .iter()
            .any(|a| alert_matches_tray_item(a, item))
        {
            let dx = icon_r.right - 1.5;
            let dy = icon_r.top + 1.5;
            self.renderer
                .fill_circle(dx, dy, 3.8, rgba(1.0, 0.30, 0.28, 0.30 * alpha));
            self.renderer
                .fill_circle(dx, dy, 2.4, rgba(1.0, 0.26, 0.24, 0.98 * alpha));
        }
    }

    pub(super) fn draw_volume_button(&self, r: D2D_RECT_F, hovered: bool, alpha: f32) {
        if hovered {
            self.renderer.fill_rr(r, 9.0, rgba(1.0, 1.0, 1.0, 0.16 * alpha));
        }
        let cx = (r.left + r.right) * 0.5 - 2.0;
        let cy = (r.top + r.bottom) * 0.5;
        let col = rgba(1.0, 1.0, 1.0, (if hovered { 0.98 } else { 0.84 }) * alpha);
        // Speaker body
        self.renderer
            .fill_rr(rect(cx - 6.0, cy - 3.0, cx - 2.0, cy + 3.0), 1.0, col);
        self.renderer.draw_line(cx - 2.0, cy - 3.0, cx + 2.0, cy - 6.0, 1.6, col);
        self.renderer.draw_line(cx + 2.0, cy - 6.0, cx + 2.0, cy + 6.0, 1.6, col);
        self.renderer.draw_line(cx + 2.0, cy + 6.0, cx - 2.0, cy + 3.0, 1.6, col);

        if self.status.muted || self.status.volume_percent == 0 {
            let red = rgba(1.0, 0.52, 0.52, 0.94 * alpha);
            self.renderer.draw_line(cx + 4.5, cy - 3.0, cx + 9.5, cy + 3.0, 1.6, red);
            self.renderer.draw_line(cx + 9.5, cy - 3.0, cx + 4.5, cy + 3.0, 1.6, red);
        } else {
            self.renderer.draw_line(cx + 5.0, cy - 2.5, cx + 5.0, cy + 2.5, 1.5, col);
            if self.status.volume_percent > 45 {
                self.renderer.draw_line(cx + 8.0, cy - 4.5, cx + 8.0, cy + 4.5, 1.5, col);
            }
        }
    }

    pub(super) fn draw_battery_button(&self, r: D2D_RECT_F, hovered: bool, alpha: f32) {
        if hovered {
            self.renderer.fill_rr(r, 9.0, rgba(1.0, 1.0, 1.0, 0.16 * alpha));
        }
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let col = rgba(1.0, 1.0, 1.0, (if hovered { 0.98 } else { 0.84 }) * alpha);
        let body = rect(cx - 9.0, cy - 5.0, cx + 7.0, cy + 5.0);
        self.renderer.stroke_rr(body, 2.2, 1.3, col);
        self.renderer
            .fill_rr(rect(cx + 7.5, cy - 2.0, cx + 9.5, cy + 2.0), 0.8, col);
        let fill_w = (12.0 * (self.status.battery_percent as f32 / 100.0)).max(1.5);
        let fill_col = if self.status.charging {
            rgba(0.42, 0.94, 0.58, 0.95 * alpha)
        } else if self.status.battery_percent <= 20 {
            rgba(1.0, 0.45, 0.45, 0.95 * alpha)
        } else {
            col
        };
        self.renderer.fill_rr(
            rect(cx - 7.0, cy - 3.0, cx - 7.0 + fill_w, cy + 3.0),
            1.0,
            fill_col,
        );
    }

    pub(super) fn draw_clock_button(&self, r: D2D_RECT_F, hovered: bool, alpha: f32) {
        if hovered {
            self.renderer.fill_rr(r, 9.0, rgba(1.0, 1.0, 1.0, 0.16 * alpha));
        }
        self.renderer.draw_text(
            &self.status.time_str,
            &self.renderer.fmt_clock,
            rect(r.left, r.top + 1.0, r.right, r.bottom + 1.0),
            rgba(0.0, 0.0, 0.0, 0.42 * alpha),
        );
        self.renderer.draw_text(
            &self.status.time_str,
            &self.renderer.fmt_clock,
            r,
            rgba(1.0, 1.0, 1.0, 0.96 * alpha),
        );
    }

    pub(super) fn draw_show_desktop_button(&self, r: D2D_RECT_F, hovered: bool, alpha: f32) {
        // Delicate hairline separator before Show Desktop button
        self.renderer.draw_line(
            r.left - 3.0,
            r.top + 5.0,
            r.left - 3.0,
            r.bottom - 5.0,
            1.0,
            rgba(1.0, 1.0, 1.0, 0.18 * alpha),
        );
        if hovered {
            self.renderer.fill_rr(r, 9.0, rgba(1.0, 1.0, 1.0, 0.16 * alpha));
        }
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let col = rgba(1.0, 1.0, 1.0, (if hovered { 0.98 } else { 0.82 }) * alpha);
        // Minimalist rounded desktop screen frame + dock bar indicator inside
        self.renderer.stroke_rr(
            rect(cx - 7.5, cy - 5.5, cx + 7.5, cy + 5.5),
            2.4,
            1.35,
            col,
        );
        self.renderer
            .draw_line(cx - 4.0, cy + 2.5, cx + 4.0, cy + 2.5, 1.5, col);
    }

    pub(super) fn draw_tooltip_pill(&self, cx: f32, bottom: f32, text: &str, alpha: f32) {
        let dark_t = self.dock_dark_t.pos.clamp(0.0, 1.0);
        let char_w = text
            .chars()
            .map(|c| if c.is_ascii() { 7.4 } else { 12.6 })
            .sum::<f32>();
        let w = (char_w + 20.0).clamp(58.0, 220.0);
        let cw = self.renderer.width_dip();
        let left = (cx - w * 0.5).clamp(6.0, (cw - w - 6.0).max(6.0));
        let r = rect(left, bottom - 26.0, left + w, bottom);
        let bg = theme::lerp_rgba(
            rgba(0.09, 0.11, 0.16, 0.88 * alpha),
            rgba(0.055, 0.068, 0.095, 0.93 * alpha),
            dark_t,
        );
        let rim = theme::lerp_rgba(
            rgba(1.0, 1.0, 1.0, 0.22 * alpha),
            rgba(0.84, 0.91, 1.0, 0.24 * alpha),
            dark_t,
        );
        self.renderer.fill_rr(r, 9.0, bg);
        self.renderer.stroke_rr(r, 9.0, 1.0, rim);
        self.renderer.draw_text(
            text,
            &self.renderer.fmt_tip,
            r,
            rgba(1.0, 1.0, 1.0, 0.95 * alpha),
        );
    }

    /// Opens real-time GPU DWM Thumbnail preview popup (`DwmRegisterThumbnail`) above a running Dock app!
    /// Uses native Windows 11 Acrylic + Direct2D/DirectWrite card chrome and supports up to 6 live windows.
    pub(super) fn show_preview_for_app(&mut self, app_idx: usize, anchor_cx_dip: f32) {
        let Some(app) = self.apps.get(app_idx).cloned() else {
            self.hide_preview();
            return;
        };
        self.show_preview_for_windows(app.key, &app.name, &app.windows, anchor_cx_dip);
    }

    pub(super) fn show_preview_for_windows(
        &mut self,
        app_key: String,
        app_name: &str,
        windows: &[TrackedWindow],
        anchor_cx_dip: f32,
    ) {
        self.hide_preview();
        if windows.is_empty() {
            return;
        }
        let scale = self.dpi / 96.0;
        let count = windows.len().min(6);
        let mon_w = (self.mon_rect.right - self.mon_rect.left - 32).max(240);
        let pad = (10.0 * scale).round() as i32;
        let max_card_w = ((mon_w - pad * (count as i32 + 1)) / count as i32).max((140.0 * scale) as i32);
        let card_w = ((218.0 * scale).round() as i32).min(max_card_w);
        let card_h = ((card_w as f32 * 0.66).round() as i32).clamp((118.0 * scale) as i32, (148.0 * scale) as i32);
        let title_h = (30.0 * scale).round() as i32;

        let popup_w = count as i32 * card_w + (count as i32 + 1) * pad;
        let popup_h = card_h + pad * 2;
        let anchor_screen_x = self.win_left_px + (anchor_cx_dip * scale) as i32;
        let popup_x = (anchor_screen_x - popup_w / 2).clamp(
            self.mon_rect.left + 8,
            (self.mon_rect.right - popup_w - 8).max(self.mon_rect.left + 8),
        );
        let pill_top_screen = self.mon_rect.bottom
            - ((self.pill_height_dip() + PILL_BOTTOM_MARGIN_DIP) * scale) as i32;
        let popup_y = pill_top_screen - popup_h - (10.0 * scale) as i32;

        unsafe {
            apply_preview_acrylic(self.preview.hwnd, self.preview.is_light);
            let _ = SetWindowPos(
                self.preview.hwnd,
                HWND_TOPMOST,
                popup_x,
                popup_y,
                popup_w,
                popup_h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(self.preview.hwnd, SW_SHOWNOACTIVATE);

            let mut cards = Vec::new();
            for (i, w) in windows.iter().take(count).enumerate() {
                let cx = pad + i as i32 * (card_w + pad);
                let cy = pad;
                let card_rect = RECT {
                    left: cx,
                    top: cy,
                    right: cx + card_w,
                    bottom: cy + card_h,
                };
                let close_s = (20.0 * scale).round() as i32;
                let close_rect = RECT {
                    left: card_rect.right - close_s - (5.0 * scale).round() as i32,
                    top: card_rect.top + (5.0 * scale).round() as i32,
                    right: card_rect.right - (5.0 * scale).round() as i32,
                    bottom: card_rect.top + (5.0 * scale).round() as i32 + close_s,
                };

                let thumb_avail = RECT {
                    left: card_rect.left + (6.0 * scale).round() as i32,
                    top: card_rect.top + title_h,
                    right: card_rect.right - (6.0 * scale).round() as i32,
                    bottom: card_rect.bottom - (6.0 * scale).round() as i32,
                };

                let mut thumb_id: isize = 0;
                let mut minimized_fallback = false;
                if let Ok(id) = DwmRegisterThumbnail(self.preview.hwnd, w.hwnd) {
                    let src_sz = DwmQueryThumbnailSourceSize(id).unwrap_or(SIZE { cx: 0, cy: 0 });
                    if src_sz.cx > 24 && src_sz.cy > 24 {
                        thumb_id = id;
                        let dest = fit_aspect_rect(thumb_avail, src_sz.cx, src_sz.cy);
                        let props = DWM_THUMBNAIL_PROPERTIES {
                            dwFlags: DWM_TNP_RECTDESTINATION
                                | DWM_TNP_VISIBLE
                                | DWM_TNP_OPACITY
                                | DWM_TNP_SOURCECLIENTAREAONLY,
                            rcDestination: dest,
                            opacity: 255,
                            fVisible: true.into(),
                            fSourceClientAreaOnly: false.into(),
                            ..Default::default()
                        };
                        let _ = DwmUpdateThumbnailProperties(id, &props);
                    } else {
                        let _ = DwmUnregisterThumbnail(id);
                        minimized_fallback = true;
                    }
                } else {
                    minimized_fallback = IsIconic(w.hwnd).as_bool();
                }

                cards.push(PreviewCard {
                    hwnd: w.hwnd,
                    title: if w.title.trim().is_empty() {
                        app_name.to_string()
                    } else {
                        w.title.clone()
                    },
                    thumb: thumb_id,
                    minimized_fallback,
                    card_rect,
                    thumb_rect: thumb_avail,
                    close_rect,
                });
            }

            self.preview.app_key = app_key;
            self.preview.cards = cards;
            self.preview.hovered_card = None;
            self.preview.hovered_close = None;
            self.preview.visible = true;
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(self.preview.hwnd, None, false);
        }
    }

    pub(super) fn hide_preview(&mut self) {
        if !self.preview.visible && self.preview.cards.is_empty() {
            return;
        }
        unsafe {
            for c in self.preview.cards.drain(..) {
                if c.thumb != 0 {
                    let _ = DwmUnregisterThumbnail(c.thumb);
                }
            }
            let _ = ShowWindow(self.preview.hwnd, SW_HIDE);
        }
        self.preview.visible = false;
        self.preview.app_key.clear();
        self.preview.hovered_card = None;
        self.preview.hovered_close = None;
    }

    pub(super) fn cursor_near_bottom_edge(&self) -> bool {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return false;
        }
        point_in_bottom_trigger_strip(pt, self.mon_rect)
    }

    pub(super) fn cursor_in_dock_or_preview_cushion(&self) -> bool {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return false;
        }
        if point_in_dock_keep_alive_zone(
            pt,
            self.mon_rect,
            self.win_left_px,
            self.renderer.width_px as i32,
            self.pill_height_dip(),
            self.dpi,
        ) {
            return true;
        }
        self.cursor_in_preview_window()
    }

    pub(super) fn cursor_in_preview_window(&self) -> bool {
        if !self.preview.visible {
            return false;
        }
        let mut pt = POINT::default();
        let mut rc = RECT::default();
        unsafe {
            if GetCursorPos(&mut pt).is_err()
                || windows::Win32::UI::WindowsAndMessaging::GetWindowRect(self.preview.hwnd, &mut rc)
                    .is_err()
            {
                return false;
            }
        }
        pt.x >= rc.left - 12 && pt.x <= rc.right + 12 && pt.y >= rc.top - 12 && pt.y <= rc.bottom + 24
    }

    pub(super) fn dip_from_lparam(&self, lparam: LPARAM) -> (f32, f32) {
        let px = (lparam.0 & 0xFFFF) as i16 as f32;
        let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
        let s = 96.0 / self.dpi;
        (px * s, py * s)
    }

    pub(super) fn paint_preview(&mut self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.preview.hwnd, &mut ps);
            let mut client = RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(
                self.preview.hwnd,
                &mut client,
            );
            let w = (client.right - client.left).max(1);
            let h = (client.bottom - client.top).max(1);
            let mut need_recreate_dc_target = self.preview.dc_target.is_none();

            if let Some(ref dc_rt) = self.preview.dc_target {
                let mem_dc = CreateCompatibleDC(hdc);
                if !mem_dc.is_invalid() {
                    let bmi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: w,
                            biHeight: -h,
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: BI_RGB.0,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
                    if let Ok(hbmp) =
                        CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                    {
                        let old = SelectObject(mem_dc, hbmp);
                        if !bits.is_null() {
                            std::ptr::write_bytes(bits as *mut u8, 0, (w as usize) * (h as usize) * 4);
                        }
                        let mut drawn_ok = false;
                        if dc_rt.BindDC(mem_dc, &client).is_ok() {
                            let scale = self.dpi / 96.0;
                            dc_rt.SetDpi(self.dpi, self.dpi);
                            dc_rt.BeginDraw();
                            dc_rt.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));

                            let light = self.preview.is_light;
                            let ink = if light {
                                rgba(0.10, 0.12, 0.16, 0.94)
                            } else {
                                rgba(0.96, 0.97, 1.0, 0.94)
                            };
                            let sub_ink = if light {
                                rgba(0.24, 0.27, 0.34, 0.72)
                            } else {
                                rgba(0.84, 0.87, 0.94, 0.72)
                            };
                            let card_idle = if light {
                                rgba(0.06, 0.08, 0.12, 0.06)
                            } else {
                                rgba(1.0, 1.0, 1.0, 0.07)
                            };
                            let card_hov = if light {
                                rgba(0.06, 0.08, 0.12, 0.13)
                            } else {
                                rgba(1.0, 1.0, 1.0, 0.15)
                            };
                            let card_border = if light {
                                rgba(0.06, 0.08, 0.12, 0.14)
                            } else {
                                rgba(1.0, 1.0, 1.0, 0.16)
                            };
                            let card_border_hov = if light {
                                rgba(0.16, 0.44, 0.92, 0.55)
                            } else {
                                rgba(0.45, 0.74, 1.0, 0.55)
                            };

                            if let (Ok(b_ink), Ok(b_sub), Ok(b_idle), Ok(b_hov), Ok(b_bd), Ok(b_bd_h), Ok(b_red), Ok(b_white)) = (
                                dc_rt.CreateSolidColorBrush(&ink, None),
                                dc_rt.CreateSolidColorBrush(&sub_ink, None),
                                dc_rt.CreateSolidColorBrush(&card_idle, None),
                                dc_rt.CreateSolidColorBrush(&card_hov, None),
                                dc_rt.CreateSolidColorBrush(&card_border, None),
                                dc_rt.CreateSolidColorBrush(&card_border_hov, None),
                                dc_rt.CreateSolidColorBrush(&rgba(0.88, 0.24, 0.26, 0.92), None),
                                dc_rt.CreateSolidColorBrush(&rgba(1.0, 1.0, 1.0, 0.98), None),
                            ) {
                                let to_dip = |rc: RECT| -> D2D_RECT_F {
                                    rect(
                                        rc.left as f32 / scale,
                                        rc.top as f32 / scale,
                                        rc.right as f32 / scale,
                                        rc.bottom as f32 / scale,
                                    )
                                };

                                for (i, card) in self.preview.cards.iter().enumerate() {
                                    let hovered = self.preview.hovered_card == Some(i);
                                    let close_hov = self.preview.hovered_close == Some(i);
                                    let cr = to_dip(card.card_rect);
                                    let rr = D2D1_ROUNDED_RECT {
                                        rect: cr,
                                        radiusX: 10.0,
                                        radiusY: 10.0,
                                    };
                                    dc_rt.FillRoundedRectangle(
                                        &rr,
                                        if hovered { &b_hov } else { &b_idle },
                                    );
                                    dc_rt.DrawRoundedRectangle(
                                        &rr,
                                        if hovered { &b_bd_h } else { &b_bd },
                                        1.0,
                                        None,
                                    );

                                    let close_r = to_dip(card.close_rect);
                                    let title_r = rect(
                                        cr.left + 8.0,
                                        cr.top + 3.0,
                                        close_r.left - 4.0,
                                        cr.top + 27.0,
                                    );
                                    let wtitle: Vec<u16> = card.title.encode_utf16().collect();
                                    dc_rt.DrawText(
                                        &wtitle,
                                        &self.preview.fmt_title,
                                        &title_r,
                                        &b_ink,
                                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                                        windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                                    );

                                    if close_hov {
                                        let crr = D2D1_ROUNDED_RECT {
                                            rect: close_r,
                                            radiusX: 6.0,
                                            radiusY: 6.0,
                                        };
                                        dc_rt.FillRoundedRectangle(&crr, &b_red);
                                    }
                                    let x_txt: Vec<u16> = "×".encode_utf16().collect();
                                    dc_rt.DrawText(
                                        &x_txt,
                                        &self.preview.fmt_badge,
                                        &close_r,
                                        if close_hov { &b_white } else { &b_sub },
                                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                                        windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                                    );

                                    if card.minimized_fallback {
                                        let tr = to_dip(card.thumb_rect);
                                        let badge = rect(
                                            (tr.left + tr.right) * 0.5 - 38.0,
                                            (tr.top + tr.bottom) * 0.5 - 12.0,
                                            (tr.left + tr.right) * 0.5 + 38.0,
                                            (tr.top + tr.bottom) * 0.5 + 12.0,
                                        );
                                        let brr = D2D1_ROUNDED_RECT {
                                            rect: badge,
                                            radiusX: 11.0,
                                            radiusY: 11.0,
                                        };
                                        dc_rt.FillRoundedRectangle(&brr, &b_idle);
                                        dc_rt.DrawRoundedRectangle(&brr, &b_bd, 1.0, None);
                                        let min_txt: Vec<u16> = "已最小化".encode_utf16().collect();
                                        dc_rt.DrawText(
                                            &min_txt,
                                            &self.preview.fmt_badge,
                                            &badge,
                                            &b_sub,
                                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                                            windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                                        );
                                    }
                                }
                            }
                            if dc_rt.EndDraw(None, None).is_err() {
                                need_recreate_dc_target = true;
                            } else {
                                drawn_ok = true;
                            }
                        }
                        if drawn_ok && !need_recreate_dc_target {
                            let _ = BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
                        }
                        SelectObject(mem_dc, old);
                        let _ = DeleteObject(hbmp);
                    }
                    let _ = DeleteDC(mem_dc);
                }
            }
            let _ = EndPaint(self.preview.hwnd, &ps);
            if need_recreate_dc_target {
                if self.shared_gpu.is_device_lost() {
                    if let Ok(fresh) = crate::graphics::liquid_glass::SharedGpuContext::acquire_recovered(
                        &self.shared_gpu.d3d_device,
                    ) {
                        self.shared_gpu = fresh;
                    }
                }
                let dc_props = windows::Win32::Graphics::Direct2D::D2D1_RENDER_TARGET_PROPERTIES {
                    r#type: windows::Win32::Graphics::Direct2D::D2D1_RENDER_TARGET_TYPE_DEFAULT,
                    pixelFormat: windows::Win32::Graphics::Direct2D::Common::D2D1_PIXEL_FORMAT {
                        format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: windows::Win32::Graphics::Direct2D::Common::D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    ..Default::default()
                };
                self.preview.dc_target =
                    self.shared_gpu.d2d_factory.CreateDCRenderTarget(&dc_props).ok();
            }
        }
    }
}
