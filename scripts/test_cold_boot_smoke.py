#!/usr/bin/env python3
"""Unit tests for scripts/cold-boot-smoke.py (no Cargo build required)."""

import importlib.util
import json
import os
from pathlib import Path
import stat
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent.parent


def load_module():
    spec = importlib.util.spec_from_file_location("cold_boot_smoke", ROOT / "scripts/cold-boot-smoke.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


cbs = load_module()


class ColdBootSmokeTests(unittest.TestCase):
    def test_required_binaries_rejects_missing_executables(self):
        with tempfile.TemporaryDirectory(prefix="kr-cbs-bins-") as tmp:
            root = Path(tmp)
            (root / "krill").write_bytes(b"")
            with self.assertRaisesRegex(cbs.SmokeError, "krill-holder"):
                cbs.required_binaries(root)
            (root / "krill-holder").write_bytes(b"")
            (root / "krilld").write_bytes(b"")
            found = cbs.required_binaries(root)
            self.assertEqual(set(found), {"krill-holder", "krilld", "krill"})

    def test_prepare_cold_boot_state_writes_resume_config_active_worker_and_stale_socket(self):
        with tempfile.TemporaryDirectory(prefix="kr-cbs-", dir="/tmp") as tmp:
            state = Path(tmp) / "st"
            sock = cbs.prepare_cold_boot_state(state)
            self.assertEqual(sock, state / "run/krilld.sock")
            self.assertTrue(stat.S_ISSOCK(sock.lstat().st_mode))
            self.assertTrue(stat.S_ISSOCK((state / "run/krilld.sock.hnd").lstat().st_mode))
            self.assertTrue((state / "run/krilld.sock.lock").is_file())
            self.assertTrue((state / "run/krilld.sock.holder.lock").is_file())
            self.assertIn("resume_work_on_restart = true", (state / "settings.toml").read_text())
            self.assertIn("recording = true", (state / "history.toml").read_text())
            orch = json.loads((state / "orchestration.json").read_text())
            self.assertEqual(orch["dispatches"][0]["id"], cbs.DISPATCH_ID)
            self.assertEqual(orch["dispatches"][0]["session_id"], cbs.LOST_SESSION_ID)
            self.assertEqual(orch["dispatches"][0]["status"], "active")
            launch = json.loads((state / f"agent-launches/{cbs.LOST_SESSION_ID}.json").read_text())
            self.assertEqual(launch["profile"], "claude")
            self.assertEqual(launch["session_id"], "conv-cold-boot-smoke-9001")

    def test_isolated_env_strips_ambient_agent_and_state_vars(self):
        old_val = os.environ.get("CLAUDE_CONFIG_DIR")
        os.environ["CLAUDE_CONFIG_DIR"] = "/tmp/leaked-claude"
        try:
            env = cbs.isolated_env(Path("/tmp/h"), Path("/tmp/s"))
            self.assertEqual(env["HOME"], "/tmp/h")
            self.assertEqual(env["KRILL_STATE_DIR"], "/tmp/s")
            self.assertEqual(env["KRILL_DAEMON_SKIP_AUTOSTART"], "1")
            self.assertNotIn("CLAUDE_CONFIG_DIR", env)
        finally:
            if old_val is None:
                os.environ.pop("CLAUDE_CONFIG_DIR", None)
            else:
                os.environ["CLAUDE_CONFIG_DIR"] = old_val

    def test_read_lock_pid_parses_numeric_pid_and_rejects_empty_or_non_numeric(self):
        with tempfile.TemporaryDirectory(prefix="kr-cbs-pid-") as tmp:
            sock = Path(tmp) / "krilld.sock"
            lock = Path(str(sock) + ".lock")
            with self.assertRaisesRegex(cbs.SmokeError, "cannot read"):
                cbs.read_lock_pid(sock)
            lock.write_text("", encoding="utf-8")
            with self.assertRaisesRegex(cbs.SmokeError, "numeric"):
                cbs.read_lock_pid(sock)
            lock.write_text("42424\n", encoding="utf-8")
            self.assertEqual(cbs.read_lock_pid(sock), 42424)


if __name__ == "__main__":
    unittest.main()
