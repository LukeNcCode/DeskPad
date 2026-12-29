# GitHub Issue → 飞书群多 AI 协作开发工作流配置指南

本工作流打通 **GitHub 新 Issue（防恶意注入） → 飞书群告警/隔离 → Antigravity 只读源码核对与分工 → 飞书交互卡片人工确认 → 双通道 `@AI`（Antigravity + Codex）独立分支协作开发与提 PR**，全程**零公网服务器、零域名**。

---

## 1. 全流程与三道防恶意注入防线

```text
GitHub 新 Issue
  │
  ├─ [防线 1: GitHub Actions 清洗与零命令注入]
  │   • .github/workflows/issue-triage-feishu.yml (permissions: issues: read ONLY)
  │   • 直接读取 $GITHUB_EVENT_PATH JSON，绝不在 shell 中插值 Issue 标题/正文
  │   • 剥离隐藏 HTML 注释 (<!-- -->)、零宽/BiDi 字符、伪造飞书 <at> / @所有人
  │   • 启发式扫描 Prompt Injection / Shell RCE / 密钥窃取特征并标记风险等级
  │
  ├─ [防线 2: 分级隔离 + 只读核对]
  │   • 外部陌生人 / 高危风险 Issue：强制进入【隔离队列】，AI 绝不自动读取！
  │     飞书群弹出红色/橙色隔离卡片，必须由白名单管理员点击「🔍 放行并交由 AI 只读核对」
  │   • 可信成员（OWNER / COLLABORATOR）低/中风险 Issue：自动进入只读核对
  │   • Antigravity 只读排查本地源码并按四层模块拆分任务（严禁在此阶段改代码或推 Git）
  │
  └─ [防线 3: 飞书卡片人工确认 + 双通道幂等派发]
      • 飞书群弹出交互确认卡，支持一键切换：⚖️协同分工 / 🤖全给 Antigravity / 🧠全给 Codex
      • 仅 APPROVER_OPEN_IDS 白名单人类管理员点击生效（原子锁防双击重复派发）
      • 点击「✅ 确认并 @AI 分发任务」后：
        1) 飞书群播报带 @Antigravity / @Codex 的派单消息并更新卡片状态
        2) GitHub Issue 自动写入结构化派单评论（含机器可读 JSON）与标签（agent:antigravity / agent:codex）
        3) 本机自动拉起 Antigravity 开发会话：切独立分支 → TDD 补测修复 → 提 PR（受 main 保护 + CI 卡控）
```

---

## 2. 一次性配置步骤（约 5 分钟）

### 第 1 步：在飞书开放平台开启自建应用机器人与长连接
你可以使用现有应用（如 `cli_ab9de6453779dc03`）或新建一个名为 `DeskPad 研发助手` 的企业自建应用（https://open.feishu.cn/app）：

1. **添加应用能力**：左侧「添加应用能力」→ 开启 **机器人（Bot）**（此前 `feishu-mcp` 报错 `232025` 即因未开启此项）。
2. **开通权限**（「权限管理」→ 切换到「应用身份权限」→ 批量开通）：
   - `im:message`
   - `im:message:send_as_bot`
   - `im:message.group_at_msg:readonly`（接收群聊中 `@机器人` 消息）
   - `im:message.group_msg`（**必开**：读取群组中历史消息，实现反重力与 Codex 离线重连自动从飞书群补收派单！）
   - `im:chat:readonly`
3. **配置事件与卡片回调（零服务器长连接模式）**：
   - 「事件与回调」→ **订阅方式** 选择 **「使用长连接接收事件」**（需先在本机跑一次桥接建立连接后再保存）。
   - **添加事件**：`im.message.receive_v1`（接收消息）。
   - **添加回调**：`card.action.trigger`（卡片回传交互，用于响应确认/放行/切换分工按钮）。
4. **发布应用版本**，并将机器人拉进你们的 DeskPad 研发飞书群（群里同时拉入协作者的 Codex 机器人）。

### 第 2 步：配置 GitHub 仓库 Secrets（让新 Issue 秒级推送到飞书群）
进入 `https://github.com/LukeNcCode/DeskPad/settings/secrets/actions`，点击 **New repository secret** 添加以下 3 项：

| Secret 名称 | 说明 |
| --- | --- |
| `FEISHU_APP_ID` | 飞书自建应用的 App ID（`cli_...`） |
| `FEISHU_APP_SECRET` | 飞书自建应用的 App Secret |
| `FEISHU_CHAT_ID` | 目标飞书研发群的 `chat_id`（`oc_...`，见第 3 步获取） |

> 仅需通知、不需按钮回调时，也可只配置 `FEISHU_WEBHOOK_URL`（可选加 `FEISHU_WEBHOOK_SECRET`）。

### 第 3 步：配置本机环境变量并获取 `chat_id` 与 `open_id`
1. 复制模板文件 [tools/feishu-triage/.env.example](../tools/feishu-triage/.env.example) 到：
   ```text
   %LOCALAPPDATA%\DeskPad\feishu_triage.env
   ```
2. 先填入 `FEISHU_APP_ID` 和 `FEISHU_APP_SECRET`，安装依赖并试启动桥接：
   ```powershell
   powershell -NoProfile -ExecutionPolicy Bypass -File .\tools\feishu-triage\start_bridge.ps1 -InstallDeps
   ```
3. 回到飞书开放平台点击保存「长连接」订阅，然后到研发群里发一句：
   ```text
   @DeskPad研发助手 whoami
   ```
   机器人会立刻回复你的 **`open_id`**（`ou_...`）和当前群的 **`chat_id`**（`oc_...`）。
4. 把 `FEISHU_CHAT_ID`、`APPROVER_OPEN_IDS`（填入你的 `open_id`，也可以逗号加上协作者的 `open_id`）以及群里 AI 的 `open_id`（可选）填回 `%LOCALAPPDATA%\DeskPad\feishu_triage.env`，顺手把 `FEISHU_CHAT_ID` 也填入第 2 步的 GitHub Secrets。
5. 重启桥接脚本，或在 Antigravity 的 Sidecars 面板中启用 **`DeskPad Feishu Issue Triage`**（配置文件位于 `~/.gemini/config/sidecars/deskpad-feishu-triage/sidecar.json`），即可随 Antigravity 自动常驻后台！

---

## 3. 联调与验证方法

- **不新建真实 Issue 快速回放测试**：在 GitHub 仓库 `Actions → Issue Triage to Feishu → Run workflow` 输入已有 Issue 编号（如 `1`）手动触发，验证防注入卡片秒达飞书群。
- **在飞书群手动触发任意 Issue 核对**：白名单管理员在群里发 `@机器人 核对 #1`，观察：
  1. 群里显示「🔍 正在只读核对...」；
  2. Antigravity 自动核对完源码后弹出「📋 请确认任务分配」卡片；
  3. 试着点击「⚖️ 协同分工 / 🤖 全给 Antigravity / 🧠 全给 Codex」观察卡片实时刷新；
  4. 点击「✅ 确认并 @AI 分发任务」验证飞书 `@AI` 播报 + GitHub Issue 派单评论/标签 + 本机自动开启独立分支开发。
- **群内快捷指令**（仅白名单人类管理员有效，自动忽略所有机器人消息防止死循环）：
  - `@机器人 whoami`：打印当前用户 `open_id` 与群 `chat_id`
  - `@机器人 派单 <任务描述>`：直接在飞书群发起任务（无需建 GitHub Issue），反重力只读核对后弹出确认卡片
  - `@机器人 核对 #12` / `@机器人 核对 FS-1`：手动触发只读核对并出确认卡
  - `@机器人 审PR #4` / `@机器人 review #4`：手动触发 Antigravity 只读审查指定 PR，完成后在飞书群弹出 Approve / 仅发评论 / 退回修改 / Squash 合并确认卡（新开 PR 也会由 `.github/workflows/pr-review-feishu.yml` 自动推送审 PR 卡片）
  - `@机器人 状态`：查看近期派单与 PR 审核状态

---

## 4. 与协作者 Codex 机器人的联动说明

由于飞书平台限制「机器人 A 发消息 `@` 机器人 B 不会自动触发机器人 B 的事件推送」，本工作流已内置 **三路兼容派发**：
1. **飞书群 `@Codex` 播报**：若对方机器人开启了群消息监听或人类在群内顺手点一下，可直接看到任务清单；
2. **GitHub Issue 结构化派单评论 + 标签（`agent:codex` + `deskpad.triage.dispatch.v1` JSON）**：推荐让协作者的 Codex 监听 `agent:codex` 标签或 Issue 评论中的 JSON 载荷自动认领对应分支与文件，彻底绕开飞书 Bot 互 `@` 限制；
3. **可选 `CODEX_WEBHOOK_URL`**：若协作者的 Codex 桥接暴露了 HTTP Webhook，填进 `feishu_triage.env` 即可在人类点确认的瞬间直推派单 JSON。

---

## 5. 协作者本地 Codex GUI / CLI 接入指南（2 分钟上手）

仓库根目录已提供 [AGENTS.md](../AGENTS.md)、技能 [.agents/skills/codex-task-claim/SKILL.md](../.agents/skills/codex-task-claim/SKILL.md)、实时推送桥接 [tools/codex-worker/codex_bridge.py](../tools/codex-worker/codex_bridge.py) 与零依赖接单脚本 [tools/codex-worker/claim_tasks.py](../tools/codex-worker/claim_tasks.py)。

**前提**：协作者本机有 Python 3，并将 [tools/codex-worker/.env.example](../tools/codex-worker/.env.example) 复制到 `%LOCALAPPDATA%\DeskPad\codex_worker.env` 填入凭证。

### 方式 0：启动补检 1 次 + 飞书长连接实时推送秒接单（终极形态 · 最推荐）
与反重力 Sidecar 完全同构：**开机启动立刻检索 1 次飞书群补收离线派单，之后零轮询纯等飞书 WebSocket 秒级推送**，收到 DeskPad 主机器人正式派单后自动串行调用 `codex exec`（与 Codex GUI 共享 `~/.codex` 会话记录）：

1. 在飞书开放平台为协作者单独新建一个 **`Codex 接单机器人`**（**严禁与 DeskPad 主机器人共用同一个 App ID 连长连接，否则飞书负载均衡会抢走主机器人的按钮回调**），拉进研发群并开通权限：`im:message`、`im:message:send_as_bot`、`im:message.group_msg`、`im:message.group_msg.include_bot:read`（或 `im:message.group_at_msg.include_bot:readonly`），长连接订阅事件 `im.message.receive_v1`。
2. 在 `%LOCALAPPDATA%\DeskPad\codex_worker.env` 中填入：
   - `CODEX_FEISHU_APP_ID` / `CODEX_FEISHU_APP_SECRET`（新的 Codex 接单机器人凭证）
   - `FEISHU_CHAT_ID`（研发群 ID）
   - `TRUSTED_FEISHU_APP_ID`（**DeskPad 主派单机器人的 App ID**，防伪造校验基准）
3. 一键安装依赖并启动（可选 `-InstallAutostart` 注册开机无窗口自启）：
   ```powershell
   powershell -NoProfile -ExecutionPolicy Bypass -File .\tools\codex-worker\start_codex_bridge.ps1 -InstallDeps
   # 可选：注册 Windows 开机自动后台启动
   powershell -NoProfile -ExecutionPolicy Bypass -File .\tools\codex-worker\start_codex_bridge.ps1 -InstallAutostart
   ```

### 方式 1：Codex GUI 原生 Automations 定时认领（零后台脚本）
在 **Codex GUI → Automations → New Automation**，选择 `DeskPad` 仓库，频率设为每 `15` 或 `30` 分钟，指令粘贴下面一段即可：

```text
请按 .agents/skills/codex-task-claim/SKILL.md 执行：先运行 `python tools/codex-worker/claim_tasks.py --check`。
若输出 `NO_PENDING_TASKS` 则直接结束；若有待认领的已确认飞书派单，执行 `--claim <dispatch_id> --post-ack`（自动在飞书群回复已签收），严格在指定独立分支按 TDD 补测修复并验证 `cargo check --workspace --tests` 与 `cargo test --workspace -- --test-threads=1` 全绿后提 PR，最后执行 `--mark-done <dispatch_id> --pr-url <PR链接> --post-done` 向飞书群汇报完成。
```

### 方式 2：飞书看到通知后在 Codex GUI 一句话领单
看到飞书群播报 `@Codex` 任务后，直接在 Codex GUI 里对 `DeskPad` 仓库说一句：
> `检查并领取我最新分配到的 DeskPad 派单任务并按 TDD 开发提 PR`

Codex GUI 会自动遵循 `AGENTS.md` 和 `codex-task-claim` 技能运行 `claim_tasks.py --check` 接单，不会漏读也不会误改分给 Antigravity 的模块。

### 方式 3：桌面实时弹窗提醒 + 自动复制 Prompt（可选）
协作者也可以运行：
```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\tools\codex-worker\watch_codex_tasks.ps1
```
每 30 秒检查一次 GitHub 已确认派单，有新任务会自动生成 `.codex_inbox/issue_<N>_comment_<ID>.md` 并自动复制到剪贴板，切回 Codex GUI 直接 `Ctrl+V` 即可开工。

> **安全防注入保证**：`claim_tasks.py` 只接受同时满足「Issue 为 open + 具备 `triage:confirmed` 与 `agent:codex` 双标签 + 派单评论作者是 `@LukeNcCode` + 通过分支名安全校验」的任务；任何陌生人在公开 Issue 下伪造的 JSON 评论都会被自动丢弃。
