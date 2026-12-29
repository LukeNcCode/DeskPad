#!/usr/bin/env python3
"""CLI helper invoked by Antigravity `[Dev]` sessions to report PR completion back to Feishu.

Marks the local `antigravity_inbox_state.json` entry as `done` and posts a clean
green/orange completion card (with clickable PR button) into the configured Feishu group.
"""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from cards import build_dev_completed_card  # noqa: E402
from config import BridgeConfig  # noqa: E402
from dispatcher import FeishuClient  # noqa: E402
from feishu_queue import AgentInboxStore  # noqa: E402
from state import TriageStateStore, normalize_task_id  # noqa: E402


def report_antigravity_done(
    cfg: BridgeConfig,
    *,
    task_id: str,
    dispatch_id: str = "",
    branch: str = "",
    pr_url: str = "",
    summary: str = "",
    status: str = "done",
    feishu_client: FeishuClient | None = None,
) -> str:
    tid = normalize_task_id(task_id)
    inbox = AgentInboxStore(cfg.state_dir / "antigravity_inbox_state.json")
    if dispatch_id:
        inbox.mark_done(dispatch_id, pr_url=pr_url)

    store = TriageStateStore(cfg.state_dir)
    rec = store.get(tid)
    issue_url = rec.html_url if rec else ""
    if not issue_url and tid.startswith("GH-") and tid[3:].isdigit():
        issue_url = f"https://github.com/{cfg.github_repo}/issues/{tid[3:]}"

    card = build_dev_completed_card(
        task_id=tid,
        agent_name=cfg.antigravity_bot_name,
        status=status,
        branch=branch,
        pr_url=pr_url,
        summary=summary,
        issue_url=issue_url,
    )

    client = feishu_client
    if client is None and cfg.feishu_app_id and cfg.feishu_app_secret:
        client = FeishuClient(cfg.feishu_app_id, cfg.feishu_app_secret)
    if client is None or not cfg.feishu_chat_id:
        raise RuntimeError("Feishu credentials or FEISHU_CHAT_ID not configured.")

    return client.send_card(cfg.feishu_chat_id, card)


def main() -> int:
    parser = argparse.ArgumentParser(description="Report Antigravity dev completion & PR URL to Feishu group.")
    parser.add_argument("--task", required=True, help="Task ID (e.g. GH-3 or FS-1)")
    parser.add_argument("--dispatch-id", default="", help="Feishu dispatch_id (e.g. feishu:om_xxx)")
    parser.add_argument("--branch", default="", help="Feature branch name")
    parser.add_argument("--pr-url", default="", help="GitHub Pull Request URL")
    parser.add_argument("--summary", default="", help="Concise summary of changes and test verification")
    parser.add_argument("--status", choices=("done", "failed"), default="done")
    args = parser.parse_args()

    cfg = BridgeConfig.load()
    msg_id = report_antigravity_done(
        cfg,
        task_id=args.task,
        dispatch_id=args.dispatch_id,
        branch=args.branch,
        pr_url=args.pr_url,
        summary=args.summary,
        status=args.status,
    )
    print(f"Reported {args.status} for {args.task} to Feishu (message_id={msg_id}).")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
