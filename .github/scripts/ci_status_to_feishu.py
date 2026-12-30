#!/usr/bin/env python3
"""Posts a concise CI completion Feishu card when `Build & Test (Windows)` finishes on a PR.

Security invariants:
- Pure Python 3 stdlib (zero pip dependencies).
- Reads `$GITHUB_EVENT_PATH` raw JSON directly (no shell interpolation of untrusted PR metadata).
- Silently exits 0 when Feishu secrets are absent (e.g. untrusted external fork PRs).
- Only exposes quick-merge buttons when CI succeeded AND the PR author is trusted & non-high-risk.
"""

from __future__ import annotations

import json
import os
import sys
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
from issue_sanitizer import evaluate_issue_risk, sanitize_untrusted_text  # noqa: E402
from issue_to_feishu import _send_via_feishu_app  # noqa: E402
from pr_to_feishu import _fetch_pr_and_files  # noqa: E402
from prepare_release import (  # noqa: E402
    is_pure_release_sync_pr,
    is_release_sync_pr_candidate,
)


def _should_skip_release_sync_green_card(
    *,
    repo: str,
    pr_number: int,
    author: str,
    head_ref: str,
    base_ref: str,
    head_sha: str,
    token: str,
) -> bool:
    if not is_release_sync_pr_candidate(
        author=author,
        head_ref=head_ref,
        base_ref=base_ref,
    ):
        return False
    if not token:
        print(
            f"Warning: GITHUB_TOKEN unavailable for PR #{pr_number}; "
            "sending Feishu green card instead of skipping."
        )
        return False
    try:
        pr_full, changed_files = _fetch_pr_and_files(repo, pr_number, token)
    except Exception as exc:
        print(
            f"Warning: failed verifying changed files for PR #{pr_number} ({exc}); "
            "sending Feishu green card instead of skipping."
        )
        return False
    eff_user = (pr_full.get("user") or {}) if isinstance(pr_full, dict) else {}
    eff_head = (pr_full.get("head") or {}) if isinstance(pr_full, dict) else {}
    eff_base = (pr_full.get("base") or {}) if isinstance(pr_full, dict) else {}
    eff_head_sha = str(eff_head.get("sha") or "")
    if head_sha and eff_head_sha and eff_head_sha.lower() != head_sha.lower():
        print(
            f"Warning: PR #{pr_number} head SHA moved ({head_sha[:7]} -> {eff_head_sha[:7]}); "
            "sending Feishu green card instead of skipping."
        )
        return False
    expected_count = (
        pr_full.get("changed_files")
        if isinstance(pr_full, dict) and "changed_files" in pr_full
        else -1
    )
    return is_pure_release_sync_pr(
        author=str(eff_user.get("login") or author),
        head_ref=str(eff_head.get("ref") or head_ref),
        base_ref=str(eff_base.get("ref") or base_ref),
        changed_files=changed_files,
        expected_file_count=expected_count,
    )


def _sanitize_inline_meta(raw: str, max_chars: int = 160) -> str:
    clean, _ = sanitize_untrusted_text(raw, max_chars=max_chars)
    return clean.replace("`", "'").replace("\n", " ").replace("\r", " ").strip()

_OUTCOME_ICONS = {
    "success": "✅",
    "failure": "❌",
    "cancelled": "⏹️",
    "skipped": "⏭️",
}


def build_ci_completion_card(
    *,
    repo: str,
    pr_number: int,
    title: str,
    author: str,
    head_ref: str,
    base_ref: str,
    head_sha: str,
    pr_url: str,
    run_url: str,
    overall_ok: bool,
    step_outcomes: list[tuple[str, str]],
    trusted_quick_merge: bool = False,
    run_id: str = "",
) -> dict[str, Any]:
    template = "green" if overall_ok else "red"
    header_title = (
        f"✅ PR #{pr_number} CI 检查全绿通过 · 可合并"
        if overall_ok
        else f"❌ PR #{pr_number} CI 检查未通过"
    )
    step_lines = [
        f"- {_OUTCOME_ICONS.get(outcome, '❔')} {label}（{outcome or 'unknown'}）"
        for label, outcome in step_outcomes
    ]
    steps_md = "\n".join(step_lines) if step_lines else "- （无分步状态）"
    sha_short = head_sha[:7] if head_sha else "HEAD"

    row1: list[dict[str, Any]] = []
    if overall_ok:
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
        if trusted_quick_merge:
            row1.append(
                {
                    "tag": "button",
                    "text": {"tag": "plain_text", "content": "✅ 仅 Approve"},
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
                    "text": {"tag": "plain_text", "content": "🚀 仅 Squash 合并"},
                    "type": "default",
                    "value": {
                        "action": "quick_merge_pr",
                        "pr_number": pr_number,
                        "repo": repo,
                        "head_sha": head_sha,
                        "release": False,
                    },
                }
            )
            row1.append(
                {
                    "tag": "button",
                    "text": {"tag": "plain_text", "content": "📦 合并并打包发版"},
                    "type": "default",
                    "value": {
                        "action": "quick_merge_pr",
                        "pr_number": pr_number,
                        "repo": repo,
                        "head_sha": head_sha,
                        "release": True,
                    },
                }
            )
    elif trusted_quick_merge:
        failed_steps = [
            label
            for label, outcome in step_outcomes
            if outcome and outcome not in ("success", "skipped")
        ][:8]
        run_id_int = int(run_id) if str(run_id).strip().isdigit() else 0
        row1.append(
            {
                "tag": "button",
                "text": {"tag": "plain_text", "content": "🔧 派 AI 修复 CI"},
                "type": "primary",
                "value": {
                    "action": "fix_pr_ci",
                    "pr_number": pr_number,
                    "repo": repo,
                    "head_sha": head_sha,
                    "run_id": run_id_int,
                    "run_url": run_url,
                    "failed_steps": failed_steps,
                },
            }
        )

    row2: list[dict[str, Any]] = []
    if run_url:
        row2.append(
            {
                "tag": "button",
                "text": {"tag": "plain_text", "content": "⚙️ 查看 CI 日志" if overall_ok else "⚙️ 查看失败日志"},
                "type": "default" if (overall_ok or row1) else "primary",
                "url": run_url,
            }
        )
    if pr_url:
        row2.append(
            {
                "tag": "button",
                "text": {"tag": "plain_text", "content": "🌐 查看 GitHub PR"},
                "type": "default",
                "url": pr_url,
            }
        )

    safe_title = _sanitize_inline_meta(title, max_chars=240)
    safe_head_ref = _sanitize_inline_meta(head_ref, max_chars=120)
    safe_base_ref = _sanitize_inline_meta(base_ref, max_chars=120)
    safe_author = _sanitize_inline_meta(author, max_chars=80) or "unknown"
    elements: list[dict[str, Any]] = [
        {
            "tag": "markdown",
            "content": (
                f"**PR #{pr_number}**：{safe_title}\n"
                f"**分支**：`{safe_head_ref}` → `{safe_base_ref}`（`{sha_short}`） · **作者**：`@{safe_author}`\n\n"
                f"**Build & Test (Windows) 检查明细**：\n{steps_md}"
            ),
        }
    ]
    if row1:
        elements.append({"tag": "action", "actions": row1})
    if row2:
        elements.append({"tag": "action", "actions": row2})

    note_text = (
        "Build & Test (Windows) 已全绿通过，现在可以直接审核或一键 Squash 合并（未 Approve 时机器人会自动补签）。"
        if overall_ok
        else (
            "CI 未通过时保护分支会拦截合并；可点「派 AI 修复 CI」自动拉取失败日志修复并推送（推送后旧 Approve 自动失效并重跑 CI）。"
            if trusted_quick_merge
            else "CI 未通过时保护分支会拦截合并，请点「查看失败日志」定位问题后推送修复提交。"
        )
    )
    elements.append({"tag": "note", "elements": [{"tag": "plain_text", "content": note_text}]})

    return {
        "config": {"wide_screen_mode": True},
        "header": {
            "template": template,
            "title": {"tag": "plain_text", "content": header_title},
        },
        "elements": elements,
    }


def main() -> int:
    app_id = os.environ.get("FEISHU_APP_ID", "").strip()
    app_secret = os.environ.get("FEISHU_APP_SECRET", "").strip()
    chat_id = os.environ.get("FEISHU_CHAT_ID", "").strip()
    if not (app_id and app_secret and chat_id):
        print("Feishu secrets unavailable (e.g. fork PR); skipping CI completion notification.")
        return 0

    event_path = os.environ.get("GITHUB_EVENT_PATH", "").strip()
    if not event_path or not Path(event_path).is_file():
        print("GITHUB_EVENT_PATH not found; skipping.")
        return 0

    event = json.loads(Path(event_path).read_text(encoding="utf-8"))
    pr = event.get("pull_request") or {}
    pr_number = int(pr.get("number") or 0)
    if pr_number <= 0:
        print("Not a pull_request event; skipping.")
        return 0

    repo = os.environ.get("GITHUB_REPOSITORY", "LukeNcCode/DeskPad").strip()
    run_id = os.environ.get("GITHUB_RUN_ID", "").strip()
    run_url = f"https://github.com/{repo}/actions/runs/{run_id}" if run_id else ""
    user = pr.get("user") or {}
    author = str(user.get("login", "unknown"))
    head = pr.get("head") or {}
    base = pr.get("base") or {}
    head_sha = str(head.get("sha") or os.environ.get("GITHUB_SHA", ""))

    clean_title, _, risk = evaluate_issue_risk(
        raw_title=pr.get("title"),
        raw_body=pr.get("body"),
        author_association=pr.get("author_association"),
        user_type=user.get("type", "User"),
    )

    step_outcomes = [
        ("DeskPad.iss UTF-8 BOM 校验", os.environ.get("STEP_BOM_OUTCOME", "").strip().lower()),
        ("GitHub / Release 脚本单测", os.environ.get("STEP_SCRIPTS_OUTCOME", "").strip().lower()),
        ("cargo check --workspace --tests (-D warnings)", os.environ.get("STEP_CHECK_OUTCOME", "").strip().lower()),
        ("cargo test -p deskpad_shell", os.environ.get("STEP_SHELL_OUTCOME", "").strip().lower()),
        ("cargo test -p deskpad (headless)", os.environ.get("STEP_DESKPAD_OUTCOME", "").strip().lower()),
    ]
    step_outcomes = [(k, v) for k, v in step_outcomes if v]
    overall_ok = bool(step_outcomes) and all(v == "success" for _, v in step_outcomes)

    head_ref = str(head.get("ref", ""))
    base_ref = str(base.get("ref", "main"))
    token = os.environ.get("GITHUB_TOKEN", "").strip()
    if overall_ok and _should_skip_release_sync_green_card(
        repo=repo,
        pr_number=pr_number,
        author=author,
        head_ref=head_ref,
        base_ref=base_ref,
        head_sha=head_sha,
        token=token,
    ):
        print(
            f"PR #{pr_number} is a pure release version-sync PR with green CI (auto-merging); "
            "skipping Feishu green merge card."
        )
        return 0

    card = build_ci_completion_card(
        repo=repo,
        pr_number=pr_number,
        title=clean_title,
        author=author,
        head_ref=head_ref,
        base_ref=base_ref,
        head_sha=head_sha,
        pr_url=str(pr.get("html_url") or f"https://github.com/{repo}/pull/{pr_number}"),
        run_url=run_url,
        overall_ok=overall_ok,
        step_outcomes=step_outcomes,
        trusted_quick_merge=bool(risk.trusted_author and risk.level != "high"),
        run_id=run_id,
    )
    dedup_key = f"ci-pr-{pr_number}-{head_sha[:10]}-{run_id}"
    _send_via_feishu_app(app_id, app_secret, chat_id, card, dedup_key)
    print(f"Sent Feishu CI completion card for PR #{pr_number} (ok={overall_ok}).")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
