#!/usr/bin/env python3
"""Unit tests for scripts/cold-boot-smoke.py (no Cargo build required)."""

import importlib.util
import json
import os
from pathlib import Path
import socket
import stat
import subprocess
import sys
import tempfile
import threading
import time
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

    @unittest.skipIf(os.name != "posix", "POSIX flock required")
    def test_is_flock_held_detects_exclusive_lock_from_other_process(self):
        with tempfile.TemporaryDirectory(prefix="kr-cbs-flock-", dir="/tmp") as tmp:
            lock_path = Path(tmp) / "krilld.sock.lock"
            lock_path.write_bytes(b"")
            self.assertFalse(cbs.is_flock_held(lock_path))

            script = (
                "import fcntl, sys; "
                "f = open(sys.argv[1], 'r+b'); "
                "fcntl.flock(f.fileno(), fcntl.LOCK_EX); "
                "print('LOCKED', flush=True); "
                "sys.stdin.readline()"
            )
            with subprocess.Popen(
                [sys.executable, "-c", script, str(lock_path)],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                text=True,
            ) as locker:
                try:
                    self.assertEqual(locker.stdout.readline().strip(), "LOCKED")
                    self.assertTrue(cbs.is_flock_held(lock_path))
                    locker.stdin.write("\n")
                    locker.stdin.flush()
                    locker.wait(timeout=5)
                    self.assertFalse(cbs.is_flock_held(lock_path))
                finally:
                    if locker.poll() is None:
                        locker.kill()
                        locker.wait(timeout=5)

    @unittest.skipIf(os.name != "posix", "POSIX UDS required")
    def test_probe_server_hello_distinguishes_stale_and_live_socket(self):
        with tempfile.TemporaryDirectory(prefix="kr-cbs-uds-", dir="/tmp") as tmp:
            sock_path = Path(tmp) / "krilld.sock"
            stale = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            stale.bind(str(sock_path))
            stale.close()
            self.assertFalse(cbs.probe_server_hello(sock_path, timeout=0.1))

            sock_path.unlink()
            server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            server.bind(str(sock_path))
            server.listen(4)
            served = threading.Event()

            def accept_once():
                try:
                    conn, _ = server.accept()
                    try:
                        conn.sendall(b"HELLO")
                    finally:
                        conn.close()
                    served.set()
                except OSError:
                    pass

            thread = threading.Thread(target=accept_once, daemon=True)
            thread.start()
            try:
                self.assertTrue(cbs.probe_server_hello(sock_path, timeout=1.0))
                self.assertTrue(served.wait(timeout=1.0))
            finally:
                server.close()
                thread.join(timeout=1.0)

    @unittest.skipIf(os.name != "posix", "POSIX required")
    def test_wait_for_holder_ready_fails_fast_when_holder_exits_early(self):
        with tempfile.TemporaryDirectory(prefix="kr-cbs-early-", dir="/tmp") as tmp:
            sock_path = Path(tmp) / "krilld.sock"
            holder = subprocess.Popen(
                [sys.executable, "-c", "raise SystemExit(0)"],
                start_new_session=True,
            )
            try:
                with self.assertRaisesRegex(cbs.SmokeError, "exited unexpectedly.*code 0"):
                    cbs.wait_for_holder_ready(holder, sock_path, timeout=2.0)
            finally:
                holder.wait(timeout=5)

    @unittest.skipIf(os.name != "posix", "POSIX required")
    def test_wait_for_holder_ready_accepts_bound_child_krilld_without_autostart(self):
        with tempfile.TemporaryDirectory(prefix="kr-cbs-ready-", dir="/tmp") as tmp:
            sock_path = Path(tmp) / "krilld.sock"
            lock_path = Path(str(sock_path) + ".lock")
            lock_path.write_bytes(b"")
            stale = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            stale.bind(str(sock_path))
            stale.close()

            child_code = (
                "import fcntl, os, socket, sys, time; "
                "sock_path, lock_path = sys.argv[1], sys.argv[2]; "
                "f = open(lock_path, 'r+b'); "
                "fcntl.flock(f.fileno(), fcntl.LOCK_EX); "
                "f.seek(0); f.truncate(0); f.write(f'{os.getpid()}\\n'.encode()); f.flush(); "
                "tmp = sock_path + '.tmp'; "
                "s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM); "
                "s.bind(tmp); s.listen(4); os.replace(tmp, sock_path); "
                "conn, _ = s.accept(); conn.sendall(b'SERVER_HELLO'); conn.close(); "
                "time.sleep(10)"
            )
            holder_code = (
                "import subprocess, sys, time; "
                "p = subprocess.Popen([sys.executable, '-c', sys.argv[1], sys.argv[2], sys.argv[3]]); "
                "time.sleep(10)"
            )
            holder = subprocess.Popen(
                [sys.executable, "-c", holder_code, child_code, str(sock_path), str(lock_path)],
                start_new_session=True,
            )
            try:
                krilld_pid = cbs.wait_for_holder_ready(holder, sock_path, timeout=3.0)
                self.assertNotEqual(krilld_pid, holder.pid)
                self.assertTrue(cbs.pid_in_process_group(krilld_pid, holder.pid))
                self.assertIsNone(holder.poll())
            finally:
                cbs.cleanup_smoke_processes(holder, Path(tmp), sock_path=sock_path)

    def test_find_state_dir_processes_matches_raw_resolved_and_descendants_excluding_self(self):
        with tempfile.TemporaryDirectory(prefix="kr-cbs-find-", dir="/tmp") as tmp:
            state_dir = Path(tmp) / "st"
            state_dir.mkdir()
            resolved = str(state_dir.resolve())
            my_pid = os.getpid()
            my_pgid = os.getpgrp() if hasattr(os, "getpgrp") else -1
            other_pgid = my_pgid + 10000
            rows = [
                (1, 1, 0, "/sbin/launchd"),
                (my_pid, my_pgid, 1, f"python3 cold-boot-smoke.py {state_dir}"),
                (my_pid + 1, my_pgid, my_pid, f"helper in same pgid {state_dir}"),
                (other_pgid, other_pgid, 1, f"krill-holder --detach krilld {state_dir}/run/krilld.sock"),
                (other_pgid + 1, other_pgid, other_pgid, f"krilld {resolved}/run/krilld.sock"),
                (other_pgid + 2, other_pgid + 2, other_pgid, "/bin/sh -c sleep 30"),
                (other_pgid + 3, other_pgid + 3, 1, "/bin/sh -c unrelated"),
            ]
            found = cbs.find_state_dir_processes(state_dir, processes=rows)
            self.assertEqual(
                [pid for pid, _pgid, _args in found],
                [other_pgid, other_pgid + 1, other_pgid + 2],
            )

    @unittest.skipIf(os.name != "posix", "POSIX required")
    def test_cleanup_smoke_processes_kills_detached_orphan_tied_to_state_dir(self):
        with tempfile.TemporaryDirectory(prefix="kr-cbs-orphan-", dir="/tmp") as tmp:
            state_dir = Path(tmp) / "st"
            state_dir.mkdir()
            orphan = subprocess.Popen(
                [sys.executable, "-c", "import time; time.sleep(60)", str(state_dir / "run/krilld.sock")],
                start_new_session=True,
            )
            try:
                deadline = time.monotonic() + 2.0
                while time.monotonic() < deadline:
                    if cbs.find_state_dir_processes(state_dir):
                        break
                    time.sleep(0.02)
                self.assertTrue(cbs.find_state_dir_processes(state_dir))
                cbs.cleanup_smoke_processes(None, state_dir)
                orphan.wait(timeout=5)
                self.assertEqual(cbs.find_state_dir_processes(state_dir), [])
            finally:
                if orphan.poll() is None:
                    orphan.kill()
                    orphan.wait(timeout=5)


if __name__ == "__main__":
    unittest.main()
