#!/usr/bin/env python3
"""DeskPad automated release planner, version bumper, Chinese release notes builder, and Feishu notifier.

Pure Python 3 standard library (zero pip dependencies).
Used by `.github/workflows/release.yml` when triggered from Feishu (`合并并打包发版` / `@DeskPad 发版`)
or manual GitHub Actions `workflow_dispatch`.
"""

from __future__ import annotations

import argparse
import hashlib
import hmac
import json
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

SEMVER_RE = re.compile(r"^v?(\d+)\.(\d+)\.(\d+)$")
CONVENTIONAL_RE = re.compile(r"^([a-zA-Z]+)(?:\(([^)]+)\))?(!)?:\s*(.+)$")
INTERNAL_SCOPES = frozenset({"workflow", "ci", "release", "ops"})
RELEASE_SYNC_BRANCH_RE = re.compile(r"^chore/release-version-v\d+\.\d+\.\d+$")
RELEASE_SYNC_BOT_LOGINS = frozenset({"deskpad-reviewer[bot]", "app/deskpad-reviewer"})
ALLOWED_RELEASE_SYNC_FILES = frozenset(
    {
        "crates/deskpad/Cargo.toml",
        "Cargo.lock",
        "packaging/DeskPad.iss",
        "packaging/AppxManifest.xml",
        "README.md",
        "docs/ARCHITECTURE.md",
    }
)
UTF8_BOM = b"\xef\xbb\xbf"
_HEX64_RE = re.compile(r"\b[0-9a-fA-F]{64}\b")
_GIT_SHA40_RE = re.compile(r"^[0-9a-f]{40}$")
_INSTALLER_REF_RE = re.compile(r"DeskPad-Setup-[^\s`\"']+\.exe", re.IGNORECASE)
_FEISHU_AT_RE = re.compile(r"<\s*/?\s*at\b[^>]*>", re.IGNORECASE)
_MASS_MENTION_RE = re.compile(r"(?i)(?:@all\b|@everyone\b|@here\b|@所有人)")
_CTRL_CHARS_RE = re.compile(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f\u200b-\u200f\u202a-\u202e\u2066-\u2069]")
_MD_LINK_RE = re.compile(r"!?\[([^\]]*)\]\((?:[^()]*|\([^()]*\))*\)")


def _strip_markdown_links(text: str) -> str:
    """Flattens Markdown links/images `[label](url)` into plain `label` to prevent card phishing."""
    s = text
    for _ in range(5):
        updated = _MD_LINK_RE.sub(r"\1", s)
        if updated == s:
            break
        s = updated
    return s


def _detect_newline(raw_bytes: bytes) -> str:
    """Preserves CRLF vs LF line endings when rewriting repository text files."""
    crlf = raw_bytes.count(b"\r\n")
    lf_only = raw_bytes.count(b"\n") - crlf
    return "\r\n" if crlf > 0 and crlf >= lf_only else "\n"


def _read_text_preserving_format(path: Path, *, require_bom: bool = False) -> tuple[str, bool, str]:
    raw = path.read_bytes()
    has_bom = raw.startswith(UTF8_BOM)
    if has_bom:
        raw = raw[len(UTF8_BOM) :]
    nl = _detect_newline(raw)
    text = raw.decode("utf-8").replace("\r\n", "\n")
    return text, (has_bom or require_bom), nl


def _write_text_preserving_format(path: Path, text: str, *, with_bom: bool, newline: str) -> None:
    payload = text.replace("\n", newline).encode("utf-8")
    if with_bom:
        payload = UTF8_BOM + payload
    path.write_bytes(payload)


def sanitize_untrusted_text(raw: str, redact_hashes: bool = False) -> str:
    """Strips control/BiDi chars, Feishu `<at>`/mass-mention tags, and optionally redacts SHA256/installer spoofs."""
    s = _CTRL_CHARS_RE.sub("", str(raw or ""))
    for _ in range(5):
        updated = _FEISHU_AT_RE.sub("", s)
        if updated == s:
            break
        s = updated
    if _FEISHU_AT_RE.search(s):
        s = s.replace("<", "").replace(">", "")
    s = _MASS_MENTION_RE.sub("[mention]", s)
    if redact_hashes:
        s = _HEX64_RE.sub("[redacted-hash]", s)
        s = _INSTALLER_REF_RE.sub("[installer]", s)
    return s.strip()


def parse_semver(raw: str) -> tuple[int, int, int]:
    m = SEMVER_RE.match(str(raw or "").strip())
    if not m:
        raise ValueError(f"Invalid SemVer string: {raw!r} (expected X.Y.Z or vX.Y.Z)")
    return int(m.group(1)), int(m.group(2)), int(m.group(3))


def is_minor_bump_subject(subject: str) -> bool:
    """Returns True when a commit subject represents a user-facing `feat` (triggers minor +1)."""
    m = CONVENTIONAL_RE.match(str(subject or "").strip())
    if not m:
        return False
    ctype = m.group(1).lower()
    scope = (m.group(2) or "").strip().lower()
    if ctype != "feat":
        return False
    if scope in INTERNAL_SCOPES:
        return False
    return True


def compute_next_version(
    current_version: str,
    commit_subjects: list[str],
    override_version: str = "",
) -> tuple[str, str]:
    """Computes `(next_version, bump_kind)` where bump_kind is `manual`, `minor`, or `patch`."""
    cur_maj, cur_min, cur_pat = parse_semver(current_version)
    ov = str(override_version or "").strip()
    if ov:
        maj, min_, pat = parse_semver(ov)
        if (maj, min_, pat) <= (cur_maj, cur_min, cur_pat):
            raise ValueError(
                f"Manual override version {maj}.{min_}.{pat} must be greater than current version "
                f"{cur_maj}.{cur_min}.{cur_pat}"
            )
        return f"{maj}.{min_}.{pat}", "manual"

    if any(is_minor_bump_subject(s) for s in commit_subjects):
        return f"{cur_maj}.{cur_min + 1}.0", "minor"
    return f"{cur_maj}.{cur_min}.{cur_pat + 1}", "patch"


def bump_version_files(repo_root: Path, new_version: str) -> list[str]:
    """Updates version strings in DeskPad's canonical files while preserving line endings and DeskPad.iss UTF-8 BOM."""
    parse_semver(new_version)
    changed: list[str] = []

    # 1. crates/deskpad/Cargo.toml (first version line under [package])
    cargo_toml = repo_root / "crates" / "deskpad" / "Cargo.toml"
    if cargo_toml.is_file():
        text, with_bom, nl = _read_text_preserving_format(cargo_toml)
        updated, n = re.subn(
            r'^(version\s*=\s*")[^"]+(")',
            rf'\g<1>{new_version}\g<2>',
            text,
            count=1,
            flags=re.MULTILINE,
        )
        if n == 0:
            raise RuntimeError(f"Could not find package version in {cargo_toml}")
        _write_text_preserving_format(cargo_toml, updated, with_bom=with_bom, newline=nl)
        changed.append("crates/deskpad/Cargo.toml")

    # 2. packaging/DeskPad.iss (MUST preserve UTF-8 BOM EF BB BF!)
    iss_file = repo_root / "packaging" / "DeskPad.iss"
    if iss_file.is_file():
        text, with_bom, nl = _read_text_preserving_format(iss_file, require_bom=True)
        updated, n = re.subn(
            r'^(#define\s+MyAppVersion\s+")[^"]+(")',
            rf'\g<1>{new_version}\g<2>',
            text,
            count=1,
            flags=re.MULTILINE,
        )
        if n == 0:
            raise RuntimeError(f"Could not find MyAppVersion in {iss_file}")
        _write_text_preserving_format(iss_file, updated, with_bom=with_bom, newline=nl)
        if not iss_file.read_bytes().startswith(UTF8_BOM):
            raise RuntimeError("UTF-8 BOM verification failed for packaging/DeskPad.iss")
        changed.append("packaging/DeskPad.iss")

    # 3. packaging/AppxManifest.xml (strictly anchored to `<Identity ... Version="X.Y.Z.0">`)
    appx = repo_root / "packaging" / "AppxManifest.xml"
    if appx.is_file():
        text, with_bom, nl = _read_text_preserving_format(appx)
        updated, n = re.subn(
            r'(<Identity\b[^>]*\bVersion=")\d+\.\d+\.\d+\.\d+(")',
            rf'\g<1>{new_version}.0\g<2>',
            text,
            count=1,
            flags=re.DOTALL,
        )
        if n > 0:
            _write_text_preserving_format(appx, updated, with_bom=with_bom, newline=nl)
            changed.append("packaging/AppxManifest.xml")

    # 4. README.md (title `(vX.Y.Z)` and installer `dist\DeskPad-Setup-X.Y.Z.exe`)
    readme = repo_root / "README.md"
    if readme.is_file():
        text, with_bom, nl = _read_text_preserving_format(readme)
        updated = re.sub(r"\(v\d+\.\d+\.\d+\)", f"(v{new_version})", text, count=1)
        updated = re.sub(
            r"DeskPad-Setup-\d+\.\d+\.\d+\.exe",
            f"DeskPad-Setup-{new_version}.exe",
            updated,
        )
        if updated != text:
            _write_text_preserving_format(readme, updated, with_bom=with_bom, newline=nl)
            changed.append("README.md")

    # 5. docs/ARCHITECTURE.md (deskpad crate version row)
    arch_doc = repo_root / "docs" / "ARCHITECTURE.md"
    if arch_doc.is_file():
        text, with_bom, nl = _read_text_preserving_format(arch_doc)
        updated, n = re.subn(
            r"(\|\s*\[`deskpad`\]\(\.\./crates/deskpad/Cargo\.toml\)\s*\|\s*`)\d+\.\d+\.\d+(`\s*\|)",
            rf"\g<1>{new_version}\g<2>",
            text,
            count=1,
        )
        if n > 0 and updated != text:
            _write_text_preserving_format(arch_doc, updated, with_bom=with_bom, newline=nl)
            changed.append("docs/ARCHITECTURE.md")

    return changed


def _git(repo_root: Path, *args: str) -> str:
    res = subprocess.run(
        ["git", *args],
        cwd=str(repo_root),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=30,
        check=False,
    )
    if res.returncode != 0:
        raise RuntimeError(f"git {' '.join(args)} failed: {res.stderr.strip() or res.stdout.strip()}")
    return res.stdout


def list_semver_tags(repo_root: Path) -> list[str]:
    """Lists `vX.Y.Z` tags in descending version order."""
    try:
        out = _git(repo_root, "tag", "--list", "v*", "--sort=-v:refname")
        return [line.strip() for line in out.splitlines() if SEMVER_RE.match(line.strip())]
    except Exception:
        return []


def detect_latest_semver_tag(repo_root: Path) -> str:
    """Returns the latest `vX.Y.Z` tag in git history, or falls back to `crates/deskpad/Cargo.toml`."""
    tags = list_semver_tags(repo_root)
    if tags:
        return tags[0]
    cargo_toml = repo_root / "crates" / "deskpad" / "Cargo.toml"
    if cargo_toml.is_file():
        m = re.search(r'^version\s*=\s*"(\d+\.\d+\.\d+)"', cargo_toml.read_text(encoding="utf-8"), re.MULTILINE)
        if m:
            return f"v{m.group(1)}"
    return "v0.0.0"


def detect_previous_semver_tag_before(repo_root: Path, target_tag: str) -> str:
    """Returns the highest `vX.Y.Z` tag strictly older than `target_tag`, or empty string."""
    target_ver = parse_semver(target_tag)
    for tag in list_semver_tags(repo_root):
        if parse_semver(tag) < target_ver:
            return tag
    return ""


def collect_commits_between_refs(repo_root: Path, prev_tag: str, end_ref: str) -> list[dict[str, str]]:
    """Collects non-merge commits in `prev_tag..end_ref` (fails loudly if `prev_tag` is missing)."""
    if prev_tag:
        # Verify prev_tag exists before running range log (avoids silent shallow-clone fallback!)
        existing = set(_git(repo_root, "tag", "--list", prev_tag).splitlines())
        if prev_tag not in existing:
            raise RuntimeError(f"Previous release tag {prev_tag!r} not found in git tags (ensure fetch-depth: 0).")
        rev_range = f"{prev_tag}..{end_ref}"
    else:
        rev_range = end_ref
    raw = _git(repo_root, "log", "--no-merges", rev_range, "--format=%H%x1f%an%x1f%ae%x1f%s%x1e")

    commits: list[dict[str, str]] = []
    for chunk in raw.split("\x1e"):
        chunk = chunk.strip()
        if not chunk:
            continue
        parts = chunk.split("\x1f")
        if len(parts) < 4:
            continue
        commits.append(
            {
                "sha": parts[0].strip(),
                "author_name": parts[1].strip(),
                "author_email": parts[2].strip(),
                "subject": parts[3].strip(),
                "github_login": "",
            }
        )
    return commits


def collect_commits_since_tag(repo_root: Path, prev_tag: str) -> list[dict[str, str]]:
    """Collects non-merge commits on HEAD since `prev_tag`."""
    return collect_commits_between_refs(repo_root, prev_tag, "HEAD")


def plan_release(
    repo_root: Path,
    *,
    repo: str,
    override_version: str = "",
    resume_existing_tag: bool = False,
    github_token: str = "",
) -> dict[str, Any]:
    """Plans a new release or resumes publishing an already-pushed tag."""
    ov = str(override_version or "").strip()
    if resume_existing_tag:
        if not ov:
            raise ValueError("--resume-existing-tag requires an explicit --version (e.g. v4.11.0).")
        maj, min_, pat = parse_semver(ov)
        next_ver = f"{maj}.{min_}.{pat}"
        tag = f"v{next_ver}"
        existing_tags = set(_git(repo_root, "tag", "--list", tag).splitlines())
        if tag not in existing_tags:
            raise ValueError(f"Cannot resume: release tag {tag} does not exist in git history.")
        prev_tag = detect_previous_semver_tag_before(repo_root, tag)
        commits = collect_commits_between_refs(repo_root, prev_tag, tag)
        enrich_github_logins(repo, commits, github_token)
        return {
            "repo": repo,
            "prev_tag": prev_tag,
            "version": next_ver,
            "tag": tag,
            "bump_kind": "resume",
            "resumed": True,
            "changed_files": [],
            "commits": commits,
        }

    prev_tag = detect_latest_semver_tag(repo_root)
    commits = collect_commits_since_tag(repo_root, prev_tag)
    if not ov and not commits:
        raise ValueError(
            f"No new commits found since {prev_tag}; refusing to bump an empty release version. "
            "Pass --version explicitly to override."
        )
    if ov:
        ov_maj, ov_min, ov_pat = parse_semver(ov)
        ov_tag = f"v{ov_maj}.{ov_min}.{ov_pat}"
        existing_tags = set(_git(repo_root, "tag", "--list", ov_tag).splitlines())
        if ov_tag in existing_tags:
            raise ValueError(
                f"Release tag {ov_tag} already exists; specify a newer version or re-run with "
                "--resume-existing-tag to retry publishing the existing tag."
            )
    subjects = [c["subject"] for c in commits]
    next_ver, bump_kind = compute_next_version(prev_tag, subjects, override_version=ov)
    tag = f"v{next_ver}"
    existing_tags = set(_git(repo_root, "tag", "--list", tag).splitlines())
    if tag in existing_tags:
        raise ValueError(
            f"Release tag {tag} already exists; specify a newer version or re-run with "
            "--resume-existing-tag to retry publishing the existing tag."
        )
    enrich_github_logins(repo, commits, github_token)
    changed = bump_version_files(repo_root, next_ver)
    return {
        "repo": repo,
        "prev_tag": prev_tag,
        "version": next_ver,
        "tag": tag,
        "bump_kind": bump_kind,
        "resumed": False,
        "changed_files": changed,
        "commits": commits,
    }


def enrich_github_logins(repo: str, commits: list[dict[str, str]], github_token: str) -> None:
    """Best-effort maps commit SHAs to real GitHub `@login`s via GitHub REST API."""
    if not github_token or not commits:
        return
    headers = {
        "Accept": "application/vnd.github+json",
        "Authorization": f"Bearer {github_token}",
        "User-Agent": "DeskPad-Release-Bot/1.0",
    }
    for c in commits[:30]:
        sha = c.get("sha", "")
        if not sha:
            continue
        try:
            req = urllib.request.Request(
                f"https://api.github.com/repos/{repo}/commits/{sha}",
                headers=headers,
                method="GET",
            )
            with urllib.request.urlopen(req, timeout=10) as resp:
                data = json.loads(resp.read().decode("utf-8", errors="replace"))
            login = str((data.get("author") or {}).get("login") or "").strip()
            if login and not login.endswith("[bot]"):
                c["github_login"] = login
        except Exception:
            continue


def _format_commit_bullet(commit: dict[str, str]) -> tuple[str, str] | None:
    """Returns `(category, markdown_bullet)` or None to omit internal CI/workflow commits from user notes."""
    subj = sanitize_untrusted_text(str(commit.get("subject") or ""), redact_hashes=True)
    if not subj:
        return None
    login = sanitize_untrusted_text(str(commit.get("github_login") or ""))
    by_suffix = f" — by @{login}" if login else ""

    m = CONVENTIONAL_RE.match(subj)
    if not m:
        return "other", f"- {subj}{by_suffix}"

    ctype = m.group(1).lower()
    scope = (m.group(2) or "").strip()
    desc = m.group(4).strip()
    if ctype == "ci" or scope.lower() in INTERNAL_SCOPES:
        return None
    scope_prefix = f"**{scope}**：" if scope else ""

    if ctype == "feat":
        cat = "feat"
    elif ctype == "perf":
        cat = "perf"
    elif ctype == "fix":
        cat = "fix"
    else:
        cat = "other"

    return cat, f"- {scope_prefix}{desc}{by_suffix}"


def compute_file_sha256(file_path: Path) -> tuple[str, int]:
    h = hashlib.sha256()
    size = 0
    with file_path.open("rb") as f:
        while True:
            chunk = f.read(65536)
            if not chunk:
                break
            size += len(chunk)
            h.update(chunk)
    return h.hexdigest(), size


def build_release_notes(
    *,
    repo: str,
    version: str,
    prev_tag: str,
    commits: list[dict[str, str]],
    installer_name: str = "",
    installer_sha256: str = "",
    installer_size_bytes: int = 0,
) -> str:
    """Builds clean Chinese GitHub Release notes compatible with DeskPad's in-app SHA256 updater."""
    buckets: dict[str, list[str]] = {"feat": [], "perf": [], "fix": [], "other": []}
    contributors: list[str] = []
    seen_logins: set[str] = set()
    owner_login = repo.split("/", 1)[0].lower() if "/" in repo else ""

    for c in commits:
        formatted = _format_commit_bullet(c)
        if formatted is None:
            continue
        login = sanitize_untrusted_text(str(c.get("github_login") or ""))
        if login and login.lower() not in seen_logins:
            seen_logins.add(login.lower())
            contributors.append(login)
        cat, bullet = formatted
        buckets[cat].append(bullet)

    lines: list[str] = [f"## DeskPad v{version}", ""]

    # Security invariant: place the authoritative installer SHA-256 block at the VERY TOP
    # before any commit-derived text so DeskPad's Atom-fallback `extract_sha256_from_body`
    # always binds to the genuine CI-computed hash and can never be preempted by commit titles.
    if installer_name and installer_sha256:
        size_mb = installer_size_bytes / (1024 * 1024) if installer_size_bytes > 0 else 0.0
        size_part = f"（{size_mb:.2f} MB）" if size_mb > 0 else ""
        lines.extend(
            [
                "### 📦 安装包校验",
                f"- `{installer_name}` SHA256: `{installer_sha256}`{size_part}",
                "",
            ]
        )

    non_owner = [u for u in contributors if u.lower() != owner_login]
    if non_owner:
        mentions = "、".join(f"@{u}" for u in non_owner)
        lines.append(f"感谢 {mentions} 参与本版本的贡献与改进！")
        lines.append("")

    section_defs = [
        ("feat", "### ✨ 新特性"),
        ("perf", "### ⚡ 性能优化"),
        ("fix", "### 🐛 问题修复"),
        ("other", "### 🔧 文档与工程改进"),
    ]
    any_entry = False
    for key, heading in section_defs:
        items = buckets[key]
        if items:
            any_entry = True
            lines.append(heading)
            lines.extend(items)
            lines.append("")

    if not any_entry:
        lines.append("例行维护与稳定性更新。")
        lines.append("")

    if prev_tag:
        lines.append(f"**完整变更对比**：https://github.com/{repo}/compare/{prev_tag}...v{version}")

    return "\n".join(lines).strip() + "\n"


def _feishu_send_card(app_id: str, app_secret: str, chat_id: str, card: dict[str, Any]) -> None:
    def _post(url: str, body: dict[str, Any], headers: dict[str, str] | None = None) -> dict[str, Any]:
        req_headers = {"Content-Type": "application/json; charset=utf-8"}
        if headers:
            req_headers.update(headers)
        req = urllib.request.Request(
            url,
            data=json.dumps(body, ensure_ascii=False).encode("utf-8"),
            headers=req_headers,
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=15) as resp:
            return json.loads(resp.read().decode("utf-8", errors="replace"))

    tok_resp = _post(
        "https://open.feishu.cn/open-apis/auth/v3/tenant_access_token/internal",
        {"app_id": app_id, "app_secret": app_secret},
    )
    token = str(tok_resp.get("tenant_access_token") or "")
    if not token:
        raise RuntimeError(f"Feishu token failed: {tok_resp}")

    send_resp = _post(
        "https://open.feishu.cn/open-apis/im/v1/messages?receive_id_type=chat_id",
        {
            "receive_id": chat_id,
            "msg_type": "interactive",
            "content": json.dumps(card, ensure_ascii=False),
        },
        headers={"Authorization": f"Bearer {token}"},
    )
    if send_resp.get("code") != 0:
        raise RuntimeError(f"Feishu send_card failed: {send_resp}")


def send_release_feishu_card(
    *,
    repo: str,
    version: str,
    bump_kind: str,
    release_url: str,
    download_url: str,
    installer_name: str,
    installer_sha256: str,
    notes_preview: str,
    triggered_by: str = "",
    sync_pr_status: str = "",
    is_error: bool = False,
    error_detail: str = "",
) -> None:
    app_id = os.environ.get("FEISHU_APP_ID", "").strip()
    app_secret = os.environ.get("FEISHU_APP_SECRET", "").strip()
    chat_id = os.environ.get("FEISHU_CHAT_ID", "").strip()
    if not (app_id and app_secret and chat_id):
        print("Feishu secrets not configured; skipping release notification.", file=sys.stderr)
        return

    bump_labels = {
        "minor": "次版本升级 (feat)",
        "patch": "修订版本升级 (fix/perf)",
        "manual": "手动指定版本",
        "resume": "断点续传重试发布",
        "published": "GitHub Release 发布",
    }
    bump_label = bump_labels.get(bump_kind, bump_kind)
    safe_trigger = sanitize_untrusted_text(triggered_by or "GitHub Actions")[:120]

    if is_error:
        safe_err = sanitize_untrusted_text(error_detail)[:800]
        card = {
            "config": {"wide_screen_mode": True},
            "header": {
                "template": "red",
                "title": {"tag": "plain_text", "content": f"❌ DeskPad v{version or '?'} 自动打包发版失败"},
            },
            "elements": [
                {
                    "tag": "markdown",
                    "content": f"**触发人**：{safe_trigger}\n**错误详情**：\n{safe_err}",
                },
                {
                    "tag": "action",
                    "actions": [
                        {
                            "tag": "button",
                            "text": {"tag": "plain_text", "content": "⚙️ 查看 Actions 构建日志"},
                            "type": "primary",
                            "url": release_url or f"https://github.com/{repo}/actions/workflows/release.yml",
                        }
                    ],
                },
            ],
        }
    else:
        preview_clean = re.sub(r"`", "", _strip_markdown_links(sanitize_untrusted_text(notes_preview))).strip()
        if len(preview_clean) > 900:
            preview_clean = preview_clean[:897] + "..."
        actions = [
            {
                "tag": "button",
                "text": {"tag": "plain_text", "content": "🌐 查看 GitHub Release 公告"},
                "type": "primary",
                "url": release_url,
            }
        ]
        if download_url:
            actions.append(
                {
                    "tag": "button",
                    "text": {"tag": "plain_text", "content": f"⬇️ 下载 {installer_name}"},
                    "type": "default",
                    "url": download_url,
                }
            )
        safe_sync_status = sanitize_untrusted_text(sync_pr_status)[:240]
        card = {
            "config": {"wide_screen_mode": True},
            "header": {
                "template": "green",
                "title": {"tag": "plain_text", "content": f"🎉 DeskPad v{version} 已自动打包并发布"},
            },
            "elements": [
                {
                    "tag": "markdown",
                    "content": (
                        f"**版本号**：v{version}（{bump_label}）\n"
                        + (f"**安装包**：{installer_name}\n" if installer_name else "")
                        + (f"**SHA256**：{installer_sha256[:24]}...\n" if installer_sha256 else "")
                        + f"**触发来源**：{safe_trigger}\n"
                        + (f"**版本同步 PR**：{safe_sync_status}\n" if safe_sync_status else "")
                        + "\n"
                        + f"**更新公告预览**：\n{preview_clean}"
                    ),
                },
                {"tag": "action", "actions": actions},
                {
                    "tag": "note",
                    "elements": [
                        {
                            "tag": "plain_text",
                            "content": "客户端顶栏更新提醒会自动检测到本版本，支持一键安全校验下载安装。",
                        }
                    ],
                },
            ],
        }

    _feishu_send_card(app_id, app_secret, chat_id, card)


def _write_github_output(pairs: dict[str, str]) -> None:
    out_path = os.environ.get("GITHUB_OUTPUT", "").strip()
    if not out_path:
        return
    with open(out_path, "a", encoding="utf-8") as f:
        for k, v in pairs.items():
            f.write(f"{k}={v}\n")


def parse_release_event_payload(event_obj: dict[str, Any], default_repo: str = "LukeNcCode/DeskPad") -> dict[str, str]:
    """Safely extracts Release fields from GitHub Actions `release` event JSON (`$GITHUB_EVENT_PATH`)."""
    rel = event_obj.get("release") if isinstance(event_obj, dict) else None
    if not isinstance(rel, dict):
        raise ValueError("Missing `release` object in GitHub event payload")
    repo = str((event_obj.get("repository") or {}).get("full_name") or default_repo).strip()
    tag = str(rel.get("tag_name") or "").strip()
    version = tag.lstrip("vV") or str(rel.get("name") or "").strip()
    release_url = str(rel.get("html_url") or f"https://github.com/{repo}/releases/tag/{tag}").strip()
    notes = str(rel.get("body") or "").strip()
    author = str((rel.get("author") or {}).get("login") or (event_obj.get("sender") or {}).get("login") or "GitHub").strip()

    installer_name = ""
    download_url = ""
    installer_sha256 = ""
    assets = rel.get("assets") if isinstance(rel.get("assets"), list) else []
    preferred = next(
        (a for a in assets if isinstance(a, dict) and str(a.get("name", "")).lower().endswith(".exe")),
        assets[0] if assets and isinstance(assets[0], dict) else None,
    )
    if preferred:
        installer_name = str(preferred.get("name") or "").strip()
        download_url = str(preferred.get("browser_download_url") or "").strip()
        digest = str(preferred.get("digest") or "").strip()
        if digest.lower().startswith("sha256:"):
            installer_sha256 = digest.split(":", 1)[1].strip()
    if not installer_sha256 and notes:
        m_sha = _HEX64_RE.search(notes)
        if m_sha:
            installer_sha256 = m_sha.group(0)

    return {
        "repo": repo,
        "version": version,
        "tag": tag,
        "release_url": release_url,
        "download_url": download_url,
        "installer_name": installer_name,
        "installer_sha256": installer_sha256,
        "notes_preview": notes,
        "triggered_by": author,
    }


def _normalize_sync_file_path(raw: Any) -> str:
    if not isinstance(raw, str):
        return ""
    return raw.strip().replace("\\", "/")


def is_release_sync_pr_candidate(
    *,
    author: str,
    head_ref: str,
    base_ref: str,
) -> bool:
    """Checks only actor/branch/base to decide whether to fetch PR files for full verification.

    Do NOT use this alone to skip notifications or authorize auto-merge.
    """
    if str(author or "").strip().lower() not in RELEASE_SYNC_BOT_LOGINS:
        return False
    if not RELEASE_SYNC_BRANCH_RE.match(str(head_ref or "").strip()):
        return False
    if str(base_ref or "").strip() != "main":
        return False
    return True


def _validate_sync_file_entries(
    raw_files: Any,
    *,
    expected_count: int | None = None,
    require_dict: bool = False,
) -> bool:
    if not isinstance(raw_files, list) or not raw_files:
        return False
    if expected_count is not None:
        if not isinstance(expected_count, int) or isinstance(expected_count, bool):
            return False
        if expected_count <= 0 or expected_count > len(ALLOWED_RELEASE_SYNC_FILES):
            return False
        if expected_count != len(raw_files):
            return False
    for item in raw_files:
        if isinstance(item, str):
            if require_dict:
                return False
            path = _normalize_sync_file_path(item)
            if not path or path not in ALLOWED_RELEASE_SYNC_FILES:
                return False
            continue
        if not isinstance(item, dict):
            return False
        raw_path = item.get("path") if "path" in item else item.get("filename")
        path = _normalize_sync_file_path(raw_path)
        if not path or path not in ALLOWED_RELEASE_SYNC_FILES:
            return False
        raw_status = item.get("changeType") if "changeType" in item else item.get("status")
        change_type = str(raw_status or "").strip().lower() if isinstance(raw_status, str) else ""
        if change_type == "renamed":
            raw_prev = (
                item.get("previous_filename")
                if "previous_filename" in item
                else item.get("previousPath")
            )
            prev_path = _normalize_sync_file_path(raw_prev)
            if not prev_path or prev_path not in ALLOWED_RELEASE_SYNC_FILES:
                return False
        elif change_type not in ("modified", "added"):
            return False
    return True


def is_pure_release_sync_pr(
    *,
    author: str,
    head_ref: str,
    base_ref: str,
    changed_files: list[str] | list[dict[str, Any]] | None,
    expected_file_count: int | None = None,
) -> bool:
    """Returns True iff a PR is strictly an automated release version-sync PR from `deskpad-reviewer[bot]`.

    Fail-closed: `changed_files` is required and `None`, empty lists, blank/non-string paths,
    disallowed `changeType`/`status` (including `RENAMED` whose previous path is missing or outside
    the allowlist), or `expected_file_count` mismatches all return False. Note that `Cargo.toml` and
    `DeskPad.iss` are build/installer inputs, so callers that auto-approve/auto-merge MUST also bind
    `headRefOid` to the exact commit built and pushed by `release.yml`.
    """
    if not is_release_sync_pr_candidate(author=author, head_ref=head_ref, base_ref=base_ref):
        return False
    return _validate_sync_file_entries(changed_files, expected_count=expected_file_count)


def is_pure_release_sync_pr_from_gh_view(
    pr_obj: dict[str, Any],
    *,
    expected_head_oid: str | None = None,
) -> bool:
    """Validates a `gh pr view --json author,headRefName,baseRefName,headRefOid,changedFiles,files` payload."""
    if not isinstance(pr_obj, dict):
        return False
    if expected_head_oid is not None:
        exp_sha = str(expected_head_oid).strip().lower()
        actual_sha = str(pr_obj.get("headRefOid") or "").strip().lower()
        if not _GIT_SHA40_RE.match(exp_sha) or actual_sha != exp_sha:
            return False
    author_obj = pr_obj.get("author")
    if isinstance(author_obj, dict):
        author = str(author_obj.get("login") or "")
    else:
        author = str(author_obj or "")
    head_ref = str(pr_obj.get("headRefName") or "")
    base_ref = str(pr_obj.get("baseRefName") or "")
    if not is_release_sync_pr_candidate(author=author, head_ref=head_ref, base_ref=base_ref):
        return False
    if "changedFiles" not in pr_obj:
        return False
    return _validate_sync_file_entries(
        pr_obj.get("files"),
        expected_count=pr_obj.get("changedFiles"),
        require_dict=True,
    )


def build_sync_pr_signature(secret: str, timestamp: int, raw_body: str) -> str:
    """Computes lowercase hex HMAC-SHA256(secret, `${timestamp}.${raw_body}`) matching Cloudflare Hub."""
    sec = str(secret or "").strip()
    if not sec:
        raise ValueError("Missing FEISHU_APP_SECRET for Hub HMAC signing.")
    msg = f"{int(timestamp)}.{raw_body}".encode("utf-8")
    return hmac.new(sec.encode("utf-8"), msg, hashlib.sha256).hexdigest()


def open_sync_pr_via_hub(
    *,
    repo: str,
    head: str,
    base: str = "main",
    title: str = "",
    body: str = "",
    hub_url: str = "https://feishu.2014288.xyz",
    feishu_app_secret: str = "",
    timeout: int = 15,
    timestamp: int | None = None,
) -> dict[str, Any]:
    """Requests DeskPad Feishu Hub to open the version-sync PR via GitHub App (`deskpad-reviewer[bot]`).

    Creating the PR with the installed GitHub App instead of `GITHUB_TOKEN` avoids GitHub Actions
    `action_required` suppression so CI runs automatically on version-sync PRs.
    """
    endpoint = f"{str(hub_url or '').strip().rstrip('/')}/api/release/sync-pr"
    parsed_ep = urllib.parse.urlparse(endpoint)
    if parsed_ep.scheme != "https" or (parsed_ep.hostname or "").lower() != "feishu.2014288.xyz":
        raise ValueError(f"Invalid or untrusted Hub URL for sync PR: {hub_url!r}")
    ts = int(time.time()) if timestamp is None else int(timestamp)
    payload = {
        "repo": str(repo or "").strip(),
        "head": str(head or "").strip(),
        "base": str(base or "main").strip(),
        "title": str(title or "").strip(),
        "body": str(body or "").strip(),
    }
    raw_body = json.dumps(payload, ensure_ascii=False, separators=(",", ":"))
    sig = build_sync_pr_signature(feishu_app_secret, ts, raw_body)
    req = urllib.request.Request(
        endpoint,
        data=raw_body.encode("utf-8"),
        headers={
            "Content-Type": "application/json; charset=utf-8",
            "User-Agent": "DeskPad-Release-Bot/1.0",
            "X-DeskPad-Timestamp": str(ts),
            "X-DeskPad-Signature": sig,
        },
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        data = json.loads(resp.read().decode("utf-8", errors="replace"))
    if not isinstance(data, dict) or not data.get("ok"):
        raise RuntimeError(f"Hub sync-pr failed: {data}")
    return data


def main() -> int:
    parser = argparse.ArgumentParser(description="DeskPad automated release helper.")
    parser.add_argument(
        "--mode",
        choices=("plan", "notes", "notify", "notify-event", "open-sync-pr", "check-sync-pr"),
        required=True,
    )
    parser.add_argument("--repo-root", type=Path, default=Path.cwd())
    parser.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY", "LukeNcCode/DeskPad"))
    parser.add_argument("--version", default="", help="Optional manual version override (e.g. v4.11.0)")
    parser.add_argument(
        "--resume-existing-tag",
        action="store_true",
        help="Resume publishing an already-pushed tag specified by --version (skips version bump/tag creation)",
    )
    parser.add_argument("--meta-file", type=Path, default=Path("release_meta.json"))
    parser.add_argument("--notes-file", type=Path, default=Path("release_notes.md"))
    parser.add_argument("--installer", type=Path, default=None)
    parser.add_argument("--release-url", default="")
    parser.add_argument("--download-url", default="")
    parser.add_argument("--triggered-by", default="")
    parser.add_argument("--sync-pr-status", default="")
    parser.add_argument("--failed", action="store_true")
    parser.add_argument("--error-detail", default="")
    parser.add_argument("--head", default="")
    parser.add_argument("--base", default="main")
    parser.add_argument("--title", default="")
    parser.add_argument("--body-file", type=Path, default=None)
    parser.add_argument("--out-json", type=Path, default=None)
    parser.add_argument("--pr-json", type=Path, default=None)
    parser.add_argument("--expected-head-oid", default=None)
    parser.add_argument("--hub-url", default=os.environ.get("DESKPAD_HUB_URL", "https://feishu.2014288.xyz"))
    args = parser.parse_args()

    repo_root = args.repo_root.resolve()
    gh_token = (os.environ.get("GITHUB_TOKEN") or "").strip()

    if args.mode == "plan":
        try:
            meta = plan_release(
                repo_root,
                repo=args.repo,
                override_version=args.version,
                resume_existing_tag=args.resume_existing_tag,
                github_token=gh_token,
            )
        except ValueError as exc:
            raise SystemExit(str(exc)) from exc
        args.meta_file.write_text(json.dumps(meta, ensure_ascii=False, indent=2), encoding="utf-8")
        _write_github_output(
            {
                "version": meta["version"],
                "tag": meta["tag"],
                "prev_tag": meta["prev_tag"],
                "bump_kind": meta["bump_kind"],
                "resumed": "true" if meta.get("resumed") else "false",
                "commit_count": str(len(meta["commits"])),
            }
        )
        print(
            f"Planned DeskPad release {meta['tag']} "
            f"(prev={meta['prev_tag']}, bump={meta['bump_kind']}, resumed={meta['resumed']}, commits={len(meta['commits'])})"
        )
        return 0

    if args.mode == "notes":
        meta = json.loads(args.meta_file.read_text(encoding="utf-8"))
        installer_name = ""
        installer_sha256 = ""
        installer_size = 0
        if args.installer and args.installer.is_file():
            installer_name = args.installer.name
            installer_sha256, installer_size = compute_file_sha256(args.installer)
        notes = build_release_notes(
            repo=meta["repo"],
            version=meta["version"],
            prev_tag=meta.get("prev_tag", ""),
            commits=meta.get("commits") or [],
            installer_name=installer_name,
            installer_sha256=installer_sha256,
            installer_size_bytes=installer_size,
        )
        args.notes_file.write_text(notes, encoding="utf-8")
        meta["installer_name"] = installer_name
        meta["installer_sha256"] = installer_sha256
        meta["installer_size_bytes"] = installer_size
        args.meta_file.write_text(json.dumps(meta, ensure_ascii=False, indent=2), encoding="utf-8")
        _write_github_output(
            {
                "installer_name": installer_name,
                "installer_sha256": installer_sha256,
            }
        )
        print(f"Generated release notes ({len(notes)} chars) with SHA256={installer_sha256[:16]}...")
        return 0

    if args.mode == "notify":
        meta = json.loads(args.meta_file.read_text(encoding="utf-8")) if args.meta_file.is_file() else {}
        notes = args.notes_file.read_text(encoding="utf-8") if args.notes_file.is_file() else ""
        send_release_feishu_card(
            repo=meta.get("repo") or args.repo,
            version=meta.get("version") or args.version.lstrip("v"),
            bump_kind=meta.get("bump_kind", "patch"),
            release_url=args.release_url,
            download_url=args.download_url,
            installer_name=meta.get("installer_name", ""),
            installer_sha256=meta.get("installer_sha256", ""),
            notes_preview=notes,
            triggered_by=args.triggered_by,
            sync_pr_status=args.sync_pr_status,
            is_error=args.failed,
            error_detail=args.error_detail,
        )
        print("Sent Feishu release notification.")
        return 0

    if args.mode == "notify-event":
        event_path = os.environ.get("GITHUB_EVENT_PATH", "").strip()
        if not event_path or not Path(event_path).is_file():
            raise SystemExit("GITHUB_EVENT_PATH not found for --mode notify-event")
        event_obj = json.loads(Path(event_path).read_text(encoding="utf-8"))
        info = parse_release_event_payload(event_obj, default_repo=args.repo)
        send_release_feishu_card(
            repo=info["repo"],
            version=info["version"],
            bump_kind="published",
            release_url=info["release_url"],
            download_url=info["download_url"],
            installer_name=info["installer_name"],
            installer_sha256=info["installer_sha256"],
            notes_preview=info["notes_preview"],
            triggered_by=info["triggered_by"],
        )
        print(f"Sent Feishu notification for published Release {info['tag']}.")
        return 0

    if args.mode == "open-sync-pr":
        body_text = args.body_file.read_text(encoding="utf-8") if args.body_file and args.body_file.is_file() else ""
        secret = (os.environ.get("FEISHU_APP_SECRET") or "").strip()
        res = open_sync_pr_via_hub(
            repo=args.repo,
            head=args.head,
            base=args.base,
            title=args.title,
            body=body_text,
            hub_url=args.hub_url,
            feishu_app_secret=secret,
        )
        if args.out_json:
            args.out_json.write_text(json.dumps(res, ensure_ascii=False, indent=2), encoding="utf-8")
        action_word = "Created" if res.get("created") else "Reused existing"
        print(f"{action_word} version-sync PR via GitHub App: #{res.get('pr_number')} {res.get('html_url')}")
        return 0

    if args.mode == "check-sync-pr":
        if not args.pr_json or not args.pr_json.is_file():
            raise SystemExit("--pr-json is required for --mode check-sync-pr")
        pr_obj = json.loads(args.pr_json.read_text(encoding="utf-8"))
        if is_pure_release_sync_pr_from_gh_view(
            pr_obj,
            expected_head_oid=args.expected_head_oid,
        ):
            print("Verified pure release version-sync PR.")
            return 0
        print("PR does not match strict pure release version-sync allowlist.", file=sys.stderr)
        return 2

    return 1


if __name__ == "__main__":
    raise SystemExit(main())
