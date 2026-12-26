//! Zero-polling, on-demand IPC client for voidtools Everything (`EVERYTHING_TASKBAR_NOTIFICATION`).
//! - Zero background threads, zero disk indexing, 0% overhead when Everything is not running.
//! - Uses the official `EVERYTHING_IPC_COPYDATAQUERYW` (`dwData = 2`) protocol so it works seamlessly
//!   across Everything 1.3, 1.4, and 1.5 without requiring any external DLL.

use std::ffi::c_void;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    FindWindowW, GetWindowLongPtrW, GWLP_USERDATA, HWND_MESSAGE, MSG, MSGFLT_ALLOW,
    PeekMessageW, PM_REMOVE, RegisterClassW, SMTO_ABORTIFHUNG, SendMessageTimeoutW,
    SetWindowLongPtrW, TranslateMessage, WM_COPYDATA, WNDCLASSW,
};

const EVERYTHING_IPC_WNDCLASS: PCWSTR = w!("EVERYTHING_TASKBAR_NOTIFICATION");
const REPLY_WND_CLASS: PCWSTR = w!("DeskPad_Everything_Reply_v1");

const EVERYTHING_IPC_COPYDATAQUERYW: usize = 2;
const EVERYTHING_IPC_FOLDER: u32 = 0x0000_0001;
const REPLY_ID: u32 = 0x4450_4556; // "DPEV"

#[derive(Debug, Clone)]
pub struct EverythingHit {
    pub name: String,
    pub path: PathBuf,
    pub parent: String,
    pub is_folder: bool,
}

#[repr(C)]
struct EverythingIpcQueryWHeader {
    reply_hwnd: u32,
    reply_copydata_message: u32,
    search_flags: u32,
    offset: u32,
    max_results: u32,
}

#[repr(C)]
struct EverythingIpcListWHeader {
    totfolders: u32,
    totfiles: u32,
    totitems: u32,
    numfolders: u32,
    numfiles: u32,
    numitems: u32,
    offset: u32,
}

#[repr(C)]
struct EverythingIpcItemW {
    flags: u32,
    filename_offset: u32,
    path_offset: u32,
}

struct ReplyState {
    done: bool,
    hits: Vec<EverythingHit>,
}

/// Checks quickly whether voidtools Everything IPC window is currently running.
pub fn is_everything_running() -> bool {
    unsafe {
        FindWindowW(EVERYTHING_IPC_WNDCLASS, PCWSTR::null())
            .map(|h| !h.is_invalid())
            .unwrap_or(false)
    }
}

/// Executes a single on-demand Everything IPC query (meant to be called on a short-lived worker thread).
/// Returns at most `max_results` items, timing out safely within `timeout_ms` if Everything is busy.
pub fn query_files(query: &str, max_results: u32, timeout_ms: u64) -> Vec<EverythingHit> {
    let q = query.trim();
    if q.is_empty() || max_results == 0 {
        return Vec::new();
    }
    unsafe {
        let Ok(ev_hwnd) = FindWindowW(EVERYTHING_IPC_WNDCLASS, PCWSTR::null()) else {
            return Vec::new();
        };
        if ev_hwnd.is_invalid() {
            return Vec::new();
        }
        let Ok(hinst) = GetModuleHandleW(None) else {
            return Vec::new();
        };
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(reply_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: REPLY_WND_CLASS,
            ..Default::default()
        });

        let Ok(reply_hwnd) = CreateWindowExW(
            Default::default(),
            REPLY_WND_CLASS,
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
        ) else {
            return Vec::new();
        };

        // Allow replies even when DeskPad runs elevated and Everything runs at Medium IL!
        let _ = ChangeWindowMessageFilterEx(reply_hwnd, WM_COPYDATA, MSGFLT_ALLOW, None);

        let mut state = Box::new(ReplyState {
            done: false,
            hits: Vec::new(),
        });
        SetWindowLongPtrW(reply_hwnd, GWLP_USERDATA, &mut *state as *mut ReplyState as isize);

        // Build contiguous `EVERYTHING_IPC_QUERYW` byte buffer
        let wide_q: Vec<u16> = q.encode_utf16().chain(std::iter::once(0)).collect();
        let hdr = EverythingIpcQueryWHeader {
            reply_hwnd: reply_hwnd.0 as usize as u32,
            reply_copydata_message: REPLY_ID,
            search_flags: 0,
            offset: 0,
            max_results,
        };
        let hdr_bytes = std::slice::from_raw_parts(
            &hdr as *const EverythingIpcQueryWHeader as *const u8,
            std::mem::size_of::<EverythingIpcQueryWHeader>(),
        );
        let str_bytes = std::slice::from_raw_parts(
            wide_q.as_ptr() as *const u8,
            wide_q.len() * std::mem::size_of::<u16>(),
        );
        let mut payload = Vec::with_capacity(hdr_bytes.len() + str_bytes.len());
        payload.extend_from_slice(hdr_bytes);
        payload.extend_from_slice(str_bytes);

        let cds = COPYDATASTRUCT {
            dwData: EVERYTHING_IPC_COPYDATAQUERYW,
            cbData: payload.len() as u32,
            lpData: payload.as_mut_ptr() as *mut c_void,
        };

        let mut send_res = 0usize;
        let sent = SendMessageTimeoutW(
            ev_hwnd,
            WM_COPYDATA,
            WPARAM(reply_hwnd.0 as usize),
            LPARAM(&cds as *const COPYDATASTRUCT as isize),
            SMTO_ABORTIFHUNG,
            timeout_ms.min(500) as u32,
            Some(&mut send_res),
        );

        if sent.0 != 0 {
            let deadline = Instant::now() + Duration::from_millis(timeout_ms);
            let mut msg = MSG::default();
            while !state.done && Instant::now() < deadline {
                let mut pumped = false;
                while PeekMessageW(&mut msg, reply_hwnd, 0, 0, PM_REMOVE).as_bool() {
                    pumped = true;
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                    if state.done {
                        break;
                    }
                }
                if !state.done && !pumped {
                    std::thread::sleep(Duration::from_millis(4));
                }
            }
        }

        SetWindowLongPtrW(reply_hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(reply_hwnd);
        state.hits
    }
}

unsafe extern "system" fn reply_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_COPYDATA && lparam.0 != 0 {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ReplyState;
        if !ptr.is_null() {
            let state = &mut *ptr;
            let cds = &*(lparam.0 as *const COPYDATASTRUCT);
            if cds.dwData == REPLY_ID as usize && !cds.lpData.is_null() && cds.cbData > 0 {
                let bytes = std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize);
                state.hits = parse_everything_list_w(bytes);
                state.done = true;
                return LRESULT(1);
            }
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn parse_everything_list_w(buf: &[u8]) -> Vec<EverythingHit> {
    let hdr_sz = std::mem::size_of::<EverythingIpcListWHeader>();
    let item_sz = std::mem::size_of::<EverythingIpcItemW>();
    if buf.len() < hdr_sz {
        return Vec::new();
    }
    let hdr = unsafe { std::ptr::read_unaligned(buf.as_ptr() as *const EverythingIpcListWHeader) };
    let count = (hdr.numitems as usize).min(32);
    let mut hits = Vec::with_capacity(count);
    for i in 0..count {
        let off = hdr_sz + i * item_sz;
        if off + item_sz > buf.len() {
            break;
        }
        let item = unsafe {
            std::ptr::read_unaligned(buf.as_ptr().add(off) as *const EverythingIpcItemW)
        };
        let Some(name) = read_utf16_z(buf, item.filename_offset as usize) else {
            continue;
        };
        let parent = read_utf16_z(buf, item.path_offset as usize).unwrap_or_default();
        let full_path = if parent.is_empty() {
            PathBuf::from(&name)
        } else {
            PathBuf::from(&parent).join(&name)
        };
        hits.push(EverythingHit {
            name,
            path: full_path,
            parent,
            is_folder: (item.flags & EVERYTHING_IPC_FOLDER) != 0,
        });
    }
    hits
}

fn read_utf16_z(buf: &[u8], byte_offset: usize) -> Option<String> {
    if byte_offset >= buf.len() {
        return None;
    }
    let mut units = Vec::new();
    let mut pos = byte_offset;
    while pos + 1 < buf.len() {
        let u = u16::from_le_bytes([buf[pos], buf[pos + 1]]);
        if u == 0 {
            break;
        }
        units.push(u);
        pos += 2;
        if units.len() > 2048 {
            break;
        }
    }
    Some(String::from_utf16_lossy(&units))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_everything_ipc_returns_results_when_running() {
        if !is_everything_running() {
            println!("Everything not running; skipping live IPC check.");
            return;
        }
        let t0 = Instant::now();
        let hits = query_files("deskpad", 6, 350);
        println!(
            "Everything IPC returned {} hits in {:.1}ms: {:?}",
            hits.len(),
            t0.elapsed().as_secs_f64() * 1000.0,
            hits.iter().map(|h| h.path.display().to_string()).collect::<Vec<_>>()
        );
        assert!(!hits.is_empty(), "Expected live Everything IPC to return at least 1 hit for 'deskpad'");
    }
}
