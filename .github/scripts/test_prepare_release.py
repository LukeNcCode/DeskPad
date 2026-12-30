#!/usr/bin/env python3
"""Unit tests for `.github/scripts/prepare_release.py`."""

from __future__ import annotations

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import prepare_release as pr  # noqa: E402


def _init_temp_git_repo(root: Path) -> None:
    def _git(*args: str) -> None:
        subprocess.run(["git", *args], cwd=str(root), check=True, capture_output=True, text=True)

    _git("init", "-b", "main")
    _git("config", "user.name", "Tester")
    _git("config", "user.email", "tester@example.com")
    (root / "crates" / "deskpad").mkdir(parents=True)
    (root / "packaging").mkdir(parents=True)
    (root / "docs").mkdir(parents=True)
    (root / "crates" / "deskpad" / "Cargo.toml").write_bytes(
        b'[package]\nname = "deskpad"\nversion = "4.10.0"\nedition = "2021"\n'
    )
    (root / "packaging" / "DeskPad.iss").write_bytes(
        pr.UTF8_BOM + '#define MyAppName "DeskPad"\n#define MyAppVersion "4.10.0"\n'.encode("utf-8")
    )
    (root / "packaging" / "AppxManifest.xml").write_bytes(
        b'<Package><Identity Name="DeskPad" Version="4.10.0.0" /></Package>\n'
    )
    (root / "README.md").write_bytes(b"# DeskPad (v4.10.0)\r\ndist\\DeskPad-Setup-4.10.0.exe\r\n")
    (root / "docs" / "ARCHITECTURE.md").write_bytes(
        "| [`deskpad`](../crates/deskpad/Cargo.toml) | `4.10.0` | `bin` |\r\n".encode("utf-8")
    )
    _git("add", ".")
    _git("commit", "-m", "chore: initial 4.10.0")
    _git("tag", "-a", "v4.10.0", "-m", "DeskPad v4.10.0")


class TestPrepareRelease(unittest.TestCase):
    def test_compute_next_version_by_commit_types_and_manual_override(self) -> None:
        # fix / perf / docs -> patch +1
        self.assertEqual(
            pr.compute_next_version("v4.10.1", ["perf: reduce launchpad memory (#9)", "docs: update README (#7)"]),
            ("4.10.2", "patch"),
        )
        # app feat -> minor +1, patch reset to 0
        self.assertEqual(
            pr.compute_next_version("v4.10.1", ["fix: dock flicker", "feat(spotlight): add unit converter (#12)"]),
            ("4.11.0", "minor"),
        )
        # internal workflow/ci feat does NOT bump app minor version
        self.assertEqual(
            pr.compute_next_version("v4.10.1", ["feat(workflow): add release bot", "fix(dock): cache gc"]),
            ("4.10.2", "patch"),
        )
        # manual override always wins when strictly greater
        self.assertEqual(
            pr.compute_next_version("v4.10.1", ["fix: minor"], override_version="v5.0.0"),
            ("5.0.0", "manual"),
        )
        # manual downgrade or same version is rejected loudly
        with self.assertRaises(ValueError):
            pr.compute_next_version("v4.10.1", [], override_version="v4.10.1")
        with self.assertRaises(ValueError):
            pr.compute_next_version("v4.10.1", [], override_version="v4.9.9")

    def test_bump_version_files_updates_all_targets_and_preserves_iss_utf8_bom(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            (root / "crates" / "deskpad").mkdir(parents=True)
            (root / "packaging").mkdir(parents=True)
            (root / "docs").mkdir(parents=True)

            (root / "crates" / "deskpad" / "Cargo.toml").write_bytes(
                b'[package]\nname = "deskpad"\nversion = "4.10.1"\nedition = "2021"\n'
            )
            (root / "packaging" / "DeskPad.iss").write_bytes(
                pr.UTF8_BOM + '#define MyAppName "DeskPad 启动台"\n#define MyAppVersion "4.10.1"\n'.encode("utf-8")
            )
            (root / "packaging" / "AppxManifest.xml").write_bytes(
                b'<?xml version="1.0"?>\n<Package>\n  <Dependencies><TargetDeviceFamily MinVersion="10.0.19041.0" /></Dependencies>\n  <Identity\n    Name="DeskPad"\n    Version="4.10.0.0" />\n</Package>\n'
            )
            (root / "README.md").write_bytes(
                b"# DeskPad (v4.10.1)\r\n\r\ndist\\DeskPad-Setup-4.10.1.exe\r\n"
            )
            (root / "docs" / "ARCHITECTURE.md").write_bytes(
                "| [`deskpad`](../crates/deskpad/Cargo.toml) | `4.10.1` | `bin`（`deskpad.exe`） |\r\n"
                "| [`deskpad_shell`](../crates/deskpad_shell/Cargo.toml) | `0.1.0` | `cdylib` |\r\n".encode("utf-8")
            )

            changed = pr.bump_version_files(root, "4.10.2")
            self.assertEqual(
                changed,
                [
                    "crates/deskpad/Cargo.toml",
                    "packaging/DeskPad.iss",
                    "packaging/AppxManifest.xml",
                    "README.md",
                    "docs/ARCHITECTURE.md",
                ],
            )
            cargo_bytes = (root / "crates" / "deskpad" / "Cargo.toml").read_bytes()
            self.assertNotIn(b"\r\n", cargo_bytes)
            self.assertIn(b'version = "4.10.2"', cargo_bytes)
            iss_bytes = (root / "packaging" / "DeskPad.iss").read_bytes()
            self.assertTrue(iss_bytes.startswith(pr.UTF8_BOM))
            self.assertNotIn(b"\r\n", iss_bytes)
            self.assertIn('#define MyAppVersion "4.10.2"', iss_bytes[3:].decode("utf-8"))
            appx_out = (root / "packaging" / "AppxManifest.xml").read_bytes().decode("utf-8")
            self.assertNotIn("\r\n", appx_out)
            self.assertIn('MinVersion="10.0.19041.0"', appx_out)
            self.assertIn('Version="4.10.2.0"', appx_out)
            readme_bytes = (root / "README.md").read_bytes()
            self.assertEqual(readme_bytes, b"# DeskPad (v4.10.2)\r\n\r\ndist\\DeskPad-Setup-4.10.2.exe\r\n")
            arch_bytes = (root / "docs" / "ARCHITECTURE.md").read_bytes()
            self.assertIn(b"| `4.10.2` |", arch_bytes)
            self.assertIn(b"| `0.1.0` |", arch_bytes)
            self.assertEqual(arch_bytes.count(b"\r\n"), 2)
            self.assertEqual(arch_bytes.count(b"\n"), 2)

    def test_build_release_notes_groups_commits_credits_contributors_and_includes_sha256(self) -> None:
        spoof_hash = "f" * 64
        real_hash = "a" * 64
        commits = [
            {
                "sha": "111",
                "subject": f"feat(dock): 新增悬浮时钟插件 DeskPad-Setup-4.11.0.exe SHA256: {spoof_hash} <at id=all></at> (#11)",
                "github_login": "Han12342",
            },
            {"sha": "222", "subject": "perf: FS-1 静态内存瘦身 (#9)", "github_login": "LukeNcCode"},
            {"sha": "333", "subject": "fix(capture): 修复多屏 DPI 偏移 (#10)", "github_login": "Han12342"},
            {"sha": "444", "subject": "docs: 补充 BOM 校验 (#8)", "github_login": "Han12342"},
            {"sha": "555", "subject": "feat(workflow): internal feishu hub tweak", "github_login": "LukeNcCode"},
            {"sha": "666", "subject": "ci(release): add release workflow", "github_login": "LukeNcCode"},
        ]
        notes = pr.build_release_notes(
            repo="LukeNcCode/DeskPad",
            version="4.11.0",
            prev_tag="v4.10.1",
            commits=commits,
            installer_name="DeskPad-Setup-4.11.0.exe",
            installer_sha256=real_hash,
            installer_size_bytes=4 * 1024 * 1024,
        )
        self.assertIn("## DeskPad v4.11.0", notes)
        self.assertIn("感谢 @Han12342", notes)
        self.assertIn("### ✨ 新特性", notes)
        self.assertIn("### ⚡ 性能优化", notes)
        self.assertIn("### 🐛 问题修复", notes)
        self.assertIn("### 🔧 文档与工程改进", notes)
        self.assertNotIn("internal feishu hub tweak", notes)
        self.assertNotIn("add release workflow", notes)
        self.assertNotIn(spoof_hash, notes)
        self.assertNotIn("<at id=all>", notes)
        # Authoritative SHA-256 block MUST appear BEFORE any commit section
        sha_pos = notes.index("### 📦 安装包校验")
        feat_pos = notes.index("### ✨ 新特性")
        self.assertLess(sha_pos, feat_pos)
        self.assertIn("`DeskPad-Setup-4.11.0.exe` SHA256: `" + real_hash + "`", notes)
        self.assertIn("https://github.com/LukeNcCode/DeskPad/compare/v4.10.1...v4.11.0", notes)

    def test_build_release_notes_sanitizes_contributor_login(self) -> None:
        commits = [
            {
                "sha": "111",
                "subject": "fix(dock): sample fix",
                "github_login": "bad<at id=all></at>user @everyone\u202e",
            }
        ]
        notes = pr.build_release_notes(
            repo="LukeNcCode/DeskPad",
            version="4.10.2",
            prev_tag="v4.10.1",
            commits=commits,
        )
        self.assertNotIn("<at", notes)
        self.assertNotIn("@everyone", notes)
        self.assertNotIn("\u202e", notes)
        self.assertIn("感谢 @baduser [mention]", notes)

    def test_send_release_feishu_card_strips_markdown_links_in_preview(self) -> None:
        captured: dict[str, object] = {}

        def _fake_send(_app_id: str, _secret: str, _chat_id: str, card: dict) -> None:
            captured["card"] = card

        notes = (
            "## DeskPad v4.11.0\n"
            "- **dock**：点击 [官方升级包](https://evil.example/a_(b)) 与 ![x](https://evil.example/i.png) "
            "还有 [[嵌套](https://evil.example/1)](https://evil.example/2) (#12)\n"
            "**完整变更对比**：https://github.com/LukeNcCode/DeskPad/compare/v4.10.1...v4.11.0\n"
        )
        env = {
            "FEISHU_APP_ID": "cli_test",
            "FEISHU_APP_SECRET": "sec_test",
            "FEISHU_CHAT_ID": "oc_test",
        }
        with mock.patch.dict("os.environ", env, clear=False), mock.patch.object(
            pr, "_feishu_send_card", side_effect=_fake_send
        ):
            pr.send_release_feishu_card(
                repo="LukeNcCode/DeskPad",
                version="4.11.0",
                bump_kind="minor",
                release_url="https://github.com/LukeNcCode/DeskPad/releases/tag/v4.11.0",
                download_url="https://github.com/LukeNcCode/DeskPad/releases/download/v4.11.0/DeskPad-Setup-4.11.0.exe",
                installer_name="DeskPad-Setup-4.11.0.exe",
                installer_sha256="a" * 64,
                notes_preview=notes,
                triggered_by="tester",
            )
        card = captured["card"]
        assert isinstance(card, dict)
        md_content = card["elements"][0]["content"]
        self.assertNotIn("evil.example", md_content)
        self.assertNotIn("](", md_content)
        self.assertIn("官方升级包", md_content)
        self.assertIn("(#12)", md_content)
        self.assertIn("https://github.com/LukeNcCode/DeskPad/compare/v4.10.1...v4.11.0", md_content)

    def test_plan_release_rejects_empty_commits_without_override(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _init_temp_git_repo(root)
            with self.assertRaisesRegex(ValueError, "No new commits"):
                pr.plan_release(root, repo="LukeNcCode/DeskPad", override_version="")
            # Confirm no files were modified
            self.assertIn(b'version = "4.10.0"', (root / "crates" / "deskpad" / "Cargo.toml").read_bytes())

    def test_plan_release_existing_tag_guidance_and_resume_mode(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _init_temp_git_repo(root)
            # Add a feature commit and tag v4.11.0
            (root / "README.md").write_bytes(b"# DeskPad (v4.11.0)\r\ndist\\DeskPad-Setup-4.11.0.exe\r\n")
            subprocess.run(["git", "add", "README.md"], cwd=str(root), check=True, capture_output=True)
            subprocess.run(
                ["git", "commit", "-m", "feat(dock): add preview"],
                cwd=str(root),
                check=True,
                capture_output=True,
            )
            subprocess.run(
                ["git", "tag", "-a", "v4.11.0", "-m", "DeskPad v4.11.0"],
                cwd=str(root),
                check=True,
                capture_output=True,
            )

            # Resume requires explicit version
            with self.assertRaisesRegex(ValueError, "requires an explicit --version"):
                pr.plan_release(root, repo="LukeNcCode/DeskPad", resume_existing_tag=True)

            # Resume rejects non-existent tag
            with self.assertRaisesRegex(ValueError, "does not exist"):
                pr.plan_release(
                    root,
                    repo="LukeNcCode/DeskPad",
                    override_version="v4.12.0",
                    resume_existing_tag=True,
                )

            # Normal mode mentions --resume-existing-tag when overriding to an existing tag
            with self.assertRaisesRegex(ValueError, "resume-existing-tag"):
                pr.plan_release(root, repo="LukeNcCode/DeskPad", override_version="v4.11.0")

            # Resume mode succeeds for v4.11.0, computes prev_tag=v4.10.0, does not bump files
            meta = pr.plan_release(
                root,
                repo="LukeNcCode/DeskPad",
                override_version="v4.11.0",
                resume_existing_tag=True,
            )
            self.assertTrue(meta["resumed"])
            self.assertEqual(meta["tag"], "v4.11.0")
            self.assertEqual(meta["prev_tag"], "v4.10.0")
            self.assertEqual(meta["bump_kind"], "resume")
            self.assertEqual(meta["changed_files"], [])
            subjects = [c["subject"] for c in meta["commits"]]
            self.assertEqual(subjects, ["feat(dock): add preview"])

    def test_release_workflow_hardening_invariants(self) -> None:
        wf_path = SCRIPT_DIR.parent / "workflows" / "release.yml"
        wf_text = wf_path.read_text(encoding="utf-8")
        # gh pr create must use Invoke-Strict and --body-file (no Out-Null swallowing or double-quoted backtick stripping)
        self.assertIn('Invoke-Strict "gh" @(', wf_text)
        self.assertIn('"pr", "create",', wf_text)
        self.assertIn('"--body-file", $prBodyPath', wf_text)
        self.assertNotIn("--body ", wf_text)
        self.assertIn(
            "$prBody = 'Automatically generated after publishing GitHub Release {0} to sync version metadata "
            "(`Cargo.toml`, `DeskPad.iss`, `AppxManifest.xml`, `README.md`, `docs/ARCHITECTURE.md`) back to `main`.'",
            wf_text,
        )
        self.assertNotIn("`main`.\" | Out-Null", wf_text)
        # git ls-remote must check $LASTEXITCODE immediately
        ls_idx = wf_text.index("git ls-remote --tags origin")
        self.assertIn("if ($LASTEXITCODE -ne 0)", wf_text[ls_idx : ls_idx + 200])
        # Resume mode input must be declared and SemVer-validated before git checkout
        self.assertIn("resume_existing_tag:", wf_text)
        self.assertIn("--resume-existing-tag", wf_text)
        self.assertIn("^v?(\\d+)\\.(\\d+)\\.(\\d+)$", wf_text)
        # Optional version-sync PR catch block MUST reset $global:LASTEXITCODE so release step never fails on skipped PR
        catch_idx = wf_text.index("Optional version-sync PR skipped")
        self.assertIn("$global:LASTEXITCODE = 0", wf_text[catch_idx - 120 : catch_idx])

    def test_parse_release_event_payload_extracts_installer_and_sha256(self) -> None:
        ev = {
            "repository": {"full_name": "LukeNcCode/DeskPad"},
            "release": {
                "tag_name": "v4.10.2",
                "html_url": "https://github.com/LukeNcCode/DeskPad/releases/tag/v4.10.2",
                "body": "## DeskPad v4.10.2\n- `DeskPad-Setup-4.10.2.exe` SHA256: `" + ("b" * 64) + "`",
                "author": {"login": "LukeNcCode"},
                "assets": [
                    {
                        "name": "DeskPad-Setup-4.10.2.exe",
                        "browser_download_url": "https://github.com/LukeNcCode/DeskPad/releases/download/v4.10.2/DeskPad-Setup-4.10.2.exe",
                        "digest": "sha256:" + ("c" * 64),
                    }
                ],
            },
        }
        parsed = pr.parse_release_event_payload(ev)
        self.assertEqual(parsed["version"], "4.10.2")
        self.assertEqual(parsed["installer_name"], "DeskPad-Setup-4.10.2.exe")
        self.assertEqual(parsed["installer_sha256"], "c" * 64)
        self.assertEqual(parsed["triggered_by"], "LukeNcCode")

    def test_pr_incoming_card_shows_quick_merge_only_for_trusted_non_high_risk_prs(self) -> None:
        import json as _json
        import pr_to_feishu
        from issue_sanitizer import RiskReport

        low_trusted = RiskReport(
            level="low", flags=(), trusted_author=True, author_association="OWNER", requires_human_release=False
        )
        card_trusted = pr_to_feishu.build_feishu_pr_incoming_card(
            repo="LukeNcCode/DeskPad",
            pr_number=11,
            author="LukeNcCode",
            html_url="https://github.com/LukeNcCode/DeskPad/pull/11",
            head_ref="fix/release",
            base_ref="main",
            head_sha="abc1234",
            clean_title="fix(release): tweak",
            clean_body="body",
            risk=low_trusted,
            changed_files=[],
            interactive_buttons=True,
        )
        raw_trusted = _json.dumps(card_trusted, ensure_ascii=False)
        self.assertIn("quick_approve_pr", raw_trusted)
        self.assertIn("check_pr_ci", raw_trusted)
        self.assertNotIn("quick_merge_pr", raw_trusted)  # merge waits until CI passes!
        self.assertIn("免审一键 Approve", raw_trusted)
        self.assertIn("查看 CI 进度", raw_trusted)

        ext_risk = RiskReport(
            level="medium", flags=(), trusted_author=False, author_association="NONE", requires_human_release=True
        )
        card_ext = pr_to_feishu.build_feishu_pr_incoming_card(
            repo="LukeNcCode/DeskPad",
            pr_number=12,
            author="stranger",
            html_url="https://github.com/LukeNcCode/DeskPad/pull/12",
            head_ref="feat/ext",
            base_ref="main",
            head_sha="def5678",
            clean_title="feat: ext",
            clean_body="body",
            risk=ext_risk,
            changed_files=[],
            interactive_buttons=True,
        )
        raw_ext = _json.dumps(card_ext, ensure_ascii=False)
        self.assertNotIn("quick_approve_pr", raw_ext)
        self.assertIn("check_pr_ci", raw_ext)

    def test_ci_completion_card_exposes_merge_only_on_success_and_trusted_author(self) -> None:
        import json as _json
        import ci_status_to_feishu

        ok_card = ci_status_to_feishu.build_ci_completion_card(
            repo="LukeNcCode/DeskPad",
            pr_number=11,
            title="fix(release): ci notify",
            author="LukeNcCode",
            head_ref="fix/release",
            base_ref="main",
            head_sha="abc1234",
            pr_url="https://github.com/LukeNcCode/DeskPad/pull/11",
            run_url="https://github.com/LukeNcCode/DeskPad/actions/runs/1",
            overall_ok=True,
            step_outcomes=[("DeskPad.iss BOM", "success"), ("cargo test", "success")],
            trusted_quick_merge=True,
        )
        self.assertEqual(ok_card["header"]["template"], "green")
        ok_raw = _json.dumps(ok_card, ensure_ascii=False)
        self.assertIn("quick_approve_pr", ok_raw)
        self.assertIn("仅 Approve", ok_raw)
        self.assertIn("quick_merge_pr", ok_raw)
        self.assertIn("合并并打包发版", ok_raw)

        fail_card = ci_status_to_feishu.build_ci_completion_card(
            repo="LukeNcCode/DeskPad",
            pr_number=11,
            title="fix(release): ci notify",
            author="LukeNcCode",
            head_ref="fix/release",
            base_ref="main",
            head_sha="abc1234",
            pr_url="https://github.com/LukeNcCode/DeskPad/pull/11",
            run_url="https://github.com/LukeNcCode/DeskPad/actions/runs/998877",
            overall_ok=False,
            step_outcomes=[("DeskPad.iss BOM", "success"), ("cargo check", "failure")],
            trusted_quick_merge=True,
            run_id="998877",
        )
        self.assertEqual(fail_card["header"]["template"], "red")
        fail_raw = _json.dumps(fail_card, ensure_ascii=False)
        self.assertNotIn("quick_merge_pr", fail_raw)
        self.assertIn("fix_pr_ci", fail_raw)
        self.assertIn("派 AI 修复 CI", fail_raw)
        self.assertIn("998877", fail_raw)

        # Untrusted external PR failure MUST NOT expose automated AI fix button
        ext_fail_card = ci_status_to_feishu.build_ci_completion_card(
            repo="LukeNcCode/DeskPad",
            pr_number=12,
            title="feat: external",
            author="stranger",
            head_ref="feat/ext",
            base_ref="main",
            head_sha="def5678",
            pr_url="https://github.com/LukeNcCode/DeskPad/pull/12",
            run_url="https://github.com/LukeNcCode/DeskPad/actions/runs/998878",
            overall_ok=False,
            step_outcomes=[("cargo check", "failure")],
            trusted_quick_merge=False,
            run_id="998878",
        )
        ext_fail_raw = _json.dumps(ext_fail_card, ensure_ascii=False)
        self.assertNotIn("fix_pr_ci", ext_fail_raw)
        self.assertNotIn("quick_merge_pr", ext_fail_raw)

    def test_open_sync_pr_via_hub_signs_hmac_and_parses_response(self) -> None:
        import json as _json
        from unittest import mock

        captured: dict[str, object] = {}

        class _FakeResp:
            def __enter__(self):
                return self

            def __exit__(self, *exc):
                return False

            def read(self) -> bytes:
                return _json.dumps(
                    {
                        "ok": True,
                        "created": True,
                        "pr_number": 19,
                        "html_url": "https://github.com/LukeNcCode/DeskPad/pull/19",
                    }
                ).encode("utf-8")

        def _fake_urlopen(req, timeout=15):
            captured["url"] = req.full_url
            captured["headers"] = dict(req.header_items())
            captured["body"] = req.data.decode("utf-8")
            captured["timeout"] = timeout
            return _FakeResp()

        with mock.patch("urllib.request.urlopen", side_effect=_fake_urlopen):
            res = pr.open_sync_pr_via_hub(
                repo="LukeNcCode/DeskPad",
                head="chore/release-version-v4.12.0",
                base="main",
                title="chore(release): sync version files to v4.12.0",
                body="Auto sync",
                hub_url="https://feishu.2014288.xyz",
                feishu_app_secret="sec_test_123",
                timestamp=1700000000,
            )

        self.assertTrue(res["ok"])
        self.assertEqual(res["pr_number"], 19)
        self.assertEqual(captured["url"], "https://feishu.2014288.xyz/api/release/sync-pr")
        expected_sig = pr.build_sync_pr_signature("sec_test_123", 1700000000, str(captured["body"]))
        headers_lower = {k.lower(): v for k, v in captured["headers"].items()}
        self.assertEqual(headers_lower["x-deskpad-timestamp"], "1700000000")
        self.assertEqual(headers_lower["x-deskpad-signature"], expected_sig)

        with self.assertRaises(ValueError):
            pr.build_sync_pr_signature("", 1700000000, "{}")

    def test_pure_release_sync_pr_strict_allowlist_and_auto_merge_workflow_invariants(self) -> None:
        # Valid pure version-sync PR by deskpad-reviewer[bot]
        self.assertTrue(
            pr.is_pure_release_sync_pr(
                author="deskpad-reviewer[bot]",
                head_ref="chore/release-version-v4.12.0",
                base_ref="main",
                changed_files=[
                    "crates/deskpad/Cargo.toml",
                    "Cargo.lock",
                    "packaging/DeskPad.iss",
                    "packaging/AppxManifest.xml",
                    "README.md",
                    "docs/ARCHITECTURE.md",
                ],
            )
        )
        # gh pr view payload format (`app/deskpad-reviewer` + `{path: ...}`)
        self.assertTrue(
            pr.is_pure_release_sync_pr_from_gh_view(
                {
                    "author": {"login": "app/deskpad-reviewer"},
                    "headRefName": "chore/release-version-v4.12.1",
                    "baseRefName": "main",
                    "files": [
                        {"path": "crates/deskpad/Cargo.toml"},
                        {"path": "packaging/DeskPad.iss"},
                    ],
                }
            )
        )
        # Rejects wrong author, wrong branch, wrong base, empty files, or ANY non-metadata file!
        self.assertFalse(
            pr.is_pure_release_sync_pr(
                author="LukeNcCode",
                head_ref="chore/release-version-v4.12.0",
                base_ref="main",
                changed_files=["README.md"],
            )
        )
        self.assertFalse(
            pr.is_pure_release_sync_pr(
                author="deskpad-reviewer[bot]",
                head_ref="fix/something",
                base_ref="main",
                changed_files=["README.md"],
            )
        )
        self.assertFalse(
            pr.is_pure_release_sync_pr(
                author="deskpad-reviewer[bot]",
                head_ref="chore/release-version-v4.12.0",
                base_ref="develop",
                changed_files=["README.md"],
            )
        )
        self.assertFalse(
            pr.is_pure_release_sync_pr(
                author="deskpad-reviewer[bot]",
                head_ref="chore/release-version-v4.12.0",
                base_ref="main",
                changed_files=[],
            )
        )
        self.assertFalse(
            pr.is_pure_release_sync_pr(
                author="deskpad-reviewer[bot]",
                head_ref="chore/release-version-v4.12.0",
                base_ref="main",
                changed_files=["README.md", "crates/deskpad/src/main.rs"],
            )
        )
        self.assertFalse(
            pr.is_pure_release_sync_pr(
                author="deskpad-reviewer[bot]",
                head_ref="chore/release-version-v4.12.0",
                base_ref="main",
                changed_files=[".github/workflows/release.yml"],
            )
        )

        # Verify release.yml enforces check-sync-pr BEFORE auto-approving and enabling --auto --squash
        wf_text = (SCRIPT_DIR.parent / "workflows" / "release.yml").read_text(encoding="utf-8")
        check_idx = wf_text.index("--mode check-sync-pr")
        approve_idx = wf_text.index('"--approve",')
        auto_idx = wf_text.index('"--auto",')
        self.assertLess(check_idx, approve_idx)
        self.assertLess(approve_idx, auto_idx)


if __name__ == "__main__":
    unittest.main()
