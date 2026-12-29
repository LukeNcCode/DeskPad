#!/usr/bin/env python3
"""Configuration loader for the DeskPad Feishu Long-Connection Triage Bridge."""

from __future__ import annotations

import dataclasses
import os
import shutil
from pathlib import Path

try:
    from dotenv import load_dotenv
except ImportError:  # pragma: no cover - optional when env vars are set externally
    load_dotenv = None


def _default_state_dir() -> Path:
    local_app_data = os.environ.get("LOCALAPPDATA")
    if local_app_data:
        return Path(local_app_data) / "DeskPad" / "feishu_triage_state"
    return Path.home() / ".deskpad_feishu_triage"


def _default_gh_cmd() -> str:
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
    found = shutil.which("gh")
    return found or "gh"


def _default_agentapi_cmd() -> str:
    local_bat = Path.home() / ".gemini" / "antigravity" / "bin" / "agentapi.bat"
    if local_bat.is_file():
        return str(local_bat)
    found = shutil.which("agentapi") or shutil.which("agentapi.bat")
    return found or "agentapi"


def _parse_csv_set(raw: str) -> frozenset[str]:
    return frozenset(part.strip() for part in raw.split(",") if part.strip())


@dataclasses.dataclass(frozen=True)
class BridgeConfig:
    feishu_app_id: str
    feishu_app_secret: str
    feishu_chat_id: str
    github_repo: str
    repo_local_path: Path
    approver_open_ids: frozenset[str]
    antigravity_bot_open_id: str
    antigravity_bot_name: str
    codex_bot_open_id: str
    codex_bot_name: str
    github_poll_interval_sec: int
    triage_model: str
    dev_model: str
    gh_cmd: str
    agentapi_cmd: str
    state_dir: Path
    enable_github_dispatch_comment: bool = True
    enable_local_antigravity_dev: bool = True
    codex_webhook_url: str = ""
    antigravity_inbox_poll_sec: int = 0
    github_reviewer_login: str = ""
    github_app_id: str = ""
    github_app_private_key_path: str = ""
    github_app_installation_id: str = ""
    github_app_bot_login: str = ""
    antigravity_approver_open_ids: frozenset[str] = frozenset()
    codex_approver_open_ids: frozenset[str] = frozenset()
    codex_bot_app_id: str = ""

    @classmethod
    def load(cls, env_file: Path | None = None) -> "BridgeConfig":
        bridge_dir = Path(__file__).resolve().parent
        repo_root = bridge_dir.parent.parent

        candidate_envs = []
        if env_file:
            candidate_envs.append(env_file)
        else:
            local_app_data = os.environ.get("LOCALAPPDATA")
            if local_app_data:
                candidate_envs.append(Path(local_app_data) / "DeskPad" / "feishu_triage.env")
            candidate_envs.append(bridge_dir / ".env")

        if load_dotenv is not None:
            for p in candidate_envs:
                if p.is_file():
                    load_dotenv(dotenv_path=p, override=False)

        poll_raw = os.environ.get("GITHUB_POLL_INTERVAL_SEC", "0").strip()
        try:
            poll_sec = max(0, int(poll_raw))
        except ValueError:
            poll_sec = 0

        ag_poll_raw = os.environ.get("ANTIGRAVITY_INBOX_POLL_INTERVAL_SEC", "0").strip()
        try:
            ag_poll_sec = max(0, int(ag_poll_raw))
        except ValueError:
            ag_poll_sec = 0

        return cls(
            feishu_app_id=os.environ.get("FEISHU_APP_ID", "").strip(),
            feishu_app_secret=os.environ.get("FEISHU_APP_SECRET", "").strip(),
            feishu_chat_id=os.environ.get("FEISHU_CHAT_ID", "").strip(),
            github_repo=os.environ.get("GITHUB_REPO", "LukeNcCode/DeskPad").strip(),
            repo_local_path=Path(os.environ.get("REPO_LOCAL_PATH", str(repo_root))).resolve(),
            approver_open_ids=_parse_csv_set(os.environ.get("APPROVER_OPEN_IDS", "")),
            antigravity_bot_open_id=os.environ.get("ANTIGRAVITY_BOT_OPEN_ID", "").strip(),
            antigravity_bot_name=os.environ.get("ANTIGRAVITY_BOT_NAME", "Antigravity").strip() or "Antigravity",
            codex_bot_open_id=os.environ.get("CODEX_BOT_OPEN_ID", "").strip(),
            codex_bot_name=os.environ.get("CODEX_BOT_NAME", "Codex").strip() or "Codex",
            github_poll_interval_sec=poll_sec,
            triage_model=os.environ.get("TRIAGE_MODEL", "pro").strip() or "pro",
            dev_model=os.environ.get("DEV_MODEL", "pro").strip() or "pro",
            gh_cmd=os.environ.get("GH_CMD", "").strip() or _default_gh_cmd(),
            agentapi_cmd=os.environ.get("AGENTAPI_CMD", "").strip() or _default_agentapi_cmd(),
            state_dir=Path(os.environ.get("TRIAGE_STATE_DIR", str(_default_state_dir()))),
            enable_github_dispatch_comment=os.environ.get("ENABLE_GITHUB_DISPATCH_COMMENT", "true").strip().lower()
            not in ("0", "false", "no"),
            enable_local_antigravity_dev=os.environ.get("ENABLE_LOCAL_ANTIGRAVITY_DEV", "true").strip().lower()
            not in ("0", "false", "no"),
            codex_webhook_url=os.environ.get("CODEX_WEBHOOK_URL", "").strip(),
            antigravity_inbox_poll_sec=ag_poll_sec,
            github_reviewer_login=os.environ.get("GITHUB_REVIEWER_LOGIN", "").strip(),
            github_app_id=os.environ.get("GITHUB_APP_ID", "").strip(),
            github_app_private_key_path=os.path.expandvars(
                os.environ.get("GITHUB_APP_PRIVATE_KEY_PATH", "").strip()
            ),
            github_app_installation_id=os.environ.get("GITHUB_APP_INSTALLATION_ID", "").strip(),
            github_app_bot_login=os.environ.get("GITHUB_APP_BOT_LOGIN", "").strip(),
            antigravity_approver_open_ids=_parse_csv_set(os.environ.get("ANTIGRAVITY_APPROVER_OPEN_IDS", "")),
            codex_approver_open_ids=_parse_csv_set(os.environ.get("CODEX_APPROVER_OPEN_IDS", "")),
            codex_bot_app_id=os.environ.get("CODEX_BOT_APP_ID", "").strip(),
        )

    def reviewer_agent_for_operator(self, open_id: str | None) -> str:
        """Routes PR read-only audit to the clicking user's own AI (`codex` or `antigravity`)."""
        oid = (open_id or "").strip()
        if oid and oid in self.codex_approver_open_ids:
            return "codex"
        return "antigravity"

    def operator_audit_label(self, open_id: str | None) -> str:
        """Returns a human-readable identifier for GitHub review audit footers."""
        oid = (open_id or "").strip()
        if not oid:
            return "maintainer"
        if oid in self.codex_approver_open_ids:
            return f"Codex-user ({oid})"
        if oid in self.antigravity_approver_open_ids:
            return f"Antigravity-user ({oid})"
        return oid

    def has_github_app(self) -> bool:
        """Returns True when a dedicated GitHub App Bot (App ID + PEM private key) is configured."""
        return bool(
            self.github_app_id
            and self.github_app_private_key_path
            and Path(self.github_app_private_key_path).is_file()
        )

    def effective_github_reviewer_login(self) -> str:
        """Returns the GitHub identity used to post PR reviews (App Bot if configured, else repo owner)."""
        if self.has_github_app():
            bot = self.github_app_bot_login.strip().lstrip("@")
            return bot or "deskpad-reviewer[bot]"
        if self.github_reviewer_login:
            return self.github_reviewer_login.strip().lstrip("@")
        if "/" in self.github_repo:
            return self.github_repo.split("/", 1)[0].strip().lstrip("@")
        return ""

    def is_approver(self, open_id: str | None) -> bool:
        """Fail-closed authorization: empty whitelist ALWAYS denies button actions."""
        if not open_id or not self.approver_open_ids:
            return False
        return open_id.strip() in self.approver_open_ids
