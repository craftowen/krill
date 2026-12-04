#!/usr/bin/env python3
"""Fast real-binary P0 cold-boot and wedged-daemon recovery smoke gate.

Reproduces the v0.4.15–v0.4.17 critical incidents in an isolated temp HOME/state dir:
- `resume_work_on_restart = true` in `settings.toml`
- An active resumable terminal worker dispatch in `orchestration.json` + launch metadata
- Stale `krilld.sock`, `krilld.sock.hnd`, `krilld.sock.lock`, and `krilld.sock.holder.lock`

Verifies:
1. Real `krill-holder` + `krilld` publish the socket promptly and `krill ls`/`krill new` succeed.
2. Background worker boot recovery rebinds the lost worker session cleanly.
3. A wedged `krilld` (frozen with `SIGSTOP` while holding `<socket>.lock` and a live PTY session)
   is automatically recovered via `krill_proto::daemon::connect` under `KRILL_UPDATE_READY_FILE`
   without killing `krill-holder` or losing the live session (PR #338 contract).
"""

import argparse
import errno
try:
    import fcntl
except ImportError:  # pragma: no cover - POSIX only
    fcntl = None
import json
import os
from pathlib import Path
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time

LOST_SESSION_ID = 9001
DISPATCH_ID = "disp-cold-boot-smoke"


class SmokeError(RuntimeError):
    """Raised when the cold-boot smoke gate fails."""


def required_binaries(bin_dir):
    bin_dir = Path(bin_dir).resolve()
    paths = {name: bin_dir / name for name in ("krill-holder", "krilld", "krill")}
    missing = [str(p) for p in paths.values() if not p.is_file()]
    if missing:
        raise SmokeError(f"missing required binary(ies): {', '.join(missing)}")
    return paths


def prepare_cold_boot_state(state_dir):
    """Populate isolated state_dir with v0.4.15-style post-reboot active worker & stale socket."""
    state_dir = Path(state_dir)
    run_dir = state_dir / "run"
    run_dir.mkdir(parents=True, mode=0o700, exist_ok=True)
    os.chmod(run_dir, 0o700)
    (state_dir / "sessions" / f"{LOST_SESSION_ID}.noindex").mkdir(parents=True, exist_ok=True)
    (state_dir / "agent-launches").mkdir(parents=True, exist_ok=True)

    (state_dir / "history.toml").write_text(
        "recording = true\nencryption = false\n",
        encoding="utf-8",
    )
    (state_dir / "settings.toml").write_text(
        "resume_work_on_restart = true\n",
        encoding="utf-8",
    )
    (state_dir / "agents.toml").write_text(
        'permission = "yolo"\n'
        "[agent.claude]\n"
        'name = "Claude Smoke Fixture"\n'
        'launch = ["/bin/sh", "-c", "sleep 30", "claude"]\n',
        encoding="utf-8",
    )
    (state_dir / "agent-launches" / f"{LOST_SESSION_ID}.json").write_text(
        json.dumps(
            {
                "profile": "claude",
                "permission": "yolo",
                "session_id": "conv-cold-boot-smoke-9001",
                "cwd": list(os.fsencode(str(state_dir))),
                "hibernation_blocked": False,
                "launched_at": 1_700_000_000,
            }
        ),
        encoding="utf-8",
    )
    (state_dir / "orchestration.json").write_text(
        json.dumps(
            {
                "runs": [],
                "tasks": [],
                "dispatches": [
                    {
                        "id": DISPATCH_ID,
                        "run_id": "run-cold-boot-smoke",
                        "task_id": None,
                        "worker_name": "smoke-worker",
                        "agent": "claude",
                        "session_id": LOST_SESSION_ID,
                        "depth": 0,
                        "cwd": str(state_dir),
                        "prompt": "cold boot smoke",
                        "status": "active",
                        "summary": None,
                        "archived_output": None,
                        "started_at_ms": 1_000,
                        "ended_at_ms": None,
                        "release_state": "active",
                        "session_origin": "created",
                        "model": None,
                        "effort": None,
                        "retry_of": None,
                        "request_id": None,
                    }
                ],
                "messages": [],
                "questions": [],
            }
        ),
        encoding="utf-8",
    )

    sock_path = run_dir / "krilld.sock"
    for stale_sock in (sock_path, run_dir / "krilld.sock.hnd"):
        if stale_sock.exists():
            stale_sock.unlink()
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            s.bind(str(stale_sock))
        finally:
            s.close()
    (run_dir / "krilld.sock.lock").write_bytes(b"")
    (run_dir / "krilld.sock.holder.lock").write_bytes(b"")
    return sock_path


def isolated_env(home_dir, state_dir):
    env = {}
    for keep in ("PATH", "LANG", "LC_ALL", "TERM", "USER", "LOGNAME", "TMPDIR"):
        if keep in os.environ:
            env[keep] = os.environ[keep]
    env["HOME"] = str(home_dir)
    env["KRILL_STATE_DIR"] = str(state_dir)
    env["KRILL_DAEMON_SKIP_AUTOSTART"] = "1"
    env["KRILL_TELEMETRY_DISABLED"] = "1"
    env["KRILL_ERROR_REPORTING_DISABLED"] = "1"
    return env


def run_cli(krill_bin, args, env, timeout=5.0):
    try:
        return subprocess.run(
            [str(krill_bin), *args],
            env=env,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    except subprocess.TimeoutExpired as error:
        raise SmokeError(f"krill {' '.join(args)} timed out after {timeout:.1f}s") from error


def read_lock_pid(sock_path):
    lock_path = Path(str(sock_path) + ".lock")
    try:
        raw = lock_path.read_text(encoding="utf-8").strip()
    except OSError as error:
        raise SmokeError(f"cannot read socket lock pid from {lock_path}: {error}") from error
    if not raw.isdigit():
        raise SmokeError(f"socket lock {lock_path} does not contain a numeric krilld pid: {raw!r}")
    return int(raw)


def _try_read_lock_pid(sock_path):
    if sock_path is None:
        return None
    try:
        return read_lock_pid(sock_path)
    except SmokeError:
        return None


def pid_in_process_group(pid, pgid):
    """Return True if `pid` is currently alive and belongs to process group `pgid`."""
    try:
        return os.getpgid(pid) == pgid
    except OSError:
        return False


def is_flock_held(lock_path):
    """Return True if another process holds an exclusive flock on `lock_path`.

    Call only after the expected owner has passed a synchronization barrier
    (for example, after `krilld` has written its PID to `<socket>.lock` or after
    `krill new` has completed a synchronous round-trip through `krill-holder`),
    so our shared probe never collides with the owner's one-shot `try_lock()`.
    """
    if fcntl is None:
        return False
    lock_path = Path(lock_path)
    try:
        with lock_path.open("rb") as handle:
            try:
                fcntl.flock(handle.fileno(), fcntl.LOCK_SH | fcntl.LOCK_NB)
            except BlockingIOError:
                return True
            except OSError as error:
                if error.errno in (errno.EAGAIN, errno.EWOULDBLOCK):
                    return True
                return False
            else:
                fcntl.flock(handle.fileno(), fcntl.LOCK_UN)
                return False
    except OSError:
        return False


def probe_server_hello(sock_path, timeout=0.25):
    """Connect directly to `sock_path` without invoking `krill` (no autostart)
    and verify `krilld` accepts the connection and writes `ServerHello`.
    """
    client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        client.settimeout(max(0.05, timeout))
        client.connect(str(sock_path))
        data = client.recv(64)
        return len(data) > 0
    except OSError:
        return False
    finally:
        client.close()


def assert_holder_alive(holder_proc, context):
    if holder_proc.poll() is not None:
        raise SmokeError(
            f"krill-holder exited unexpectedly {context} (code {holder_proc.returncode})"
        )


def wait_for_holder_ready(holder_proc, sock_path, timeout=5.0):
    """Wait until `holder_proc`'s child `krilld` holds `<socket>.lock` and serves
    `ServerHello` on `sock_path`, without invoking `krill` (which could spawn a
    competing `krill-holder --detach` during the bind race).
    """
    lock_path = Path(str(sock_path) + ".lock")
    deadline = time.monotonic() + timeout
    last_state = "waiting for krilld pid in socket lock"
    while time.monotonic() < deadline:
        assert_holder_alive(holder_proc, "before binding socket")
        krilld_pid = None
        try:
            krilld_pid = read_lock_pid(sock_path)
        except SmokeError as error:
            last_state = str(error)
        if krilld_pid is not None:
            if krilld_pid == holder_proc.pid:
                last_state = f"socket lock pid unexpectedly equals holder pid ({holder_proc.pid})"
            elif not pid_in_process_group(krilld_pid, holder_proc.pid):
                last_state = (
                    f"socket lock pid {krilld_pid} is not in holder process group {holder_proc.pid}"
                )
            elif not is_flock_held(lock_path):
                last_state = f"socket lock {lock_path} is not actively locked by krilld {krilld_pid}"
            else:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    last_state = f"krilld {krilld_pid} did not answer ServerHello before deadline"
                    break
                if probe_server_hello(sock_path, timeout=min(0.25, remaining)):
                    assert_holder_alive(holder_proc, "right after socket bind")
                    return krilld_pid
                last_state = f"krilld {krilld_pid} bound lock but did not send ServerHello yet"
        time.sleep(0.02)
    assert_holder_alive(holder_proc, "before socket became ready")
    raise SmokeError(
        f"krill-holder (pid {holder_proc.pid}) and its krilld did not bind {sock_path} "
        f"within {timeout:.1f}s ({last_state})"
    )


def wait_for_rebound_dispatch(state_dir, timeout=5.0):
    orch_path = Path(state_dir) / "orchestration.json"
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            data = json.loads(orch_path.read_text(encoding="utf-8"))
            for dispatch in data.get("dispatches", []):
                if dispatch.get("id") == DISPATCH_ID:
                    sid = dispatch.get("session_id")
                    if isinstance(sid, int) and sid != LOST_SESSION_ID:
                        return sid
        except (OSError, ValueError):
            pass
        time.sleep(0.05)
    raise SmokeError(f"orchestration dispatch {DISPATCH_ID} did not rebind within {timeout:.1f}s")


def cleanup_process_group(proc):
    if proc is None:
        return
    try:
        if os.name == "posix":
            os.killpg(proc.pid, signal.SIGKILL)
        else:
            proc.kill()
    except ProcessLookupError:
        pass
    except OSError:
        try:
            proc.kill()
        except OSError:
            pass
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        pass


def _list_posix_processes():
    try:
        res = subprocess.run(
            ["ps", "-ww", "-Ao", "pid=,pgid=,ppid=,args="],
            capture_output=True,
            text=True,
            timeout=5.0,
        )
    except (OSError, subprocess.SubprocessError):
        return []
    if res.returncode != 0:
        return []
    rows = []
    for line in res.stdout.splitlines():
        parts = line.strip().split(None, 3)
        if len(parts) < 4:
            continue
        try:
            pid = int(parts[0])
            pgid = int(parts[1])
            ppid = int(parts[2])
        except ValueError:
            continue
        rows.append((pid, pgid, ppid, parts[3]))
    return rows


def state_dir_needles(state_dir):
    raw = str(state_dir)
    needles = [raw]
    try:
        resolved = str(Path(state_dir).resolve())
    except OSError:
        resolved = raw
    if resolved not in needles:
        needles.append(resolved)
    return needles


def find_state_dir_processes(state_dir, seed_pids=(), processes=None):
    """Find `(pid, pgid, args)` for processes tied to `state_dir` or descended from `seed_pids`.

    Never matches PID <= 1, the current process, or any process in the current process group.
    """
    rows = _list_posix_processes() if processes is None else processes
    my_pid = os.getpid()
    my_pgid = os.getpgrp() if hasattr(os, "getpgrp") else None
    needles = state_dir_needles(state_dir)

    children_by_ppid = {}
    by_pid = {}
    for pid, pgid, ppid, args in rows:
        by_pid[pid] = (pgid, ppid, args)
        children_by_ppid.setdefault(ppid, []).append(pid)

    matched = set()
    queue = []
    for seed in seed_pids:
        if seed and seed > 1 and seed != my_pid and seed in by_pid:
            pgid = by_pid[seed][0]
            if pgid != my_pgid and seed not in matched:
                matched.add(seed)
                queue.append(seed)
    for pid, pgid, _ppid, args in rows:
        if pid <= 1 or pid == my_pid or pgid == my_pgid:
            continue
        if any(needle in args for needle in needles) and pid not in matched:
            matched.add(pid)
            queue.append(pid)

    while queue:
        parent = queue.pop()
        for child in children_by_ppid.get(parent, ()):
            if child <= 1 or child == my_pid or child in matched:
                continue
            pgid = by_pid[child][0]
            if pgid == my_pgid:
                continue
            matched.add(child)
            queue.append(child)

    return [(pid, by_pid[pid][0], by_pid[pid][2]) for pid in sorted(matched)]


def _kill_targets(targets, my_pid, my_pgid):
    matched_pids = {pid for pid, _pgid, _args in targets}
    killed_pgids = set()
    for pid, pgid, _args in targets:
        if pid <= 1 or pid == my_pid or pgid == my_pgid:
            continue
        if pgid > 1 and pgid in matched_pids and pgid not in killed_pgids:
            killed_pgids.add(pgid)
            try:
                os.killpg(pgid, signal.SIGKILL)
            except OSError:
                pass
        try:
            os.kill(pid, signal.SIGKILL)
        except OSError:
            pass


def cleanup_smoke_processes(holder_proc, state_dir, sock_path=None, timeout=2.0):
    """Terminate `holder_proc` and any detached `krill-holder`/`krilld`/session
    processes associated with `state_dir`, waiting until none remain.
    """
    my_pid = os.getpid()
    my_pgid = os.getpgrp() if hasattr(os, "getpgrp") else None

    def collect_seeds():
        seeds = []
        if holder_proc is not None and holder_proc.pid:
            seeds.append(holder_proc.pid)
        lock_pid = _try_read_lock_pid(sock_path)
        if lock_pid is not None:
            seeds.append(lock_pid)
        return seeds

    if os.name == "posix":
        # Snapshot descendants before killing `holder_proc` so PTY session children
        # are captured before reparenting to PID 1.
        initial_targets = find_state_dir_processes(state_dir, seed_pids=collect_seeds())
        _kill_targets(initial_targets, my_pid, my_pgid)
    cleanup_process_group(holder_proc)

    if os.name != "posix":
        return

    deadline = time.monotonic() + timeout
    while True:
        remaining = find_state_dir_processes(state_dir, seed_pids=collect_seeds())
        if not remaining:
            return
        _kill_targets(remaining, my_pid, my_pgid)
        if time.monotonic() >= deadline:
            return
        time.sleep(0.02)


def run_smoke(bin_dir, publish_budget_s=5.0):
    if os.name != "posix":
        raise SmokeError("cold-boot-smoke.py requires a POSIX environment")

    bins = required_binaries(bin_dir)
    # Keep path short (< 100 bytes for UDS sun_path limit on macOS).
    root = Path(tempfile.mkdtemp(prefix="kr-cb-", dir="/tmp"))
    home_dir = root / "home"
    state_dir = root / "st"
    sock_path = None
    holder_proc = None
    created_sessions = []
    try:
        home_dir.mkdir(mode=0o700)
        state_dir.mkdir(mode=0o700)
        sock_path = prepare_cold_boot_state(state_dir)
        env = isolated_env(home_dir, state_dir)

        started = time.monotonic()
        holder_proc = subprocess.Popen(
            [str(bins["krill-holder"]), str(bins["krilld"]), str(sock_path)],
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )

        # Wait for `holder_proc`'s own `krilld` to acquire `<socket>.lock`, publish
        # `krilld.sock`, and answer `ServerHello` via a non-autostart probe before
        # running `krill ls` (which would otherwise race to spawn `krill-holder --detach`).
        deadline = started + publish_budget_s
        wait_for_holder_ready(holder_proc, sock_path, timeout=publish_budget_s)
        assert_holder_alive(holder_proc, "immediately after startup bind")

        # 1. `krill ls` must succeed promptly without hitting a startup deadlock.
        last_err = ""
        ls_ok = False
        while time.monotonic() < deadline:
            assert_holder_alive(holder_proc, "during initial krill ls")
            remaining = max(1.0, deadline - time.monotonic())
            res = run_cli(bins["krill"], ["ls"], env, timeout=min(publish_budget_s, remaining))
            if res.returncode == 0:
                ls_ok = True
                break
            last_err = (res.stderr or res.stdout).strip()
            time.sleep(0.05)
        publish_ms = (time.monotonic() - started) * 1000.0
        if not ls_ok:
            raise SmokeError(
                f"krill ls did not succeed within {publish_budget_s:.1f}s "
                f"(last error: {last_err or 'none'})"
            )
        assert_holder_alive(holder_proc, "after initial krill ls")

        # 2. `krill new` must create a fresh session promptly.
        new_res = run_cli(
            bins["krill"],
            ["new", "--cwd", str(root), "--", "/bin/sh", "-c", "echo COLD_BOOT_OK; sleep 30"],
            env,
            timeout=publish_budget_s,
        )
        if new_res.returncode != 0:
            raise SmokeError(
                f"krill new failed (rc={new_res.returncode}): {(new_res.stderr or new_res.stdout).strip()}"
            )
        raw_sid = new_res.stdout.strip().splitlines()[-1].strip() if new_res.stdout.strip() else ""
        if not raw_sid.isdigit():
            raise SmokeError(f"krill new did not output a numeric session id: {new_res.stdout!r}")
        fresh_sid = int(raw_sid)
        created_sessions.append(fresh_sid)

        # 3. `krill ls` must report the freshly created session.
        ls_after = run_cli(bins["krill"], ["ls"], env, timeout=publish_budget_s)
        if ls_after.returncode != 0 or str(fresh_sid) not in ls_after.stdout:
            raise SmokeError(
                f"krill ls after create failed or omitted session {fresh_sid}: "
                f"rc={ls_after.returncode} out={ls_after.stdout!r} err={ls_after.stderr!r}"
            )

        # 4. Background worker boot recovery must resume the lost active worker.
        resumed_sid = wait_for_rebound_dispatch(state_dir, timeout=publish_budget_s)
        created_sessions.append(resumed_sid)

        # 5. PR #338 wedged-daemon auto-recovery during self-update ready window:
        #    Freeze ONLY `krilld` with SIGSTOP while it holds `<socket>.lock` and owns live
        #    sessions, then invoke `krill ls` with `KRILL_UPDATE_READY_FILE` set. `krill-proto`
        #    must clear only the wedged `krilld` so `krill-holder` stays alive, respawns a fresh
        #    `krilld`, and preserves `fresh_sid`.
        assert_holder_alive(holder_proc, "before SIGSTOP injection")
        wedged_krilld_pid = read_lock_pid(sock_path)
        if wedged_krilld_pid == holder_proc.pid:
            raise SmokeError(f"socket lock pid unexpectedly equals holder pid ({holder_proc.pid})")
        if not pid_in_process_group(wedged_krilld_pid, holder_proc.pid):
            raise SmokeError(
                f"socket lock pid {wedged_krilld_pid} before SIGSTOP does not belong to "
                f"krill-holder process group {holder_proc.pid}"
            )
        if not is_flock_held(Path(str(sock_path) + ".lock")):
            raise SmokeError(f"socket lock {sock_path}.lock is not held before SIGSTOP injection")
        if not is_flock_held(Path(str(sock_path) + ".holder.lock")):
            raise SmokeError(
                f"holder lock {sock_path}.holder.lock is not held before SIGSTOP injection"
            )
        os.kill(wedged_krilld_pid, signal.SIGSTOP)
        recovery_env = dict(env, KRILL_UPDATE_READY_FILE=str(root / "update.ready"))
        recover_started = time.monotonic()
        ls_recovered = run_cli(bins["krill"], ["ls"], recovery_env, timeout=25.0)
        recovery_ms = (time.monotonic() - recover_started) * 1000.0
        if ls_recovered.returncode != 0 or str(fresh_sid) not in ls_recovered.stdout:
            raise SmokeError(
                f"wedged krilld auto-recovery failed (rc={ls_recovered.returncode}): "
                f"out={ls_recovered.stdout!r} err={ls_recovered.stderr!r}"
            )
        if holder_proc.poll() is not None:
            raise SmokeError(
                f"wedged krilld recovery must not kill krill-holder (exited {holder_proc.returncode})"
            )
        recovered_krilld_pid = read_lock_pid(sock_path)
        if recovered_krilld_pid == wedged_krilld_pid:
            raise SmokeError(
                f"wedged krilld pid {wedged_krilld_pid} was not replaced after auto-recovery"
            )
        if not pid_in_process_group(recovered_krilld_pid, holder_proc.pid):
            raise SmokeError(
                f"recovered krilld pid {recovered_krilld_pid} does not belong to "
                f"krill-holder process group {holder_proc.pid}"
            )

        # Cleanly close sessions before terminating holder/krilld process group.
        for sid in created_sessions:
            run_cli(bins["krill"], ["close", str(sid)], env, timeout=5.0)

        return {
            "publish_ms": round(publish_ms, 1),
            "recovery_ms": round(recovery_ms, 1),
            "fresh_session": fresh_sid,
            "resumed_session": resumed_sid,
            "krilld_pids": [wedged_krilld_pid, recovered_krilld_pid],
        }
    finally:
        cleanup_smoke_processes(holder_proc, state_dir, sock_path=sock_path)
        shutil.rmtree(root, ignore_errors=True)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--bin-dir",
        type=Path,
        required=True,
        help="Directory containing compiled krill-holder, krilld, and krill binaries",
    )
    parser.add_argument(
        "--budget-seconds",
        type=float,
        default=5.0,
        help="Maximum seconds allowed for socket publish and CLI responsiveness (default: 5.0)",
    )
    args = parser.parse_args(argv)
    try:
        result = run_smoke(args.bin_dir, publish_budget_s=args.budget_seconds)
        print(
            f"cold-boot-smoke OK: publish={result['publish_ms']}ms "
            f"wedged_recovery={result['recovery_ms']}ms "
            f"fresh_session={result['fresh_session']} resumed_session={result['resumed_session']}"
        )
        return 0
    except SmokeError as error:
        print(f"cold-boot-smoke FAILED: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
