#!/usr/bin/env python3
"""DeskPad Local Feishu Long-Connection Triage & Multi-AI Dispatch Bridge.

Runs locally behind NAT with ZERO public server / domain via Feishu WebSocket
Long Connection (`lark_oapi.ws.Client`):
- Receives `card.action.trigger` callbacks for Quarantine Release, Assignment Mode
  Toggle, Confirm & Dispatch, and Cancel buttons (strict `APPROVER_OPEN_IDS`
  whitelist + atomic idempotency).
- Receives `im.message.receive_v1` for whitelisted human commands (`@Bot 核对 #N`,
  `状态`, `whoami`) while strictly ignoring all bot senders (zero loop risk).
- Optionally polls GitHub for newly opened Issues so trusted Owner/Collaborator
  issues enter read-only Antigravity triage automatically while untrusted external
  issues stay safely quarantined until human click.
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
    build_confirmation_card,
    build_dispatch_group_text,
    build_dispatched_card,
    build_ignored_card,
    build_triaging_card,
)
from config import BridgeConfig
from dispatcher import (
    FeishuClient,
    fetch_github_issue,
    list_open_github_issues,
    notify_codex_webhook_if_configured,
    post_github_dispatch_comment_and_labels,
    spawn_antigravity_dev,
    spawn_antigravity_triage,
)
from state import IssueRecord, TriageStateStore, resolve_effective_tasks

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

_ISSUE_NUM_CMD_RE = re.compile(r"(?:核对|检查|triage|check)\s*#?(\d+)", re.IGNORECASE)


class TriageBridgeController:
    """Core event handler decoupled from WebSocket transport so it is 100% unit-testable."""

    def __init__(
        self,
        cfg: BridgeConfig,
        store: TriageStateStore,
        feishu: FeishuClient | None = None,
    ) -> None:
        self.cfg = cfg
        self.store = store
        self.feishu = feishu or (
            FeishuClient(cfg.feishu_app_id, cfg.feishu_app_secret)
            if (cfg.feishu_app_id and cfg.feishu_app_secret)
            else None
        )

    def _start_triage_async(
        self,
        issue_number: int,
        triggered_by: str,
        card_message_id: str = "",
    ) -> None:
        def _worker() -> None:
            try:
                issue = fetch_github_issue(self.cfg, issue_number)
                user = issue.get("user") or {}
                clean_title, clean_body, risk = evaluate_issue_risk(
                    raw_title=issue.get("title"),
                    raw_body=issue.get("body"),
                    author_association=issue.get("author_association"),
                    user_type=user.get("type", "User"),
                )
                rec = self.store.get(issue_number) or IssueRecord(
                    repo=self.cfg.github_repo,
                    issue_number=issue_number,
                    title=clean_title,
                    html_url=str(issue.get("html_url", f"https://github.com/{self.cfg.github_repo}/issues/{issue_number}")),
                    author=str(user.get("login", "unknown")),
                    author_association=risk.author_association,
                    risk_level=risk.level,
                    risk_flags=list(risk.flags),
                    status="triaging",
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
                LOG.exception("Triage launch failed for Issue #%d", issue_number)
                self.store.try_transition(
                    issue_number,
                    {"triaging", "quarantined", "awaiting_confirm"},
                    "failed",
                    error_message=str(exc),
                )
                if self.feishu and self.cfg.feishu_chat_id:
                    try:
                        self.feishu.send_text(
                            self.cfg.feishu_chat_id,
                            f"⚠️ Issue #{issue_number} 自动核对启动失败：{exc}",
                        )
                    except Exception:
                        pass

        threading.Thread(target=_worker, name=f"triage-{issue_number}", daemon=True).start()

    def _dispatch_confirmed_async(self, rec: IssueRecord) -> None:
        def _worker() -> None:
            plan = rec.plan or {}
            ag_tasks, cx_tasks = resolve_effective_tasks(plan, rec.mode, rec.issue_number)
            gh_url = ""

            # Channel 1: GitHub Issue comment + labels (lets Codex or external listeners claim reliably)
            if self.cfg.enable_github_dispatch_comment:
                try:
                    gh_url = post_github_dispatch_comment_and_labels(self.cfg, rec)
                    rec.gh_comment_url = gh_url
                    self.store.upsert(rec)
                    LOG.info("Posted GitHub dispatch comment for Issue #%d -> %s", rec.issue_number, gh_url)
                except Exception:
                    LOG.exception("GitHub dispatch comment failed for Issue #%d", rec.issue_number)

            # Channel 2: Feishu group @AI dispatch broadcast
            if self.feishu and self.cfg.feishu_chat_id:
                try:
                    dispatch_text = build_dispatch_group_text(rec, self.cfg)
                    self.feishu.send_text(self.cfg.feishu_chat_id, dispatch_text)
                    if rec.confirm_message_id and gh_url:
                        self.feishu.update_card(rec.confirm_message_id, build_dispatched_card(rec, self.cfg))
                except Exception:
                    LOG.exception("Feishu dispatch broadcast failed for Issue #%d", rec.issue_number)

            # Optional Channel 3: Codex direct webhook (if teammate exposes one)
            if cx_tasks and self.cfg.codex_webhook_url:
                try:
                    notify_codex_webhook_if_configured(self.cfg, rec, cx_tasks)
                    LOG.info("Notified Codex webhook for Issue #%d", rec.issue_number)
                except Exception:
                    LOG.exception("Codex webhook notification failed for Issue #%d", rec.issue_number)

            # Local Channel 4: Spawn Antigravity Dev conversation on isolated branch
            if ag_tasks and self.cfg.enable_local_antigravity_dev:
                try:
                    conv_id = spawn_antigravity_dev(self.cfg, rec, ag_tasks)
                    LOG.info("Spawned Antigravity dev conversation for Issue #%d (conv=%s)", rec.issue_number, conv_id)
                except Exception:
                    LOG.exception("Failed to spawn Antigravity dev conversation for Issue #%d", rec.issue_number)

        threading.Thread(target=_worker, name=f"dispatch-{rec.issue_number}", daemon=True).start()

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
        try:
            issue_number = int(action_value.get("issue_number", 0))
        except (TypeError, ValueError):
            issue_number = 0

        if issue_number <= 0:
            return {"toast": {"type": "error", "content": "无效的 Issue 编号"}}

        if action in ("approve_quarantine", "start_triage"):
            existing = self.store.get(issue_number)
            if existing is None:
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
                    )
                )
            ok, rec = self.store.try_transition(
                issue_number,
                {"quarantined", "failed", "ignored"},
                "triaging",
                confirm_message_id=open_message_id or existing.confirm_message_id,
            )
            if not ok or rec is None:
                cur_status = rec.status if rec else "unknown"
                return {
                    "toast": {
                        "type": "info",
                        "content": f"Issue #{issue_number} 当前状态为 {cur_status}，无需重复触发",
                    }
                }
            if async_workers:
                self._start_triage_async(issue_number, operator_open_id, open_message_id)
            return {
                "toast": {"type": "success", "content": f"已放行，正在只读核对 Issue #{issue_number}..."},
                "card": {"type": "raw", "data": build_triaging_card(rec, triggered_by=operator_open_id)},
            }

        if action == "set_mode":
            mode = str(action_value.get("mode", "")).strip()
            ok, rec = self.store.set_mode(issue_number, mode)
            if not ok or rec is None:
                return {"toast": {"type": "warning", "content": "当前状态不可切换分工模式"}}
            return {
                "toast": {"type": "info", "content": "已切换分工模式，请确认后点击分发"},
                "card": {"type": "raw", "data": build_confirmation_card(rec, self.cfg)},
            }

        if action == "confirm_dispatch":
            ok, rec = self.store.try_transition(
                issue_number,
                {"awaiting_confirm"},
                "dispatched",
                approved_by=operator_open_id,
                dispatched_at=time.time(),
                confirm_message_id=open_message_id or (self.store.get(issue_number).confirm_message_id if self.store.get(issue_number) else ""),
            )
            if not ok or rec is None:
                cur = rec.status if rec else "unknown"
                return {
                    "toast": {
                        "type": "warning",
                        "content": f"Issue #{issue_number} 已处于 {cur} 状态，已拦截重复派发",
                    }
                }
            if async_workers:
                self._dispatch_confirmed_async(rec)
            return {
                "toast": {"type": "success", "content": f"✅ 已确认！正在向群内与 GitHub 分发 Issue #{issue_number} 任务"},
                "card": {"type": "raw", "data": build_dispatched_card(rec, self.cfg)},
            }

        if action in ("cancel_plan", "ignore_issue"):
            existing = self.store.get(issue_number)
            if existing is None:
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
                    )
                )
            ok, rec = self.store.try_transition(
                issue_number,
                {"quarantined", "awaiting_confirm", "failed"},
                "ignored",
                approved_by=operator_open_id,
            )
            if not ok or rec is None:
                return {"toast": {"type": "info", "content": "该任务已分发或已完成，无法取消"}}
            reason = "忽略" if action == "ignore_issue" else "取消分配"
            return {
                "toast": {"type": "info", "content": f"已{reason} Issue #{issue_number}"},
                "card": {"type": "raw", "data": build_ignored_card(rec, operator_open_id, reason)},
            }

        return {"toast": {"type": "warning", "content": f"未知操作：{action}"}}

    def handle_group_message(
        self,
        sender_type: str,
        sender_open_id: str,
        chat_id: str,
        text: str,
        async_workers: bool = True,
    ) -> str | None:
        """Handles human group commands; strictly ignores ALL bot messages to prevent loops."""
        if sender_type.lower() != "user":
            return None

        cleaned = re.sub(r"@_user_\d+", "", text or "").strip()
        if cleaned.lower() in ("whoami", "我的id", "id"):
            return f"你的 open_id: `{sender_open_id}`\n当前群 chat_id: `{chat_id}`"

        if not self.cfg.is_approver(sender_open_id):
            return None

        if cleaned.lower() in ("状态", "status"):
            recent = self.store.list_recent(limit=8)
            if not recent:
                return "当前暂无追踪中的 Issue 核对/派发记录。"
            lines = ["📊 近期 Issue 协作状态："]
            for r in recent:
                lines.append(f"- #{r.issue_number} [{r.status} | {r.mode}] {r.title}")
            return "\n".join(lines)

        m = _ISSUE_NUM_CMD_RE.search(cleaned)
        if m:
            issue_num = int(m.group(1))
            ok, rec = self.store.try_transition(
                issue_num,
                {"quarantined", "awaiting_confirm", "failed", "ignored"},
                "triaging",
            )
            if not ok and rec is None:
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
                    )
                )
                ok = True
            if ok:
                if async_workers:
                    self._start_triage_async(issue_num, sender_open_id)
                return f"🔍 已收到指令，正在对 Issue #{issue_num} 进行只读源码核对，完成后会在本群弹出确认卡片。"
            return f"Issue #{issue_num} 当前已在处理中或已派发（status={rec.status if rec else 'unknown'}）。"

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

            if risk.requires_human_release:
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
                )
                self.store.upsert(rec)
                # Send quarantine card if GitHub Actions hasn't already sent one (deduped by uuid).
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
                            dedup_uuid=f"local-quarantine-{num}",
                        )
                        rec.confirm_message_id = msg_id
                        self.store.upsert(rec)
                    except Exception:
                        LOG.exception("Failed sending local quarantine card for Issue #%d", num)
                LOG.info("Quarantined untrusted/high-risk Issue #%d (author=%s risk=%s)", num, rec.author, risk.level)
            else:
                rec = IssueRecord(
                    repo=self.cfg.github_repo,
                    issue_number=num,
                    title=clean_title,
                    html_url=html_url,
                    author=str(user.get("login", "unknown")),
                    author_association=risk.author_association,
                    risk_level=risk.level,
                    risk_flags=list(risk.flags),
                    status="triaging",
                )
                self.store.upsert(rec)
                if self.feishu and self.cfg.feishu_chat_id:
                    try:
                        msg_id = self.feishu.send_card(
                            self.cfg.feishu_chat_id,
                            build_triaging_card(rec),
                            dedup_uuid=f"local-triage-{num}",
                        )
                        rec.confirm_message_id = msg_id
                        self.store.upsert(rec)
                    except Exception:
                        LOG.exception("Failed sending triaging card for Issue #%d", num)
                if async_workers:
                    self._start_triage_async(num, triggered_by="", card_message_id=rec.confirm_message_id)
                triggered.append(num)
                LOG.info("Auto-started read-only triage for trusted Issue #%d", num)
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
