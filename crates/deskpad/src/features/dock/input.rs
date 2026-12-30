use super::*;

impl LiquidGlassDockInner {
    pub(super) fn on_mouse_move(&mut self, x: f32, y: f32) {
        let layout_for_prox = self.compute_layout(0.0);
        let (_, target_glow) =
            dock_cursor_proximity((x, y), layout_for_prox.pill, self.pill_radius_dip());
        if self.mouse_glow <= 0.003 && target_glow > 0.0025 {
            self.mouse_glow_pos = (x, y);
        }
        self.mouse_dip = (x, y);
        self.mouse_glow_target = target_glow;
        if target_glow > 0.0025 {
            self.mouse_sweep_active_until = Some(Instant::now() + Duration::from_millis(180));
        }
        if !self.tracking_mouse_leave {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.dock_hwnd,
                dwHoverTime: 0,
            };
            unsafe {
                let _ = TrackMouseEvent(&mut tme);
            }
            self.tracking_mouse_leave = true;
        }
        // Smooth mid-flight interruption: if the user moves directly back onto the Dock pill while hiding, bounce it smoothly back up!
        if self.vis == DockVisibility::Hiding && self.hit_test(x, y).is_some() {
            self.show_dock();
        }
        let drag_state = if let Some(ref mut drag) = self.drag {
            drag.cur_x = x;
            drag.cur_y = y;
            let just_activated = !drag.active
                && ((x - drag.start_x).abs() >= 6.0 || (drag.start_y - y) >= 8.0);
            if just_activated {
                drag.active = true;
            }
            drag.detaching = drag.active
                && drag.kind != DockDragKind::UnpinnedApp
                && (drag.start_y - y) >= DETACH_PULL_THRESHOLD_DIP;
            Some((just_activated, drag.active, drag.detaching, drag.kind))
        } else {
            None
        };

        if let Some((just_activated, active, detaching, kind)) = drag_state {
            if just_activated {
                self.hide_preview();
            }
            if active {
                if !detaching {
                    match kind {
                        DockDragKind::BuiltinDivider { is_launchpad } => {
                            // Dragging either initial built-in divider into the app slots seamlessly
                            // converts it into a movable custom category divider right under the cursor!
                            let layout = self.compute_layout(0.0);
                            if is_launchpad && !self.apps.is_empty() {
                                if let (Some(div_r), Some(first_r)) =
                                    (layout.launchpad_divider, layout.apps.first().copied())
                                {
                                    let cur_dx = self
                                        .drag
                                        .as_ref()
                                        .map(|d| d.cur_x - d.start_x)
                                        .unwrap_or(0.0);
                                    let old_div_cx = (div_r.left + div_r.right) * 0.5;
                                    let drag_cx = old_div_cx + cur_dx;
                                    let first_cx = (first_r.left + first_r.right) * 0.5;
                                    if drag_cx > first_cx {
                                        let ins_app = 1.min(self.apps.len());
                                        let ins_cfg = self.pinned_cfg_insert_idx_for_app_pos(ins_app);
                                        self.config.show_launchpad_divider = false;
                                        let key = self.config.insert_divider_at(ins_cfg);
                                        self.apps.insert(
                                            ins_app,
                                            DockAppEntry {
                                                key,
                                                name: "分类竖条".to_string(),
                                                pinned: true,
                                                is_folder: false,
                                                is_separator: true,
                                                launch_path: None,
                                                target_exe: None,
                                                aumid: None,
                                                windows: Vec::new(),
                                                is_foreground: false,
                                                hover: Spring1D::new(1.0),
                                                bounce_t: 0.0,
                                                bounce_launch: false,
                                            },
                                        );
                                        let new_layout = self.compute_layout(0.0);
                                        let new_cx = new_layout
                                            .apps
                                            .get(ins_app)
                                            .map(|r| (r.left + r.right) * 0.5)
                                            .unwrap_or(old_div_cx);
                                        if let Some(ref mut d) = self.drag {
                                            d.kind = DockDragKind::PinnedSlot;
                                            d.slot_idx = ins_app;
                                            d.dragged_key = self
                                                .apps
                                                .get(ins_app)
                                                .map(|a| a.key.clone())
                                                .unwrap_or_default();
                                            d.start_x += new_cx - old_div_cx;
                                        }
                                    }
                                }
                            } else if !is_launchpad && !self.apps.is_empty() {
                                let last_app = self.apps.len() - 1;
                                if let (Some(div_r), Some(last_r)) =
                                    (layout.trash_divider, layout.apps.get(last_app).copied())
                                {
                                    let cur_dx = self
                                        .drag
                                        .as_ref()
                                        .map(|d| d.cur_x - d.start_x)
                                        .unwrap_or(0.0);
                                    let old_div_cx = (div_r.left + div_r.right) * 0.5;
                                    let drag_cx = old_div_cx + cur_dx;
                                    let last_cx = (last_r.left + last_r.right) * 0.5;
                                    if drag_cx < last_cx {
                                        let ins_cfg = self.pinned_cfg_insert_idx_for_app_pos(last_app);
                                        self.config.show_trash_divider = false;
                                        let key = self.config.insert_divider_at(ins_cfg);
                                        self.apps.insert(
                                            last_app,
                                            DockAppEntry {
                                                key,
                                                name: "分类竖条".to_string(),
                                                pinned: true,
                                                is_folder: false,
                                                is_separator: true,
                                                launch_path: None,
                                                target_exe: None,
                                                aumid: None,
                                                windows: Vec::new(),
                                                is_foreground: false,
                                                hover: Spring1D::new(1.0),
                                                bounce_t: 0.0,
                                                bounce_launch: false,
                                            },
                                        );
                                        let new_layout = self.compute_layout(0.0);
                                        let new_cx = new_layout
                                            .apps
                                            .get(last_app)
                                            .map(|r| (r.left + r.right) * 0.5)
                                            .unwrap_or(old_div_cx);
                                        if let Some(ref mut d) = self.drag {
                                            d.kind = DockDragKind::PinnedSlot;
                                            d.slot_idx = last_app;
                                            d.dragged_key = self
                                                .apps
                                                .get(last_app)
                                                .map(|a| a.key.clone())
                                                .unwrap_or_default();
                                            d.start_x += new_cx - old_div_cx;
                                        }
                                    }
                                }
                            }
                        }
                        DockDragKind::PinnedSlot => {
                            // Exact variable-width drag reorder across Left Pinned Zone, Temp Running Zone,
                            // custom category dividers, and Right Pinned Zone!
                            let total = self.apps.len();
                            if total > 1 {
                                loop {
                                    let layout = self.compute_layout(0.0);
                                    let Some(cur_idx) = self.drag.as_ref().map(|d| d.slot_idx) else {
                                        break;
                                    };
                                    if cur_idx >= total || cur_idx >= layout.apps.len() {
                                        break;
                                    }
                                    let cur_slot = layout.apps[cur_idx];
                                    let old_cx = (cur_slot.left + cur_slot.right) * 0.5;
                                    let cur_dx = self
                                        .drag
                                        .as_ref()
                                        .map(|d| d.cur_x - d.start_x)
                                        .unwrap_or(0.0);
                                    let drag_cx = old_cx + cur_dx;

                                    if cur_idx + 1 < total {
                                        let next_slot = layout.apps[cur_idx + 1];
                                        let next_cx = (next_slot.left + next_slot.right) * 0.5;
                                        if drag_cx > next_cx {
                                            if self.apps[cur_idx + 1].pinned {
                                                if let Some(cfg_cur) = self.pinned_cfg_idx_of_app(cur_idx) {
                                                    if cfg_cur + 1 < self.config.pinned.len() {
                                                        self.config.pinned.swap(cfg_cur, cfg_cur + 1);
                                                    }
                                                }
                                            }
                                            self.apps.swap(cur_idx, cur_idx + 1);
                                            if let Some(ref mut drag) = self.drag {
                                                drag.slot_idx = cur_idx + 1;
                                            }
                                            let nl = self.compute_layout(0.0);
                                            if let Some(&ns) = nl.apps.get(cur_idx + 1) {
                                                let new_cx = (ns.left + ns.right) * 0.5;
                                                if let Some(ref mut d) = self.drag {
                                                    d.start_x += new_cx - old_cx;
                                                }
                                            }
                                            continue;
                                        }
                                    }
                                    if cur_idx > 0 {
                                        let prev_slot = layout.apps[cur_idx - 1];
                                        let prev_cx = (prev_slot.left + prev_slot.right) * 0.5;
                                        if drag_cx < prev_cx {
                                            if self.apps[cur_idx - 1].pinned {
                                                if let Some(cfg_cur) = self.pinned_cfg_idx_of_app(cur_idx) {
                                                    if cfg_cur > 0 {
                                                        self.config.pinned.swap(cfg_cur, cfg_cur - 1);
                                                    }
                                                }
                                            }
                                            self.apps.swap(cur_idx, cur_idx - 1);
                                            if let Some(ref mut drag) = self.drag {
                                                drag.slot_idx = cur_idx - 1;
                                            }
                                            let nl = self.compute_layout(0.0);
                                            if let Some(&ns) = nl.apps.get(cur_idx - 1) {
                                                let new_cx = (ns.left + ns.right) * 0.5;
                                                if let Some(ref mut d) = self.drag {
                                                    d.start_x += new_cx - old_cx;
                                                }
                                            }
                                            continue;
                                        }
                                    }
                                    break;
                                }
                            }
                        }
                        DockDragKind::UnpinnedApp => {
                            // Unpinned running apps live strictly to the LEFT of the Right Pinned Zone's divider:
                            // - Reorder freely within Temp Running Zone (`left_len .. left_len + unpinned_n`)
                            // - Drag LEFT across `┆` into Left Pinned Zone -> auto-pin at dropped Left slot
                            // - Drag RIGHT across Right-Zone divider into Right Pinned Zone -> auto-pin at dropped Right slot!
                            let total = self.apps.len();
                            let left_len = self.left_pinned_len().min(total);
                            let unpinned_n = self.unpinned_count();
                            let can_pin = self
                                .drag
                                .as_ref()
                                .and_then(|d| self.apps.get(d.slot_idx))
                                .map(|a| a.launch_path.is_some())
                                .unwrap_or(false);
                            let min_idx = if can_pin { 0 } else { left_len };
                            let max_idx_excl = if can_pin {
                                total
                            } else {
                                (left_len + unpinned_n).min(total)
                            };
                            if total > 0 {
                                loop {
                                    let layout = self.compute_layout(0.0);
                                    let Some((cur_idx, pin_at_tail)) = self
                                        .drag
                                        .as_ref()
                                        .map(|d| (d.slot_idx, d.pin_at_tail))
                                    else {
                                        break;
                                    };
                                    if cur_idx >= total || cur_idx >= layout.apps.len() {
                                        break;
                                    }
                                    let cur_slot = layout.apps[cur_idx];
                                    let old_cx = (cur_slot.left + cur_slot.right) * 0.5;
                                    let cur_dx = self
                                        .drag
                                        .as_ref()
                                        .map(|d| d.cur_x - d.start_x)
                                        .unwrap_or(0.0);
                                    let drag_cx = old_cx + cur_dx;

                                    // Check crossing the auto-appearing RunningDivider (`┆`) into/out of Left Pinned tail
                                    if can_pin && left_len > 0 && cur_idx == left_len {
                                        if !pin_at_tail {
                                            if let Some(rd) = layout.running_divider {
                                                let rd_cx = (rd.left + rd.right) * 0.5;
                                                if drag_cx < rd_cx {
                                                    if let Some(ref mut d) = self.drag {
                                                        d.pin_at_tail = true;
                                                    }
                                                    let nl = self.compute_layout(0.0);
                                                    if let Some(&ns) = nl.apps.get(cur_idx) {
                                                        let new_cx = (ns.left + ns.right) * 0.5;
                                                        if let Some(ref mut d) = self.drag {
                                                            d.start_x += new_cx - old_cx;
                                                        }
                                                    }
                                                    continue;
                                                }
                                            }
                                        } else if let Some(rd) = layout.running_divider {
                                            let rd_cx = (rd.left + rd.right) * 0.5;
                                            if drag_cx > rd_cx {
                                                if let Some(ref mut d) = self.drag {
                                                    d.pin_at_tail = false;
                                                }
                                                let nl = self.compute_layout(0.0);
                                                if let Some(&ns) = nl.apps.get(cur_idx) {
                                                    let new_cx = (ns.left + ns.right) * 0.5;
                                                    if let Some(ref mut d) = self.drag {
                                                        d.start_x += new_cx - old_cx;
                                                    }
                                                }
                                                continue;
                                            }
                                        } else if drag_cx > old_cx + CUSTOM_SEP_SLOT_W_DIP * 0.9 {
                                            // Only 1 unpinned app: dragging back right restores RunningDivider!
                                            if let Some(ref mut d) = self.drag {
                                                d.pin_at_tail = false;
                                            }
                                            let nl = self.compute_layout(0.0);
                                            if let Some(&ns) = nl.apps.get(cur_idx) {
                                                let new_cx = (ns.left + ns.right) * 0.5;
                                                if let Some(ref mut d) = self.drag {
                                                    d.start_x += new_cx - old_cx;
                                                }
                                            }
                                            continue;
                                        }
                                    }

                                    if cur_idx + 1 < max_idx_excl {
                                        let next_slot = layout.apps[cur_idx + 1];
                                        let next_cx = (next_slot.left + next_slot.right) * 0.5;
                                        if drag_cx > next_cx {
                                            self.apps.swap(cur_idx, cur_idx + 1);
                                            if let Some(ref mut drag) = self.drag {
                                                drag.slot_idx = cur_idx + 1;
                                                if drag.slot_idx >= left_len {
                                                    drag.pin_at_tail = false;
                                                }
                                            }
                                            let nl = self.compute_layout(0.0);
                                            if let Some(&ns) = nl.apps.get(cur_idx + 1) {
                                                let new_cx = (ns.left + ns.right) * 0.5;
                                                if let Some(ref mut d) = self.drag {
                                                    d.start_x += new_cx - old_cx;
                                                }
                                            }
                                            continue;
                                        }
                                    }
                                    if cur_idx > min_idx {
                                        let prev_slot = layout.apps[cur_idx - 1];
                                        let prev_cx = (prev_slot.left + prev_slot.right) * 0.5;
                                        if drag_cx < prev_cx {
                                            self.apps.swap(cur_idx, cur_idx - 1);
                                            if let Some(ref mut drag) = self.drag {
                                                drag.slot_idx = cur_idx - 1;
                                                drag.pin_at_tail = false;
                                            }
                                            let nl = self.compute_layout(0.0);
                                            if let Some(&ns) = nl.apps.get(cur_idx - 1) {
                                                let new_cx = (ns.left + ns.right) * 0.5;
                                                if let Some(ref mut d) = self.drag {
                                                    d.start_x += new_cx - old_cx;
                                                }
                                            }
                                            continue;
                                        }
                                    }
                                    break;
                                }
                            }
                        }
                    }
                }
                self.needs_render = true;
                self.start_anim_timer();
                return;
            }
        }

        let new_hover = self.hit_test(x, y);
        let hover_changed = new_hover != self.hover;
        if hover_changed {
            self.hover = new_hover;
            self.hover_since = new_hover.map(|_| Instant::now());
            self.preview_suppress_until = None;
            if !matches!(new_hover, Some(HitZone::App(_) | HitZone::Finder))
                && !self.cursor_in_preview_window()
            {
                self.hide_preview();
            }
            self.start_anim_timer();
        }
        let glow_needs_step = (self.mouse_glow_target - self.mouse_glow).abs() > 0.003
            || (self.mouse_glow_target > 0.0025
                && (x - self.mouse_glow_pos.0).hypot(y - self.mouse_glow_pos.1) >= 0.8);
        if hover_changed {
            self.needs_render = true;
            self.start_anim_timer();
        } else if glow_needs_step {
            self.start_anim_timer();
        }
    }

    pub(super) fn on_mouse_leave(&mut self) {
        self.tracking_mouse_leave = false;
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_ok() {
            let _ = self.sync_cursor_sweep_from_point(pt);
        } else {
            self.mouse_glow_target = 0.0;
        }
        if self.drag.is_none() {
            if self.hover.is_some() {
                self.hover = None;
                self.hover_since = None;
            }
            if self.preview.visible && !self.cursor_in_preview_window() {
                self.hide_preview();
            }
            self.start_anim_timer();
        }
    }

    pub(super) fn cancel_active_drag(&mut self) {
        if self.drag.take().is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
            self.deferred_win_refresh_after_drag = true;
            self.flush_deferred_win_refresh();
            if self.vis == DockVisibility::Shown {
                self.request_render();
            }
        }
    }

    pub(super) fn flush_deferred_win_refresh(&mut self) {
        if self.deferred_win_refresh_after_drag && self.drag.is_none() {
            self.deferred_win_refresh_after_drag = false;
            self.refresh_running_apps();
            if self.vis == DockVisibility::Shown {
                self.request_render();
            }
        }
    }

    pub(super) fn on_lbutton_down(&mut self, x: f32, y: f32) {
        match self.hit_test(x, y) {
            Some(HitZone::App(idx)) if idx < self.apps.len() => {
                let kind = if self.apps[idx].pinned {
                    DockDragKind::PinnedSlot
                } else {
                    DockDragKind::UnpinnedApp
                };
                self.drag = Some(DockDrag {
                    kind,
                    slot_idx: idx,
                    dragged_key: self.apps[idx].key.clone(),
                    start_x: x,
                    start_y: y,
                    cur_x: x,
                    cur_y: y,
                    active: false,
                    detaching: false,
                    pin_at_tail: false,
                });
                unsafe {
                    SetCapture(self.dock_hwnd);
                }
            }
            Some(HitZone::LaunchpadDivider) => {
                self.drag = Some(DockDrag {
                    kind: DockDragKind::BuiltinDivider { is_launchpad: true },
                    slot_idx: 0,
                    dragged_key: String::new(),
                    start_x: x,
                    start_y: y,
                    cur_x: x,
                    cur_y: y,
                    active: false,
                    detaching: false,
                    pin_at_tail: false,
                });
                unsafe {
                    SetCapture(self.dock_hwnd);
                }
            }
            Some(HitZone::TrashDivider) => {
                self.drag = Some(DockDrag {
                    kind: DockDragKind::BuiltinDivider { is_launchpad: false },
                    slot_idx: 0,
                    dragged_key: String::new(),
                    start_x: x,
                    start_y: y,
                    cur_x: x,
                    cur_y: y,
                    active: false,
                    detaching: false,
                    pin_at_tail: false,
                });
                unsafe {
                    SetCapture(self.dock_hwnd);
                }
            }
            Some(HitZone::PinnedTray(idx)) => {
                let is_dbl = self
                    .pinned_tray_icons
                    .get(idx)
                    .map(|it| {
                        self.last_dock_tray_click
                            .map(|(prev_id, t)| prev_id == it.id && t.elapsed().as_millis() <= 420)
                            .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if let Some(it) = self.pinned_tray_icons.get(idx) {
                    self.last_dock_tray_click = if is_dbl {
                        None
                    } else {
                        Some((it.id, Instant::now()))
                    };
                }
                self.send_pinned_tray_event(
                    idx,
                    if is_dbl {
                        TrayMouseEvent::LeftDoubleClick
                    } else {
                        TrayMouseEvent::LeftDown
                    },
                );
            }
            _ => {}
        }
    }

    pub(super) fn on_lbutton_up(&mut self, x: f32, y: f32) {
        if let Some(drag) = self.drag.take() {
            unsafe {
                let _ = ReleaseCapture();
            }
            if drag.active {
                let mut refreshed = false;
                match drag.kind {
                    DockDragKind::PinnedSlot => {
                        if drag.detaching {
                            let target_slot = if self
                                .apps
                                .get(drag.slot_idx)
                                .map(|a| a.key == drag.dragged_key)
                                .unwrap_or(false)
                            {
                                Some(drag.slot_idx)
                            } else {
                                self.apps
                                    .iter()
                                    .position(|a| a.pinned && a.key == drag.dragged_key)
                            };
                            if let Some(slot_idx) = target_slot {
                                if let Some(cfg_idx) = self.pinned_cfg_idx_of_app(slot_idx) {
                                    if cfg_idx < self.config.pinned.len() {
                                        self.config.pinned.remove(cfg_idx);
                                        self.config.save();
                                        self.deferred_win_refresh_after_drag = false;
                                        self.refresh_running_apps();
                                        refreshed = true;
                                    }
                                }
                            }
                        } else {
                            self.config.save();
                            // Re-assemble cleanly if a pinned slot crossed dividers / temp apps
                            self.deferred_win_refresh_after_drag = false;
                            self.refresh_running_apps();
                            refreshed = true;
                        }
                    }
                    DockDragKind::BuiltinDivider { is_launchpad } => {
                        if drag.detaching {
                            if is_launchpad {
                                self.config.show_launchpad_divider = false;
                            } else {
                                self.config.show_trash_divider = false;
                            }
                            self.config.save();
                            self.deferred_win_refresh_after_drag = false;
                            self.refresh_running_apps();
                            refreshed = true;
                        }
                    }
                    DockDragKind::UnpinnedApp => {
                        let should_pin = self.is_unpinned_drag_pinning(&drag);
                        if should_pin {
                            let target_slot = if self
                                .apps
                                .get(drag.slot_idx)
                                .map(|a| a.key == drag.dragged_key)
                                .unwrap_or(false)
                            {
                                Some(drag.slot_idx)
                            } else {
                                self.apps
                                    .iter()
                                    .position(|a| !a.pinned && a.key == drag.dragged_key)
                            };
                            if let Some(slot_idx) = target_slot {
                                let insert_idx = self.pinned_cfg_insert_idx_for_app_pos(slot_idx);
                                if let Some(app) = self.apps.get(slot_idx).cloned() {
                                    if let Some(pinned_app) = pinned_app_from_dock_entry(&app) {
                                        self.config.insert_pinned_app_at(insert_idx, pinned_app);
                                        self.deferred_win_refresh_after_drag = false;
                                        self.refresh_running_apps();
                                        refreshed = true;
                                    }
                                }
                            }
                        } else {
                            // Persist dragged order for unpinned running apps in this session
                            self.unpinned_order = self
                                .apps
                                .iter()
                                .filter(|a| !a.pinned)
                                .map(|a| a.key.clone())
                                .collect();
                        }
                    }
                }
                if !refreshed {
                    self.flush_deferred_win_refresh();
                }
                self.render_frame();
                return;
            }
            self.flush_deferred_win_refresh();
        }

        let Some(zone) = self.hit_test(x, y) else {
            return;
        };
        match zone {
            HitZone::Launchpad => {
                self.hide_preview();
                unsafe {
                    let _ = PostMessageW(self.ipc_hwnd, WM_DESKPAD_TOGGLE, WPARAM(0), LPARAM(0));
                }
            }
            HitZone::App(idx) => {
                self.hide_preview();
                // Keep hover preview quiet for 650ms after clicking an icon (cleared immediately if
                // moving to a different icon) so rapid minimize/restore clicks never rebuild DWM
                // thumbnail previews mid-animation!
                let now = Instant::now();
                self.preview_suppress_until = Some(now + Duration::from_millis(650));
                self.hover_since = Some(now);
                let mut launch_job: Option<(PathBuf, bool, String)> = None;
                let mut tray_wake_job: Option<(TrayIconItem, RECT, Option<(PathBuf, bool, String)>)> =
                    None;
                let mut clicked_entry: Option<DockAppEntry> = None;

                let matched_tray_for_empty = self.apps.get(idx).and_then(|app| {
                    if !app.is_separator && app.windows.is_empty() {
                        self.find_matching_tray_icon(app).cloned()
                    } else {
                        None
                    }
                });
                let slot_anchor_rect = if matched_tray_for_empty.is_some() {
                    let layout = self.compute_layout(0.0);
                    let s = self.dpi / 96.0;
                    layout
                        .apps
                        .get(idx)
                        .map(|r| RECT {
                            left: self.win_left_px + (r.left * s).round() as i32,
                            top: self.win_top_px + (r.top * s).round() as i32,
                            right: self.win_left_px + (r.right * s).round() as i32,
                            bottom: self.win_top_px + (r.bottom * s).round() as i32,
                        })
                        .unwrap_or(self.mon_rect)
                } else {
                    self.mon_rect
                };

                if let Some(app) = self.apps.get_mut(idx) {
                    if app.is_separator {
                        return;
                    }
                    clicked_entry = Some(app.clone());
                    if !app.windows.is_empty() {
                        let wins = app.windows.clone();
                        window_tracker::activate_or_toggle_app_group(&wins);
                    } else if let Some(tray) = matched_tray_for_empty {
                        // macOS-style single-instance wake: app is logged in & resident in the tray
                        // (e.g. WeChat / QQ / NetEase / Clash / Everything) -> wake its existing window
                        // directly via TrayProxy instead of spawning a duplicate `.exe`!
                        app.bounce_t = 0.72;
                        app.bounce_launch = false;
                        let fallback = app.launch_path.as_ref().map(|path| {
                            (
                                app_vault::resolve_live_path(path),
                                app.is_folder,
                                app.name.clone(),
                            )
                        });
                        tray_wake_job = Some((tray, slot_anchor_rect, fallback));
                    } else if let Some(ref path) = app.launch_path {
                        app.bounce_t = 1.0;
                        app.bounce_launch = !app.is_folder;
                        let live = app_vault::resolve_live_path(path);
                        launch_job = Some((live, app.is_folder, app.name.clone()));
                    }
                }
                if let Some(ref entry) = clicked_entry {
                    self.clear_alert_for_dock_entry(entry);
                }
                if let Some((tray, anchor, fallback)) = tray_wake_job {
                    match self.wake_app_from_tray(&tray, anchor) {
                        TrayClickResult::Sent => {
                            self.start_anim_timer();
                        }
                        TrayClickResult::DeadWindow => {
                            self.refresh_tray_icons();
                            launch_job = fallback;
                        }
                        TrayClickResult::ElevationBlocked => {
                            launch_job = fallback;
                        }
                    }
                }
                if let Some((live, is_folder, name)) = launch_job {
                    self.begin_pending_launch_focus(is_folder, if is_folder { Some(&name) } else { None });
                    launch_dock_entry_path(&live);
                    self.start_anim_timer();
                }
            }
            HitZone::LaunchpadDivider | HitZone::RunningDivider | HitZone::TrashDivider => {}
            HitZone::Finder => {
                self.hide_preview();
                let now = Instant::now();
                self.preview_suppress_until = Some(now + Duration::from_millis(650));
                self.hover_since = Some(now);
                if !self.finder_windows.is_empty() {
                    let wins = self.finder_windows.clone();
                    window_tracker::activate_or_toggle_app_group(&wins);
                } else {
                    self.finder_bounce_t = 1.0;
                    self.finder_bounce_launch = true;
                    self.begin_pending_launch_focus(true, None);
                    launch_finder_window(None);
                    self.start_anim_timer();
                }
            }
            HitZone::Trash => {
                self.hide_preview();
                self.trash_bounce_t = 1.0;
                self.begin_pending_launch_focus(true, Some("回收站"));
                system_status::open_recycle_bin();
                self.start_anim_timer();
            }
            HitZone::TrayPeek => {
                if let Some(ref proxy) = self.tray_proxy {
                    proxy.ensure_topmost_if_needed();
                }
                self.refresh_tray_icons();
                self.open_status_flyout(FlyoutKind::Tray);
            }
            HitZone::PinnedTray(idx) => {
                self.send_pinned_tray_event(idx, TrayMouseEvent::LeftUp);
            }
            HitZone::Volume => {
                self.open_status_flyout(FlyoutKind::Volume);
            }
            HitZone::Battery => {
                self.open_status_flyout(FlyoutKind::Battery);
            }
            HitZone::Clock => {
                self.open_status_flyout(FlyoutKind::Clock);
            }
            HitZone::ShowDesktop => {
                self.hide_preview();
                if let Some(ref mut f) = self.flyout {
                    f.hide_immediately();
                }
                let excl = self.own_hwnds();
                system_status::toggle_show_desktop(&excl);
                self.sync_desktop_docked_state();
            }
        }
    }

    /// Handles dragging & dropping files onto the Dock:
    /// - Regular documents/images/videos/code dropped directly over an app icon -> opens them in THAT app!
    /// - `.lnk` / `.exe` / `.url` / `.appref-ms` / folders -> pins straight into the Dock at the dropped slot!
    pub(super) fn on_drop_files(&mut self, hdrop: HDROP) {
        unsafe {
            let mut pt = POINT::default();
            let _ = DragQueryPoint(hdrop, &mut pt);
            let drop_x_dip = pt.x as f32 * 96.0 / self.dpi;
            let drop_y_dip = pt.y as f32 * 96.0 / self.dpi;

            let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None).min(256);
            let mut dropped_paths: Vec<PathBuf> = Vec::with_capacity(count as usize);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None);
                if len == 0 {
                    continue;
                }
                let mut buf = vec![0u16; len as usize + 1];
                let got = DragQueryFileW(hdrop, i, Some(&mut buf));
                if got > 0 {
                    dropped_paths.push(PathBuf::from(String::from_utf16_lossy(&buf[..got as usize])));
                }
            }
            DragFinish(hdrop);

            if dropped_paths.is_empty() {
                return;
            }

            let layout = self.compute_layout(0.0);

            // 1. Dropped onto the Dock Recycle Bin -> safely recycle all dropped files/folders!
            //    When built-in Finder sits directly adjacent on the left, NEVER bleed Trash's left
            //    hitbox into Finder's right 4 DIP (prevents accidental silent file deletion!).
            if let Some(tr) = layout.trash {
                let tr_left = if layout.finder.is_some() {
                    tr.left
                } else {
                    tr.left - 4.0
                };
                if drop_x_dip >= tr_left
                    && drop_x_dip <= tr.right + 8.0
                    && drop_y_dip >= layout.pill.top - 16.0
                    && drop_y_dip <= layout.pill.bottom + 12.0
                {
                    self.trash_bounce_t = 1.0;
                    system_status::recycle_files_async(
                        dropped_paths,
                        self.dock_hwnd,
                        WM_TRASH_UPDATED,
                    );
                    self.start_anim_timer();
                    self.render_frame();
                    return;
                }
            }

            // 1.5 Dropped onto the built-in Finder (访达) -> open folders or reveal files in Explorer!
            if let Some(fr) = layout.finder {
                let fr_left = if layout.trash_divider.is_some() {
                    fr.left - 4.0
                } else {
                    fr.left
                };
                let fr_right = if layout.trash.is_some() {
                    fr.right
                } else {
                    fr.right + 4.0
                };
                if drop_x_dip >= fr_left
                    && drop_x_dip < fr_right
                    && drop_y_dip >= layout.pill.top - 16.0
                    && drop_y_dip <= layout.pill.bottom + 12.0
                {
                    self.finder_bounce_t = 1.0;
                    self.finder_bounce_launch = false;
                    self.begin_pending_launch_focus(true, None);
                    for p in dropped_paths.iter().take(4) {
                        if p.is_dir() {
                            launch_dock_entry_path(p);
                        } else {
                            system_status::reveal_in_explorer(p);
                        }
                    }
                    self.start_anim_timer();
                    self.render_frame();
                    return;
                }
            }

            let target_idx = layout.apps.iter().enumerate().find_map(|(idx, &r)| {
                if self.apps.get(idx).map(|a| a.is_separator).unwrap_or(false) {
                    return None;
                }
                if drop_x_dip >= r.left - 2.0
                    && drop_x_dip <= r.right + 2.0
                    && drop_y_dip >= layout.pill.top - 16.0
                    && drop_y_dip <= layout.pill.bottom + 12.0
                {
                    Some(idx)
                } else {
                    None
                }
            });

            // 2. Dropped directly onto a pinned custom Folder -> move/copy files straight into that folder!
            if let Some(idx) = target_idx {
                if let Some(app) = self.apps.get_mut(idx) {
                    if app.is_folder {
                        if let Some(dest) = app.launch_path.clone() {
                            if dest.is_dir() {
                                let force_copy = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                                app.bounce_t = 1.0;
                                app.bounce_launch = false;
                                system_status::move_or_copy_files_to_folder_async(
                                    dropped_paths,
                                    dest,
                                    force_copy,
                                );
                                self.start_anim_timer();
                                self.render_frame();
                                return;
                            }
                        }
                    }
                }
            }

            let all_are_pin_targets = dropped_paths.iter().all(|p| {
                if p.is_dir() {
                    return true;
                }
                let ext = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.to_ascii_lowercase())
                    .unwrap_or_default();
                matches!(ext.as_str(), "lnk" | "exe" | "url" | "appref-ms" | "bat" | "cmd")
            });

            // 3. Regular documents/media/code dropped directly over a Dock app icon -> open with that app!
            if !all_are_pin_targets {
                if let Some(idx) = target_idx {
                    let mut drop_launch: Option<PathBuf> = None;
                    if let Some(app) = self.apps.get_mut(idx) {
                        if let Some(ref lp) = app.launch_path {
                            let live = app_vault::resolve_live_path(lp);
                            app.bounce_t = 1.0;
                            app.bounce_launch = true;
                            drop_launch = Some(live);
                        }
                    }
                    if let Some(live) = drop_launch {
                        self.begin_pending_launch_focus(false, None);
                        shortcuts::launch_app_with_files(&live, &dropped_paths);
                        self.start_anim_timer();
                        self.render_frame();
                        return;
                    }
                }
            }

            // 4. Otherwise pin shortcuts / executables / custom folders cleanly into the Dock!
            let mut insert_idx = self.pinned_insert_idx_for_x_dip(drop_x_dip, &layout);

            let mut added_keys = Vec::new();
            for path in &dropped_paths {
                if let Some(key) = self.config.pin_from_dropped_path(path, insert_idx) {
                    insert_idx += 1;
                    added_keys.push(key);
                }
            }

            if !added_keys.is_empty() {
                self.refresh_running_apps();
                for app in &mut self.apps {
                    if added_keys.contains(&app.key) {
                        app.bounce_t = 1.0;
                    }
                }
                self.start_anim_timer();
                self.render_frame();
            }
        }
    }

    pub(super) fn open_status_flyout(&mut self, kind: FlyoutKind) {
        self.hide_preview();
        if let Some(ref mut cm) = self.context_menu {
            cm.close();
        }
        let layout = self.compute_layout(0.0);
        let anchor_dip = match kind {
            FlyoutKind::Tray
            | FlyoutKind::Bluetooth
            | FlyoutKind::Network
            | FlyoutKind::Brightness => (layout.tray_btn.left + layout.tray_btn.right) * 0.5,
            FlyoutKind::Media | FlyoutKind::Settings => {
                (layout.pill.left + layout.pill.right) * 0.5
            }
            FlyoutKind::Volume => (layout.vol_btn.left + layout.vol_btn.right) * 0.5,
            FlyoutKind::Battery => layout
                .bat_btn
                .map(|r| (r.left + r.right) * 0.5)
                .unwrap_or((layout.vol_btn.left + layout.vol_btn.right) * 0.5),
            FlyoutKind::Clock => (layout.clock_btn.left + layout.clock_btn.right) * 0.5,
        };
        let scale = self.dpi / 96.0;
        let anchor_screen_cx = self.win_left_px + (anchor_dip * scale).round() as i32;
        let pill_top_screen_y = self.mon_rect.bottom
            - ((self.pill_height_dip() + PILL_BOTTOM_MARGIN_DIP) * scale).round() as i32;
        if kind == FlyoutKind::Battery {
            self.sync_do_not_disturb_now();
            self.sync_control_states_ui();
        }
        if let Some(ref mut flyout) = self.flyout {
            if kind == FlyoutKind::Settings {
                flyout.set_settings_config(self.config.clone());
                flyout.set_hotkey_conflicts(
                    self.screenshot_hotkey_conflict,
                    self.clipboard_hotkey_conflict,
                );
                flyout.set_update_snapshot(updater::get_snapshot());
            }
            flyout.toggle(
                kind,
                FlyoutAnchorEdge::Bottom,
                anchor_screen_cx,
                pill_top_screen_y,
                self.mon_rect,
                self.dpi,
            );
        }
    }

    pub(super) fn on_mbutton_up(&mut self, x: f32, y: f32) {
        match self.hit_test(x, y) {
            Some(HitZone::App(idx)) => {
                let mut mid_launch: Option<(PathBuf, bool, String)> = None;
                if let Some(app) = self.apps.get_mut(idx) {
                    if let Some(ref path) = app.launch_path {
                        app.bounce_t = 1.0;
                        app.bounce_launch = !app.is_folder;
                        let live = app_vault::resolve_live_path(path);
                        mid_launch = Some((live, app.is_folder, app.name.clone()));
                    }
                }
                if let Some((live, is_folder, name)) = mid_launch {
                    self.begin_pending_launch_focus(is_folder, if is_folder { Some(&name) } else { None });
                    launch_dock_entry_path(&live);
                    self.start_anim_timer();
                }
            }
            Some(HitZone::Finder) => {
                self.finder_bounce_t = 1.0;
                self.finder_bounce_launch = true;
                self.begin_pending_launch_focus(true, None);
                launch_finder_window(None);
                self.start_anim_timer();
            }
            Some(HitZone::PinnedTray(idx)) => {
                if let Some(pin_key) = self.pinned_tray_icons.get(idx).map(|it| it.pin_key.clone()) {
                    self.config.toggle_tray_pin(&pin_key);
                    self.refresh_tray_icons();
                }
            }
            Some(HitZone::Volume) => {
                system_status::toggle_master_mute();
                self.status = system_status::query_system_status();
                self.render_frame();
            }
            _ => {}
        }
    }

    pub(super) fn on_mouse_wheel(&mut self, delta: i16) {
        if self.hover == Some(HitZone::Volume) {
            let step = if delta > 0 { 4 } else { -4 };
            system_status::adjust_master_volume(step);
            self.status = system_status::query_system_status();
            self.render_frame();
        }
    }

    pub(super) fn on_rbutton_down(&mut self, x: f32, y: f32) {
        if let Some(HitZone::PinnedTray(idx)) = self.hit_test(x, y) {
            self.send_pinned_tray_event(idx, TrayMouseEvent::RightDown);
        }
    }

    pub(super) fn on_rbutton_up(&mut self, x: f32, y: f32) {
        self.hide_preview();
        let zone = self.hit_test(x, y);
        // Right-clicking a pinned tray icon directly on the Dock opens THAT app's authentic native tray menu!
        if let Some(HitZone::PinnedTray(idx)) = zone {
            self.send_pinned_tray_event(idx, TrayMouseEvent::RightUp);
            return;
        }
        if let Some(ref mut f) = self.flyout {
            f.hide_immediately();
        }
        let mut pt = POINT::default();
        let _ = unsafe { GetCursorPos(&mut pt) };

        if matches!(zone, Some(HitZone::LaunchpadDivider | HitZone::TrashDivider)) {
            let is_launchpad = zone == Some(HitZone::LaunchpadDivider);
            let items = vec![MenuItem::danger(402, "删除此竖条")];
            self.pending_menu_ctx = PendingContextMenu::BuiltinDivider { is_launchpad };
            self.menu_open = true;
            if let Some(ref mut cm) = self.context_menu {
                cm.show(
                    items,
                    pt,
                    self.mon_rect,
                    self.dpi,
                    false,
                    self.panel_light_theme,
                );
            }
            return;
        }

        if let Some(HitZone::Finder) = zone {
            let mut items = vec![
                MenuItem::action(311, "打开新窗口"),
                MenuItem::action(312, "打开此电脑"),
                MenuItem::action(313, "打开下载文件夹"),
                MenuItem::action(314, "打开桌面文件夹"),
            ];
            if !self.finder_windows.is_empty() {
                items.push(MenuItem::Separator);
                let close_label = if self.finder_windows.len() > 1 {
                    format!("关闭全部窗口 ({})", self.finder_windows.len())
                } else {
                    "关闭窗口".to_string()
                };
                items.push(MenuItem::danger(315, close_label));
            }
            items.push(MenuItem::Separator);
            items.push(MenuItem::action(316, "从软件坞隐藏访达"));
            self.pending_menu_ctx = PendingContextMenu::Finder;
            self.menu_open = true;
            if let Some(ref mut cm) = self.context_menu {
                cm.show(
                    items,
                    pt,
                    self.mon_rect,
                    self.dpi,
                    false,
                    self.panel_light_theme,
                );
            }
            return;
        }

        if let Some(HitZone::Trash) = zone {
            self.refresh_trash_status();
            let mut items = vec![MenuItem::action(301, "打开废纸篓")];
            if !self.trash_status.is_empty() {
                items.push(MenuItem::danger(
                    302,
                    format!(
                        "清空废纸篓（{} 项 · {}）",
                        self.trash_status.item_count,
                        system_status::format_bytes_human(self.trash_status.total_bytes)
                    ),
                ));
            }
            items.push(MenuItem::Separator);
            items.push(MenuItem::action(303, "从软件坞隐藏废纸篓"));
            self.pending_menu_ctx = PendingContextMenu::Trash;
            self.menu_open = true;
            if let Some(ref mut cm) = self.context_menu {
                cm.show(
                    items,
                    pt,
                    self.mon_rect,
                    self.dpi,
                    false,
                    self.panel_light_theme,
                );
            }
            return;
        }

        if let Some(HitZone::App(idx)) = zone {
            if let Some(app) = self.apps.get(idx).cloned() {
                if app.is_separator {
                    let items = vec![MenuItem::danger(401, "删除此分类竖条")];
                    self.pending_menu_ctx = PendingContextMenu::Separator {
                        match_key: app.key,
                    };
                    self.menu_open = true;
                    if let Some(ref mut cm) = self.context_menu {
                        cm.show(
                            items,
                            pt,
                            self.mon_rect,
                            self.dpi,
                            false,
                            self.panel_light_theme,
                        );
                    }
                    return;
                }
                let pinned_idx = self.pinned_cfg_idx_of_app(idx);
                let in_tray_only =
                    app.windows.is_empty() && self.find_matching_tray_icon(&app).is_some();
                let mut items = Vec::new();
                if in_tray_only {
                    items.push(MenuItem::action(107, "显示主窗口"));
                }
                if app.launch_path.is_some() {
                    items.push(MenuItem::action(
                        101,
                        if app.is_folder {
                            "在资源管理器中打开"
                        } else {
                            "打开新窗口"
                        },
                    ));
                }
                if pinned_idx.is_some() {
                    items.push(MenuItem::Separator);
                    items.push(MenuItem::action(105, "在左侧插入分类竖条"));
                    items.push(MenuItem::action(106, "在右侧插入分类竖条"));
                }
                if app.pinned {
                    items.push(MenuItem::action(102, "从软件坞取消固定"));
                } else if app.launch_path.is_some() {
                    items.push(MenuItem::action(103, "固定到软件坞"));
                }
                if !app.windows.is_empty() {
                    items.push(MenuItem::Separator);
                    items.push(MenuItem::danger(
                        104,
                        if app.windows.len() > 1 {
                            "关闭全部窗口"
                        } else {
                            "关闭窗口"
                        },
                    ));
                }
                if !items.is_empty() {
                    self.pending_menu_ctx = PendingContextMenu::App { app, pinned_idx };
                    self.menu_open = true;
                    if let Some(ref mut cm) = self.context_menu {
                        cm.show(
                            items,
                            pt,
                            self.mon_rect,
                            self.dpi,
                            false,
                            self.panel_light_theme,
                        );
                    }
                    return;
                }
            }
        }

        self.open_global_context_menu(false, Some(x), None, None);
    }

    pub(super) fn open_global_context_menu(
        &mut self,
        from_top_bar: bool,
        click_x_dip: Option<f32>,
        active_app_ctx: Option<(String, Option<String>)>,
        anchor_mon: Option<(RECT, f32)>,
    ) {
        if let Some(ref mut f) = self.flyout {
            f.hide_immediately();
        }
        let mut pt = POINT::default();
        let _ = unsafe { GetCursorPos(&mut pt) };

        let mut items = Vec::new();
        if let Some(ver) = updater::get_snapshot().available_version() {
            items.push(MenuItem::action_with_trailing(
                219,
                format!("发现新版本 v{} · 立即更新", ver),
                "↓",
            ));
            items.push(MenuItem::Separator);
        }
        items.push(MenuItem::action(201, "打开 DeskPad 启动台"));
        items.push(MenuItem::action_with_trailing(
            223,
            "区域截图 / 贴图",
            self.config.screenshot_hotkey.display_label(),
        ));
        items.push(MenuItem::action_with_trailing(
            224,
            "剪贴板历史",
            self.config.clipboard_hotkey.display_label(),
        ));
        items.push(MenuItem::Separator);
        items.push(MenuItem::action(216, "添加文件夹到软件坞..."));
        items.push(MenuItem::action(217, "添加分类竖条"));
        if !self.config.show_launchpad_divider || !self.config.show_trash_divider {
            items.push(MenuItem::action(218, "恢复默认分隔竖条"));
        }
        items.push(MenuItem::action(220, "从系统任务栏克隆固定应用"));
        if DockConfig::has_pre_clone_backup() {
            items.push(MenuItem::action(221, "还原克隆前的软件坞备份"));
        }
        items.push(MenuItem::action_with_trailing(
            225,
            "软件坞主题",
            self.config
                .dock_theme_mode
                .menu_trailing_label(self.dock_dark_theme),
        ));
        items.push(MenuItem::action_with_trailing(215, "偏好设置...", "›"));
        if from_top_bar {
            items.push(MenuItem::toggle(
                222,
                "顶栏显示 CPU / 内存 / GPU 占用",
                self.config.top_bar_show_perf_monitor,
            ));
        }
        items.push(MenuItem::Separator);
        items.push(MenuItem::action(205, "收纳桌面应用到启动台"));
        items.push(MenuItem::action(206, "还原桌面应用图标"));

        let mut toggle_game_exe: Option<String> = None;
        if let Some((label, Some(exe))) = active_app_ctx {
            if !exe.is_empty() {
                let blacklisted = self.config.is_game_blacklisted(&exe);
                let txt = if blacklisted {
                    format!("将「{}」移出游戏免打扰", label)
                } else {
                    format!("将「{}」加入游戏免打扰", label)
                };
                items.push(MenuItem::Separator);
                items.push(MenuItem::toggle(213, txt, blacklisted));
                toggle_game_exe = Some(exe);
            }
        }

        items.push(MenuItem::Separator);
        items.push(MenuItem::action(207, "电源与性能方案"));
        items.push(MenuItem::action(208, "任务管理器"));
        items.push(MenuItem::Separator);
        items.push(MenuItem::danger(209, "退出 DeskPad（并恢复原生任务栏）"));

        let (ctx_mon, ctx_dpi) = anchor_mon.unwrap_or((self.mon_rect, self.dpi));
        self.pending_menu_ctx = PendingContextMenu::Global {
            from_top_bar,
            click_x_dip,
            toggle_game_exe,
            anchor_mon,
        };
        self.menu_open = true;
        if let Some(ref mut cm) = self.context_menu {
            cm.show(
                items,
                pt,
                ctx_mon,
                ctx_dpi,
                from_top_bar,
                self.panel_light_theme,
            );
        }
    }

    pub(super) fn handle_context_menu_cmd(&mut self, cmd: u32) {
        let ctx = std::mem::replace(&mut self.pending_menu_ctx, PendingContextMenu::None);
        self.menu_open = false;
        self.leave_since = None;
        self.last_frame = Instant::now();

        match ctx {
            PendingContextMenu::App { app, pinned_idx } => match cmd {
                107 => {
                    let woken = if let Some(tray) = self.find_matching_tray_icon(&app).cloned() {
                        self.wake_app_from_tray(&tray, self.mon_rect) == TrayClickResult::Sent
                    } else {
                        false
                    };
                    if !woken {
                        if let Some(ref p) = app.launch_path {
                            let live = app_vault::resolve_live_path(p);
                            self.begin_pending_launch_focus(
                                app.is_folder,
                                if app.is_folder { Some(&app.name) } else { None },
                            );
                            launch_dock_entry_path(&live);
                        }
                    }
                }
                101 => {
                    if let Some(ref p) = app.launch_path {
                        let live = app_vault::resolve_live_path(p);
                        self.begin_pending_launch_focus(
                            app.is_folder,
                            if app.is_folder { Some(&app.name) } else { None },
                        );
                        launch_dock_entry_path(&live);
                    }
                }
                102 => {
                    self.config.unpin_app(&app.key);
                    self.refresh_running_apps();
                }
                103 => {
                    if let Some(pinned_app) = pinned_app_from_dock_entry(&app) {
                        let insert_idx = self.left_pinned_len();
                        self.config.insert_pinned_app_at(insert_idx, pinned_app);
                        self.refresh_running_apps();
                    }
                }
                104 => {
                    for w in &app.windows {
                        window_tracker::close_window(w.hwnd);
                    }
                }
                105 => {
                    if let Some(idx) = pinned_idx {
                        self.config.insert_divider_at(idx);
                        self.refresh_running_apps();
                        if self.vis == DockVisibility::Shown {
                            self.request_render();
                        }
                    }
                }
                106 => {
                    if let Some(idx) = pinned_idx {
                        self.config.insert_divider_at(idx + 1);
                        self.refresh_running_apps();
                        if self.vis == DockVisibility::Shown {
                            self.request_render();
                        }
                    }
                }
                _ => {}
            },
            PendingContextMenu::Separator { match_key } => {
                if cmd == 401 {
                    self.config.unpin_app(&match_key);
                    self.refresh_running_apps();
                    if self.vis == DockVisibility::Shown {
                        self.request_render();
                    }
                }
            }
            PendingContextMenu::BuiltinDivider { is_launchpad } => {
                if cmd == 402 {
                    if is_launchpad {
                        self.config.show_launchpad_divider = false;
                    } else {
                        self.config.show_trash_divider = false;
                    }
                    self.config.save();
                    self.update_dock_window_geometry();
                    if self.vis == DockVisibility::Shown {
                        self.request_render();
                    }
                }
            }
            PendingContextMenu::Finder => match cmd {
                311 => {
                    self.finder_bounce_t = 1.0;
                    self.finder_bounce_launch = true;
                    self.begin_pending_launch_focus(true, None);
                    launch_finder_window(None);
                    self.start_anim_timer();
                }
                312 => {
                    self.finder_bounce_t = 1.0;
                    self.finder_bounce_launch = true;
                    self.begin_pending_launch_focus(true, Some("此电脑"));
                    launch_finder_window(Some("shell:MyComputerFolder"));
                    self.start_anim_timer();
                }
                313 => {
                    self.finder_bounce_t = 1.0;
                    self.finder_bounce_launch = true;
                    self.begin_pending_launch_focus(true, Some("下载"));
                    launch_finder_window(Some("shell:Downloads"));
                    self.start_anim_timer();
                }
                314 => {
                    self.finder_bounce_t = 1.0;
                    self.finder_bounce_launch = true;
                    self.begin_pending_launch_focus(true, Some("桌面"));
                    launch_finder_window(Some("shell:Desktop"));
                    self.start_anim_timer();
                }
                315 => {
                    let wins = self.finder_windows.clone();
                    for w in wins {
                        window_tracker::close_window(w.hwnd);
                    }
                }
                316 => {
                    self.set_show_dock_finder(false);
                }
                _ => {}
            },
            PendingContextMenu::Trash => match cmd {
                301 => {
                    self.trash_bounce_t = 1.0;
                    self.begin_pending_launch_focus(true, Some("回收站"));
                    system_status::open_recycle_bin();
                    self.start_anim_timer();
                }
                302 => {
                    self.trash_bounce_t = 1.0;
                    system_status::empty_recycle_bin_async(self.dock_hwnd, WM_TRASH_UPDATED);
                    self.start_anim_timer();
                }
                303 => {
                    self.set_show_dock_trash(false);
                }
                _ => {}
            },
            PendingContextMenu::Global {
                from_top_bar,
                click_x_dip,
                toggle_game_exe,
                anchor_mon,
            } => unsafe {
                match cmd {
                    201 => {
                        let _ = PostMessageW(self.ipc_hwnd, WM_DESKPAD_TOGGLE, WPARAM(0), LPARAM(0));
                    }
                    223 => {
                        let _ = PostMessageW(
                            self.ipc_hwnd,
                            WM_DESKPAD_START_SCREENSHOT,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                    224 => {
                        let _ = PostMessageW(
                            self.ipc_hwnd,
                            WM_DESKPAD_TOGGLE_CLIPBOARD,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                    217 => {
                        let insert_idx = if let Some(cx) = click_x_dip {
                            let layout = self.compute_layout(0.0);
                            self.pinned_insert_idx_for_x_dip(cx, &layout)
                        } else {
                            self.left_pinned_len()
                        };
                        self.config.insert_divider_at(insert_idx);
                        self.refresh_running_apps();
                        if self.vis == DockVisibility::Shown {
                            self.request_render();
                        }
                    }
                    218 => {
                        self.config.show_launchpad_divider = true;
                        self.config.show_trash_divider = true;
                        self.config.save();
                        self.update_dock_window_geometry();
                        if self.vis == DockVisibility::Shown {
                            self.request_render();
                        }
                    }
                    216 => {
                        let slot = Arc::clone(&self.picked_folder_slot);
                        let raw_hwnd = self.dock_hwnd.0 as isize;
                        std::thread::spawn(move || {
                            let _com = ComGuard::init_sta();
                            if let Some(folder) = system_status::pick_folder_dialog() {
                                if let Ok(mut g) = slot.lock() {
                                    *g = Some(folder);
                                }
                                let _ = PostMessageW(
                                    HWND(raw_hwnd as *mut _),
                                    WM_FOLDER_PICKED,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                        });
                    }
                    219 => {
                        updater::download_and_install_async(self.dock_hwnd);
                        if let Some(ref mut f) = self.flyout {
                            f.select_settings_system_tab();
                        }
                        self.open_settings_panel();
                    }
                    220 => {
                        self.clone_windows_taskbar_into_dock();
                    }
                    221 => {
                        self.restore_dock_pin_backup();
                    }
                    222 => {
                        let next = !self.config.top_bar_show_perf_monitor;
                        self.set_top_bar_show_perf_monitor(next);
                        if let Some(ref mut f) = self.flyout {
                            f.set_settings_config(self.config.clone());
                        }
                    }
                    225 => {
                        self.config.dock_theme_mode =
                            self.config.dock_theme_mode.next_flipping(self.dock_dark_theme);
                        self.config.save();
                        self.sync_adaptive_theme();
                        if let Some(ref mut f) = self.flyout {
                            f.set_settings_config(self.config.clone());
                        }
                    }
                    215 => {
                        let (ctx_mon, ctx_dpi) = anchor_mon.unwrap_or((self.mon_rect, self.dpi));
                        let bar_y = self.top_bar_bottom_for_monitor(ctx_mon, ctx_dpi);
                        if from_top_bar {
                            if let Some(ref mut f) = self.flyout {
                                f.set_settings_config(self.config.clone());
                                f.set_hotkey_conflicts(
                                    self.screenshot_hotkey_conflict,
                                    self.clipboard_hotkey_conflict,
                                );
                                f.set_update_snapshot(updater::get_snapshot());
                                let cx = (ctx_mon.left + ctx_mon.right) / 2;
                                f.open(
                                    FlyoutKind::Settings,
                                    FlyoutAnchorEdge::Top,
                                    cx,
                                    bar_y,
                                    ctx_mon,
                                    ctx_dpi,
                                );
                            }
                        } else {
                            self.open_status_flyout(FlyoutKind::Settings);
                        }
                    }
                    213 => {
                        if let Some(exe) = toggle_game_exe {
                            self.config.toggle_game_blacklist(&exe);
                            self.sync_top_bar_live_state();
                        }
                    }
                    205 => {
                        let _ = PostMessageW(self.ipc_hwnd, WM_DESKPAD_COLLECT, WPARAM(0), LPARAM(0));
                    }
                    206 => {
                        let _ = PostMessageW(self.ipc_hwnd, WM_DESKPAD_RESTORE, WPARAM(0), LPARAM(0));
                    }
                    207 => {
                        self.sync_do_not_disturb_now();
                        self.sync_control_states_ui();
                        if from_top_bar {
                            let (ctx_mon, ctx_dpi) =
                                anchor_mon.unwrap_or((self.mon_rect, self.dpi));
                            let bottom_y = self.top_bar_bottom_for_monitor(ctx_mon, ctx_dpi);
                            let cx = ctx_mon.right - (180.0 * (ctx_dpi / 96.0)).round() as i32;
                            if let Some(ref mut flyout) = self.flyout {
                                flyout.toggle(
                                    FlyoutKind::Battery,
                                    FlyoutAnchorEdge::Top,
                                    cx,
                                    bottom_y,
                                    ctx_mon,
                                    ctx_dpi,
                                );
                            }
                        } else {
                            self.open_status_flyout(FlyoutKind::Battery);
                        }
                    }
                    208 => {
                        self.begin_pending_launch_focus(false, None);
                        shortcuts::launch_shortcut(std::path::Path::new("taskmgr.exe"), false);
                    }
                    209 => {
                        let _ = PostMessageW(self.ipc_hwnd, WM_DESKPAD_QUIT, WPARAM(0), LPARAM(0));
                    }
                    _ => {}
                }
            },
            PendingContextMenu::None => {}
        }
    }

    pub(super) fn handle_settings_actions(&mut self) {
        let actions = self
            .flyout
            .as_ref()
            .map(|f| f.take_settings_actions())
            .unwrap_or_default();
        for act in actions {
            match act {
                SettingsAction::SetThemeMode(mode) => {
                    self.config.theme_mode = mode;
                    self.config.save();
                    self.sync_adaptive_theme();
                }
                SettingsAction::SetDockThemeMode(mode) => {
                    self.config.dock_theme_mode = mode;
                    self.config.save();
                    self.sync_adaptive_theme();
                }
                SettingsAction::ToggleTopBar => {
                    self.set_top_bar_enabled(!self.config.top_bar_enabled);
                }
                SettingsAction::ToggleTopBarAutoHideFullscreen => {
                    self.set_top_bar_auto_hide_in_fullscreen(
                        !self.config.top_bar_auto_hide_in_fullscreen,
                    );
                }
                SettingsAction::ToggleTopBarPerfMonitor => {
                    self.set_top_bar_show_perf_monitor(!self.config.top_bar_show_perf_monitor);
                }
                SettingsAction::ToggleDockAutoHide => {
                    self.set_auto_hide(!self.config.auto_hide);
                }
                SettingsAction::ToggleDockAlwaysOnDesktop => {
                    self.set_always_on_desktop(!self.config.dock_always_on_desktop);
                }
                SettingsAction::ToggleBatterySaverFps => {
                    self.config.battery_saver_dock_fps = !self.config.battery_saver_dock_fps;
                    self.config.save();
                    self.sync_power_saver_mode();
                }
                SettingsAction::ToggleMultiMonitorTopBar => {
                    self.set_multi_monitor_top_bar(!self.config.multi_monitor_top_bar);
                }
                SettingsAction::ToggleDockFollowCursorMonitor => {
                    self.set_dock_follow_cursor_monitor(!self.config.dock_follow_cursor_monitor);
                }
                SettingsAction::ToggleWinKeyLaunchpad => {
                    self.set_win_key_launchpad(!self.config.win_key_launchpad);
                }
                SettingsAction::ToggleHideNativeTaskbar => {
                    self.set_hide_native_taskbar(!self.config.hide_native_taskbar);
                }
                SettingsAction::ToggleShowDockFinder => {
                    self.set_show_dock_finder(!self.config.show_dock_finder);
                }
                SettingsAction::ToggleShowDockTrash => {
                    self.set_show_dock_trash(!self.config.show_dock_trash);
                }
                SettingsAction::ToggleSpotlightHotkey => {
                    self.config.spotlight_hotkey_enabled = !self.config.spotlight_hotkey_enabled;
                    self.config.save();
                    self.sync_spotlight_hotkey();
                }
                SettingsAction::ToggleClipboardEnabled => {
                    self.config.clipboard_enabled = !self.config.clipboard_enabled;
                    self.config.save();
                }
                SettingsAction::SetScreenshotHotkey(spec) => {
                    self.config.screenshot_hotkey = spec;
                    self.config.save();
                    self.sync_custom_hotkeys();
                }
                SettingsAction::SetClipboardHotkey(spec) => {
                    self.config.clipboard_hotkey = spec;
                    self.config.save();
                    self.sync_custom_hotkeys();
                }
                SettingsAction::SetHotkeyRecording(paused) => {
                    self.hotkey_recording_paused = paused;
                    self.sync_spotlight_hotkey();
                }
                SettingsAction::CycleClipboardRetention => {
                    let next_days = crate::features::dock::config::next_clipboard_retention_days(
                        self.config.clipboard_retention_days,
                    );
                    self.config.clipboard_retention_days = next_days;
                    self.config.save();
                    unsafe {
                        let _ = PostMessageW(
                            self.ipc_hwnd,
                            WM_DESKPAD_SYNC_CLIPBOARD_CFG,
                            WPARAM(next_days as usize),
                            LPARAM(0),
                        );
                    }
                }
                SettingsAction::LaunchScreenshotNow => unsafe {
                    let _ = PostMessageW(
                        self.ipc_hwnd,
                        WM_DESKPAD_START_SCREENSHOT,
                        WPARAM(0),
                        LPARAM(0),
                    );
                },
                SettingsAction::OpenClipboardNow => unsafe {
                    let _ = PostMessageW(
                        self.ipc_hwnd,
                        WM_DESKPAD_TOGGLE_CLIPBOARD,
                        WPARAM(0),
                        LPARAM(0),
                    );
                },
                SettingsAction::ToggleAutoUpdate => {
                    self.config.auto_update_enabled = !self.config.auto_update_enabled;
                    self.config.save();
                    if self.config.auto_update_enabled && self.last_auto_update_check.is_none() {
                        self.last_auto_update_check = Some(Instant::now());
                        updater::check_for_updates_async(self.dock_hwnd, true);
                    }
                }
                SettingsAction::TriggerUpdateAction => {
                    self.last_auto_update_check = Some(Instant::now());
                    updater::download_and_install_async(self.dock_hwnd);
                }
                SettingsAction::OpenLogsFolder => {
                    self.begin_pending_launch_focus(true, Some("Logs"));
                    crate::core::logger::open_logs_folder();
                }
                SettingsAction::CloneWindowsTaskbar => {
                    self.clone_windows_taskbar_into_dock();
                }
                SettingsAction::RestoreDockPinBackup => {
                    self.restore_dock_pin_backup();
                }
                SettingsAction::CycleHotCorner(corner_id) => {
                    match corner_id {
                        0 => {
                            self.config.hot_corners.top_left =
                                self.config.hot_corners.top_left.next();
                        }
                        1 => {
                            self.config.hot_corners.top_right =
                                self.config.hot_corners.top_right.next();
                        }
                        2 => {
                            self.config.hot_corners.bottom_left =
                                self.config.hot_corners.bottom_left.next();
                        }
                        _ => {
                            self.config.hot_corners.bottom_right =
                                self.config.hot_corners.bottom_right.next();
                        }
                    }
                    self.config.save();
                }
                SettingsAction::ToggleKeepAwake => {
                    self.toggle_keep_awake();
                }
                SettingsAction::ToggleDoNotDisturb => {
                    self.toggle_do_not_disturb();
                }
                SettingsAction::SetDockIconSize(sz) => {
                    self.config.dock_icon_size_dip = sz.clamp(30.0, 50.0);
                    self.config.save();
                    self.update_dock_window_geometry();
                    if self.vis == DockVisibility::Shown {
                        self.render_frame();
                    }
                }
                SettingsAction::RemoveGameBlacklist(exe) => {
                    self.config.game_fullscreen_blacklist.retain(|e| e != &exe);
                    self.config.save();
                    self.sync_top_bar_live_state();
                }
            }
        }
        if let Some(ref mut f) = self.flyout {
            f.set_settings_config(self.config.clone());
        }
    }
}
