#!/usr/bin/env python3
"""GitHub Actions entrypoint: sanitize new GitHub Issue and push card to Feishu.

Security invariants:
- Reads event payload exclusively from `$GITHUB_EVENT_PATH` (or GitHub REST API
  on `workflow_dispatch`), NEVER from shell-interpolated `${{ github.event.* }}`.
- Strips hidden HTML comments, zero-width/BiDi Unicode, and forged Feishu `<at>`.
- Preferred delivery via Feishu Self-Built App API (`FEISHU_APP_ID` +
  `FEISHU_APP_SECRET` + `FEISHU_CHAT_ID`) so interactive quarantine/triage
  buttons work with the local Long-Connection bridge.
- Optional fallback to Custom Group Bot Webhook (`FEISHU_WEBHOOK_URL` +
  optional `FEISHU_WEBHOOK_SECRET` HMAC-SHA256).
"""

from __future__ import annotations

import base64
import hashlib
import hmac
import json
import os
import re
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

# Allow importing sibling `issue_sanitizer.py` regardless of working directory.
sys.path.insert(0, str(Path(__file__).resolve().parent))
from issue_sanitizer import RiskReport, evaluate_issue_risk  # noqa: E402


def _http_post_json(
    url: str,
    payload: dict[str, Any],
    headers: dict[str, str] | None = None,
    timeout: int = 15,
) -> dict[str, Any]:
    body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
    req_headers = {"Content-Type": "application/json; charset=utf-8"}
    if headers:
        req_headers.update(headers)
    req = urllib.request.Request(url, data=body, headers=req_headers, method="POST")
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        raw = resp.read().decode("utf-8", errors="replace")
        return json.loads(raw) if raw else {}


def _http_get_json(url: str, headers: dict[str, str] | None = None, timeout: int = 15) -> dict[str, Any]:
    req = urllib.request.Request(url, headers=headers or {}, method="GET")
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        raw = resp.read().decode("utf-8", errors="replace")
        return json.loads(raw) if raw else {}


def _load_issue_payload() -> tuple[str, dict[str, Any]]:
    repo = os.environ.get("GITHUB_REPOSITORY", "").strip()
    event_name = os.environ.get("GITHUB_EVENT_NAME", "").strip()
    event_path = os.environ.get("GITHUB_EVENT_PATH", "").strip()

    if event_name == "workflow_dispatch":
        issue_num = os.environ.get("DISPATCH_ISSUE_NUMBER", "").strip()
        token = os.environ.get("GITHUB_TOKEN", "").strip()
        if not repo or not issue_num.isdigit():
            raise SystemExit("workflow_dispatch requires a numeric DISPATCH_ISSUE_NUMBER.")
        headers = {
            "Accept": "application/vnd.github+json",
            "User-Agent": "DeskPad-Issue-Triage",
        }
        if token:
            headers["Authorization"] = f"Bearer {token}"
        issue = _http_get_json(
            f"https://api.github.com/repos/{repo}/issues/{issue_num}",
            headers=headers,
        )
        return repo, issue

    if not event_path or not Path(event_path).is_file():
        raise SystemExit("GITHUB_EVENT_PATH is missing or unreadable.")

    event = json.loads(Path(event_path).read_text(encoding="utf-8"))
    issue = event.get("issue")
    if not isinstance(issue, dict):
        raise SystemExit("No `issue` object in GitHub event payload.")
    if not repo:
        repo = str(event.get("repository", {}).get("full_name", "")).strip()
    return repo, issue


_CARD_BODY_MAX_CHARS = 3500
_ITEM_HEADING_RE = re.compile(
    r"^\s*(?:#{1,4}\s+.+|(?:\d{1,2}|QA-\d{1,2})[\.、:：\)]\s+.+)$"
)


def _extract_outline_lines(clean_body: str, max_items: int = 24) -> list[str]:
    outline: list[str] = []
    for raw_line in clean_body.splitlines():
        line = raw_line.strip()
        if not line or len(line) < 4:
            continue
        if _ITEM_HEADING_RE.match(line):
            cleaned = re.sub(r"^#{1,4}\s+", "", line).strip()
            outline.append(cleaned[:90])
            if len(outline) >= max_items:
                break
    return outline


def build_feishu_incoming_card(
    repo: str,
    issue_number: int,
    author: str,
    html_url: str,
    labels: list[str],
    clean_title: str,
    clean_body: str,
    risk: RiskReport,
    interactive_buttons: bool = True,
) -> dict[str, Any]:
    """Builds a Feishu interactive card (safe, sanitized, optional action buttons)."""
    if risk.level == "high":
        template = "red"
        header_title = f"🚨 高危风险新 Issue #{issue_number}（已隔离）"
        status_line = "**安全状态**：检测到疑似恶意注入特征，已严格隔离，禁止 AI 自动读取。"
    elif risk.requires_human_release:
        template = "orange"
        header_title = f"🛡️ 外部新 Issue #{issue_number}（待人工放行核对）"
        status_line = "**安全状态**：提交者为外部用户，已进入隔离队列；需管理员确认放行后 AI 才可只读核对。"
    else:
        template = "blue"
        header_title = f"📥 新 Issue #{issue_number}（可信协作者 · 等待核对）"
        status_line = "**处理状态**：可信成员提交，本机 Antigravity 桥接将自动只读核对并输出任务分工确认卡。"

    trust_badge = (
        f"✅ 可信成员 (`{risk.author_association}`)"
        if risk.trusted_author
        else f"⚠️ 外部用户 (`{risk.author_association}`)"
    )
    risk_badge_map = {"low": "🟢 低", "medium": "🟡 中", "high": "🔴 高"}
    risk_badge = risk_badge_map.get(risk.level, risk.level)
    flags_line = f"\n**检测标签**：`{', '.join(risk.flags)}`" if risk.flags else ""
    labels_line = f"`{'`, `'.join(labels)}`" if labels else "无"

    if len(clean_body) <= _CARD_BODY_MAX_CHARS:
        body_section = f"**净化后完整正文（纯数据，已清除隐藏注释与非法 @）**：\n{clean_body}"
    else:
        outline = _extract_outline_lines(clean_body)
        outline_block = ""
        if outline:
            outline_md = "\n".join(f"- {item}" for item in outline)
            outline_block = f"**📑 超长正文自动目录（共 {len(clean_body)} 字，AI 核对将读取完整全文）**：\n{outline_md}\n\n"
        preview = clean_body[:2400].rstrip()
        body_section = (
            f"{outline_block}"
            f"**正文节选（前 2400 字，点击下方「🌐 查看原 Issue」可看完整版）**：\n{preview}\n"
            f"...\n_（卡片展示因飞书 30KB 限制已折叠剩余 {len(clean_body) - 2400} 字；AI 只读核对时仍会完整读取全部内容）_"
        )

    elements: list[dict[str, Any]] = [
        {
            "tag": "markdown",
            "content": (
                f"**标题**：{clean_title}\n"
                f"**仓库**：`{repo}` · **作者**：`@{author}`（{trust_badge}）\n"
                f"**标签**：{labels_line} · **注入风险**：{risk_badge}{flags_line}\n"
                f"{status_line}"
            ),
        },
        {"tag": "hr"},
        {
            "tag": "markdown",
            "content": body_section,
        },
    ]

    if interactive_buttons:
        action_buttons: list[dict[str, Any]] = []
        if risk.requires_human_release:
            action_buttons.append(
                {
                    "tag": "button",
                    "text": {"tag": "plain_text", "content": "🔍 放行并交由 AI 只读核对"},
                    "type": "primary",
                    "value": {
                        "action": "approve_quarantine",
                        "repo": repo,
                        "issue_number": issue_number,
                    },
                }
            )
        else:
            action_buttons.append(
                {
                    "tag": "button",
                    "text": {"tag": "plain_text", "content": "🔍 立即核对并生成分工"},
                    "type": "primary",
                    "value": {
                        "action": "start_triage",
                        "repo": repo,
                        "issue_number": issue_number,
                    },
                }
            )
        action_buttons.append(
            {
                "tag": "button",
                "text": {"tag": "plain_text", "content": "❌ 忽略"},
                "type": "danger",
                "value": {
                    "action": "ignore_issue",
                    "repo": repo,
                    "issue_number": issue_number,
                },
            }
        )
        action_buttons.append(
            {
                "tag": "button",
                "text": {"tag": "plain_text", "content": "🌐 查看原 Issue"},
                "type": "default",
                "url": html_url,
            }
        )
        elements.append({"tag": "action", "actions": action_buttons})
    else:
        elements.append(
            {
                "tag": "action",
                "actions": [
                    {
                        "tag": "button",
                        "text": {"tag": "plain_text", "content": "🌐 打开 GitHub Issue"},
                        "type": "primary",
                        "url": html_url,
                    }
                ],
            }
        )

    elements.append(
        {
            "tag": "note",
            "elements": [
                {
                    "tag": "plain_text",
                    "content": "DeskPad 安全防注入网关 · 仅白名单管理员可点击操作按钮",
                }
            ],
        }
    )

    return {
        "config": {"wide_screen_mode": True, "enable_forward": True},
        "header": {
            "template": template,
            "title": {"tag": "plain_text", "content": header_title},
        },
        "elements": elements,
    }


def _send_via_feishu_app(app_id: str, app_secret: str, chat_id: str, card: dict[str, Any], dedup_key: str) -> None:
    token_resp = _http_post_json(
        "https://open.feishu.cn/open-apis/auth/v3/tenant_access_token/internal",
        {"app_id": app_id, "app_secret": app_secret},
    )
    if token_resp.get("code") != 0 or not token_resp.get("tenant_access_token"):
        raise RuntimeError(f"Feishu tenant_access_token failed: code={token_resp.get('code')} msg={token_resp.get('msg')}")

    tenant_token = token_resp["tenant_access_token"]
    msg_resp = _http_post_json(
        "https://open.feishu.cn/open-apis/im/v1/messages?receive_id_type=chat_id",
        {
            "receive_id": chat_id,
            "msg_type": "interactive",
            "content": json.dumps(card, ensure_ascii=False),
            "uuid": dedup_key[:50],
        },
        headers={"Authorization": f"Bearer {tenant_token}"},
    )
    if msg_resp.get("code") != 0:
        raise RuntimeError(f"Feishu im/v1/messages failed: code={msg_resp.get('code')} msg={msg_resp.get('msg')}")
    print(f"Sent interactive Feishu App card cleanly (message_id={msg_resp.get('data', {}).get('message_id')}).")


def _send_via_webhook(webhook_url: str, webhook_secret: str, card: dict[str, Any]) -> None:
    payload: dict[str, Any] = {"msg_type": "interactive", "card": card}
    if webhook_secret:
        ts = str(int(time.time()))
        string_to_sign = f"{ts}\n{webhook_secret}"
        sign = base64.b64encode(
            hmac.new(string_to_sign.encode("utf-8"), digestmod=hashlib.sha256).digest()
        ).decode("utf-8")
        payload["timestamp"] = ts
        payload["sign"] = sign

    resp = _http_post_json(webhook_url, payload)
    code = resp.get("code", resp.get("StatusCode", 0))
    if code != 0:
        raise RuntimeError(f"Feishu webhook failed: {resp}")
    print("Sent Feishu webhook notification card cleanly.")


def main() -> int:
    repo, issue = _load_issue_payload()
    if "pull_request" in issue:
        print("Skipping pull request payload.")
        return 0

    user = issue.get("user") or {}
    user_type = str(user.get("type", "User"))
    if user_type.lower() == "bot":
        print("Skipping bot-authored issue to prevent automation loops.")
        return 0

    issue_number = int(issue["number"])
    author = str(user.get("login", "unknown"))
    html_url = str(issue.get("html_url", f"https://github.com/{repo}/issues/{issue_number}"))
    labels = [str(lb.get("name", "")) for lb in (issue.get("labels") or []) if isinstance(lb, dict) and lb.get("name")]

    clean_title, clean_body, risk = evaluate_issue_risk(
        raw_title=issue.get("title"),
        raw_body=issue.get("body"),
        author_association=issue.get("author_association"),
        user_type=user_type,
    )

    app_id = os.environ.get("FEISHU_APP_ID", "").strip()
    app_secret = os.environ.get("FEISHU_APP_SECRET", "").strip()
    chat_id = os.environ.get("FEISHU_CHAT_ID", "").strip()
    webhook_url = os.environ.get("FEISHU_WEBHOOK_URL", "").strip()
    webhook_secret = os.environ.get("FEISHU_WEBHOOK_SECRET", "").strip()

    if app_id and app_secret and chat_id:
        card = build_feishu_incoming_card(
            repo=repo,
            issue_number=issue_number,
            author=author,
            html_url=html_url,
            labels=labels,
            clean_title=clean_title,
            clean_body=clean_body,
            risk=risk,
            interactive_buttons=True,
        )
        event_action = os.environ.get("GITHUB_EVENT_ACTION", "opened")
        dedup_key = f"gh-{issue_number}-{event_action}-{int(time.time() // 60)}"
        _send_via_feishu_app(app_id, app_secret, chat_id, card, dedup_key)
        return 0

    if webhook_url:
        card = build_feishu_incoming_card(
            repo=repo,
            issue_number=issue_number,
            author=author,
            html_url=html_url,
            labels=labels,
            clean_title=clean_title,
            clean_body=clean_body,
            risk=risk,
            interactive_buttons=False,
        )
        _send_via_webhook(webhook_url, webhook_secret, card)
        return 0

    print(
        "Feishu delivery skipped: configure repository secrets "
        "(FEISHU_APP_ID + FEISHU_APP_SECRET + FEISHU_CHAT_ID, or FEISHU_WEBHOOK_URL). "
        "See docs/FEISHU_WORKFLOW.md."
    )
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except urllib.error.HTTPError as exc:
        body = exc.read().decode("utf-8", errors="replace") if exc.fp else ""
        print(f"HTTP error {exc.code}: {body}", file=sys.stderr)
        raise SystemExit(1)
