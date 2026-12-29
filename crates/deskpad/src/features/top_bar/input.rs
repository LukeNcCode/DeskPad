use super::*;

impl TopMenuBarInner {
    pub(super) fn on_mouse_move(&mut self, x: f32, y: f32) {
        if !self.tracking_leave {
            self.tracking_leave = true;
            unsafe {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: self.hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
            }
        }
        let next = self.hit_test(x, y);
        if next != self.hover {
            self.hover = next;
            self.start_anim_timer();
        }
    }

    pub(super) fn on_mouse_leave(&mut self) {
        self.tracking_leave = false;
        if self.hover.is_some() {
            self.hover = None;
            self.start_anim_timer();
        }
    }

    pub(super) fn on_lbutton_down(&mut self, x: f32, y: f32) {
        if let Some(TopHit::PinnedTray(idx)) = self.hit_test(x, y) {
            if let Some(item) = self.pinned_tray_icons.get(idx).cloned() {
                let is_dbl = self
                    .last_tray_click
                    .map(|(prev_id, t)| prev_id == item.id && t.elapsed().as_millis() <= 420)
                    .unwrap_or(false);
                self.last_tray_click = if is_dbl {
                    None
                } else {
                    Some((item.id, Instant::now()))
                };
                let layout = self.compute_layout();
                let anchor = layout
                    .pinned_trays
                    .get(idx)
                    .map(|&r| self.rect_to_screen(r))
                    .unwrap_or_default();
                self.push_action(TopBarAction::PinnedTrayMouse {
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

    pub(super) fn on_lbutton_up(&mut self, x: f32, y: f32) {
        let layout = self.compute_layout();
        let bottom_y = self.bar_bottom_screen_y();
        match self.hit_test(x, y) {
            Some(TopHit::Logo) => self.push_action(TopBarAction::OpenWindowsSettings),
            Some(TopHit::PerfMonitor) => self.push_action(TopBarAction::OpenTaskManager),
            Some(TopHit::Media) => {
                if let Some(mr) = layout.media_pill {
                    self.push_action(TopBarAction::OpenFlyout {
                        kind: FlyoutKind::Media,
                        anchor_screen_cx: self.anchor_cx_screen(mr),
                        bar_bottom_screen_y: bottom_y,
                        mon_rect: self.mon_rect,
                        dpi: self.dpi,
                    });
                }
            }
            Some(TopHit::Update) => {
                if let Some(ur) = layout.update_btn {
                    self.push_action(TopBarAction::OpenUpdatePanel {
                        anchor_screen_cx: self.anchor_cx_screen(ur),
                        bar_bottom_screen_y: bottom_y,
                        mon_rect: self.mon_rect,
                        dpi: self.dpi,
                    });
                }
            }
            Some(TopHit::TrayToggle) => self.push_action(TopBarAction::OpenFlyout {
                kind: FlyoutKind::Tray,
                anchor_screen_cx: self.anchor_cx_screen(layout.tray_btn),
                bar_bottom_screen_y: bottom_y,
                mon_rect: self.mon_rect,
                dpi: self.dpi,
            }),
            Some(TopHit::PinnedTray(idx)) => {
                if let Some(item) = self.pinned_tray_icons.get(idx).cloned() {
                    let anchor = layout
                        .pinned_trays
                        .get(idx)
                        .map(|&r| self.rect_to_screen(r))
                        .unwrap_or_default();
                    self.push_action(TopBarAction::PinnedTrayMouse {
                        id: item.id,
                        ev: TrayMouseEvent::LeftUp,
                        anchor,
                    });
                }
            }
            Some(TopHit::KeepAwake) => self.push_action(TopBarAction::ToggleKeepAwake),
            Some(TopHit::DoNotDisturb) => self.push_action(TopBarAction::ToggleDoNotDisturb),
            Some(TopHit::Bluetooth) => self.push_action(TopBarAction::OpenFlyout {
                kind: FlyoutKind::Bluetooth,
                anchor_screen_cx: self.anchor_cx_screen(layout.bt_btn),
                bar_bottom_screen_y: bottom_y,
                mon_rect: self.mon_rect,
                dpi: self.dpi,
            }),
            Some(TopHit::Network) => self.push_action(TopBarAction::OpenFlyout {
                kind: FlyoutKind::Network,
                anchor_screen_cx: self.anchor_cx_screen(layout.net_btn),
                bar_bottom_screen_y: bottom_y,
                mon_rect: self.mon_rect,
                dpi: self.dpi,
            }),
            Some(TopHit::Brightness) => {
                if let Some(br) = layout.bright_btn {
                    self.push_action(TopBarAction::OpenFlyout {
                        kind: FlyoutKind::Brightness,
                        anchor_screen_cx: self.anchor_cx_screen(br),
                        bar_bottom_screen_y: bottom_y,
                        mon_rect: self.mon_rect,
                        dpi: self.dpi,
                    });
                }
            }
            Some(TopHit::Volume) => self.push_action(TopBarAction::OpenFlyout {
                kind: FlyoutKind::Volume,
                anchor_screen_cx: self.anchor_cx_screen(layout.vol_btn),
                bar_bottom_screen_y: bottom_y,
                mon_rect: self.mon_rect,
                dpi: self.dpi,
            }),
            Some(TopHit::Battery) => self.push_action(TopBarAction::OpenFlyout {
                kind: FlyoutKind::Battery,
                anchor_screen_cx: self.anchor_cx_screen(layout.bat_btn),
                bar_bottom_screen_y: bottom_y,
                mon_rect: self.mon_rect,
                dpi: self.dpi,
            }),
            Some(TopHit::Clock) => self.push_action(TopBarAction::OpenFlyout {
                kind: FlyoutKind::Clock,
                anchor_screen_cx: self.anchor_cx_screen(layout.clock_btn),
                bar_bottom_screen_y: bottom_y,
                mon_rect: self.mon_rect,
                dpi: self.dpi,
            }),
            Some(TopHit::ShowDesktop) => self.push_action(TopBarAction::ShowDesktop),
            _ => {}
        }
    }

    pub(super) fn on_rbutton_down(&mut self, x: f32, y: f32) {
        if let Some(TopHit::PinnedTray(idx)) = self.hit_test(x, y) {
            if let Some(item) = self.pinned_tray_icons.get(idx).cloned() {
                let layout = self.compute_layout();
                let anchor = layout
                    .pinned_trays
                    .get(idx)
                    .map(|&r| self.rect_to_screen(r))
                    .unwrap_or_default();
                self.push_action(TopBarAction::PinnedTrayMouse {
                    id: item.id,
                    ev: TrayMouseEvent::RightDown,
                    anchor,
                });
            }
        }
    }

    pub(super) fn on_rbutton_up(&mut self, x: f32, y: f32) {
        if self.hit_test(x, y) == Some(TopHit::Update) {
            if let UpdatePhase::Available { version, .. } = &self.update_snap.phase {
                let ver = version.clone();
                self.dismissed_update_version = Some(ver.clone());
                self.hover = None;
                self.render_frame();
                self.push_action(TopBarAction::DismissUpdateBadge { version: ver });
            }
            return;
        }
        if self.hit_test(x, y) == Some(TopHit::Media) {
            self.push_action(TopBarAction::MediaTogglePlayPause);
            return;
        }
        if let Some(TopHit::PinnedTray(idx)) = self.hit_test(x, y) {
            if let Some(item) = self.pinned_tray_icons.get(idx).cloned() {
                let layout = self.compute_layout();
                let anchor = layout
                    .pinned_trays
                    .get(idx)
                    .map(|&r| self.rect_to_screen(r))
                    .unwrap_or_default();
                self.push_action(TopBarAction::PinnedTrayMouse {
                    id: item.id,
                    ev: TrayMouseEvent::RightUp,
                    anchor,
                });
                return;
            }
        }
        self.push_action(TopBarAction::OpenContextMenu {
            active_app_label: self.active_app_label.clone(),
            active_exe_lower: self.active_exe_lower.clone(),
            mon_rect: self.mon_rect,
            dpi: self.dpi,
        });
    }

    pub(super) fn on_mbutton_up(&mut self, x: f32, y: f32) {
        match self.hit_test(x, y) {
            Some(TopHit::PinnedTray(idx)) => {
                if let Some(pin_key) = self.pinned_tray_icons.get(idx).map(|it| it.pin_key.clone())
                {
                    self.push_action(TopBarAction::UnpinTray { pin_key });
                }
            }
            Some(TopHit::Volume) => self.push_action(TopBarAction::ToggleMute),
            Some(TopHit::Media) => self.push_action(TopBarAction::MediaTogglePlayPause),
            _ => {}
        }
    }

    pub(super) fn on_mouse_wheel(&mut self, delta: i16) {
        match self.hover {
            Some(TopHit::Volume) => self.push_action(TopBarAction::VolumeWheel { delta }),
            Some(TopHit::Brightness) => self.push_action(TopBarAction::BrightnessWheel { delta }),
            _ => {}
        }
    }
}
