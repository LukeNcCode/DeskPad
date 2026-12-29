use super::*;

impl LaunchpadAppInner {
    pub(super) fn render_frame(&mut self) {
        if self.state == VisibilityState::Hidden {
            return;
        }
        self.needs_render = false;
        self.last_render = Instant::now();
        let layout = self.compute_layout();

        // Fast path: when both FLIP_SEQUENTIAL buffers are synchronized and ONLY 1–4 stationary
        // icon hover springs changed, clip & redraw ONLY those tiny tile rectangles and present
        // via `IDXGISwapChain1::Present1(pDirtyRects)` (~98% fewer pixels for BOTH DeskPad & DWM!).
        let can_partial = self.full_frames_remaining == 0
            && !self.pending_dirty_tiles.is_empty()
            && self.pending_dirty_tiles.len() <= 4
            && self.menu.is_none()
            && self.drag.is_none()
            && !self.is_searching()
            && !self.filtered_indices.is_empty()
            && self.page_offset.vel.abs() < 1e-4
            && (self.page_offset.pos - self.current_page as f32).abs() < 1e-3;

        if can_partial {
            let cur_tiles: Vec<usize> = std::mem::take(&mut self.pending_dirty_tiles);
            let mut union_tiles = cur_tiles.clone();
            for &prev_pos in &self.prev_dirty_tiles {
                if !union_tiles.contains(&prev_pos) {
                    union_tiles.push(prev_pos);
                }
            }
            if union_tiles.len() <= 6 {
                let mut dirty_px: Vec<RECT> = union_tiles
                    .iter()
                    .filter(|&&pos| pos < self.filtered_indices.len())
                    .map(|&pos| {
                        let r_dip = self.tile_bounds_dip(pos, &layout);
                        self.dip_rect_to_clamped_px(r_dip)
                    })
                    .filter(|r| r.right > r.left && r.bottom > r.top)
                    .collect();
                merge_overlapping_rects(&mut dirty_px);

                if !dirty_px.is_empty() {
                    let inv_scale = 96.0 / self.renderer.dpi;
                    self.renderer.begin_partial_frame();
                    let count = self.filtered_indices.len();
                    for &px_r in &dirty_px {
                        let clip_dip = rect(
                            px_r.left as f32 * inv_scale,
                            px_r.top as f32 * inv_scale,
                            px_r.right as f32 * inv_scale,
                            px_r.bottom as f32 * inv_scale,
                        );
                        self.renderer.begin_dirty_clip(clip_dip);
                        for pos in 0..count {
                            let tr = self.tile_bounds_dip(pos, &layout);
                            if !rects_overlap(tr, clip_dip) {
                                continue;
                            }
                            let item_idx = self.filtered_indices[pos];
                            let item_id = self.items[item_idx].id.clone();
                            let (sx, sy, sscale, shover) =
                                if let Some(slot) = self.visuals.get(&item_id) {
                                    (
                                        slot.x.pos,
                                        slot.y.pos,
                                        slot.scale.pos,
                                        slot.hover.pos.clamp(0.0, 1.0),
                                    )
                                } else {
                                    let (tx, ty) =
                                        self.slot_center(&layout, pos, self.page_offset.pos);
                                    (tx, ty, 1.0, 0.0)
                                };
                            let is_selected = self.selected_idx == Some(pos);
                            self.draw_app_tile(
                                item_idx,
                                sx,
                                sy,
                                sscale,
                                shover,
                                is_selected,
                                false,
                                1.0,
                                &layout,
                            );
                        }
                        self.renderer.end_dirty_clip();
                    }

                    if self.renderer.end_frame_dirty(&dirty_px) {
                        let shared_ph = icon_loader::make_fallback_icon(64);
                        let _ = self.renderer.ensure_icon(SHARED_PLACEHOLDER_KEY, &shared_ph);
                        for (id, px) in &self.icon_cache {
                            let _ = self.renderer.ensure_icon(id, px);
                        }
                        self.wallpaper_key = None;
                        self.spawn_wallpaper_refresh(true);
                        if self.state == VisibilityState::Open {
                            self.renderer.set_presentation_state(1.0, 1.0, 1.0);
                        }
                        self.mark_full_redraw();
                        self.needs_render = true;
                        self.ensure_anim_timer();
                    } else {
                        self.prev_dirty_tiles = cur_tiles;
                    }
                    return;
                }
            }
            // Too many tiles changed at once -> fall through to synchronized full frame
            self.mark_full_redraw();
        }

        // Full-frame render path (synchronizes FLIP_SEQUENTIAL backbuffers cleanly)
        let had_dynamic_overlay = self.menu.is_some()
            || self.drag.is_some()
            || self.is_searching()
            || self.page_offset.vel.abs() >= 1e-4
            || (self.page_offset.pos - self.current_page as f32).abs() >= 1e-3;
        self.pending_dirty_tiles.clear();
        self.prev_dirty_tiles.clear();

        let w = self.renderer.width_dip();
        let h = self.renderer.height_dip();

        // Layer 2 (ui_visual) always renders crisp alpha=1.0 icons & HUD on a 100% transparent
        // swapchain; DirectComposition hardware drives the wallpaper fade + UI zoom & opacity!
        let alpha = 1.0f32;
        self.renderer.begin_frame();
        self.renderer.set_transform(&mat_identity());

        let dragged_id = self
            .drag
            .as_ref()
            .filter(|d| d.active)
            .map(|d| d.item_id.clone());

        if self.filtered_indices.is_empty() {
            if self.is_searching() {
                self.draw_web_search_card(w, h, alpha);
            } else {
                self.renderer.draw_text_in_rect(
                    "桌面暂无应用快捷方式",
                    &self.renderer.fmt_empty,
                    rect(0.0, h * 0.42, w, h * 0.52),
                    rgba(1.0, 1.0, 1.0, 0.72),
                );
            }
        } else {
            // Draw non-dragged tiles first
            let mut dragged_render: Option<usize> = None;
            let count = self.filtered_indices.len();
            for pos in 0..count {
                let item_idx = self.filtered_indices[pos];
                let item_id = self.items[item_idx].id.clone();
                if dragged_id.as_deref() == Some(item_id.as_str()) {
                    dragged_render = Some(item_idx);
                    continue;
                }
                let (sx, sy, sscale, shover) = if let Some(slot) = self.visuals.get(&item_id) {
                    (slot.x.pos, slot.y.pos, slot.scale.pos, slot.hover.pos.clamp(0.0, 1.0))
                } else {
                    let (tx, ty) = self.slot_center(&layout, pos, self.page_offset.pos);
                    (tx, ty, 1.0, 0.0)
                };
                // Skip off-screen icons from distant pages
                if sx + layout.cell_w < -40.0 || sx - layout.cell_w > w + 40.0 {
                    continue;
                }
                let is_selected = self.selected_idx == Some(pos);
                self.draw_app_tile(item_idx, sx, sy, sscale, shover, is_selected, false, alpha, &layout);
            }

            // Draw dragged tile last on top of all other tiles
            if let (Some(item_idx), Some(ref drag)) = (dragged_render, &self.drag) {
                let scale = self
                    .visuals
                    .get(&self.items[item_idx].id)
                    .map(|s| s.scale.pos)
                    .unwrap_or(1.14);
                let (gx, gy) = (drag.cur_x - drag.grab_dx, drag.cur_y - drag.grab_dy);
                self.draw_app_tile(
                    item_idx,
                    gx,
                    gy,
                    scale,
                    1.0,
                    false,
                    true,
                    alpha,
                    &layout,
                );
            }
        }

        // HUD elements (search bar, corner controls, page dots, menus)
        self.renderer.set_transform(&mat_identity());
        self.draw_search_bar(&layout, 0.0, alpha);
        self.draw_corner_buttons(&layout, 0.0, alpha);
        self.draw_page_dots(&layout, alpha);
        self.draw_context_menu(alpha);

        // Auto-recover from GPU device reset / D2DERR_RECREATE_TARGET (e.g. sleep/wake, 3D game exit, GPU switch)
        if self.renderer.end_frame() {
            let shared_ph = icon_loader::make_fallback_icon(64);
            let _ = self.renderer.ensure_icon(SHARED_PLACEHOLDER_KEY, &shared_ph);
            for (id, px) in &self.icon_cache {
                let _ = self.renderer.ensure_icon(id, px);
            }
            self.wallpaper_key = None;
            self.spawn_wallpaper_refresh(true);
            if self.state == VisibilityState::Open {
                self.renderer.set_presentation_state(1.0, 1.0, 1.0);
            }
            self.mark_full_redraw();
            self.needs_render = true;
            self.ensure_anim_timer();
        } else if had_dynamic_overlay {
            self.full_frames_remaining = 2;
        } else {
            self.full_frames_remaining = self.full_frames_remaining.saturating_sub(1);
        }
    }

    pub(super) fn web_search_card_rects(&self, w: f32, h: f32) -> (D2D_RECT_F, D2D_RECT_F, [D2D_RECT_F; 3]) {
        let card_w = (w * 0.36).clamp(360.0, 480.0);
        let card_h = 152.0;
        let left = (w - card_w) * 0.5;
        let top = (h * 0.35).clamp(130.0, (h - card_h - 80.0).max(130.0));
        let card = rect(left, top, left + card_w, top + card_h);
        let btn = rect(left + 20.0, top + 46.0, left + card_w - 20.0, top + 92.0);
        let pill_w = 78.0;
        let pill_h = 28.0;
        let gap = 10.0;
        let total_pills_w = pill_w * 3.0 + gap * 2.0;
        let px0 = left + (card_w - total_pills_w) * 0.5;
        let py0 = top + 108.0;
        let pills = [
            rect(px0, py0, px0 + pill_w, py0 + pill_h),
            rect(px0 + pill_w + gap, py0, px0 + pill_w * 2.0 + gap, py0 + pill_h),
            rect(
                px0 + (pill_w + gap) * 2.0,
                py0,
                px0 + total_pills_w,
                py0 + pill_h,
            ),
        ];
        (card, btn, pills)
    }

    pub(super) fn draw_web_search_card(&self, w: f32, h: f32, alpha: f32) {
        let query = self.effective_query();
        let query_trimmed = query.trim();
        let (card, btn, pills) = self.web_search_card_rects(w, h);

        // Frosted floating action card
        self.renderer
            .fill_rounded_rect(card, 18.0, rgba(1.0, 1.0, 1.0, 0.10 * alpha));
        self.renderer
            .stroke_rounded_rect(card, 18.0, 1.0, rgba(1.0, 1.0, 1.0, 0.20 * alpha));

        self.renderer.draw_text_in_rect(
            "未找到匹配的本地应用",
            &self.renderer.fmt_hint,
            rect(card.left + 16.0, card.top + 14.0, card.right - 16.0, card.top + 36.0),
            rgba(1.0, 1.0, 1.0, 0.64 * alpha),
        );

        // Primary web search / direct URL button
        let btn_hov = self.hover_web_btn == Some(0);
        self.renderer.fill_rounded_rect(
            btn,
            12.0,
            rgba(0.36, 0.64, 1.0, (if btn_hov { 0.42 } else { 0.28 }) * alpha),
        );
        self.renderer.stroke_rounded_rect(
            btn,
            12.0,
            1.0,
            rgba(0.72, 0.88, 1.0, (if btn_hov { 0.72 } else { 0.46 }) * alpha),
        );

        // Minimalist globe icon on left of primary button
        let gcx = btn.left + 22.0;
        let gcy = (btn.top + btn.bottom) * 0.5;
        let gcol = rgba(1.0, 1.0, 1.0, 0.92 * alpha);
        self.renderer.stroke_circle(gcx, gcy, 7.5, 1.35, gcol);
        self.renderer
            .draw_line(gcx - 7.0, gcy, gcx + 7.0, gcy, 1.1, gcol);
        self.renderer
            .draw_line(gcx, gcy - 7.0, gcx, gcy + 7.0, 1.1, gcol);

        let is_direct_url = detect_direct_url(query_trimmed).is_some();
        let eng_label = engine_display_name(&self.config.web_search_engine);
        let snippet: String = if query_trimmed.chars().count() > 22 {
            format!("{}…", query_trimmed.chars().take(21).collect::<String>())
        } else {
            query_trimmed.to_string()
        };
        let label = if is_direct_url {
            format!("直接打开网址「{}」", snippet)
        } else {
            format!("使用 {} 搜索「{}」", eng_label, snippet)
        };
        self.renderer.draw_text_in_rect(
            &label,
            &self.renderer.fmt_menu,
            rect(btn.left + 38.0, btn.top, btn.right - 74.0, btn.bottom),
            rgba(1.0, 1.0, 1.0, 0.98 * alpha),
        );

        // Right-aligned Enter keycap badge
        let badge = rect(btn.right - 66.0, btn.top + 10.0, btn.right - 10.0, btn.bottom - 10.0);
        self.renderer
            .fill_rounded_rect(badge, 6.0, rgba(1.0, 1.0, 1.0, 0.16 * alpha));
        self.renderer.draw_text_in_rect(
            "Enter ↵",
            &self.renderer.fmt_hint,
            badge,
            rgba(1.0, 1.0, 1.0, 0.88 * alpha),
        );

        // Engine switcher pills: Bing / Baidu / Google
        const ENGINES: [(&str, &str); 3] = [
            ("bing", "必应"),
            ("baidu", "百度"),
            ("google", "Google"),
        ];
        for (i, ((id, name), &pr)) in ENGINES.iter().zip(pills.iter()).enumerate() {
            let active = self.config.web_search_engine.eq_ignore_ascii_case(id);
            let hov = self.hover_web_btn == Some((i + 1) as u8);
            let bg = if active {
                rgba(0.42, 0.72, 1.0, (if hov { 0.40 } else { 0.30 }) * alpha)
            } else {
                rgba(1.0, 1.0, 1.0, (if hov { 0.18 } else { 0.08 }) * alpha)
            };
            let rim = if active {
                rgba(0.75, 0.90, 1.0, 0.56 * alpha)
            } else {
                rgba(1.0, 1.0, 1.0, 0.16 * alpha)
            };
            self.renderer.fill_rounded_rect(pr, 9.0, bg);
            self.renderer.stroke_rounded_rect(pr, 9.0, 1.0, rim);
            self.renderer.draw_text_in_rect(
                name,
                &self.renderer.fmt_hint,
                pr,
                rgba(1.0, 1.0, 1.0, (if active { 0.98 } else { 0.78 }) * alpha),
            );
        }
    }

    pub(super) fn trigger_web_search(&mut self) {
        let q = self.effective_query();
        let trimmed = q.trim();
        if trimmed.is_empty() {
            return;
        }
        let url = build_web_search_url(trimmed, &self.config.web_search_engine);
        self.pending_web_url = Some(url);
        self.start_close(false);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_app_tile(
        &mut self,
        item_idx: usize,
        cx: f32,
        cy: f32,
        scale: f32,
        hover: f32,
        selected: bool,
        dragging: bool,
        alpha: f32,
        layout: &GridLayout,
    ) {
        let item_id = self.items[item_idx].id.clone();
        let item_name = self.items[item_idx].name.clone();
        let in_main_grid = self.items[item_idx].in_main_grid;
        let is_apps_folder = self.items[item_idx].is_apps_folder();
        let geom = tile_geometry(cx, cy, layout);
        let tile_r = geom.tile_r;

        // Subtle glass halo on hover / keyboard selection / drag
        let halo = hover.max(if selected { 0.85 } else { 0.0 });
        if halo > 0.01 {
            let bg_a = if dragging { 0.20 } else { 0.12 * halo } * alpha;
            let rim_a = if selected { 0.38 } else { 0.20 * halo } * alpha;
            self.renderer
                .fill_rounded_rect(tile_r, 16.0, rgba(1.0, 1.0, 1.0, bg_a));
            self.renderer
                .stroke_rounded_rect(tile_r, 16.0, 1.0, rgba(1.0, 1.0, 1.0, rim_a));
        }

        // Icon scaled cleanly around `geom.icon_r` center (shares exact geometry with hit_test_item!)
        let icon_s = layout.icon_size * scale;
        let icon_cx = (geom.icon_r.left + geom.icon_r.right) * 0.5;
        let icon_cy = (geom.icon_r.top + geom.icon_r.bottom) * 0.5;
        let icon_r = rect(
            icon_cx - icon_s * 0.5,
            icon_cy - icon_s * 0.5,
            icon_cx + icon_s * 0.5,
            icon_cy + icon_s * 0.5,
        );

        if let Some(bmp) = self.tile_bitmap_for(&item_id) {
            self.renderer.draw_bitmap(bmp, icon_r, alpha);
        }

        // Subtle frosted corner pill on search-only hits (system/store or hidden desktop apps)
        if !in_main_grid {
            let tag = if is_apps_folder { "系统" } else { "隐藏" };
            let pill_w = 32.0;
            let pill_h = 16.0;
            let pr = rect(
                (icon_r.right - pill_w * 0.65).min(tile_r.right - pill_w - 4.0),
                (icon_r.top - 4.0).max(tile_r.top + 4.0),
                (icon_r.right - pill_w * 0.65).min(tile_r.right - pill_w - 4.0) + pill_w,
                (icon_r.top - 4.0).max(tile_r.top + 4.0) + pill_h,
            );
            self.renderer
                .fill_rounded_rect(pr, 8.0, rgba(0.16, 0.34, 0.58, 0.82 * alpha));
            self.renderer
                .stroke_rounded_rect(pr, 8.0, 0.8, rgba(0.75, 0.90, 1.0, 0.42 * alpha));
            self.renderer.draw_text_in_rect(
                tag,
                &self.renderer.fmt_hint,
                pr,
                rgba(0.92, 0.97, 1.0, 0.95 * alpha),
            );
        }

        // Crisp 2-line centered label with drop shadow (uses cached DirectWrite IDWriteTextLayout!)
        let label_w = (geom.label_r.right - geom.label_r.left).max(16.0);
        let label_top = geom.label_r.top;
        let label_h = (geom.label_r.bottom - geom.label_r.top).max(16.0);
        if let Some(text_layout) =
            self.renderer
                .get_or_create_label_layout(&item_id, &item_name, label_w, label_h)
        {
            let lx = geom.label_r.left;
            self.renderer
                .draw_layout(&text_layout, lx, label_top + 1.0, rgba(0.0, 0.0, 0.0, 0.58 * alpha));
            self.renderer
                .draw_layout(&text_layout, lx, label_top, rgba(1.0, 1.0, 1.0, 0.96 * alpha));
        }
    }

    pub(super) fn draw_search_bar(&self, layout: &GridLayout, slide_y: f32, alpha: f32) {
        let r = rect(
            layout.search_rect.left,
            layout.search_rect.top + slide_y,
            layout.search_rect.right,
            layout.search_rect.bottom + slide_y,
        );
        let radius = (r.bottom - r.top) * 0.5;

        // Frosted glass pill
        self.renderer
            .fill_rounded_rect(r, radius, rgba(1.0, 1.0, 1.0, 0.14 * alpha));
        let border_a = if self.is_searching() { 0.42 } else { 0.24 };
        self.renderer
            .stroke_rounded_rect(r, radius, 1.0, rgba(1.0, 1.0, 1.0, border_a * alpha));

        // Magnifying glass vector icon
        let mag_cx = r.left + 21.0;
        let mag_cy = (r.top + r.bottom) * 0.5 - 1.0;
        let icon_col = rgba(1.0, 1.0, 1.0, 0.72 * alpha);
        self.renderer.stroke_circle(mag_cx, mag_cy, 5.5, 1.5, icon_col);
        self.renderer
            .draw_line(mag_cx + 4.0, mag_cy + 4.0, mag_cx + 8.0, mag_cy + 8.0, 1.6, icon_col);

        let text_left = r.left + 38.0;
        let text_right = if self.is_searching() {
            r.right - 34.0
        } else {
            r.right - 16.0
        };
        let text_rect = rect(text_left, r.top, text_right, r.bottom);

        let display_text = self.effective_query();
        if display_text.is_empty() {
            self.renderer.draw_text_in_rect(
                "搜索全部应用（支持拼音首字母）...",
                &self.renderer.fmt_search,
                text_rect,
                rgba(1.0, 1.0, 1.0, 0.54 * alpha),
            );
        } else {
            let avail_w = (text_right - text_left).max(16.0);
            let (_, scroll_x, caret_rel_x) = self.search_text_scroll_metrics(&display_text, avail_w);
            if let Some(tl) = self.renderer.create_layout_no_trim(
                &display_text,
                &self.renderer.fmt_search,
                10_000.0,
                r.bottom - r.top,
            ) {
                self.renderer.push_clip(text_rect);
                let draw_x = text_left - scroll_x;
                let caret_x = text_left + caret_rel_x;
                if self.query_selected_all && !self.query.is_empty() {
                    self.renderer.fill_rounded_rect(
                        rect(draw_x.max(text_left) - 2.0, r.top + 8.0, caret_x + 2.0, r.bottom - 8.0),
                        4.0,
                        rgba(0.35, 0.62, 1.0, 0.36 * alpha),
                    );
                }
                self.renderer
                    .draw_layout(&tl, draw_x, r.top, rgba(1.0, 1.0, 1.0, 0.96 * alpha));
                if !self.ime_comp.is_empty() {
                    // Subtle underline during active Chinese IME composition using the exact same scroll_x
                    let mut base_w = 0.0f32;
                    if !self.query.is_empty() {
                        if let Some(ql) = self.renderer.create_layout_no_trim(
                            &self.query,
                            &self.renderer.fmt_search,
                            10_000.0,
                            r.bottom - r.top,
                        ) {
                            unsafe {
                                let mut qm =
                                    windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
                                if ql.GetMetrics(&mut qm).is_ok() {
                                    base_w = qm.widthIncludingTrailingWhitespace;
                                }
                            }
                        }
                    }
                    let u_y = r.bottom - 9.0;
                    self.renderer.draw_line(
                        (draw_x + base_w).max(text_left),
                        u_y,
                        caret_x,
                        u_y,
                        1.4,
                        rgba(0.65, 0.85, 1.0, 0.9 * alpha),
                    );
                }
                if self.caret_visible {
                    self.renderer.draw_line(
                        caret_x,
                        r.top + 10.0,
                        caret_x,
                        r.bottom - 10.0,
                        1.5,
                        rgba(1.0, 1.0, 1.0, 0.9 * alpha),
                    );
                }
                self.renderer.pop_clip();
            }

            // Clear 'x' button inside search pill
            let cx = r.right - 19.0;
            let cy = (r.top + r.bottom) * 0.5;
            if self.hover_toolbar == Some(3) {
                self.renderer
                    .fill_circle(cx, cy, 10.0, rgba(1.0, 1.0, 1.0, 0.22 * alpha));
            }
            let xcol = rgba(1.0, 1.0, 1.0, 0.78 * alpha);
            self.renderer.draw_line(cx - 4.0, cy - 4.0, cx + 4.0, cy + 4.0, 1.5, xcol);
            self.renderer.draw_line(cx + 4.0, cy - 4.0, cx - 4.0, cy + 4.0, 1.5, xcol);
        }
    }

    pub(super) fn draw_corner_buttons(&self, layout: &GridLayout, slide_y: f32, alpha: f32) {
        // 1. Minimalist "打开桌面文件夹" button
        let bf = rect(
            layout.btn_folder.left,
            layout.btn_folder.top + slide_y,
            layout.btn_folder.right,
            layout.btn_folder.bottom + slide_y,
        );
        let hf = self.hover_toolbar == Some(1);
        self.renderer.fill_rounded_rect(
            bf,
            18.0,
            rgba(1.0, 1.0, 1.0, (if hf { 0.22 } else { 0.10 }) * alpha),
        );
        self.renderer.stroke_rounded_rect(
            bf,
            18.0,
            1.0,
            rgba(1.0, 1.0, 1.0, (if hf { 0.38 } else { 0.18 }) * alpha),
        );
        // Clean folder glyph
        let fcx = (bf.left + bf.right) * 0.5;
        let fcy = (bf.top + bf.bottom) * 0.5;
        let fcol = rgba(1.0, 1.0, 1.0, (if hf { 0.96 } else { 0.76 }) * alpha);
        self.renderer.stroke_rounded_rect(
            rect(fcx - 7.5, fcy - 4.5, fcx + 7.5, fcy + 6.0),
            2.2,
            1.4,
            fcol,
        );
        self.renderer
            .draw_line(fcx - 7.0, fcy - 6.5, fcx - 1.5, fcy - 6.5, 1.5, fcol);

        // 2. Minimalist settings / more button (three horizontal dots)
        let bs = rect(
            layout.btn_settings.left,
            layout.btn_settings.top + slide_y,
            layout.btn_settings.right,
            layout.btn_settings.bottom + slide_y,
        );
        let hs = self.hover_toolbar == Some(2) || self.menu.is_some();
        self.renderer.fill_rounded_rect(
            bs,
            18.0,
            rgba(1.0, 1.0, 1.0, (if hs { 0.22 } else { 0.10 }) * alpha),
        );
        self.renderer.stroke_rounded_rect(
            bs,
            18.0,
            1.0,
            rgba(1.0, 1.0, 1.0, (if hs { 0.38 } else { 0.18 }) * alpha),
        );
        let scx = (bs.left + bs.right) * 0.5;
        let scy = (bs.top + bs.bottom) * 0.5;
        let scol = rgba(1.0, 1.0, 1.0, (if hs { 0.96 } else { 0.76 }) * alpha);
        for dx in [-5.5f32, 0.0, 5.5] {
            self.renderer.fill_circle(scx + dx, scy, 1.6, scol);
        }

        // Subtle floating tooltip under hovered corner button
        if self.menu.is_none() {
            if hf {
                self.draw_tooltip(fcx, bf.bottom + 8.0, "打开桌面文件夹", alpha);
            } else if hs && self.hover_toolbar == Some(2) {
                self.draw_tooltip(scx - 8.0, bs.bottom + 8.0, "设置", alpha);
            }
        }
    }

    pub(super) fn draw_tooltip(&self, cx: f32, top: f32, text: &str, alpha: f32) {
        let w = (text.chars().count() as f32 * 13.0 + 18.0).clamp(52.0, 150.0);
        let max_r = self.renderer.width_dip() - 12.0;
        let left = (cx - w * 0.5).clamp(12.0, max_r - w);
        let r = rect(left, top, left + w, top + 26.0);
        self.renderer
            .fill_rounded_rect(r, 8.0, rgba(0.08, 0.10, 0.15, 0.84 * alpha));
        self.renderer
            .stroke_rounded_rect(r, 8.0, 1.0, rgba(1.0, 1.0, 1.0, 0.18 * alpha));
        self.renderer
            .draw_text_in_rect(text, &self.renderer.fmt_hint, r, rgba(1.0, 1.0, 1.0, 0.92 * alpha));
    }

    pub(super) fn draw_page_dots(&self, layout: &GridLayout, alpha: f32) {
        let total = self.total_pages(layout);
        if total <= 1 {
            return;
        }
        let dots = visible_page_dots(total, self.current_page, self.renderer.width_dip());
        let y = layout.dots_y;
        for (p, x) in dots {
            let active = p == self.current_page;
            let r = if active { 4.2 } else { 3.2 };
            let a = if active { 0.95 } else { 0.34 };
            self.renderer
                .fill_circle(x, y, r, rgba(1.0, 1.0, 1.0, a * alpha));
        }
    }

    pub(super) fn draw_context_menu(&self, alpha: f32) {
        let Some(ref menu) = self.menu else {
            return;
        };
        let row_h = 34.0;
        let pad_y = 6.0;
        let box_r = rect(menu.x, menu.y, menu.x + menu.width, menu.y + menu.visible_h);
        // Subtle shadow
        self.renderer.fill_rounded_rect(
            rect(box_r.left + 2.0, box_r.top + 6.0, box_r.right + 2.0, box_r.bottom + 8.0),
            12.0,
            rgba(0.0, 0.0, 0.0, 0.36 * alpha),
        );
        // Frosted dark menu panel
        self.renderer
            .fill_rounded_rect(box_r, 12.0, rgba(0.11, 0.13, 0.19, 0.94 * alpha));
        self.renderer
            .stroke_rounded_rect(box_r, 12.0, 1.0, rgba(1.0, 1.0, 1.0, 0.18 * alpha));

        let clip_r = rect(box_r.left + 2.0, box_r.top + 4.0, box_r.right - 2.0, box_r.bottom - 4.0);
        self.renderer.push_clip(clip_r);
        let mut y = menu.y + pad_y - menu.scroll_y;
        for (idx, entry) in menu.entries.iter().enumerate() {
            if entry.separator_before {
                let sep_y = y + 4.5;
                self.renderer.draw_line(
                    menu.x + 12.0,
                    sep_y,
                    menu.x + menu.width - 12.0,
                    sep_y,
                    1.0,
                    rgba(1.0, 1.0, 1.0, 0.12 * alpha),
                );
                y += 9.0;
            }
            let item_r = rect(menu.x + 5.0, y, menu.x + menu.width - 5.0, y + row_h);
            if item_r.bottom >= box_r.top && item_r.top <= box_r.bottom {
                if menu.hovered == Some(idx) {
                    self.renderer
                        .fill_rounded_rect(item_r, 7.0, rgba(1.0, 1.0, 1.0, 0.14 * alpha));
                }
                let prefix = if entry.checked { "✓  " } else { "    " };
                let text = format!("{}{}", prefix, entry.label);
                let is_quit = matches!(entry.action, MenuAction::QuitApp);
                let col = if is_quit {
                    rgba(1.0, 0.54, 0.54, 0.95 * alpha)
                } else {
                    rgba(1.0, 1.0, 1.0, 0.94 * alpha)
                };
                self.renderer.draw_text_in_rect(
                    &text,
                    &self.renderer.fmt_menu,
                    rect(item_r.left + 8.0, item_r.top, item_r.right - 8.0, item_r.bottom),
                    col,
                );
            }
            y += row_h;
        }
        self.renderer.pop_clip();

        // Subtle scrollbar thumb when menu scrolls on compact screens
        if menu.content_h > menu.visible_h + 1.0 {
            let track_h = (menu.visible_h - 16.0).max(20.0);
            let max_scroll = (menu.content_h - menu.visible_h).max(1.0);
            let thumb_h = (track_h * (menu.visible_h / menu.content_h)).clamp(20.0, track_h);
            let thumb_y = menu.y + 8.0 + (menu.scroll_y / max_scroll) * (track_h - thumb_h);
            self.renderer.fill_rounded_rect(
                rect(box_r.right - 5.0, thumb_y, box_r.right - 2.0, thumb_y + thumb_h),
                1.5,
                rgba(1.0, 1.0, 1.0, 0.34 * alpha),
            );
        }
    }
}
