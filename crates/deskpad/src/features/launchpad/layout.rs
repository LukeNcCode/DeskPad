use super::*;

impl LaunchpadAppInner {
    pub(super) fn compute_layout(&self) -> GridLayout {
        let w = self.renderer.width_dip();
        let h = self.renderer.height_dip();

        let (cols, base_rows) = if w >= 1800.0 {
            (8, 5)
        } else if w >= 1200.0 {
            (7, 5)
        } else {
            (6, 4)
        };

        let search_w = (w * 0.24).clamp(240.0, 420.0).min((w - 130.0).max(160.0));
        let search_h = 40.0;
        let search_top = (h * 0.045).clamp(16.0, 48.0);
        let search_rect = rect(
            (w - search_w) * 0.5,
            search_top,
            (w + search_w) * 0.5,
            search_top + search_h,
        );

        // Minimalist corner buttons (top-right): Folder + Settings
        let btn_size = 36.0;
        let right_margin = 26.0;
        let btn_y = search_top + (search_h - btn_size) * 0.5;
        let btn_settings = rect(
            w - right_margin - btn_size,
            btn_y,
            w - right_margin,
            btn_y + btn_size,
        );
        let btn_folder = rect(
            btn_settings.left - 10.0 - btn_size,
            btn_y,
            btn_settings.left - 10.0,
            btn_y + btn_size,
        );

        let top_area = search_rect.bottom + (h * 0.032).clamp(14.0, 44.0);
        let bottom_area = (h * 0.075).clamp(40.0, 78.0);
        let avail_h = (h - top_area - bottom_area).max(180.0);

        // QA-08: Choose row count considering BOTH width and height so each cell comfortably fits
        // icon + 2-line label without spilling into the next row on small/high-DPI screens!
        let max_fit_rows = (avail_h / 96.0).floor().max(2.0) as usize;
        let rows = base_rows.min(max_fit_rows).max(2);
        let per_page = cols * rows;

        let side_margin = (w * 0.095).clamp(32.0, 180.0);
        let avail_w = (w - side_margin * 2.0).max(280.0);

        let cell_w = avail_w / cols as f32;
        let cell_h = avail_h / rows as f32;
        // Reserve 34 DIP label + 6 DIP gap + 12 DIP vertical padding inside each cell
        let icon_max_from_h = (cell_h - 52.0).max(32.0);
        let icon_max_from_w = (cell_w * 0.54).max(32.0);
        let icon_size = (cell_w.min(cell_h) * 0.50)
            .min(icon_max_from_h)
            .min(icon_max_from_w)
            .clamp(32.0, 76.0);
        let dots_y = h - bottom_area * 0.5;

        GridLayout {
            cols,
            rows,
            per_page,
            cell_w,
            cell_h,
            icon_size,
            grid_left: side_margin,
            grid_top: top_area,
            search_rect,
            btn_folder,
            btn_settings,
            dots_y,
        }
    }

    pub(super) fn total_pages(&self, layout: &GridLayout) -> usize {
        let count = self.filtered_indices.len();
        if count == 0 {
            1
        } else {
            count.div_ceil(layout.per_page)
        }
    }

    pub(super) fn clamp_page(&mut self) {
        let layout = self.compute_layout();
        let total = self.total_pages(&layout);
        if self.current_page >= total {
            self.current_page = total.saturating_sub(1);
        }
    }

    pub(super) fn set_current_page(&mut self, new_page: usize, sync_selection: bool) {
        let layout = self.compute_layout();
        let total = self.total_pages(&layout);
        let target = new_page.min(total.saturating_sub(1));
        if target == self.current_page {
            return;
        }
        // QA-01: For long jumps (> 1.5 pages away), snap spring start to within 1 page of target
        // so we never drag uncached distant intermediate pages across the viewport.
        let target_f = target as f32;
        if (target_f - self.page_offset.pos).abs() > 1.5 {
            let start = if target_f > self.page_offset.pos {
                target_f - 1.0
            } else {
                target_f + 1.0
            };
            self.page_offset.snap(start);
        }
        self.current_page = target;
        if sync_selection && !self.filtered_indices.is_empty() {
            if self.is_searching() || self.selected_idx.is_some() {
                let first_on_page = (target * layout.per_page).min(self.filtered_indices.len() - 1);
                self.selected_idx = Some(first_on_page);
            }
        }
        self.mark_full_redraw();
        if self.is_searching() {
            self.ensure_visible_icons_loaded();
        }
        self.ensure_anim_timer();
        self.render_frame();
    }

    pub(super) fn on_display_geometry_changed(&mut self, w_px: u32, h_px: u32, dpi: f32) {
        // QA-19: Save selected item position, dismiss any menu (which would sit off-screen),
        // recompute page from new per_page capacity, and trigger visible-page icon loads!
        let prev_sel_pos = self.selected_idx;
        self.menu = None;
        let _ = self.renderer.resize(w_px, h_px, dpi);
        let layout = self.compute_layout();
        let per_page = layout.per_page.max(1);
        if let Some(pos) = prev_sel_pos.filter(|&p| p < self.filtered_indices.len()) {
            self.current_page = pos / per_page;
        } else {
            self.clamp_page();
        }
        let page_f = self.current_page as f32;
        self.page_offset.snap(page_f);
        self.snap_visual_slots();
        if self.is_searching() {
            self.ensure_visible_icons_loaded();
        }
        self.mark_full_redraw();
        self.request_render();
    }

    pub(super) fn slot_center(&self, layout: &GridLayout, list_pos: usize, page_slide: f32) -> (f32, f32) {
        let page = list_pos / layout.per_page;
        let idx_in_page = list_pos % layout.per_page;
        let row = idx_in_page / layout.cols;
        let col = idx_in_page % layout.cols;

        let page_stride = self.renderer.width_dip();
        let page_dx = (page as f32 - page_slide) * page_stride;

        let cx = layout.grid_left + (col as f32 + 0.5) * layout.cell_w + page_dx;
        let cy = layout.grid_top + (row as f32 + 0.5) * layout.cell_h;
        (cx, cy)
    }

    pub(super) fn snap_visual_slots(&mut self) {
        let layout = self.compute_layout();
        for (pos, &item_idx) in self.filtered_indices.iter().enumerate() {
            let id = self.items[item_idx].id.clone();
            let (tx, ty) = self.slot_center(&layout, pos, self.page_offset.pos);
            let slot = self.visuals.entry(id).or_default();
            slot.x.snap(tx);
            slot.y.snap(ty);
            slot.scale.snap(1.0);
            slot.hover.snap(0.0);
            slot.initialized = true;
        }
    }

    /// Advances interactive Launchpad springs (pagination, hover lift, drag reflow) and returns
    /// `(still_animating, ui_surface_changed)`. Opening & Closing fade/zoom run 100% natively in
    /// DWM GPU hardware (`IDCompositionAnimation`), never waking this loop!
    pub(super) fn tick_animation(&mut self) -> (bool, bool) {
        if self.state == VisibilityState::Hidden || self.state == VisibilityState::Closing {
            return (false, false);
        }
        let now = Instant::now();
        let dt = now
            .duration_since(self.last_frame)
            .as_secs_f32()
            .clamp(0.001, 0.05);
        self.last_frame = now;

        let mut animating = false;
        let mut ui_changed = false;

        // True 2nd-order macOS spring pagination glide
        let target_page = self.current_page as f32;
        let prev_page_pos = self.page_offset.pos;
        if self
            .page_offset
            .step(target_page, dt, 260.0, 28.5, 0.0008, 0.008)
        {
            animating = true;
            ui_changed = true;
            self.mark_full_redraw();
        } else if (self.page_offset.pos - prev_page_pos).abs() > 1e-5 {
            ui_changed = true;
            self.mark_full_redraw();
        }

        // Drag edge auto-paging
        let layout = self.compute_layout();
        let total_pages = self.total_pages(&layout);
        let screen_w = self.renderer.width_dip();
        let mut flipped_drag: Option<(String, f32, f32)> = None;
        if let Some(ref mut drag) = self.drag {
            if drag.active {
                let edge_dir = if drag.cur_x < 64.0 {
                    -1
                } else if drag.cur_x > screen_w - 64.0 {
                    1
                } else {
                    0
                };
                if edge_dir != 0 {
                    match drag.edge_since {
                        Some((d, since)) if d == edge_dir => {
                            if since.elapsed() >= Duration::from_millis(440) {
                                let new_page = if edge_dir < 0 {
                                    self.current_page.saturating_sub(1)
                                } else {
                                    (self.current_page + 1).min(total_pages.saturating_sub(1))
                                };
                                if new_page != self.current_page {
                                    self.current_page = new_page;
                                    drag.edge_since = Some((edge_dir, Instant::now()));
                                    flipped_drag =
                                        Some((drag.item_id.clone(), drag.cur_x, drag.cur_y));
                                    animating = true;
                                    ui_changed = true;
                                }
                            } else {
                                animating = true;
                            }
                        }
                        _ => {
                            drag.edge_since = Some((edge_dir, Instant::now()));
                            animating = true;
                        }
                    }
                } else {
                    drag.edge_since = None;
                }
            }
        }
        if let Some((id, dx, dy)) = flipped_drag {
            self.reorder_dragged_item(&id, dx, dy);
        }

        // True 2nd-order per-icon spring physics (silky drag-and-drop reflow + hover lift)
        let dragged_id = self
            .drag
            .as_ref()
            .filter(|d| d.active)
            .map(|d| d.item_id.clone());

        let mut any_pos_changed = false;
        for (pos, &item_idx) in self.filtered_indices.iter().enumerate() {
            let id = self.items[item_idx].id.clone();
            let (tx, ty) = self.slot_center(&layout, pos, self.page_offset.pos);
            let is_dragged = dragged_id.as_deref() == Some(id.as_str());
            let is_hovered = !is_dragged
                && (self.hover_item_id.as_deref() == Some(id.as_str())
                    || self.selected_idx == Some(pos));

            let slot = self.visuals.entry(id).or_default();
            let (prev_x, prev_y, prev_hover, prev_scale) =
                (slot.x.pos, slot.y.pos, slot.hover.pos, slot.scale.pos);
            let mut tile_moved = false;
            if !slot.initialized {
                slot.x.snap(tx);
                slot.y.snap(ty);
                slot.scale.snap(1.0);
                slot.hover.snap(0.0);
                slot.initialized = true;
            } else if !is_dragged {
                if slot.x.step(tx, dt, 320.0, 31.0, 0.2, 1.0) {
                    animating = true;
                    tile_moved = true;
                }
                if slot.y.step(ty, dt, 320.0, 31.0, 0.2, 1.0) {
                    animating = true;
                    tile_moved = true;
                }
            }

            let target_hover = if is_hovered { 1.0 } else { 0.0 };
            if slot.hover.step(target_hover, dt, 440.0, 34.0, 0.003, 0.01) {
                animating = true;
            }

            let target_scale = if is_dragged {
                1.14
            } else if is_hovered {
                1.07
            } else {
                1.0
            };
            if slot.scale.step(target_scale, dt, 440.0, 34.0, 0.0015, 0.01) {
                animating = true;
            }

            let pos_changed = (slot.x.pos - prev_x).abs() > 1e-4
                || (slot.y.pos - prev_y).abs() > 1e-4
                || tile_moved;
            let visual_changed = pos_changed
                || (slot.hover.pos - prev_hover).abs() > 1e-4
                || (slot.scale.pos - prev_scale).abs() > 1e-4;
            if pos_changed {
                ui_changed = true;
                any_pos_changed = true;
            } else if visual_changed {
                ui_changed = true;
                if !self.pending_dirty_tiles.contains(&pos) {
                    self.pending_dirty_tiles.push(pos);
                }
            }
        }
        if any_pos_changed {
            self.mark_full_redraw();
        }

        (animating, ui_changed)
    }

    /// Marks frame dirty; renders immediately only when idle and unthrottled, otherwise coalesces
    /// cleanly onto the hardware VSync ticker so high-polling-rate mice never flood GPU renders!
    pub(super) fn request_render(&mut self) {
        if self.state == VisibilityState::Hidden {
            return;
        }
        self.needs_render = true;
        if !self.anim_timer_running && self.last_render.elapsed() >= Duration::from_millis(8) {
            self.render_frame();
        } else {
            self.ensure_anim_timer();
        }
    }

    pub(super) fn tile_bounds_dip(&self, pos: usize, layout: &GridLayout) -> D2D_RECT_F {
        let (cx, cy) = self
            .filtered_indices
            .get(pos)
            .and_then(|&idx| self.items.get(idx))
            .and_then(|it| self.visuals.get(&it.id))
            .map(|s| (s.x.pos, s.y.pos))
            .unwrap_or_else(|| self.slot_center(layout, pos, self.page_offset.pos));
        let tile_w = (layout.cell_w * 0.84).min(132.0);
        let tile_h = (layout.cell_h * 0.86).min(132.0);
        // Generous padding to cover the 1.07x hovered icon scale, glass halo border, and label shadow
        let pad = 10.0;
        let half_w = tile_w * 0.5 + pad;
        let half_h = (tile_h * 0.5).max(layout.icon_size * 0.56 + 44.0) + pad;
        rect(cx - half_w, cy - half_h, cx + half_w, cy + half_h)
    }

    pub(super) fn dip_rect_to_clamped_px(&self, r: D2D_RECT_F) -> RECT {
        let scale = self.renderer.dpi / 96.0;
        let max_w = self.renderer.width_px as i32;
        let max_h = self.renderer.height_px as i32;
        RECT {
            left: ((r.left * scale).floor() as i32).clamp(0, max_w),
            top: ((r.top * scale).floor() as i32).clamp(0, max_h),
            right: ((r.right * scale).ceil() as i32).clamp(0, max_w),
            bottom: ((r.bottom * scale).ceil() as i32).clamp(0, max_h),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct TileGeometry {
    pub(super) tile_r: D2D_RECT_F,
    pub(super) icon_r: D2D_RECT_F,
    pub(super) label_r: D2D_RECT_F,
}

pub(super) fn tile_geometry(cx: f32, cy: f32, layout: &GridLayout) -> TileGeometry {
    let tile_w = (layout.cell_w * 0.88).min(132.0);
    let label_h = 34.0f32;
    let gap = 6.0f32;
    let pad_y = 6.0f32;
    let icon_s = layout.icon_size;
    let content_h = icon_s + gap + label_h;
    let tile_h = (content_h + pad_y * 2.0).min((layout.cell_h - 2.0).max(content_h));
    let tile_r = rect(
        cx - tile_w * 0.5,
        cy - tile_h * 0.5,
        cx + tile_w * 0.5,
        cy + tile_h * 0.5,
    );
    let inner_top = (tile_r.top + (tile_h - content_h) * 0.5).max(tile_r.top + 2.0);
    let icon_r = rect(
        cx - icon_s * 0.5,
        inner_top,
        cx + icon_s * 0.5,
        inner_top + icon_s,
    );
    let label_w = (tile_w - 8.0).max(20.0);
    let label_top = icon_r.bottom + gap;
    let label_bottom = (label_top + label_h).min(tile_r.bottom - 1.0);
    let label_r = rect(cx - label_w * 0.5, label_top, cx + label_w * 0.5, label_bottom);
    TileGeometry {
        tile_r,
        icon_r,
        label_r,
    }
}

pub(super) fn visible_page_dots(total: usize, current_page: usize, width_dip: f32) -> Vec<(usize, f32)> {
    if total <= 1 {
        return Vec::new();
    }
    let spacing = 18.0;
    let max_dots = ((width_dip - 80.0) / spacing).floor().max(5.0) as usize;
    let pages: Vec<usize> = if total <= max_dots {
        (0..total).collect()
    } else {
        // QA-13: Always include first page (0), last page (total - 1), and a sliding window
        // centered around `current_page` so every dot stays strictly inside viewport bounds!
        let mid_count = max_dots - 2;
        let cur = current_page.min(total - 1);
        let half = mid_count / 2;
        let mut win_start = cur.saturating_sub(half).max(1);
        if win_start + mid_count > total - 1 {
            win_start = (total - 1).saturating_sub(mid_count).max(1);
        }
        let mut out = Vec::with_capacity(max_dots);
        out.push(0);
        for p in win_start..(win_start + mid_count).min(total - 1) {
            out.push(p);
        }
        out.push(total - 1);
        out
    };
    let total_w = (pages.len().saturating_sub(1) as f32) * spacing;
    let start_x = width_dip * 0.5 - total_w * 0.5;
    pages
        .into_iter()
        .enumerate()
        .map(|(i, p)| (p, start_x + i as f32 * spacing))
        .collect()
}

pub(super) fn rects_overlap(a: D2D_RECT_F, b: D2D_RECT_F) -> bool {
    a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
}

/// Merges any overlapping or touching pixel `RECT`s so `IDXGISwapChain1::Present1` receives
/// minimal disjoint dirty rectangles and never double-clears overlapping icon boundaries.
pub(super) fn merge_overlapping_rects(rects: &mut Vec<RECT>) {
    let mut merged = true;
    while merged {
        merged = false;
        'outer: for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                let a = rects[i];
                let b = rects[j];
                if a.left <= b.right
                    && a.right >= b.left
                    && a.top <= b.bottom
                    && a.bottom >= b.top
                {
                    rects[i] = RECT {
                        left: a.left.min(b.left),
                        top: a.top.min(b.top),
                        right: a.right.max(b.right),
                        bottom: a.bottom.max(b.bottom),
                    };
                    rects.remove(j);
                    merged = true;
                    break 'outer;
                }
            }
        }
    }
}
