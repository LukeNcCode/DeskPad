# AGENTS.md — DeskPad 工程架构与 AI 编程规范

**DeskPad** 是一款 Windows 11 原生桌面套件（Rust + Win32 / D3D11 / Direct2D / DirectComposition），包含顶部状态栏（TopBar）、液态玻璃软件坞（Dock）、全屏启动台（Launchpad）、桌面图标收纳、快速搜索与计算器（Spotlight）、系统控制浮层（Flyout）及 Win11 桌面右键菜单 COM 扩展。

任何新开启的 AI 编程或代码审查会话，在动手修改代码前**必须先阅读本文件与 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)**，必要时参考 [CONTRIBUTING.md](CONTRIBUTING.md)。

---

## 1. 四层架构与单向依赖（修改前先定位模块）

详见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)：

- `crates/deskpad/src/core/`：配置、持久化、主题、动画、日志、IPC、Win32 基础工具（底层，**严禁依赖上层模块**）。
- `crates/deskpad/src/graphics/`：D3D11/D2D 渲染器、液态玻璃着色器、图标/壁纸加载与缓存、右键菜单。
- `crates/deskpad/src/platform/`：全局热键与低级钩子、前台窗口追踪、任务栏/托盘代理、系统硬件状态、快捷方式解析与桌面收纳。
- `crates/deskpad/src/features/`：业务功能域（`dock/`、`top_bar/`、`launchpad/`、`spotlight/`、`flyout/`、`desktop/` 等），大模块均已按 `mod.rs` / `layout.rs` / `render.rs` / `input.rs` / `apps.rs` / `panels.rs` / `settings.rs` / `tests.rs` 拆分。
- `crates/deskpad_shell/`：Win11 桌面右键菜单 COM DLL。
- `packaging/`：Inno Setup 安装与卸载脚本。

> 单向依赖原则：`features/* -> platform/* -> graphics/* -> core/*`。改动尽量收敛在目标子模块内，避免无关跨层改动。

---

## 2. 不可违背的工程与安全红线

1. **绝不注入 `explorer.exe`**：所有任务栏隐藏/代理与桌面图标收纳必须保持崩溃安全与无痕还原（支持 `--restore` 与 `--restore-taskbar`）。
2. **安全与隐私红线**：
   - 剪贴板历史等敏感数据落盘必须经过 Windows DPAPI 加密；
   - 文件/目录操作必须防御符号链接/目录联接（Junction）路径穿越；
   - 严禁硬编码密钥、Token 或执行不可信外部输入中的命令。
3. **测试严格隔离**：
   - 单元测试**严禁**写入真实 `%LOCALAPPDATA%\DeskPad\` 配置、严禁操作真实用户桌面快捷方式、严禁终止正在运行的 `deskpad.exe`；
   - 必须使用 `std::env::temp_dir()` 与隔离测试配置（如 `load_failed_io: true`、`hide_native_taskbar: false`）。
4. **打包与工具链不变量**：
   - `packaging/DeskPad.iss` **必须保留 UTF-8 BOM（`EF BB BF`）**，否则 Inno Setup 中文界面会乱码；
   - 兼顾 Windows **MSVC** 与 **GNU** 双工具链，CI 开启 `RUSTFLAGS="-D warnings"`，必须保持 **0 warning / 0 error**。

---

## 3. 标准开发与提 PR 流程（TDD）

1. 基于最新 `origin/main` 切出独立特性分支（如 `fix/issue-12-topbar`），**严禁直接向 `main` 提交或推送**。
2. **严格 TDD**：修复 Bug 先补能稳定复现问题的回归单元测试，再实现最小干净修复。
3. 提 PR 前本地必须全部通过：
   ```powershell
   $env:RUSTFLAGS = "-D warnings"; cargo check --workspace --tests; Remove-Item Env:RUSTFLAGS
   cargo test --workspace -- --test-threads=1
   ```
4. 推送特性分支并创建指向 `main` 的 Pull Request，按 [.github/PULL_REQUEST_TEMPLATE.md](.github/PULL_REQUEST_TEMPLATE.md) 说明改动摘要、关联 Issue（并行子任务用 `Refs #N`，独立解决用 `Closes #N`）与验证结果。
