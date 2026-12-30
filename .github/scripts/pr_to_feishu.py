#!/usr/bin/env python3
"""GitHub Actions script: safely sanitize a Pull Request and notify Feishu with interactive review buttons.

Security invariants:
- Reads `$GITHUB_EVENT_PATH` raw JSON directly (or fetches via `GITHUB_TOKEN` on `workflow_dispatch`);
  NEVER relies on shell interpolation of untrusted PR title/body/branch names.
- Sanitizes PR text with `issue_sanitizer` to strip hidden HTML comments, BiDi overrides, and
  spoofed Feishu `<at>` tags, and scans for prompt-injection / secret-exfiltration attempts.
"""

from __future__ import annotations

import json
import os
import sys
import urllib.request
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
from issue_sanitizer import RiskReport, evaluate_issue_risk, sanitize_untrusted_text  # noqa: E402
from issue_to_feishu import _send_via_feishu_app, _send_via_webhook  # noqa: E402
from prepare_release import is_pure_release_sync_pr  # noqa: E402


def _sanitize_inline_meta(raw: str, max_chars: int = 160) -> str:
    clean, _ = sanitize_untrusted_text(raw, max_chars=max_chars)
    return clean.replace("`", "'").replace("\n", " ").replace("\r", " ").strip()


def _preview_pr_body(clean_body: str, max_chars: int = 1800) -> str:
    text = (clean_body or "").strip()
    if not text:
        return "（无正文说明）"
    if len(text) <= max_chars:
        return text
    return text[: max_chars - 24].rstrip() + "\n\n...（正文较长，审核时 AI 将完整读取 Diff 与原文）"


def _http_get_json(url: str, headers: dict[str, str], timeout: int = 20) -> Any:
    req = urllib.request.Request(url, headers=headers, method="GET")
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return json.loads(resp.read().decode("utf-8", errors="replace"))


def _fetch_pr_and_files(repo: str, pr_number: int, token: str) -> tuple[dict[str, Any], list[dict[str, Any]]]:
    headers = {
        "Accept": "application/vnd.github+json",
        "User-Agent": "DeskPad-PR-Review-Feishu/1.0",
    }
    if token:
        headers["Authorization"] = f"Bearer {token}"
    pr = _http_get_json(f"https://api.github.com/repos/{repo}/pulls/{pr_number}", headers)
    files = _http_get_json(f"https://api.github.com/repos/{repo}/pulls/{pr_number}/files?per_page=100", headers)
    return pr, (files if isinstance(files, list) else [])


def build_feishu_pr_incoming_card(
    *,
    repo: str,
    pr_number: int,
    author: str,
    html_url: str,
    head_ref: str,
    base_ref: str,
    head_sha: str,
    clean_title: str,
    clean_body: str,
    risk: RiskReport,
    changed_files: list[dict[str, Any]],
    additions: int = 0,
    deletions: int = 0,
    changed_files_count: int = 0,
    interactive_buttons: bool = True,
) -> dict[str, Any]:
    if risk.level == "high":
        template = "red"
        badge = "🔴 高风险 PR（含可疑文本特征，已清洗）"
    elif risk.level == "medium":
        template = "orange"
        badge = "🟡 外部贡献 PR（请确认后再由 AI 只读审核）"
    else:
        template = "wathet"
        badge = "🔵 新 Pull Request 待审核"

    total_files = changed_files_count or len(changed_files)
    file_lines: list[str] = []
    for f in changed_files[:8]:
        fname = _sanitize_inline_meta(str(f.get("filename", "")), max_chars=180)
        if not fname:
            continue
        status = _sanitize_inline_meta(str(f.get("status", "modified")), max_chars=32)
        add = int(f.get("additions", 0) or 0)
        rem = int(f.get("deletions", 0) or 0)
        file_lines.append(f"- `{fname}` ({status}, `+{add}/-{rem}`)")
    if total_files > len(file_lines):
        file_lines.append(f"- ...共 {total_files} 个文件")
    files_md = "\n".join(file_lines) if file_lines else "- （等待拉取文件清单）"

    safe_author = _sanitize_inline_meta(author, max_chars=80) or "unknown"
    safe_head_ref = _sanitize_inline_meta(head_ref, max_chars=120)
    safe_base_ref = _sanitize_inline_meta(base_ref, max_chars=120)
    body_preview = _preview_pr_body(clean_body, max_chars=1800)
    risk_note = f"\n**安全扫描标记**：`{', '.join(risk.flags)}`" if risk.flags else ""

    elements: list[dict[str, Any]] = [
        {
            "tag": "markdown",
            "content": (
                f"**仓库**：`{repo}` · **PR**：`#{pr_number}`\n"
                f"**标题**：{clean_title}\n"
                f"**作者**：`@{safe_author}`（`{risk.author_association}`）\n"
                f"**分支**：`{safe_head_ref}` → `{safe_base_ref}`（`{head_sha[:7] if head_sha else 'HEAD'}`）\n"
                f"**变更规模**：`{total_files}` 个文件（`+{additions}` / `-{deletions}`）\n"
                f"**CI 状态**：⏳ Build & Test (Windows) 云端质检运行中（完成后自动发卡通知）\n"
                f"**安全评级**：{badge}{risk_note}"
            ),
        },
        {"tag": "hr"},
        {
            "tag": "markdown",
            "content": f"**改动文件**：\n{files_md}",
        },
        {"tag": "hr"},
        {
            "tag": "markdown",
            "content": f"**PR 说明（已净化）**：\n{body_preview}",
        },
    ]

    row1: list[dict[str, Any]] = []
    row2: list[dict[str, Any]] = []
    if interactive_buttons:
        row1.append(
            {
                "tag": "button",
                "text": {"tag": "plain_text", "content": "🔍 用我的 AI 审核 PR"},
                "type": "primary",
                "value": {
                    "action": "start_pr_review",
                    "pr_number": pr_number,
                    "repo": repo,
                    "head_sha": head_sha,
                },
            }
        )
        # Only expose 1-click skip-AI Approve for trusted authors (owner/collaborator/member) with non-high risk.
        # Merge buttons are intentionally offered AFTER CI completes so clicks never hit 405 "CI in progress".
        if risk.trusted_author and risk.level != "high":
            row1.append(
                {
                    "tag": "button",
                    "text": {"tag": "plain_text", "content": "✅ 免审一键 Approve"},
                    "type": "default",
                    "value": {
                        "action": "quick_approve_pr",
                        "pr_number": pr_number,
                        "repo": repo,
                        "head_sha": head_sha,
                    },
                }
            )
        row1.append(
            {
                "tag": "button",
                "text": {"tag": "plain_text", "content": "🔄 查看 CI 进度"},
                "type": "default",
                "value": {
                    "action": "check_pr_ci",
                    "pr_number": pr_number,
                    "repo": repo,
                },
            }
        )
        row2.append(
            {
                "tag": "button",
                "text": {"tag": "plain_text", "content": "🚫 暂不审核"},
                "type": "default",
                "value": {
                    "action": "ignore_pr_review",
                    "pr_number": pr_number,
                    "repo": repo,
                },
            }
        )
    if html_url:
        row2.append(
            {
                "tag": "button",
                "text": {"tag": "plain_text", "content": "🌐 查看 GitHub PR"},
                "type": "default",
                "url": html_url,
            }
        )
    if row1:
        elements.append({"tag": "action", "actions": row1})
    if row2:
        elements.append({"tag": "action", "actions": row2})

    elements.append(
        {
            "tag": "note",
            "elements": [
                {
                    "tag": "plain_text",
                    "content": "点「查看 CI 进度」可实时看当前质检步骤；Build & Test (Windows) 跑完后本群会自动推送绿卡并提供一键合并按钮。",
                }
            ],
        }
    )

    return {
        "config": {"wide_screen_mode": True, "enable_forward": True},
        "header": {
            "template": template,
            "title": {
                "tag": "plain_text",
                "content": f"🔎 新 PR #{pr_number} 待审核：{clean_title[:48]}",
            },
        },
        "elements": elements,
    }


def main() -> int:
    repo = os.environ.get("GITHUB_REPOSITORY", "LukeNcCode/DeskPad").strip()
    token = os.environ.get("GITHUB_TOKEN", "").strip()
    dispatch_pr = os.environ.get("DISPATCH_PR_NUMBER", "").strip()
    event_path = os.environ.get("GITHUB_EVENT_PATH", "").strip()

    pr: dict[str, Any] = {}
    changed_files: list[dict[str, Any]] = []

    if dispatch_pr.isdigit():
        pr, changed_files = _fetch_pr_and_files(repo, int(dispatch_pr), token)
    elif event_path and Path(event_path).is_file():
        event = json.loads(Path(event_path).read_text(encoding="utf-8"))
        pr = event.get("pull_request") or {}
        if pr.get("draft"):
            print("PR is a draft; skipping notification until ready_for_review.")
            return 0
        pr_num = int(pr.get("number") or 0)
        if pr_num > 0:
            try:
                pr_full, changed_files = _fetch_pr_and_files(repo, pr_num, token)
                if pr_full:
                    pr = pr_full
            except Exception as exc:
                print(f"Warning: failed fetching PR files list ({exc}); continuing with event payload.")

    pr_number = int(pr.get("number") or 0)
    if pr_number <= 0:
        print("No valid Pull Request found in event/input; exiting.")
        return 0

    user = pr.get("user") or {}
    author = str(user.get("login", "unknown"))
    head = pr.get("head") or {}
    base = pr.get("base") or {}
    head_ref = str(head.get("ref", ""))
    base_ref = str(base.get("ref", "main"))
    expected_file_count = pr.get("changed_files") if "changed_files" in pr else -1
    if not dispatch_pr and is_pure_release_sync_pr(
        author=author,
        head_ref=head_ref,
        base_ref=base_ref,
        changed_files=changed_files,
        expected_file_count=expected_file_count,
    ):
        print(
            f"PR #{pr_number} is a pure release version-sync PR (auto-merges after CI); "
            "skipping Feishu review card."
        )
        return 0

    clean_title, clean_body, risk = evaluate_issue_risk(
        raw_title=pr.get("title"),
        raw_body=pr.get("body"),
        author_association=pr.get("author_association"),
        user_type=user.get("type", "User"),
    )

    app_id = os.environ.get("FEISHU_APP_ID", "").strip()
    app_secret = os.environ.get("FEISHU_APP_SECRET", "").strip()
    chat_id = os.environ.get("FEISHU_CHAT_ID", "").strip()
    webhook_url = os.environ.get("FEISHU_WEBHOOK_URL", "").strip()
    webhook_secret = os.environ.get("FEISHU_WEBHOOK_SECRET", "").strip()

    use_app = bool(app_id and app_secret and chat_id)
    card = build_feishu_pr_incoming_card(
        repo=repo,
        pr_number=pr_number,
        author=author,
        html_url=str(pr.get("html_url", f"https://github.com/{repo}/pull/{pr_number}")),
        head_ref=str(head.get("ref", "")),
        base_ref=str(base.get("ref", "main")),
        head_sha=str(head.get("sha", "")),
        clean_title=clean_title,
        clean_body=clean_body,
        risk=risk,
        changed_files=changed_files,
        additions=int(pr.get("additions", 0) or 0),
        deletions=int(pr.get("deletions", 0) or 0),
        changed_files_count=int(pr.get("changed_files", 0) or len(changed_files)),
        interactive_buttons=use_app,
    )

    if use_app:
        dedup_key = f"pr-{pr_number}-{str(head.get('sha', ''))[:10]}-{os.environ.get('GITHUB_RUN_ID', '')}"
        _send_via_feishu_app(app_id, app_secret, chat_id, card, dedup_key)
        return 0

    if webhook_url:
        _send_via_webhook(webhook_url, webhook_secret, card)
        return 0

    print("WARNING: Neither Feishu App credentials nor Webhook URL configured; skipping send.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
