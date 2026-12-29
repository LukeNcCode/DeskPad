#!/usr/bin/env python3
"""Feishu Interactive Card & Structured Group Dispatch Message builders."""

from __future__ import annotations

import json
from typing import Any

from config import BridgeConfig
from state import IssueRecord, PrReviewRecord, resolve_effective_tasks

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


_PR_VERDICT_BADGES = {
    "approve": ("green", "✅ 建议通过（Approve）"),
    "request_changes": ("orange", "🟠 建议修改后再合（Request Changes）"),
    "comment": ("indigo", "💬 建议评论讨论（Comment）"),
}

_CI_LABELS = {
    "pass": "✅ CI 全绿通过",
    "pending": "⏳ CI 运行中",
    "fail": "❌ CI 未通过",
    "unknown": "❔ CI 状态未知",
}

_FINDING_ICONS = {
    "blocker": "🛑 [阻断]",
    "major": "🟠 [重要]",
    "minor": "🟡 [建议]",
    "nit": "💡 [细节]",
}


def build_pr_reviewing_card(
    record: PrReviewRecord,
    triggered_by: str = "",
    reviewer_agent: str = "",
) -> dict[str, Any]:
    actor = f"<at id={triggered_by}></at>" if triggered_by else "管理员"
    agent = (reviewer_agent or record.reviewer_agent or "Antigravity").strip()
    branch_info = f"`{record.head_ref}` → `{record.base_ref}`" if record.head_ref else f"→ `{record.base_ref}`"
    elements: list[dict[str, Any]] = [
        {
            "tag": "markdown",
            "content": (
                f"**PR #{record.pr_number}**：{record.title}\n"
                f"**分支**：{branch_info} · **触发人**：{actor} · **审查 AI**：`{agent}`\n\n"
                f"⏳ **{agent}** 正在以**严格只读模式**审查 Diff、分层架构、安全红线与 CI 状态，"
                "完成后将在本群弹出审查报告与一键决策卡片（不会擅自合并或发 GitHub 评论）。"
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
                        "text": {"tag": "plain_text", "content": "🌐 查看 GitHub PR"},
                        "type": "default",
                        "url": record.html_url,
                    }
                ],
            }
        )
    return {
        "config": {"wide_screen_mode": True},
        "header": {
            "template": "blue",
            "title": {
                "tag": "plain_text",
                "content": f"🔍 PR #{record.pr_number} 正在由 {agent} 只读审查中...",
            },
        },
        "elements": elements,
    }


def build_codex_pr_review_request_text(
    record: PrReviewRecord,
    cfg: BridgeConfig,
    requested_by: str = "",
) -> str:
    """Builds the anti-spoof Feishu group dispatch message routing PR review to Codex."""
    payload = {
        "schema": "deskpad.pr_review.request.v1",
        "repo": record.repo or cfg.github_repo,
        "pr_number": record.pr_number,
        "head_sha": record.head_sha,
        "target_agent": "codex",
        "requested_by": requested_by,
        "card_message_id": record.card_message_id,
    }
    mention = (
        f'<at user_id="{cfg.codex_bot_open_id}">{cfg.codex_bot_name}</at>'
        if cfg.codex_bot_open_id
        else f"@{cfg.codex_bot_name}"
    )
    pr_url = record.html_url or f"https://github.com/{payload['repo']}/pull/{record.pr_number}"
    lines = [
        f"🔎 PR 只读审查派单｜PR #{record.pr_number}（由协作者触发，交由 {cfg.codex_bot_name} 审查）",
        mention,
        f"PR 链接：{pr_url}",
        "",
        "```json",
        json.dumps(payload, ensure_ascii=False),
        "```",
    ]
    return "\n".join(lines)


def is_self_authored_pr(record: PrReviewRecord, reviewer_login: str = "") -> bool:
    """Returns True when the PR author matches the GitHub reviewer account (defaulting to repo owner)."""
    author = (record.author or "").strip().lstrip("@").lower()
    if not author or author == "unknown":
        return False
    reviewer = (reviewer_login or "").strip().lstrip("@").lower()
    if not reviewer and "/" in (record.repo or ""):
        reviewer = record.repo.split("/", 1)[0].strip().lstrip("@").lower()
    return bool(reviewer) and author == reviewer


def build_pr_review_result_card(record: PrReviewRecord, *, reviewer_login: str = "") -> dict[str, Any]:
    review = record.review or {}
    verdict = str(review.get("verdict", "comment"))
    template, verdict_label = _PR_VERDICT_BADGES.get(verdict, ("indigo", "💬 评论建议"))
    ci_label = _CI_LABELS.get(str(review.get("ci_status", "unknown")), "❔ 未知")
    risk_level = str(review.get("risk_level", "low")).upper()
    self_pr = is_self_authored_pr(record, reviewer_login)

    checklist_lines: list[str] = []
    for c in review.get("checklist") or []:
        icon = "✅" if c.get("ok") else "❌"
        note = f" — {c['note']}" if c.get("note") else ""
        checklist_lines.append(f"- {icon} **{c.get('item', '')}**{note}")
    checklist_md = "\n".join(checklist_lines) if checklist_lines else "- （未提供逐项清单）"

    finding_lines: list[str] = []
    for f in (review.get("findings") or [])[:8]:
        icon = _FINDING_ICONS.get(str(f.get("severity", "minor")), "🟡")
        loc = ""
        if f.get("file"):
            loc = f"`{f['file']}:{f['line']}` " if f.get("line") else f"`{f['file']}` "
        finding_lines.append(f"- {icon} {loc}{f.get('detail', '')}")
    findings_md = "\n".join(finding_lines) if finding_lines else "- ✅ 未发现阻塞性或重要问题"

    draft_preview = str(review.get("github_review_body", "")).strip()
    if len(draft_preview) > 500:
        draft_preview = draft_preview[:497] + "..."

    open_pr_btn = (
        [
            {
                "tag": "button",
                "text": {"tag": "plain_text", "content": "🌐 打开 GitHub PR"},
                "type": "default",
                "url": record.html_url,
            }
        ]
        if record.html_url
        else []
    )

    if self_pr:
        action_rows = [
            {
                "tag": "action",
                "actions": [
                    {
                        "tag": "button",
                        "text": {"tag": "plain_text", "content": "💬 仅发评论"},
                        "type": "primary" if verdict != "approve" else "default",
                        "value": {"action": "publish_pr_review", "pr_number": record.pr_number, "event": "COMMENT"},
                    },
                    {
                        "tag": "button",
                        "text": {"tag": "plain_text", "content": "🚀 Squash 合并 PR"},
                        "type": "primary" if verdict == "approve" else "default",
                        "value": {"action": "merge_pr", "pr_number": record.pr_number, "method": "squash"},
                    },
                ],
            },
            {
                "tag": "action",
                "actions": [
                    {
                        "tag": "button",
                        "text": {"tag": "plain_text", "content": "🚫 不发布到 GitHub"},
                        "type": "default",
                        "value": {"action": "dismiss_pr_review", "pr_number": record.pr_number},
                    },
                    *open_pr_btn,
                ],
            },
        ]
        note_text = (
            f"注：检测到本 PR 由当前仓库账号（@{record.author}）创建，GitHub 不允许对本人 PR 点 Approve / 退回修改，已自动隐藏不可用按钮。"
        )
    else:
        action_rows = [
            {
                "tag": "action",
                "actions": [
                    {
                        "tag": "button",
                        "text": {"tag": "plain_text", "content": "✅ 发布 Approve"},
                        "type": "primary" if verdict == "approve" else "default",
                        "value": {"action": "publish_pr_review", "pr_number": record.pr_number, "event": "APPROVE"},
                    },
                    {
                        "tag": "button",
                        "text": {"tag": "plain_text", "content": "💬 仅发评论"},
                        "type": "primary" if verdict == "comment" else "default",
                        "value": {"action": "publish_pr_review", "pr_number": record.pr_number, "event": "COMMENT"},
                    },
                    {
                        "tag": "button",
                        "text": {"tag": "plain_text", "content": "🟠 退回修改"},
                        "type": "danger" if verdict == "request_changes" else "default",
                        "value": {
                            "action": "publish_pr_review",
                            "pr_number": record.pr_number,
                            "event": "REQUEST_CHANGES",
                        },
                    },
                ],
            },
            {
                "tag": "action",
                "actions": [
                    {
                        "tag": "button",
                        "text": {"tag": "plain_text", "content": "🚀 Squash 合并 PR"},
                        "type": "primary" if verdict == "approve" else "default",
                        "value": {"action": "merge_pr", "pr_number": record.pr_number, "method": "squash"},
                    },
                    {
                        "tag": "button",
                        "text": {"tag": "plain_text", "content": "🚫 不发布到 GitHub"},
                        "type": "default",
                        "value": {"action": "dismiss_pr_review", "pr_number": record.pr_number},
                    },
                    *open_pr_btn,
                ],
            },
        ]
        if (reviewer_login or "").strip().lower().endswith("[bot]"):
            note_text = (
                f"注：点击按钮后由专属 GitHub App 机器人（{reviewer_login.strip()}）直连执行并附带飞书确认人审计记录，本人与协作者 PR 均支持 Approve 与 Squash 合并。"
            )
        else:
            note_text = "注：点击按钮后由本机 Antigravity 经已认证 GitHub CLI 执行写入，未经人工点击绝不自动评论或合并。"

    branch_part = f" · **分支**：`{record.head_ref}` → `{record.base_ref}`" if record.head_ref else ""
    reviewer_ai = (record.reviewer_agent or "Antigravity").strip()
    reviewer_icon = "🧠" if "codex" in reviewer_ai.lower() else "🤖"
    elements: list[dict[str, Any]] = [
        {
            "tag": "markdown",
            "content": (
                f"**PR #{record.pr_number}**：{record.title}\n"
                f"**作者**：`@{record.author}`{branch_part} · **审查 AI**：{reviewer_icon} `{reviewer_ai}`\n"
                f"**审核建议**：{verdict_label} · **CI**：{ci_label} · **风险**：`{risk_level}`\n\n"
                f"**审核摘要**：{review.get('summary', '')}"
            ),
        },
        {"tag": "hr"},
        {"tag": "markdown", "content": f"**六维核验清单**：\n{checklist_md}"},
        {"tag": "hr"},
        {"tag": "markdown", "content": f"**问题与建议清单**：\n{findings_md}"},
        {"tag": "hr"},
        {"tag": "markdown", "content": f"**拟发 GitHub 评语预览**：\n{draft_preview}"},
        *action_rows,
        {
            "tag": "note",
            "elements": [
                {
                    "tag": "plain_text",
                    "content": note_text,
                }
            ],
        },
    ]
    return {
        "config": {"wide_screen_mode": True, "enable_forward": True},
        "header": {
            "template": template,
            "title": {"tag": "plain_text", "content": f"📋 PR #{record.pr_number} 审核完成 · 请确认操作"},
        },
        "elements": elements,
    }


def build_pr_action_done_card(
    record: PrReviewRecord,
    *,
    action_label: str,
    operator_id: str = "",
    result_url: str = "",
    detail: str = "",
    is_error: bool = False,
    reviewer_login: str = "",
) -> dict[str, Any]:
    actor = f"<at id={operator_id}></at>" if operator_id else "管理员"
    link = result_url or record.published_url or record.html_url
    template = "orange" if is_error else "green"
    header = (
        f"⚠️ PR #{record.pr_number} {action_label}失败"
        if is_error
        else f"✅ PR #{record.pr_number} 已完成：{action_label}"
    )
    lines = [
        f"**PR #{record.pr_number}**：{record.title}",
        f"**确认人**：{actor} · **操作**：{action_label}",
    ]
    if detail:
        lines.append(f"\n{detail[:1000]}")
    elements: list[dict[str, Any]] = [{"tag": "markdown", "content": "\n".join(lines)}]

    open_btn = (
        [
            {
                "tag": "button",
                "text": {"tag": "plain_text", "content": "🌐 查看 GitHub PR"},
                "type": "default" if (is_error or record.status == "published") else "primary",
                "url": link,
            }
        ]
        if link
        else []
    )

    if is_error:
        self_pr = is_self_authored_pr(record, reviewer_login)
        last_act = (record.last_action or "").strip().lower()
        retry_review_btn = {
            "tag": "button",
            "text": {"tag": "plain_text", "content": "🔄 重新审核 PR"},
            "type": "default" if record.review else "primary",
            "value": {
                "action": "start_pr_review",
                "pr_number": record.pr_number,
                "repo": record.repo,
                "head_sha": record.head_sha,
            },
        }
        if record.review and record.status != "merged":
            dismiss_btn = {
                "tag": "button",
                "text": {"tag": "plain_text", "content": "🚫 不发布到 GitHub"},
                "type": "default",
                "value": {"action": "dismiss_pr_review", "pr_number": record.pr_number},
            }
            merge_btn = {
                "tag": "button",
                "text": {
                    "tag": "plain_text",
                    "content": "🔁 重试 Squash 合并" if last_act == "merge" else "🚀 Squash 合并 PR",
                },
                "type": "primary" if last_act == "merge" else "default",
                "value": {"action": "merge_pr", "pr_number": record.pr_number, "method": "squash"},
            }
            if self_pr:
                elements.append(
                    {
                        "tag": "action",
                        "actions": [
                            {
                                "tag": "button",
                                "text": {
                                    "tag": "plain_text",
                                    "content": "🔁 重试评论" if last_act == "comment" else "💬 仅发评论",
                                },
                                "type": "primary" if last_act != "merge" else "default",
                                "value": {
                                    "action": "publish_pr_review",
                                    "pr_number": record.pr_number,
                                    "event": "COMMENT",
                                },
                            },
                            merge_btn,
                        ],
                    }
                )
                elements.append(
                    {
                        "tag": "action",
                        "actions": [retry_review_btn, dismiss_btn, *open_btn],
                    }
                )
            else:
                elements.append(
                    {
                        "tag": "action",
                        "actions": [
                            {
                                "tag": "button",
                                "text": {
                                    "tag": "plain_text",
                                    "content": "🔁 重试 Approve" if last_act == "approve" else "✅ 发布 Approve",
                                },
                                "type": "primary" if last_act == "approve" else "default",
                                "value": {
                                    "action": "publish_pr_review",
                                    "pr_number": record.pr_number,
                                    "event": "APPROVE",
                                },
                            },
                            {
                                "tag": "button",
                                "text": {
                                    "tag": "plain_text",
                                    "content": "🔁 重试评论" if last_act == "comment" else "💬 仅发评论",
                                },
                                "type": "primary" if last_act == "comment" else "default",
                                "value": {
                                    "action": "publish_pr_review",
                                    "pr_number": record.pr_number,
                                    "event": "COMMENT",
                                },
                            },
                            {
                                "tag": "button",
                                "text": {
                                    "tag": "plain_text",
                                    "content": "🔁 重试退回修改" if last_act == "request_changes" else "🟠 退回修改",
                                },
                                "type": "danger" if last_act == "request_changes" else "default",
                                "value": {
                                    "action": "publish_pr_review",
                                    "pr_number": record.pr_number,
                                    "event": "REQUEST_CHANGES",
                                },
                            },
                        ],
                    }
                )
                elements.append(
                    {
                        "tag": "action",
                        "actions": [merge_btn, retry_review_btn, dismiss_btn, *open_btn],
                    }
                )
            elements.append(
                {
                    "tag": "note",
                    "elements": [
                        {
                            "tag": "plain_text",
                            "content": "可直接点击上方回退按钮重试、改发评论、合并或重新审核，无需重新在群里 @机器人 审PR。",
                        }
                    ],
                }
            )
        else:
            elements.append(
                {
                    "tag": "action",
                    "actions": [retry_review_btn, *open_btn],
                }
            )
    else:
        done_actions: list[dict[str, Any]] = []
        if record.status == "published":
            done_actions.append(
                {
                    "tag": "button",
                    "text": {"tag": "plain_text", "content": "🚀 Squash 合并 PR"},
                    "type": "primary",
                    "value": {"action": "merge_pr", "pr_number": record.pr_number, "method": "squash"},
                }
            )
        done_actions.extend(open_btn)
        if done_actions:
            elements.append({"tag": "action", "actions": done_actions})

    return {
        "config": {"wide_screen_mode": True},
        "header": {"template": template, "title": {"tag": "plain_text", "content": header}},
        "elements": elements,
    }


def build_pr_ignored_card(record: PrReviewRecord, operator_id: str, reason: str = "忽略审核") -> dict[str, Any]:
    actor = f"<at id={operator_id}></at>" if operator_id else "管理员"
    return {
        "config": {"wide_screen_mode": True},
        "header": {
            "template": "grey",
            "title": {"tag": "plain_text", "content": f"⏹️ PR #{record.pr_number} 已{reason}"},
        },
        "elements": [
            {
                "tag": "markdown",
                "content": f"**标题**：{record.title}\n**操作人**：{actor}（如需重新审核，可在群内发送 `@机器人 审PR #{record.pr_number}`）。",
            }
        ],
    }
