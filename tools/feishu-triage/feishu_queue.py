#!/usr/bin/env python3
"""Unified, anti-spoof Feishu group dispatch queue consumer (pure Python stdlib).

Shared by BOTH:
- Antigravity local Sidecar (`role="antigravity"`)
- Collaborator Codex GUI/CLI worker (`role="codex"`)

Because Feishu persists group chat history server-side, ANY agent that was offline
when a human clicked "同意并飞书派单" automatically catches up on startup as soon as
it comes back online, while idempotently tracking claimed `message_id`s locally!

Security invariants:
- ONLY accepts Feishu messages where `sender.sender_type == "app"` AND
  `sender.id == trusted_app_id` (impossible for humans or other bots to spoof!).
- Validates `deskpad.triage.dispatch.v1` schema and sanitizes every branch name.
"""

from __future__ import annotations

import json
import os
import re
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

_JSON_FENCE_RE = re.compile(r"```json\s*(\{.*?\})\s*```", re.DOTALL)
_SAFE_BRANCH_RE = re.compile(r"^[a-z0-9][a-z0-9/_-]{2,78}[a-z0-9]$")


def sanitize_branch_ref(raw: str | None, task_id: str, role: str, idx: int) -> str:
    slug = task_id.lower().replace("gh-", "issue-")
    fallback = f"fix/{slug}-{role}-{idx}"
    raw_s = (raw or "").strip()
    if not raw_s or ".." in raw_s or any(ch in raw_s for ch in ";|&$`\\~^:?*[]@{}"):
        return fallback
    cand = raw_s.lower().replace(" ", "-")
    cand = re.sub(r"[^a-z0-9/_-]", "-", cand)
    cand = re.sub(r"-{2,}", "-", cand).strip("-/")
    if not cand or cand in ("main", "master") or not _SAFE_BRANCH_RE.match(cand):
        return fallback
    return cand


def _http_json(
    method: str,
    url: str,
    payload: dict[str, Any] | None = None,
    headers: dict[str, str] | None = None,
    timeout: int = 20,
) -> dict[str, Any]:
    data = json.dumps(payload, ensure_ascii=False).encode("utf-8") if payload is not None else None
    req_headers = {"Content-Type": "application/json; charset=utf-8"}
    if headers:
        req_headers.update(headers)
    req = urllib.request.Request(url, data=data, headers=req_headers, method=method)
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        raw = resp.read().decode("utf-8", errors="replace")
        return json.loads(raw) if raw else {}


def fetch_feishu_tenant_token(app_id: str, app_secret: str) -> str:
    resp = _http_json(
        "POST",
        "https://open.feishu.cn/open-apis/auth/v3/tenant_access_token/internal",
        {"app_id": app_id, "app_secret": app_secret},
    )
    if resp.get("code") != 0 or not resp.get("tenant_access_token"):
        raise RuntimeError(f"Feishu token failed: code={resp.get('code')} msg={resp.get('msg')}")
    return str(resp["tenant_access_token"])


def list_feishu_group_messages(
    app_id: str,
    app_secret: str,
    chat_id: str,
    page_size: int = 30,
    lookback_seconds: int = 7 * 86400,
) -> list[dict[str, Any]]:
    """Fetches recent group chat messages (requires app scope `im:message.group_msg`)."""
    token = fetch_feishu_tenant_token(app_id, app_secret)
    params: dict[str, str] = {
        "container_id_type": "chat",
        "container_id": chat_id,
        "sort_type": "ByCreateTimeDesc",
        "page_size": str(max(1, min(50, page_size))),
    }
    if lookback_seconds > 0:
        params["start_time"] = str(int(time.time()) - lookback_seconds)
    url = f"https://open.feishu.cn/open-apis/im/v1/messages?{urllib.parse.urlencode(params)}"
    resp = _http_json("GET", url, headers={"Authorization": f"Bearer {token}"})
    if resp.get("code") != 0:
        raise RuntimeError(f"Feishu list messages failed: code={resp.get('code')} msg={resp.get('msg')}")
    return list((resp.get("data") or {}).get("items") or [])


def send_feishu_group_text(app_id: str, app_secret: str, chat_id: str, text: str) -> str:
    token = fetch_feishu_tenant_token(app_id, app_secret)
    resp = _http_json(
        "POST",
        "https://open.feishu.cn/open-apis/im/v1/messages?receive_id_type=chat_id",
        {
            "receive_id": chat_id,
            "msg_type": "text",
            "content": json.dumps({"text": text}, ensure_ascii=False),
        },
        headers={"Authorization": f"Bearer {token}"},
    )
    if resp.get("code") != 0:
        raise RuntimeError(f"Feishu send_text failed: code={resp.get('code')} msg={resp.get('msg')}")
    return str((resp.get("data") or {}).get("message_id", ""))


def parse_trusted_feishu_dispatch_message(
    msg: dict[str, Any],
    trusted_app_id: str,
    role: str,
) -> dict[str, Any] | None:
    """Validates a Feishu group message for `role` (`antigravity` or `codex`).

    Strictly rejects any message NOT sent by the trusted DeskPad Feishu Bot App
    (`sender_type == "app"` and `sender.id == trusted_app_id`), making human or
    third-party bot forgery in the group chat mathematically impossible.
    """
    if role not in ("antigravity", "codex"):
        raise ValueError(f"Unsupported role: {role}")
    if not trusted_app_id:
        return None
    if msg.get("deleted") is True:
        return None
    if str(msg.get("msg_type", "")).lower() != "text":
        return None

    sender = msg.get("sender") or {}
    if str(sender.get("sender_type", "")).lower() != "app":
        return None
    if str(sender.get("id", "")).strip() != trusted_app_id.strip():
        return None

    body = msg.get("body") or {}
    content_raw = body.get("content")
    if not isinstance(content_raw, str):
        return None
    try:
        content_obj = json.loads(content_raw)
    except Exception:
        return None
    text = str(content_obj.get("text") or "")

    matches = _JSON_FENCE_RE.findall(text)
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

    task_field = "antigravity_tasks" if role == "antigravity" else "codex_tasks"
    raw_tasks = payload.get(task_field)
    if not isinstance(raw_tasks, list) or not raw_tasks:
        return None

    task_id = str(payload.get("task_id") or "").strip().upper()
    issue_number = int(payload.get("issue_number", 0) or 0)
    if not task_id:
        task_id = f"GH-{issue_number}" if issue_number > 0 else "FS-0"

    tasks: list[dict[str, Any]] = []
    for idx, item in enumerate(raw_tasks[:10], start=1):
        if not isinstance(item, dict):
            continue
        title = str(item.get("title", "")).strip()
        if not title:
            continue
        files = [str(f).strip() for f in (item.get("files") or []) if str(f).strip()][:12]
        tasks.append(
            {
                "title": title[:200],
                "files": files,
                "branch": sanitize_branch_ref(item.get("branch"), task_id, role, idx),
                "acceptance": str(item.get("acceptance", "补充回归单测并通过 cargo test")).strip()[:300],
            }
        )
    if not tasks:
        return None

    message_id = str(msg.get("message_id", "")).strip()
    if not message_id:
        return None

    other_field = "codex_tasks" if role == "antigravity" else "antigravity_tasks"
    has_sibling = bool(payload.get(other_field))
    source = str(payload.get("source", "github" if issue_number > 0 else "feishu"))
    pr_ref = str(payload.get("pr_issue_ref") or "").strip()
    if not pr_ref:
        if source == "github" and issue_number > 0:
            pr_ref = f"Refs #{issue_number}" if has_sibling else f"Closes #{issue_number}"
        else:
            pr_ref = f"Feishu Task {task_id}"

    return {
        "dispatch_id": f"feishu:{message_id}",
        "channel": "feishu",
        "message_id": message_id,
        "create_time": str(msg.get("create_time", "")),
        "role": role,
        "repo": str(payload.get("repo", "")),
        "source": source,
        "task_id": task_id,
        "issue_number": issue_number,
        "issue_title": str(payload.get("issue_title") or payload.get("summary") or task_id).strip()[:200],
        "issue_url": str(payload.get("issue_url", "")),
        "summary": str(payload.get("summary", "")),
        "root_cause": str(payload.get("root_cause", "")),
        "mode": str(payload.get("mode", "split")),
        "severity": str(payload.get("severity", "P2")),
        "approved_by": str(payload.get("approved_by", "")),
        "pr_issue_ref": pr_ref,
        "tasks": tasks,
        "codex_tasks": tasks if role == "codex" else list(payload.get("codex_tasks") or []),
        "antigravity_tasks": tasks if role == "antigravity" else list(payload.get("antigravity_tasks") or []),
    }


class AgentInboxStore:
    """Atomic JSON store tracking claimed / done `dispatch_id`s per agent role."""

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

    def status_of(self, dispatch_id: str) -> str | None:
        self._load()
        rec = self._data.get(str(dispatch_id))
        return str(rec.get("status")) if isinstance(rec, dict) else None

    def mark_claimed(self, dispatch: dict[str, Any]) -> bool:
        self._load()
        key = str(dispatch["dispatch_id"])
        if key in self._data and self._data[key].get("status") in ("claimed", "done"):
            return False
        self._data[key] = {
            "status": "claimed",
            "task_id": dispatch.get("task_id", ""),
            "issue_number": dispatch.get("issue_number", 0),
            "channel": dispatch.get("channel", "feishu"),
            "claimed_at": time.time(),
            "branches": [t["branch"] for t in (dispatch.get("tasks") or [])],
        }
        self._save()
        return True

    def mark_done(self, dispatch_id: str, pr_url: str = "") -> dict[str, Any]:
        self._load()
        key = str(dispatch_id)
        rec = self._data.get(key) or {}
        rec["status"] = "done"
        rec["done_at"] = time.time()
        if pr_url:
            rec["pr_url"] = pr_url
        self._data[key] = rec
        self._save()
        return rec

    def get_record(self, dispatch_id: str) -> dict[str, Any] | None:
        self._load()
        rec = self._data.get(str(dispatch_id))
        return dict(rec) if isinstance(rec, dict) else None


def poll_pending_feishu_dispatches(
    app_id: str,
    app_secret: str,
    chat_id: str,
    trusted_app_id: str,
    role: str,
    store: AgentInboxStore,
    page_size: int = 30,
    lookback_seconds: int = 7 * 86400,
) -> list[dict[str, Any]]:
    """Lists all unclaimed, verified Feishu group dispatches for `role` (oldest first)."""
    items = list_feishu_group_messages(
        app_id=app_id,
        app_secret=app_secret,
        chat_id=chat_id,
        page_size=page_size,
        lookback_seconds=lookback_seconds,
    )
    pending: list[dict[str, Any]] = []
    for msg in reversed(items):
        if not isinstance(msg, dict):
            continue
        parsed = parse_trusted_feishu_dispatch_message(msg, trusted_app_id=trusted_app_id, role=role)
        if parsed and store.status_of(parsed["dispatch_id"]) is None:
            pending.append(parsed)
    return pending


def _extract_trusted_bot_json_payload(
    msg: dict[str, Any],
    trusted_app_id: str,
    expected_schema: str,
) -> tuple[str, dict[str, Any]] | None:
    """Extracts the latest fenced JSON object matching `expected_schema` ONLY from `trusted_app_id`."""
    if not trusted_app_id:
        return None
    if msg.get("deleted") is True:
        return None
    if str(msg.get("msg_type", "")).lower() != "text":
        return None

    sender = msg.get("sender") or {}
    if str(sender.get("sender_type", "")).lower() != "app":
        return None
    if str(sender.get("id", "")).strip() != trusted_app_id.strip():
        return None

    body = msg.get("body") or {}
    content_raw = body.get("content")
    if not isinstance(content_raw, str):
        return None
    try:
        content_obj = json.loads(content_raw)
    except Exception:
        return None
    text = str(content_obj.get("text") or "")

    matches = _JSON_FENCE_RE.findall(text)
    if not matches:
        return None
    message_id = str(msg.get("message_id", "")).strip()
    if not message_id:
        return None

    for block in reversed(matches):
        try:
            obj = json.loads(block)
        except Exception:
            continue
        if isinstance(obj, dict) and obj.get("schema") == expected_schema:
            return message_id, obj
    return None


def parse_trusted_pr_review_request_message(
    msg: dict[str, Any],
    trusted_app_id: str,
    target_agent: str = "codex",
) -> dict[str, Any] | None:
    """Validates a `deskpad.pr_review.request.v1` message sent by the main DeskPad bot."""
    extracted = _extract_trusted_bot_json_payload(msg, trusted_app_id, "deskpad.pr_review.request.v1")
    if extracted is None:
        return None
    message_id, payload = extracted
    if str(payload.get("target_agent", "")).strip().lower() != target_agent.strip().lower():
        return None
    try:
        pr_number = int(payload.get("pr_number", 0))
    except (TypeError, ValueError):
        return None
    if pr_number <= 0:
        return None
    return {
        "dispatch_id": f"pr_review_req:{message_id}",
        "channel": "feishu",
        "message_id": message_id,
        "task_id": f"PR-{pr_number}",
        "issue_number": pr_number,
        "pr_number": pr_number,
        "repo": str(payload.get("repo", "")).strip() or "LukeNcCode/DeskPad",
        "head_sha": str(payload.get("head_sha", "")).strip(),
        "requested_by": str(payload.get("requested_by", "")).strip(),
        "card_message_id": str(payload.get("card_message_id", "")).strip(),
        "target_agent": target_agent.strip().lower(),
        "tasks": [],
    }


def poll_pending_codex_pr_reviews(
    app_id: str,
    app_secret: str,
    chat_id: str,
    trusted_app_id: str,
    store: AgentInboxStore,
    page_size: int = 30,
    lookback_seconds: int = 7 * 86400,
) -> list[dict[str, Any]]:
    """Lists all unclaimed, verified PR review requests routed to Codex (oldest first)."""
    items = list_feishu_group_messages(
        app_id=app_id,
        app_secret=app_secret,
        chat_id=chat_id,
        page_size=page_size,
        lookback_seconds=lookback_seconds,
    )
    pending: list[dict[str, Any]] = []
    for msg in reversed(items):
        if not isinstance(msg, dict):
            continue
        parsed = parse_trusted_pr_review_request_message(msg, trusted_app_id=trusted_app_id, target_agent="codex")
        if parsed and store.status_of(parsed["dispatch_id"]) is None:
            pending.append(parsed)
    return pending


def parse_trusted_pr_review_result_message(
    msg: dict[str, Any],
    trusted_codex_app_id: str,
) -> dict[str, Any] | None:
    """Validates a `deskpad.pr_review.result.v1` message sent by the trusted Codex listener bot."""
    extracted = _extract_trusted_bot_json_payload(msg, trusted_codex_app_id, "deskpad.pr_review.result.v1")
    if extracted is None:
        return None
    message_id, payload = extracted
    try:
        pr_number = int(payload.get("pr_number", 0))
    except (TypeError, ValueError):
        return None
    if pr_number <= 0:
        return None
    status = str(payload.get("status", "ok")).strip().lower()
    if status not in ("ok", "error"):
        status = "ok"
    return {
        "dispatch_id": f"pr_review_res:{message_id}",
        "channel": "feishu",
        "message_id": message_id,
        "task_id": f"PR-{pr_number}",
        "issue_number": pr_number,
        "pr_number": pr_number,
        "repo": str(payload.get("repo", "")).strip() or "LukeNcCode/DeskPad",
        "title": str(payload.get("title", "")).strip(),
        "author": str(payload.get("author", "")).strip(),
        "head_ref": str(payload.get("head_ref", "")).strip(),
        "base_ref": str(payload.get("base_ref", "main")).strip() or "main",
        "head_sha": str(payload.get("head_sha", "")).strip(),
        "html_url": str(payload.get("html_url", "")).strip(),
        "reviewer_agent": str(payload.get("reviewer_agent", "Codex")).strip() or "Codex",
        "request_dispatch_id": str(payload.get("request_dispatch_id", "")).strip(),
        "status": status,
        "error": str(payload.get("error", "")).strip(),
        "review": payload.get("review") if isinstance(payload.get("review"), dict) else None,
        "tasks": [],
    }


def poll_pending_pr_review_results(
    app_id: str,
    app_secret: str,
    chat_id: str,
    trusted_codex_app_id: str,
    store: AgentInboxStore,
    page_size: int = 30,
    lookback_seconds: int = 7 * 86400,
) -> list[dict[str, Any]]:
    """Lists all unclaimed, verified Codex PR review results posted to the Feishu group."""
    if not trusted_codex_app_id:
        return []
    items = list_feishu_group_messages(
        app_id=app_id,
        app_secret=app_secret,
        chat_id=chat_id,
        page_size=page_size,
        lookback_seconds=lookback_seconds,
    )
    pending: list[dict[str, Any]] = []
    for msg in reversed(items):
        if not isinstance(msg, dict):
            continue
        parsed = parse_trusted_pr_review_result_message(msg, trusted_codex_app_id=trusted_codex_app_id)
        if parsed and store.status_of(parsed["dispatch_id"]) is None:
            pending.append(parsed)
    return pending
