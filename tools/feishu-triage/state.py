#!/usr/bin/env python3
"""Atomic, idempotent state machine for GitHub Issue & direct Feishu task dispatch."""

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
VALID_PR_STATUSES = frozenset(
    {"pending", "reviewing", "awaiting_confirm", "publishing", "published", "merged", "ignored", "failed"}
)
VALID_PR_VERDICTS = frozenset({"approve", "request_changes", "comment"})
VALID_MODES = frozenset({"split", "antigravity_only", "codex_only"})
VALID_VERDICTS = frozenset(
    {"confirmed_bug", "feature_request", "partial", "cannot_reproduce", "duplicate", "invalid"}
)
_SAFE_BRANCH_RE = re.compile(r"^[a-z0-9][a-z0-9/_-]{2,78}[a-z0-9]$")


def normalize_task_id(task_key: int | str) -> str:
    """Normalizes int issue number or task string into canonical key (`GH-12` or `FS-1`)."""
    if isinstance(task_key, int):
        return f"GH-{task_key}"
    s = str(task_key).strip().upper()
    if s.startswith("#"):
        s = s[1:]
    if s.isdigit():
        return f"GH-{int(s)}"
    if s.startswith("GH-") and s[3:].isdigit():
        return f"GH-{int(s[3:])}"
    if s.startswith("FS-") and s[3:].isdigit():
        return f"FS-{int(s[3:])}"
    return s


def task_slug(task_key: int | str) -> str:
    tid = normalize_task_id(task_key)
    if tid.startswith("GH-"):
        return f"issue-{tid[3:]}"
    return tid.lower()


def sanitize_branch_name(raw: str | None, task_key: int | str, suffix: str) -> str:
    """Guarantees generated branch names are safe git ref names and NEVER `main`."""
    safe_suf = re.sub(r"[^a-z0-9-]", "-", suffix.lower()).strip("-") or "task"
    fallback = f"fix/{task_slug(task_key)}-{safe_suf}"
    raw_s = (raw or "").strip()
    if not raw_s or ".." in raw_s or any(ch in raw_s for ch in ";|&$`\\~^:?*[]@{}"):
        return fallback
    cand = raw_s.lower().replace(" ", "-")
    cand = re.sub(r"[^a-z0-9/_-]", "-", cand)
    cand = re.sub(r"-{2,}", "-", cand).strip("-/")
    if not cand or cand in ("main", "master") or not _SAFE_BRANCH_RE.match(cand):
        return fallback
    return cand


def validate_and_normalize_plan(raw: dict[str, Any], task_key: int | str) -> dict[str, Any]:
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
                task_key=task_key,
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
    task_key: int | str,
) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    """Resolves final `(antigravity_tasks, codex_tasks)` according to selected mode."""
    ag = list(plan.get("antigravity_tasks") or [])
    cx = list(plan.get("codex_tasks") or [])
    tid = normalize_task_id(task_key)
    if mode == "antigravity_only":
        merged = ag + cx
        if not merged:
            merged = [
                {
                    "title": plan.get("summary", f"处理任务 {tid}"),
                    "files": list(plan.get("affected_modules") or []),
                    "branch": sanitize_branch_name(None, tid, "antigravity"),
                    "acceptance": "补齐回归单测并通过全量检查",
                }
            ]
        return merged, []
    if mode == "codex_only":
        merged = ag + cx
        if not merged:
            merged = [
                {
                    "title": plan.get("summary", f"处理任务 {tid}"),
                    "files": list(plan.get("affected_modules") or []),
                    "branch": sanitize_branch_name(None, tid, "codex"),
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
    task_id: str = ""
    source: str = "github"  # "github" | "feishu"
    raw_request_body: str = ""

    def __post_init__(self) -> None:
        if not self.task_id:
            if self.source == "feishu" and self.issue_number <= 0:
                self.task_id = "FS-0"
            else:
                self.task_id = f"GH-{self.issue_number}"
        self.task_id = normalize_task_id(self.task_id)

    @property
    def display_label(self) -> str:
        if self.source == "feishu":
            return f"飞书派单 {self.task_id}"
        return f"Issue #{self.issue_number}"

    def to_dict(self) -> dict[str, Any]:
        return dataclasses.asdict(self)

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "IssueRecord":
        issue_num = int(data.get("issue_number", 0))
        source = str(data.get("source", "feishu" if issue_num <= 0 else "github"))
        task_id = str(data.get("task_id") or (f"GH-{issue_num}" if source == "github" else "FS-0"))
        return cls(
            repo=str(data.get("repo", "")),
            issue_number=issue_num,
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
            task_id=normalize_task_id(task_id),
            source=source,
            raw_request_body=str(data.get("raw_request_body", "")),
        )


class TriageStateStore:
    """Thread-safe, atomic JSON persistence for GitHub & direct Feishu triage states."""

    def __init__(self, state_dir: Path) -> None:
        self.state_dir = state_dir
        self.state_file = state_dir / "triage_state.json"
        self._lock = threading.RLock()
        self.state_dir.mkdir(parents=True, exist_ok=True)
        self._seen_baseline: set[int] = set()
        self._baseline_initialized: bool = False
        self._feishu_seq: int = 0
        self._tasks: dict[str, IssueRecord] = {}
        self._pr_reviews: dict[int, PrReviewRecord] = {}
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
        self._feishu_seq = int(raw.get("feishu_seq", 0))
        self._tasks = {}
        for k, v in (raw.get("issues") or {}).items():
            try:
                rec = IssueRecord.from_dict(v)
                key = normalize_task_id(rec.task_id or k)
                rec.task_id = key
                self._tasks[key] = rec
            except Exception:
                continue
        self._pr_reviews = {}
        for k, v in (raw.get("pr_reviews") or {}).items():
            try:
                pr_rec = PrReviewRecord.from_dict(v)
                pr_num = pr_rec.pr_number or int(k)
                pr_rec.pr_number = pr_num
                if pr_num > 0:
                    self._pr_reviews[pr_num] = pr_rec
            except Exception:
                continue

    def _save_locked(self) -> None:
        payload = {
            "baseline_initialized": self._baseline_initialized,
            "seen_baseline": sorted(self._seen_baseline),
            "feishu_seq": self._feishu_seq,
            "issues": {k: v.to_dict() for k, v in self._tasks.items()},
            "pr_reviews": {str(k): v.to_dict() for k, v in self._pr_reviews.items()},
        }
        tmp = self.state_file.with_suffix(f".tmp.{os.getpid()}.{threading.get_ident()}")
        tmp.write_text(json.dumps(payload, ensure_ascii=False, indent=2), encoding="utf-8")
        os.replace(tmp, self.state_file)

    def reload(self) -> None:
        with self._lock:
            self._load_locked()

    def next_feishu_task_id(self) -> str:
        with self._lock:
            self._load_locked()
            self._feishu_seq += 1
            tid = f"FS-{self._feishu_seq}"
            self._save_locked()
            return tid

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

    def get(self, task_key: int | str) -> IssueRecord | None:
        tid = normalize_task_id(task_key)
        with self._lock:
            self._load_locked()
            rec = self._tasks.get(tid)
            return dataclasses.replace(rec) if rec else None

    def list_recent(self, limit: int = 10) -> list[IssueRecord]:
        with self._lock:
            self._load_locked()
            items = sorted(self._tasks.values(), key=lambda r: r.updated_at, reverse=True)
            return [dataclasses.replace(r) for r in items[:limit]]

    def upsert(self, record: IssueRecord) -> IssueRecord:
        with self._lock:
            self._load_locked()
            record.task_id = normalize_task_id(record.task_id or record.issue_number)
            record.updated_at = time.time()
            self._tasks[record.task_id] = dataclasses.replace(record)
            self._save_locked()
            return dataclasses.replace(record)

    def try_transition(
        self,
        task_key: int | str,
        allowed_from: set[str] | frozenset[str],
        target_status: str,
        **updates: Any,
    ) -> tuple[bool, IssueRecord | None]:
        """Atomically verifies current status and transitions; prevents double-dispatch."""
        if target_status not in VALID_STATUSES:
            raise ValueError(f"Invalid status: {target_status}")
        tid = normalize_task_id(task_key)
        with self._lock:
            self._load_locked()
            rec = self._tasks.get(tid)
            if rec is None or rec.status not in allowed_from:
                return False, (dataclasses.replace(rec) if rec else None)
            rec.status = target_status
            for k, v in updates.items():
                if hasattr(rec, k):
                    setattr(rec, k, v)
            rec.updated_at = time.time()
            self._tasks[tid] = rec
            self._save_locked()
            return True, dataclasses.replace(rec)

    def set_mode(self, task_key: int | str, mode: str) -> tuple[bool, IssueRecord | None]:
        if mode not in VALID_MODES:
            return False, self.get(task_key)
        tid = normalize_task_id(task_key)
        with self._lock:
            self._load_locked()
            rec = self._tasks.get(tid)
            if rec is None or rec.status != "awaiting_confirm":
                return False, (dataclasses.replace(rec) if rec else None)
            rec.mode = mode
            rec.updated_at = time.time()
            self._tasks[tid] = rec
            self._save_locked()
            return True, dataclasses.replace(rec)

    def save_plan(
        self,
        task_key: int | str,
        raw_plan: dict[str, Any],
        confirm_message_id: str = "",
    ) -> IssueRecord:
        tid = normalize_task_id(task_key)
        normalized = validate_and_normalize_plan(raw_plan, tid)
        with self._lock:
            self._load_locked()
            rec = self._tasks.get(tid)
            if rec is None:
                is_feishu = tid.startswith("FS-")
                issue_num = 0 if is_feishu else (int(tid[3:]) if tid.startswith("GH-") and tid[3:].isdigit() else 0)
                rec = IssueRecord(
                    repo="",
                    issue_number=issue_num,
                    title=normalized["summary"],
                    html_url="",
                    author="unknown",
                    author_association="OWNER" if is_feishu else "NONE",
                    risk_level="low",
                    risk_flags=[],
                    task_id=tid,
                    source="feishu" if is_feishu else "github",
                )
            rec.plan = normalized
            rec.status = "awaiting_confirm"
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
            self._tasks[tid] = rec
            self._save_locked()
            return dataclasses.replace(rec)

    # ==================== Pull Request Review State Machine ====================

    def get_pr(self, pr_number: int) -> "PrReviewRecord | None":
        num = int(pr_number)
        with self._lock:
            self._load_locked()
            rec = self._pr_reviews.get(num)
            return dataclasses.replace(rec) if rec else None

    def list_recent_prs(self, limit: int = 10) -> list["PrReviewRecord"]:
        with self._lock:
            self._load_locked()
            items = sorted(self._pr_reviews.values(), key=lambda r: r.updated_at, reverse=True)
            return [dataclasses.replace(r) for r in items[:limit]]

    def upsert_pr(self, record: "PrReviewRecord") -> "PrReviewRecord":
        with self._lock:
            self._load_locked()
            record.pr_number = int(record.pr_number)
            record.updated_at = time.time()
            self._pr_reviews[record.pr_number] = dataclasses.replace(record)
            self._save_locked()
            return dataclasses.replace(record)

    def try_pr_transition(
        self,
        pr_number: int,
        allowed_from: set[str] | frozenset[str],
        target_status: str,
        **updates: Any,
    ) -> tuple[bool, "PrReviewRecord | None"]:
        if target_status not in VALID_PR_STATUSES:
            raise ValueError(f"Invalid PR review status: {target_status}")
        num = int(pr_number)
        with self._lock:
            self._load_locked()
            rec = self._pr_reviews.get(num)
            if rec is None or rec.status not in allowed_from:
                return False, (dataclasses.replace(rec) if rec else None)
            rec.status = target_status
            for k, v in updates.items():
                if hasattr(rec, k):
                    setattr(rec, k, v)
            rec.updated_at = time.time()
            self._pr_reviews[num] = rec
            self._save_locked()
            return True, dataclasses.replace(rec)

    def save_pr_review(
        self,
        pr_number: int,
        raw_review: dict[str, Any],
        *,
        repo: str = "",
        title: str = "",
        html_url: str = "",
        author: str = "",
        head_ref: str = "",
        base_ref: str = "",
        head_sha: str = "",
        card_message_id: str = "",
        reviewer_agent: str = "",
    ) -> "PrReviewRecord":
        num = int(pr_number)
        normalized = validate_and_normalize_pr_review(raw_review)
        with self._lock:
            self._load_locked()
            rec = self._pr_reviews.get(num)
            if rec is None:
                rec = PrReviewRecord(
                    repo=repo,
                    pr_number=num,
                    title=title or f"PR #{num}",
                    html_url=html_url or (f"https://github.com/{repo}/pull/{num}" if repo else ""),
                    author=author or "unknown",
                    head_ref=head_ref,
                    base_ref=base_ref or "main",
                    head_sha=head_sha,
                )
            if repo:
                rec.repo = repo
            if title:
                rec.title = title
            if html_url:
                rec.html_url = html_url
            if author:
                rec.author = author
            if head_ref:
                rec.head_ref = head_ref
            if base_ref:
                rec.base_ref = base_ref
            if head_sha:
                rec.head_sha = head_sha
            if card_message_id:
                rec.card_message_id = card_message_id
            if reviewer_agent:
                rec.reviewer_agent = reviewer_agent
            rec.review = normalized
            rec.status = "awaiting_confirm"
            rec.error_message = ""
            rec.updated_at = time.time()
            self._pr_reviews[num] = rec
            self._save_locked()
            return dataclasses.replace(rec)


def validate_and_normalize_pr_review(raw: dict[str, Any]) -> dict[str, Any]:
    """Validates a structured Antigravity PR review JSON."""
    if not isinstance(raw, dict):
        raise ValueError("PR review payload must be a JSON object.")

    verdict = str(raw.get("verdict", "comment")).strip().lower()
    if verdict not in VALID_PR_VERDICTS:
        verdict = "comment"

    risk_level = str(raw.get("risk_level", "low")).strip().lower()
    if risk_level not in ("low", "medium", "high"):
        risk_level = "low"

    ci_status = str(raw.get("ci_status", "unknown")).strip().lower()
    if ci_status not in ("pass", "pending", "fail", "unknown"):
        ci_status = "unknown"

    summary = str(raw.get("summary", "")).strip()
    if not summary:
        raise ValueError("PR review `summary` must not be empty.")

    checklist: list[dict[str, Any]] = []
    for entry in (raw.get("checklist") or [])[:12]:
        if not isinstance(entry, dict):
            continue
        item = str(entry.get("item", "")).strip()
        if not item:
            continue
        checklist.append(
            {
                "item": item[:80],
                "ok": bool(entry.get("ok", True)),
                "note": str(entry.get("note", "")).strip()[:160],
            }
        )

    findings: list[dict[str, Any]] = []
    for f in (raw.get("findings") or [])[:15]:
        if not isinstance(f, dict):
            continue
        detail = str(f.get("detail", "")).strip()
        if not detail:
            continue
        sev = str(f.get("severity", "minor")).strip().lower()
        if sev not in ("blocker", "major", "minor", "nit"):
            sev = "minor"
        line_raw = f.get("line", 0)
        try:
            line_num = max(0, int(line_raw or 0))
        except (TypeError, ValueError):
            line_num = 0
        findings.append(
            {
                "severity": sev,
                "file": str(f.get("file", "")).strip()[:180],
                "line": line_num,
                "detail": detail[:400],
            }
        )

    # Safety invariant: any blocker/major finding or failed CI should never recommend blind approve.
    has_blocking = any(f["severity"] in ("blocker", "major") for f in findings)
    if (has_blocking or ci_status == "fail") and verdict == "approve":
        verdict = "request_changes"

    review_body = str(raw.get("github_review_body", "")).strip()
    if not review_body:
        review_body = summary

    return {
        "verdict": verdict,
        "risk_level": risk_level,
        "ci_status": ci_status,
        "summary": summary[:600],
        "checklist": checklist,
        "findings": findings,
        "github_review_body": review_body[:4000],
    }


@dataclasses.dataclass
class PrReviewRecord:
    repo: str
    pr_number: int
    title: str
    html_url: str
    author: str = "unknown"
    head_ref: str = ""
    base_ref: str = "main"
    head_sha: str = ""
    status: str = "pending"
    review: dict[str, Any] | None = None
    card_message_id: str = ""
    approved_by: str = ""
    last_action: str = ""
    published_url: str = ""
    error_message: str = ""
    reviewer_agent: str = ""
    updated_at: float = dataclasses.field(default_factory=time.time)

    def to_dict(self) -> dict[str, Any]:
        return dataclasses.asdict(self)

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "PrReviewRecord":
        return cls(
            repo=str(data.get("repo", "")),
            pr_number=int(data.get("pr_number", 0)),
            title=str(data.get("title", "")),
            html_url=str(data.get("html_url", "")),
            author=str(data.get("author", "unknown")),
            head_ref=str(data.get("head_ref", "")),
            base_ref=str(data.get("base_ref", "main")),
            head_sha=str(data.get("head_sha", "")),
            status=str(data.get("status", "pending")),
            review=data.get("review"),
            card_message_id=str(data.get("card_message_id", "")),
            approved_by=str(data.get("approved_by", "")),
            last_action=str(data.get("last_action", "")),
            published_url=str(data.get("published_url", "")),
            error_message=str(data.get("error_message", "")),
            reviewer_agent=str(data.get("reviewer_agent", "")),
            updated_at=float(data.get("updated_at", time.time())),
        )
