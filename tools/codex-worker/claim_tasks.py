#!/usr/bin/env python3
"""Security-hardened GitHub dispatch reader & claimer for Codex GUI / CLI collaborators.

Pure Python 3 standard library (zero pip installs required!).
Only accepts dispatch payloads that pass ALL trust checks:
1. Issue is OPEN and carries BOTH `triage:confirmed` AND `agent:codex` labels.
2. Comment author is in TRUSTED_DISPATCHERS (default: `LukeNcCode` — repo Owner).
3. Comment embeds a valid `deskpad.triage.dispatch.v1` JSON payload with non-empty `codex_tasks`.
4. All branch names are sanitized (never `main`/`master`, no path traversal or shell chars).
5. Claim/done states are persisted atomically in `%LOCALAPPDATA%\\DeskPad\\codex_worker_state.json`.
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

DEFAULT_REPO = "LukeNcCode/DeskPad"
DEFAULT_TRUSTED_DISPATCHERS = frozenset({"lukenccode"})
_JSON_FENCE_RE = re.compile(r"```json\s*(\{.*?\})\s*```", re.DOTALL)
_SAFE_BRANCH_RE = re.compile(r"^[a-z0-9][a-z0-9/_-]{2,78}[a-z0-9]$")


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
    fallback = f"fix/issue-{issue_number}-codex-{idx}"
    raw_s = (raw or "").strip()
    if not raw_s or ".." in raw_s or any(ch in raw_s for ch in ";|&$`\\~^:?*[]@{}"):
        return fallback
    cand = raw_s.lower().replace(" ", "-")
    cand = re.sub(r"[^a-z0-9/_-]", "-", cand)
    cand = re.sub(r"-{2,}", "-", cand).strip("-/")
    if not cand or cand in ("main", "master") or not _SAFE_BRANCH_RE.match(cand):
        return fallback
    return cand


def parse_trusted_dispatch_comment(
    issue: dict[str, Any],
    comment: dict[str, Any],
    trusted_dispatchers: frozenset[str] = DEFAULT_TRUSTED_DISPATCHERS,
) -> dict[str, Any] | None:
    """Validates issue labels + comment author + schema; returns normalized dispatch or None."""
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
                "branch": sanitize_branch(t.get("branch"), issue_number, idx),
                "acceptance": str(t.get("acceptance", "补充回归单测并通过 cargo test")).strip()[:300],
            }
        )
    if not tasks:
        return None

    has_antigravity_sibling = bool(payload.get("antigravity_tasks"))
    return {
        "comment_id": int(comment["id"]),
        "comment_url": str(comment.get("html_url", "")),
        "dispatched_by": str((comment.get("user") or {}).get("login", "")),
        "issue_number": issue_number,
        "issue_title": str(issue.get("title", "")).strip()[:200],
        "issue_url": str(issue.get("html_url", "")),
        "mode": str(payload.get("mode", "split")),
        "severity": str(payload.get("severity", "P2")),
        "has_antigravity_sibling": has_antigravity_sibling,
        "pr_issue_ref": f"Refs #{issue_number}" if has_antigravity_sibling else f"Closes #{issue_number}",
        "codex_tasks": tasks,
    }


class CodexWorkerStore:
    """Atomic JSON store tracking claimed / done dispatch comment IDs."""

    def __init__(self, state_file: Path) -> None:
        self.state_file = state_file
        self.state_file.parent.mkdir(parents=True, exist_ok=True)
        self._data: dict[str, dict[str, Any]] = {}
        self._load()

    def _load(self) -> None:
        if not self.state_file.is_file():
            return
        try:
            raw = json.loads(self.state_file.read_text(encoding="utf-8"))
            if isinstance(raw, dict):
                self._data = raw
        except Exception:
            self._data = {}

    def _save(self) -> None:
        tmp = self.state_file.with_suffix(f".tmp.{os.getpid()}")
        tmp.write_text(json.dumps(self._data, ensure_ascii=False, indent=2), encoding="utf-8")
        os.replace(tmp, self.state_file)

    def status_of(self, comment_id: int) -> str | None:
        self._load()
        rec = self._data.get(str(comment_id))
        return str(rec.get("status")) if isinstance(rec, dict) else None

    def mark_claimed(self, dispatch: dict[str, Any]) -> bool:
        self._load()
        key = str(dispatch["comment_id"])
        if key in self._data and self._data[key].get("status") in ("claimed", "done"):
            return False
        self._data[key] = {
            "status": "claimed",
            "issue_number": dispatch["issue_number"],
            "claimed_at": time.time(),
            "branches": [t["branch"] for t in dispatch["codex_tasks"]],
        }
        self._save()
        return True

    def mark_done(self, comment_id: int, pr_url: str = "") -> None:
        self._load()
        key = str(comment_id)
        rec = self._data.get(key) or {}
        rec["status"] = "done"
        rec["done_at"] = time.time()
        if pr_url:
            rec["pr_url"] = pr_url
        self._data[key] = rec
        self._save()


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


def fetch_pending_dispatches(
    repo: str,
    gh_cmd: str,
    store: CodexWorkerStore,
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
        # Pick the latest trusted dispatch comment on this issue.
        latest_valid: dict[str, Any] | None = None
        for cm in comments:
            if not isinstance(cm, dict):
                continue
            parsed = parse_trusted_dispatch_comment(issue, cm, trusted_dispatchers)
            if parsed is not None:
                latest_valid = parsed
        if latest_valid and store.status_of(latest_valid["comment_id"]) is None:
            pending.append(latest_valid)
    return pending


def format_codex_gui_prompt(dispatch: dict[str, Any]) -> str:
    """Formats a clean, ready-to-paste or Automation-consumable prompt for Codex GUI."""
    tasks_json = json.dumps(dispatch["codex_tasks"], ensure_ascii=False, indent=2)
    return (
        f"请阅读仓库根目录 `AGENTS.md` 与 `.agents/skills/codex-task-claim/SKILL.md`，"
        f"严格按规范完成已人工确认分配给 Codex 的 DeskPad Issue #{dispatch['issue_number']} 子任务。\n\n"
        f"- 原 Issue：{dispatch['issue_url']}\n"
        f"- 派单记录：{dispatch['comment_url']}（由 @{dispatch['dispatched_by']} 确认派发）\n"
        f"- PR 关联写法：`{dispatch['pr_issue_ref']}`\n\n"
        f"分配给 Codex 的子任务（请只修改下面任务涉及的文件，不要改动分给 Antigravity 的模块）：\n"
        f"```json\n{tasks_json}\n```\n\n"
        f"完成后请确认 `cargo check --workspace --tests`（零警告）和 `cargo test --workspace -- --test-threads=1` 全部通过，"
        f"推送独立特性分支并创建 PR，最后运行：\n"
        f"`python tools/codex-worker/claim_tasks.py --mark-done {dispatch['comment_id']} --pr-url <你的PR链接>`\n"
    )


def _copy_to_windows_clipboard(text: str) -> None:
    if os.name != "nt":
        return
    try:
        subprocess.run(["clip.exe"], input=text, text=True, encoding="utf-16le", check=False, timeout=5)
    except Exception:
        pass


def main() -> int:
    parser = argparse.ArgumentParser(description="Secure Codex GUI/CLI task claimer for DeskPad.")
    parser.add_argument("--repo", default=os.environ.get("GITHUB_REPO", DEFAULT_REPO))
    parser.add_argument(
        "--trusted-dispatchers",
        default=os.environ.get("TRUSTED_DISPATCHERS", "LukeNcCode"),
        help="Comma-separated GitHub logins allowed to author dispatch comments",
    )
    parser.add_argument("--state-file", type=Path, default=default_state_file())
    parser.add_argument("--check", action="store_true", help="Print pending verified Codex dispatches as JSON")
    parser.add_argument("--prompt", action="store_true", help="Print ready-to-use Codex GUI prompt for latest task")
    parser.add_argument("--claim", type=int, default=0, help="Mark a specific dispatch comment_id as claimed")
    parser.add_argument("--post-ack", action="store_true", help="Post an acknowledgment comment on GitHub when claiming")
    parser.add_argument("--mark-done", type=int, default=0, help="Mark a dispatch comment_id as completed")
    parser.add_argument("--pr-url", default="", help="Optional PR URL recorded with --mark-done")
    parser.add_argument("--watch", action="store_true", help="Continuously watch for new confirmed Codex dispatches")
    parser.add_argument("--interval", type=int, default=30, help="Polling interval in seconds for --watch")
    args = parser.parse_args()

    trusted = frozenset(x.strip().lower() for x in args.trusted_dispatchers.split(",") if x.strip())
    gh_cmd = default_gh_cmd()
    store = CodexWorkerStore(args.state_file)

    if args.mark_done > 0:
        store.mark_done(args.mark_done, pr_url=args.pr_url)
        print(f"Marked dispatch comment {args.mark_done} as done.")
        return 0

    if args.claim > 0:
        pending = fetch_pending_dispatches(args.repo, gh_cmd, store, trusted)
        target = next((d for d in pending if d["comment_id"] == args.claim), None)
        if target is None:
            print(f"Dispatch comment {args.claim} not found in pending verified queue.", file=sys.stderr)
            return 1
        if not store.mark_claimed(target):
            print(f"Dispatch comment {args.claim} was already claimed.")
            return 0
        if args.post_ack:
            branches = ", ".join(f"`{t['branch']}`" for t in target["codex_tasks"])
            ack_body = f"🧠 **Codex 已认领任务**（派单 `#{args.claim}`），正在独立分支 {branches} 按 TDD 开发。"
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
        print(f"[codex-worker] Watching {args.repo} every {args.interval}s (trusted={sorted(trusted)})...")
        while True:
            try:
                pending = fetch_pending_dispatches(args.repo, gh_cmd, store, trusted)
                for d in pending:
                    prompt_text = format_codex_gui_prompt(d)
                    out_file = inbox_dir / f"issue_{d['issue_number']}_comment_{d['comment_id']}.md"
                    out_file.write_text(prompt_text, encoding="utf-8")
                    _copy_to_windows_clipboard(prompt_text)
                    print(
                        f"\n[NEW CODEX TASK] Issue #{d['issue_number']}: {d['issue_title']}\n"
                        f"  Comment ID : {d['comment_id']}\n"
                        f"  Prompt File: {out_file}\n"
                        f"  -> Prompt copied to clipboard! Paste into Codex GUI (or let Codex Automation claim it).\n"
                    )
                    store.mark_claimed(d)
            except Exception as exc:
                print(f"[codex-worker] Poll error: {exc}", file=sys.stderr)
            time.sleep(max(10, args.interval))

    # Default / --check / --prompt
    pending = fetch_pending_dispatches(args.repo, gh_cmd, store, trusted)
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
