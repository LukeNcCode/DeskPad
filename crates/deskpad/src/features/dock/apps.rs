use super::*;

impl LiquidGlassDockInner {
    pub(super) fn refresh_running_apps(&mut self) {
        if self.drag.is_some() {
            self.deferred_win_refresh_after_drag = true;
            return;
        }
        let running = window_tracker::enumerate_running_apps(self.own_pid);
        let mut running_map: HashMap<String, RunningAppGroup> = running
            .into_iter()
            .map(|g| (g.match_key.clone(), g))
            .collect();

        // 0. Built-in Finder (访达 / 文件资源管理器) fixed directly to the left of Trash:
        //    claim all live Explorer windows here so Explorer NEVER duplicates into the temp zone.
        if self.config.show_dock_finder {
            self.ensure_finder_icon_loaded();
            let explorer_keys: Vec<String> = running_map
                .iter()
                .filter(|(_, g)| is_explorer_running_group(g))
                .map(|(k, _)| k.clone())
                .collect();
            let mut finder_wins = Vec::new();
            let mut finder_fg = false;
            for k in explorer_keys {
                if let Some(g) = running_map.remove(&k) {
                    finder_fg |= g.is_foreground;
                    finder_wins.extend(g.windows);
                }
            }
            self.finder_windows = finder_wins;
            self.finder_is_foreground = finder_fg;
        } else {
            self.finder_windows.clear();
            self.finder_is_foreground = false;
        }
        if self.config.show_dock_trash {
            self.ensure_trash_icons_loaded();
        }

        let prev_hover: HashMap<String, (Spring1D, f32, bool)> = self
            .apps
            .iter()
            .map(|a| (a.key.clone(), (a.hover, a.bounce_t, a.bounce_launch)))
            .collect();

        let mut pinned_entries = Vec::with_capacity(self.config.pinned.len());

        // 1. Pinned apps & custom category dividers in exact saved order
        let mut pinned_runs: Vec<Option<RunningAppGroup>> = Vec::with_capacity(self.config.pinned.len());
        let mut pinned_resolved: Vec<(PathBuf, Option<PathBuf>, Option<String>, bool, bool)> =
            Vec::with_capacity(self.config.pinned.len());

        for p in &self.config.pinned {
            if p.is_divider() {
                pinned_runs.push(None);
                pinned_resolved.push((PathBuf::new(), None, None, false, true));
                continue;
            }
            let live_launch = app_vault::resolve_live_path(&p.launch_path);
            let live_target = p
                .target_exe
                .as_ref()
                .map(|e| app_vault::resolve_live_path(e));
            // If a pinned .lnk points to a Desktop .exe that moved into Vault, launch the live target directly!
            let effective_launch = match (&p.target_exe, &live_target) {
                (Some(orig), Some(resolved)) if !orig.exists() && resolved.exists() => {
                    resolved.clone()
                }
                _ => live_launch,
            };
            let is_folder = effective_launch.is_dir();
            let pinned_aumid = if is_folder {
                None
            } else if let Some(ref a) = p.aumid {
                let s = a.trim().to_ascii_lowercase();
                if s.is_empty() { None } else { Some(s) }
            } else {
                // Lazily resolve & cache `.lnk` AUMID once for existing saved pins (e.g. Douyin / Discord / PWAs)
                let launch_for_aumid = effective_launch.clone();
                self.resolved_aumids
                    .entry(p.match_key.clone())
                    .or_insert_with(|| {
                        crate::features::dock::config::resolve_lnk_aumid(&p.launch_path)
                            .or_else(|| crate::features::dock::config::resolve_lnk_aumid(&launch_for_aumid))
                    })
                    .clone()
            };

            let run = if is_folder {
                None
            } else {
                let aumid_conflicts = |cand_aumid: Option<&str>| -> bool {
                    matches!(
                        (pinned_aumid.as_deref(), cand_aumid),
                        (Some(pa), Some(ca)) if pa != ca
                    )
                };
                // Pass 1a: exact native Windows AppUserModelID match (Gold Standard!)
                let by_aumid = pinned_aumid.as_deref().and_then(|pa| {
                    running_map
                        .iter()
                        .find(|(_, g)| g.aumid.as_deref() == Some(pa))
                        .map(|(k, _)| k.clone())
                        .and_then(|k| running_map.remove(&k))
                });
                by_aumid.or_else(|| {
                    let live_launch_key = effective_launch.to_string_lossy().to_lowercase();
                    let live_target_key = live_target
                        .as_ref()
                        .map(|e| e.to_string_lossy().to_lowercase());
                    let take_if_compatible =
                        |map: &mut HashMap<String, RunningAppGroup>, key: &str| {
                            if let Some(g) = map.get(key) {
                                if !aumid_conflicts(g.aumid.as_deref()) {
                                    return map.remove(key);
                                }
                            }
                            None
                        };
                    take_if_compatible(&mut running_map, &p.match_key)
                        .or_else(|| {
                            live_target_key
                                .as_deref()
                                .and_then(|k| take_if_compatible(&mut running_map, k))
                        })
                        .or_else(|| take_if_compatible(&mut running_map, &live_launch_key))
                })
            };

            pinned_runs.push(run);
            pinned_resolved.push((effective_launch, live_target, pinned_aumid, is_folder, false));
        }

        // Pass 2: universal fallback for launcher/versioned/stub apps (e.g. Douyin `douyin_launcher.exe`
        // -> `4.8.0\douyin.exe`, Steam -> `steamwebhelper.exe`, Desktop `Firefox.exe`, Squirrel `Update.exe`,
        // JianyingPro versioned folders) so they NEVER duplicate on the Dock!
        for (idx, p) in self.config.pinned.iter().enumerate() {
            let (ref effective_launch, ref live_target, ref pinned_aumid, is_folder, is_sep) =
                pinned_resolved[idx];
            if is_sep || is_folder || pinned_runs[idx].is_some() || running_map.is_empty() {
                continue;
            }
            if let Some(matched_key) = find_fallback_running_match(
                p,
                effective_launch,
                live_target.as_deref(),
                pinned_aumid.as_deref(),
                &running_map,
            ) {
                pinned_runs[idx] = running_map.remove(&matched_key);
            }
        }

        // Pass 2b: unclaimed same-executable fallback for apps whose shortcut carries a sub-feature
        // or timestamped AUMID (e.g. Quark CloudDrive `QuarkClouddrive_1796461393645` -> runtime
        // `7.7.0.1113\quark.exe` with AUMID `Quark`). Runs ONLY after Pass 1 & Pass 2 gave exact-AUMID
        // pins first priority, and strictly refuses to merge PWAs (`_crx_`), browser profiles
        // (`.UserData.`), or UWP hosts (`ApplicationFrameHost`).
        if !running_map.is_empty() {
            for (idx, _p) in self.config.pinned.iter().enumerate() {
                let (ref effective_launch, ref live_target, ref pinned_aumid, is_folder, is_sep) =
                    pinned_resolved[idx];
                if is_sep || is_folder || pinned_runs[idx].is_some() || running_map.is_empty() {
                    continue;
                }
                if let Some(matched_key) = find_unclaimed_same_exe_match(
                    effective_launch,
                    live_target.as_deref(),
                    pinned_aumid.as_deref(),
                    &running_map,
                ) {
                    pinned_runs[idx] = running_map.remove(&matched_key);
                }
            }
        }

        // Pass 3: absorb any remaining companion/helper running group belonging to an already-matched
        // pinned app (e.g. a startup splash/launcher process alive alongside the main process).
        if !running_map.is_empty() {
            for (idx, p) in self.config.pinned.iter().enumerate() {
                let (ref effective_launch, ref live_target, ref pinned_aumid, is_folder, is_sep) =
                    pinned_resolved[idx];
                if is_sep || is_folder || running_map.is_empty() {
                    continue;
                }
                while let Some(extra_key) = find_fallback_running_match(
                    p,
                    effective_launch,
                    live_target.as_deref(),
                    pinned_aumid.as_deref(),
                    &running_map,
                )
                .or_else(|| {
                    find_unclaimed_same_exe_match(
                        effective_launch,
                        live_target.as_deref(),
                        pinned_aumid.as_deref(),
                        &running_map,
                    )
                }) {
                    if let Some(extra) = running_map.remove(&extra_key) {
                        if let Some(ref mut base) = pinned_runs[idx] {
                            base.is_foreground |= extra.is_foreground;
                            base.windows.extend(extra.windows);
                        } else {
                            pinned_runs[idx] = Some(extra);
                        }
                    }
                }
            }
        }

        for ((p, run), (effective_launch, live_target, pinned_aumid, is_folder, is_sep)) in self
            .config
            .pinned
            .iter()
            .zip(pinned_runs.into_iter())
            .zip(pinned_resolved.into_iter())
        {
            let (hv, bt, bl) = prev_hover
                .get(&p.match_key)
                .copied()
                .unwrap_or((Spring1D::new(0.0), 0.0, false));
            if is_sep {
                pinned_entries.push(DockAppEntry {
                    key: p.match_key.clone(),
                    name: p.name.clone(),
                    pinned: true,
                    is_folder: false,
                    is_separator: true,
                    launch_path: None,
                    target_exe: None,
                    aumid: None,
                    windows: Vec::new(),
                    is_foreground: false,
                    hover: hv,
                    bounce_t: bt,
                    bounce_launch: false,
                });
                continue;
            }

            let (windows, is_fg) = match run {
                Some(g) => (g.windows, g.is_foreground),
                None => (Vec::new(), false),
            };

            let is_shortcut_file = effective_launch
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("lnk") || e.eq_ignore_ascii_case("url"))
                .unwrap_or(false);
            let live_icon_file = if is_shortcut_file {
                &effective_launch
            } else {
                live_target.as_ref().unwrap_or(&effective_launch)
            };
            let path_shifted = self.resolved_icon_paths.get(&p.match_key) != Some(live_icon_file);
            if !self.loaded_icon_keys.contains(&p.match_key)
                || self.renderer.get_icon(&p.match_key).is_none()
                || path_shifted
            {
                let src = crate::platform::shortcuts::resolve_pinned_icon_source(
                    &effective_launch,
                    live_target.as_deref(),
                    pinned_aumid.as_deref(),
                );
                let mut px = icon_loader::load_shortcut_icon(&effective_launch, &src);
                self.unresolved_proxy_icon_keys.remove(&p.match_key);
                // Last-resort recovery for browser-proxy web apps whose `.ico` disappeared on disk:
                // extract from the live HWND now if running, or remember for auto-healing on launch!
                if crate::platform::shortcuts::is_browser_proxy_exe(live_target.as_deref())
                    && !matches!(src, IconSource::FileIndex(_, _))
                {
                    if let Some(win_px) = windows
                        .first()
                        .and_then(|w| window_tracker::extract_hwnd_icon(w.hwnd))
                    {
                        px = win_px;
                    } else {
                        self.unresolved_proxy_icon_keys.insert(p.match_key.clone());
                    }
                }
                self.renderer.set_icon(&p.match_key, &px);
                if self.renderer.get_icon(&p.match_key).is_some() {
                    self.loaded_icon_keys.insert(p.match_key.clone());
                }
                self.resolved_icon_paths
                    .insert(p.match_key.clone(), live_icon_file.clone());
            } else if self.unresolved_proxy_icon_keys.contains(&p.match_key) {
                if let Some(win_px) = windows
                    .first()
                    .and_then(|w| window_tracker::extract_hwnd_icon(w.hwnd))
                {
                    self.renderer.set_icon(&p.match_key, &win_px);
                    if self.renderer.get_icon(&p.match_key).is_some() {
                        self.loaded_icon_keys.insert(p.match_key.clone());
                    }
                    self.unresolved_proxy_icon_keys.remove(&p.match_key);
                }
            }
            pinned_entries.push(DockAppEntry {
                key: p.match_key.clone(),
                name: p.name.clone(),
                pinned: true,
                is_folder,
                is_separator: false,
                launch_path: Some(effective_launch),
                target_exe: live_target,
                aumid: pinned_aumid,
                windows,
                is_foreground: is_fg,
                hover: hv,
                bounce_t: bt,
                bounce_launch: bl,
            });
        }

        // 2. Additional running unpinned apps (preserve user's dragged session order!)
        let mut unpinned: Vec<RunningAppGroup> = running_map.into_values().collect();
        unpinned.sort_by(|a, b| {
            let pa = self
                .unpinned_order
                .iter()
                .position(|k| k == &a.match_key)
                .unwrap_or(usize::MAX);
            let pb = self
                .unpinned_order
                .iter()
                .position(|k| k == &b.match_key)
                .unwrap_or(usize::MAX);
            pa.cmp(&pb)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        let mut unpinned_entries = Vec::with_capacity(unpinned.len());
        for g in unpinned {
            if !self.loaded_icon_keys.contains(&g.match_key)
                || self.renderer.get_icon(&g.match_key).is_none()
            {
                // Seed a lightweight placeholder immediately and decode the real `.exe`/window icon
                // on a background STA thread so AV-locked `.exe` disk I/O or hung startup windows
                // NEVER block Dock summoning on the UI thread!
                let placeholder = icon_loader::make_fallback_icon(64);
                self.renderer.ensure_icon(&g.match_key, &placeholder);
                if self.renderer.get_icon(&g.match_key).is_some() {
                    self.loaded_icon_keys.insert(g.match_key.clone());
                }
                self.placeholder_icon_keys.insert(g.match_key.clone());
                if self.loading_icon_keys.insert(g.match_key.clone()) {
                    let key_owned = g.match_key.clone();
                    let exe_owned = g.exe_path.clone();
                    let first_hwnd_raw = g
                        .windows
                        .first()
                        .map(|w| w.hwnd.0 as isize)
                        .unwrap_or(0);
                    let slot = Arc::clone(&self.pending_async_icons);
                    let raw_hwnd = self.dock_hwnd.0 as isize;
                    std::thread::spawn(move || {
                        struct AsyncIconCompletion {
                            key: Option<String>,
                            slot: Arc<Mutex<Vec<(String, Option<IconPixels>)>>>,
                            raw_hwnd: isize,
                        }
                        impl Drop for AsyncIconCompletion {
                            fn drop(&mut self) {
                                if let Some(k) = self.key.take() {
                                    if let Ok(mut q) = self.slot.lock() {
                                        q.push((k, None));
                                    }
                                    unsafe {
                                        let h = HWND(self.raw_hwnd as *mut _);
                                        if !h.is_invalid() {
                                            let _ = PostMessageW(
                                                h,
                                                WM_DOCK_ICON_READY,
                                                WPARAM(0),
                                                LPARAM(0),
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        let mut guard = AsyncIconCompletion {
                            key: Some(key_owned),
                            slot: Arc::clone(&slot),
                            raw_hwnd,
                        };
                        let _com = ComGuard::init_sta();
                        let px = window_tracker::load_running_app_icon_by_parts(
                            exe_owned.as_deref(),
                            first_hwnd_raw,
                        );
                        if let Some(k) = guard.key.take() {
                            if let Ok(mut q) = slot.lock() {
                                q.push((k, Some(px)));
                            }
                            unsafe {
                                let h = HWND(raw_hwnd as *mut _);
                                if !h.is_invalid() {
                                    let _ = PostMessageW(h, WM_DOCK_ICON_READY, WPARAM(0), LPARAM(0));
                                }
                            }
                        }
                    });
                }
            }
            let (hv, bt, bl) = prev_hover
                .get(&g.match_key)
                .copied()
                .unwrap_or((Spring1D::new(0.0), 0.0, false));
            unpinned_entries.push(DockAppEntry {
                key: g.match_key.clone(),
                name: g.name,
                pinned: false,
                is_folder: false,
                is_separator: false,
                launch_path: g.exe_path.clone(),
                target_exe: g.exe_path,
                aumid: g.aumid,
                windows: g.windows,
                is_foreground: g.is_foreground,
                hover: hv,
                bounce_t: bt,
                bounce_launch: bl,
            });
        }

        // 3. Divider-driven 3-zone visual assembly:
        //    [Left Pinned Zone] (┆ auto) [Temp Running Apps] [Right Pinned Zone (starting at rightmost divider)]
        let right_split = compute_right_pinned_split(
            &self.config.pinned,
            self.config.show_launchpad_divider,
        )
        .min(pinned_entries.len());
        let right_pinned = pinned_entries.split_off(right_split);
        let mut next_apps =
            Vec::with_capacity(pinned_entries.len() + unpinned_entries.len() + right_pinned.len());
        next_apps.extend(pinned_entries);
        next_apps.extend(unpinned_entries);
        next_apps.extend(right_pinned);

        self.apps = next_apps;
        // Prune pinned metadata caches so unpinned apps never leak paths or AUMIDs across sessions
        let pinned_keys: HashSet<&str> = self
            .config
            .pinned
            .iter()
            .map(|p| p.match_key.as_str())
            .collect();
        self.resolved_icon_paths
            .retain(|k, _| pinned_keys.contains(k.as_str()));
        self.resolved_icon_paths.shrink_to_fit();
        self.resolved_aumids
            .retain(|k, _| pinned_keys.contains(k.as_str()));
        self.resolved_aumids.shrink_to_fit();
        self.unresolved_proxy_icon_keys
            .retain(|k| pinned_keys.contains(k.as_str()));
        self.gc_stale_app_icons();
        self.update_dock_window_geometry();
    }

    /// Immediately reclaims icon tracking keys, placeholder markers, and GPU textures for any
    /// closed unpinned app instead of waiting for +26 stale entries to accumulate.
    pub(super) fn gc_stale_app_icons(&mut self) {
        let mut live_keys: HashSet<String> = self
            .apps
            .iter()
            .filter(|a| !a.is_separator)
            .map(|a| a.key.clone())
            .collect();
        live_keys.insert("sys:launchpad".to_string());
        if self.config.show_dock_finder {
            live_keys.insert("sys:finder".to_string());
        }
        if self.config.show_dock_trash {
            live_keys.insert("sys:trash_empty".to_string());
            live_keys.insert("sys:trash_full".to_string());
        }
        let has_stale = self.loaded_icon_keys.iter().any(|k| !live_keys.contains(k))
            || self
                .placeholder_icon_keys
                .iter()
                .any(|k| !live_keys.contains(k))
            || self.loading_icon_keys.iter().any(|k| !live_keys.contains(k));
        if has_stale {
            let live_tray_keys: HashSet<String> =
                self.pinned_tray_icons.iter().map(|t| t.bitmap_key()).collect();
            self.loaded_icon_keys.retain(|k| live_keys.contains(k));
            self.loaded_icon_keys.shrink_to_fit();
            self.placeholder_icon_keys.retain(|k| live_keys.contains(k));
            self.placeholder_icon_keys.shrink_to_fit();
            self.loading_icon_keys.retain(|k| live_keys.contains(k));
            self.loading_icon_keys.shrink_to_fit();
            self.renderer
                .retain_icons(|k| live_keys.contains(k) || live_tray_keys.contains(k));
        }
    }

    /// Restores Dock GPU bitmaps on demand after a TDR / device reset without keeping duplicate
    /// CPU `IconPixels` resident for every app.
    pub(super) fn restore_icons_after_device_reset(&mut self) {
        self.loaded_icon_keys.clear();
        self.placeholder_icon_keys.clear();
        self.loading_icon_keys.clear();
        self.resolved_icon_paths.clear();
        self.finder_icon_loaded = false;
        self.trash_icons_loaded = false;
        if let Some(ref px) = self.launchpad_icon_pixels {
            self.renderer.ensure_icon("sys:launchpad", px);
            if self.renderer.get_icon("sys:launchpad").is_some() {
                self.loaded_icon_keys.insert("sys:launchpad".to_string());
            }
        }
        if self.config.show_dock_finder {
            self.ensure_finder_icon_loaded();
        }
        if self.config.show_dock_trash {
            self.ensure_trash_icons_loaded();
        }
        self.refresh_running_apps();
    }

    pub(super) fn consume_async_icons(&mut self) {
        let ready: Vec<(String, Option<IconPixels>)> = self
            .pending_async_icons
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default();
        if ready.is_empty() {
            return;
        }
        let mut updated = false;
        let mut evicted = Vec::new();
        for (key, px_opt) in ready {
            self.loading_icon_keys.remove(&key);
            let was_placeholder = self.placeholder_icon_keys.remove(&key);
            if let Some(px) = px_opt {
                if self.apps.iter().any(|a| a.key == key) {
                    self.renderer.set_icon(&key, &px);
                    if self.renderer.get_icon(&key).is_some() {
                        self.loaded_icon_keys.insert(key);
                    }
                    updated = true;
                } else if was_placeholder {
                    // App exited while its icon decoded: evict placeholder so next launch reloads fresh
                    self.loaded_icon_keys.remove(&key);
                    evicted.push(key);
                }
            } else if was_placeholder {
                self.loaded_icon_keys.remove(&key);
                evicted.push(key);
            }
        }
        if !evicted.is_empty() {
            let evicted_set: HashSet<&str> = evicted.iter().map(String::as_str).collect();
            self.renderer
                .retain_icons(|k| !evicted_set.contains(k));
        }
        if updated && self.vis == DockVisibility::Shown {
            self.request_render();
        }
    }

    /// Coalesces & throttles rapid WinEvent / ShellHook storms during heavy app launches so
    /// DeskPad stays 100% responsive and never starves bottom-edge summon timers!
    pub(super) fn schedule_window_refresh(&mut self) {
        if !self.win_refresh_pending
            && self.last_win_refresh_at.elapsed() >= Duration::from_millis(55)
        {
            self.handle_windows_changed();
        } else if !self.win_refresh_pending {
            self.win_refresh_pending = true;
            unsafe {
                let _ = SetTimer(self.dock_hwnd, DOCK_WIN_DEBOUNCE_TIMER, 55, None);
            }
        }
    }

    pub(super) fn handle_windows_changed(&mut self) {
        self.win_refresh_pending = false;
        self.last_win_refresh_at = Instant::now();
        unsafe {
            let _ = KillTimer(self.dock_hwnd, DOCK_WIN_DEBOUNCE_TIMER);
        }
        self.refresh_running_apps();
        self.check_pending_tray_wake_resolved();
        self.check_pending_launch_focus();
        self.clear_foreground_and_stale_alerts();
        self.sync_desktop_docked_state();
        self.guard_tray_zorder();
        self.sync_top_bar_live_state();
        // Defer live top-strip luma sampling (`BitBlt(GetDC(None))`) until 420ms AFTER the latest
        // window transition finishes, so DWM's ~250ms minimize/restore animation is NEVER stalled
        // mid-flight on Intel/AMD iGPU or hybrid Optimus laptops!
        self.theme_sync_pending = true;
        unsafe {
            let _ = SetTimer(self.dock_hwnd, DOCK_THEME_DEBOUNCE_TIMER, 420, None);
        }
        let tier = system_status::classify_foreground_window(
            &self.own_hwnds(),
            &self.config.game_fullscreen_blacklist,
        );
        // Keep 3px bottom sentinel on top of normal/maximized windows (never interrupt 3D games)
        if self.config.enabled
            && self.config.auto_hide
            && tier == WindowFullscreenTier::Normal
        {
            self.position_sentinel();
        }
        if self.vis == DockVisibility::Shown {
            self.request_render();
        }
    }

    pub(super) fn refresh_tray_icons(&mut self) {
        if self.tray_sync_pending {
            self.tray_sync_pending = false;
            if !self.dock_hwnd.is_invalid() {
                unsafe {
                    let _ = KillTimer(self.dock_hwnd, DOCK_TRAY_SYNC_DEBOUNCE_TIMER);
                }
            }
        }
        let icons = self
            .tray_proxy
            .as_ref()
            .map(|p| p.snapshot_visible_icons())
            .unwrap_or_default();

        // Build pinned tray icons list in the user's exact pinned order (up to 6 icons on Dock bar)
        let mut pinned = Vec::new();
        for key in &self.config.pinned_tray_keys {
            if let Some(it) = icons.iter().find(|it| &it.pin_key == key) {
                pinned.push(it.clone());
                if pinned.len() >= 6 {
                    break;
                }
            }
        }

        // Upload any new or dynamically updated tray icon bitmaps into Dock's D2D renderer
        for it in &pinned {
            if let Some(ref px) = it.pixels {
                let bkey = it.bitmap_key();
                let cur_ver = self.dock_tray_icon_versions.get(&bkey).copied().unwrap_or(0);
                if cur_ver != it.icon_version || self.renderer.get_icon(&bkey).is_none() {
                    self.renderer.set_icon(&bkey, px);
                    self.dock_tray_icon_versions.insert(bkey, it.icon_version);
                }
            }
        }

        let pinned_count_changed = pinned.len() != self.pinned_tray_icons.len();
        self.tray_icons = icons;
        self.pinned_tray_icons = pinned;

        // Clean up removed pinned tray icon GPU bitmaps
        let live_tray_keys: std::collections::HashSet<String> =
            self.pinned_tray_icons.iter().map(|t| t.bitmap_key()).collect();
        self.dock_tray_icon_versions
            .retain(|k, _| live_tray_keys.contains(k));
        self.renderer
            .retain_icons(|k| !k.starts_with("tray:") || live_tray_keys.contains(k));

        if let Some(ref mut flyout) = self.flyout {
            flyout.set_tray_snapshot(
                self.tray_icons.clone(),
                self.config.pinned_tray_keys.clone(),
            );
        }
        let tray_len = self.tray_icons.len();
        let pinned_trays = self.pinned_tray_icons.clone();
        self.for_each_top_bar_mut(|tb| tb.set_tray_state(tray_len, pinned_trays.clone()));
        self.sync_alerts_ui();
        if pinned_count_changed && self.shows_inline_status() {
            self.update_dock_window_geometry();
        }
        // Always refresh Dock when visible so macOS-style background-tray running dots stay live!
        if self.vis == DockVisibility::Shown {
            self.request_render();
        }
    }

    pub(super) fn ensure_finder_icon_loaded(&mut self) -> bool {
        if !self.config.show_dock_finder {
            return false;
        }
        if self.finder_icon_loaded && self.renderer.get_icon("sys:finder").is_some() {
            return false;
        }
        if self.renderer.get_icon("sys:finder").is_none() {
            let px = icon_loader::load_finder_icon();
            self.renderer.ensure_icon("sys:finder", &px);
        }
        let ok = self.renderer.get_icon("sys:finder").is_some();
        if ok {
            self.loaded_icon_keys.insert("sys:finder".to_string());
        }
        self.finder_icon_loaded = ok;
        ok
    }

    pub fn set_show_dock_finder(&mut self, show: bool) {
        self.config.show_dock_finder = show;
        if show {
            let _ = self.config.remove_explorer_pins();
            self.ensure_finder_icon_loaded();
        }
        self.config.save();
        self.refresh_running_apps();
        self.update_dock_window_geometry();
        if self.vis == DockVisibility::Shown {
            self.request_render();
        }
    }

    pub(super) fn ensure_trash_icons_loaded(&mut self) -> bool {
        if !self.config.show_dock_trash {
            return false;
        }
        if self.trash_icons_loaded
            && self.renderer.get_icon("sys:trash_empty").is_some()
            && self.renderer.get_icon("sys:trash_full").is_some()
        {
            return false;
        }
        let mut uploaded = false;
        for (key, full) in [("sys:trash_empty", false), ("sys:trash_full", true)] {
            if self.renderer.get_icon(key).is_none() {
                let px = icon_loader::load_recycle_bin_icon(full);
                self.renderer.ensure_icon(key, &px);
                if self.renderer.get_icon(key).is_some() {
                    self.loaded_icon_keys.insert(key.to_string());
                    uploaded = true;
                }
            }
        }
        self.trash_icons_loaded = self.renderer.get_icon("sys:trash_empty").is_some()
            && self.renderer.get_icon("sys:trash_full").is_some();
        uploaded
    }

    pub(super) fn refresh_trash_status(&mut self) {
        if !self.config.show_dock_trash {
            return;
        }
        let newly_loaded = self.ensure_trash_icons_loaded();
        if newly_loaded && self.vis == DockVisibility::Shown {
            self.request_render();
        }
        if self.trash_loading.swap(true, Ordering::AcqRel) {
            return;
        }
        let slot = Arc::clone(&self.pending_trash_status);
        let flag = Arc::clone(&self.trash_loading);
        let raw_hwnd = self.dock_hwnd.0 as isize;
        let _ = std::thread::Builder::new()
            .name("deskpad-trash-poll".to_string())
            .spawn(move || {
                let next = system_status::query_recycle_bin();
                if let Ok(mut g) = slot.lock() {
                    *g = Some(next);
                }
                flag.store(false, Ordering::Release);
                unsafe {
                    let h = HWND(raw_hwnd as *mut _);
                    if !h.is_invalid() {
                        let _ = PostMessageW(h, WM_TRASH_STATUS_READY, WPARAM(0), LPARAM(0));
                    }
                }
            });
    }

    pub(super) fn consume_async_trash_status(&mut self) {
        let next = self
            .pending_trash_status
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        if let Some(next) = next {
            if next != self.trash_status {
                self.trash_status = next;
                if self.vis == DockVisibility::Shown {
                    self.request_render();
                }
            }
        }
    }

    pub fn set_show_dock_trash(&mut self, show: bool) {
        self.config.show_dock_trash = show;
        self.config.save();
        if show {
            self.refresh_trash_status();
        }
        self.update_dock_window_geometry();
        if self.vis == DockVisibility::Shown {
            self.request_render();
        }
    }

    pub(super) fn find_matching_tray_icon(&self, app: &DockAppEntry) -> Option<&TrayIconItem> {
        self.tray_icons
            .iter()
            .find(|it| tray_item_matches_dock_entry(it, app))
    }

    /// Wakes a background tray-resident app (WeChat / QQ / NetEase / Clash / Everything, etc.)
    /// like macOS `applicationShouldHandleReopen` instead of spawning a second `.exe`:
    /// - Stage 1 sends an authentic single left-click (`LeftDown` + `LeftUp` / `NIN_SELECT`).
    /// - If Stage 1 immediately reveals/focuses a window (most modern apps), disarms immediately
    ///   (never double-toggling!).
    /// - If nothing appears within 165ms (double-click-only tray apps like Everything / Classic QQ /
    ///   Steam / PotPlayer), Stage 2 automatically sends `LeftDoubleClick`!
    pub(super) fn wake_app_from_tray(&mut self, tray: &TrayIconItem, anchor_rect: RECT) -> TrayClickResult {
        let Some(ref proxy) = self.tray_proxy else {
            return TrayClickResult::DeadWindow;
        };
        let res_down = proxy.send_mouse_event(tray.id, TrayMouseEvent::LeftDown, Some(anchor_rect));
        if res_down != TrayClickResult::Sent {
            return res_down;
        }
        let res_up = proxy.send_mouse_event(tray.id, TrayMouseEvent::LeftUp, Some(anchor_rect));
        if res_up != TrayClickResult::Sent {
            return res_up;
        }

        let mut baseline = HashMap::new();
        for w in &self.finder_windows {
            baseline.insert(w.hwnd.0 as isize, w.title.clone());
        }
        for app in &self.apps {
            for w in &app.windows {
                baseline.insert(w.hwnd.0 as isize, w.title.clone());
            }
        }
        let mut target_pid = 0u32;
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
                tray.target_hwnd,
                Some(&mut target_pid),
            );
        }
        self.pending_tray_wake = Some(PendingTrayWake {
            tray_id: tray.id,
            tray_exe_lower: tray
                .exe_path
                .as_ref()
                .map(|p| p.to_string_lossy().to_lowercase()),
            target_pid,
            anchor_rect,
            baseline_windows: baseline,
        });
        unsafe {
            let _ = SetTimer(self.dock_hwnd, DOCK_TRAY_WAKE_TIMER, 165, None);
        }
        self.begin_pending_launch_focus(false, None);
        TrayClickResult::Sent
    }

    pub(super) fn tray_wake_has_resolved(&self, wake: &PendingTrayWake) -> bool {
        // 1. Any newly visible top-level tracked window (e.g. hidden WeChat/QQ window restored)
        for app in &self.apps {
            for w in &app.windows {
                if !wake.baseline_windows.contains_key(&(w.hwnd.0 as isize)) {
                    return true;
                }
            }
        }
        // 2. Foreground window switched to the owning process or companion exe
        unsafe {
            let fg = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
            if !fg.is_invalid() && !self.own_hwnds().contains(&fg) {
                let mut fg_pid = 0u32;
                windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
                    fg,
                    Some(&mut fg_pid),
                );
                if wake.target_pid != 0 && fg_pid == wake.target_pid {
                    return true;
                }
                if let (Some(ref tray_exe), Some(fg_exe)) =
                    (&wake.tray_exe_lower, window_tracker::get_window_exe_path(fg))
                {
                    if crate::features::dock::config::are_same_app_exes(
                        Path::new(tray_exe),
                        None,
                        &fg_exe,
                        None,
                    ) {
                        return true;
                    }
                }
            }
        }
        // 3. A native tray popup menu opened
        system_status::is_context_menu_open()
    }

    pub(super) fn check_pending_tray_wake_resolved(&mut self) {
        let resolved = self
            .pending_tray_wake
            .as_ref()
            .map(|w| self.tray_wake_has_resolved(w))
            .unwrap_or(false);
        if resolved {
            self.pending_tray_wake = None;
            unsafe {
                let _ = KillTimer(self.dock_hwnd, DOCK_TRAY_WAKE_TIMER);
            }
        }
    }

    pub(super) fn tick_pending_tray_wake(&mut self) {
        unsafe {
            let _ = KillTimer(self.dock_hwnd, DOCK_TRAY_WAKE_TIMER);
        }
        let Some(wake) = self.pending_tray_wake.take() else {
            return;
        };
        self.refresh_running_apps();
        if self.tray_wake_has_resolved(&wake) {
            return;
        }
        // Stage 2: single-click did not open a window -> send LeftDoubleClick for classic/double-click tray apps!
        if let Some(ref proxy) = self.tray_proxy {
            let _ = proxy.send_mouse_event(
                wake.tray_id,
                TrayMouseEvent::LeftDoubleClick,
                Some(wake.anchor_rect),
            );
        }
    }

    pub(super) fn send_pinned_tray_event(&mut self, idx: usize, ev: TrayMouseEvent) {
        let Some(item) = self.pinned_tray_icons.get(idx).cloned() else {
            return;
        };
        let layout = self.compute_layout(0.0);
        let anchor = layout.pinned_tray_btns.get(idx).map(|r| {
            let s = self.dpi / 96.0;
            RECT {
                left: self.win_left_px + (r.left * s).round() as i32,
                top: self.win_top_px + (r.top * s).round() as i32,
                right: self.win_left_px + (r.right * s).round() as i32,
                bottom: self.win_top_px + (r.bottom * s).round() as i32,
            }
        });
        if let Some(ref proxy) = self.tray_proxy {
            let res = proxy.send_mouse_event(item.id, ev, anchor);
            if res == TrayClickResult::DeadWindow {
                self.refresh_tray_icons();
            } else if matches!(ev, TrayMouseEvent::LeftUp | TrayMouseEvent::LeftDoubleClick) {
                self.clear_alert_for_tray_id(item.id);
            }
        }
    }

    pub(super) fn clear_alert_for_tray_id(&mut self, id: TrayIconId) {
        if let Some(ref proxy) = self.tray_proxy {
            proxy.clear_blink_for_tray(id);
        }
        let target_item = self.tray_icons.iter().find(|t| t.id == id).cloned();
        let before = self.message_alerts.len();
        self.message_alerts.retain(|a| {
            if a.tray_id == Some(id) {
                return false;
            }
            if let Some(ref it) = target_item {
                if alert_matches_tray_item(a, it) {
                    return false;
                }
            }
            true
        });
        if self.message_alerts.len() != before {
            self.last_alert_peek_at = None;
            self.sync_alerts_ui();
        }
        if target_item.as_ref().map(|t| t.blink_dimmed).unwrap_or(false) {
            self.refresh_tray_icons();
        }
    }

    pub(super) fn handle_flyout_tray_actions(&mut self) {
        let actions = self
            .flyout
            .as_ref()
            .map(|f| f.take_tray_actions())
            .unwrap_or_default();
        for act in actions {
            match act {
                TrayFlyoutAction::MouseEvent { id, ev, anchor } => {
                    if let Some(ref proxy) = self.tray_proxy {
                        let res = proxy.send_mouse_event(id, ev, Some(anchor));
                        match res {
                            TrayClickResult::ElevationBlocked => {
                                if let Some(ref mut f) = self.flyout {
                                    f.set_tray_notice("该软件为管理员权限，受系统安全限制");
                                }
                            }
                            TrayClickResult::DeadWindow => {
                                self.refresh_tray_icons();
                            }
                            TrayClickResult::Sent => {
                                if matches!(ev, TrayMouseEvent::LeftUp | TrayMouseEvent::LeftDoubleClick) {
                                    self.clear_alert_for_tray_id(id);
                                }
                            }
                        }
                    }
                }
                TrayFlyoutAction::TogglePin { pin_key } => {
                    self.config.toggle_tray_pin(&pin_key);
                    self.refresh_tray_icons();
                }
            }
        }
    }

    pub(super) fn handle_top_bar_actions(&mut self) {
        let mut actions = self
            .top_bar
            .as_ref()
            .map(|tb| tb.take_actions())
            .unwrap_or_default();
        for tb in &self.secondary_top_bars {
            actions.extend(tb.take_actions());
        }
        for act in actions {
            match act {
                TopBarAction::OpenWindowsSettings => {
                    self.begin_pending_launch_focus(false, None);
                    system_status::open_uri("ms-settings:");
                }
                TopBarAction::OpenFlyout {
                    kind,
                    anchor_screen_cx,
                    bar_bottom_screen_y,
                    mon_rect,
                    dpi,
                } => {
                    if kind == FlyoutKind::Tray {
                        if let Some(ref proxy) = self.tray_proxy {
                            proxy.ensure_topmost_if_needed();
                        }
                        self.refresh_tray_icons();
                    }
                    if kind == FlyoutKind::Battery {
                        self.sync_do_not_disturb_now();
                        self.sync_control_states_ui();
                    }
                    self.hide_preview();
                    if let Some(ref mut flyout) = self.flyout {
                        flyout.toggle(
                            kind,
                            FlyoutAnchorEdge::Top,
                            anchor_screen_cx,
                            bar_bottom_screen_y,
                            mon_rect,
                            dpi,
                        );
                    }
                }
                TopBarAction::PinnedTrayMouse { id, ev, anchor } => {
                    if let Some(ref proxy) = self.tray_proxy {
                        let res = proxy.send_mouse_event(id, ev, Some(anchor));
                        if res == TrayClickResult::DeadWindow {
                            self.refresh_tray_icons();
                        } else if matches!(ev, TrayMouseEvent::LeftUp | TrayMouseEvent::LeftDoubleClick) {
                            self.clear_alert_for_tray_id(id);
                        }
                    }
                }
                TopBarAction::UnpinTray { pin_key } => {
                    self.config.toggle_tray_pin(&pin_key);
                    self.refresh_tray_icons();
                }
                TopBarAction::VolumeWheel { delta } => {
                    let step = if delta > 0 { 4 } else { -4 };
                    system_status::adjust_master_volume(step);
                    self.status = system_status::query_system_status();
                    let st = self.status.clone();
                    self.for_each_top_bar_mut(|tb| tb.set_status(st.clone()));
                    if self.vis == DockVisibility::Shown {
                        self.request_render();
                    }
                }
                TopBarAction::BrightnessWheel { delta } => {
                    let cur = brightness::get_cached_snapshot().percent as i32;
                    let next = (cur + if delta > 0 { 5 } else { -5 }).clamp(5, 100) as u8;
                    let snap = brightness::optimistic_update(None, next);
                    self.for_each_top_bar_mut(|tb| tb.set_brightness(snap.available, snap.percent));
                    if let Some(ref mut f) = self.flyout {
                        f.set_brightness(snap);
                    }
                    brightness::set_brightness_async(None, next, self.dock_hwnd);
                }
                TopBarAction::MediaTogglePlayPause => {
                    media_control::send_command_async(MediaCommand::TogglePlayPause, self.dock_hwnd);
                }
                TopBarAction::ToggleMute => {
                    system_status::toggle_master_mute();
                    self.status = system_status::query_system_status();
                    let st = self.status.clone();
                    self.for_each_top_bar_mut(|tb| tb.set_status(st.clone()));
                    if self.vis == DockVisibility::Shown {
                        self.request_render();
                    }
                }
                TopBarAction::ToggleKeepAwake => {
                    self.toggle_keep_awake();
                }
                TopBarAction::ToggleDoNotDisturb => {
                    self.toggle_do_not_disturb();
                }
                TopBarAction::ShowDesktop => {
                    self.hide_preview();
                    if let Some(ref mut f) = self.flyout {
                        f.hide_immediately();
                    }
                    let excl = self.own_hwnds();
                    system_status::toggle_show_desktop(&excl);
                    self.sync_desktop_docked_state();
                    self.sync_top_bar_live_state();
                }
                TopBarAction::OpenTaskManager => {
                    self.begin_pending_launch_focus(false, None);
                    shortcuts::launch_shortcut(std::path::Path::new("taskmgr.exe"), false);
                }
                TopBarAction::OpenUpdatePanel {
                    anchor_screen_cx,
                    bar_bottom_screen_y,
                    mon_rect,
                    dpi,
                } => {
                    self.hide_preview();
                    if let Some(ref mut cm) = self.context_menu {
                        cm.close();
                    }
                    if let Some(ref mut f) = self.flyout {
                        f.set_settings_config(self.config.clone());
                        f.set_hotkey_conflicts(
                            self.screenshot_hotkey_conflict,
                            self.clipboard_hotkey_conflict,
                        );
                        f.set_update_snapshot(updater::get_snapshot());
                        f.select_settings_system_tab();
                        f.toggle(
                            FlyoutKind::Settings,
                            FlyoutAnchorEdge::Top,
                            anchor_screen_cx,
                            bar_bottom_screen_y,
                            mon_rect,
                            dpi,
                        );
                    }
                }
                TopBarAction::DismissUpdateBadge { version } => {
                    self.dismissed_update_version = Some(version.clone());
                    self.for_each_top_bar_mut(|tb| {
                        tb.set_dismissed_update_version(Some(version.clone()));
                    });
                }
                TopBarAction::OpenContextMenu {
                    active_app_label,
                    active_exe_lower,
                    mon_rect,
                    dpi,
                } => {
                    self.open_global_context_menu(
                        true,
                        None,
                        Some((active_app_label, active_exe_lower)),
                        Some((mon_rect, dpi)),
                    );
                }
                TopBarAction::AppBarFullscreenPing => {
                    self.sync_top_bar_live_state();
                }
                TopBarAction::DisplayChanged => {
                    self.handle_display_or_dpi_change();
                }
            }
        }
    }

    /// Records a taskbar attention flash (`HSHELL_FLASH`, e.g. QQ / WeChat / Feishu / DingTalk / Discord / Steam).
    pub(super) fn on_window_flashed(&mut self, hwnd: HWND) {
        if hwnd.is_invalid() || self.do_not_disturb {
            return;
        }
        unsafe {
            if !windows::Win32::UI::WindowsAndMessaging::IsWindow(hwnd).as_bool() {
                return;
            }
            let mut pid = 0u32;
            windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 || pid == self.own_pid {
                return;
            }
            // Don't alert if the user is already focused on this exact window!
            let fg = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
            if fg == hwnd {
                return;
            }
        }

        let exe_path = window_tracker::get_window_exe_path(hwnd);
        let app_key = exe_path
            .as_ref()
            .map(|p| p.to_string_lossy().to_lowercase())
            .unwrap_or_else(|| format!("hwnd:{:x}", hwnd.0 as usize));

        // Skip Windows shell / DeskPad internals
        if app_key.ends_with("\\explorer.exe")
            || app_key.ends_with("\\deskpad.exe")
            || app_key.ends_with("\\shellexperiencehost.exe")
        {
            return;
        }

        let tray_id = self
            .tray_proxy
            .as_ref()
            .and_then(|p| p.find_tray_id_for_exe(&app_key));

        self.upsert_message_alert(app_key, Some(hwnd), tray_id, true);
    }

    /// Consumes pending tray-based message alerts (WeChat/QQ blank-icon blink, 2-frame A↔B ping-pong, or NIF_INFO balloon).
    pub(super) fn handle_tray_alerts(&mut self) {
        let events = self
            .tray_proxy
            .as_ref()
            .map(|p| p.take_alert_events())
            .unwrap_or_default();
        if events.is_empty() || self.do_not_disturb {
            return;
        }

        let fg_exe_lower = unsafe {
            let fg = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
            if !fg.is_invalid() {
                window_tracker::get_window_exe_path(fg)
                    .map(|p| p.to_string_lossy().to_lowercase())
            } else {
                None
            }
        };

        for ev in events {
            let app_key = ev
                .exe_path
                .as_ref()
                .map(|p| p.to_string_lossy().to_lowercase())
                .unwrap_or_else(|| ev.pin_key.clone());

            // Skip alerting if the user is already actively looking at this exact app!
            if fg_exe_lower.as_deref() == Some(app_key.as_str()) {
                continue;
            }

            let matched_hwnd = self
                .apps
                .iter()
                .find(|a| alert_key_matches_dock_entry(&app_key, a))
                .and_then(|a| a.windows.first().map(|w| w.hwnd));

            self.upsert_message_alert(app_key, matched_hwnd, Some(ev.id), ev.is_fresh_event);
        }
    }

    pub(super) fn upsert_message_alert(
        &mut self,
        app_key: String,
        target_hwnd: Option<HWND>,
        tray_id: Option<TrayIconId>,
        is_fresh_event: bool,
    ) {
        let now = Instant::now();
        let (is_brand_new, last_bounced_at, app_last_peeked) = if let Some(pos) =
            self.message_alerts.iter().position(|a| a.app_key == app_key)
        {
            let mut existing = self.message_alerts.remove(pos);
            if target_hwnd.is_some() {
                existing.target_hwnd = target_hwnd;
            }
            if tray_id.is_some() {
                existing.tray_id = tray_id;
            }
            existing.alerted_at = now;
            let prev_bounce = existing.last_bounced_at;
            let prev_peek = existing.last_peeked_at;
            self.message_alerts.insert(0, existing);
            (false, prev_bounce, prev_peek)
        } else {
            self.message_alerts.insert(
                0,
                AppMessageAlert {
                    app_key: app_key.clone(),
                    target_hwnd,
                    tray_id,
                    alerted_at: now,
                    last_bounced_at: now,
                    last_peeked_at: None,
                },
            );
            if self.message_alerts.len() > 12 {
                self.message_alerts.truncate(12);
            }
            (true, now, None)
        };

        let has_dock_match = self
            .apps
            .iter()
            .any(|a| !a.is_separator && alert_key_matches_dock_entry(&app_key, a));
        let is_hidden_or_hiding = matches!(self.vis, DockVisibility::Hidden | DockVisibility::Hiding);
        let fg_tier = if has_dock_match && is_hidden_or_hiding {
            system_status::classify_foreground_window(
                &self.own_hwnds(),
                &self.config.game_fullscreen_blacklist,
            )
        } else {
            WindowFullscreenTier::Normal
        };
        let do_peek = should_trigger_alert_peek(
            self.config.enabled,
            self.config.auto_hide,
            is_hidden_or_hiding,
            has_dock_match,
            self.launchpad_open,
            self.do_not_disturb,
            self.taskbar_guard.is_tray_peeking(),
            fg_tier,
            is_brand_new,
            is_fresh_event,
            app_last_peeked,
            self.last_alert_peek_at,
            now,
        );

        // Authentic macOS Dock feedback:
        // - If Dock is auto-hidden/hiding -> non-activating brief peek-up (~1.65s) with crisp 2-hop
        //   bounce + red unread badge, then smooth auto-retract!
        // - If Dock is already visible -> gentle single hop on the matching Dock icon (rate-limited).
        if do_peek {
            self.alert_peek_until = Some(now + Duration::from_millis(1650));
            self.last_alert_peek_at = Some(now);
            if let Some(a) = self.message_alerts.first_mut() {
                a.last_peeked_at = Some(now);
                a.last_bounced_at = now;
            }
            self.show_dock();
            for app in &mut self.apps {
                if !app.is_separator && alert_key_matches_dock_entry(&app_key, app) {
                    app.bounce_t = 1.0;
                    app.bounce_launch = true;
                    break;
                }
            }
            self.start_anim_timer();
        } else if self.vis == DockVisibility::Shown && has_dock_match {
            let bounce_cooldown = if is_fresh_event {
                Duration::from_millis(1800)
            } else {
                Duration::from_secs(6)
            };
            let should_in_place_bounce =
                is_brand_new || now.saturating_duration_since(last_bounced_at) >= bounce_cooldown;
            if should_in_place_bounce {
                if let Some(a) = self.message_alerts.first_mut() {
                    a.last_bounced_at = now;
                }
                for app in &mut self.apps {
                    if !app.is_separator && alert_key_matches_dock_entry(&app_key, app) {
                        app.bounce_t = 0.85;
                        app.bounce_launch = false;
                        break;
                    }
                }
                self.start_anim_timer();
            }
        }

        self.sync_alerts_ui();
    }

    pub(super) fn app_has_unread_alert(&self, entry: &DockAppEntry) -> bool {
        if entry.is_separator || self.message_alerts.is_empty() {
            return false;
        }
        self.message_alerts
            .iter()
            .any(|a| alert_key_matches_dock_entry(&a.app_key, entry))
    }

    pub(super) fn clear_alert_for_dock_entry(&mut self, entry: &DockAppEntry) {
        let before = self.message_alerts.len();
        self.message_alerts
            .retain(|a| !alert_key_matches_dock_entry(&a.app_key, entry));
        if self.message_alerts.len() != before {
            self.last_alert_peek_at = None;
            self.sync_alerts_ui();
        }
    }

    /// Automatically clears alerts for whichever app just became foreground, and prunes dead/expired alerts.
    pub(super) fn clear_foreground_and_stale_alerts(&mut self) {
        if self.message_alerts.is_empty() {
            return;
        }
        let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
        let fg_exe = if !fg.is_invalid() {
            window_tracker::get_window_exe_path(fg).map(|p| p.to_string_lossy().to_lowercase())
        } else {
            None
        };

        let before = self.message_alerts.len();
        let tray_icons = &self.tray_icons;
        self.message_alerts.retain(|a| {
            // Auto-clear as soon as user enters/focuses the alerting app
            if !fg.is_invalid() && a.target_hwnd == Some(fg) {
                return false;
            }
            if let Some(ref fexe) = fg_exe {
                if &a.app_key == fexe || exe_stem_matches(&a.app_key, fexe) {
                    return false;
                }
            }
            // Expire unclicked alerts older than 15 minutes
            if a.alerted_at.elapsed() > Duration::from_secs(900) {
                return false;
            }
            // Keep if either target HWND is still alive OR associated tray icon is still alive
            let hwnd_alive = a
                .target_hwnd
                .map(|h| unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(h).as_bool() })
                .unwrap_or(false);
            let tray_alive = a
                .tray_id
                .map(|tid| tray_icons.iter().any(|t| t.id == tid))
                .unwrap_or(false);
            hwnd_alive || tray_alive
        });

        if self.message_alerts.len() != before {
            self.last_alert_peek_at = None;
            self.sync_alerts_ui();
        }
    }

    /// Synchronizes macOS Plan A unread alert indicators:
    /// - Dock icons show red badges + single bounce (re-rendered immediately if Dock is shown).
    /// - Pinned TopBar tray icons show live blink pulses (`blink_dimmed` / native bitmap updates)
    ///   PLUS a crisp corner red unread dot for instant at-a-glance visibility!
    /// - TopBar collapsed tray chevron (`v`) shows a subtle red dot whenever an alerting app is NOT
    ///   already pinned visibly onto the TopBar (covers both collapsed tray apps & non-tray flashes).
    /// - Tray Flyout grid mirrors live blink + corner unread dots for hidden tray apps.
    pub(super) fn sync_alerts_ui(&mut self) {
        let has_hidden_tray_alert = has_collapsed_tray_alert(
            &self.message_alerts,
            &self.tray_icons,
            &self.pinned_tray_icons,
        );
        let alerted_keys = collect_alerted_tray_keys(&self.message_alerts, &self.tray_icons);
        self.for_each_top_bar_mut(|tb| {
            tb.set_tray_alert(has_hidden_tray_alert, alerted_keys.clone());
        });
        if let Some(ref mut flyout) = self.flyout {
            flyout.set_tray_alerted_keys(alerted_keys);
        }
        if self.vis == DockVisibility::Shown {
            self.request_render();
        }
    }

    pub(super) fn clone_windows_taskbar_into_dock(&mut self) {
        let (msg, is_err) = match self.config.clone_from_windows_taskbar() {
            Ok(stats) if stats.added > 0 => {
                self.resolved_icon_paths.clear();
                self.resolved_aumids.clear();
                self.refresh_running_apps();
                self.update_dock_window_geometry();
                if self.vis == DockVisibility::Shown {
                    self.request_render();
                }
                let text = if stats.skipped > 0 {
                    format!("已合并导入 {} 项（保留 {} 项已有）", stats.added, stats.skipped)
                } else {
                    format!("已导入 {} 项（已保留原有图标）", stats.added)
                };
                (text, false)
            }
            Ok(_) => ("任务栏固定应用均已在软件坞中".to_string(), false),
            Err(e) => (e, true),
        };
        if let Some(ref mut f) = self.flyout {
            f.set_settings_config(self.config.clone());
            f.set_pin_clone_notice(msg, is_err);
        }
    }

    pub(super) fn restore_dock_pin_backup(&mut self) {
        let (msg, is_err) = match self.config.restore_pre_clone_backup() {
            Ok(n) => {
                self.resolved_icon_paths.clear();
                self.resolved_aumids.clear();
                self.refresh_running_apps();
                self.update_dock_window_geometry();
                if self.vis == DockVisibility::Shown {
                    self.request_render();
                }
                (format!("已还原原软件坞备份（{} 项）", n), false)
            }
            Err(e) => (e, true),
        };
        if let Some(ref mut f) = self.flyout {
            f.set_settings_config(self.config.clone());
            f.set_pin_clone_notice(msg, is_err);
        }
    }
}

pub(super) fn is_explorer_running_group(g: &RunningAppGroup) -> bool {
    if g.aumid
        .as_deref()
        .map(|a| a.eq_ignore_ascii_case("microsoft.windows.explorer"))
        .unwrap_or(false)
    {
        return true;
    }
    let key_l = g.match_key.trim().to_ascii_lowercase();
    if key_l == "explorer.exe"
        || key_l.ends_with("\\explorer.exe")
        || key_l == "aumid:microsoft.windows.explorer"
    {
        return true;
    }
    g.exe_path
        .as_ref()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .map(|s| s.eq_ignore_ascii_case("explorer.exe"))
        .unwrap_or(false)
}

pub(super) fn launch_finder_window(target: Option<&str>) {
    if let Some(uri) = target {
        shortcuts::launch_shortcut(Path::new(uri), false);
    } else {
        let explorer = std::env::var_os("SystemRoot")
            .map(|s| PathBuf::from(s).join("explorer.exe"))
            .filter(|p| p.exists())
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows\explorer.exe"));
        shortcuts::launch_shortcut(&explorer, false);
    }
}

pub(super) fn launch_dock_entry_path(path: &Path) {
    if let Some(raw_aumid) = crate::features::dock::config::extract_apps_folder_aumid(path) {
        crate::platform::app_catalog::launch_apps_folder_app(&raw_aumid, None, false);
    } else {
        shortcuts::launch_shortcut(path, false);
    }
}

pub(super) fn pinned_app_from_dock_entry(app: &DockAppEntry) -> Option<PinnedDockApp> {
    if let Some(ref p) = app.launch_path {
        if let Some(raw_aumid) = crate::features::dock::config::extract_apps_folder_aumid(p) {
            let a_lower = raw_aumid.to_ascii_lowercase();
            return Some(PinnedDockApp {
                match_key: if a_lower == "microsoft.windows.explorer" {
                    r"c:\windows\explorer.exe".to_string()
                } else {
                    format!("aumid:{}", a_lower)
                },
                name: app.name.clone(),
                launch_path: p.clone(),
                target_exe: None,
                aumid: Some(a_lower),
                is_separator: false,
            });
        }
        let is_uwp_host = p
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| {
                let l = n.to_ascii_lowercase();
                l == "applicationframehost.exe" || l == "wwahost.exe"
            })
            .unwrap_or(false);
        if is_uwp_host {
            if let Some(ref a) = app.aumid {
                let a_lower = a.trim().to_ascii_lowercase();
                if !a_lower.is_empty() {
                    return Some(PinnedDockApp {
                        match_key: format!("aumid:{}", a_lower),
                        name: app.name.clone(),
                        launch_path: PathBuf::from(format!("shell:AppsFolder\\{}", a.trim())),
                        target_exe: None,
                        aumid: Some(a_lower),
                        is_separator: false,
                    });
                }
            }
        }
        return Some(PinnedDockApp {
            match_key: app.key.clone(),
            name: app.name.clone(),
            launch_path: p.clone(),
            target_exe: Some(p.clone()),
            aumid: app.aumid.clone(),
            is_separator: false,
        });
    }
    if let Some(ref a) = app.aumid {
        let a_lower = a.trim().to_ascii_lowercase();
        if !a_lower.is_empty() {
            return Some(PinnedDockApp {
                match_key: format!("aumid:{}", a_lower),
                name: app.name.clone(),
                launch_path: PathBuf::from(format!("shell:AppsFolder\\{}", a.trim())),
                target_exe: None,
                aumid: Some(a_lower),
                is_separator: false,
            });
        }
    }
    None
}

/// Fallback matcher for Pass 2 & Pass 3 of `refresh_running_apps()`:
/// Matches a pinned launcher/versioned/stub shortcut (such as Douyin `douyin_launcher.exe` ->
/// `4.8.0\douyin.exe`, Steam `Steam.exe` -> `steamwebhelper.exe`, Firefox's Desktop `Firefox.exe`,
/// or Squirrel `Update.exe` -> `app-1.0\Discord.exe`) to its runtime `RunningAppGroup` so the
/// Dock NEVER shows duplicate app icons!
pub(super) fn find_fallback_running_match(
    pinned: &PinnedDockApp,
    effective_launch: &Path,
    live_target: Option<&Path>,
    pinned_aumid: Option<&str>,
    remaining: &HashMap<String, RunningAppGroup>,
) -> Option<String> {
    let pinned_exe = live_target.unwrap_or(effective_launch);

    // 2a. Universal Windows identity comparator: AUMID, non-generic `.exe` basename,
    //     same canonical app install root + launcher/helper/stem relation, or cross-dir launcher stem!
    for (k, g) in remaining {
        if let Some(ref run_exe) = g.exe_path {
            if crate::features::dock::config::are_same_app_exes(
                pinned_exe,
                pinned_aumid,
                run_exe,
                g.aumid.as_deref(),
            ) {
                return Some(k.clone());
            }
        }
    }

    // 2b. For wrapper shortcuts without a specific `.exe` basename (e.g. `Update.exe` Squirrel apps or `.url` games),
    // match a remaining running group whose normalized exe stem equals the pinned display name (respecting AUMID conflicts).
    let pinned_base = live_target
        .and_then(crate::features::dock::config::non_generic_exe_basename)
        .or_else(|| crate::features::dock::config::non_generic_exe_basename(effective_launch))
        .or_else(|| crate::features::dock::config::non_generic_exe_basename_from_key(&pinned.match_key));
    if pinned_base.is_none() {
        let norm_pin = crate::platform::app_catalog::normalize_dedup_name(&pinned.name);
        if norm_pin.len() >= 2 {
            for (k, g) in remaining {
                if let (Some(pa), Some(ga)) = (pinned_aumid, g.aumid.as_deref()) {
                    if pa != ga {
                        continue;
                    }
                }
                let run_stem = g
                    .exe_path
                    .as_deref()
                    .and_then(|p| p.file_stem())
                    .and_then(|s| s.to_str())
                    .map(crate::platform::app_catalog::normalize_dedup_name)
                    .unwrap_or_default();
                if !run_stem.is_empty() && run_stem == norm_pin {
                    return Some(k.clone());
                }
            }
        }
    }
    None
}

/// Pass 2b / Pass 3 fallback for single-binary apps whose pinned shortcut stamps a sub-feature or
/// timestamped AUMID (e.g. `QuarkClouddrive_1796461393645` on `夸克网盘.lnk`) while the running
/// window reports the main app's AUMID (e.g. `Quark` on `7.7.0.1113\quark.exe`).
/// Strictly preserves isolation for browser PWAs (`_crx_`), multi-profile browsers (`.UserData.`),
/// and UWP hosts (`ApplicationFrameHost.exe` / `WWAHost.exe`).
pub(super) fn find_unclaimed_same_exe_match(
    effective_launch: &Path,
    live_target: Option<&Path>,
    pinned_aumid: Option<&str>,
    remaining: &HashMap<String, RunningAppGroup>,
) -> Option<String> {
    let pinned_exe = live_target.unwrap_or(effective_launch);
    for (k, g) in remaining {
        let Some(ref run_exe) = g.exe_path else {
            continue;
        };
        if crate::features::dock::config::aumids_are_strictly_separate(
            pinned_exe,
            pinned_aumid,
            run_exe,
            g.aumid.as_deref(),
        ) {
            continue;
        }
        if crate::features::dock::config::are_same_app_exes(pinned_exe, None, run_exe, None) {
            return Some(k.clone());
        }
    }
    None
}

pub(super) fn extract_non_generic_exe_stem(key: &str) -> Option<String> {
    let lower = key.trim().to_ascii_lowercase();
    if !lower.ends_with(".exe") {
        return None;
    }
    let stem = std::path::Path::new(&lower)
        .file_stem()
        .and_then(|s| s.to_str())?
        .to_string();
    if matches!(
        stem.as_str(),
        "electron" | "javaw" | "java" | "python" | "pythonw" | "node" | "update" | "launcher"
    ) {
        return None;
    }
    Some(stem)
}

pub(super) fn exe_stem_matches(a: &str, b: &str) -> bool {
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    match (extract_non_generic_exe_stem(a), extract_non_generic_exe_stem(b)) {
        (Some(sa), Some(sb)) => sa == sb,
        _ => false,
    }
}

pub(super) fn alert_key_matches_dock_entry(alert_key: &str, entry: &DockAppEntry) -> bool {
    if entry.is_separator || entry.is_folder {
        return false;
    }
    if exe_stem_matches(alert_key, &entry.key) {
        return true;
    }
    if let Some(ref te) = entry.target_exe {
        let te_str = te.to_string_lossy();
        if exe_stem_matches(alert_key, &te_str) {
            return true;
        }
    }
    if let Some(ref lp) = entry.launch_path {
        let lp_str = lp.to_string_lossy();
        if exe_stem_matches(alert_key, &lp_str) {
            return true;
        }
    }
    false
}

/// Browsers & OS shell hosts whose tray icons (if any) open a tiny background menu rather than
/// restoring a main app window — clicking them in the Dock should launch a proper window normally.
pub(super) fn is_non_tray_wake_host(exe_path: &Path) -> bool {
    let Some(fname) = exe_path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.to_ascii_lowercase())
    else {
        return true;
    };
    matches!(
        fname.as_str(),
        "explorer.exe"
            | "chrome.exe"
            | "msedge.exe"
            | "firefox.exe"
            | "brave.exe"
            | "opera.exe"
            | "vivaldi.exe"
            | "arc.exe"
            | "cmd.exe"
            | "powershell.exe"
            | "pwsh.exe"
            | "windowsterminal.exe"
            | "applicationframehost.exe"
            | "shellexperiencehost.exe"
    )
}

/// Matches a live background system-tray icon (`TrayIconItem`) to a Dock app entry so clicking the
/// Dock icon (e.g. WeChat, QQ, NetEase Music, Clash, Everything, Feishu, Discord) wakes its hidden
/// tray window like macOS `applicationShouldHandleReopen` instead of spawning a duplicate `.exe`!
pub(super) fn tray_item_matches_dock_entry(tray: &TrayIconItem, entry: &DockAppEntry) -> bool {
    if entry.is_separator || entry.is_folder || tray.hidden || tray.callback_msg == 0 {
        return false;
    }
    let Some(tray_exe) = tray.exe_path.as_deref() else {
        return false;
    };
    if is_non_tray_wake_host(tray_exe) {
        return false;
    }

    // 1. Compare via our universal app identity matcher (`target_exe`, `.exe` `launch_path`, `.exe` `key`)
    let mut candidates: Vec<&Path> = Vec::with_capacity(3);
    if let Some(ref te) = entry.target_exe {
        candidates.push(te.as_path());
    }
    if let Some(ref lp) = entry.launch_path {
        if lp
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("exe"))
            .unwrap_or(false)
        {
            candidates.push(lp.as_path());
        }
    }
    if entry.key.ends_with(".exe") {
        candidates.push(Path::new(&entry.key));
    }
    for cand in candidates {
        if crate::features::dock::config::are_same_app_exes(cand, entry.aumid.as_deref(), tray_exe, None) {
            return true;
        }
    }

    // 2. Microsoft Store / MSIX packaged apps (`shell:AppsFolder\<PackageFamilyName>!<AppId>`)
    //    matching a tray executable running from `...\WindowsApps\<PackageName>_<ver>_..._<PublisherId>\...`
    if let Some(ref aumid) = entry.aumid {
        if let Some((pkg_family, _)) = aumid.split_once('!') {
            if let Some((pkg_name, pub_id)) = pkg_family.rsplit_once('_') {
                if pkg_name.len() >= 4 && pub_id.len() >= 8 {
                    let tray_lower = tray_exe.to_string_lossy().to_ascii_lowercase();
                    let name_needle = format!("\\windowsapps\\{}_", pkg_name.to_ascii_lowercase());
                    let pub_needle = format!("_{}\\", pub_id.to_ascii_lowercase());
                    if tray_lower.contains(&name_needle) && tray_lower.contains(&pub_needle) {
                        return true;
                    }
                }
            }
        }
    }

    false
}

#[allow(clippy::too_many_arguments)]
pub(super) fn should_trigger_alert_peek(
    dock_enabled: bool,
    auto_hide: bool,
    is_hidden_or_hiding: bool,
    has_dock_match: bool,
    launchpad_open: bool,
    do_not_disturb: bool,
    tray_peeking: bool,
    fg_tier: WindowFullscreenTier,
    is_brand_new: bool,
    is_fresh_event: bool,
    app_last_peeked: Option<Instant>,
    global_last_peeked: Option<Instant>,
    now: Instant,
) -> bool {
    if !dock_enabled
        || !auto_hide
        || !is_hidden_or_hiding
        || !has_dock_match
        || launchpad_open
        || do_not_disturb
        || tray_peeking
        || fg_tier != WindowFullscreenTier::Normal
    {
        return false;
    }
    // Brand-new unread alert for an app: peek immediately (0ms per-app, 1.8s global burst guard).
    // Genuine new follow-up message (HSHELL_FLASH / balloon / unread count bump / new badge): 2.5s cooldown.
    // Repetitive 400ms continuous tray blink loop for the same already-unread message: 10s calm interval.
    let app_cd = if is_brand_new {
        Duration::ZERO
    } else if is_fresh_event {
        Duration::from_millis(2500)
    } else {
        Duration::from_secs(10)
    };
    let global_cd = if is_brand_new {
        Duration::from_millis(1800)
    } else if is_fresh_event {
        Duration::from_millis(2200)
    } else {
        Duration::from_secs(5)
    };
    let app_ok = app_last_peeked
        .map(|t| now.saturating_duration_since(t) >= app_cd)
        .unwrap_or(true);
    let global_ok = global_last_peeked
        .map(|t| now.saturating_duration_since(t) >= global_cd)
        .unwrap_or(true);
    app_ok && global_ok
}

pub(super) fn alert_matches_tray_item(alert: &AppMessageAlert, it: &TrayIconItem) -> bool {
    if alert.tray_id == Some(it.id) {
        return true;
    }
    if let Some(ref ep) = it.exe_path {
        let s = ep.to_string_lossy();
        if exe_stem_matches(&alert.app_key, &s) {
            return true;
        }
    }
    it.pin_key.eq_ignore_ascii_case(&alert.app_key)
}

pub(super) fn collect_alerted_tray_keys(
    alerts: &[AppMessageAlert],
    all_tray_icons: &[TrayIconItem],
) -> HashSet<String> {
    let mut keys = HashSet::new();
    for it in all_tray_icons {
        if alerts.iter().any(|a| alert_matches_tray_item(a, it)) {
            keys.insert(it.pin_key.clone());
        }
    }
    keys
}

/// Returns `true` if at least one unread alert is NOT already displayed on a pinned TopBar tray
/// icon (i.e. collapsed inside the `v` tray OR a non-tray app flashing via `HSHELL_FLASH`).
pub(super) fn has_collapsed_tray_alert(
    alerts: &[AppMessageAlert],
    all_tray_icons: &[TrayIconItem],
    pinned_tray_icons: &[TrayIconItem],
) -> bool {
    for alert in alerts {
        let matched_pinned = pinned_tray_icons
            .iter()
            .any(|p| alert_matches_tray_item(alert, p));
        if matched_pinned {
            continue;
        }
        let matched_tray = all_tray_icons
            .iter()
            .any(|it| alert_matches_tray_item(alert, it));
        if matched_tray || alert.target_hwnd.is_some() {
            return true;
        }
    }
    false
}
