#!/usr/bin/env python3
"""CLI called by Antigravity after read-only triage to publish the Feishu confirmation card.

Usage:
    python tools/feishu-triage/submit_plan.py --task FS-1 --plan-file plan.json
    python tools/feishu-triage/submit_plan.py --issue 12 --plan-file plan.json
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

from cards import build_confirmation_card
from config import BridgeConfig
from dispatcher import FeishuClient, fetch_github_issue
from state import IssueRecord, TriageStateStore, normalize_task_id


def main() -> int:
    parser = argparse.ArgumentParser(description="Submit verified triage plan & post Feishu confirmation card.")
    parser.add_argument("--task", default="", help="Task ID (e.g. FS-1 or GH-12)")
    parser.add_argument("--issue", type=int, default=0, help="GitHub issue number (alias for --task GH-<N>)")
    parser.add_argument("--plan-file", type=Path, required=True, help="Path to triage plan JSON")
    parser.add_argument("--dry-run", action="store_true", help="Validate plan and print card JSON without sending")
    args = parser.parse_args()

    if not args.task and args.issue <= 0:
        print("Either --task (e.g. FS-1 / GH-12) or --issue <N> is required.", file=sys.stderr)
        return 1
    task_id = normalize_task_id(args.task if args.task else args.issue)

    if not args.plan_file.is_file():
        print(f"Plan file not found: {args.plan_file}", file=sys.stderr)
        return 1

    raw_plan = json.loads(args.plan_file.read_text(encoding="utf-8"))
    cfg = BridgeConfig.load()
    store = TriageStateStore(cfg.state_dir)

    existing = store.get(task_id)
    if existing is None:
        is_feishu = task_id.startswith("FS-")
        issue_num = 0 if is_feishu else (int(task_id[3:]) if task_id.startswith("GH-") and task_id[3:].isdigit() else 0)
        title = str(raw_plan.get("summary", task_id))
        html_url = "" if is_feishu else f"https://github.com/{cfg.github_repo}/issues/{issue_num}"
        author = "feishu-admin" if is_feishu else "unknown"
        assoc = "OWNER" if is_feishu else "NONE"
        if not is_feishu and issue_num > 0:
            try:
                gh_issue = fetch_github_issue(cfg, issue_num)
                title = str(gh_issue.get("title") or title)
                html_url = str(gh_issue.get("html_url") or html_url)
                author = str((gh_issue.get("user") or {}).get("login", author))
                assoc = str(gh_issue.get("author_association", assoc))
            except Exception:
                pass
        store.upsert(
            IssueRecord(
                repo=cfg.github_repo,
                issue_number=issue_num,
                title=title,
                html_url=html_url,
                author=author,
                author_association=assoc,
                risk_level="low",
                risk_flags=[],
                status="triaging",
                task_id=task_id,
                source="feishu" if is_feishu else "github",
            )
        )

    rec = store.save_plan(task_id, raw_plan)
    card = build_confirmation_card(rec, cfg)

    if args.dry_run:
        print(json.dumps(card, ensure_ascii=False, indent=2))
        return 0

    if not (cfg.feishu_app_id and cfg.feishu_app_secret and cfg.feishu_chat_id):
        print("Feishu App credentials not configured in env; saved plan locally only.", file=sys.stderr)
        return 2

    feishu = FeishuClient(cfg.feishu_app_id, cfg.feishu_app_secret)
    if rec.confirm_message_id:
        try:
            feishu.update_card(rec.confirm_message_id, card)
            print(f"Updated existing confirmation card (message_id={rec.confirm_message_id}).")
            return 0
        except Exception as exc:
            print(f"Update failed ({exc}), sending new confirmation card...", file=sys.stderr)

    msg_id = feishu.send_card(cfg.feishu_chat_id, card)
    rec.confirm_message_id = msg_id
    store.upsert(rec)
    print(f"Sent Feishu confirmation card cleanly (message_id={msg_id}).")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
