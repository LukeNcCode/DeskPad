# DeskPad 多人协作开发指南

欢迎一起参与 DeskPad 的开发！本文档约定团队分支流、代码结构边界、测试规范与权限治理方式，目标是让多人并行开发**少冲突、零回归、易 Review**。

开发前请先阅读 [AGENTS.md](AGENTS.md) 中的工程与安全规范，并在[架构文档](docs/ARCHITECTURE.md)中确认目标 Crate 的入口和模块边界。

---

## 1. 仓库权限与评审机制

- **仓库角色（个人公开仓库）**：
  - **Admin / Owner (`@LukeNcCode`)**：负责仓库设置、分支保护、`main` 合入最终把关与正式版发版。
  - **Collaborator (`Write` 权限，如 `@Han12342`)**：可直接在主仓库创建/推送功能分支、提 PR、评审讨论、管理 Issue 标签与状态，**无需受限于固定模块**。
- **`main` 分支保护规则**：
  - 禁止普通协作者直接向 `main` 推送或强推（Force Push），禁止删除 `main`。
  - 所有改动必须通过 **Pull Request** 合入 `main`。
  - 合入前提：**Windows CI (`Build & Test (Windows)`) 全部通过** + **Code Owner (`@LukeNcCode`) Approve**（更新提交会自动作废过期审批）。
  - PR 合并后自动删除对应的远程功能分支，保持仓库整洁。

---

## 2. 日常协作流程

1. **同步最新 `main` 并切分支**：
   ```powershell
   git checkout main
   git pull --rebase origin main
   git checkout -b fix/issue-12-dock-tooltip
   ```
   推荐分支命名：
   - 新功能：`feat/<简短主题>`（如 `feat/topbar-media-pill`）
   - 修 Bug：`fix/<issue号或主题>`（如 `fix/launchpad-wheel-scroll`）
   - 重构/文档/基建：`refactor/<主题>`、`docs/<主题>`、`chore/<主题>`

2. **小步开发 + 先补回归测试**：
   - 修复 Bug 强烈建议采用 **TDD**：先补一个能复现该问题的单元测试，再写修复逻辑，确认全量单测变绿。
   - **禁止测试污染本机真实环境**：单元测试必须使用 `std::env::temp_dir()` 与隔离配置（如 `load_failed_io: true`、`hide_native_taskbar: false`），绝不写入真实 `%LOCALAPPDATA%\DeskPad\` 或操作真实桌面快捷方式。

3. **提交规范（Conventional Commits）**：
   - `feat(dock): ...` / `fix(spotlight): ...` / `refactor(flyout): ...` / `test(launchpad): ...` / `docs: ...` / `chore: ...`

4. **本地全量验证（提 PR 前必跑）**：

   在仓库根目录运行以下 PowerShell 命令。第 3 步沿用 [Windows CI](.github/workflows/ci.yml) 的检查，确保 `packaging/DeskPad.iss` 保留 UTF-8 BOM，避免中文安装界面出现乱码。

   ```powershell
   # 1. 零警告编译检查（含全部单元测试）
   $env:RUSTFLAGS = "-D warnings"; cargo check --workspace --tests; Remove-Item Env:RUSTFLAGS

   # 2. 运行全部本地单测（含 Win11 桌面 / GPU 管线集成用例）
   cargo test --workspace -- --test-threads=1

   # 3. 校验 Inno Setup 脚本的 UTF-8 BOM（EF BB BF）
   $issPath = (Resolve-Path "packaging/DeskPad.iss").Path
   $bytes = [System.IO.File]::ReadAllBytes($issPath)
   if ($bytes.Length -lt 3 -or $bytes[0] -ne 0xEF -or $bytes[1] -ne 0xBB -or $bytes[2] -ne 0xBF) {
     Write-Error "packaging/DeskPad.iss MUST retain a UTF-8 BOM (EF BB BF) so Chinese strings render cleanly in Inno Setup."
     exit 1
   }
   Write-Host "packaging/DeskPad.iss UTF-8 BOM verified."
   ```
   > 说明：GitHub Actions 无头 Windows VM 上没有真实 Explorer 桌面与硬件显示器，CI 会自动跳过依赖实时桌面的 7 个集成用例；因此在本地真机上跑完 `cargo test --workspace -- --test-threads=1` 尤为重要。

5. **提交 PR & 合并**：
   - 推送分支 `git push -u origin <branch>`，按 PR 模板填写变更摘要、关联 Issue 与勾选验证项。
   - 等待 CI 绿灯与 Code Owner 审查通过后，推荐使用 **Squash and merge** 合入 `main`。

---

## 3. 多人并行防冲突守则

代码库已按四层架构与子模块拆解（详见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)）：

- **优先修改所属子模块**：例如改 Dock 渲染只动 `features/dock/render.rs`，改 Dock 布局只动 `features/dock/layout.rs`，改偏好设置只动 `features/flyout/settings.rs`，改系统浮层只动 `features/flyout/panels.rs`。
- **公共层谨慎变更**：改动 `core/`、`graphics/`、`platform/` 下的公共结构体或签名时，尽量拆成独立前置 PR，减少与业务分支的交叉冲突。
- **单 PR 单主题**：避免把功能改动与大范围格式化/无关重构混在同一个 PR 中。
- **核心红线（Review 必查）**：
  - 绝不注入 `explorer.exe`，任务栏/桌面收纳必须保持崩溃安全与无痕还原；
  - 敏感数据（剪贴板历史等）落盘必须经 DPAPI 加密，路径操作必须防御目录联接/符号链接逃逸；
  - `packaging/DeskPad.iss` 必须保留 **UTF-8 BOM (`EF BB BF`)**，否则中文安装界面会乱码。

---

## 4. 打包与发版（维护者）

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\packaging\build_installer.ps1
```

安装包产物输出至 `dist/`（已被 `.gitignore` 忽略，随 GitHub Release 分发，不提交入 Git 历史）。
