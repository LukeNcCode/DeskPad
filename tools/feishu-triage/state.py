#!/usr/bin/env python3
"""Atomic, idempotent state machine for Issue triage -> confirm -> dispatch."""

from __future__ import annotations

import dataclasses
import json
import os
import re
import threading
import time
from pathlib import Path
from typing import Any

VALID_STATUSES = frozenset(
    {"quarantined", "triaging", "awaiting_confirm", "dispatched", "ignored", "failed"}
)
VALID_MODES = frozenset({"split", "antigravity_only", "codex_only"})
VALID_VERDICTS = frozenset(
    {"confirmed_bug", "feature_request", "partial", "cannot_reproduce", "duplicate", "invalid"}
)
_SAFE_BRANCH_RE = re.compile(r"^[a-z0-9][a-z0-9/_-]{2,78}[a-z0-9]$")


def sanitize_branch_name(raw: str | None, issue_number: int, suffix: str) -> str:
    """Guarantees generated branch names are safe git ref names and NEVER `main`."""
    safe_suf = re.sub(r"[^a-z0-9-]", "-", suffix.lower()).strip("-") or "task"
    fallback = f"fix/issue-{issue_number}-{safe_suf}"
    raw_s = (raw or "").strip()
    if not raw_s or ".." in raw_s or any(ch in raw_s for ch in ";|&$`\\~^:?*[]@{}"):
        return fallback
    cand = raw_s.lower().replace(" ", "-")
    cand = re.sub(r"[^a-z0-9/_-]", "-", cand)
    cand = re.sub(r"-{2,}", "-", cand).strip("-/")
    if not cand or cand in ("main", "master") or not _SAFE_BRANCH_RE.match(cand):
        return fallback
    return cand


def validate_and_normalize_plan(raw: dict[str, Any], issue_number: int) -> dict[str, Any]:
    """Validates a structured triage plan JSON produced by Antigravity."""
    if not isinstance(raw, dict):
        raise ValueError("Plan payload must be a JSON object.")

    verdict = str(raw.get("verdict", "confirmed_bug")).strip().lower()
    if verdict not in VALID_VERDICTS:
        verdict = "confirmed_bug"

    severity = str(raw.get("severity", "P2")).strip().upper()
    if severity not in ("P0", "P1", "P2", "P3"):
        severity = "P2"

    summary = str(raw.get("summary", "")).strip()
    if not summary:
        raise ValueError("Plan `summary` must not be empty.")

    root_cause = str(raw.get("root_cause", "待进一步定位")).strip()
    affected_modules = [
        str(m).strip()
        for m in (raw.get("affected_modules") or [])
        if str(m).strip()
    ][:12]

    def _norm_tasks(items: Any, default_prefix: str) -> list[dict[str, Any]]:
        out: list[dict[str, Any]] = []
        if not isinstance(items, list):
            return out
        for idx, item in enumerate(items[:10], start=1):
            if not isinstance(item, dict):
                continue
            title = str(item.get("title", "")).strip()
            if not title:
                continue
            files = [str(f).strip() for f in (item.get("files") or []) if str(f).strip()][:12]
            branch = sanitize_branch_name(
                item.get("branch"),
                issue_number=issue_number,
                suffix=f"{default_prefix}-{idx}",
            )
            acceptance = str(item.get("acceptance", "补充回归单元测试并通过全量 cargo test")).strip()
            out.append(
                {
                    "title": title[:200],
                    "files": files,
                    "branch": branch,
                    "acceptance": acceptance[:300],
                }
            )
        return out

    ag_tasks = _norm_tasks(raw.get("antigravity_tasks"), "ag")
    cx_tasks = _norm_tasks(raw.get("codex_tasks"), "codex")
    notes = str(raw.get("notes", "")).strip()[:500]

    return {
        "verdict": verdict,
        "severity": severity,
        "summary": summary[:400],
        "root_cause": root_cause[:600],
        "affected_modules": affected_modules,
        "antigravity_tasks": ag_tasks,
        "codex_tasks": cx_tasks,
        "notes": notes,
    }


def resolve_effective_tasks(
    plan: dict[str, Any],
    mode: str,
    issue_number: int,
) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    """Resolves final `(antigravity_tasks, codex_tasks)` according to selected mode."""
    ag = list(plan.get("antigravity_tasks") or [])
    cx = list(plan.get("codex_tasks") or [])
    if mode == "antigravity_only":
        merged = ag + cx
        if not merged:
            merged = [
                {
                    "title": plan.get("summary", f"处理 Issue #{issue_number}"),
                    "files": list(plan.get("affected_modules") or []),
                    "branch": sanitize_branch_name(None, issue_number, "antigravity"),
                    "acceptance": "补齐回归单测并通过全量检查",
                }
            ]
        return merged, []
    if mode == "codex_only":
        merged = ag + cx
        if not merged:
            merged = [
                {
                    "title": plan.get("summary", f"处理 Issue #{issue_number}"),
                    "files": list(plan.get("affected_modules") or []),
                    "branch": sanitize_branch_name(None, issue_number, "codex"),
                    "acceptance": "补齐回归单测并通过全量检查",
                }
            ]
        return [], merged
    return ag, cx


@dataclasses.dataclass
class IssueRecord:
    repo: str
    issue_number: int
    title: str
    html_url: str
    author: str
    author_association: str
    risk_level: str
    risk_flags: list[str]
    status: str = "quarantined"
    mode: str = "split"
    plan: dict[str, Any] | None = None
    confirm_message_id: str = ""
    approved_by: str = ""
    dispatched_at: float = 0.0
    gh_comment_url: str = ""
    error_message: str = ""
    updated_at: float = dataclasses.field(default_factory=time.time)

    def to_dict(self) -> dict[str, Any]:
        return dataclasses.asdict(self)

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "IssueRecord":
        return cls(
            repo=str(data.get("repo", "")),
            issue_number=int(data["issue_number"]),
            title=str(data.get("title", "")),
            html_url=str(data.get("html_url", "")),
            author=str(data.get("author", "")),
            author_association=str(data.get("author_association", "NONE")),
            risk_level=str(data.get("risk_level", "low")),
            risk_flags=[str(x) for x in (data.get("risk_flags") or [])],
            status=str(data.get("status", "quarantined")),
            mode=str(data.get("mode", "split")),
            plan=data.get("plan"),
            confirm_message_id=str(data.get("confirm_message_id", "")),
            approved_by=str(data.get("approved_by", "")),
            dispatched_at=float(data.get("dispatched_at", 0.0)),
            gh_comment_url=str(data.get("gh_comment_url", "")),
            error_message=str(data.get("error_message", "")),
            updated_at=float(data.get("updated_at", time.time())),
        )


class TriageStateStore:
    """Thread-safe, atomic JSON persistence for Issue triage states."""

    def __init__(self, state_dir: Path) -> None:
        self.state_dir = state_dir
        self.state_file = state_dir / "triage_state.json"
        self._lock = threading.RLock()
        self.state_dir.mkdir(parents=True, exist_ok=True)
        self._seen_baseline: set[int] = set()
        self._baseline_initialized: bool = False
        self._issues: dict[int, IssueRecord] = {}
        self._load_locked()

    def _load_locked(self) -> None:
        if not self.state_file.is_file():
            return
        try:
            raw = json.loads(self.state_file.read_text(encoding="utf-8"))
        except Exception:
            return
        self._baseline_initialized = bool(raw.get("baseline_initialized", False))
        self._seen_baseline = {int(x) for x in (raw.get("seen_baseline") or [])}
        self._issues = {}
        for k, v in (raw.get("issues") or {}).items():
            try:
                self._issues[int(k)] = IssueRecord.from_dict(v)
            except Exception:
                continue

    def _save_locked(self) -> None:
        payload = {
            "baseline_initialized": self._baseline_initialized,
            "seen_baseline": sorted(self._seen_baseline),
            "issues": {str(k): v.to_dict() for k, v in self._issues.items()},
        }
        tmp = self.state_file.with_suffix(f".tmp.{os.getpid()}.{threading.get_ident()}")
        tmp.write_text(json.dumps(payload, ensure_ascii=False, indent=2), encoding="utf-8")
        os.replace(tmp, self.state_file)

    def reload(self) -> None:
        """Reloads from disk so external CLI (`submit_plan.py`) updates are visible."""
        with self._lock:
            self._load_locked()

    def is_baseline_initialized(self) -> bool:
        with self._lock:
            self._load_locked()
            return self._baseline_initialized

    def mark_baseline(self, existing_issue_numbers: list[int]) -> None:
        with self._lock:
            self._load_locked()
            self._seen_baseline.update(int(n) for n in existing_issue_numbers)
            self._baseline_initialized = True
            self._save_locked()

    def is_seen_in_baseline(self, issue_number: int) -> bool:
        with self._lock:
            self._load_locked()
            return issue_number in self._seen_baseline

    def get(self, issue_number: int) -> IssueRecord | None:
        with self._lock:
            self._load_locked()
            rec = self._issues.get(issue_number)
            return dataclasses.replace(rec) if rec else None

    def list_recent(self, limit: int = 10) -> list[IssueRecord]:
        with self._lock:
            self._load_locked()
            items = sorted(self._issues.values(), key=lambda r: r.updated_at, reverse=True)
            return [dataclasses.replace(r) for r in items[:limit]]

    def upsert(self, record: IssueRecord) -> IssueRecord:
        with self._lock:
            self._load_locked()
            record.updated_at = time.time()
            self._issues[record.issue_number] = dataclasses.replace(record)
            self._save_locked()
            return dataclasses.replace(record)

    def try_transition(
        self,
        issue_number: int,
        allowed_from: set[str] | frozenset[str],
        target_status: str,
        **updates: Any,
    ) -> tuple[bool, IssueRecord | None]:
        """Atomically verifies current status and transitions; prevents double-dispatch."""
        if target_status not in VALID_STATUSES:
            raise ValueError(f"Invalid status: {target_status}")
        with self._lock:
            self._load_locked()
            rec = self._issues.get(issue_number)
            if rec is None or rec.status not in allowed_from:
                return False, (dataclasses.replace(rec) if rec else None)
            rec.status = target_status
            for k, v in updates.items():
                if hasattr(rec, k):
                    setattr(rec, k, v)
            rec.updated_at = time.time()
            self._issues[issue_number] = rec
            self._save_locked()
            return True, dataclasses.replace(rec)

    def set_mode(self, issue_number: int, mode: str) -> tuple[bool, IssueRecord | None]:
        if mode not in VALID_MODES:
            return False, self.get(issue_number)
        with self._lock:
            self._load_locked()
            rec = self._issues.get(issue_number)
            if rec is None or rec.status != "awaiting_confirm":
                return False, (dataclasses.replace(rec) if rec else None)
            rec.mode = mode
            rec.updated_at = time.time()
            self._issues[issue_number] = rec
            self._save_locked()
            return True, dataclasses.replace(rec)

    def save_plan(
        self,
        issue_number: int,
        raw_plan: dict[str, Any],
        confirm_message_id: str = "",
    ) -> IssueRecord:
        normalized = validate_and_normalize_plan(raw_plan, issue_number)
        with self._lock:
            self._load_locked()
            rec = self._issues.get(issue_number)
            if rec is None:
                rec = IssueRecord(
                    repo="",
                    issue_number=issue_number,
                    title=normalized["summary"],
                    html_url="",
                    author="unknown",
                    author_association="NONE",
                    risk_level="low",
                    risk_flags=[],
                )
            rec.plan = normalized
            rec.status = "awaiting_confirm"
            # Pick sensible default mode from generated tasks
            if normalized["antigravity_tasks"] and normalized["codex_tasks"]:
                rec.mode = "split"
            elif normalized["codex_tasks"] and not normalized["antigravity_tasks"]:
                rec.mode = "codex_only"
            else:
                rec.mode = "antigravity_only"
            if confirm_message_id:
                rec.confirm_message_id = confirm_message_id
            rec.error_message = ""
            rec.updated_at = time.time()
            self._issues[issue_number] = rec
            self._save_locked()
            return dataclasses.replace(rec)
