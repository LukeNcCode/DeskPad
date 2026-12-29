# DeskPad 项目架构与目录说明

DeskPad 是一个基于 Rust + Win32 / Direct3D11 / Direct2D / DirectComposition 的原生 Windows 11 桌面套件，采用 Cargo Workspace 管理两个 Crate：

- `crates/deskpad`：主程序（液态玻璃 Dock、顶部状态横条、全屏启动台、状态浮层、Spotlight 搜索、截图/长图、剪贴板历史、自动更新）。
- `crates/deskpad_shell`：Windows 11 一级桌面右键菜单 Shell Extension（COM DLL）。
- `packaging/`：Inno Setup 安装包脚本（`DeskPad.iss`，必须保留 UTF-8 BOM）与部署脚本。

---

## 1. 四层模块结构（`crates/deskpad/src/`）

```text
crates/deskpad/src/
├── main.rs                      # 进程入口、CLI 模式分发、Panic 任务栏安全还原钩子与端到端集成测试
├── core/                        # 【基础公共层】无业务 UI 耦合，供所有上层模块复用
│   ├── anim.rs                  # 物理弹簧 (Spring1D) 与硬件 DWM VSync 帧驱动
│   ├── autostart.rs             # 开机自启动注册管理
│   ├── config.rs                # 启动台应用网格配置与相关性分类排序
│   ├── ipc.rs                   # 单实例互斥锁与跨进程窗口消息定义
│   ├── layout_store.rs          # 双套桌面布局快照（原生桌面 / 整理桌面 IFolderView 坐标）
│   ├── logger.rs                # 本地轮转运行日志与崩溃堆栈记录
│   ├── perf_monitor.rs          # PDH 性能采集（CPU / 内存 / GPU 引擎聚合）
│   ├── persistence.rs           # 原子落盘读写与损坏配置备份
│   ├── theme.rs                 # 亮/暗面板配色与顶栏自适应滞回切换
│   └── win32_util.rs            # COM STA Guard、HWND 绑定、DPAPI、重解析点安全校验、UTF-16 代理对解码
├── graphics/                    # 【渲染与视觉层】统一 GPU 上下文、液态玻璃着色器与媒体资源
│   ├── context_menu.rs          # 自绘 DWM Acrylic 液态玻璃右键菜单
│   ├── icon_loader.rs           # 应用图标、回收站图标与环境变量路径图标提取
│   ├── image_codec.rs           # WIC 无损 PNG / CF_DIB 编解码与缩略图生成
│   ├── liquid_glass.rs          # SharedGpuContext (D3D11+WARP 回退)、DXGI 采集与 HLSL 折射色散管线
│   ├── renderer.rs              # Direct2D + DirectWrite + DirectComposition 2D 渲染封装
│   └── wallpaper.rs             # 实时壁纸加载、Cover 裁剪与渐变兜底
├── platform/                    # 【Windows 平台服务层】系统集成、钩子与硬件/应用数据源
│   ├── app_catalog.rs           # shell:AppsFolder 全系统 Win32/Store 应用后台枚举与分类
│   ├── app_vault.rs             # 桌面应用快捷方式收纳/还原仓库（绝不触碰文档与文件夹）
│   ├── brightness.rs            # DDC/CI 与 WMI 屏幕亮度调节
│   ├── connectivity.rs          # WinRT/Native Wi-Fi 与蓝牙状态扫描控制
│   ├── desktop_icons.rs         # 原生桌面图标图层显隐控制
│   ├── hotkey_hook.rs           # 低级键盘钩子（Win 键呼出启动台、Alt+Space、自定义热键）
│   ├── lyrics.rs                # LRC 歌词解析与同步
│   ├── media_control.rs         # SMTC 与网易云/QQ 音乐播放控制采集
│   ├── shortcuts.rs             # .lnk / .url / .appref-ms 解析、去重、提权/降权启动与桌面监听
│   ├── system_status.rs         # 音量/音频设备、电量/电源方案、全屏三层检测、多显示器枚举、DND、回收站
│   ├── taskbar_guard.rs         # 零注入安全隐藏/恢复原生 Windows 11 任务栏
│   ├── tray_proxy.rs            # Shell_TrayWnd 透明代理与系统托盘图标同步
│   └── window_tracker.rs        # 前台/运行中窗口聚合与分组追踪
└── features/                    # 【业务功能域】按独立功能隔离，便于多人并行开发
    ├── dock/                    # 底部液态玻璃软件坞
    │   ├── mod.rs               # 主结构体、生命周期、多屏协同、动画、WndProc
    │   ├── config.rs            # DockConfig 持久化、热键模型、任务栏 PIDL 克隆与备份
    │   ├── apps.rs              # 运行应用匹配去重、异步图标、托盘唤醒、消息红点提醒、顶栏事件联动
    │   ├── layout.rs            # 槽位弹性排版、自动防重叠缩放、命中测试、分区分割计算
    │   ├── render.rs            # 液态玻璃胶囊绘制、图标/分隔条/内联状态栏与 DWM 实时窗口预览弹窗
    │   ├── input.rs             # 鼠标悬停/拖拽排序、文件拖放打开/固定、右键菜单与偏好设置回调
    │   └── tests.rs             # Dock 回归单元测试
    ├── launchpad/               # 全屏毛玻璃启动台
    │   ├── mod.rs               # 主结构体、应用目录热更新、图标会话代际管理、桌面收纳协同与 WndProc
    │   ├── layout.rs            # 高 DPI/小屏自适应网格、TileGeometry、页码点滑动窗口、脏矩形合并
    │   ├── render.rs            # 壁纸背景、搜索栏横向滚屏、应用瓦片、网页搜索卡片与滚动右键菜单绘制
    │   ├── input.rs             # 命中测试、细粒度滚轮累积、键盘/IME/代理对输入与拖拽排序
    │   ├── search.rs            # 中文拼音首字母/全拼模糊匹配引擎
    │   └── tests.rs             # 启动台回归单元测试
    ├── top_bar/                 # 顶部 macOS 风格状态横条
    │   ├── mod.rs               # 主结构体、AppBar 注册、全屏触顶滑出状态机与 WndProc
    │   ├── layout.rs            # 窄屏自适应防挤压排版、更新胶囊规格、居中歌词避让与命中区
    │   ├── render.rs            # 自适应深浅玻璃条、性能监控图、托盘与系统状态图标绘制
    │   ├── input.rs             # 左/中/右键与滚轮交互转发
    │   └── tests.rs             # 顶栏回归单元测试
    ├── flyout/                  # 状态浮层与偏好设置面板
    │   ├── mod.rs               # 浮层窗口状态机、定位、异步音频/电源刷新、DWM Acrylic 与 WndProc
    │   ├── panels.rs            # 托盘网格（可滚动）、蓝牙、Wi-Fi、亮度、媒体、音量、电源、日历面板绘制
    │   ├── settings.rs          # 四标签页偏好设置（外观与Dock / 顶栏与多屏 / 快捷键 / 系统与免打扰名单）
    │   ├── input.rs             # 命中测试、滑块拖拽、面板滚轮滚动、Wi-Fi 密码与热键录制
    │   └── tests.rs             # 浮层与设置回归单元测试
    ├── spotlight/               # 全局搜索栏（Alt + Space）
    │   ├── mod.rs               # 懒加载 Acrylic 窗口、结果聚合排序、高危电源命令二次确认与滚动适配
    │   ├── eval.rs              # 数学表达式（科学计数/左结合取模）、进制/单位换算与系统命令匹配
    │   └── ntfs_index.rs        # 自研零堆污染 NTFS MFT/USN 内存映射全盘索引与精确后缀匹配
    ├── capture/                 # 截图与剪贴板套件
    │   ├── mod.rs               # 子模块导出
    │   ├── screenshot.rs        # 全虚拟屏冻结截屏、Z-Order 控件吸附、GPU 标注与置顶贴图
    │   ├── long_screenshot.rs   # 穿透选框滚动长截图、自动滚动拼接与固定顶底栏去重
    │   └── clipboard_history.rs # 零轮询内核监听、DPAPI 加密历史存储、搜索与图片一键贴图
    └── updater/                 # 自动更新
        └── mod.rs               # GitHub Releases / Atom 多镜像校验、SHA-256 校验锁与跳级直升最新版
```

---

## 2. 依赖方向约定

为避免循环依赖和跨模块误伤，新代码遵循自下而上的单向分层：

```text
features/*  ──▶  platform/*  ──▶  graphics/*  ──▶  core/*
```

- `core/` 不依赖任何上层业务模块。
- `graphics/` 仅依赖 `core/`（以及少量系统类型定义）。
- `platform/` 依赖 `core/` 与 `graphics/`（例如图标提取）。
- `features/*` 内部子模块（如 `layout.rs` / `render.rs` / `input.rs` / `apps.rs`）通过 `pub(super)` 协作，只对外暴露清晰稳定的入口 API（定义在各功能目录的 `mod.rs` 中）。

---

## 3. 关键工程不变量

1. **零资源管理器注入**：所有任务栏隐藏、系统托盘代理与桌面坐标操作均基于官方 Win32/COM/AppBar 协议，进程退出或异常崩溃时通过 `main.rs` 钩子自动无痕恢复原生桌面与任务栏。
2. **共享单 GPU 上下文**：全部窗口（Dock、顶栏、浮层、启动台、Spotlight、右键菜单、截图）共用线程级 `SharedGpuContext`，支持硬件 GPU 与 WARP 软件回退，并具备 `D2DERR_RECREATE_TARGET` 断电/休眠/TDR 自动恢复能力。
3. **测试严格隔离**：任何单测禁止触碰真实桌面、真实 `%LOCALAPPDATA%\DeskPad` 配置或正在运行的 DeskPad 进程。

---

## 4. 持续集成与双工具链说明

### 4.1 GitHub Actions 持续集成（`.github/workflows/ci.yml`）

针对 `main` 的 `push` / `pull_request` 以及手动 `workflow_dispatch` 会触发 `build-and-test`（`Build & Test (Windows)`）作业，默认运行于 `windows-latest`（Rust `stable` / MSVC 环境），全局启用 `CARGO_TERM_COLOR=always` 与 `RUSTFLAGS="-D warnings"`，按顺序执行以下步骤：

1. **工具链与缓存**：检出仓库，通过 `dtolnay/rust-toolchain@stable` 安装 Rust `stable` 工具链，并用 `Swatinem/rust-cache@v2` 缓存 Cargo registry 与构建产物。
2. **`DeskPad.iss` UTF-8 BOM 校验**：读取 `packaging/DeskPad.iss` 前 3 字节，强制要求保留 UTF-8 BOM（`EF BB BF`），确保 Inno Setup 正确渲染中文文案。
3. **Python 协作与安全单测**：
   ```powershell
   python -m unittest discover -s tools/feishu-triage/tests -v
   python -m unittest discover -s tools/codex-worker/tests -v
   ```
4. **全工作区零警告检查**：
   ```powershell
   cargo check --workspace --tests
   ```
5. **`deskpad_shell` 单元测试**：
   ```powershell
   cargo test -p deskpad_shell -- --test-threads=1
   ```
6. **`deskpad` 无头兼容单元测试**：由于云端 runner 缺少真实桌面、硬件 DWM/GPU 与 Shell 环境，CI 执行 `cargo test -p deskpad -- --test-threads=1` 时通过 `--skip` 过滤以下 7 项实机环境测试：
   - `verifies_win11_route1_layout_and_gpu_pipeline`
   - `hardware_dwm_vsync_pacer_delivers_native_ticks_without_false_stalls`
   - `live_monitor_wallpaper_loads_and_caches_cleanly`
   - `live_dcomp_visual3_and_present1_dirty_rects_succeed`
   - `itaskbarlist3_hrinit_and_progress_succeed_with_tray_proxy_at_zrank_1`
   - `enumerates_live_apps_folder_quickly_and_filters_noise`
   - `resolves_explorer_shell_dispatch_for_unelevated_app_launch`

### 4.2 Windows MSVC 与本地 GNU 双工具链兼容

- **CI 标准**：`windows-latest` 默认使用 `x86_64-pc-windows-msvc` 工具链执行编译与单测，并受 `RUSTFLAGS="-D warnings"` 约束。
- **本地兼容**：仓库同时兼容本地开发环境常用的 `x86_64-pc-windows-gnu` 工具链。`crates/deskpad/build.rs` 会根据 `CARGO_CFG_TARGET_ENV` 自动选择资源编译器将 `deskpad.rc` 链接进可执行文件：
  - `msvc`：优先查找并调用 Windows SDK 的 `rc.exe`（依次检查 `PATH`、`WindowsSdkDir`、`ProgramFiles(x86)\Windows Kits\10\bin`）生成 `deskpad_res.res`，若未找到则回退至 `windres`。
  - `gnu`：直接调用 `windres` 生成 COFF 目标文件 `deskpad_res.o`。
- **开发约束**：新增代码与构建脚本应避免依赖仅在单一工具链下可用的链接参数或 FFI 写法；在本地有交互式桌面环境时，建议运行完整的 `cargo test --workspace -- --test-threads=1`，涉及 CI 行为差异时可使用 MSVC 工具链复核。
