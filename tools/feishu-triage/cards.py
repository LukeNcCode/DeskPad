#!/usr/bin/env python3
"""Feishu Interactive Card & Structured Group Dispatch Message builders."""

from __future__ import annotations

import json
from typing import Any

from config import BridgeConfig
from state import IssueRecord, resolve_effective_tasks

_VERDICT_LABELS = {
    "confirmed_bug": "✅ 已复现确认（真实 Bug）",
    "feature_request": "✨ 需求 / 功能增强",
    "partial": "⚠️ 部分复现 / 需补充信息",
    "cannot_reproduce": "❓ 暂未复现",
    "duplicate": "🔁 重复 Issue",
    "invalid": "🚫 无效 / 非本仓库问题",
}

_MODE_LABELS = {
    "split": "⚖️ 协同分工（Antigravity + Codex）",
    "antigravity_only": "🤖 全部由 Antigravity 处理",
    "codex_only": "🧠 全部由 Codex 处理",
}


def _format_task_list(tasks: list[dict[str, Any]], empty_text: str) -> str:
    if not tasks:
        return f"_{empty_text}_"
    lines: list[str] = []
    for idx, t in enumerate(tasks, start=1):
        files_s = ", ".join(f"`{f}`" for f in (t.get("files") or [])[:4]) or "待定"
        lines.append(
            f"{idx}. **{t['title']}**\n"
            f"   - 涉及文件：{files_s}\n"
            f"   - 建议分支：`{t['branch']}`\n"
            f"   - 验收标准：{t['acceptance']}"
        )
    return "\n".join(lines)


def build_dispatch_machine_payload(record: IssueRecord, cfg: BridgeConfig) -> dict[str, Any]:
    """Builds the canonical `deskpad.triage.dispatch.v1` JSON embedded in Feishu & GitHub dispatches."""
    plan = record.plan or {}
    ag_tasks, cx_tasks = resolve_effective_tasks(plan, record.mode, record.task_id)
    has_ag = bool(ag_tasks)
    if record.source == "github" and record.issue_number > 0:
        pr_ref = f"Refs #{record.issue_number}" if has_ag else f"Closes #{record.issue_number}"
    else:
        pr_ref = f"Feishu Task {record.task_id}"
    return {
        "schema": "deskpad.triage.dispatch.v1",
        "repo": record.repo or cfg.github_repo,
        "source": record.source,
        "task_id": record.task_id,
        "issue_number": record.issue_number,
        "issue_title": record.title,
        "issue_url": record.html_url,
        "mode": record.mode,
        "verdict": plan.get("verdict", "confirmed_bug"),
        "severity": plan.get("severity", "P2"),
        "summary": plan.get("summary", ""),
        "root_cause": plan.get("root_cause", ""),
        "approved_by": record.approved_by,
        "pr_issue_ref": pr_ref,
        "antigravity_tasks": ag_tasks,
        "codex_tasks": cx_tasks,
    }


def build_triaging_card(record: IssueRecord, triggered_by: str = "") -> dict[str, Any]:
    if record.source == "feishu":
        actor = f"（由 `<at id={triggered_by}></at>` 在飞书发起派单）" if triggered_by else "（飞书派单触发）"
    else:
        actor = f"（由 `<at id={triggered_by}></at>` 放行触发）" if triggered_by else "（可信成员自动触发）"

    elements: list[dict[str, Any]] = [
        {
            "tag": "markdown",
            "content": (
                f"**任务**：{record.title}\n"
                f"**状态**：Antigravity 已启动**严格只读**源码核对{actor}。\n"
                f"核对完成后将在本群弹出**任务分配确认卡片**，未经人工点击确认不会修改任何代码或派发任务。"
            ),
        }
    ]
    if record.html_url:
        elements.append(
            {
                "tag": "action",
                "actions": [
                    {
                        "tag": "button",
                        "text": {"tag": "plain_text", "content": "🌐 查看原 Issue"},
                        "type": "default",
                        "url": record.html_url,
                    }
                ],
            }
        )
    return {
        "config": {"wide_screen_mode": True},
        "header": {
            "template": "wathet",
            "title": {"tag": "plain_text", "content": f"🔍 正在只读核对 {record.display_label}..."},
        },
        "elements": elements,
    }


def build_confirmation_card(record: IssueRecord, cfg: BridgeConfig) -> dict[str, Any]:
    plan = record.plan or {}
    verdict = _VERDICT_LABELS.get(plan.get("verdict", ""), plan.get("verdict", "待确认"))
    severity = plan.get("severity", "P2")
    modules = ", ".join(f"`{m}`" for m in (plan.get("affected_modules") or [])) or "未指定"
    ag_tasks, cx_tasks = resolve_effective_tasks(plan, record.mode, record.task_id)

    mode_label = _MODE_LABELS.get(record.mode, record.mode)
    risk_note = (
        f"\n⚠️ **安全提示**：原始正文曾命中 `{', '.join(record.risk_flags)}`，已按纯数据隔离核对。"
        if record.risk_flags
        else ""
    )
    extra_notes = f"\n**协同备注**：{plan['notes']}" if plan.get("notes") else ""

    mode_actions: list[dict[str, Any]] = [
        {
            "tag": "button",
            "text": {"tag": "plain_text", "content": "⚖️ 协同分工"},
            "type": "primary" if record.mode == "split" else "default",
            "value": {
                "action": "set_mode",
                "mode": "split",
                "task_id": record.task_id,
                "issue_number": record.issue_number,
            },
        },
        {
            "tag": "button",
            "text": {"tag": "plain_text", "content": f"🤖 全给 {cfg.antigravity_bot_name}"},
            "type": "primary" if record.mode == "antigravity_only" else "default",
            "value": {
                "action": "set_mode",
                "mode": "antigravity_only",
                "task_id": record.task_id,
                "issue_number": record.issue_number,
            },
        },
        {
            "tag": "button",
            "text": {"tag": "plain_text", "content": f"🧠 全给 {cfg.codex_bot_name}"},
            "type": "primary" if record.mode == "codex_only" else "default",
            "value": {
                "action": "set_mode",
                "mode": "codex_only",
                "task_id": record.task_id,
                "issue_number": record.issue_number,
            },
        },
    ]
    if record.html_url:
        mode_actions.append(
            {
                "tag": "button",
                "text": {"tag": "plain_text", "content": "🌐 原 Issue"},
                "type": "default",
                "url": record.html_url,
            }
        )

    elements: list[dict[str, Any]] = [
        {
            "tag": "markdown",
            "content": (
                f"**{record.display_label}**：{record.title}\n"
                f"**核对结论**：{verdict} · **优先级**：`{severity}` · **影响模块**：{modules}\n"
                f"**根因摘要**：{plan.get('summary', '')}\n"
                f"**源码定位**：{plan.get('root_cause', '')}{extra_notes}{risk_note}"
            ),
        },
        {"tag": "hr"},
        {
            "tag": "markdown",
            "content": (
                f"**当前分工模式**：{mode_label}\n\n"
                f"**🤖 {cfg.antigravity_bot_name} 负责子任务（{len(ag_tasks)} 项）**：\n"
                f"{_format_task_list(ag_tasks, '本模式暂不分配给 Antigravity')}\n\n"
                f"**🧠 {cfg.codex_bot_name} 负责子任务（{len(cx_tasks)} 项）**：\n"
                f"{_format_task_list(cx_tasks, '本模式暂不分配给 Codex')}"
            ),
        },
        {"tag": "hr"},
        {
            "tag": "action",
            "actions": [
                {
                    "tag": "button",
                    "text": {"tag": "plain_text", "content": "✅ 同意并飞书派单"},
                    "type": "primary",
                    "value": {
                        "action": "confirm_dispatch",
                        "task_id": record.task_id,
                        "issue_number": record.issue_number,
                    },
                },
                {
                    "tag": "button",
                    "text": {"tag": "plain_text", "content": "❌ 取消本次分配"},
                    "type": "danger",
                    "value": {
                        "action": "cancel_plan",
                        "task_id": record.task_id,
                        "issue_number": record.issue_number,
                    },
                },
            ],
        },
        {"tag": "action", "actions": mode_actions},
        {
            "tag": "note",
            "elements": [
                {
                    "tag": "plain_text",
                    "content": "点击「同意并飞书派单」后：DeskPad 机器人在群内发出带防伪造身份的结构化正式派单消息，反重力与协作者 Codex 上线后均自动从飞书群签收各自任务并独立分支 TDD 提 PR。",
                }
            ],
        },
    ]

    return {
        "config": {"wide_screen_mode": True, "enable_forward": True},
        "header": {
            "template": "indigo",
            "title": {
                "tag": "plain_text",
                "content": f"📋 {record.display_label} 核对完成 · 请确认任务分配",
            },
        },
        "elements": elements,
    }


def build_dispatched_card(record: IssueRecord, cfg: BridgeConfig) -> dict[str, Any]:
    plan = record.plan or {}
    ag_tasks, cx_tasks = resolve_effective_tasks(plan, record.mode, record.task_id)
    approver_md = f"<at id={record.approved_by}></at>" if record.approved_by else "管理员"
    gh_line = (
        f"\n**GitHub 同步记录**：[查看派单评论]({record.gh_comment_url})"
        if record.gh_comment_url
        else ""
    )

    elements: list[dict[str, Any]] = [
        {
            "tag": "markdown",
            "content": (
                f"**{record.display_label}**：{record.title}\n"
                f"**确认操作人**：{approver_md} · **执行模式**：{_MODE_LABELS.get(record.mode, record.mode)}{gh_line}\n\n"
                f"**🤖 {cfg.antigravity_bot_name}（{len(ag_tasks)} 项）**：\n"
                f"{_format_task_list(ag_tasks, '无分配')}\n\n"
                f"**🧠 {cfg.codex_bot_name}（{len(cx_tasks)} 项）**：\n"
                f"{_format_task_list(cx_tasks, '无分配')}"
            ),
        }
    ]
    link_url = record.gh_comment_url or record.html_url
    if link_url:
        elements.append(
            {
                "tag": "action",
                "actions": [
                    {
                        "tag": "button",
                        "text": {"tag": "plain_text", "content": "🌐 打开 GitHub Issue"},
                        "type": "default",
                        "url": link_url,
                    }
                ],
            }
        )
    return {
        "config": {"wide_screen_mode": True},
        "header": {
            "template": "green",
            "title": {
                "tag": "plain_text",
                "content": f"✅ {record.display_label} 已确认 · 任务已分发",
            },
        },
        "elements": elements,
    }


def build_ignored_card(record: IssueRecord, operator_id: str, reason: str) -> dict[str, Any]:
    actor = f"<at id={operator_id}></at>" if operator_id else "管理员"
    return {
        "config": {"wide_screen_mode": True},
        "header": {
            "template": "grey",
            "title": {
                "tag": "plain_text",
                "content": f"⏹️ {record.display_label} 已{reason}",
            },
        },
        "elements": [
            {
                "tag": "markdown",
                "content": f"**标题**：{record.title}\n**操作人**：{actor}（如需重新处理，可在群内 `@Antigravity 核对 {record.task_id}`）。",
            }
        ],
    }


def build_dispatch_group_text(record: IssueRecord, cfg: BridgeConfig) -> str:
    """Builds the Feishu group @AI dispatch text + embedded JSON so Codex reads directly from Feishu."""
    machine = build_dispatch_machine_payload(record, cfg)
    ag_tasks = machine["antigravity_tasks"]
    cx_tasks = machine["codex_tasks"]

    mentions: list[str] = []
    if ag_tasks:
        if cfg.antigravity_bot_open_id:
            mentions.append(
                f'<at user_id="{cfg.antigravity_bot_open_id}">{cfg.antigravity_bot_name}</at>'
            )
        else:
            mentions.append(f"@{cfg.antigravity_bot_name}")
    if cx_tasks:
        if cfg.codex_bot_open_id:
            mentions.append(f'<at user_id="{cfg.codex_bot_open_id}">{cfg.codex_bot_name}</at>')
        else:
            mentions.append(f"@{cfg.codex_bot_name}")

    lines: list[str] = [
        f"🚀 任务派发（已人工确认）｜[{record.task_id}] {record.title}",
        " ".join(mentions),
    ]
    if record.html_url:
        lines.append(f"原 Issue: {record.html_url}")
    if record.gh_comment_url:
        lines.append(f"GitHub 派单记录: {record.gh_comment_url}")
    lines.append("")

    if ag_tasks:
        lines.append(f"【{cfg.antigravity_bot_name} 负责】")
        for idx, t in enumerate(ag_tasks, start=1):
            lines.append(f"  {idx}. {t['title']} | 分支: {t['branch']} | 文件: {', '.join(t.get('files') or ['待定'])}")
            lines.append(f"     验收: {t['acceptance']}")
        lines.append("")

    if cx_tasks:
        lines.append(f"【{cfg.codex_bot_name} 负责】")
        for idx, t in enumerate(cx_tasks, start=1):
            lines.append(f"  {idx}. {t['title']} | 分支: {t['branch']} | 文件: {', '.join(t.get('files') or ['待定'])}")
            lines.append(f"     验收: {t['acceptance']}")
        lines.append("")

    lines.append("协作规范：各自从最新 main 切独立分支，严格 TDD 补测验证（cargo test --workspace -- --test-threads=1），提 PR 禁止直推 main。")
    lines.append("")
    lines.append("```json")
    lines.append(json.dumps(machine, ensure_ascii=False))
    lines.append("```")
    return "\n".join(lines)


def build_dev_completed_card(
    task_id: str,
    agent_name: str,
    *,
    status: str = "done",
    branch: str = "",
    pr_url: str = "",
    summary: str = "",
    issue_url: str = "",
) -> dict[str, Any]:
    """Builds a Feishu card reporting Antigravity/Codex dev completion (or block) with PR link."""
    is_failed = status.strip().lower() in ("failed", "error", "blocked")
    template = "orange" if is_failed else "green"
    header_title = (
        f"⚠️ [{task_id}] {agent_name} 开发受阻 · 需要介入"
        if is_failed
        else f"🎉 [{task_id}] {agent_name} 已完成开发并提交 PR"
        if pr_url
        else f"🎉 [{task_id}] {agent_name} 已完成开发"
    )

    lines: list[str] = [f"**任务编号**：`{task_id}` · **执行智能体**：{agent_name}"]
    if branch:
        lines.append(f"**特性分支**：`{branch}`")
    if pr_url:
        lines.append(f"**Pull Request**：[查看并 Review PR]({pr_url})")
    if issue_url:
        lines.append(f"**关联 Issue**：[打开原 Issue]({issue_url})")
    if summary:
        lines.append(f"\n**结果摘要**：\n{summary.strip()[:1200]}")

    elements: list[dict[str, Any]] = [
        {"tag": "markdown", "content": "\n".join(lines)},
    ]
    actions: list[dict[str, Any]] = []
    if pr_url:
        actions.append(
            {
                "tag": "button",
                "text": {"tag": "plain_text", "content": "🌐 查看 Pull Request"},
                "type": "primary",
                "url": pr_url,
            }
        )
    if issue_url:
        actions.append(
            {
                "tag": "button",
                "text": {"tag": "plain_text", "content": "📄 查看原 Issue"},
                "type": "default",
                "url": issue_url,
            }
        )
    if actions:
        elements.append({"tag": "action", "actions": actions})

    return {
        "config": {"wide_screen_mode": True, "enable_forward": True},
        "header": {
            "template": template,
            "title": {"tag": "plain_text", "content": header_title},
        },
        "elements": elements,
    }
