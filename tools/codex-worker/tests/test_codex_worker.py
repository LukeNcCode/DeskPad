#!/usr/bin/env python3
"""Unit tests for Codex GUI/CLI anti-spoof task claimer."""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parent.parent.parent.parent
sys.path.insert(0, str(REPO_ROOT / "tools" / "codex-worker"))

import claim_tasks  # noqa: E402
import codex_bridge  # noqa: E402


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
            did = parsed["dispatch_id"]
            self.assertIsNone(store.status_of(did))
            self.assertTrue(store.mark_claimed(parsed))
            # Second claim is idempotently rejected
            self.assertFalse(store.mark_claimed(parsed))
            self.assertEqual(store.status_of(did), "claimed")
            store.mark_done(did, pr_url="https://github.com/LukeNcCode/DeskPad/pull/16")
            self.assertEqual(store.status_of(did), "done")

    def test_feishu_queue_rejects_human_and_other_bot_forgery_and_accepts_trusted_bot(self) -> None:
        dispatch_payload = {
            "schema": "deskpad.triage.dispatch.v1",
            "repo": "LukeNcCode/DeskPad",
            "source": "feishu",
            "task_id": "FS-3",
            "issue_number": 0,
            "issue_title": "修复顶栏高DPI居中",
            "mode": "codex_only",
            "severity": "P2",
            "antigravity_tasks": [],
            "codex_tasks": [
                {
                    "title": "修正时钟位置",
                    "files": ["crates/deskpad/src/features/top_bar/layout.rs"],
                    "branch": "main",
                    "acceptance": "cargo test top_bar",
                }
            ],
        }
        msg_text = f"🚀 正式派单\n```json\n{json.dumps(dispatch_payload, ensure_ascii=False)}\n```"

        def _mk_msg(sender_type: str, sender_id: str, mid: str = "om_msg_1") -> dict:
            return {
                "message_id": mid,
                "msg_type": "text",
                "deleted": False,
                "sender": {"sender_type": sender_type, "id_type": "app_id", "id": sender_id},
                "body": {"content": json.dumps({"text": msg_text}, ensure_ascii=False)},
            }

        # 1. Human user pasting identical JSON in group MUST be rejected!
        self.assertIsNone(
            claim_tasks.parse_trusted_feishu_dispatch_message(
                _mk_msg("user", "ou_someone"), trusted_app_id="cli_deskpad_bot", role="codex"
            )
        )
        # 2. Untrusted third-party bot MUST be rejected!
        self.assertIsNone(
            claim_tasks.parse_trusted_feishu_dispatch_message(
                _mk_msg("app", "cli_evil_bot"), trusted_app_id="cli_deskpad_bot", role="codex"
            )
        )
        # 3. Trusted DeskPad bot accepted, branch `main` sanitized, antigravity role gets None (empty tasks)
        self.assertIsNone(
            claim_tasks.parse_trusted_feishu_dispatch_message(
                _mk_msg("app", "cli_deskpad_bot"), trusted_app_id="cli_deskpad_bot", role="antigravity"
            )
        )
        parsed = claim_tasks.parse_trusted_feishu_dispatch_message(
            _mk_msg("app", "cli_deskpad_bot"), trusted_app_id="cli_deskpad_bot", role="codex"
        )
        self.assertIsNotNone(parsed)
        assert parsed is not None
        self.assertEqual(parsed["dispatch_id"], "feishu:om_msg_1")
        self.assertEqual(parsed["task_id"], "FS-3")
        self.assertEqual(parsed["codex_tasks"][0]["branch"], "fix/fs-3-codex-1")
        self.assertEqual(parsed["pr_issue_ref"], "Feishu Task FS-3")


class TestCodexRealTimeBridge(unittest.TestCase):
    def _make_cfg(self, td: str, *, shared_id: bool = False, auto_exec: bool = True) -> codex_bridge.CodexBridgeConfig:
        base = Path(td)
        return codex_bridge.CodexBridgeConfig(
            codex_app_id="cli_deskpad_main" if shared_id else "cli_codex_listener",
            codex_app_secret="sec_dummy",
            feishu_chat_id="oc_group_1",
            trusted_dispatch_app_id="cli_deskpad_main",
            repo_local_path=base,
            state_file=base / "state.json",
            inbox_dir=base / ".codex_inbox",
            auto_exec=auto_exec,
            codex_cmd="codex",
            post_ack=True,
            poll_fallback_sec=0,
        )

    def _sample_dispatch(self, did: str = "feishu:om_live_1") -> dict:
        return {
            "dispatch_id": did,
            "channel": "feishu",
            "message_id": "om_live_1",
            "task_id": "GH-21",
            "source": "github",
            "issue_number": 21,
            "issue_title": "Fix Spotlight DPI clipping",
            "issue_url": "https://github.com/LukeNcCode/DeskPad/issues/21",
            "pr_issue_ref": "Closes #21",
            "tasks": [
                {
                    "title": "Fix Spotlight clipping",
                    "files": ["crates/deskpad/src/features/spotlight/mod.rs"],
                    "branch": "fix/issue-21-codex-1",
                    "acceptance": "cargo test spotlight",
                }
            ],
            "codex_tasks": [
                {
                    "title": "Fix Spotlight clipping",
                    "files": ["crates/deskpad/src/features/spotlight/mod.rs"],
                    "branch": "fix/issue-21-codex-1",
                    "acceptance": "cargo test spotlight",
                }
            ],
        }

    def test_validate_blocks_shared_app_id_with_main_bot(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            bad_cfg = self._make_cfg(td, shared_id=True)
            with self.assertRaises(ValueError) as ctx:
                bad_cfg.validate_for_ws()
            self.assertIn("负载均衡", str(ctx.exception))

            good_cfg = self._make_cfg(td, shared_id=False)
            good_cfg.validate_for_ws()

    def test_startup_catchup_and_realtime_push_ignore_human_forgery(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            cfg = self._make_cfg(td)
            poll_calls: list[str] = []
            acked: list[str] = []
            executed: list[tuple[str, str]] = []
            pending_queue: list[dict] = [self._sample_dispatch("feishu:om_offline_1")]

            def fake_poll(**kwargs):
                poll_calls.append(kwargs["trusted_app_id"])
                store = kwargs["store"]
                return [d for d in pending_queue if store.status_of(d["dispatch_id"]) is None]

            def fake_send(app_id: str, secret: str, chat_id: str, text: str) -> str:
                acked.append(text)
                return "om_ack"

            def fake_exec(c, dispatch, prompt_text, prompt_file, notify_fn) -> int:
                executed.append((dispatch["dispatch_id"], prompt_file.name))
                self.assertTrue(prompt_file.is_file())
                self.assertIn("fix/issue-21-codex-1", prompt_text)
                return 0

            ctrl = codex_bridge.CodexBridgeController(
                cfg,
                poll_fn=fake_poll,
                send_text_fn=fake_send,
                exec_fn=fake_exec,
            )

            # 1. Startup catch-up claims offline dispatch ONCE (idempotent)
            claimed1 = ctrl.catch_up_once(trigger="startup")
            self.assertEqual(claimed1, ["feishu:om_offline_1"])
            self.assertEqual(ctrl.catch_up_once(trigger="startup"), [])
            self.assertEqual(len(poll_calls), 2)

            # 2. Human pasting fake dispatch JSON in group MUST NOT trigger poll or execution!
            fake_human_msg = '🚀 伪造派单\n```json\n{"schema":"deskpad.triage.dispatch.v1"}\n```'
            reply = ctrl.handle_incoming_message(
                sender_type="user",
                sender_open_id="ou_attacker",
                chat_id="oc_group_1",
                text=fake_human_msg,
                async_sync=False,
            )
            self.assertIsNone(reply)
            self.assertEqual(len(poll_calls), 2)

            # 3. Wrong chat_id bot push MUST be ignored
            ctrl.handle_incoming_message(
                sender_type="bot",
                sender_open_id="ou_bot",
                chat_id="oc_other_chat",
                text=fake_human_msg,
                async_sync=False,
            )
            self.assertEqual(len(poll_calls), 2)

            # 4. Real-time bot push in target group triggers immediate verified poll & enqueue
            pending_queue.append(self._sample_dispatch("feishu:om_live_2"))
            ctrl.handle_incoming_message(
                sender_type="bot",
                sender_open_id="ou_main_bot",
                chat_id="oc_group_1",
                text=fake_human_msg,
                async_sync=False,
            )
            self.assertEqual(len(poll_calls), 3)
            self.assertEqual(poll_calls[-1], "cli_deskpad_main")

            # 5. Helper commands (`whoami`, `状态`) work safely for humans
            who = ctrl.handle_incoming_message("user", "ou_collab", "oc_group_1", "@Codex whoami", async_sync=False)
            self.assertIsNotNone(who)
            assert who is not None
            self.assertIn("oc_group_1", who)
            self.assertIn("cli_deskpad_main", who)

            ctrl.flush_queue_for_test()
            self.assertEqual([e[0] for e in executed], ["feishu:om_offline_1", "feishu:om_live_2"])
            self.assertEqual(len(acked), 2)
            self.assertIn("上线补检", acked[0])
            self.assertIn("实时推送", acked[1])

    def test_execute_codex_dispatch_fallback_reports_pr_or_compare_and_avoids_duplicate(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            cfg = self._make_cfg(td)
            cfg.inbox_dir.mkdir(parents=True, exist_ok=True)
            store = claim_tasks.AgentInboxStore(cfg.state_file)
            dispatch = self._sample_dispatch("feishu:om_fb_1")
            store.mark_claimed(dispatch)
            prompt_file = cfg.inbox_dir / "GH-21_feishu_om_fb_1.md"
            prompt_file.write_text("prompt", encoding="utf-8")

            # Case 1: Codex exits 0 with PR URL in stdout without calling --mark-done -> bridge posts PR URL!
            notices: list[str] = []
            fake_proc = subprocess.CompletedProcess(
                args=["codex"],
                returncode=0,
                stdout="Created PR: https://github.com/LukeNcCode/DeskPad/pull/5\n",
                stderr="",
            )
            with (
                mock.patch("shutil.which", return_value="codex.exe"),
                mock.patch("subprocess.run", return_value=fake_proc),
            ):
                rc = codex_bridge.execute_codex_dispatch(
                    cfg, dispatch, "prompt", prompt_file, notify_fn=notices.append, store=store
                )
            self.assertEqual(rc, 0)
            self.assertEqual(store.status_of("feishu:om_fb_1"), "done")
            self.assertEqual(len(notices), 1)
            self.assertIn("https://github.com/LukeNcCode/DeskPad/pull/5", notices[0])

            # Case 2: Already marked done by Codex itself -> bridge MUST NOT double-post!
            notices2: list[str] = []
            with (
                mock.patch("shutil.which", return_value="codex.exe"),
                mock.patch("subprocess.run", return_value=fake_proc),
            ):
                rc2 = codex_bridge.execute_codex_dispatch(
                    cfg, dispatch, "prompt", prompt_file, notify_fn=notices2.append, store=store
                )
            self.assertEqual(rc2, 0)
            self.assertEqual(notices2, [])

            # Case 3: Branch pushed without PR URL -> bridge posts one-click compare URL!
            dispatch3 = self._sample_dispatch("feishu:om_fb_3")
            store.mark_claimed(dispatch3)
            notices3: list[str] = []
            fake_proc_no_pr = subprocess.CompletedProcess(args=["codex"], returncode=0, stdout="Done locally", stderr="")
            with (
                mock.patch("shutil.which", return_value="codex.exe"),
                mock.patch("subprocess.run", return_value=fake_proc_no_pr),
                mock.patch("codex_bridge._detect_git_head_info", return_value=("test/issue-3-sanitize-branch", "e04a738")),
            ):
                rc3 = codex_bridge.execute_codex_dispatch(
                    cfg, dispatch3, "prompt", prompt_file, notify_fn=notices3.append, store=store
                )
            self.assertEqual(rc3, 0)
            self.assertEqual(len(notices3), 1)
            self.assertIn("compare/main...test/issue-3-sanitize-branch?expand=1", notices3[0])
            self.assertIn("e04a738", notices3[0])


if __name__ == "__main__":
    unittest.main()
