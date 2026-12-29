#!/usr/bin/env python3
"""Security-hardened Feishu-first (with GitHub fallback) task claimer for Codex GUI / CLI.

Pure Python 3 standard library (zero `pip install` needed!).
Supports offline catch-up: when Codex comes back online after being offline,
running `--check` or `--watch` scans recent Feishu group messages and claims
every verified, unclaimed dispatch assigned to Codex without duplicates.

Trust boundaries:
- Feishu source (`--source feishu` or `auto` when Feishu env is configured):
  ONLY accepts messages where `sender.sender_type == "app"` AND
  `sender.id == TRUSTED_FEISHU_APP_ID` (cannot be spoofed by humans or other bots!).
- GitHub fallback (`--source github`):
  ONLY accepts open Issues carrying BOTH `triage:confirmed` AND `agent:codex` labels
  whose dispatch comment author is in `TRUSTED_DISPATCHERS` (default `LukeNcCode`).
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

# Reuse unified anti-spoof Feishu queue directly from `tools/feishu-triage/`.
_TRIAGE_DIR = Path(__file__).resolve().parent.parent / "feishu-triage"
if str(_TRIAGE_DIR) not in sys.path:
    sys.path.insert(0, str(_TRIAGE_DIR))
from feishu_queue import (  # noqa: E402
    AgentInboxStore,
    parse_trusted_feishu_dispatch_message,
    poll_pending_feishu_dispatches,
    sanitize_branch_ref,
    send_feishu_group_text,
)

DEFAULT_REPO = "LukeNcCode/DeskPad"
DEFAULT_TRUSTED_DISPATCHERS = frozenset({"lukenccode"})
_JSON_FENCE_RE = re.compile(r"```json\s*(\{.*?\})\s*```", re.DOTALL)


def load_simple_env_files() -> None:
    """Pure-stdlib `.env` loader (no python-dotenv required for Codex collaborator)."""
    candidates: list[Path] = []
    local_app_data = os.environ.get("LOCALAPPDATA")
    if local_app_data:
        candidates.append(Path(local_app_data) / "DeskPad" / "codex_worker.env")
        candidates.append(Path(local_app_data) / "DeskPad" / "feishu_triage.env")
    candidates.append(Path(__file__).resolve().parent / ".env")

    for p in candidates:
        if not p.is_file():
            continue
        try:
            for raw_line in p.read_text(encoding="utf-8").splitlines():
                line = raw_line.strip()
                if not line or line.startswith("#") or "=" not in line:
                    continue
                key, val = line.split("=", 1)
                key = key.strip()
                val = val.strip().strip('"').strip("'")
                if key and key not in os.environ:
                    os.environ[key] = val
        except Exception:
            continue


def default_state_file() -> Path:
    local_app_data = os.environ.get("LOCALAPPDATA")
    if local_app_data:
        return Path(local_app_data) / "DeskPad" / "codex_worker_state.json"
    return Path.home() / ".deskpad_codex_worker_state.json"


def default_gh_cmd() -> str:
    env_gh = os.environ.get("GH_CMD", "").strip()
    if env_gh:
        return env_gh
    found = shutil.which("gh")
    if found:
        return found
    plugin_gh = (
        Path.home()
        / ".gemini"
        / "config"
        / "plugins"
        / "github"
        / "skills"
        / "github"
        / "scripts"
        / "gh.cmd"
    )
    if plugin_gh.is_file():
        return str(plugin_gh)
    return "gh"


def sanitize_branch(raw: str | None, issue_number: int, idx: int) -> str:
    tid = f"GH-{issue_number}" if issue_number > 0 else "FS-0"
    return sanitize_branch_ref(raw, tid, "codex", idx)


def parse_trusted_dispatch_comment(
    issue: dict[str, Any],
    comment: dict[str, Any],
    trusted_dispatchers: frozenset[str] = DEFAULT_TRUSTED_DISPATCHERS,
) -> dict[str, Any] | None:
    """Validates GitHub Issue labels + comment author + schema (GitHub fallback source)."""
    if str(issue.get("state", "")).lower() != "open" or "pull_request" in issue:
        return None

    labels = {
        str(lb.get("name", "")).strip().lower()
        for lb in (issue.get("labels") or [])
        if isinstance(lb, dict)
    }
    if "triage:confirmed" not in labels or "agent:codex" not in labels:
        return None

    author_login = str((comment.get("user") or {}).get("login", "")).strip().lower()
    if not author_login or author_login not in trusted_dispatchers:
        return None

    body = str(comment.get("body") or "")
    matches = _JSON_FENCE_RE.findall(body)
    if not matches:
        return None

    payload: dict[str, Any] | None = None
    for block in reversed(matches):
        try:
            obj = json.loads(block)
        except Exception:
            continue
        if isinstance(obj, dict) and obj.get("schema") == "deskpad.triage.dispatch.v1":
            payload = obj
            break
    if payload is None:
        return None

    issue_number = int(issue["number"])
    if int(payload.get("issue_number", -1)) != issue_number:
        return None

    raw_tasks = payload.get("codex_tasks")
    if not isinstance(raw_tasks, list) or not raw_tasks:
        return None

    tid = f"GH-{issue_number}"
    tasks: list[dict[str, Any]] = []
    for idx, t in enumerate(raw_tasks[:10], start=1):
        if not isinstance(t, dict):
            continue
        title = str(t.get("title", "")).strip()
        if not title:
            continue
        files = [str(f).strip() for f in (t.get("files") or []) if str(f).strip()][:12]
        tasks.append(
            {
                "title": title[:200],
                "files": files,
                "branch": sanitize_branch_ref(t.get("branch"), tid, "codex", idx),
                "acceptance": str(t.get("acceptance", "补充回归单测并通过 cargo test")).strip()[:300],
            }
        )
    if not tasks:
        return None

    has_antigravity_sibling = bool(payload.get("antigravity_tasks"))
    cid = int(comment["id"])
    return {
        "dispatch_id": f"github:{cid}",
        "channel": "github",
        "comment_id": cid,
        "comment_url": str(comment.get("html_url", "")),
        "dispatched_by": str((comment.get("user") or {}).get("login", "")),
        "task_id": tid,
        "source": "github",
        "issue_number": issue_number,
        "issue_title": str(issue.get("title", "")).strip()[:200],
        "issue_url": str(issue.get("html_url", "")),
        "mode": str(payload.get("mode", "split")),
        "severity": str(payload.get("severity", "P2")),
        "has_antigravity_sibling": has_antigravity_sibling,
        "pr_issue_ref": f"Refs #{issue_number}" if has_antigravity_sibling else f"Closes #{issue_number}",
        "tasks": tasks,
        "codex_tasks": tasks,
    }


CodexWorkerStore = AgentInboxStore


def _run_gh(gh_cmd: str, args: list[str], stdin_text: str | None = None) -> str:
    res = subprocess.run(
        [gh_cmd, *args],
        input=stdin_text,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=30,
        check=False,
    )
    if res.returncode != 0:
        raise RuntimeError(f"gh failed ({res.returncode}): {res.stderr.strip() or res.stdout.strip()}")
    return res.stdout


def fetch_pending_github_dispatches(
    repo: str,
    gh_cmd: str,
    store: AgentInboxStore,
    trusted_dispatchers: frozenset[str] = DEFAULT_TRUSTED_DISPATCHERS,
) -> list[dict[str, Any]]:
    issues_raw = _run_gh(
        gh_cmd,
        [
            "api",
            "-X",
            "GET",
            f"repos/{repo}/issues",
            "-f",
            "state=open",
            "-f",
            "labels=triage:confirmed,agent:codex",
            "-f",
            "per_page=20",
        ],
    )
    issues = json.loads(issues_raw)
    pending: list[dict[str, Any]] = []

    for issue in issues:
        if not isinstance(issue, dict) or "pull_request" in issue:
            continue
        num = int(issue["number"])
        comments_raw = _run_gh(
            gh_cmd,
            ["api", "-X", "GET", f"repos/{repo}/issues/{num}/comments", "-f", "per_page=30"],
        )
        comments = json.loads(comments_raw)
        latest_valid: dict[str, Any] | None = None
        for cm in comments:
            if not isinstance(cm, dict):
                continue
            parsed = parse_trusted_dispatch_comment(issue, cm, trusted_dispatchers)
            if parsed is not None:
                latest_valid = parsed
        if latest_valid and store.status_of(latest_valid["dispatch_id"]) is None:
            pending.append(latest_valid)
    return pending


def _feishu_creds_from_env() -> tuple[str, str, str, str]:
    app_id = (os.environ.get("CODEX_FEISHU_APP_ID") or os.environ.get("FEISHU_APP_ID") or "").strip()
    app_secret = (os.environ.get("CODEX_FEISHU_APP_SECRET") or os.environ.get("FEISHU_APP_SECRET") or "").strip()
    chat_id = os.environ.get("FEISHU_CHAT_ID", "").strip()
    trusted_app_id = (os.environ.get("TRUSTED_FEISHU_APP_ID") or os.environ.get("FEISHU_APP_ID") or app_id).strip()
    if "xxxx" in app_id or "xxxx" in app_secret or "xxxx" in chat_id:
        return "", "", "", ""
    return app_id, app_secret, chat_id, trusted_app_id


def fetch_pending_dispatches(
    source: str,
    repo: str,
    gh_cmd: str,
    store: AgentInboxStore,
    trusted_dispatchers: frozenset[str],
) -> list[dict[str, Any]]:
    app_id, app_secret, chat_id, trusted_app_id = _feishu_creds_from_env()
    use_feishu = source == "feishu" or (source == "auto" and bool(app_id and app_secret and chat_id))

    if use_feishu:
        if not (app_id and app_secret and chat_id):
            raise RuntimeError(
                "Feishu source selected, but FEISHU_APP_ID / FEISHU_APP_SECRET / FEISHU_CHAT_ID are missing. "
                "See tools/codex-worker/.env.example."
            )
        return poll_pending_feishu_dispatches(
            app_id=app_id,
            app_secret=app_secret,
            chat_id=chat_id,
            trusted_app_id=trusted_app_id,
            role="codex",
            store=store,
        )

    return fetch_pending_github_dispatches(repo, gh_cmd, store, trusted_dispatchers)


def format_codex_gui_prompt(dispatch: dict[str, Any]) -> str:
    """Formats a ready-to-use prompt for Codex GUI / Automations."""
    tasks_json = json.dumps(dispatch["codex_tasks"], ensure_ascii=False, indent=2)
    tid = dispatch.get("task_id", f"GH-{dispatch.get('issue_number', 0)}")
    origin = (
        f"飞书群派单消息 `{dispatch['dispatch_id']}`"
        if dispatch.get("channel") == "feishu"
        else f"GitHub 派单记录 {dispatch.get('comment_url', '')}"
    )
    issue_line = f"\n- 关联 Issue：{dispatch['issue_url']}" if dispatch.get("issue_url") else ""
    return (
        f"请阅读仓库根目录 `AGENTS.md` 与 `.agents/skills/codex-task-claim/SKILL.md`，"
        f"严格按规范完成已人工二次确认分配给 Codex 的 DeskPad 任务 `[{tid}]`。\n\n"
        f"- 派单来源：{origin}{issue_line}\n"
        f"- PR 关联写法：`{dispatch['pr_issue_ref']}`\n\n"
        f"分配给 Codex 的子任务（请只修改下面任务涉及的文件，不要改动分给 Antigravity 的模块）：\n"
        f"```json\n{tasks_json}\n```\n\n"
        f"完成后请确认 `cargo check --workspace --tests`（零警告）和 `cargo test --workspace -- --test-threads=1` 全部通过，"
        f"推送独立特性分支并创建 PR，最后运行：\n"
        f"`python tools/codex-worker/claim_tasks.py --mark-done {dispatch['dispatch_id']} --pr-url <你的PR链接> --post-done`\n"
    )


def _copy_to_windows_clipboard(text: str) -> None:
    if os.name != "nt":
        return
    try:
        subprocess.run(["clip.exe"], input=text, text=True, encoding="utf-16le", check=False, timeout=5)
    except Exception:
        pass


def main() -> int:
    load_simple_env_files()

    parser = argparse.ArgumentParser(description="Feishu-first anti-spoof Codex GUI/CLI task claimer.")
    parser.add_argument("--source", choices=("auto", "feishu", "github"), default="auto")
    parser.add_argument("--repo", default=os.environ.get("GITHUB_REPO", DEFAULT_REPO))
    parser.add_argument(
        "--trusted-dispatchers",
        default=os.environ.get("TRUSTED_DISPATCHERS", "LukeNcCode"),
        help="Comma-separated GitHub logins allowed to author GitHub fallback dispatches",
    )
    parser.add_argument("--state-file", type=Path, default=default_state_file())
    parser.add_argument("--check", action="store_true", help="Print pending verified Codex dispatches as JSON")
    parser.add_argument("--prompt", action="store_true", help="Print ready-to-use Codex GUI prompt for latest task")
    parser.add_argument("--claim", default="", help="Mark a specific dispatch_id (e.g. feishu:om_xxx) as claimed")
    parser.add_argument("--post-ack", action="store_true", help="Post claim acknowledgment back to Feishu/GitHub")
    parser.add_argument("--mark-done", default="", help="Mark a dispatch_id as completed")
    parser.add_argument("--pr-url", default="", help="PR URL recorded with --mark-done")
    parser.add_argument("--post-done", action="store_true", help="Post PR completion notice back to Feishu group")
    parser.add_argument("--watch", action="store_true", help="Continuously watch Feishu/GitHub for new confirmed dispatches")
    parser.add_argument("--interval", type=int, default=30, help="Polling interval in seconds for --watch")
    args = parser.parse_args()

    trusted = frozenset(x.strip().lower() for x in args.trusted_dispatchers.split(",") if x.strip())
    gh_cmd = default_gh_cmd()
    store = AgentInboxStore(args.state_file)
    app_id, app_secret, chat_id, _ = _feishu_creds_from_env()

    if args.mark_done:
        rec = store.mark_done(args.mark_done, pr_url=args.pr_url)
        if args.post_done and app_id and app_secret and chat_id:
            tid = rec.get("task_id") or args.mark_done
            pr_part = f"，PR：{args.pr_url}" if args.pr_url else ""
            send_feishu_group_text(app_id, app_secret, chat_id, f"🎉 **Codex 已完成派单** [{tid}]{pr_part}")
        print(f"Marked dispatch {args.mark_done} as done.")
        return 0

    if args.claim:
        pending = fetch_pending_dispatches(args.source, args.repo, gh_cmd, store, trusted)
        target = next(
            (d for d in pending if d["dispatch_id"] == args.claim or str(d.get("comment_id", "")) == args.claim),
            None,
        )
        if target is None:
            print(f"Dispatch {args.claim} not found in pending verified queue.", file=sys.stderr)
            return 1
        if not store.mark_claimed(target):
            print(f"Dispatch {target['dispatch_id']} was already claimed.")
            return 0
        if args.post_ack:
            branches = ", ".join(f"`{t['branch']}`" for t in target["codex_tasks"])
            tid = target["task_id"]
            if target.get("channel") == "feishu" and app_id and app_secret and chat_id:
                send_feishu_group_text(
                    app_id,
                    app_secret,
                    chat_id,
                    f"🧠 **Codex 已上线签收派单** [{tid}]，正在独立分支 {branches} 按 TDD 开发。",
                )
            elif target.get("channel") == "github" and target.get("issue_number", 0) > 0:
                ack_body = f"🧠 **Codex 已认领任务**（派单 `{target['dispatch_id']}`），正在独立分支 {branches} 按 TDD 开发。"
                _run_gh(
                    gh_cmd,
                    [
                        "api",
                        "-X",
                        "POST",
                        f"repos/{args.repo}/issues/{target['issue_number']}/comments",
                        "--input",
                        "-",
                    ],
                    stdin_text=json.dumps({"body": ack_body}, ensure_ascii=False),
                )
        print(json.dumps(target, ensure_ascii=False, indent=2))
        return 0

    if args.watch:
        inbox_dir = Path.cwd() / ".codex_inbox"
        inbox_dir.mkdir(exist_ok=True)
        print(f"[codex-worker] Watching source={args.source} every {args.interval}s (offline catch-up enabled)...")
        while True:
            try:
                pending = fetch_pending_dispatches(args.source, args.repo, gh_cmd, store, trusted)
                for d in pending:
                    prompt_text = format_codex_gui_prompt(d)
                    safe_did = re.sub(r"[^a-zA-Z0-9_-]", "_", d["dispatch_id"])
                    out_file = inbox_dir / f"{d['task_id']}_{safe_did}.md"
                    out_file.write_text(prompt_text, encoding="utf-8")
                    _copy_to_windows_clipboard(prompt_text)
                    print(
                        f"\n[NEW CODEX TASK] [{d['task_id']}] {d['issue_title']}\n"
                        f"  Dispatch ID: {d['dispatch_id']} ({d['channel']})\n"
                        f"  Prompt File: {out_file}\n"
                        f"  -> Prompt copied to clipboard! Paste into Codex GUI.\n"
                    )
                    store.mark_claimed(d)
                    if d.get("channel") == "feishu" and app_id and app_secret and chat_id:
                        branches = ", ".join(f"`{t['branch']}`" for t in d["codex_tasks"])
                        send_feishu_group_text(
                            app_id,
                            app_secret,
                            chat_id,
                            f"🧠 **Codex 已上线签收派单** [{d['task_id']}]，正在独立分支 {branches} 准备开发。",
                        )
            except Exception as exc:
                print(f"[codex-worker] Poll error: {exc}", file=sys.stderr)
            time.sleep(max(10, args.interval))

    pending = fetch_pending_dispatches(args.source, args.repo, gh_cmd, store, trusted)
    if not pending:
        print("NO_PENDING_TASKS")
        return 0
    if args.prompt:
        print(format_codex_gui_prompt(pending[0]))
        return 0
    print(json.dumps(pending, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
