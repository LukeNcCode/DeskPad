#!/usr/bin/env python3
"""DeskPad automated release planner, version bumper, Chinese release notes builder, and Feishu notifier.

Pure Python 3 standard library (zero pip dependencies).
Used by `.github/workflows/release.yml` when triggered from Feishu (`合并并打包发版` / `@DeskPad 发版`)
or manual GitHub Actions `workflow_dispatch`.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

SEMVER_RE = re.compile(r"^v?(\d+)\.(\d+)\.(\d+)$")
CONVENTIONAL_RE = re.compile(r"^([a-zA-Z]+)(?:\(([^)]+)\))?(!)?:\s*(.+)$")
INTERNAL_SCOPES = frozenset({"workflow", "ci", "release", "ops"})
UTF8_BOM = b"\xef\xbb\xbf"
_HEX64_RE = re.compile(r"\b[0-9a-fA-F]{64}\b")
_INSTALLER_REF_RE = re.compile(r"DeskPad-Setup-[^\s`\"']+\.exe", re.IGNORECASE)
_FEISHU_AT_RE = re.compile(r"<\s*/?\s*at\b[^>]*>", re.IGNORECASE)
_MASS_MENTION_RE = re.compile(r"(?i)(?:@all\b|@everyone\b|@here\b|@所有人)")
_CTRL_CHARS_RE = re.compile(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f\u200b-\u200f\u202a-\u202e\u2066-\u2069]")


def sanitize_untrusted_text(raw: str, redact_hashes: bool = False) -> str:
    """Strips control/BiDi chars, Feishu `<at>`/mass-mention tags, and optionally redacts SHA256/installer spoofs."""
    s = _CTRL_CHARS_RE.sub("", str(raw or ""))
    s = _FEISHU_AT_RE.sub("", s)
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
    """Updates version strings in DeskPad's 4 canonical files while strictly preserving DeskPad.iss UTF-8 BOM."""
    parse_semver(new_version)
    changed: list[str] = []

    # 1. crates/deskpad/Cargo.toml (first version line under [package])
    cargo_toml = repo_root / "crates" / "deskpad" / "Cargo.toml"
    if cargo_toml.is_file():
        text = cargo_toml.read_text(encoding="utf-8")
        updated, n = re.subn(
            r'^(version\s*=\s*")[^"]+(")',
            rf'\g<1>{new_version}\g<2>',
            text,
            count=1,
            flags=re.MULTILINE,
        )
        if n == 0:
            raise RuntimeError(f"Could not find package version in {cargo_toml}")
        cargo_toml.write_text(updated, encoding="utf-8", newline="\n")
        changed.append("crates/deskpad/Cargo.toml")

    # 2. packaging/DeskPad.iss (MUST preserve UTF-8 BOM EF BB BF!)
    iss_file = repo_root / "packaging" / "DeskPad.iss"
    if iss_file.is_file():
        raw_bytes = iss_file.read_bytes()
        if raw_bytes.startswith(UTF8_BOM):
            raw_bytes = raw_bytes[len(UTF8_BOM) :]
        text = raw_bytes.decode("utf-8")
        updated, n = re.subn(
            r'^(#define\s+MyAppVersion\s+")[^"]+(")',
            rf'\g<1>{new_version}\g<2>',
            text,
            count=1,
            flags=re.MULTILINE,
        )
        if n == 0:
            raise RuntimeError(f"Could not find MyAppVersion in {iss_file}")
        out_bytes = UTF8_BOM + updated.encode("utf-8")
        iss_file.write_bytes(out_bytes)
        if not iss_file.read_bytes().startswith(UTF8_BOM):
            raise RuntimeError("UTF-8 BOM verification failed for packaging/DeskPad.iss")
        changed.append("packaging/DeskPad.iss")

    # 3. packaging/AppxManifest.xml (strictly anchored to `<Identity ... Version="X.Y.Z.0">`)
    appx = repo_root / "packaging" / "AppxManifest.xml"
    if appx.is_file():
        text = appx.read_text(encoding="utf-8")
        updated, n = re.subn(
            r'(<Identity\b[^>]*\bVersion=")\d+\.\d+\.\d+\.\d+(")',
            rf'\g<1>{new_version}.0\g<2>',
            text,
            count=1,
            flags=re.DOTALL,
        )
        if n > 0:
            appx.write_text(updated, encoding="utf-8", newline="\n")
            changed.append("packaging/AppxManifest.xml")

    # 4. README.md (title `(vX.Y.Z)` and installer `dist\DeskPad-Setup-X.Y.Z.exe`)
    readme = repo_root / "README.md"
    if readme.is_file():
        text = readme.read_text(encoding="utf-8")
        updated = re.sub(r"\(v\d+\.\d+\.\d+\)", f"(v{new_version})", text, count=1)
        updated = re.sub(
            r"DeskPad-Setup-\d+\.\d+\.\d+\.exe",
            f"DeskPad-Setup-{new_version}.exe",
            updated,
        )
        if updated != text:
            readme.write_text(updated, encoding="utf-8", newline="\n")
            changed.append("README.md")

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


def detect_latest_semver_tag(repo_root: Path) -> str:
    """Returns the latest `vX.Y.Z` tag in git history, or falls back to `crates/deskpad/Cargo.toml`."""
    try:
        out = _git(repo_root, "tag", "--list", "v*", "--sort=-v:refname")
        for line in out.splitlines():
            tag = line.strip()
            if SEMVER_RE.match(tag):
                return tag
    except Exception:
        pass
    cargo_toml = repo_root / "crates" / "deskpad" / "Cargo.toml"
    if cargo_toml.is_file():
        m = re.search(r'^version\s*=\s*"(\d+\.\d+\.\d+)"', cargo_toml.read_text(encoding="utf-8"), re.MULTILINE)
        if m:
            return f"v{m.group(1)}"
    return "v0.0.0"


def collect_commits_since_tag(repo_root: Path, prev_tag: str) -> list[dict[str, str]]:
    """Collects non-merge commits on HEAD since `prev_tag` (fails loudly if git history is incomplete)."""
    if prev_tag:
        # Verify prev_tag exists before running range log (avoids silent shallow-clone fallback!)
        existing = set(_git(repo_root, "tag", "--list", prev_tag).splitlines())
        if prev_tag not in existing:
            raise RuntimeError(f"Previous release tag {prev_tag!r} not found in git tags (ensure fetch-depth: 0).")
        rev_range = f"{prev_tag}..HEAD"
    else:
        rev_range = "HEAD"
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
        login = str(c.get("github_login") or "").strip()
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
    is_error: bool = False,
    error_detail: str = "",
) -> None:
    app_id = os.environ.get("FEISHU_APP_ID", "").strip()
    app_secret = os.environ.get("FEISHU_APP_SECRET", "").strip()
    chat_id = os.environ.get("FEISHU_CHAT_ID", "").strip()
    if not (app_id and app_secret and chat_id):
        print("Feishu secrets not configured; skipping release notification.", file=sys.stderr)
        return

    bump_labels = {"minor": "次版本升级 (feat)", "patch": "修订版本升级 (fix/perf)", "manual": "手动指定版本"}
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
        preview_clean = re.sub(r"`", "", sanitize_untrusted_text(notes_preview)).strip()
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
                        f"**安装包**：{installer_name}\n"
                        f"**SHA256**：{installer_sha256[:24]}...\n"
                        f"**触发来源**：{safe_trigger}\n\n"
                        f"**更新公告预览**：\n{preview_clean}"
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


def main() -> int:
    parser = argparse.ArgumentParser(description="DeskPad automated release helper.")
    parser.add_argument("--mode", choices=("plan", "notes", "notify"), required=True)
    parser.add_argument("--repo-root", type=Path, default=Path.cwd())
    parser.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY", "LukeNcCode/DeskPad"))
    parser.add_argument("--version", default="", help="Optional manual version override (e.g. v4.11.0)")
    parser.add_argument("--meta-file", type=Path, default=Path("release_meta.json"))
    parser.add_argument("--notes-file", type=Path, default=Path("release_notes.md"))
    parser.add_argument("--installer", type=Path, default=None)
    parser.add_argument("--release-url", default="")
    parser.add_argument("--download-url", default="")
    parser.add_argument("--triggered-by", default="")
    parser.add_argument("--failed", action="store_true")
    parser.add_argument("--error-detail", default="")
    args = parser.parse_args()

    repo_root = args.repo_root.resolve()
    gh_token = (os.environ.get("GITHUB_TOKEN") or "").strip()

    if args.mode == "plan":
        prev_tag = detect_latest_semver_tag(repo_root)
        commits = collect_commits_since_tag(repo_root, prev_tag)
        enrich_github_logins(args.repo, commits, gh_token)
        subjects = [c["subject"] for c in commits]
        next_ver, bump_kind = compute_next_version(prev_tag, subjects, override_version=args.version)
        tag = f"v{next_ver}"
        existing_tags = set(_git(repo_root, "tag", "--list", tag).splitlines())
        if tag in existing_tags:
            raise SystemExit(f"Release tag {tag} already exists; specify a newer version.")
        changed = bump_version_files(repo_root, next_ver)
        meta = {
            "repo": args.repo,
            "prev_tag": prev_tag,
            "version": next_ver,
            "tag": tag,
            "bump_kind": bump_kind,
            "changed_files": changed,
            "commits": commits,
        }
        args.meta_file.write_text(json.dumps(meta, ensure_ascii=False, indent=2), encoding="utf-8")
        _write_github_output(
            {
                "version": next_ver,
                "tag": tag,
                "prev_tag": prev_tag,
                "bump_kind": bump_kind,
                "commit_count": str(len(commits)),
            }
        )
        print(f"Planned DeskPad release {tag} (prev={prev_tag}, bump={bump_kind}, commits={len(commits)})")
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
            is_error=args.failed,
            error_detail=args.error_detail,
        )
        print("Sent Feishu release notification.")
        return 0

    return 1


if __name__ == "__main__":
    raise SystemExit(main())
