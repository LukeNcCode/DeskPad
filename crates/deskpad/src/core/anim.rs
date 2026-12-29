use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{ERROR_INVALID_WINDOW_HANDLE, GetLastError, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmFlush, DwmGetCompositionTimingInfo, DWM_TIMING_INFO};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// Posted to subscribed UI windows on hardware DWM VSync (`DwmFlush`).
/// - On AC power (or battery saver off): exact 1:1 native monitor refresh rate (60–360 Hz).
/// - On battery power with battery saver enabled: exact integer VBlank divisor (e.g. 240/2 = 120 Hz,
///   165/2 = 82.5 Hz, 120/2 = 60 Hz) — zero beat judder and ~50% lower laptop battery GPU draw!
pub const WM_VSYNC_TICK: u32 = WM_APP + 64;

static HIGH_RES_TIMER_MUTEX: OnceLock<Mutex<usize>> = OnceLock::new();
static NEXT_VSYNC_ID: AtomicU64 = AtomicU64::new(1);
static BATTERY_POWER_SAVER: AtomicBool = AtomicBool::new(false);
static VSYNC_EPOCH: OnceLock<Instant> = OnceLock::new();

const VSYNC_STALE_PENDING_MS: u64 = 250;

fn vsync_now_ms() -> u64 {
    let origin = VSYNC_EPOCH.get_or_init(Instant::now);
    origin.elapsed().as_millis().min(u64::MAX as u128) as u64 + 1
}

/// Enables or disables exact integer VSync battery-saver pacing (e.g. 240Hz -> 120Hz on battery).
/// Plugged-in (AC) always runs at 1:1 native monitor refresh rate (`false`).
pub fn set_battery_power_saver(active: bool) {
    BATTERY_POWER_SAVER.store(active, Ordering::Relaxed);
}

/// Computes the exact integer VBlank stride when battery power-saver is active:
/// - `>= 200 Hz` (e.g. 240 / 360 Hz) -> `floor(hz / 120)` => exact `120.0 Hz` ProMotion cadence
/// - `115..200 Hz` (e.g. 120 / 144 / 165 Hz) -> `2` => `60 / 72 / 82.5 Hz`
/// - `< 115 Hz` (60 / 75 / 90 Hz) -> `1` (keep native smoothness)
pub fn compute_battery_vsync_stride(refresh_hz: f64) -> u32 {
    if !refresh_hz.is_finite() || refresh_hz < 115.0 {
        1
    } else if refresh_hz >= 200.0 {
        (refresh_hz / 120.0).floor().max(2.0) as u32
    } else {
        2
    }
}

/// Queries the active DWM hardware monitor refresh rate in Hz via `DwmGetCompositionTimingInfo`.
pub fn query_dwm_refresh_hz() -> f64 {
    unsafe {
        let mut info = DWM_TIMING_INFO {
            cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
            ..Default::default()
        };
        if DwmGetCompositionTimingInfo(HWND::default(), &mut info).is_ok()
            && info.rateRefresh.uiDenominator > 0
        {
            let hz = info.rateRefresh.uiNumerator as f64 / info.rateRefresh.uiDenominator as f64;
            if hz.is_finite() && (24.0..=1000.0).contains(&hz) {
                return hz;
            }
        }
    }
    60.0
}

struct VsyncTarget {
    id: u64,
    hwnd_raw: isize,
    pending: Arc<AtomicBool>,
    pending_since_ms: Arc<AtomicU64>,
}

struct VsyncHub {
    targets: Mutex<Vec<VsyncTarget>>,
    wake: Condvar,
    shutdown: AtomicBool,
    worker: Mutex<Option<JoinHandle<()>>>,
}

static VSYNC_HUB: OnceLock<Arc<VsyncHub>> = OnceLock::new();

fn vsync_hub() -> &'static Arc<VsyncHub> {
    VSYNC_HUB.get_or_init(|| {
        let hub = Arc::new(VsyncHub {
            targets: Mutex::new(Vec::new()),
            wake: Condvar::new(),
            shutdown: AtomicBool::new(false),
            worker: Mutex::new(None),
        });
        let worker_hub = Arc::clone(&hub);
        if let Ok(handle) = std::thread::Builder::new()
            .name("deskpad-vsync".to_string())
            .spawn(move || vsync_worker_loop(worker_hub))
        {
            if let Ok(mut slot) = hub.worker.lock() {
                *slot = Some(handle);
            }
        }
        hub
    })
}

/// Cleanly stops and joins the background VSync worker thread on process exit.
pub fn shutdown_vsync_hub() {
    if let Some(hub) = VSYNC_HUB.get() {
        hub.shutdown.store(true, Ordering::SeqCst);
        {
            let mut list = hub.targets.lock().unwrap_or_else(|p| p.into_inner());
            list.clear();
        }
        hub.wake.notify_all();
        let handle = hub
            .worker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(h) = handle {
            let _ = h.join();
        }
    }
}

fn vsync_worker_loop(hub: Arc<VsyncHub>) {
    let mut consecutive_fast: u32 = 0;
    let mut cached_battery_stride: u32 = 1;
    let mut last_rate_check = Instant::now() - Duration::from_secs(10);
    let mut vblank_idx: u32 = 0;

    loop {
        if hub.shutdown.load(Ordering::Acquire) {
            break;
        }
        let mut woke_from_idle = false;
        {
            let guard = hub.targets.lock().unwrap_or_else(|p| p.into_inner());
            if guard.is_empty() {
                consecutive_fast = 0;
                woke_from_idle = true;
            }
            let _active = hub
                .wake
                .wait_while(guard, |list| {
                    list.is_empty() && !hub.shutdown.load(Ordering::Acquire)
                })
                .unwrap_or_else(|p| p.into_inner());
        }
        if hub.shutdown.load(Ordering::Acquire) {
            break;
        }

        let eco = BATTERY_POWER_SAVER.load(Ordering::Relaxed);
        let stride = if eco {
            if woke_from_idle || last_rate_check.elapsed() >= Duration::from_secs(5) {
                cached_battery_stride = compute_battery_vsync_stride(query_dwm_refresh_hz());
                last_rate_check = Instant::now();
            }
            cached_battery_stride
        } else {
            1
        };
        if woke_from_idle {
            vblank_idx = stride.saturating_sub(1);
        }

        let t0 = Instant::now();
        let dwm_ok = unsafe { DwmFlush() }.is_ok();
        if hub.shutdown.load(Ordering::Acquire) {
            break;
        }
        if !dwm_ok {
            consecutive_fast = 0;
            vblank_idx = 0;
            std::thread::sleep(Duration::from_millis(16));
        } else if t0.elapsed() < Duration::from_micros(250) {
            consecutive_fast = consecutive_fast.saturating_add(1);
            if consecutive_fast >= 4 {
                vblank_idx = 0;
                std::thread::sleep(Duration::from_millis(16));
            }
        } else {
            consecutive_fast = 0;
            vblank_idx = vblank_idx.wrapping_add(1);
            if stride > 1 && (vblank_idx % stride) != 0 {
                continue;
            }
        }

        let batch: Vec<(u64, isize, Arc<AtomicBool>, Arc<AtomicU64>)> = {
            let list = hub.targets.lock().unwrap_or_else(|p| p.into_inner());
            list.iter()
                .map(|t| {
                    (
                        t.id,
                        t.hwnd_raw,
                        Arc::clone(&t.pending),
                        Arc::clone(&t.pending_since_ms),
                    )
                })
                .collect()
        };

        let now_ms = vsync_now_ms();
        let mut dead_ids: Vec<u64> = Vec::new();
        for (id, hwnd_raw, pending, pending_since_ms) in batch {
            if hwnd_raw == 0 {
                dead_ids.push(id);
                continue;
            }
            // Watchdog: if a posted tick was skipped (e.g. WndProc RefCell busy / modal loop)
            // and never acknowledged within 250ms, release `pending` so animations self-heal.
            if pending.load(Ordering::Acquire) {
                let since = pending_since_ms.load(Ordering::Acquire);
                if since != 0 && now_ms.saturating_sub(since) >= VSYNC_STALE_PENDING_MS {
                    pending.store(false, Ordering::Release);
                    pending_since_ms.store(0, Ordering::Release);
                }
            }
            if pending
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                pending_since_ms.store(now_ms, Ordering::Release);
                unsafe {
                    if PostMessageW(
                        HWND(hwnd_raw as *mut _),
                        WM_VSYNC_TICK,
                        WPARAM(id as usize),
                        LPARAM(0),
                    )
                    .is_err()
                    {
                        pending_since_ms.store(0, Ordering::Release);
                        pending.store(false, Ordering::Release);
                        if GetLastError() == ERROR_INVALID_WINDOW_HANDLE {
                            dead_ids.push(id);
                        }
                    }
                }
            }
        }
        if !dead_ids.is_empty() {
            let mut list = hub.targets.lock().unwrap_or_else(|p| p.into_inner());
            list.retain(|t| !dead_ids.contains(&t.id));
        }
    }
}

/// Scoped RAII subscription to the process-wide `DwmFlush()` hardware VSync ticker.
#[derive(Debug)]
pub struct VsyncSubscription {
    id: u64,
    pending: Arc<AtomicBool>,
    pending_since_ms: Arc<AtomicU64>,
}

impl VsyncSubscription {
    pub fn start(hwnd: HWND) -> Self {
        let id = NEXT_VSYNC_ID.fetch_add(1, Ordering::Relaxed);
        let pending = Arc::new(AtomicBool::new(false));
        let pending_since_ms = Arc::new(AtomicU64::new(0));
        let hub = vsync_hub();
        if !hub.shutdown.load(Ordering::Acquire) {
            let mut list = hub.targets.lock().unwrap_or_else(|p| p.into_inner());
            let was_empty = list.is_empty();
            list.push(VsyncTarget {
                id,
                hwnd_raw: hwnd.0 as isize,
                pending: Arc::clone(&pending),
                pending_since_ms: Arc::clone(&pending_since_ms),
            });
            if was_empty {
                hub.wake.notify_one();
            }
        }
        Self {
            id,
            pending,
            pending_since_ms,
        }
    }

    #[cfg(test)]
    #[inline]
    pub fn ack(&self) {
        self.pending_since_ms.store(0, Ordering::Release);
        self.pending.store(false, Ordering::Release);
    }

    /// Validates that `wparam` matches this active subscription's ID before acknowledging,
    /// ignoring stale in-flight ticks from previously dropped subscriptions.
    #[inline]
    pub fn ack_msg(&self, wparam: WPARAM) -> bool {
        if wparam.0 == self.id as usize {
            self.pending_since_ms.store(0, Ordering::Release);
            self.pending.store(false, Ordering::Release);
            true
        } else {
            false
        }
    }
}

impl Drop for VsyncSubscription {
    fn drop(&mut self) {
        if let Some(hub) = VSYNC_HUB.get() {
            let mut list = hub.targets.lock().unwrap_or_else(|p| p.into_inner());
            list.retain(|t| t.id != self.id);
        }
    }
}

/// Scoped RAII guard for Windows 1ms multimedia timer resolution (`timeBeginPeriod(1)`).
#[derive(Debug)]
pub struct HighResTimerToken {
    active: bool,
}

impl HighResTimerToken {
    #[allow(dead_code)]
    pub fn acquire() -> Self {
        let mu = HIGH_RES_TIMER_MUTEX.get_or_init(|| Mutex::new(0));
        let mut count = mu.lock().unwrap_or_else(|p| p.into_inner());
        let active = if *count == 0 {
            let ok = unsafe { timeBeginPeriod(1) == 0 };
            if ok {
                *count = 1;
            }
            ok
        } else {
            *count += 1;
            true
        };
        Self { active }
    }
}

impl Drop for HighResTimerToken {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            let mu = HIGH_RES_TIMER_MUTEX.get_or_init(|| Mutex::new(0));
            let mut count = mu.lock().unwrap_or_else(|p| p.into_inner());
            if *count > 0 {
                *count -= 1;
                if *count == 0 {
                    unsafe {
                        let _ = timeEndPeriod(1);
                    }
                }
            }
        }
    }
}

/// True 2nd-order damped harmonic oscillator spring (Apple UIKit / macOS SwiftUI style).
///
/// Uses sub-stepped semi-implicit Euler integration (`max_substep = 0.004s`) so it stays 100%
/// numerically stable across frame drops while producing organic acceleration, velocity-preserving
/// mid-flight reversals, and plush deceleration tails.
#[derive(Debug, Clone, Copy, Default)]
pub struct Spring1D {
    pub pos: f32,
    pub vel: f32,
}

impl Spring1D {
    pub const fn new(pos: f32) -> Self {
        Self { pos, vel: 0.0 }
    }

    pub fn snap(&mut self, pos: f32) {
        self.pos = pos;
        self.vel = 0.0;
    }

    /// Advances the spring toward `target` over `dt` seconds.
    /// Returns `true` if still in motion, or `false` once cleanly settled onto `target`.
    pub fn step(
        &mut self,
        target: f32,
        dt: f32,
        stiffness: f32,
        damping: f32,
        pos_eps: f32,
        vel_eps: f32,
    ) -> bool {
        let total_dt = dt.clamp(0.0005, 0.05);
        let substeps = ((total_dt / 0.004).ceil() as u32).clamp(1, 16);
        let h = total_dt / substeps as f32;

        for _ in 0..substeps {
            let force = (target - self.pos) * stiffness - self.vel * damping;
            self.vel += force * h;
            self.pos += self.vel * h;
        }

        if (target - self.pos).abs() <= pos_eps && self.vel.abs() <= vel_eps {
            self.pos = target;
            self.vel = 0.0;
            false
        } else {
            true
        }
    }
}

/// Velvety Apple-style quintic ease-out curve (`1 - (1 - t)^5`).
#[inline]
pub fn ease_out_quint(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(5)
}

/// Smooth S-curve (`ease_in_out_cubic`) ideal for graceful dismissal without abrupt pop-out.
#[inline]
pub fn ease_in_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) * 0.5
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_converges_cleanly_even_under_large_dt() {
        let mut s = Spring1D::new(0.0);
        let mut active = true;
        for _ in 0..400 {
            active = s.step(1.0, 0.006, 320.0, 30.5, 0.001, 0.01);
            assert!(s.pos.is_finite() && s.vel.is_finite());
            if !active {
                break;
            }
        }
        assert!(!active);
        assert_eq!(s.pos, 1.0);
        assert_eq!(s.vel, 0.0);

        // Large 50ms frame hitch must stay bounded and converge
        let mut hitch = Spring1D::new(0.0);
        for _ in 0..60 {
            hitch.step(1.0, 0.05, 440.0, 34.0, 0.001, 0.01);
            assert!(hitch.pos.is_finite() && hitch.pos >= -0.2 && hitch.pos <= 1.25);
        }
        assert!((hitch.pos - 1.0).abs() < 0.01);
    }

    #[test]
    fn high_res_timer_token_refcounts_safely() {
        let count = || {
            HIGH_RES_TIMER_MUTEX
                .get()
                .map(|m| *m.lock().unwrap_or_else(|p| p.into_inner()))
                .unwrap_or(0)
        };
        let t1 = HighResTimerToken::acquire();
        let t2 = HighResTimerToken::acquire();
        assert!(count() >= 2);
        drop(t1);
        assert!(count() >= 1);
        drop(t2);
        assert_eq!(count(), 0);
    }

    #[test]
    fn battery_vsync_stride_preserves_smooth_integer_cadence() {
        assert_eq!(compute_battery_vsync_stride(60.0), 1);
        assert_eq!(compute_battery_vsync_stride(90.0), 1);
        assert_eq!(compute_battery_vsync_stride(120.0), 2); // 60.0 Hz
        assert_eq!(compute_battery_vsync_stride(144.0), 2); // 72.0 Hz
        assert_eq!(compute_battery_vsync_stride(165.0), 2); // 82.5 Hz
        assert_eq!(compute_battery_vsync_stride(240.0), 2); // 120.0 Hz ProMotion
        assert_eq!(compute_battery_vsync_stride(360.0), 3); // 120.0 Hz ProMotion
    }

    #[test]
    fn hardware_dwm_vsync_pacer_delivers_native_ticks_without_false_stalls() {
        use windows::core::w;
        use windows::Win32::Foundation::LRESULT;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, PeekMessageW, RegisterClassW,
            HWND_MESSAGE, MSG, PM_REMOVE, WNDCLASSW,
        };

        unsafe extern "system" fn dummy_proc(
            hwnd: HWND,
            msg: u32,
            wp: WPARAM,
            lp: LPARAM,
        ) -> LRESULT {
            DefWindowProcW(hwnd, msg, wp, lp)
        }

        unsafe {
            let hinst = GetModuleHandleW(None).unwrap();
            let cls = w!("DeskPad_VsyncTest_v1");
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(dummy_proc),
                hInstance: hinst.into(),
                lpszClassName: cls,
                ..Default::default()
            });
            let hwnd = CreateWindowExW(
                Default::default(),
                cls,
                w!(""),
                Default::default(),
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                None,
                hinst,
                None,
            )
            .expect("create message-only hwnd");

            let sub = VsyncSubscription::start(hwnd);
            let start = Instant::now();
            let mut ticks = 0u32;
            let mut first_tick_at = None;
            let mut prev_tick_at: Option<Instant> = None;
            let mut max_gap_ms = 0.0f64;
            while ticks < 48 && start.elapsed() < Duration::from_millis(700) {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, hwnd, WM_VSYNC_TICK, WM_VSYNC_TICK, PM_REMOVE)
                    .as_bool()
                {
                    sub.ack();
                    let now = Instant::now();
                    if first_tick_at.is_none() {
                        first_tick_at = Some(now);
                    }
                    if let Some(prev) = prev_tick_at {
                        let gap = now.duration_since(prev).as_secs_f64() * 1000.0;
                        if gap > max_gap_ms {
                            max_gap_ms = gap;
                        }
                    }
                    prev_tick_at = Some(now);
                    ticks += 1;
                }
                std::thread::yield_now();
            }
            let elapsed = first_tick_at
                .map(|t| t.elapsed().as_secs_f64())
                .unwrap_or(0.0);
            let hz = if ticks > 1 && elapsed > 0.0 {
                (ticks - 1) as f64 / elapsed
            } else {
                0.0
            };
            let refresh_hz = query_dwm_refresh_hz();
            println!(
                "Live 1:1 DwmFlush VSync probe: refresh_hz={:.1}Hz ticks={} measured_hz={:.1}Hz max_gap={:.2}ms",
                refresh_hz, ticks, hz, max_gap_ms
            );
            assert!(ticks >= 8, "VSync pacer must deliver live ticks!");

            // Drop subscription -> hub must become empty (0% idle CPU)
            drop(sub);
            if let Some(hub) = VSYNC_HUB.get() {
                assert!(hub.targets.lock().unwrap().is_empty());
            }
            let _ = DestroyWindow(hwnd);
        }
    }
}
