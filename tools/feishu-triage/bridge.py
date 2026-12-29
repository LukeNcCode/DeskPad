#!/usr/bin/env python3
"""DeskPad Local Feishu Long-Connection Triage & Multi-AI Dispatch Bridge.

Supports BOTH:
1. GitHub Issues (new/reopened via GitHub Actions or local poller, with strict
   anti-injection quarantine for external/high-risk authors).
2. Direct Feishu group dispatch (`@Bot 派单 <任务描述>` by whitelisted admins —
   no GitHub Issue required!).

Confirmation broadcasts structured `deskpad.triage.dispatch.v1` JSON directly
into the Feishu group (so Codex reads straight from Feishu, verified by
unforgeable `sender_type=app` + `sender.id=FEISHU_APP_ID`), spawns local
Antigravity dev conversations, and optionally mirrors to GitHub Issue comments.
"""

from __future__ import annotations

import json
import logging
import re
import sys
import threading
import time
from pathlib import Path
from typing import Any

from cards import (
    build_codex_pr_review_request_text,
    build_confirmation_card,
    build_dispatch_group_text,
    build_dispatched_card,
    build_ignored_card,
    build_pr_action_done_card,
    build_pr_ignored_card,
    build_pr_review_result_card,
    build_pr_reviewing_card,
    build_triaging_card,
    is_self_authored_pr,
)
from config import BridgeConfig
from dispatcher import (
    FeishuClient,
    fetch_github_issue,
    list_open_github_issues,
    notify_codex_webhook_if_configured,
    post_github_dispatch_comment_and_labels,
    spawn_antigravity_dev,
    spawn_antigravity_pr_action,
    spawn_antigravity_pr_review,
    spawn_antigravity_triage,
    spawn_antigravity_triage_delegated_fetch,
    spawn_antigravity_triage_for_feishu_task,
)
from feishu_queue import (
    AgentInboxStore,
    poll_pending_feishu_dispatches,
    poll_pending_pr_review_results,
    send_feishu_group_text,
)
from github_app import GitHubAppClient
from state import IssueRecord, PrReviewRecord, TriageStateStore, normalize_task_id, resolve_effective_tasks
from submit_pr_review import report_pr_action_result, submit_pr_review_report

_SCRIPTS_DIR = Path(__file__).resolve().parent.parent.parent / ".github" / "scripts"
if str(_SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIR))
from issue_sanitizer import evaluate_issue_risk  # noqa: E402
from issue_to_feishu import build_feishu_incoming_card  # noqa: E402

logging.basicConfig(
    level=logging.INFO,
    format="%(asctime)s [%(levelname)s] %(name)s: %(message)s",
)
LOG = logging.getLogger("deskpad.feishu_bridge")

_TASK_CMD_RE = re.compile(r"(?:核对|检查|triage|check)\s*(?:#?(\d+)|(FS-\d+|GH-\d+))", re.IGNORECASE)
_PR_REVIEW_CMD_RE = re.compile(
    r"(?:审\s*pr|审核\s*pr|审查\s*pr|review\s*pr|pr\s*review|审pr|review)\s*#?(\d+)",
    re.IGNORECASE,
)
_DIRECT_DISPATCH_RE = re.compile(r"^(?:派单|发单|任务|新建任务|dispatch|task)\s*[:：]?\s*(.+)$", re.IGNORECASE | re.DOTALL)


class TriageBridgeController:
    """Core event handler decoupled from WebSocket transport so it is 100% unit-testable."""

    def __init__(
        self,
        cfg: BridgeConfig,
        store: TriageStateStore,
        feishu: FeishuClient | None = None,
        ag_inbox: AgentInboxStore | None = None,
        github_app: GitHubAppClient | None = None,
    ) -> None:
        self.cfg = cfg
        self.store = store
        self.feishu = feishu or (
            FeishuClient(cfg.feishu_app_id, cfg.feishu_app_secret)
            if (cfg.feishu_app_id and cfg.feishu_app_secret)
            else None
        )
        self.ag_inbox = ag_inbox or AgentInboxStore(cfg.state_dir / "antigravity_inbox_state.json")
        self.github_app = github_app or (
            GitHubAppClient(
                app_id=cfg.github_app_id,
                private_key_path=cfg.github_app_private_key_path,
                installation_id=cfg.github_app_installation_id,
                app_slug=cfg.github_app_bot_login.removesuffix("[bot]"),
            )
            if cfg.has_github_app()
            else None
        )

    def _start_triage_async(
        self,
        task_key: int | str,
        triggered_by: str,
        card_message_id: str = "",
    ) -> None:
        tid = normalize_task_id(task_key)

        def _worker() -> None:
            try:
                rec = self.store.get(tid)
                if tid.startswith("FS-"):
                    if rec is None:
                        raise RuntimeError(f"Feishu task {tid} not found in state store.")
                    clean_title, clean_body, risk = evaluate_issue_risk(
                        raw_title=rec.title,
                        raw_body=rec.raw_request_body or rec.title,
                        author_association="OWNER",
                        user_type="User",
                    )
                    rec.title = clean_title
                    rec.risk_level = risk.level
                    rec.risk_flags = list(risk.flags)
                    rec.status = "triaging"
                    if card_message_id:
                        rec.confirm_message_id = card_message_id
                    self.store.upsert(rec)
                    conv_id = spawn_antigravity_triage_for_feishu_task(
                        self.cfg, rec, clean_title, clean_body, risk
                    )
                    LOG.info("Spawned read-only Antigravity triage for %s (conv=%s)", tid, conv_id)
                    return

                issue_number = int(tid[3:])
                try:
                    issue = fetch_github_issue(self.cfg, issue_number)
                except Exception as fetch_exc:
                    LOG.warning(
                        "Sidecar GitHub fetch failed for Issue #%d (%s); delegating authenticated fetch to Antigravity triage.",
                        issue_number,
                        fetch_exc,
                    )
                    rec = rec or IssueRecord(
                        repo=self.cfg.github_repo,
                        issue_number=issue_number,
                        title=f"Issue #{issue_number}",
                        html_url=f"https://github.com/{self.cfg.github_repo}/issues/{issue_number}",
                        author="unknown",
                        author_association="NONE",
                        risk_level="medium",
                        risk_flags=[],
                        status="triaging",
                        task_id=tid,
                        source="github",
                    )
                    rec.status = "triaging"
                    if card_message_id:
                        rec.confirm_message_id = card_message_id
                    self.store.upsert(rec)
                    conv_id = spawn_antigravity_triage_delegated_fetch(
                        self.cfg, issue_number, reason=str(fetch_exc)
                    )
                    LOG.info("Spawned delegated Antigravity triage for Issue #%d (conv=%s)", issue_number, conv_id)
                    return

                user = issue.get("user") or {}
                clean_title, clean_body, risk = evaluate_issue_risk(
                    raw_title=issue.get("title"),
                    raw_body=issue.get("body"),
                    author_association=issue.get("author_association"),
                    user_type=user.get("type", "User"),
                )
                rec = rec or IssueRecord(
                    repo=self.cfg.github_repo,
                    issue_number=issue_number,
                    title=clean_title,
                    html_url=str(issue.get("html_url", f"https://github.com/{self.cfg.github_repo}/issues/{issue_number}")),
                    author=str(user.get("login", "unknown")),
                    author_association=risk.author_association,
                    risk_level=risk.level,
                    risk_flags=list(risk.flags),
                    status="triaging",
                    task_id=tid,
                    source="github",
                )
                rec.title = clean_title
                rec.risk_level = risk.level
                rec.risk_flags = list(risk.flags)
                rec.status = "triaging"
                if card_message_id:
                    rec.confirm_message_id = card_message_id
                self.store.upsert(rec)

                conv_id = spawn_antigravity_triage(self.cfg, issue, clean_title, clean_body, risk)
                LOG.info("Spawned read-only Antigravity triage for Issue #%d (conv=%s)", issue_number, conv_id)
            except Exception as exc:
                LOG.exception("Triage launch failed for %s", tid)
                self.store.try_transition(
                    tid,
                    {"triaging", "quarantined", "awaiting_confirm"},
                    "failed",
                    error_message=str(exc),
                )
                if self.feishu and self.cfg.feishu_chat_id:
                    try:
                        self.feishu.send_text(
                            self.cfg.feishu_chat_id,
                            f"⚠️ 任务 {tid} 自动核对启动失败：{exc}",
                        )
                    except Exception:
                        pass

        threading.Thread(target=_worker, name=f"triage-{tid}", daemon=True).start()

    def _claim_and_launch_antigravity_dispatch(self, dispatch: dict[str, Any], async_spawn: bool = True) -> bool:
        """Idempotently claims a verified Feishu group dispatch for Antigravity, acks in Feishu, and launches Dev."""
        ag_tasks = list(dispatch.get("tasks") or dispatch.get("antigravity_tasks") or [])
        if not ag_tasks or not self.cfg.enable_local_antigravity_dev:
            return False
        if not self.ag_inbox.mark_claimed(dispatch):
            return False

        tid = str(dispatch.get("task_id", "FS-0"))
        branches = ", ".join(f"`{t['branch']}`" for t in ag_tasks)
        if self.feishu and self.cfg.feishu_chat_id:
            try:
                self.feishu.send_text(
                    self.cfg.feishu_chat_id,
                    f"🤖 **{self.cfg.antigravity_bot_name} 已上线签收派单** [{tid}]，正在独立分支 {branches} 按 TDD 开发。",
                )
            except Exception:
                LOG.exception("Failed sending Antigravity claim ack to Feishu for %s", tid)

        rec = self.store.get(tid) or IssueRecord(
            repo=str(dispatch.get("repo") or self.cfg.github_repo),
            issue_number=int(dispatch.get("issue_number", 0) or 0),
            title=str(dispatch.get("issue_title") or tid),
            html_url=str(dispatch.get("issue_url", "")),
            author="feishu",
            author_association="OWNER",
            risk_level="low",
            risk_flags=[],
            status="dispatched",
            mode=str(dispatch.get("mode", "split")),
            plan={
                "summary": str(dispatch.get("summary", "")),
                "root_cause": str(dispatch.get("root_cause", "")),
                "antigravity_tasks": ag_tasks,
                "codex_tasks": list(dispatch.get("codex_tasks") or []),
            },
            approved_by=str(dispatch.get("approved_by", "")),
            task_id=tid,
            source=str(dispatch.get("source", "feishu")),
        )
        if async_spawn:
            try:
                conv_id = spawn_antigravity_dev(
                    self.cfg,
                    rec,
                    ag_tasks,
                    dispatch_id=str(dispatch.get("dispatch_id", "")),
                )
                LOG.info("Antigravity claimed Feishu dispatch %s -> spawned Dev conv=%s", dispatch["dispatch_id"], conv_id)
            except Exception:
                LOG.exception("Failed to spawn Antigravity dev conversation for %s", tid)
        return True

    def consume_antigravity_feishu_inbox_once(self, async_spawn: bool = True) -> list[str]:
        """Scans Feishu group chat for verified unclaimed dispatches assigned to Antigravity (handles offline catch-up!)."""
        if not (self.cfg.feishu_app_id and self.cfg.feishu_app_secret and self.cfg.feishu_chat_id):
            return []
        pending = poll_pending_feishu_dispatches(
            app_id=self.cfg.feishu_app_id,
            app_secret=self.cfg.feishu_app_secret,
            chat_id=self.cfg.feishu_chat_id,
            trusted_app_id=self.cfg.feishu_app_id,
            role="antigravity",
            store=self.ag_inbox,
        )
        claimed_ids: list[str] = []
        for d in pending:
            if self._claim_and_launch_antigravity_dispatch(d, async_spawn=async_spawn):
                claimed_ids.append(str(d["dispatch_id"]))
        return claimed_ids

    def _dispatch_confirmed_async(self, rec: IssueRecord) -> None:
        def _worker() -> None:
            plan = rec.plan or {}
            ag_tasks, cx_tasks = resolve_effective_tasks(plan, rec.mode, rec.task_id)
            gh_url = ""

            # Optional mirror (GitHub-sourced issues): write comment + labels to GitHub Issue
            if rec.source == "github" and rec.issue_number > 0 and self.cfg.enable_github_dispatch_comment:
                try:
                    gh_url = post_github_dispatch_comment_and_labels(self.cfg, rec)
                    rec.gh_comment_url = gh_url
                    self.store.upsert(rec)
                    LOG.info("Posted GitHub dispatch comment for %s -> %s", rec.task_id, gh_url)
                except Exception as exc:
                    LOG.info("Skipped optional GitHub mirror comment for %s (%s)", rec.task_id, exc)

            # Primary unified channel: publish official structured dispatch message into the Feishu group!
            # Both Antigravity and Codex read from this persistent Feishu group queue (online or offline catch-up).
            dispatch_msg_id = ""
            if self.feishu and self.cfg.feishu_chat_id:
                try:
                    dispatch_text = build_dispatch_group_text(rec, self.cfg)
                    dispatch_msg_id = self.feishu.send_text(self.cfg.feishu_chat_id, dispatch_text)
                    if rec.confirm_message_id and gh_url:
                        self.feishu.update_card(rec.confirm_message_id, build_dispatched_card(rec, self.cfg))
                except Exception:
                    LOG.exception("Feishu dispatch broadcast failed for %s", rec.task_id)

            # Optional direct webhook for Codex
            if cx_tasks and self.cfg.codex_webhook_url:
                try:
                    notify_codex_webhook_if_configured(self.cfg, rec, cx_tasks)
                    LOG.info("Notified Codex webhook for %s", rec.task_id)
                except Exception:
                    LOG.exception("Codex webhook notification failed for %s", rec.task_id)

            # Antigravity claims its tasks through the SAME unified Feishu queue!
            # Try reading from Feishu group first; if `im:message.group_msg` isn't enabled yet,
            # claim the just-published `feishu:<dispatch_msg_id>` directly so Antigravity never stalls.
            if ag_tasks and self.cfg.enable_local_antigravity_dev:
                claimed_via_queue = False
                try:
                    claimed = self.consume_antigravity_feishu_inbox_once(async_spawn=True)
                    claimed_via_queue = bool(dispatch_msg_id and f"feishu:{dispatch_msg_id}" in claimed)
                except Exception as exc:
                    LOG.warning(
                        "Feishu group inbox read unavailable (%s) — enable `im:message.group_msg` for offline catch-up; claiming current dispatch directly.",
                        exc,
                    )
                if not claimed_via_queue and dispatch_msg_id:
                    self._claim_and_launch_antigravity_dispatch(
                        {
                            "dispatch_id": f"feishu:{dispatch_msg_id}",
                            "channel": "feishu",
                            "message_id": dispatch_msg_id,
                            "role": "antigravity",
                            "repo": rec.repo or self.cfg.github_repo,
                            "source": rec.source,
                            "task_id": rec.task_id,
                            "issue_number": rec.issue_number,
                            "issue_title": rec.title,
                            "issue_url": rec.html_url,
                            "summary": plan.get("summary", ""),
                            "root_cause": plan.get("root_cause", ""),
                            "mode": rec.mode,
                            "approved_by": rec.approved_by,
                            "tasks": ag_tasks,
                            "antigravity_tasks": ag_tasks,
                            "codex_tasks": cx_tasks,
                        },
                        async_spawn=True,
                    )

        threading.Thread(target=_worker, name=f"dispatch-{rec.task_id}", daemon=True).start()

    def _extract_task_id(self, action_value: dict[str, Any]) -> str | None:
        raw_tid = str(action_value.get("task_id", "")).strip()
        if raw_tid:
            return normalize_task_id(raw_tid)
        try:
            num = int(action_value.get("issue_number", 0))
            if num > 0:
                return f"GH-{num}"
        except (TypeError, ValueError):
            pass
        return None

    def handle_card_action(
        self,
        operator_open_id: str,
        action_value: dict[str, Any],
        open_message_id: str = "",
        async_workers: bool = True,
    ) -> dict[str, Any]:
        """Handles Feishu `card.action.trigger` callback and returns toast + optional updated card."""
        if not self.cfg.is_approver(operator_open_id):
            LOG.warning(
                "Unauthorized card click blocked! operator_open_id=%s (add to APPROVER_OPEN_IDS to allow)",
                operator_open_id,
            )
            return {
                "toast": {
                    "type": "error",
                    "content": "⛔ 无操作权限：仅白名单管理员可放行或确认分发任务",
                }
            }

        action = str(action_value.get("action", "")).strip()
        if action in (
            "start_pr_review",
            "ignore_pr_review",
            "dismiss_pr_review",
            "publish_pr_review",
            "merge_pr",
        ):
            return self._handle_pr_card_action(
                operator_open_id=operator_open_id,
                action=action,
                action_value=action_value,
                open_message_id=open_message_id,
                async_workers=async_workers,
            )

        tid = self._extract_task_id(action_value)
        if not tid:
            return {"toast": {"type": "error", "content": "无效的任务编号"}}

        if action in ("approve_quarantine", "start_triage"):
            existing = self.store.get(tid)
            if existing is None and tid.startswith("GH-"):
                issue_number = int(tid[3:])
                existing = self.store.upsert(
                    IssueRecord(
                        repo=str(action_value.get("repo") or self.cfg.github_repo),
                        issue_number=issue_number,
                        title=f"Issue #{issue_number}",
                        html_url=f"https://github.com/{self.cfg.github_repo}/issues/{issue_number}",
                        author="unknown",
                        author_association="NONE",
                        risk_level="medium",
                        risk_flags=[],
                        status="quarantined",
                        confirm_message_id=open_message_id,
                        task_id=tid,
                        source="github",
                    )
                )
            ok, rec = self.store.try_transition(
                tid,
                {"quarantined", "failed", "ignored"},
                "triaging",
                confirm_message_id=open_message_id or (existing.confirm_message_id if existing else ""),
            )
            if not ok or rec is None:
                cur_status = rec.status if rec else "unknown"
                return {
                    "toast": {
                        "type": "info",
                        "content": f"{tid} 当前状态为 {cur_status}，无需重复触发",
                    }
                }
            if async_workers:
                self._start_triage_async(tid, operator_open_id, open_message_id)
            return {
                "toast": {"type": "success", "content": f"已放行，正在只读核对 {rec.display_label}..."},
                "card": {"type": "raw", "data": build_triaging_card(rec, triggered_by=operator_open_id)},
            }

        if action == "set_mode":
            mode = str(action_value.get("mode", "")).strip()
            ok, rec = self.store.set_mode(tid, mode)
            if not ok or rec is None:
                return {"toast": {"type": "warning", "content": "当前状态不可切换分工模式"}}
            return {
                "toast": {"type": "info", "content": "已切换分工模式，请确认后点击分发"},
                "card": {"type": "raw", "data": build_confirmation_card(rec, self.cfg)},
            }

        if action == "confirm_dispatch":
            prev = self.store.get(tid)
            ok, rec = self.store.try_transition(
                tid,
                {"awaiting_confirm"},
                "dispatched",
                approved_by=operator_open_id,
                dispatched_at=time.time(),
                confirm_message_id=open_message_id or (prev.confirm_message_id if prev else ""),
            )
            if not ok or rec is None:
                cur = rec.status if rec else "unknown"
                return {
                    "toast": {
                        "type": "warning",
                        "content": f"{tid} 已处于 {cur} 状态，已拦截重复派发",
                    }
                }
            if async_workers:
                self._dispatch_confirmed_async(rec)
            return {
                "toast": {"type": "success", "content": f"✅ 已确认！正在向飞书群分发 {rec.display_label} 任务"},
                "card": {"type": "raw", "data": build_dispatched_card(rec, self.cfg)},
            }

        if action in ("cancel_plan", "ignore_issue"):
            existing = self.store.get(tid)
            if existing is None and tid.startswith("GH-"):
                issue_number = int(tid[3:])
                existing = self.store.upsert(
                    IssueRecord(
                        repo=self.cfg.github_repo,
                        issue_number=issue_number,
                        title=f"Issue #{issue_number}",
                        html_url=f"https://github.com/{self.cfg.github_repo}/issues/{issue_number}",
                        author="unknown",
                        author_association="NONE",
                        risk_level="low",
                        risk_flags=[],
                        status="quarantined",
                        task_id=tid,
                        source="github",
                    )
                )
            ok, rec = self.store.try_transition(
                tid,
                {"quarantined", "awaiting_confirm", "failed"},
                "ignored",
                approved_by=operator_open_id,
            )
            if not ok or rec is None:
                return {"toast": {"type": "info", "content": "该任务已分发或已完成，无法取消"}}
            reason = "忽略" if action == "ignore_issue" else "取消分配"
            return {
                "toast": {"type": "info", "content": f"已{reason} {rec.display_label}"},
                "card": {"type": "raw", "data": build_ignored_card(rec, operator_open_id, reason)},
            }

        return {"toast": {"type": "warning", "content": f"未知操作：{action}"}}

    def _start_pr_review_async(self, pr_number: int, head_sha: str = "") -> None:
        def _worker() -> None:
            try:
                conv_id = spawn_antigravity_pr_review(self.cfg, pr_number, head_sha=head_sha)
                LOG.info("Spawned read-only Antigravity PR review for PR #%d (conv=%s)", pr_number, conv_id)
            except Exception as exc:
                LOG.exception("Failed spawning Antigravity PR review for PR #%d", pr_number)
                _, failed_rec = self.store.try_pr_transition(
                    pr_number,
                    {"reviewing"},
                    "failed",
                    error_message=str(exc)[:300],
                )
                if self.feishu and self.cfg.feishu_chat_id:
                    try:
                        err_rec = failed_rec or PrReviewRecord(
                            repo=self.cfg.github_repo,
                            pr_number=pr_number,
                            title=f"PR #{pr_number}",
                            html_url=f"https://github.com/{self.cfg.github_repo}/pull/{pr_number}",
                            head_sha=head_sha,
                            status="failed",
                        )
                        err_card = build_pr_action_done_card(
                            err_rec,
                            action_label="触发只读审核",
                            detail=str(exc),
                            is_error=True,
                            reviewer_login=self.cfg.effective_github_reviewer_login(),
                        )
                        new_mid = self.feishu.send_card(self.cfg.feishu_chat_id, err_card)
                        if new_mid and failed_rec:
                            failed_rec.card_message_id = new_mid
                            self.store.upsert_pr(failed_rec)
                    except Exception:
                        try:
                            self.feishu.send_text(
                                self.cfg.feishu_chat_id,
                                f"⚠️ PR #{pr_number} 触发只读审核失败：{exc}",
                            )
                        except Exception:
                            pass

        threading.Thread(target=_worker, name=f"pr-review-{pr_number}", daemon=True).start()

    def _dispatch_codex_pr_review_async(self, rec: PrReviewRecord, requested_by: str) -> None:
        def _worker() -> None:
            try:
                if not (self.feishu and self.cfg.feishu_chat_id):
                    raise RuntimeError("Feishu client or FEISHU_CHAT_ID not configured.")
                req_text = build_codex_pr_review_request_text(rec, self.cfg, requested_by=requested_by)
                msg_id = self.feishu.send_text(self.cfg.feishu_chat_id, req_text)
                LOG.info(
                    "Dispatched read-only Codex PR review for PR #%d (msg=%s requested_by=%s)",
                    rec.pr_number,
                    msg_id,
                    requested_by,
                )
            except Exception as exc:
                LOG.exception("Failed dispatching Codex PR review for PR #%d", rec.pr_number)
                _, failed_rec = self.store.try_pr_transition(
                    rec.pr_number,
                    {"reviewing"},
                    "failed",
                    error_message=str(exc)[:300],
                )
                if self.feishu and self.cfg.feishu_chat_id:
                    try:
                        err_card = build_pr_action_done_card(
                            failed_rec or rec,
                            action_label="派发 Codex 只读审核",
                            operator_id=requested_by,
                            detail=str(exc),
                            is_error=True,
                            reviewer_login=self.cfg.effective_github_reviewer_login(),
                        )
                        self.feishu.send_card(self.cfg.feishu_chat_id, err_card)
                    except Exception:
                        pass

        threading.Thread(target=_worker, name=f"pr-review-codex-{rec.pr_number}", daemon=True).start()

    def consume_codex_pr_review_results_once(self) -> list[str]:
        """Ingests verified `deskpad.pr_review.result.v1` messages posted by the Codex listener bot."""
        if not (
            self.cfg.feishu_app_id
            and self.cfg.feishu_app_secret
            and self.cfg.feishu_chat_id
            and self.cfg.codex_bot_app_id
        ):
            return []
        pending = poll_pending_pr_review_results(
            app_id=self.cfg.feishu_app_id,
            app_secret=self.cfg.feishu_app_secret,
            chat_id=self.cfg.feishu_chat_id,
            trusted_codex_app_id=self.cfg.codex_bot_app_id,
            store=self.ag_inbox,
        )
        processed: list[str] = []
        for item in pending:
            if not self.ag_inbox.mark_claimed(item):
                continue
            pr_num = int(item["pr_number"])
            try:
                if item["status"] == "ok" and item.get("review"):
                    submit_pr_review_report(
                        self.cfg,
                        self.store,
                        pr_num,
                        item["review"],
                        title=item.get("title", ""),
                        author=item.get("author", ""),
                        head_ref=item.get("head_ref", ""),
                        base_ref=item.get("base_ref", "main"),
                        head_sha=item.get("head_sha", ""),
                        html_url=item.get("html_url", ""),
                        reviewer_agent=item.get("reviewer_agent") or self.cfg.codex_bot_name,
                        feishu_client=self.feishu,
                    )
                    LOG.info("Applied verified Codex PR review result for PR #%d (%s)", pr_num, item["dispatch_id"])
                else:
                    err_detail = item.get("error") or "Codex PR 审查未能生成有效报告"
                    _, failed_rec = self.store.try_pr_transition(
                        pr_num,
                        {"reviewing", "pending", "awaiting_confirm"},
                        "failed",
                        error_message=err_detail[:400],
                    )
                    if self.feishu and self.cfg.feishu_chat_id:
                        err_rec = failed_rec or PrReviewRecord(
                            repo=item.get("repo") or self.cfg.github_repo,
                            pr_number=pr_num,
                            title=item.get("title") or f"PR #{pr_num}",
                            html_url=item.get("html_url") or f"https://github.com/{self.cfg.github_repo}/pull/{pr_num}",
                            status="failed",
                            reviewer_agent=item.get("reviewer_agent") or self.cfg.codex_bot_name,
                        )
                        err_card = build_pr_action_done_card(
                            err_rec,
                            action_label="Codex 只读审核",
                            detail=err_detail,
                            is_error=True,
                            reviewer_login=self.cfg.effective_github_reviewer_login(),
                        )
                        new_mid = self.feishu.send_card(self.cfg.feishu_chat_id, err_card)
                        if new_mid and failed_rec:
                            failed_rec.card_message_id = new_mid
                            self.store.upsert_pr(failed_rec)
                self.ag_inbox.mark_done(item["dispatch_id"])
                processed.append(str(item["dispatch_id"]))
            except Exception:
                LOG.exception("Failed applying Codex PR review result for PR #%d", pr_num)
        return processed

    def _execute_pr_action_via_github_app(
        self,
        rec: PrReviewRecord,
        action_type: str,
        operator_open_id: str,
    ) -> None:
        """Directly executes Approve/Comment/RequestChanges/SquashMerge via GitHub App Bot (~1-2s, 0 LLM tokens)."""
        assert self.github_app is not None
        act = action_type.strip().upper()
        repo = rec.repo or self.cfg.github_repo
        bot_label = self.cfg.effective_github_reviewer_login()
        try:
            if act == "MERGE_SQUASH":
                res = self.github_app.squash_merge_pr(repo, rec.pr_number, delete_branch=True)
                sha_short = str(res.get("sha", ""))[:7]
                del_note = (
                    f"，已清理远端分支 `{res.get('head_ref')}`"
                    if res.get("branch_deleted") and res.get("head_ref")
                    else ""
                )
                msg = (
                    f"已通过 GitHub App 机器人（`{bot_label}`）完成 Squash 合并"
                    f"{f'（commit `{sha_short}`）' if sha_short else ''}{del_note}。"
                )
                report_pr_action_result(
                    self.cfg,
                    self.store,
                    rec.pr_number,
                    action="merge",
                    result_url=str(res.get("html_url") or rec.html_url),
                    message=msg,
                    feishu_client=self.feishu,
                )
                LOG.info("GitHub App Bot merged PR #%d (%s)", rec.pr_number, sha_short)
                return

            review = rec.review or {}
            base_body = str(
                review.get("github_review_body")
                or review.get("summary")
                or f"Reviewed PR #{rec.pr_number} via DeskPad Feishu Triage."
            ).strip()
            review_ai = rec.reviewer_agent or self.cfg.antigravity_bot_name
            operator_label = self.cfg.operator_audit_label(operator_open_id)
            audit_footer = (
                f"\n\n---\n_Reviewed by {review_ai} · Confirmed in Feishu by `{operator_label}` "
                f"· Published by `{bot_label}`_"
            )
            res = self.github_app.submit_pr_review(
                repo,
                rec.pr_number,
                event=act,
                body=base_body + audit_footer,
            )
            action_key = act.lower() if act in ("APPROVE", "COMMENT", "REQUEST_CHANGES") else "comment"
            result_url = str(res.get("html_url") or rec.html_url)
            msg = f"已通过 GitHub App 机器人（`{bot_label}`）成功发布 `{act}` 审核。"
            report_pr_action_result(
                self.cfg,
                self.store,
                rec.pr_number,
                action=action_key,
                result_url=result_url,
                message=msg,
                feishu_client=self.feishu,
            )
            LOG.info("GitHub App Bot published %s review on PR #%d -> %s", act, rec.pr_number, result_url)
        except Exception as exc:
            LOG.exception("GitHub App Bot action %s failed on PR #%d", act, rec.pr_number)
            report_pr_action_result(
                self.cfg,
                self.store,
                rec.pr_number,
                action="failed",
                result_url=rec.html_url,
                message=f"GitHub App 机器人（`{bot_label}`）执行 `{act}` 失败：\n{exc}",
                feishu_client=self.feishu,
            )

    def _run_pr_action_async(self, rec: PrReviewRecord, action_type: str, operator_open_id: str) -> None:
        def _worker() -> None:
            if self.github_app is not None and self.github_app.is_configured():
                self._execute_pr_action_via_github_app(rec, action_type, operator_open_id)
                return
            try:
                conv_id = spawn_antigravity_pr_action(self.cfg, rec, action_type, operator_open_id)
                LOG.info(
                    "Spawned Antigravity PR action %s for PR #%d (conv=%s)",
                    action_type,
                    rec.pr_number,
                    conv_id,
                )
            except Exception as exc:
                LOG.exception("Failed spawning Antigravity PR action %s for PR #%d", action_type, rec.pr_number)
                target_status = "awaiting_confirm" if rec.review else "failed"
                _, fallback_rec = self.store.try_pr_transition(
                    rec.pr_number,
                    {"publishing"},
                    target_status,
                    error_message=str(exc)[:300],
                )
                if self.feishu and self.cfg.feishu_chat_id:
                    try:
                        err_rec = fallback_rec or rec
                        err_card = build_pr_action_done_card(
                            err_rec,
                            action_label=f"执行 {action_type}",
                            operator_id=operator_open_id,
                            detail=str(exc),
                            is_error=True,
                            reviewer_login=self.cfg.effective_github_reviewer_login(),
                        )
                        new_mid = self.feishu.send_card(self.cfg.feishu_chat_id, err_card)
                        if new_mid and fallback_rec:
                            fallback_rec.card_message_id = new_mid
                            self.store.upsert_pr(fallback_rec)
                    except Exception:
                        try:
                            self.feishu.send_text(
                                self.cfg.feishu_chat_id,
                                f"⚠️ PR #{rec.pr_number} 执行 {action_type} 失败：{exc}",
                            )
                        except Exception:
                            pass

        threading.Thread(target=_worker, name=f"pr-action-{rec.pr_number}", daemon=True).start()

    def _handle_pr_card_action(
        self,
        *,
        operator_open_id: str,
        action: str,
        action_value: dict[str, Any],
        open_message_id: str,
        async_workers: bool,
    ) -> dict[str, Any]:
        try:
            pr_number = int(action_value.get("pr_number", 0))
        except (TypeError, ValueError):
            pr_number = 0
        if pr_number <= 0:
            return {"toast": {"type": "error", "content": "无效的 PR 编号"}}

        repo = str(action_value.get("repo") or self.cfg.github_repo)
        head_sha = str(action_value.get("head_sha") or "")

        if action == "start_pr_review":
            target_agent = self.cfg.reviewer_agent_for_operator(operator_open_id)
            agent_label = self.cfg.codex_bot_name if target_agent == "codex" else self.cfg.antigravity_bot_name
            existing = self.store.get_pr(pr_number)
            if existing is None:
                existing = self.store.upsert_pr(
                    PrReviewRecord(
                        repo=repo,
                        pr_number=pr_number,
                        title=f"PR #{pr_number}",
                        html_url=f"https://github.com/{repo}/pull/{pr_number}",
                        head_sha=head_sha,
                        status="pending",
                        card_message_id=open_message_id,
                        reviewer_agent=agent_label,
                    )
                )
            ok, rec = self.store.try_pr_transition(
                pr_number,
                {"pending", "ignored", "failed", "awaiting_confirm", "published"},
                "reviewing",
                head_sha=head_sha or existing.head_sha,
                card_message_id=open_message_id or existing.card_message_id,
                reviewer_agent=agent_label,
            )
            if not ok or rec is None:
                return {
                    "toast": {
                        "type": "info",
                        "content": f"PR #{pr_number} 当前状态为 {rec.status if rec else 'unknown'}，无需重复触发",
                    }
                }
            if async_workers:
                if target_agent == "codex":
                    self._dispatch_codex_pr_review_async(rec, requested_by=operator_open_id)
                else:
                    self._start_pr_review_async(pr_number, head_sha=rec.head_sha)
            return {
                "toast": {"type": "success", "content": f"已派发给你的 AI（{agent_label}）只读审核 PR #{pr_number}..."},
                "card": {
                    "type": "raw",
                    "data": build_pr_reviewing_card(
                        rec,
                        triggered_by=operator_open_id,
                        reviewer_agent=agent_label,
                    ),
                },
            }

        if action in ("ignore_pr_review", "dismiss_pr_review"):
            existing = self.store.get_pr(pr_number)
            if existing is None:
                existing = self.store.upsert_pr(
                    PrReviewRecord(
                        repo=repo,
                        pr_number=pr_number,
                        title=f"PR #{pr_number}",
                        html_url=f"https://github.com/{repo}/pull/{pr_number}",
                        status="pending",
                        card_message_id=open_message_id,
                    )
                )
            ok, rec = self.store.try_pr_transition(
                pr_number,
                {"pending", "awaiting_confirm", "failed"},
                "ignored",
                approved_by=operator_open_id,
            )
            if not ok or rec is None:
                return {"toast": {"type": "info", "content": f"PR #{pr_number} 当前状态无法忽略"}}
            reason = "暂不审核" if action == "ignore_pr_review" else "仅群内存档（不发布到 GitHub）"
            return {
                "toast": {"type": "info", "content": f"已处理 PR #{pr_number}：{reason}"},
                "card": {"type": "raw", "data": build_pr_ignored_card(rec, operator_open_id, reason)},
            }

        if action == "publish_pr_review":
            event = str(action_value.get("event", "COMMENT")).strip().upper()
            if event not in ("APPROVE", "COMMENT", "REQUEST_CHANGES"):
                event = "COMMENT"
            existing = self.store.get_pr(pr_number)
            if existing is None or not existing.review:
                return {"toast": {"type": "warning", "content": f"PR #{pr_number} 暂无审核报告，请先触发审核"}}
            reviewer_login = self.cfg.effective_github_reviewer_login()
            if event in ("APPROVE", "REQUEST_CHANGES") and is_self_authored_pr(existing, reviewer_login):
                return {
                    "toast": {
                        "type": "warning",
                        "content": f"GitHub 不允许对本人（@{existing.author}）的 PR 执行 {event}，已刷新为可用按钮",
                    },
                    "card": {
                        "type": "raw",
                        "data": build_pr_review_result_card(existing, reviewer_login=reviewer_login),
                    },
                }
            ok, rec = self.store.try_pr_transition(
                pr_number,
                {"awaiting_confirm", "published"},
                "publishing",
                approved_by=operator_open_id,
                last_action=event.lower(),
                card_message_id=open_message_id or existing.card_message_id,
            )
            if not ok or rec is None:
                return {"toast": {"type": "warning", "content": f"PR #{pr_number} 正在执行或已合并，已拦截重复点击"}}
            if async_workers:
                self._run_pr_action_async(rec, event, operator_open_id)
            label_map = {
                "APPROVE": "发布 Approve 审核",
                "COMMENT": "发布 Review 评论",
                "REQUEST_CHANGES": "发布退回修改意见",
            }
            using_bot = self.github_app is not None and self.github_app.is_configured()
            progress_detail = (
                f"正在通过 GitHub App 机器人（`{reviewer_login}`）直连写入 Review，约 1~2 秒自动刷新结果。"
                if using_bot
                else "正在调用已认证 GitHub CLI 写入 Review，完成后将自动刷新结果。"
            )
            return {
                "toast": {"type": "success", "content": f"已授权，正在向 GitHub PR #{pr_number} {label_map[event]}..."},
                "card": {
                    "type": "raw",
                    "data": build_pr_action_done_card(
                        rec,
                        action_label=f"正在{label_map[event]}...",
                        operator_id=operator_open_id,
                        detail=progress_detail,
                    ),
                },
            }

        if action == "merge_pr":
            existing = self.store.get_pr(pr_number)
            if existing is None:
                return {"toast": {"type": "warning", "content": f"PR #{pr_number} 尚未审核，请先让 Antigravity 审核后再合并"}}
            ok, rec = self.store.try_pr_transition(
                pr_number,
                {"awaiting_confirm", "published"},
                "publishing",
                approved_by=operator_open_id,
                last_action="merge",
                card_message_id=open_message_id or existing.card_message_id,
            )
            if not ok or rec is None:
                return {"toast": {"type": "warning", "content": f"PR #{pr_number} 正在处理或已合并，已拦截重复点击"}}
            if async_workers:
                self._run_pr_action_async(rec, "MERGE_SQUASH", operator_open_id)
            using_bot = self.github_app is not None and self.github_app.is_configured()
            merge_detail = (
                f"正在通过 GitHub App 机器人（`{self.cfg.effective_github_reviewer_login()}`）执行 Squash 合并并清理分支..."
                if using_bot
                else "正在校验 PR 状态并执行 Squash 合并，完成后将自动刷新结果。"
            )
            return {
                "toast": {"type": "success", "content": f"已授权，正在对 PR #{pr_number} 执行 Squash 合并..."},
                "card": {
                    "type": "raw",
                    "data": build_pr_action_done_card(
                        rec,
                        action_label="正在执行 Squash 合并...",
                        operator_id=operator_open_id,
                        detail=merge_detail,
                    ),
                },
            }

        return {"toast": {"type": "warning", "content": f"未知 PR 操作：{action}"}}

    def handle_group_message(
        self,
        sender_type: str,
        sender_open_id: str,
        chat_id: str,
        text: str,
        async_workers: bool = True,
    ) -> str | None:
        """Handles human group commands and verified Codex PR review result callbacks."""
        stype = (sender_type or "").strip().lower()
        if stype in ("app", "bot"):
            # Only ingest structured PR review results; server-side API verification enforces CODEX_BOT_APP_ID.
            if (
                "deskpad.pr_review.result.v1" in (text or "")
                and self.cfg.codex_bot_app_id
                and (not self.cfg.feishu_chat_id or chat_id == self.cfg.feishu_chat_id)
            ):
                if async_workers:
                    threading.Thread(
                        target=self.consume_codex_pr_review_results_once,
                        name="codex-pr-review-ingest",
                        daemon=True,
                    ).start()
                else:
                    self.consume_codex_pr_review_results_once()
            return None

        if stype != "user":
            return None

        cleaned = re.sub(r"@_user_\d+", "", text or "").strip()
        if cleaned.lower() in ("whoami", "我的id", "id"):
            return f"你的 open_id: `{sender_open_id}`\n当前群 chat_id: `{chat_id}`"

        if not self.cfg.is_approver(sender_open_id):
            return None

        if cleaned.lower() in ("状态", "status"):
            recent = self.store.list_recent(limit=8)
            recent_prs = self.store.list_recent_prs(limit=5)
            if not recent and not recent_prs:
                return "当前暂无追踪中的核对/派发或 PR 审核记录。"
            lines: list[str] = []
            if recent:
                lines.append("📊 近期协作派单状态：")
                for r in recent:
                    lines.append(f"- [{r.task_id}] ({r.status} | {r.mode}) {r.title}")
            if recent_prs:
                if lines:
                    lines.append("")
                lines.append("🔎 近期 PR 审核状态：")
                for p in recent_prs:
                    verdict = (p.review or {}).get("verdict", "-")
                    lines.append(f"- [PR #{p.pr_number}] ({p.status} | 建议:{verdict}) {p.title}")
            return "\n".join(lines)

        # Trigger read-only PR review (`@Bot 审PR #4` / `@Bot review #4`) routed to sender's own AI
        m_pr = _PR_REVIEW_CMD_RE.search(cleaned)
        if m_pr:
            pr_num = int(m_pr.group(1))
            target_agent = self.cfg.reviewer_agent_for_operator(sender_open_id)
            agent_label = self.cfg.codex_bot_name if target_agent == "codex" else self.cfg.antigravity_bot_name
            existing = self.store.get_pr(pr_num)
            if existing is None:
                existing = self.store.upsert_pr(
                    PrReviewRecord(
                        repo=self.cfg.github_repo,
                        pr_number=pr_num,
                        title=f"PR #{pr_num}",
                        html_url=f"https://github.com/{self.cfg.github_repo}/pull/{pr_num}",
                        status="pending",
                        reviewer_agent=agent_label,
                    )
                )
            ok, rec = self.store.try_pr_transition(
                pr_num,
                {"pending", "ignored", "failed", "awaiting_confirm", "published"},
                "reviewing",
                reviewer_agent=agent_label,
            )
            if not ok or rec is None:
                return f"PR #{pr_num} 当前已在处理中或已合并（status={rec.status if rec else 'unknown'}）。"
            card_msg_id = ""
            if self.feishu and (chat_id or self.cfg.feishu_chat_id):
                try:
                    card_msg_id = self.feishu.send_card(
                        chat_id or self.cfg.feishu_chat_id,
                        build_pr_reviewing_card(
                            rec,
                            triggered_by=sender_open_id,
                            reviewer_agent=agent_label,
                        ),
                    )
                    rec.card_message_id = card_msg_id
                    self.store.upsert_pr(rec)
                except Exception:
                    LOG.exception("Failed sending PR reviewing card for PR #%d", pr_num)
            if async_workers:
                if target_agent == "codex":
                    self._dispatch_codex_pr_review_async(rec, requested_by=sender_open_id)
                else:
                    self._start_pr_review_async(pr_num, head_sha=rec.head_sha)
            return None if card_msg_id else f"🔍 已收到指令，正在由 {agent_label} 对 PR #{pr_num} 进行只读审核，完成后将在本群弹出确认卡片。"

        # Direct Feishu dispatch: `@Bot 派单 <任务描述>` (no GitHub Issue needed!)
        m_dir = _DIRECT_DISPATCH_RE.match(cleaned)
        if m_dir:
            raw_desc = m_dir.group(1).strip()
            if not raw_desc:
                return "请在 `派单` 后附上具体任务描述，例如：`@机器人 派单 修复顶栏窄屏时间重叠`"
            first_line = raw_desc.splitlines()[0].strip()[:120]
            clean_title, clean_body, risk = evaluate_issue_risk(
                raw_title=first_line,
                raw_body=raw_desc,
                author_association="OWNER",
                user_type="User",
            )
            tid = self.store.next_feishu_task_id()
            rec = IssueRecord(
                repo=self.cfg.github_repo,
                issue_number=0,
                title=clean_title,
                html_url="",
                author=sender_open_id,
                author_association="OWNER",
                risk_level=risk.level,
                risk_flags=list(risk.flags),
                status="triaging",
                task_id=tid,
                source="feishu",
                raw_request_body=clean_body,
            )
            self.store.upsert(rec)
            card_msg_id = ""
            if self.feishu and (chat_id or self.cfg.feishu_chat_id):
                try:
                    card_msg_id = self.feishu.send_card(
                        chat_id or self.cfg.feishu_chat_id,
                        build_triaging_card(rec, triggered_by=sender_open_id),
                    )
                    rec.confirm_message_id = card_msg_id
                    self.store.upsert(rec)
                except Exception:
                    LOG.exception("Failed sending triaging card for direct Feishu task %s", tid)
            if async_workers:
                self._start_triage_async(tid, sender_open_id, card_msg_id)
            return None if card_msg_id else f"🔍 已创建飞书派单 [{tid}]，正在只读核对源码，完成后将弹出确认卡片。"

        # Trigger triage on an existing GitHub Issue (`核对 #12`) or Feishu Task (`核对 FS-1`)
        m = _TASK_CMD_RE.search(cleaned)
        if m:
            raw_id = m.group(1) or m.group(2)
            tid = normalize_task_id(raw_id)
            ok, rec = self.store.try_transition(
                tid,
                {"quarantined", "awaiting_confirm", "failed", "ignored"},
                "triaging",
            )
            if not ok and rec is None and tid.startswith("GH-"):
                issue_num = int(tid[3:])
                self.store.upsert(
                    IssueRecord(
                        repo=self.cfg.github_repo,
                        issue_number=issue_num,
                        title=f"Issue #{issue_num}",
                        html_url=f"https://github.com/{self.cfg.github_repo}/issues/{issue_num}",
                        author="unknown",
                        author_association="NONE",
                        risk_level="low",
                        risk_flags=[],
                        status="triaging",
                        task_id=tid,
                        source="github",
                    )
                )
                ok = True
            if ok:
                if async_workers:
                    self._start_triage_async(tid, sender_open_id)
                return f"🔍 已收到指令，正在对 {tid} 进行只读源码核对，完成后会在本群弹出确认卡片。"
            return f"{tid} 当前已在处理中或已派发（status={rec.status if rec else 'unknown'}）。"

        return None

    def poll_github_once(self, async_workers: bool = True) -> list[int]:
        """Checks GitHub for newly opened issues; snapshots baseline on first startup."""
        issues = list_open_github_issues(self.cfg)
        if not self.store.is_baseline_initialized():
            nums = [int(it["number"]) for it in issues]
            self.store.mark_baseline(nums)
            LOG.info("Initialized GitHub issue baseline with %d existing open issue(s): %s", len(nums), nums)
            return []

        triggered: list[int] = []
        for issue in reversed(issues):
            num = int(issue["number"])
            if self.store.is_seen_in_baseline(num) or self.store.get(num) is not None:
                continue
            user = issue.get("user") or {}
            if str(user.get("type", "User")).lower() == "bot":
                continue

            clean_title, clean_body, risk = evaluate_issue_risk(
                raw_title=issue.get("title"),
                raw_body=issue.get("body"),
                author_association=issue.get("author_association"),
                user_type=user.get("type", "User"),
            )
            html_url = str(issue.get("html_url", f"https://github.com/{self.cfg.github_repo}/issues/{num}"))
            labels = [
                str(lb.get("name", ""))
                for lb in (issue.get("labels") or [])
                if isinstance(lb, dict) and lb.get("name")
            ]

            # Two-stage human approval: ALL new GitHub Issues first land in Feishu as a review card
            # (`quarantined`) so admins explicitly click "同意审核" before Antigravity splits tasks.
            rec = IssueRecord(
                repo=self.cfg.github_repo,
                issue_number=num,
                title=clean_title,
                html_url=html_url,
                author=str(user.get("login", "unknown")),
                author_association=risk.author_association,
                risk_level=risk.level,
                risk_flags=list(risk.flags),
                status="quarantined",
                task_id=f"GH-{num}",
                source="github",
            )
            self.store.upsert(rec)
            if self.feishu and self.cfg.feishu_chat_id:
                card = build_feishu_incoming_card(
                    repo=self.cfg.github_repo,
                    issue_number=num,
                    author=rec.author,
                    html_url=html_url,
                    labels=labels,
                    clean_title=clean_title,
                    clean_body=clean_body,
                    risk=risk,
                    interactive_buttons=True,
                )
                try:
                    msg_id = self.feishu.send_card(
                        self.cfg.feishu_chat_id,
                        card,
                        dedup_uuid=f"gh-{num}-opened",
                    )
                    rec.confirm_message_id = msg_id
                    self.store.upsert(rec)
                except Exception:
                    LOG.exception("Failed sending review card for Issue #%d", num)
            triggered.append(num)
            LOG.info("Queued Issue #%d in Feishu for human review (author=%s risk=%s)", num, rec.author, risk.level)
        return triggered


def run_bridge() -> None:
    try:
        import lark_oapi as lark
        from lark_oapi.event.callback.model.p2_card_action_trigger import (
            P2CardActionTrigger,
            P2CardActionTriggerResponse,
        )
    except ImportError as exc:
        raise SystemExit(
            "Missing `lark-oapi`. Install dependencies first:\n"
            "  python -m pip install -r tools/feishu-triage/requirements.txt"
        ) from exc

    cfg = BridgeConfig.load()
    if not cfg.feishu_app_id or not cfg.feishu_app_secret:
        raise SystemExit(
            "FEISHU_APP_ID / FEISHU_APP_SECRET not configured.\n"
            "Copy tools/feishu-triage/.env.example to %LOCALAPPDATA%\\DeskPad\\feishu_triage.env and fill in values."
        )

    store = TriageStateStore(cfg.state_dir)
    controller = TriageBridgeController(cfg, store)

    if cfg.github_poll_interval_sec > 0:
        def _poll_loop() -> None:
            while True:
                try:
                    controller.poll_github_once(async_workers=True)
                except Exception:
                    LOG.exception("GitHub issue poll cycle failed")
                time.sleep(cfg.github_poll_interval_sec)

        threading.Thread(target=_poll_loop, name="github-issue-poller", daemon=True).start()
        LOG.info("Started GitHub Issue poller (repo=%s interval=%ds)", cfg.github_repo, cfg.github_poll_interval_sec)

    # Startup catch-up for Antigravity (runs ONCE immediately on boot; pure push afterwards unless poll > 0)
    if cfg.feishu_chat_id and cfg.enable_local_antigravity_dev:
        def _ag_inbox_loop() -> None:
            warned_scope = False
            while True:
                try:
                    claimed = controller.consume_antigravity_feishu_inbox_once(async_spawn=True)
                    if claimed:
                        LOG.info("Antigravity Feishu inbox caught up %d dispatch(es): %s", len(claimed), claimed)
                    else:
                        LOG.info("Antigravity startup Feishu inbox check complete: no missed offline dispatches.")
                    pr_results = controller.consume_codex_pr_review_results_once()
                    if pr_results:
                        LOG.info("Caught up %d Codex PR review result(s): %s", len(pr_results), pr_results)
                    warned_scope = False
                except Exception as exc:
                    if not warned_scope:
                        LOG.warning("Antigravity Feishu inbox check note: %s", exc)
                        warned_scope = True
                if cfg.antigravity_inbox_poll_sec <= 0:
                    LOG.info("Antigravity pure push mode active (zero periodic polling after startup catch-up).")
                    return
                time.sleep(cfg.antigravity_inbox_poll_sec)

        threading.Thread(target=_ag_inbox_loop, name="antigravity-feishu-inbox", daemon=True).start()
        LOG.info(
            "Started Antigravity Feishu startup catch-up (chat_id=%s fallback_poll=%ds)",
            cfg.feishu_chat_id,
            cfg.antigravity_inbox_poll_sec,
        )

    def _on_card_action(data: P2CardActionTrigger) -> P2CardActionTriggerResponse:
        operator_id = ""
        open_msg_id = ""
        action_val: dict[str, Any] = {}
        try:
            ev = data.event
            if ev and ev.operator and ev.operator.open_id:
                operator_id = str(ev.operator.open_id)
            if ev and ev.context and ev.context.open_message_id:
                open_msg_id = str(ev.context.open_message_id)
            if ev and ev.action and isinstance(ev.action.value, dict):
                action_val = ev.action.value
        except Exception:
            LOG.exception("Failed parsing card action payload")
        resp_dict = controller.handle_card_action(
            operator_open_id=operator_id,
            action_value=action_val,
            open_message_id=open_msg_id,
            async_workers=True,
        )
        return P2CardActionTriggerResponse(resp_dict)

    def _on_message(data: Any) -> None:
        try:
            ev = data.event
            sender = ev.sender
            msg = ev.message
            if not sender or not msg or msg.message_type != "text":
                return
            sender_type = str(sender.sender_type or "")
            open_id = str((sender.sender_id.open_id if sender.sender_id else "") or "")
            chat_id = str(msg.chat_id or "")
            content_obj = json.loads(msg.content or "{}")
            text = str(content_obj.get("text", ""))
            reply = controller.handle_group_message(
                sender_type=sender_type,
                sender_open_id=open_id,
                chat_id=chat_id,
                text=text,
                async_workers=True,
            )
            if reply and controller.feishu and chat_id:
                controller.feishu.send_text(chat_id, reply)
        except Exception:
            LOG.exception("Failed handling incoming Feishu message")

    event_handler = (
        lark.EventDispatcherHandler.builder("", "")
        .register_p2_card_action_trigger(_on_card_action)
        .register_p2_im_message_receive_v1(_on_message)
        .build()
    )

    LOG.info(
        "Connecting Feishu Long Connection (app_id=%s chat_id=%s approvers=%d)...",
        cfg.feishu_app_id,
        cfg.feishu_chat_id or "<unset>",
        len(cfg.approver_open_ids),
    )
    ws_client = lark.ws.Client(
        cfg.feishu_app_id,
        cfg.feishu_app_secret,
        event_handler=event_handler,
        log_level=lark.LogLevel.INFO,
    )
    ws_client.start()


if __name__ == "__main__":
    run_bridge()
