## 变更摘要
<!-- 请简明说明本次 PR 解决的问题或新增的能力 -->

关联 Issue：<!-- 例如 Closes #1 / Fixes #2，若无请填 无 -->

## 涉及模块
<!-- 勾选本次改动涉及的目录，方便 Reviewer 聚焦审查 -->
- [ ] `core/`（配置、持久化、主题、动画、日志、IPC、Win32 工具）
- [ ] `graphics/`（渲染器、液态玻璃、图标/壁纸、图片编解码、右键菜单）
- [ ] `platform/`（热键钩子、窗口追踪、任务栏/托盘、系统状态、快捷方式与桌面收纳）
- [ ] `features/dock/`（底部软件坞）
- [ ] `features/launchpad/`（全屏启动台）
- [ ] `features/top_bar/`（顶部状态横条）
- [ ] `features/flyout/`（状态浮层与偏好设置）
- [ ] `features/spotlight/`（Spotlight 搜索、计算器与 NTFS 索引）
- [ ] `features/capture/`（截图、长截图、剪贴板历史）
- [ ] `features/updater/`（自动更新）
- [ ] `crates/deskpad_shell/` 或 `packaging/`（Shell 扩展 / 安装包）

## 本地验证清单
- [ ] `cargo check --workspace --tests` 零警告、零报错
- [ ] `cargo test --workspace -- --test-threads=1` 全量通过（如有新增 Bug 修复或特性，已补充对应回归单元测试）
- [ ] 若改动 UI/布局：已确认高 DPI（150%/200%）、窄屏/多屏及亮暗主题下无重叠越界
- [ ] 若改动 `packaging/DeskPad.iss`：已确认文件仍保留 UTF-8 BOM（`EF BB BF`）
- [ ] 未破坏真实用户配置、桌面文件与原生任务栏安全还原机制

## 截图 / 补充说明（可选）
<!-- 涉及视觉或交互改动时，欢迎贴上前后对比截图 -->
