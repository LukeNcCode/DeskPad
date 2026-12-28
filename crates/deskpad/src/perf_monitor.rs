use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::core::w;
use windows::Win32::Foundation::{FILETIME, HWND, LPARAM, WPARAM};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// Posted to `dock_hwnd` whenever the background CPU / Memory / GPU usage snapshot updates.
pub const WM_PERF_UPDATED: u32 = WM_APP + 58;

const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
const PDH_MORE_DATA: u32 = 0x8000_07D2;
const PDH_CSTATUS_VALID_DATA: u32 = 0x0000_0000;
const PDH_CSTATUS_NEW_DATA: u32 = 0x0000_0001;

type PdhHQuery = *mut c_void;
type PdhHCounter = *mut c_void;

#[repr(C)]
struct PdhFmtCounterValue {
    c_status: u32,
    double_value: f64,
}

#[repr(C)]
struct PdhFmtCounterValueItemW {
    sz_name: *const u16,
    fmt_value: PdhFmtCounterValue,
}

#[link(name = "pdh")]
extern "system" {
    fn PdhOpenQueryW(
        sz_data_source: *const u16,
        dw_user_data: usize,
        ph_query: *mut PdhHQuery,
    ) -> u32;
    fn PdhAddEnglishCounterW(
        h_query: PdhHQuery,
        sz_full_counter_path: *const u16,
        dw_user_data: usize,
        ph_counter: *mut PdhHCounter,
    ) -> u32;
    fn PdhCollectQueryData(h_query: PdhHQuery) -> u32;
    fn PdhGetFormattedCounterArrayW(
        h_counter: PdhHCounter,
        dw_format: u32,
        lpdw_buffer_size: *mut u32,
        lpdw_item_count: *mut u32,
        item_buffer: *mut PdhFmtCounterValueItemW,
    ) -> u32;
    fn PdhCloseQuery(h_query: PdhHQuery) -> u32;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PerfSnapshot {
    pub ready: bool,
    pub cpu_percent: u8,
    pub mem_percent: u8,
    pub gpu_percent: Option<u8>,
}

struct PdhGpuHandle {
    query: PdhHQuery,
    counter: PdhHCounter,
}

// PDH handles are exclusively accessed under the `PerfSampler` Mutex.
unsafe impl Send for PdhGpuHandle {}

impl Drop for PdhGpuHandle {
    fn drop(&mut self) {
        unsafe {
            if !self.query.is_null() {
                let _ = PdhCloseQuery(self.query);
                self.query = std::ptr::null_mut();
                self.counter = std::ptr::null_mut();
            }
        }
    }
}

impl PdhGpuHandle {
    fn open() -> Option<Self> {
        unsafe {
            let mut query: PdhHQuery = std::ptr::null_mut();
            if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0 || query.is_null() {
                return None;
            }
            let mut counter: PdhHCounter = std::ptr::null_mut();
            let path = w!(r"\GPU Engine(*)\Utilization Percentage");
            if PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) != 0
                || counter.is_null()
            {
                let _ = PdhCloseQuery(query);
                return None;
            }
            Some(Self { query, counter })
        }
    }

    fn collect(&self) -> bool {
        unsafe { PdhCollectQueryData(self.query) == 0 }
    }

    fn read_gpu_percent(&self) -> Option<u8> {
        unsafe {
            let mut buf_size: u32 = 0;
            let mut item_count: u32 = 0;
            let status = PdhGetFormattedCounterArrayW(
                self.counter,
                PDH_FMT_DOUBLE,
                &mut buf_size,
                &mut item_count,
                std::ptr::null_mut(),
            );
            if status != PDH_MORE_DATA || buf_size == 0 {
                return None;
            }

            // 8-byte aligned backing storage matching `PdhFmtCounterValueItemW`.
            let mut storage = vec![0u64; (buf_size as usize).div_ceil(8) + 8];
            let mut cap_bytes = u32::try_from(storage.len().checked_mul(8)?).ok()?;
            let mut status2 = PdhGetFormattedCounterArrayW(
                self.counter,
                PDH_FMT_DOUBLE,
                &mut cap_bytes,
                &mut item_count,
                storage.as_mut_ptr() as *mut PdhFmtCounterValueItemW,
            );
            if status2 == PDH_MORE_DATA && cap_bytes > 0 {
                storage.resize((cap_bytes as usize).div_ceil(8) + 16, 0);
                cap_bytes = u32::try_from(storage.len().checked_mul(8)?).ok()?;
                status2 = PdhGetFormattedCounterArrayW(
                    self.counter,
                    PDH_FMT_DOUBLE,
                    &mut cap_bytes,
                    &mut item_count,
                    storage.as_mut_ptr() as *mut PdhFmtCounterValueItemW,
                );
            }
            if status2 != 0 || item_count == 0 {
                return None;
            }

            let count_usize = item_count as usize;
            let needed_bytes = count_usize.checked_mul(std::mem::size_of::<PdhFmtCounterValueItemW>())?;
            let storage_bytes = storage.len().checked_mul(8)?;
            if needed_bytes > storage_bytes {
                return None;
            }
            let buf_start = storage.as_ptr() as usize;
            let buf_end = buf_start.checked_add(storage_bytes)?;
            let items = std::slice::from_raw_parts(
                storage.as_ptr() as *const PdhFmtCounterValueItemW,
                count_usize,
            );
            let mut samples = Vec::with_capacity(items.len());
            for item in items {
                let st = item.fmt_value.c_status;
                if (st == PDH_CSTATUS_VALID_DATA || st == PDH_CSTATUS_NEW_DATA)
                    && item.fmt_value.double_value.is_finite()
                {
                    if let Some(name) = wide_ptr_to_string(item.sz_name, buf_start, buf_end) {
                        samples.push((name, item.fmt_value.double_value));
                    }
                }
            }
            aggregate_gpu_engine_samples(&samples)
        }
    }
}

#[derive(Default)]
struct PerfSampler {
    prev_cpu: Option<(u64, u64, u64)>,
    pdh_gpu: Option<PdhGpuHandle>,
    pdh_init_attempted: bool,
    pdh_seeded: bool,
    generation: u64,
}

impl PerfSampler {
    fn reset(&mut self) {
        self.prev_cpu = None;
        self.pdh_gpu = None;
        self.pdh_init_attempted = false;
        self.pdh_seeded = false;
    }

    /// Prepares CPU & PDH baselines and returns `true` if the caller should sleep 180ms OUTSIDE
    /// the mutex before calling `finish_sample()`.
    fn begin_sample(&mut self, gen: u64) -> bool {
        self.generation = gen;
        let mut need_seed_wait = false;
        if self.prev_cpu.is_none() {
            self.prev_cpu = read_system_cpu_times();
            need_seed_wait = true;
        }
        if !self.pdh_init_attempted {
            self.pdh_init_attempted = true;
            self.pdh_gpu = PdhGpuHandle::open();
            if let Some(ref gpu) = self.pdh_gpu {
                if gpu.collect() {
                    self.pdh_seeded = true;
                    need_seed_wait = true;
                }
            }
        }
        need_seed_wait
    }

    #[cfg(test)]
    fn sample_now(&mut self) -> PerfSnapshot {
        if self.begin_sample(1) {
            std::thread::sleep(std::time::Duration::from_millis(180));
        }
        self.finish_sample()
    }

    fn finish_sample(&mut self) -> PerfSnapshot {
        let cpu_percent = if let (Some(prev), Some(curr)) = (self.prev_cpu, read_system_cpu_times())
        {
            self.prev_cpu = Some(curr);
            compute_cpu_percent(prev, curr)
        } else {
            0
        };

        let mem_percent = read_memory_load_percent();

        let gpu_percent = if let Some(ref gpu) = self.pdh_gpu {
            if gpu.collect() {
                if self.pdh_seeded {
                    gpu.read_gpu_percent()
                } else {
                    self.pdh_seeded = true;
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        PerfSnapshot {
            ready: true,
            cpu_percent,
            mem_percent,
            gpu_percent,
        }
    }
}

static SNAPSHOT: OnceLock<Mutex<PerfSnapshot>> = OnceLock::new();
static SAMPLER: OnceLock<Mutex<PerfSampler>> = OnceLock::new();
static IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn snapshot_store() -> &'static Mutex<PerfSnapshot> {
    SNAPSHOT.get_or_init(|| Mutex::new(PerfSnapshot::default()))
}

fn sampler_store() -> &'static Mutex<PerfSampler> {
    SAMPLER.get_or_init(|| Mutex::new(PerfSampler::default()))
}

pub fn get_cached_snapshot() -> PerfSnapshot {
    snapshot_store()
        .lock()
        .map(|g| *g)
        .unwrap_or_default()
}

/// Releases the persistent PDH GPU query handle asynchronously without ever blocking the UI
/// thread, and bumps `GENERATION` so in-flight workers cannot re-open or leak PDH handles!
pub fn shutdown() {
    let shutdown_gen = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    if let Ok(mut g) = snapshot_store().lock() {
        *g = PerfSnapshot::default();
    }
    if let Ok(mut s) = sampler_store().try_lock() {
        if s.generation < shutdown_gen {
            s.reset();
        }
    } else {
        std::thread::spawn(move || {
            if let Ok(mut s) = sampler_store().lock() {
                if s.generation < shutdown_gen {
                    s.reset();
                }
            }
        });
    }
}

/// Triggers an asynchronous, non-blocking CPU / Memory / GPU measurement on a worker thread.
/// Posts `WM_PERF_UPDATED` to `notify_hwnd` only when any displayed percentage changed.
pub fn request_async_refresh(notify_hwnd: HWND) {
    if IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let gen = GENERATION.load(Ordering::SeqCst);
    let raw_hwnd = notify_hwnd.0 as isize;
    std::thread::spawn(move || {
        struct ResetFlag;
        impl Drop for ResetFlag {
            fn drop(&mut self) {
                IN_FLIGHT.store(false, Ordering::Release);
            }
        }
        let _flag = ResetFlag;

        if GENERATION.load(Ordering::SeqCst) != gen {
            return;
        }
        let need_wait = sampler_store()
            .lock()
            .map(|mut s| {
                if GENERATION.load(Ordering::SeqCst) != gen {
                    if s.generation <= gen {
                        s.reset();
                    }
                    false
                } else {
                    s.begin_sample(gen)
                }
            })
            .unwrap_or(false);

        if need_wait {
            std::thread::sleep(std::time::Duration::from_millis(180));
        }

        if GENERATION.load(Ordering::SeqCst) != gen {
            if let Ok(mut s) = sampler_store().lock() {
                if s.generation <= gen {
                    s.reset();
                }
            }
            return;
        }

        let next = sampler_store()
            .lock()
            .map(|mut s| {
                if GENERATION.load(Ordering::SeqCst) != gen {
                    if s.generation <= gen {
                        s.reset();
                    }
                    PerfSnapshot::default()
                } else {
                    s.finish_sample()
                }
            })
            .unwrap_or_default();

        if GENERATION.load(Ordering::SeqCst) != gen {
            return;
        }

        let changed = snapshot_store()
            .lock()
            .map(|mut g| {
                let diff = *g != next;
                *g = next;
                diff
            })
            .unwrap_or(false);

        if changed && raw_hwnd != 0 {
            unsafe {
                let _ = PostMessageW(
                    HWND(raw_hwnd as *mut _),
                    WM_PERF_UPDATED,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    });
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn read_system_cpu_times() -> Option<(u64, u64, u64)> {
    unsafe {
        let mut idle = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).ok()?;
        Some((
            filetime_to_u64(idle),
            filetime_to_u64(kernel),
            filetime_to_u64(user),
        ))
    }
}

fn compute_cpu_percent(prev: (u64, u64, u64), curr: (u64, u64, u64)) -> u8 {
    let d_idle = curr.0.saturating_sub(prev.0);
    let d_kernel = curr.1.saturating_sub(prev.1);
    let d_user = curr.2.saturating_sub(prev.2);
    // Windows `lpKernelTime` already includes `lpIdleTime`.
    let d_total = d_kernel.saturating_add(d_user);
    if d_total == 0 {
        return 0;
    }
    let d_busy = d_total.saturating_sub(d_idle);
    ((d_busy as f64 * 100.0) / d_total as f64)
        .round()
        .clamp(0.0, 100.0) as u8
}

fn read_memory_load_percent() -> u8 {
    unsafe {
        let mut mem = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        if GlobalMemoryStatusEx(&mut mem).is_ok() {
            mem.dwMemoryLoad.min(100) as u8
        } else {
            0
        }
    }
}

unsafe fn wide_ptr_to_string(ptr: *const u16, buf_start: usize, buf_end: usize) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let addr = ptr as usize;
    if addr < buf_start || addr >= buf_end || (addr % std::mem::align_of::<u16>()) != 0 {
        return None;
    }
    let max_u16 = ((buf_end - addr) / std::mem::size_of::<u16>()).min(512);
    if max_u16 == 0 {
        return None;
    }
    let mut len = 0usize;
    while len < max_u16 && *ptr.add(len) != 0 {
        len += 1;
    }
    if len == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len)))
}

/// Aggregates Windows 10/11 `\GPU Engine(*)\Utilization Percentage` instances identically to
/// Windows Task Manager:
/// 1. Strips the leading `pid_<N>_` prefix so all processes sharing one physical GPU engine
///    (`luid_..._phys_..._eng_..._engtype_...`) are summed together (clamped to 100%).
/// 2. Takes the maximum across all engines and adapters (so hybrid iGPU + dGPU laptops report
///    the active GPU's peak engine load accurately!).
pub fn aggregate_gpu_engine_samples(samples: &[(String, f64)]) -> Option<u8> {
    if samples.is_empty() {
        return None;
    }
    let mut engine_totals: HashMap<&str, f64> = HashMap::new();
    for (name, val) in samples {
        let key = if let Some(idx) = name.find("luid_") {
            &name[idx..]
        } else {
            name.as_str()
        };
        let v = val.clamp(0.0, 100.0);
        *engine_totals.entry(key).or_insert(0.0) += v;
    }
    let peak = engine_totals
        .values()
        .copied()
        .fold(0.0f64, |acc, v| acc.max(v.min(100.0)));
    Some(peak.round().clamp(0.0, 100.0) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdh_ffi_structs_match_win64_abi_sizes() {
        assert_eq!(std::mem::size_of::<PdhFmtCounterValue>(), 16);
        assert_eq!(std::mem::size_of::<PdhFmtCounterValueItemW>(), 24);
    }

    #[test]
    fn computes_cpu_percent_and_aggregates_gpu_engines_like_task_manager() {
        // CPU: total delta = 1000 + 200 = 1200, idle delta = 900 -> busy = 300 -> 25%
        assert_eq!(
            compute_cpu_percent((1000, 2000, 500), (1900, 3000, 700)),
            25
        );
        assert_eq!(compute_cpu_percent((500, 500, 0), (500, 500, 0)), 0);

        // GPU: two PIDs sharing 3D engine (18.4 + 24.6 = 43.0%), another engine Copy (12.0%) -> max = 43%
        let samples = vec![
            (
                "pid_100_luid_0x00000000_0x00010D28_phys_0_eng_0_engtype_3D".to_string(),
                18.4,
            ),
            (
                "pid_200_luid_0x00000000_0x00010D28_phys_0_eng_0_engtype_3D".to_string(),
                24.6,
            ),
            (
                "pid_300_luid_0x00000000_0x00010D28_phys_0_eng_1_engtype_Copy".to_string(),
                12.0,
            ),
            (
                "pid_400_luid_0x00000000_0x00011222_phys_0_eng_0_engtype_3D".to_string(),
                5.2,
            ),
        ];
        assert_eq!(aggregate_gpu_engine_samples(&samples), Some(43));
        assert_eq!(aggregate_gpu_engine_samples(&[]), None);
    }

    #[test]
    fn probes_live_cpu_memory_and_gpu_percentages() {
        let mut sampler = PerfSampler::default();
        let snap = sampler.sample_now();
        println!(
            "Live PerfMonitor probe: ready={} CPU={}% MEM={}% GPU={:?}%",
            snap.ready, snap.cpu_percent, snap.mem_percent, snap.gpu_percent
        );
        assert!(snap.ready);
        assert!(snap.cpu_percent <= 100);
        assert!(snap.mem_percent > 0 && snap.mem_percent <= 100);
        if let Some(g) = snap.gpu_percent {
            assert!(g <= 100);
        }
    }

    #[test]
    fn wide_ptr_to_string_enforces_buffer_bounds_and_alignment() {
        let buf: [u16; 6] = [b'g' as u16, b'p' as u16, b'u' as u16, 0, b'x' as u16, b'y' as u16];
        let start = buf.as_ptr() as usize;
        let end = start + std::mem::size_of_val(&buf);
        unsafe {
            assert_eq!(
                wide_ptr_to_string(buf.as_ptr(), start, end).as_deref(),
                Some("gpu")
            );
            // Unterminated slice truncated cleanly at `buf_end`
            assert_eq!(
                wide_ptr_to_string(buf.as_ptr().add(4), start, end).as_deref(),
                Some("xy")
            );
            // Pointer outside buffer or misaligned must be rejected safely
            assert_eq!(wide_ptr_to_string(buf.as_ptr(), start + 2, end), None);
            assert_eq!(
                wide_ptr_to_string((start + 1) as *const u16, start, end),
                None
            );
        }
    }
}
