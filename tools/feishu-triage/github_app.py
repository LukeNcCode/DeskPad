#!/usr/bin/env python3
"""GitHub App Bot client (RS256 JWT -> short-lived installation token -> PR review/merge).

Allows the Feishu triage bridge to post official GitHub Pull Request reviews
(`APPROVE` / `COMMENT` / `REQUEST_CHANGES`) and Squash merges as a dedicated
GitHub App bot (`<app-slug>[bot]`), eliminating "cannot approve your own PR"
conflicts for both repository owners and collaborators while executing in ~1-2s
with zero LLM token cost.
"""

from __future__ import annotations

import json
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from typing import Any


def _parse_iso8601_ts(raw: str) -> float:
    text = (raw or "").strip()
    if not text:
        return 0.0
    if text.endswith("Z"):
        text = text[:-1] + "+00:00"
    try:
        dt = datetime.fromisoformat(text)
        if dt.tzinfo is None:
            dt = dt.replace(tzinfo=timezone.utc)
        return dt.timestamp()
    except ValueError:
        return 0.0


def _format_github_http_error(exc: urllib.error.HTTPError) -> str:
    raw = ""
    try:
        raw = exc.read().decode("utf-8", errors="replace")
    except Exception:
        raw = ""
    msg = f"GitHub API HTTP {exc.code}"
    if raw:
        try:
            data = json.loads(raw)
            top_msg = str(data.get("message", "")).strip()
            details: list[str] = []
            for err in data.get("errors") or []:
                if isinstance(err, dict):
                    part = str(err.get("message") or err.get("code") or "").strip()
                    if part:
                        details.append(part)
                elif isinstance(err, str) and err.strip():
                    details.append(err.strip())
            if top_msg and details:
                msg = f"{msg}: {top_msg} ({'; '.join(details[:3])})"
            elif top_msg:
                msg = f"{msg}: {top_msg}"
        except Exception:
            msg = f"{msg}: {raw[:300]}"
    return msg


class GitHubAppClient:
    """Thread-safe GitHub App REST client with automatic JWT & installation token caching."""

    def __init__(
        self,
        app_id: str,
        private_key_path: Path | str,
        *,
        installation_id: str = "",
        app_slug: str = "",
        api_base: str = "https://api.github.com",
    ) -> None:
        self.app_id = str(app_id or "").strip()
        self.private_key_path = Path(private_key_path) if private_key_path else Path()
        self.installation_id = str(installation_id or "").strip()
        self.app_slug = str(app_slug or "").strip()
        self.api_base = api_base.rstrip("/")
        self._lock = threading.RLock()
        self._private_key_pem: str = ""
        self._token_cache: dict[str, tuple[str, float]] = {}  # repo -> (token, expires_at_ts)

    def is_configured(self) -> bool:
        return bool(self.app_id and str(self.private_key_path) and self.private_key_path.is_file())

    def _load_private_key(self) -> str:
        with self._lock:
            if not self._private_key_pem:
                if not self.private_key_path.is_file():
                    raise RuntimeError(f"GitHub App private key not found: {self.private_key_path}")
                self._private_key_pem = self.private_key_path.read_text(encoding="utf-8")
            return self._private_key_pem

    def build_app_jwt(self, now: float | None = None) -> str:
        """Signs a short-lived RS256 App JWT (valid 9 minutes, -60s skew per GitHub docs)."""
        try:
            import jwt
        except ImportError as exc:  # pragma: no cover - installed via requirements.txt
            raise RuntimeError(
                "Missing `PyJWT` / `cryptography`. Run: python -m pip install -r tools/feishu-triage/requirements.txt"
            ) from exc

        ts = int(now if now is not None else time.time())
        payload = {
            "iat": ts - 60,
            "exp": ts + 540,
            "iss": self.app_id,
        }
        pem = self._load_private_key()
        token = jwt.encode(payload, pem, algorithm="RS256")
        return token.decode("utf-8") if isinstance(token, bytes) else str(token)

    def _request_json(
        self,
        method: str,
        path: str,
        *,
        bearer_token: str,
        payload: dict[str, Any] | None = None,
        timeout: int = 25,
    ) -> Any:
        url = path if path.startswith("http") else f"{self.api_base}{path}"
        data = json.dumps(payload, ensure_ascii=False).encode("utf-8") if payload is not None else None
        headers = {
            "Accept": "application/vnd.github+json",
            "Authorization": f"Bearer {bearer_token}",
            "X-GitHub-Api-Version": "2022-11-28",
            "User-Agent": "DeskPad-Feishu-Triage-App/1.0",
        }
        if data is not None:
            headers["Content-Type"] = "application/json; charset=utf-8"
        req = urllib.request.Request(url, data=data, headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                raw = resp.read().decode("utf-8", errors="replace")
                return json.loads(raw) if raw else {}
        except urllib.error.HTTPError as exc:
            raise RuntimeError(_format_github_http_error(exc)) from exc

    def get_app_info(self) -> dict[str, Any]:
        """Fetches GitHub App metadata (`slug`, `name`, `id`) using App JWT."""
        app_jwt = self.build_app_jwt()
        info = self._request_json("GET", "/app", bearer_token=app_jwt)
        if isinstance(info, dict) and info.get("slug"):
            self.app_slug = str(info["slug"])
        return info if isinstance(info, dict) else {}

    def resolve_installation_id(self, repo: str) -> str:
        """Auto-discovers the repository's GitHub App installation ID if not explicitly configured."""
        with self._lock:
            if self.installation_id:
                return self.installation_id
        app_jwt = self.build_app_jwt()
        data = self._request_json("GET", f"/repos/{repo}/installation", bearer_token=app_jwt)
        inst_id = str((data or {}).get("id", "")).strip()
        if not inst_id:
            raise RuntimeError(
                f"GitHub App (id={self.app_id}) is not installed on `{repo}`. "
                "Install it under GitHub App -> Install App -> Only select repositories."
            )
        with self._lock:
            self.installation_id = inst_id
        return inst_id

    def get_installation_token(self, repo: str) -> str:
        """Returns a cached (or freshly minted) 1-hour installation access token scoped to `repo`."""
        now = time.time()
        with self._lock:
            cached = self._token_cache.get(repo)
            if cached and cached[1] - now > 300:
                return cached[0]

        inst_id = self.resolve_installation_id(repo)
        app_jwt = self.build_app_jwt(now=now)
        repo_name = repo.split("/", 1)[1] if "/" in repo else repo
        resp = self._request_json(
            "POST",
            f"/app/installations/{inst_id}/access_tokens",
            bearer_token=app_jwt,
            payload={"repositories": [repo_name]},
        )
        token = str((resp or {}).get("token", "")).strip()
        if not token:
            raise RuntimeError("GitHub App failed to issue an installation access token.")
        exp_ts = _parse_iso8601_ts(str(resp.get("expires_at", ""))) or (now + 3300)
        with self._lock:
            self._token_cache[repo] = (token, exp_ts)
        return token

    def get_pull_request(self, repo: str, pr_number: int) -> dict[str, Any]:
        token = self.get_installation_token(repo)
        data = self._request_json("GET", f"/repos/{repo}/pulls/{int(pr_number)}", bearer_token=token)
        return data if isinstance(data, dict) else {}

    def submit_pr_review(
        self,
        repo: str,
        pr_number: int,
        *,
        event: str,
        body: str,
    ) -> dict[str, Any]:
        """Posts an official GitHub Pull Request review (`APPROVE` / `COMMENT` / `REQUEST_CHANGES`)."""
        ev = str(event or "COMMENT").strip().upper()
        if ev not in ("APPROVE", "COMMENT", "REQUEST_CHANGES"):
            raise ValueError(f"Unsupported PR review event: {event}")
        token = self.get_installation_token(repo)
        payload = {
            "event": ev,
            "body": (body or "").strip() or f"PR #{pr_number} reviewed via DeskPad Feishu Triage.",
        }
        data = self._request_json(
            "POST",
            f"/repos/{repo}/pulls/{int(pr_number)}/reviews",
            bearer_token=token,
            payload=payload,
        )
        return data if isinstance(data, dict) else {}

    def squash_merge_pr(
        self,
        repo: str,
        pr_number: int,
        *,
        delete_branch: bool = True,
    ) -> dict[str, Any]:
        """Validates PR state and performs a Squash merge (plus head branch cleanup when safe)."""
        token = self.get_installation_token(repo)
        pr = self._request_json("GET", f"/repos/{repo}/pulls/{int(pr_number)}", bearer_token=token)
        if not isinstance(pr, dict):
            raise RuntimeError(f"Unable to read PR #{pr_number} metadata.")

        state = str(pr.get("state", "")).lower()
        if pr.get("merged"):
            return {
                "merged": True,
                "already_merged": True,
                "sha": str(pr.get("merge_commit_sha", "")),
                "html_url": str(pr.get("html_url", f"https://github.com/{repo}/pull/{pr_number}")),
                "branch_deleted": False,
                "message": "PR 已处于已合并状态。",
            }
        if state != "open":
            raise RuntimeError(f"PR #{pr_number} 当前状态为 `{state}`，无法合并。")
        if pr.get("draft"):
            raise RuntimeError(f"PR #{pr_number} 仍为 Draft（草稿），请先标记 Ready for review 再合并。")

        head = pr.get("head") or {}
        head_sha = str(head.get("sha", "")).strip()
        head_ref = str(head.get("ref", "")).strip()
        head_repo = str((head.get("repo") or {}).get("full_name", "")).strip()

        merge_payload: dict[str, Any] = {"merge_method": "squash"}
        if head_sha:
            merge_payload["sha"] = head_sha

        res = self._request_json(
            "PUT",
            f"/repos/{repo}/pulls/{int(pr_number)}/merge",
            bearer_token=token,
            payload=merge_payload,
        )
        if not isinstance(res, dict) or not res.get("merged"):
            raise RuntimeError(str((res or {}).get("message") or f"PR #{pr_number} Squash 合并未成功"))

        branch_deleted = False
        if (
            delete_branch
            and head_ref
            and head_ref.lower() not in ("main", "master")
            and head_repo.lower() == repo.lower()
        ):
            quoted_ref = urllib.parse.quote(head_ref, safe="/")
            try:
                self._request_json(
                    "DELETE",
                    f"/repos/{repo}/git/refs/heads/{quoted_ref}",
                    bearer_token=token,
                )
                branch_deleted = True
            except Exception:
                # Branch may already have been auto-deleted by repo settings; do not fail a succeeded merge.
                branch_deleted = False

        return {
            "merged": True,
            "already_merged": False,
            "sha": str(res.get("sha", "")),
            "message": str(res.get("message", "Pull Request successfully merged")),
            "html_url": str(pr.get("html_url", f"https://github.com/{repo}/pull/{pr_number}")),
            "head_ref": head_ref,
            "branch_deleted": branch_deleted,
        }
