use std::ffi::c_void;
use std::io::Read;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};

use windows::core::{implement, w, Error, GUID, HRESULT, Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    BOOL, CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, CloseHandle, E_NOINTERFACE, E_NOTIMPL,
    E_OUTOFMEMORY, E_POINTER, HANDLE, HMODULE, LPARAM, MAX_PATH, S_FALSE, S_OK, WPARAM,
};
use windows::Win32::System::Com::{
    CoTaskMemAlloc, CoTaskMemFree, IBindCtx, IClassFactory, IClassFactory_Impl,
};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcess,
    PROCESS_CREATE_PROCESS, PROCESS_INFORMATION, STARTUPINFOEXW, STARTUPINFOW,
    UpdateProcThreadAttribute,
};
use windows::Win32::UI::Shell::{
    ECF_DEFAULT, ECS_ENABLED, ECS_HIDDEN, FOLDERID_Desktop, FOLDERID_PublicDesktop,
    IEnumExplorerCommand, IExplorerCommand, IExplorerCommand_Impl, IShellItem, IShellItemArray,
    KF_FLAG_DEFAULT, SHCreateItemFromParsingName, SHGetKnownFolderPath, SIGDN_FILESYSPATH,
    ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, FindWindowW, GetShellWindow, GetWindowThreadProcessId, PostMessageW,
    SW_SHOWNORMAL, WM_APP,
};

/// Must match `Clsid` in `packaging/AppxManifest.xml`.
pub const CLSID_DESKPAD_COMMAND: GUID = GUID::from_u128(0x8B5F4C21_9A3E_4D17_B8C2_5E1F6A7D9031);

const IPC_WINDOW_CLASS: PCWSTR = w!("DeskPad_IPC_Window_v1");
const IPC_WINDOW_TITLE: PCWSTR = w!("DeskPad_IPC_Host");
const WM_DESKPAD_COLLECT: u32 = WM_APP + 3;
const WM_DESKPAD_RESTORE: u32 = WM_APP + 4;
const DLL_PROCESS_ATTACH: u32 = 1;

static MODULE_HANDLE: AtomicIsize = AtomicIsize::new(0);
static LIVE_OBJECTS: AtomicUsize = AtomicUsize::new(0);
static SERVER_LOCKS: AtomicUsize = AtomicUsize::new(0);

fn dec_saturating(counter: &AtomicUsize) {
    let mut cur = counter.load(Ordering::SeqCst);
    while cur > 0 {
        match counter.compare_exchange_weak(cur, cur - 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return,
            Err(next) => cur = next,
        }
    }
}

#[no_mangle]
pub unsafe extern "system" fn DllMain(
    hinst: HMODULE,
    reason: u32,
    _reserved: *mut c_void,
) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        MODULE_HANDLE.store(hinst.0 as isize, Ordering::SeqCst);
    }
    BOOL(1)
}

#[no_mangle]
pub unsafe extern "system" fn DllCanUnloadNow() -> HRESULT {
    if LIVE_OBJECTS.load(Ordering::SeqCst) == 0 && SERVER_LOCKS.load(Ordering::SeqCst) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}

#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    *ppv = std::ptr::null_mut();

    if rclsid.is_null() || riid.is_null() {
        return E_POINTER;
    }
    if *rclsid != CLSID_DESKPAD_COMMAND {
        return CLASS_E_CLASSNOTAVAILABLE;
    }

    LIVE_OBJECTS.fetch_add(1, Ordering::SeqCst);
    let factory: IClassFactory = DeskPadClassFactory.into();
    let hr = factory.query(riid, ppv);
    if hr.is_err() {
        return E_NOINTERFACE;
    }
    hr
}

#[implement(IClassFactory)]
struct DeskPadClassFactory;

impl Drop for DeskPadClassFactory {
    fn drop(&mut self) {
        dec_saturating(&LIVE_OBJECTS);
    }
}

impl IClassFactory_Impl for DeskPadClassFactory_Impl {
    fn CreateInstance(
        &self,
        punkouter: Option<&windows::core::IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut c_void,
    ) -> windows::core::Result<()> {
        if ppvobject.is_null() {
            return Err(Error::from(E_POINTER));
        }
        unsafe {
            *ppvobject = std::ptr::null_mut();
        }
        if punkouter.is_some() {
            return Err(Error::from(CLASS_E_NOAGGREGATION));
        }
        if riid.is_null() {
            return Err(Error::from(E_POINTER));
        }

        LIVE_OBJECTS.fetch_add(1, Ordering::SeqCst);
        let cmd: IExplorerCommand = DeskPadExplorerCommand.into();
        let hr = unsafe { cmd.query(riid, ppvobject) };
        if hr.is_ok() {
            Ok(())
        } else {
            Err(Error::from(E_NOINTERFACE))
        }
    }

    fn LockServer(&self, flock: BOOL) -> windows::core::Result<()> {
        if flock.as_bool() {
            SERVER_LOCKS.fetch_add(1, Ordering::SeqCst);
        } else {
            dec_saturating(&SERVER_LOCKS);
        }
        Ok(())
    }
}

#[implement(IExplorerCommand)]
struct DeskPadExplorerCommand;

impl Drop for DeskPadExplorerCommand {
    fn drop(&mut self) {
        dec_saturating(&LIVE_OBJECTS);
    }
}

impl IExplorerCommand_Impl for DeskPadExplorerCommand_Impl {
    fn GetTitle(&self, _psiitemarray: Option<&IShellItemArray>) -> windows::core::Result<PWSTR> {
        let title = match desktop_menu_action() {
            ShellAction::CollectAll => "收纳桌面应用到启动台",
            ShellAction::CollectNew => "收纳新增应用到启动台",
            ShellAction::RestoreAll => "还原桌面应用图标",
        };
        alloc_co_wstr(title)
    }

    fn GetIcon(&self, _psiitemarray: Option<&IShellItemArray>) -> windows::core::Result<PWSTR> {
        let Some(exe) = deskpad_exe_path() else {
            return Err(Error::from(E_NOTIMPL));
        };
        let icon_ref = format!("{},0", exe.display());
        alloc_co_wstr(&icon_ref)
    }

    fn GetToolTip(&self, _psiitemarray: Option<&IShellItemArray>) -> windows::core::Result<PWSTR> {
        let tip = match desktop_menu_action() {
            ShellAction::CollectAll | ShellAction::CollectNew => {
                "仅将桌面的应用快捷方式收进 DeskPad 启动台，文档与文件夹留在原生桌面"
            }
            ShellAction::RestoreAll => "将启动台收纳的应用快捷方式按原位置还原到桌面",
        };
        alloc_co_wstr(tip)
    }

    fn GetCanonicalName(&self) -> windows::core::Result<GUID> {
        Ok(CLSID_DESKPAD_COMMAND)
    }

    fn GetState(
        &self,
        psiitemarray: Option<&IShellItemArray>,
        _foktobeslow: BOOL,
    ) -> windows::core::Result<u32> {
        // Show ONLY on the Windows Desktop background; hide in normal File Explorer folders
        if is_desktop_context(psiitemarray) {
            Ok(ECS_ENABLED.0 as u32)
        } else {
            Ok(ECS_HIDDEN.0 as u32)
        }
    }

    fn Invoke(
        &self,
        _psiitemarray: Option<&IShellItemArray>,
        _pbc: Option<&IBindCtx>,
    ) -> windows::core::Result<()> {
        match desktop_menu_action() {
            ShellAction::CollectAll | ShellAction::CollectNew => {
                if !notify_daemon(WM_DESKPAD_COLLECT) {
                    launch_deskpad("--collect");
                }
            }
            ShellAction::RestoreAll => {
                if !notify_daemon(WM_DESKPAD_RESTORE) {
                    launch_deskpad("--restore");
                }
            }
        }
        Ok(())
    }

    fn GetFlags(&self) -> windows::core::Result<u32> {
        Ok(ECF_DEFAULT.0 as u32)
    }

    fn EnumSubCommands(&self) -> windows::core::Result<IEnumExplorerCommand> {
        Err(Error::from(E_NOTIMPL))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShellAction {
    CollectAll,
    CollectNew,
    RestoreAll,
}

fn desktop_menu_action() -> ShellAction {
    let (collected, restore_pending) = read_vault_flags();
    if !collected {
        return ShellAction::CollectAll;
    }
    if restore_pending {
        return ShellAction::RestoreAll;
    }
    if has_uncollected_desktop_apps() {
        ShellAction::CollectNew
    } else {
        ShellAction::RestoreAll
    }
}

fn parse_json_bool_flag(content: &str, key: &str) -> bool {
    let needle = format!("\"{key}\"");
    let mut search = content;
    while let Some(pos) = search.find(&needle) {
        let after_key = &search[pos + needle.len()..];
        let trimmed = after_key.trim_start();
        if let Some(after_colon) = trimmed.strip_prefix(':') {
            let val = after_colon.trim_start();
            if let Some(rest) = val.strip_prefix("true") {
                if rest.is_empty()
                    || rest.starts_with(|c: char| c.is_ascii_whitespace() || c == ',' || c == '}')
                {
                    return true;
                }
            }
        }
        search = after_key;
    }
    false
}

fn read_vault_flags() -> (bool, bool) {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    const MAX_VAULT_STATE_BYTES: u64 = 64 * 1024;
    let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") else {
        return (false, false);
    };
    let state_file = PathBuf::from(local_app_data)
        .join("DeskPad")
        .join("vault_state.json");
    let Ok(meta) = std::fs::symlink_metadata(&state_file) else {
        return (false, false);
    };
    if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        || !meta.is_file()
        || meta.len() > MAX_VAULT_STATE_BYTES
    {
        return (false, false);
    }
    if let Ok(content) = std::fs::read_to_string(state_file) {
        let collected = parse_json_bool_flag(&content, "collected");
        let restore_pending = parse_json_bool_flag(&content, "restore_pending");
        return (collected, restore_pending);
    }
    (false, false)
}

fn lnk_points_to_directory(lnk_path: &std::path::Path) -> bool {
    // Skip symlinks/reparse points, hidden/system files, and offline/cloud placeholder shortcuts
    // so Explorer's right-click context menu NEVER traverses reparse points or hydrates cloud files!
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x0000_0002;
    const FILE_ATTRIBUTE_SYSTEM: u32 = 0x0000_0004;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
    const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
    const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
    const SKIP_MASK: u32 = FILE_ATTRIBUTE_HIDDEN
        | FILE_ATTRIBUTE_SYSTEM
        | FILE_ATTRIBUTE_REPARSE_POINT
        | FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;

    let Ok(meta) = std::fs::symlink_metadata(lnk_path) else {
        return false;
    };
    if (meta.file_attributes() & SKIP_MASK) != 0 || !meta.is_file() {
        return false;
    }

    // Fast 76-byte Shell Link Header read (`FileAttributes` at offset 0x18: 0x10 = DIRECTORY).
    let Ok(mut file) = std::fs::File::open(lnk_path) else {
        return false;
    };
    let mut header = [0u8; 76];
    if file.read_exact(&mut header).is_err() {
        return false;
    }
    let header_size = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    if header_size != 0x4C {
        return false;
    }
    let file_attrs = u32::from_le_bytes([header[0x18], header[0x19], header[0x1A], header[0x1B]]);
    (file_attrs & 0x10) != 0
}

fn has_uncollected_desktop_apps() -> bool {
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x0000_0002;
    const FILE_ATTRIBUTE_SYSTEM: u32 = 0x0000_0004;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    const SKIP_MASK: u32 = FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM | FILE_ATTRIBUTE_REPARSE_POINT;
    for folder_id in [&FOLDERID_Desktop, &FOLDERID_PublicDesktop] {
        let Some(dir) = known_folder_string(folder_id) else {
            continue;
        };
        let Ok(rd) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.is_dir() || (meta.file_attributes() & SKIP_MASK) != 0 {
                continue;
            }
            let ext = p
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            match ext.as_str() {
                "lnk" => {
                    if !lnk_points_to_directory(&p) {
                        return true;
                    }
                }
                "url" | "appref-ms" | "exe" => return true,
                _ => {}
            }
        }
    }
    false
}

fn alloc_co_wstr(text: &str) -> windows::core::Result<PWSTR> {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len() * std::mem::size_of::<u16>();
    unsafe {
        let ptr = CoTaskMemAlloc(byte_len) as *mut u16;
        if ptr.is_null() {
            return Err(Error::from(E_OUTOFMEMORY));
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        Ok(PWSTR(ptr))
    }
}

fn deskpad_exe_path() -> Option<PathBuf> {
    let raw_hmod = MODULE_HANDLE.load(Ordering::SeqCst);
    if raw_hmod == 0 {
        return None;
    }
    let hmod = HMODULE(raw_hmod as *mut _);
    let mut buf = vec![0u16; MAX_PATH as usize * 2];
    let len = unsafe { GetModuleFileNameW(hmod, &mut buf) } as usize;
    if len > 0 && len < buf.len() {
        let dll_path = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
        if let Some(dir) = dll_path.parent() {
            let candidate = dir.join("deskpad.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn notify_daemon(msg: u32) -> bool {
    unsafe {
        if let Ok(hwnd) = FindWindowW(IPC_WINDOW_CLASS, IPC_WINDOW_TITLE) {
            if !hwnd.is_invalid() {
                let mut pid: u32 = 0;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if pid != 0 {
                    let _ = AllowSetForegroundWindow(pid);
                }
                return PostMessageW(hwnd, msg, WPARAM(0), LPARAM(0)).is_ok();
            }
        }
        false
    }
}

const PROC_THREAD_ATTRIBUTE_PARENT_PROCESS: usize = 0x0002_0000;
const PROC_THREAD_ATTRIBUTE_DESKTOP_APP_POLICY: usize = 0x0002_0012;
const PROCESS_CREATION_DESKTOP_APP_BREAKAWAY_ENABLE_PROCESS_TREE: u32 = 0x0000_0001;

/// Spawns `deskpad.exe` broken away from this MSIX COM surrogate's package identity
/// (re-parented under unpackaged `explorer.exe`), so DeskPad NEVER gets a blue UWP tile plate
/// or spawns a duplicate Taskbar icon separate from the user's pinned shortcut.
fn launch_deskpad(arg: &str) {
    let Some(exe) = deskpad_exe_path() else {
        return;
    };
    if launch_deskpad_unpackaged(&exe, arg) {
        return;
    }

    // Fallback to ShellExecuteW if extended process creation failed
    let exe_w: Vec<u16> = exe.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let arg_w: Vec<u16> = arg.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(exe_w.as_ptr()),
            PCWSTR(arg_w.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn launch_deskpad_unpackaged(exe: &std::path::Path, arg: &str) -> bool {
    let exe_w: Vec<u16> = exe.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let cmd = format!("\"{}\" {}", exe.display(), arg);
    let mut cmd_w: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();

    unsafe {
        let mut explorer_handle = HANDLE::default();
        let shell_hwnd = GetShellWindow();
        if !shell_hwnd.is_invalid() {
            let mut shell_pid: u32 = 0;
            GetWindowThreadProcessId(shell_hwnd, Some(&mut shell_pid));
            if shell_pid != 0 {
                if let Ok(h) = OpenProcess(PROCESS_CREATE_PROCESS, false, shell_pid) {
                    explorer_handle = h;
                }
            }
        }

        let attr_count: u32 = if !explorer_handle.is_invalid() { 2 } else { 1 };
        let mut list_size: usize = 0;
        let _ = InitializeProcThreadAttributeList(
            LPPROC_THREAD_ATTRIBUTE_LIST::default(),
            attr_count,
            0,
            &mut list_size,
        );
        if list_size == 0 {
            if !explorer_handle.is_invalid() {
                let _ = CloseHandle(explorer_handle);
            }
            return false;
        }

        let word_count = (list_size + std::mem::size_of::<usize>() - 1) / std::mem::size_of::<usize>();
        let mut list_buf = vec![0usize; word_count.max(1)];
        let attr_list = LPPROC_THREAD_ATTRIBUTE_LIST(list_buf.as_mut_ptr() as *mut c_void);
        if InitializeProcThreadAttributeList(attr_list, attr_count, 0, &mut list_size).is_err() {
            if !explorer_handle.is_invalid() {
                let _ = CloseHandle(explorer_handle);
            }
            return false;
        }

        let mut policy: u32 = PROCESS_CREATION_DESKTOP_APP_BREAKAWAY_ENABLE_PROCESS_TREE;
        let policy_ok = UpdateProcThreadAttribute(
            attr_list,
            0,
            PROC_THREAD_ATTRIBUTE_DESKTOP_APP_POLICY,
            Some(&mut policy as *mut u32 as *const c_void),
            std::mem::size_of::<u32>(),
            None,
            None,
        )
        .is_ok();

        let parent_ok = if !explorer_handle.is_invalid() {
            UpdateProcThreadAttribute(
                attr_list,
                0,
                PROC_THREAD_ATTRIBUTE_PARENT_PROCESS,
                Some(&mut explorer_handle as *mut HANDLE as *const c_void),
                std::mem::size_of::<HANDLE>(),
                None,
                None,
            )
            .is_ok()
        } else {
            true
        };

        if !policy_ok || !parent_ok {
            DeleteProcThreadAttributeList(attr_list);
            if !explorer_handle.is_invalid() {
                let _ = CloseHandle(explorer_handle);
            }
            return false;
        }

        let si = STARTUPINFOEXW {
            StartupInfo: STARTUPINFOW {
                cb: std::mem::size_of::<STARTUPINFOEXW>() as u32,
                ..Default::default()
            },
            lpAttributeList: attr_list,
        };
        let mut pi = PROCESS_INFORMATION::default();
        // Preserve provenance over the ENTIRE `STARTUPINFOEXW` struct (including `lpAttributeList`)!
        let ok = CreateProcessW(
            PCWSTR(exe_w.as_ptr()),
            PWSTR(cmd_w.as_mut_ptr()),
            None,
            None,
            false,
            EXTENDED_STARTUPINFO_PRESENT,
            None,
            PCWSTR::null(),
            std::ptr::addr_of!(si).cast::<STARTUPINFOW>(),
            &mut pi,
        )
        .is_ok();

        DeleteProcThreadAttributeList(attr_list);
        if !explorer_handle.is_invalid() {
            let _ = CloseHandle(explorer_handle);
        }
        if ok {
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
        }
        ok
    }
}

fn is_desktop_context(psiitemarray: Option<&IShellItemArray>) -> bool {
    unsafe {
        let Some(array) = psiitemarray else {
            // Windows 11 Explorer often calls GetState(None) on Desktop background or menu pre-check.
            return true;
        };
        let Ok(count) = array.GetCount() else {
            return true;
        };
        if count == 0 {
            return true;
        }
        let Ok(item) = array.GetItemAt(0) else {
            return true;
        };

        // Virtual Shell Desktop namespace root has no parent item
        if item.GetParent().is_err() {
            return true;
        }

        // If the shell item resolves to a real filesystem directory, hide ONLY when it is
        // a regular non-Desktop folder (e.g., D:\Downloads). Keep visible on Desktop!
        if let Ok(pwstr) = item.GetDisplayName(SIGDN_FILESYSPATH) {
            let clicked = pwstr.to_string().ok();
            CoTaskMemFree(Some(pwstr.0 as *const _));
            if let Some(clicked_path) = clicked {
                let norm = normalize_path(&clicked_path);
                if norm.is_empty() {
                    return true;
                }
                for folder_id in [&FOLDERID_Desktop, &FOLDERID_PublicDesktop] {
                    if let Some(known) = known_folder_string(folder_id) {
                        if norm == normalize_path(&known) {
                            return true;
                        }
                    }
                }
                return false;
            }
            return true;
        }

        // Fallback comparison against known Desktop IShellItem (virtual shell folders without fs path)
        if let Some(desktop_str) = known_folder_string(&FOLDERID_Desktop) {
            let wide: Vec<u16> = desktop_str
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            if let Ok(desktop_item) = SHCreateItemFromParsingName::<_, _, IShellItem>(
                PCWSTR(wide.as_ptr()),
                None,
            ) {
                if let Ok(order) = item.Compare(&desktop_item, 0) {
                    return order == 0;
                }
            }
        }
        true
    }
}

fn known_folder_string(folder_id: &GUID) -> Option<String> {
    unsafe {
        let pwstr = SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, None).ok()?;
        let s = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const _));
        s
    }
}

fn normalize_path(s: &str) -> String {
    s.trim_end_matches(['\\', '/']).to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};

    #[test]
    fn com_factory_creates_explorer_command() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let mut factory_ptr: *mut c_void = std::ptr::null_mut();
            let hr = DllGetClassObject(&CLSID_DESKPAD_COMMAND, &IClassFactory::IID, &mut factory_ptr);
            assert!(hr.is_ok(), "DllGetClassObject failed: {hr:?}");
            assert!(!factory_ptr.is_null());

            let factory = IClassFactory::from_raw(factory_ptr);
            let cmd: IExplorerCommand = factory
                .CreateInstance(None)
                .expect("CreateInstance failed");
            let title_pwstr = cmd.GetTitle(None).expect("GetTitle failed");
            let title = title_pwstr.to_string().expect("UTF-16 title");
            CoTaskMemFree(Some(title_pwstr.0 as *const _));
            assert!(
                title == "收纳桌面应用到启动台"
                    || title == "收纳新增应用到启动台"
                    || title == "还原桌面应用图标",
                "Unexpected menu title: {title}"
            );

            // In standalone test exe `DllMain` does not run and `deskpad.exe` is not beside the DLL,
            // so `GetIcon` must fail safely with `E_NOTIMPL` (never falling back to relative `"deskpad.exe"`).
            match cmd.GetIcon(None) {
                Ok(icon_pwstr) => {
                    let icon = icon_pwstr.to_string().expect("UTF-16 icon");
                    CoTaskMemFree(Some(icon_pwstr.0 as *const _));
                    assert!(
                        icon.ends_with("deskpad.exe,0") && std::path::Path::new(icon.trim_end_matches(",0")).is_absolute(),
                        "Unexpected icon ref: {icon}"
                    );
                }
                Err(e) => {
                    assert_eq!(e.code(), E_NOTIMPL, "Unexpected GetIcon error: {e:?}");
                }
            }

            let guid = cmd.GetCanonicalName().expect("GetCanonicalName failed");
            assert_eq!(guid, CLSID_DESKPAD_COMMAND);

            let state = cmd.GetState(None, BOOL(1)).expect("GetState failed");
            assert_eq!(state, ECS_ENABLED.0 as u32, "Expected ECS_ENABLED for desktop context");

            drop(cmd);
            drop(factory);
            assert_eq!(DllCanUnloadNow(), S_OK);
            CoUninitialize();
        }
    }

    #[test]
    fn parses_vault_flags_with_arbitrary_whitespace_and_exact_key_boundaries() {
        assert!(parse_json_bool_flag(r#"{"collected":true}"#, "collected"));
        assert!(parse_json_bool_flag(
            r#"{ "collected" :  true , "restore_pending"  :   true }"#,
            "restore_pending"
        ));
        assert!(!parse_json_bool_flag(
            r#"{"collected":false,"not_collected":true}"#,
            "collected"
        ));
        assert!(!parse_json_bool_flag(
            r#"{"restore_pending":true_value}"#,
            "restore_pending"
        ));
    }
}
