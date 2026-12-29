#!/usr/bin/env python3
"""Unit tests for Codex GUI/CLI anti-spoof task claimer."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent.parent.parent
sys.path.insert(0, str(REPO_ROOT / "tools" / "codex-worker"))

import claim_tasks  # noqa: E402


def _make_dispatch_comment(author: str, issue_num: int = 15, branch: str = "fix/issue-15-codex") -> dict:
    payload = {
        "schema": "deskpad.triage.dispatch.v1",
        "repo": "LukeNcCode/DeskPad",
        "issue_number": issue_num,
        "mode": "split",
        "verdict": "confirmed_bug",
        "severity": "P1",
        "antigravity_tasks": [
            {"title": "Fix dock", "files": ["crates/deskpad/src/features/dock/layout.rs"], "branch": "fix/issue-15-dock", "acceptance": "cargo test"}
        ],
        "codex_tasks": [
            {"title": "Fix topbar", "files": ["crates/deskpad/src/features/top_bar/layout.rs"], "branch": branch, "acceptance": "cargo test top_bar"}
        ],
    }
    return {
        "id": 9001,
        "html_url": f"https://github.com/LukeNcCode/DeskPad/issues/{issue_num}#issuecomment-9001",
        "user": {"login": author},
        "body": f"Dispatch\n\n```json\n{json.dumps(payload, ensure_ascii=False)}\n```\n",
    }


def _make_issue(issue_num: int = 15, labels: list[str] | None = None, state: str = "open") -> dict:
    return {
        "number": issue_num,
        "state": state,
        "title": "High DPI overlap",
        "html_url": f"https://github.com/LukeNcCode/DeskPad/issues/{issue_num}",
        "labels": [{"name": lb} for lb in (labels if labels is not None else ["triage:confirmed", "agent:codex"])],
    }


class TestCodexTaskClaimer(unittest.TestCase):
    def test_rejects_untrusted_stranger_spoofed_dispatch_comment(self) -> None:
        issue = _make_issue()
        spoofed = _make_dispatch_comment(author="random_attacker")
        self.assertIsNone(claim_tasks.parse_trusted_dispatch_comment(issue, spoofed))

    def test_rejects_issue_missing_required_confirmed_or_codex_labels(self) -> None:
        cm = _make_dispatch_comment(author="LukeNcCode")
        self.assertIsNone(claim_tasks.parse_trusted_dispatch_comment(_make_issue(labels=["agent:codex"]), cm))
        self.assertIsNone(claim_tasks.parse_trusted_dispatch_comment(_make_issue(labels=["triage:confirmed"]), cm))
        self.assertIsNone(claim_tasks.parse_trusted_dispatch_comment(_make_issue(state="closed"), cm))

    def test_accepts_trusted_owner_dispatch_sanitizes_branch_and_claims_idempotently(self) -> None:
        issue = _make_issue(issue_num=15)
        cm = _make_dispatch_comment(author="LukeNcCode", issue_num=15, branch="main")
        parsed = claim_tasks.parse_trusted_dispatch_comment(issue, cm)
        self.assertIsNotNone(parsed)
        assert parsed is not None
        self.assertEqual(parsed["comment_id"], 9001)
        self.assertEqual(parsed["pr_issue_ref"], "Refs #15")
        # `main` MUST be rejected and replaced with safe issue branch
        self.assertEqual(parsed["codex_tasks"][0]["branch"], "fix/issue-15-codex-1")

        prompt = claim_tasks.format_codex_gui_prompt(parsed)
        self.assertIn("AGENTS.md", prompt)
        self.assertIn("Refs #15", prompt)
        self.assertIn("fix/issue-15-codex-1", prompt)

        with tempfile.TemporaryDirectory() as td:
            store = claim_tasks.CodexWorkerStore(Path(td) / "state.json")
            self.assertIsNone(store.status_of(9001))
            self.assertTrue(store.mark_claimed(parsed))
            # Second claim is idempotently rejected
            self.assertFalse(store.mark_claimed(parsed))
            self.assertEqual(store.status_of(9001), "claimed")
            store.mark_done(9001, pr_url="https://github.com/LukeNcCode/DeskPad/pull/16")
            self.assertEqual(store.status_of(9001), "done")


if __name__ == "__main__":
    unittest.main()
