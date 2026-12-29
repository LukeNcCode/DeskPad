use super::*;

impl TopMenuBarInner {
    pub(super) fn compute_layout(&self) -> TopBarLayout {
        let w = self.renderer.width_dip();
        let h = self.renderer.height_dip();
        let pad_y = 3.0;
        let top = pad_y;
        let bot = (h - pad_y).max(top + 18.0);

        // Left zone: Windows 11 4-pane logo (opens Settings) + active foreground app name
        // (app_name width is finalized after right-zone layout so they NEVER overlap on narrow/high-DPI screens!)
        let logo = rect(8.0, top, 38.0, bot);
        let app_text_w = self
            .renderer
            .measure_text_width(&self.active_app_label, &self.renderer.fmt_body, 240.0);
        let desired_app_w = (app_text_w + 18.0).clamp(44.0, 260.0);

        // Right zone (packed cleanly from right edge -> left):
        // [Show Desktop] | [Date & Time] [Battery/Power] [Volume] [Brightness] [Network/Wi-Fi] [Bluetooth] [DND] [Awake] [Pinned Trays...] [Tray v]
        let mut rx = w - 8.0;

        let desktop_w = 28.0;
        let desktop_btn = rect(rx - desktop_w, top, rx, bot);
        rx = desktop_btn.left - 8.0;

        let clock_txt = format!("{}  {}", self.status.date_str, self.status.time_str);
        let clock_text_w = self
            .renderer
            .measure_text_width(&clock_txt, &self.renderer.fmt_small_center, 180.0);
        let clock_w = (clock_text_w + 18.0).clamp(96.0, 170.0);
        let clock_btn = rect(rx - clock_w, top, rx, bot);
        rx = clock_btn.left - 4.0;

        let bat_w = if self.status.has_battery {
            let pct_txt = format!("{}%", self.status.battery_percent);
            let pct_w = self
                .renderer
                .measure_text_width(&pct_txt, &self.renderer.fmt_small_center, 44.0);
            // Symmetric padding (8px left + pct + 5px gap + 17.5px battery + 8px right)
            (pct_w + 5.0 + 17.5 + 16.0).clamp(52.0, 74.0)
        } else {
            30.0
        };
        let bat_btn = rect(rx - bat_w, top, rx, bot);
        rx = bat_btn.left - 4.0;

        let vol_w = 30.0;
        let vol_btn = rect(rx - vol_w, top, rx, bot);
        rx = vol_btn.left - 3.0;

        let bright_btn = if self.brightness_available {
            let r = rect(rx - 28.0, top, rx, bot);
            rx = r.left - 3.0;
            Some(r)
        } else {
            None
        };

        let net_w = 30.0;
        let net_btn = rect(rx - net_w, top, rx, bot);
        rx = net_btn.left - 3.0;

        let bt_w = 28.0;
        let bt_btn = rect(rx - bt_w, top, rx, bot);
        rx = bt_btn.left - 3.0;

        let dnd_btn = if self.do_not_disturb {
            let r = rect(rx - 26.0, top, rx, bot);
            rx = r.left - 3.0;
            Some(r)
        } else {
            None
        };

        let awake_btn = if self.keep_awake {
            let r = rect(rx - 26.0, top, rx, bot);
            rx = r.left - 3.0;
            Some(r)
        } else {
            None
        };

        // QA-12: Reserve minimum breathing room for Logo + truncated App Name + Tray chevron
        // before placing pinned tray icons so right controls NEVER collide with foreground app name!
        let tray_w = 26.0;
        let min_app_w = 56.0;
        let min_pin_left = logo.right + 4.0 + min_app_w + 8.0 + tray_w + 2.0;

        let mut pinned_trays = Vec::with_capacity(self.pinned_tray_icons.len());
        for _ in &self.pinned_tray_icons {
            if rx - 26.0 < min_pin_left {
                break;
            }
            let r = rect(rx - 26.0, top, rx, bot);
            pinned_trays.push(r);
            rx = r.left - 2.0;
        }
        pinned_trays.reverse();

        let tray_left = (rx - tray_w).max(logo.right + 4.0);
        let tray_btn = rect(tray_left, top, tray_left + tray_w, bot);

        // Clamp foreground app name strictly to the left of `tray_btn` (truncated cleanly by DirectWrite ellipsis)
        let app_left = logo.right + 4.0;
        let max_app_right = (tray_btn.left - 8.0).max(app_left);
        let app_right = (app_left + desired_app_w).min(max_app_right);
        let app_name = rect(app_left, top, app_right, bot);

        // Optional macOS-style Update Pill right next to the Tray chevron (zero footprint when up-to-date!)
        let update_btn = if let Some((ref label, _, _)) = self.update_pill_spec() {
            let txt_w = self
                .renderer
                .measure_text_width(label, &self.renderer.fmt_small, 140.0)
                .min(140.0);
            let pill_w = (10.0 + 10.0 + 4.5 + txt_w + 10.0).clamp(72.0, 148.0);
            let u_right = tray_btn.left - 6.0;
            let u_left = u_right - pill_w;
            if u_left >= app_name.right + 12.0 {
                Some(rect(u_left, top, u_right, bot))
            } else {
                None
            }
        } else {
            None
        };
        let right_zone_left = update_btn.map(|r| r.left).unwrap_or(tray_btn.left);

        // Optional live CPU / Memory / GPU telemetry capsule right after the active app title
        // (fixed slot widths keep digits rock-steady; automatically hides on ultra-narrow displays)
        let perf_btn = if self.show_perf_monitor {
            let perf_left = app_name.right + 10.0;
            let perf_w = 190.0;
            if right_zone_left - perf_left >= perf_w + 14.0 {
                Some(rect(perf_left, top, perf_left + perf_w, bot))
            } else {
                None
            }
        } else {
            None
        };
        let left_zone_right = perf_btn.map(|r| r.right).unwrap_or(app_name.right);

        // Live NetEase/QQ Music lyrics sit cleanly in the exact horizontal CENTER of the TopBar.
        let lyric_desired_w = if self.media.active && !self.media.title.is_empty() {
            let txt = self.media_capsule_text();
            let icon_w = 8.0;
            let icon_gap = 6.0;
            let pad_x = 12.0;
            let max_text_w = 344.0;
            let text_w = self
                .renderer
                .measure_text_width(&txt, &self.renderer.fmt_small, max_text_w)
                .min(max_text_w);
            Some((pad_x * 2.0 + icon_w + icon_gap + text_w).clamp(80.0, 382.0))
        } else {
            None
        };
        let media_pill = place_center_lyrics(
            w,
            top,
            bot,
            left_zone_right,
            right_zone_left,
            lyric_desired_w,
        );

        TopBarLayout {
            logo,
            app_name,
            perf_btn,
            media_pill,
            update_btn,
            tray_btn,
            pinned_trays,
            awake_btn,
            dnd_btn,
            bt_btn,
            net_btn,
            bright_btn,
            vol_btn,
            bat_btn,
            clock_btn,
            desktop_btn,
        }
    }

    pub(super) fn media_capsule_text(&self) -> String {
        let base = if !self.media.current_lyric.is_empty() {
            self.media.current_lyric.clone()
        } else if self.media.artist.is_empty() {
            self.media.title.clone()
        } else {
            format!("{} · {}", self.media.title, self.media.artist)
        };
        let chars: Vec<char> = base.chars().collect();
        if chars.len() > 32 {
            let truncated: String = chars[..31].iter().collect();
            format!("{}…", truncated)
        } else {
            base
        }
    }

    pub(super) fn hit_test(&self, x: f32, y: f32) -> Option<TopHit> {
        let l = self.compute_layout();
        if point_in_rect(x, y, l.logo) {
            return Some(TopHit::Logo);
        }
        if let Some(pr) = l.perf_btn {
            if point_in_rect(x, y, pr) {
                return Some(TopHit::PerfMonitor);
            }
        }
        if let Some(mr) = l.media_pill {
            if point_in_rect(x, y, mr) {
                return Some(TopHit::Media);
            }
        }
        if let Some(ur) = l.update_btn {
            if point_in_rect(x, y, ur) {
                return Some(TopHit::Update);
            }
        }
        if point_in_rect(x, y, l.tray_btn) {
            return Some(TopHit::TrayToggle);
        }
        for (i, &r) in l.pinned_trays.iter().enumerate() {
            if point_in_rect(x, y, r) {
                return Some(TopHit::PinnedTray(i));
            }
        }
        if let Some(ar) = l.awake_btn {
            if point_in_rect(x, y, ar) {
                return Some(TopHit::KeepAwake);
            }
        }
        if let Some(dr) = l.dnd_btn {
            if point_in_rect(x, y, dr) {
                return Some(TopHit::DoNotDisturb);
            }
        }
        if point_in_rect(x, y, l.bt_btn) {
            return Some(TopHit::Bluetooth);
        }
        if point_in_rect(x, y, l.net_btn) {
            return Some(TopHit::Network);
        }
        if let Some(br) = l.bright_btn {
            if point_in_rect(x, y, br) {
                return Some(TopHit::Brightness);
            }
        }
        if point_in_rect(x, y, l.vol_btn) {
            return Some(TopHit::Volume);
        }
        if point_in_rect(x, y, l.bat_btn) {
            return Some(TopHit::Battery);
        }
        if point_in_rect(x, y, l.clock_btn) {
            return Some(TopHit::Clock);
        }
        if point_in_rect(x, y, l.desktop_btn) {
            return Some(TopHit::ShowDesktop);
        }
        None
    }

    pub(super) fn rect_to_screen(&self, r: D2D_RECT_F) -> RECT {
        let s = self.dpi / 96.0;
        RECT {
            left: self.mon_rect.left + (r.left * s).round() as i32,
            top: self.mon_rect.top + (r.top * s).round() as i32,
            right: self.mon_rect.left + (r.right * s).round() as i32,
            bottom: self.mon_rect.top + (r.bottom * s).round() as i32,
        }
    }

    pub(super) fn anchor_cx_screen(&self, r: D2D_RECT_F) -> i32 {
        let s = self.dpi / 96.0;
        self.mon_rect.left + (((r.left + r.right) * 0.5) * s).round() as i32
    }

    pub(super) fn dip_from_lparam(&self, lparam: LPARAM) -> (f32, f32) {
        let px = (lparam.0 & 0xFFFF) as i16 as f32;
        let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
        let s = 96.0 / self.dpi;
        (px * s, py * s)
    }
}

/// Top-edge summon strip during fullscreen video / browser F11 (extreme top 3px of monitor).
pub(super) fn point_in_top_trigger_strip(pt: POINT, mon_rect: RECT) -> bool {
    pt.x >= mon_rect.left
        && pt.x <= mon_rect.right
        && pt.y >= mon_rect.top - 2
        && pt.y <= mon_rect.top + 2
}

/// Keep-alive zone for the revealed Top Menu Bar in fullscreen (strict superset of trigger strip
/// covering the full bar height + generous 28 DIP downward cushion -> zero show/hide twitching!).
pub(super) fn point_in_top_keep_alive_zone(pt: POINT, mon_rect: RECT, bar_height_px: i32, dpi: f32) -> bool {
    let cushion_px = (28.0 * (dpi / 96.0)).round() as i32;
    pt.x >= mon_rect.left
        && pt.x <= mon_rect.right
        && pt.y >= mon_rect.top - 2
        && pt.y <= mon_rect.top + bar_height_px + cushion_px
}

/// Maps an `UpdateSnapshot` + optional dismissed version into a concise TopBar pill label,
/// green/ready flag, and optional download progress `[0.0..=1.0]`.
pub(super) fn update_pill_spec_for(
    snap: &UpdateSnapshot,
    dismissed_version: Option<&str>,
) -> Option<(String, bool, Option<f32>)> {
    match &snap.phase {
        UpdatePhase::Available { version, .. } => {
            if dismissed_version == Some(version.as_str()) {
                return None;
            }
            Some((format!("新版本 v{}", version), false, None))
        }
        UpdatePhase::Downloading {
            downloaded, total, ..
        } => {
            let frac = snap.download_fraction();
            let label = if *total > 0 {
                let pct = ((*downloaded as f64 / *total as f64) * 100.0)
                    .round()
                    .clamp(0.0, 100.0) as u32;
                format!("更新 {}%", pct)
            } else {
                "下载更新中".to_string()
            };
            Some((label, false, frac))
        }
        UpdatePhase::ReadyToInstall { version, .. } => {
            Some((format!("安装 v{}", version), true, None))
        }
        UpdatePhase::Installing { .. } => Some(("安装中...".to_string(), true, None)),
        UpdatePhase::Idle
        | UpdatePhase::Checking
        | UpdatePhase::UpToDate
        | UpdatePhase::Error(_) => None,
    }
}

/// Places the NetEase / QQ Music live lyric capsule cleanly in the exact horizontal CENTER
/// between the left zone (App Name / Perf Monitor) and the right zone (Tray chevron).
pub(super) fn place_center_lyrics(
    bar_w: f32,
    top: f32,
    bot: f32,
    left_zone_right: f32,
    tray_left: f32,
    lyric_desired_w: Option<f32>,
) -> Option<D2D_RECT_F> {
    let left_bound = left_zone_right + 14.0;
    let right_bound = tray_left - 10.0;
    let avail_w = (right_bound - left_bound).max(0.0);
    let desired_w = lyric_desired_w?;
    if avail_w < 72.0 {
        return None;
    }
    let mw = desired_w.min(avail_w);
    let ml = (bar_w * 0.5 - mw * 0.5).clamp(left_bound, (right_bound - mw).max(left_bound));
    Some(rect(ml, top, ml + mw, bot))
}
