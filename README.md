# DeskPad — Windows 11 仿 macOS 顶部状态栏 & 液态玻璃软件坞 & 极简启动台 (v4.10.1)

专为 Windows 11 打造的轻量原生桌面套件：将 **macOS 风格自动隐藏液态玻璃 Dock 栏**、**全屏毛玻璃启动台** 与 **仅收纳应用快捷方式的极简桌面分工** 融为一体，零系统托盘、零资源管理器注入、低占用丝滑运行。

## 核心特性

- **macOS 风格自动隐藏液态玻璃 Dock（v3.1.0 高通透升级）**：
  - **高通透晶体光学着色器**：基于 Direct3D11 + HLSL 自定义像素着色器 + DXGI Desktop Duplication，去除深色壁纸下的灰白雾感，以轻盈清晰微模糊 + 色彩提鲜 + 16px 边缘凸透镜折射色散 + 1.5px 锐利双面菲涅尔高光细边还原真液态玻璃质感；隐藏后自动释放采集会话，空闲 **0% GPU / ~2 MB 内存**。
  - **仿 macOS 三层全屏呼出逻辑（零全局钩子、反作弊安全）**：
    - 普通窗口与最大化窗口：65ms 触底即出；
    - 全屏视频 / 浏览器 `F11` / 无边框全屏软件：支持 **抵最底边 1px 停顿 0.36 秒** 或 **二次下推触底秒出**，拉视频进度条绝不误触，呼出时不抢焦点、视频不中断；
    - 3D / Steam / Epic 等全屏游戏：自动识别并彻底免打扰。
  - **Win 键直呼启动台 + 回到桌面常驻 Dock（v3.3.0 新增）**：
    - 单按并松开 `Win` 键瞬间呼出/收起 DeskPad 启动台并干净屏蔽 Windows 开始菜单，同时完整保留 `Win+E` / `Win+D` / `Win+L` / `Win+V` / `Win+Shift+S` 等全部系统组合键（全屏游戏内自动静音让路，可在设置中随时开关）；
    - 回到桌面时（如点击「显示桌面」或最小化全部窗口）液态玻璃 Dock 自动常驻停泊在桌面底部，切回任意应用后自动恢复触底隐藏；
    - 支持直接从桌面或文件夹把快捷方式/程序拖进 Dock 栏按落点位置固定。
  - **零注入自绘液态玻璃系统托盘**：
    - 通过透明转发型 `Shell_TrayWnd` 代理拦截 `Shell_NotifyIconW`（不注入 `explorer.exe`、100% 透传同步、退出无痕还原），点击 `^` 弹出紧凑精致的 4/5 列液态玻璃托盘网格；
    - 支持实时动态图标更新（微信/Clash/火绒/Everything/PixPin/Motrix/Wallpaper Engine/Legion Zone 等）、悬停完整提示文案、左键/双击/右键原版菜单，以及右上角圆点一键置顶常用托盘常驻到 Dock 状态栏。
  - **完全自绘三大液态玻璃状态弹窗 + 显示桌面按钮（告别 Win 自带）**：
    - **音量弹窗**：可拖拽液态玻璃滑块 + 静音开关 + **实时音频输出设备列表一键切换**；
    - **电源弹窗**：实时充放电与剩余时间 + **动态读取本机全部 Windows 电源方案一键切换** + 睡眠 / 锁屏快捷按钮；
    - **时间日历弹窗**：精确到秒的实时大字时钟 + 完整可翻月液态玻璃日历（滚轮翻月、高亮今日、一键回今天）。
  - **崩溃安全屏蔽原生任务栏 + 原生托盘兜底**：通过 `SHAppBarMessage(ABS_AUTOHIDE)` + `SetWinEventHook` 干净隐藏 Windows 11 原生任务栏（不注入 `explorer.exe`），退出/关机/卸载 100% 自动恢复；点击 `^` 可随时临时呼出原生系统托盘。
- **原生全能截图 + 滚动长图 + 贴图套件（v4.9.0 新增）**：
  - 全虚拟屏（多显示器）无闪冻结截屏、严格按 Z-Order 顶层命中的智能窗口/控件吸附、11×11 放大镜取色器（`C` 复制 HEX / `Shift+C` 复制 RGB）；
  - GPU 标注套件（矩形、椭圆、箭头、画笔、像素级马赛克、支持中文 IME 的文字标注、6 色/3 线宽、`Ctrl+Z` 撤销），支持无损复制、原生 PNG 保存、无限悬浮置顶 **贴图**（滚轮缩放、`Alt+滚轮` 调透明度、双击关闭）；
  - **滚动长图截图（工具栏「长图」或快捷键 `L`）**：穿透选框 + 悬浮毛玻璃实时预览面板，支持自由手动滚动实时拼接与一键 **自动滚动**，内置固定顶栏/底栏自动去重与滚动条遮罩。
- **液态玻璃剪贴板历史（v4.9.0 新增）**：
  - 零轮询内核监听（待机 0% CPU/GPU），持久化文本、无损 PNG 图片与文件路径，自动过滤密码管理器与系统隐私剪贴板格式；
  - 支持拼音模糊搜索、分类标签、收藏置顶、图片一键贴图、可配置保留时长（1/3/7/30 天或永久，收藏永存）与精确本地保存时间戳，以及偏好设置内交互式自定义全局快捷键录制。
- **自研零堆污染 NTFS 全盘搜索 Spotlight（v4.9.0 升级）**：
  - 彻底移除 Everything 第三方依赖，内置内核 `FSCTL_ENUM_USN_DATA` MFT 全盘建库 + `FSCTL_READ_USN_JOURNAL` 增量感知，支持多词交集、后缀过滤（如 `*.pdf`）与跨路径匹配；
  - 独立短命子进程（`--index-sync`）建库 + 主进程只读内存映射（`MapViewOfFile`），呼出 `0.1 ms` 即搜、关闭 3 秒自动 `UnmapViewOfFile` 彻底卸载，主进程常驻私有内存增量 **0 MB**。
- **无感常驻后台**：零系统托盘图标、不占 `Alt+Tab`、空闲自动释放纹理与内存，点击 Dock 最左侧启动台图标瞬间呼出全屏毛玻璃应用网格。
- **全系统应用检索 + 极简主网格（v4.6.0 方案 A + 智能相关性排序）**：默认启动台主网格保持干净（仅桌面/仓库应用与手动固定项），后台非阻塞通过 `shell:AppsFolder` 索引全部已安装 Win32 与微软商店（UWP/MSIX）应用；搜索时全量命中、按需懒加载高清图标，支持右键一键固定到启动台或从启动台隐藏；默认按 8 大应用类型自动相关性分组排布，同类应用自然聚拢。
- **Win11 原生全屏毛玻璃动效**：基于 Direct3D11 + Direct2D + DirectComposition GPU 渲染，背景从实时桌面平滑渐变模糊至毛玻璃，图标网格缩放淡入淡出衔接。
- **实时搜索（支持中文拼音）**：打开启动台直接打字即可过滤，支持完整中文 IME 候选框定位与拼音首字母匹配（例如输入 `wx` 匹配「微信」、`vsc` 匹配「Visual Studio Code」），回车即刻启动。
- **分页与单层拖拽排序**：支持滚轮/方向键/底部圆点平滑翻页，直接拖动图标即可带弹性让位动画调整顺序，拖拽到屏幕左右边缘自动跨页，排序自动持久化。
- **像 macOS / Ubuntu 一样的极简桌面分工**：点击桌面右键 **「收纳桌面应用到启动台」**，仅将应用快捷方式（`.lnk` / `.url` / `.appref-ms` / `.exe`，自动排除文件夹快捷方式）收纳至启动台，**所有真实文档与文件夹永远原地留在 100% 原生 Windows 11 桌面**（原生图标大小、框选、缩略图、完整右键菜单、拖拽、微信/浏览器找文件零妥协）。
- **独立双套桌面布局快照（原生桌面 & 整理桌面互不干扰）**：通过 Explorer 原生 `IFolderView` 分别维护 `original_layout.json`（原生桌面全量坐标）与 `clean_layout.json`（整理后桌面的真实文件夹/文档/系统图标独立排布）；切换桌面时两套布局自动同步切换还原，所有真实文档与文件夹始终原地留在原生桌面、绝不搬家。
- **新装软件自动收纳 + 纯壁纸开关**：默认自动将新装软件放到用户桌面的快捷方式收入启动台；右上角 `...` 设置菜单内还提供「临时隐藏全部桌面图标（纯壁纸）」开关，以及单个图标右键「放回桌面 / 收入启动台」。
- **极简桌面文件夹兜底入口**：右上角提供极简「打开桌面文件夹」按钮，隐藏桌面图标后仍可一键访问放在桌面的普通文档或文件夹。

## 安装与使用

### 方式一：双击安装包（推荐，最简单）
直接双击运行已打包好的安装程序：
```
dist\DeskPad-Setup-4.10.1.exe
```
安装包会自动完成程序部署、Windows 11 一级桌面右键菜单注册、开机无感自启动配置以及标准「设置 → 应用」卸载入口注册，全程图形化点两下即可完成。

安装完成后即可直接使用：
- 鼠标滑到屏幕底部即可丝滑呼出 **液态玻璃 Dock 栏**，点击最左侧蓝色 3×3 图标即可零延迟呼出/收起启动台；
- 在 Dock 空白处右键或启动台右上角 `...` 菜单中，可随时开关「液态玻璃 Dock」「自动隐藏」「屏蔽原生任务栏」；
- 在桌面空白处右键点击 **「收纳桌面应用到启动台」**，即可把应用快捷方式收进启动台、把 100% 原生桌面留给真实文档与文件夹。

> 卸载时直接在 **Windows 设置 → 应用 → 已安装的应用** 中卸载「DeskPad 启动台」，会自动恢复 Windows 11 原生任务栏、按原位置还原桌面应用图标并清理所有注册项。

### 方式二：命令行脚本安装 / 重新打包安装包
- 重新构建安装包：`powershell -ExecutionPolicy Bypass -File .\packaging\build_installer.ps1`
- 命令行部署：`powershell -ExecutionPolicy Bypass -File .\packaging\install.ps1`
- 命令行卸载：`powershell -ExecutionPolicy Bypass -File .\packaging\uninstall.ps1`

## 命令行参数

- `deskpad.exe`：切换呼出/收起启动台（任务栏默认入口）
- `deskpad.exe --silent`：静默后台常驻启动（开机自启使用）
- `deskpad.exe --collect`：隐藏原生桌面图标并顺滑展开启动台
- `deskpad.exe --restore`：恢复显示桌面应用快捷方式（按原坐标还原）
- `deskpad.exe --restore-taskbar`：一键紧急恢复 Windows 11 原生任务栏
- `deskpad.exe --quit`：安全恢复原生任务栏并彻底退出后台常驻进程

## 架构与协作开发

- 项目模块分层与目录说明：[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- AI 编程与架构规范：[AGENTS.md](AGENTS.md)
- 多人分支协作流程、本地单测与 PR 规范：[CONTRIBUTING.md](CONTRIBUTING.md)
- 自动化检查：所有合入 `main` 的 PR 均需通过 `.github/workflows/ci.yml`（Windows 编译零警告检查与单元测试）及审查。

### Workspace 与目录地图

| 路径 | 职责 | 入口 |
| :--- | :--- | :--- |
| `crates/deskpad/` | 主程序（`deskpad.exe`）：按 `core/`、`graphics/`、`platform/`、`features/` 四层组织 | `crates/deskpad/src/main.rs` |
| `crates/deskpad_shell/` | Windows 11 一级桌面右键菜单 Shell Extension（`cdylib` COM DLL） | `crates/deskpad_shell/src/lib.rs` |
| `packaging/` | Inno Setup 安装脚本与构建、部署、注册、卸载脚本（`DeskPad.iss` 必须保留 UTF-8 BOM） | `packaging/DeskPad.iss` |

> 各层详细职责与子模块说明见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)。

### 快速本地验证（与 CI 一致）

在仓库根目录执行（PowerShell）：

```powershell
# 1. 校验 Inno Setup 脚本保留 UTF-8 BOM（EF BB BF）
$issPath = (Resolve-Path "packaging/DeskPad.iss").Path
$bytes = [System.IO.File]::ReadAllBytes($issPath)
if ($bytes.Length -lt 3 -or $bytes[0] -ne 0xEF -or $bytes[1] -ne 0xBB -or $bytes[2] -ne 0xBF) {
  Write-Error "packaging/DeskPad.iss MUST retain a UTF-8 BOM (EF BB BF) so Chinese strings render cleanly in Inno Setup."
  exit 1
}
Write-Host "packaging/DeskPad.iss UTF-8 BOM verified."

# 2. 零警告编译检查（含全部测试）
$env:RUSTFLAGS = "-D warnings"; cargo check --workspace --tests; Remove-Item Env:RUSTFLAGS

# 3. 运行工作区全部单元测试
cargo test --workspace -- --test-threads=1
```

> 说明：无头 CI 环境（`.github/workflows/ci.yml`）会先执行 `cargo test -p deskpad_shell -- --test-threads=1`，再跳过 7 个依赖实时 Explorer 桌面或硬件显示器的集成用例执行 `cargo test -p deskpad -- --test-threads=1`。
