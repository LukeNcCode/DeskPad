#!/usr/bin/env python3
"""Unit tests for `.github/scripts/prepare_release.py`."""

from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import prepare_release as pr  # noqa: E402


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

            (root / "crates" / "deskpad" / "Cargo.toml").write_text(
                '[package]\nname = "deskpad"\nversion = "4.10.1"\nedition = "2021"\n',
                encoding="utf-8",
            )
            (root / "packaging" / "DeskPad.iss").write_bytes(
                pr.UTF8_BOM + '#define MyAppName "DeskPad 启动台"\n#define MyAppVersion "4.10.1"\n'.encode("utf-8")
            )
            (root / "packaging" / "AppxManifest.xml").write_text(
                '<?xml version="1.0"?>\n<Package>\n  <Dependencies><TargetDeviceFamily MinVersion="10.0.19041.0" /></Dependencies>\n  <Identity\n    Name="DeskPad"\n    Version="4.10.0.0" />\n</Package>\n',
                encoding="utf-8",
            )
            (root / "README.md").write_text(
                "# DeskPad (v4.10.1)\n\ndist\\DeskPad-Setup-4.10.1.exe\n",
                encoding="utf-8",
            )

            changed = pr.bump_version_files(root, "4.10.2")
            self.assertEqual(
                changed,
                [
                    "crates/deskpad/Cargo.toml",
                    "packaging/DeskPad.iss",
                    "packaging/AppxManifest.xml",
                    "README.md",
                ],
            )
            self.assertIn('version = "4.10.2"', (root / "crates" / "deskpad" / "Cargo.toml").read_text(encoding="utf-8"))
            iss_bytes = (root / "packaging" / "DeskPad.iss").read_bytes()
            self.assertTrue(iss_bytes.startswith(pr.UTF8_BOM))
            self.assertIn('#define MyAppVersion "4.10.2"', iss_bytes[3:].decode("utf-8"))
            appx_out = (root / "packaging" / "AppxManifest.xml").read_text(encoding="utf-8")
            self.assertIn('MinVersion="10.0.19041.0"', appx_out)
            self.assertIn('Version="4.10.2.0"', appx_out)
            readme_out = (root / "README.md").read_text(encoding="utf-8")
            self.assertIn("(v4.10.2)", readme_out)
            self.assertIn("dist\\DeskPad-Setup-4.10.2.exe", readme_out)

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


if __name__ == "__main__":
    unittest.main()
