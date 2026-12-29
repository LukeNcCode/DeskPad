#!/usr/bin/env python3
"""CLI helper for Antigravity PR Review workflow.

Mode 1 (submit read-only review report to Feishu confirmation card):
  python submit_pr_review.py --pr 4 --review-file review.json [--title ...] [--author ...] [--head-ref ...]

Mode 2 (report human-approved GitHub PR review/merge execution result back to Feishu):
  python submit_pr_review.py --pr 4 --report-action approve|comment|request_changes|merge|failed \
      [--result-url ...] [--message ...]
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

from cards import build_pr_action_done_card, build_pr_review_result_card  # noqa: E402
from config import BridgeConfig  # noqa: E402
from dispatcher import FeishuClient  # noqa: E402
from state import PrReviewRecord, TriageStateStore  # noqa: E402

_ACTION_LABELS = {
    "approve": "Approve 审核通过",
    "comment": "发表 Review 评论",
    "request_changes": "退回修改（Request Changes）",
    "merge": "Squash 合并 PR",
    "failed": "GitHub 操作执行",
}


def submit_pr_review_report(
    cfg: BridgeConfig,
    store: TriageStateStore,
    pr_number: int,
    raw_review: dict[str, Any],
    *,
    title: str = "",
    author: str = "",
    head_ref: str = "",
    base_ref: str = "",
    head_sha: str = "",
    html_url: str = "",
    reviewer_agent: str = "",
    feishu_client: FeishuClient | None = None,
) -> tuple[PrReviewRecord, str]:
    rec = store.save_pr_review(
        pr_number,
        raw_review,
        repo=cfg.github_repo,
        title=title,
        html_url=html_url or f"https://github.com/{cfg.github_repo}/pull/{pr_number}",
        author=author,
        head_ref=head_ref,
        base_ref=base_ref,
        head_sha=head_sha,
        reviewer_agent=reviewer_agent,
    )
    card = build_pr_review_result_card(rec, reviewer_login=cfg.effective_github_reviewer_login())

    client = feishu_client
    if client is None and cfg.feishu_app_id and cfg.feishu_app_secret:
        client = FeishuClient(cfg.feishu_app_id, cfg.feishu_app_secret)
    if client is None or not cfg.feishu_chat_id:
        raise RuntimeError("Feishu credentials or FEISHU_CHAT_ID not configured.")

    msg_id = rec.card_message_id
    if msg_id:
        try:
            client.update_card(msg_id, card)
            return rec, msg_id
        except Exception:
            pass

    new_msg_id = client.send_card(cfg.feishu_chat_id, card)
    rec.card_message_id = new_msg_id
    store.upsert_pr(rec)
    return rec, new_msg_id


def report_pr_action_result(
    cfg: BridgeConfig,
    store: TriageStateStore,
    pr_number: int,
    *,
    action: str,
    result_url: str = "",
    message: str = "",
    feishu_client: FeishuClient | None = None,
) -> tuple[PrReviewRecord, str]:
    rec = store.get_pr(pr_number) or PrReviewRecord(
        repo=cfg.github_repo,
        pr_number=pr_number,
        title=f"PR #{pr_number}",
        html_url=f"https://github.com/{cfg.github_repo}/pull/{pr_number}",
    )
    is_error = action == "failed"
    if is_error:
        rec.status = "awaiting_confirm" if rec.review else "failed"
        rec.error_message = message[:400]
    elif action == "merge":
        rec.status = "merged"
        rec.last_action = "merge"
        if result_url:
            rec.published_url = result_url
    else:
        rec.status = "published"
        rec.last_action = action
        if result_url:
            rec.published_url = result_url
    store.upsert_pr(rec)

    card = build_pr_action_done_card(
        rec,
        action_label=_ACTION_LABELS.get(action, action),
        operator_id=rec.approved_by,
        result_url=result_url,
        detail=message,
        is_error=is_error,
        reviewer_login=cfg.effective_github_reviewer_login(),
    )

    client = feishu_client
    if client is None and cfg.feishu_app_id and cfg.feishu_app_secret:
        client = FeishuClient(cfg.feishu_app_id, cfg.feishu_app_secret)
    if client is None or not cfg.feishu_chat_id:
        raise RuntimeError("Feishu credentials or FEISHU_CHAT_ID not configured.")

    if not is_error and rec.card_message_id:
        try:
            client.update_card(rec.card_message_id, card)
            return rec, rec.card_message_id
        except Exception:
            pass
    msg_id = client.send_card(cfg.feishu_chat_id, card)
    if msg_id:
        rec.card_message_id = msg_id
        store.upsert_pr(rec)
    return rec, msg_id


def main() -> int:
    parser = argparse.ArgumentParser(description="Submit Antigravity PR review or action result to Feishu.")
    parser.add_argument("--pr", type=int, required=True, help="Pull Request number")
    parser.add_argument("--review-file", type=Path, help="Path to structured PR review JSON")
    parser.add_argument("--title", default="", help="PR title")
    parser.add_argument("--author", default="", help="PR author GitHub login")
    parser.add_argument("--head-ref", default="", help="PR head branch name")
    parser.add_argument("--base-ref", default="main", help="PR base branch name")
    parser.add_argument("--head-sha", default="", help="PR head commit SHA")
    parser.add_argument("--html-url", default="", help="PR URL")
    parser.add_argument("--reviewer-agent", default="Antigravity", help="AI agent that performed the review")
    parser.add_argument(
        "--report-action",
        choices=("approve", "comment", "request_changes", "merge", "failed"),
        default="",
        help="Report completion/failure of human-approved GitHub PR review or merge",
    )
    parser.add_argument("--result-url", default="", help="Result URL on GitHub")
    parser.add_argument("--message", default="", help="Optional summary or error detail")
    args = parser.parse_args()

    cfg = BridgeConfig.load()
    store = TriageStateStore(cfg.state_dir)

    if args.report_action:
        _, msg_id = report_pr_action_result(
            cfg,
            store,
            args.pr,
            action=args.report_action,
            result_url=args.result_url,
            message=args.message,
        )
        print(f"Reported PR #{args.pr} action '{args.report_action}' to Feishu (message_id={msg_id}).")
        return 0

    if not args.review_file or not args.review_file.is_file():
        print("Error: --review-file is required when --report-action is not set.", file=sys.stderr)
        return 1

    raw = json.loads(args.review_file.read_text(encoding="utf-8-sig"))
    _, msg_id = submit_pr_review_report(
        cfg,
        store,
        args.pr,
        raw,
        title=args.title,
        author=args.author,
        head_ref=args.head_ref,
        base_ref=args.base_ref,
        head_sha=args.head_sha,
        html_url=args.html_url,
        reviewer_agent=args.reviewer_agent,
    )
    print(f"Submitted PR #{args.pr} review card to Feishu (message_id={msg_id}).")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
