use super::*;

impl LiquidGlassDockInner {
    pub(super) fn icon_size_dip(&self) -> f32 {
        self.config.dock_icon_size_dip.clamp(30.0, 50.0)
    }

    pub(super) fn slot_width_dip(&self) -> f32 {
        self.icon_size_dip() + 10.0
    }

    pub(super) fn pill_height_dip(&self) -> f32 {
        self.icon_size_dip() + 22.0
    }

    pub(super) fn canvas_height_dip(&self) -> f32 {
        self.pill_height_dip() + 56.0
    }

    pub(super) fn pill_radius_dip(&self) -> f32 {
        (self.pill_height_dip() * 0.35).clamp(18.0, 24.0)
    }

    pub(super) fn left_pinned_len(&self) -> usize {
        compute_right_pinned_split(&self.config.pinned, self.config.show_launchpad_divider)
    }

    pub(super) fn unpinned_count(&self) -> usize {
        self.apps.iter().filter(|a| !a.pinned).count()
    }

    /// Maps a visual index in `self.apps` to its exact index in `self.config.pinned` (if pinned).
    pub(super) fn pinned_cfg_idx_of_app(&self, app_idx: usize) -> Option<usize> {
        if !self.apps.get(app_idx)?.pinned {
            return None;
        }
        Some(self.apps[..app_idx].iter().filter(|a| a.pinned).count())
    }

    /// Maps any visual insertion boundary `0..=self.apps.len()` to the exact `self.config.pinned` index.
    pub(super) fn pinned_cfg_insert_idx_for_app_pos(&self, app_pos: usize) -> usize {
        self.apps[..app_pos.min(self.apps.len())]
            .iter()
            .filter(|a| a.pinned)
            .count()
    }

    pub(super) fn is_unpinned_drag_in_left_zone(&self, drag: &DockDrag) -> bool {
        if drag.kind != DockDragKind::UnpinnedApp {
            return false;
        }
        let left_len = self.left_pinned_len();
        drag.slot_idx < left_len || (drag.slot_idx == left_len && drag.pin_at_tail)
    }

    pub(super) fn is_unpinned_drag_in_right_zone(&self, drag: &DockDrag) -> bool {
        if drag.kind != DockDragKind::UnpinnedApp {
            return false;
        }
        let left_len = self.left_pinned_len();
        let unpinned_n = self.unpinned_count();
        drag.slot_idx >= left_len + unpinned_n
    }

    pub(super) fn is_unpinned_drag_pinning(&self, drag: &DockDrag) -> bool {
        self.is_unpinned_drag_in_left_zone(drag) || self.is_unpinned_drag_in_right_zone(drag)
    }

    /// Maps a cursor X coordinate (in Dock DIPs) to the exact insertion index inside `self.config.pinned`,
    /// seamlessly supporting both Left Pinned Zone and Right Pinned Zone across the Temp Running Zone.
    pub(super) fn pinned_insert_idx_for_x_dip(&self, x_dip: f32, layout: &DockLayoutRects) -> usize {
        let mut cfg_i = 0usize;
        for (idx, &r) in layout.apps.iter().enumerate() {
            if self.apps.get(idx).map(|a| a.pinned).unwrap_or(false) {
                if x_dip < (r.left + r.right) * 0.5 {
                    return cfg_i;
                }
                cfg_i += 1;
            }
        }
        cfg_i
    }

    /// Checks that DeskPad's `Shell_TrayWnd` proxy holds Z-rank #1 (~2µs). If Explorer stole Z-rank #1
    /// (e.g. after boot/notification/shell action), immediately re-pins Z-rank #1 and schedules a
    /// debounced `TaskbarCreated` recovery sweep so any background app (e.g. Codex) that registered
    /// during the brief Explorer takeover is automatically captured!
    pub(super) fn guard_tray_zorder(&mut self) {
        let stolen = self
            .tray_proxy
            .as_ref()
            .map(|p| p.ensure_topmost_if_needed())
            .unwrap_or(false);
        if stolen
            && !self.is_flyout_open()
            && !self.is_context_menu_open()
            && !self.taskbar_guard.is_tray_peeking()
        {
            let cooldown_ok = self
                .last_tray_auto_recover
                .map(|t| t.elapsed() >= Duration::from_secs(5))
                .unwrap_or(true);
            let self_bcast = self
                .tray_proxy
                .as_ref()
                .map(|p| p.is_self_broadcast_active())
                .unwrap_or(false);
            if cooldown_ok && !self_bcast {
                self.last_tray_auto_recover = Some(Instant::now());
                unsafe {
                    let _ = SetTimer(self.dock_hwnd, DOCK_TRAY_RECOVER_TIMER, 250, None);
                }
            }
        }
    }

    /// Returns the visual index in `self.apps` right before which the auto-appearing macOS Transient
    /// Running Divider (`┆`) should be rendered (strictly between Left Pinned Zone and Temp Running
    /// Zone, and to the LEFT of the Right Pinned Zone's divider).
    pub(super) fn running_divider_split_idx(&self) -> Option<usize> {
        if let Some(ref d) = self.drag {
            if d.active && d.kind == DockDragKind::PinnedSlot {
                // During a PinnedSlot cross-zone drag, keep `┆` gently anchored right before the
                // first unpinned running app (suppressed if preceded immediately by a manual divider).
                let first_unpinned = self.apps.iter().position(|a| !a.pinned)?;
                if first_unpinned > 0
                    && !self
                        .apps
                        .get(first_unpinned - 1)
                        .map(|a| a.is_separator)
                        .unwrap_or(false)
                {
                    return Some(first_unpinned);
                }
                return None;
            }
        }
        let left_len = self.left_pinned_len();
        let unpinned_n = self.unpinned_count();
        let last_left_is_sep = left_len > 0
            && self
                .config
                .pinned
                .get(left_len - 1)
                .map(|p| p.is_divider())
                .unwrap_or(false);
        let in_left = self
            .drag
            .as_ref()
            .map(|d| d.active && self.is_unpinned_drag_in_left_zone(d))
            .unwrap_or(false);
        let in_right = self
            .drag
            .as_ref()
            .map(|d| d.active && self.is_unpinned_drag_in_right_zone(d))
            .unwrap_or(false);
        compute_running_divider_split(left_len, unpinned_n, last_left_is_sep, in_left, in_right)
    }

    #[inline]
    pub(super) fn slot_icon_size_dip(&self, slot_w: f32) -> f32 {
        self.icon_size_dip().min((slot_w - 3.0).max(8.0))
    }

    #[cfg(test)]
    pub(super) fn effective_app_icon_size_dip(&self, layout: &DockLayoutRects) -> f32 {
        let min_slot_w = layout
            .apps
            .iter()
            .zip(self.apps.iter())
            .filter(|(_, a)| !a.is_separator)
            .map(|(r, _)| r.right - r.left)
            .fold(self.slot_width_dip(), f32::min);
        self.slot_icon_size_dip(min_slot_w)
    }

    pub(super) fn desired_pill_width_dip(&self) -> f32 {
        let pad_x = 12.0;
        let slot_w = self.slot_width_dip();
        let launchpad_w = slot_w;
        let div_w = CUSTOM_SEP_SLOT_W_DIP;
        let apps_w: f32 = self
            .apps
            .iter()
            .map(|a| if a.is_separator { CUSTOM_SEP_SLOT_W_DIP } else { slot_w })
            .sum();
        let lp_div_w = if self.config.show_launchpad_divider && !self.apps.is_empty() {
            div_w
        } else {
            0.0
        };
        // Keep pill width stable during an active drag so the capsule never shifts under the cursor
        let left_len = self.left_pinned_len();
        let last_left_is_sep = left_len > 0
            && self
                .config
                .pinned
                .get(left_len - 1)
                .map(|p| p.is_divider())
                .unwrap_or(false);
        let base_has_run_div = compute_running_divider_split(
            left_len,
            self.unpinned_count(),
            last_left_is_sep,
            false,
            false,
        )
        .is_some();
        let run_div_w = if base_has_run_div { div_w } else { 0.0 };
        let has_right_util = self.config.show_dock_finder || self.config.show_dock_trash;
        let right_util_w = (if has_right_util && self.config.show_trash_divider {
            div_w
        } else {
            0.0
        }) + (if self.config.show_dock_finder {
            slot_w
        } else {
            0.0
        }) + (if self.config.show_dock_trash {
            slot_w
        } else {
            0.0
        });
        let status_w = if self.shows_inline_status() {
            let tray_w = 26.0;
            let pinned_tray_w = self.pinned_tray_icons.len() as f32 * 28.0;
            let vol_w = 30.0;
            let bat_w = if self.status.has_battery { 30.0 } else { 0.0 };
            let clock_w = 54.0;
            let desktop_w = 32.0;
            13.0 + tray_w + pinned_tray_w + vol_w + bat_w + clock_w + desktop_w
        } else {
            0.0
        };
        let total =
            pad_x * 2.0 + launchpad_w + lp_div_w + apps_w + run_div_w + right_util_w + status_w;
        let mon_w_dip = (self.mon_rect.right - self.mon_rect.left) as f32 * 96.0 / self.dpi;
        let min_w = if self.shows_inline_status() { 240.0 } else { 88.0 };
        total.clamp(min_w, (mon_w_dip - 48.0).max(min_w))
    }

    pub(super) fn update_dock_window_geometry(&mut self) {
        let scale = self.dpi / 96.0;
        let pill_w_dip = self.desired_pill_width_dip();
        let canvas_w_dip = pill_w_dip + 48.0; // breathing room for soft ambient shadow & hover tooltips
        let w_px = (canvas_w_dip * scale).round() as i32;
        let h_px = (self.canvas_height_dip() * scale).round() as i32;
        let left_px =
            self.mon_rect.left + ((self.mon_rect.right - self.mon_rect.left) - w_px) / 2;
        let top_px = self.mon_rect.bottom - h_px;

        let changed = w_px as u32 != self.renderer.width_px
            || h_px as u32 != self.renderer.height_px
            || left_px != self.win_left_px
            || top_px != self.win_top_px;
        if !changed {
            return;
        }
        self.win_left_px = left_px;
        self.win_top_px = top_px;
        let _ = self.renderer.resize(w_px as u32, h_px as u32, self.dpi);
        unsafe {
            let _ = SetWindowPos(
                self.dock_hwnd,
                HWND_TOPMOST,
                left_px,
                top_px,
                w_px,
                h_px,
                SWP_NOACTIVATE,
            );
        }
        if self.vis == DockVisibility::Shown || self.vis == DockVisibility::Hiding {
            let defer_dupl =
                self.config.auto_hide && !self.docked_on_desktop && self.slide.pos < 0.98;
            self.renderer
                .begin_capture_session(left_px, top_px, defer_dupl);
            self.render_frame();
        }
    }

    pub(super) fn compute_layout(&self, slide_offset_y: f32) -> DockLayoutRects {
        let cw = self.renderer.width_dip();
        let ch = self.renderer.height_dip();
        let pill_w = self.desired_pill_width_dip();
        let pill_h = self.pill_height_dip();
        let base_slot_w = self.slot_width_dip();
        let pill_left = (cw - pill_w) * 0.5;
        let pill_bottom = ch - PILL_BOTTOM_MARGIN_DIP + slide_offset_y;
        let pill_top = pill_bottom - pill_h;
        let pill = rect(pill_left, pill_top, pill_left + pill_w, pill_bottom);

        let mut x = pill_left + 12.0;
        let launchpad = rect(x, pill_top + 4.0, x + base_slot_w, pill_bottom - 4.0);
        x += base_slot_w;

        let launchpad_divider = if self.config.show_launchpad_divider && !self.apps.is_empty() {
            let r = rect(x, pill_top + 4.0, x + CUSTOM_SEP_SLOT_W_DIP, pill_bottom - 4.0);
            x += CUSTOM_SEP_SLOT_W_DIP;
            Some(r)
        } else {
            None
        };

        let mut apps = Vec::with_capacity(self.apps.len());
        let has_right_util = self.config.show_dock_finder || self.config.show_dock_trash;
        let trash_div_w = if has_right_util && self.config.show_trash_divider {
            CUSTOM_SEP_SLOT_W_DIP
        } else {
            0.0
        };
        let right_util_zone_w = trash_div_w
            + (if self.config.show_dock_finder {
                base_slot_w
            } else {
                0.0
            })
            + (if self.config.show_dock_trash {
                base_slot_w
            } else {
                0.0
            });
        let right_zone_w = right_util_zone_w
            + if self.shows_inline_status() {
                let pinned_tray_w = self.pinned_tray_icons.len() as f32 * 28.0;
                26.0
                    + pinned_tray_w
                    + 30.0
                    + (if self.status.has_battery { 30.0 } else { 0.0 })
                    + 54.0
                    + 32.0
                    + 13.0
                    + 12.0
            } else {
                12.0
            };
        let sep_count = self.apps.iter().filter(|a| a.is_separator).count();
        let real_app_count = self.apps.len().saturating_sub(sep_count);
        let sep_total_w = sep_count as f32 * CUSTOM_SEP_SLOT_W_DIP;
        let div1_used = if launchpad_divider.is_some() {
            CUSTOM_SEP_SLOT_W_DIP
        } else {
            0.0
        };
        let run_split_idx = self.running_divider_split_idx();
        let run_div_used = if run_split_idx.is_some() {
            CUSTOM_SEP_SLOT_W_DIP
        } else {
            0.0
        };
        let max_apps_w = (pill_w
            - 12.0
            - base_slot_w
            - div1_used
            - run_div_used
            - right_zone_w
            - sep_total_w)
            .max(0.0);
        let slot_w = if real_app_count == 0 {
            base_slot_w
        } else {
            // QA-11: Never force a minimum slot width larger than `max_apps_w / real_app_count`,
            // so Finder, Trash, and inline status ALWAYS stay strictly inside `pill.right <= canvas_w`!
            (max_apps_w / real_app_count as f32)
                .min(base_slot_w)
                .max(0.0)
        };

        let mut running_divider = None;
        for (idx, app) in self.apps.iter().enumerate() {
            if run_split_idx == Some(idx) {
                running_divider = Some(rect(
                    x,
                    pill_top + 4.0,
                    x + CUSTOM_SEP_SLOT_W_DIP,
                    pill_bottom - 4.0,
                ));
                x += CUSTOM_SEP_SLOT_W_DIP;
            }
            let w = if app.is_separator {
                CUSTOM_SEP_SLOT_W_DIP
            } else {
                slot_w
            };
            apps.push(rect(x, pill_top + 4.0, x + w, pill_bottom - 4.0));
            x += w;
        }

        let trash_divider = if has_right_util && self.config.show_trash_divider {
            let r = rect(x, pill_top + 4.0, x + CUSTOM_SEP_SLOT_W_DIP, pill_bottom - 4.0);
            x += CUSTOM_SEP_SLOT_W_DIP;
            Some(r)
        } else {
            None
        };
        let finder = if self.config.show_dock_finder {
            let r = rect(x, pill_top + 4.0, x + base_slot_w, pill_bottom - 4.0);
            x += base_slot_w;
            Some(r)
        } else {
            None
        };
        let trash = if self.config.show_dock_trash {
            let r = rect(x, pill_top + 4.0, x + base_slot_w, pill_bottom - 4.0);
            x += base_slot_w;
            Some(r)
        } else {
            None
        };

        let divider2_x = x + 6.5;
        x += 13.0;

        let cy = (pill_top + pill_bottom) * 0.5;
        let tray_btn = rect(x, cy - 17.0, x + 26.0, cy + 17.0);
        x += 26.0;
        let mut pinned_tray_btns = Vec::with_capacity(self.pinned_tray_icons.len());
        for _ in &self.pinned_tray_icons {
            pinned_tray_btns.push(rect(x, cy - 17.0, x + 28.0, cy + 17.0));
            x += 28.0;
        }
        let vol_btn = rect(x, cy - 17.0, x + 30.0, cy + 17.0);
        x += 30.0;
        let bat_btn = if self.status.has_battery {
            let r = rect(x, cy - 17.0, x + 30.0, cy + 17.0);
            x += 30.0;
            Some(r)
        } else {
            None
        };
        let clock_btn = rect(x, cy - 17.0, x + 54.0, cy + 17.0);
        x += 60.0;
        let desktop_btn = rect(x, cy - 17.0, x + 26.0, cy + 17.0);

        DockLayoutRects {
            pill,
            launchpad,
            launchpad_divider,
            apps,
            running_divider,
            trash_divider,
            finder,
            trash,
            divider2_x,
            tray_btn,
            pinned_tray_btns,
            vol_btn,
            bat_btn,
            clock_btn,
            desktop_btn,
        }
    }

    pub(super) fn hit_test(&self, x: f32, y: f32) -> Option<HitZone> {
        let layout = self.compute_layout(0.0);
        if point_in_rect(x, y, layout.launchpad) {
            return Some(HitZone::Launchpad);
        }
        if let Some(r) = layout.launchpad_divider {
            if point_in_rect(x, y, r) {
                return Some(HitZone::LaunchpadDivider);
            }
        }
        for (idx, &r) in layout.apps.iter().enumerate() {
            if point_in_rect(x, y, r) {
                return Some(HitZone::App(idx));
            }
        }
        if let Some(r) = layout.running_divider {
            if point_in_rect(x, y, r) {
                return Some(HitZone::RunningDivider);
            }
        }
        if let Some(r) = layout.trash_divider {
            if point_in_rect(x, y, r) {
                return Some(HitZone::TrashDivider);
            }
        }
        if let Some(fr) = layout.finder {
            if point_in_rect(x, y, fr) {
                return Some(HitZone::Finder);
            }
        }
        if let Some(tr) = layout.trash {
            if point_in_rect(x, y, tr) {
                return Some(HitZone::Trash);
            }
        }
        if !self.shows_inline_status() {
            return None;
        }
        if point_in_rect(x, y, layout.tray_btn) {
            return Some(HitZone::TrayPeek);
        }
        for (i, &r) in layout.pinned_tray_btns.iter().enumerate() {
            if point_in_rect(x, y, r) {
                return Some(HitZone::PinnedTray(i));
            }
        }
        if point_in_rect(x, y, layout.vol_btn) {
            return Some(HitZone::Volume);
        }
        if let Some(br) = layout.bat_btn {
            if point_in_rect(x, y, br) {
                return Some(HitZone::Battery);
            }
        }
        if point_in_rect(x, y, layout.clock_btn) {
            return Some(HitZone::Clock);
        }
        if point_in_rect(x, y, layout.desktop_btn) {
            return Some(HitZone::ShowDesktop);
        }
        None
    }
}

/// Determines the split index inside `config.pinned` separating the Left Pinned Zone (`0..split`)
/// from the Right Pinned Zone (`split..`) purely from dividers:
/// - Finds the rightmost divider at index `>= min_sep_idx`, where `min_sep_idx = 0` when the
///   built-in Launchpad divider is visible, or `1` when disabled (so a leading divider right after
///   Launchpad is not mistaken for the right fixed zone boundary).
/// - Falls back to `pinned.len()` when no right-zone divider exists (temp running apps appear just
///   to the left of Trash).
pub(super) fn compute_right_pinned_split(pinned: &[PinnedDockApp], show_launchpad_divider: bool) -> usize {
    let min_sep_idx = if show_launchpad_divider { 0 } else { 1 };
    pinned
        .iter()
        .enumerate()
        .rev()
        .find(|&(i, p)| i >= min_sep_idx && p.is_divider())
        .map(|(i, _)| i)
        .unwrap_or(pinned.len())
}

/// Computes the visual index in `apps` before which the auto-appearing macOS Transient Running
/// Divider (`┆`) should appear:
/// - Strictly separates Left Pinned Zone from Temp Running Zone (which sits to the LEFT of the
///   Right Pinned Zone's divider!).
/// - Returns `None` when there are no left pinned items, no remaining unpinned running apps in
///   the temp zone, or when the last left pinned item is already a manual divider (never draws
///   two adjacent vertical lines!).
pub(super) fn compute_running_divider_split(
    left_pinned_len: usize,
    unpinned_count: usize,
    last_left_pinned_is_sep: bool,
    unpinned_drag_in_left_zone: bool,
    unpinned_drag_in_right_zone: bool,
) -> Option<usize> {
    if left_pinned_len == 0 || last_left_pinned_is_sep || unpinned_count == 0 {
        return None;
    }
    let remaining_in_temp = if unpinned_drag_in_left_zone || unpinned_drag_in_right_zone {
        unpinned_count.saturating_sub(1)
    } else {
        unpinned_count
    };
    if remaining_in_temp == 0 {
        return None;
    }
    if unpinned_drag_in_left_zone {
        Some(left_pinned_len + 1)
    } else {
        Some(left_pinned_len)
    }
}

pub(super) fn fit_aspect_rect(bounds: RECT, src_w: i32, src_h: i32) -> RECT {
    let bw = (bounds.right - bounds.left).max(1) as f32;
    let bh = (bounds.bottom - bounds.top).max(1) as f32;
    let scale = (bw / src_w as f32).min(bh / src_h as f32);
    let dw = (src_w as f32 * scale).round() as i32;
    let dh = (src_h as f32 * scale).round() as i32;
    let left = bounds.left + ((bounds.right - bounds.left) - dw) / 2;
    let top = bounds.top + ((bounds.bottom - bounds.top) - dh) / 2;
    RECT {
        left,
        top,
        right: left + dw,
        bottom: top + dh,
    }
}

/// Computes exact signed distance in DIPs from cursor `pt_dip` to the Dock rounded capsule
/// (`0.0` anywhere inside the pill, positive outside) and returns `(outside_dip, smooth_weight)`
/// using a C2-continuous quintic falloff (`0.0` at `>= 136 DIP` -> `1.0` at the pill edge) so
/// approaching or leaving across the 24 DIP HWND canvas margin NEVER causes a sudden light jump!
pub(super) fn dock_cursor_proximity(pt_dip: (f32, f32), pill: D2D_RECT_F, radius: f32) -> (f32, f32) {
    const PROX_RANGE_DIP: f32 = 136.0;
    let cx = (pill.left + pill.right) * 0.5;
    let cy = (pill.top + pill.bottom) * 0.5;
    let hx = ((pill.right - pill.left) * 0.5).max(1.0);
    let hy = ((pill.bottom - pill.top) * 0.5).max(1.0);
    let r = radius.clamp(0.0, hx.min(hy));
    let qx = (pt_dip.0 - cx).abs() - hx + r;
    let qy = (pt_dip.1 - cy).abs() - hy + r;
    let dist = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
    let outside = dist.max(0.0);
    let t = (1.0 - outside / PROX_RANGE_DIP).clamp(0.0, 1.0);
    let weight = t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
    (outside, weight)
}
