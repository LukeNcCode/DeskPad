#define MyAppName "DeskPad 启动台"
#define MyAppShortName "DeskPad"
#define MyAppVersion "4.12.1"
#define MyAppPublisher "DeskPad"
#define MyAppExeName "deskpad.exe"

[Setup]
AppId={{6D3C9A14-4F7B-4E21-9A56-3B2F8C1E4D90}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\{#MyAppShortName}
UsePreviousAppDir=yes
AppendDefaultDirName=yes
DefaultGroupName={#MyAppName}
DisableWelcomePage=yes
DisableDirPage=no
DisableProgramGroupPage=yes
DisableReadyPage=no
AllowNoIcons=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=DeskPad-Setup-{#MyAppVersion}
SetupIconFile=..\assets\deskpad.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
WizardSizePercent=115,105
CloseApplications=force
RestartApplications=no
MinVersion=10.0.22000

[Languages]
Name: "chinesesimplified"; MessagesFile: "compiler:Default.isl"

[Messages]
SetupAppTitle=DeskPad 启动台 安装程序
SetupWindowTitle=安装 — DeskPad 启动台
ButtonBack=< 上一步
ButtonNext=下一步 >
ButtonInstall=立即安装
ButtonCancel=取消
ButtonFinish=完成
ButtonBrowse=浏览(&R)...
ButtonYes=是(&Y)
ButtonNo=否(&N)
ButtonOK=确定
WizardSelectDir=选择安装位置
SelectDirDesc=您想将 DeskPad 启动台 安装到哪里？
SelectDirLabel3=安装程序将把 DeskPad 启动台 安装到以下文件夹中。
SelectDirBrowseLabel=若要继续，请点击「下一步」。如需自定义安装目录，请点击「浏览」。
DiskSpaceMBLabel=至少需要 [mb] MB 可用磁盘空间。
SelectTasksLabel2=请选择安装选项，然后点击「下一步」：
WizardSelectTasks=安装选项
SelectTasksDesc=配置 DeskPad 启动台的集成功能
WizardReady=准备安装
ReadyLabel1=即将安装 DeskPad 启动台到你的 Windows 11 电脑。
ReadyLabel2a=点击「立即安装」开始部署，整个过程仅需几秒钟。
ReadyMemoDir=安装位置：
ReadyMemoTasks=附加选项：
WizardInstalling=正在安装
InstallingLabel=正在部署 DeskPad 启动台与系统集成，请稍候...
FinishedHeadingLabel=DeskPad 启动台已安装完成
FinishedLabelNoIcons=小贴士：DeskPad v4.3 顶部状态横条升级为纯正 macOS 全屏逻辑：普通与最大化窗口常驻不挡标题栏，全屏视频与浏览器 F11 自动丝滑上收让出 100% 画面，鼠标触碰屏幕最上沿即刻丝滑滑出（支持右键一键切换全屏常驻/自动隐藏），全屏游戏保持 100% 静默免打扰。
FinishedLabel=小贴士：DeskPad v4.3 顶部状态横条升级为纯正 macOS 全屏逻辑：普通与最大化窗口常驻不挡标题栏，全屏视频与浏览器 F11 自动丝滑上收让出 100% 画面，鼠标触碰屏幕最上沿即刻丝滑滑出（支持右键一键切换全屏常驻/自动隐藏），全屏游戏保持 100% 静默免打扰。
ClickFinish=点击「完成」退出安装向导。
ConfirmUninstall=确定要彻底卸载 DeskPad 启动台吗？（卸载时会自动恢复 Windows 11 原生任务栏，并将已收纳的应用快捷方式按原位置还原到桌面）
UninstallStatusLabel=正在恢复原生任务栏与桌面应用图标并清理 DeskPad...
UninstalledAll=DeskPad 启动台已彻底卸载，Windows 11 原生任务栏与桌面应用图标已完整恢复。
ExitSetupTitle=退出安装
ExitSetupMessage=安装尚未完成，确定要退出吗？

[Tasks]
Name: "contextmenu"; Description: "注册 Windows 11 桌面右键菜单（收纳 / 还原桌面应用，将临时开启系统开发者模式）"; Flags: checkedonce
Name: "autostart"; Description: "开机无感后台自启动（推荐）"; Flags: checkedonce

[Files]
Source: "..\target\release\deskpad.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\deskpad_shell.dll"; DestDir: "{app}"; Flags: ignoreversion restartreplace uninsrestartdelete
Source: "AppxManifest.xml"; DestDir: "{app}"; Flags: ignoreversion
Source: "register_shell.ps1"; DestDir: "{app}"; Flags: ignoreversion
Source: "register_autostart.ps1"; DestDir: "{app}"; Flags: ignoreversion
Source: "unregister_shell.ps1"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\StoreLogo.png"; DestDir: "{app}\Assets"; Flags: ignoreversion
Source: "..\assets\Square44x44Logo.png"; DestDir: "{app}\Assets"; Flags: ignoreversion
Source: "..\assets\Square150x150Logo.png"; DestDir: "{app}\Assets"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"; IconFilename: "{app}\{#MyAppExeName}"; Comment: "极简 Windows 11 桌面启动台"

[InstallDelete]
; Clean any stale per-user Start Menu duplicate left by older installs so DeskPad itself only ever has 1 Start Menu entry
Type: files; Name: "{userprograms}\{#MyAppName}.lnk"
Type: files; Name: "{userprograms}\{#MyAppShortName}.lnk"

[Registry]
; Required by Windows 11 to register unpackaged MSIX Sparse Package for modern top-level right-click menu
Root: HKLM; Subkey: "SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock"; ValueType: dword; ValueName: "AllowDevelopmentWithoutDevLicense"; ValueData: "1"; Tasks: contextmenu

[Run]
; 1. Register Win11 modern top-level context menu (and clean up legacy HKCU\Run cleanly without duplicate logon launches) as logged-in user
;    Runs BEFORE ACL hardening because Windows AppXDeploymentServer (Add-AppxPackage) re-enables folder inheritance!
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\register_shell.ps1"" -InstallDir ""{app}\."" -EnableAutoStart -SkipHkcuRun"; Flags: runasoriginaluser runhidden waituntilterminated; Tasks: contextmenu and autostart
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\register_shell.ps1"" -InstallDir ""{app}\."""; Flags: runasoriginaluser runhidden waituntilterminated; Tasks: contextmenu and not autostart
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\register_shell.ps1"" -InstallDir ""{app}\."" -EnableAutoStart -SkipHkcuRun -SkipContextMenu"; Flags: runasoriginaluser runhidden waituntilterminated; Tasks: not contextmenu and autostart

; 2. Always harden custom install directory ownership & ACLs AFTER Add-AppxPackage (preserving MSIX AppContainer RX ACEs while stripping Authenticated Users Modify!)
;    and register zero-delay Task Scheduler logon autostart when selected
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\register_autostart.ps1"" -InstallDir ""{app}\."""; Flags: runhidden waituntilterminated; Tasks: autostart
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\register_autostart.ps1"" -InstallDir ""{app}\."" -HardenAclOnly"; Flags: runhidden waituntilterminated; Tasks: not autostart

; 3. Start silent background resident daemon (via zero-UAC elevated Task Scheduler when autostart is selected so Admin tray apps like EcoPaste are immediately captured & clickable!)
Filename: "{sys}\schtasks.exe"; Parameters: "/Run /TN ""DeskPadAutoStart"""; Flags: runhidden nowait; Tasks: autostart
Filename: "{app}\{#MyAppExeName}"; Parameters: "--silent"; Flags: runasoriginaluser nowait; Tasks: not autostart

; 4. Optional checkbox on Finish page to immediately open Launchpad
Filename: "{app}\{#MyAppExeName}"; Parameters: "--show"; Description: "立即打开 DeskPad 启动台"; Flags: runasoriginaluser nowait postinstall skipifsilent

[UninstallRun]
; 1. Restore user taskbar, desktop shortcuts, and safely remove user-scoped Clipboard/Logs (non-reparse in Rust)
Filename: "{app}\{#MyAppExeName}"; Parameters: "--uninstall-restore"; Flags: runhidden waituntilterminated; RunOnceId: "RestoreDeskPadUser"
; 2. Remove scheduled task, Sparse MSIX package, and optional Developer Mode flag as Administrator
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\unregister_shell.ps1"" -InstallDir ""{app}\."""; Flags: runhidden waituntilterminated; RunOnceId: "UnregisterDeskPadShell"

[Code]
const
  GWL_EXSTYLE = -20;
  WS_EX_COMPOSITED = $02000000;
  WM_DESKPAD_QUIT = $8006;
  ATTR_REPARSE_POINT = $0400;
  ATTR_INVALID = -1;

function GetWindowLongW(hWnd: HWND; nIndex: Integer): Longint;
  external 'GetWindowLongW@user32.dll stdcall';
function SetWindowLongW(hWnd: HWND; nIndex: Integer; dwNewLong: Longint): Longint;
  external 'SetWindowLongW@user32.dll stdcall';
function FindWindowW(lpClassName, lpWindowName: String): HWND;
  external 'FindWindowW@user32.dll stdcall';
function PostMessageW(hWnd: HWND; Msg: Cardinal; wParam, lParam: Longint): BOOL;
  external 'PostMessageW@user32.dll stdcall';
function GetFileAttributesW(lpFileName: String): Longint;
  external 'GetFileAttributesW@kernel32.dll stdcall';

procedure EnableComposited(Handle: HWND);
var
  ExStyle: Longint;
begin
  if Handle <> 0 then
  begin
    ExStyle := GetWindowLongW(Handle, GWL_EXSTYLE);
    SetWindowLongW(Handle, GWL_EXSTYLE, ExStyle or WS_EX_COMPOSITED);
  end;
end;

procedure InitializeWizard();
begin
  // Disable TNewCheckListBox item-overflow tooltip popup that causes rapid WM_MOUSELEAVE hover flicker
  WizardForm.TasksList.ShowHint := False;
  WizardForm.RunList.ShowHint := False;
  // Enable top-level Win32 WS_EX_COMPOSITED double-buffering to eliminate GDI WM_ERASEBKGND hover flash
  EnableComposited(WizardForm.Handle);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
  IpcHwnd: HWND;
  DevVal: Cardinal;
  AppDir: String;
  AppAttrs: Longint;
begin
  Result := '';
  // Record whether Developer Mode was disabled prior to DeskPad install so uninstall can restore it cleanly
  if WizardIsTaskSelected('contextmenu') then
  begin
    if (not RegQueryDWordValue(HKLM, 'SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock', 'AllowDevelopmentWithoutDevLicense', DevVal)) or (DevVal = 0) then
    begin
      RegWriteDWordValue(HKLM, 'SOFTWARE\DeskPad', 'EnabledDevMode', 1);
    end;
  end;
  // Gracefully ask any running DeskPad instance to exit via IPC window message ONLY — NEVER
  // execute arbitrary processes named `deskpad.exe` as Administrator!
  IpcHwnd := FindWindowW('DeskPad_IPC_Window_v1', 'DeskPad_IPC_Host');
  if IpcHwnd <> 0 then
  begin
    PostMessageW(IpcHwnd, WM_DESKPAD_QUIT, 0, 0);
    Sleep(400);
  end;
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM deskpad.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(150);
  // Repair any broken/empty child file DACLs in an existing install directory before [Files] overwrites them
  AppDir := RemoveBackslashUnlessRoot(ExpandConstant('{app}'));
  if DirExists(AppDir) then
  begin
    AppAttrs := GetFileAttributesW(AppDir);
    if (AppAttrs <> ATTR_INVALID) and ((AppAttrs and ATTR_REPARSE_POINT) = 0) and
       (FileExists(AppDir + '\deskpad.exe') or FileExists(AppDir + '\unins000.exe')) then
    begin
      Exec(ExpandConstant('{sys}\icacls.exe'), '"' + AppDir + '\*" /reset /T /L /C /Q', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    end;
  end;
end;
