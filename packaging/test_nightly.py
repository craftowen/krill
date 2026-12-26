#!/usr/bin/env python3
"""야간 배포의 실패 차단·커밋 고정·자산 출처 검증. 실제 빌드·원격 쓰기는 하지 않는다."""

import contextlib
import fcntl
import hashlib
import io
import os
import signal
import sys
import threading
import time
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch
import zipfile

# 임시 저장소가 사용자 전역 git 설정(예: tag.gpgSign=true면 경량 태그가 실패)을 따르지 않게 한다.
os.environ["GIT_CONFIG_GLOBAL"] = os.devnull

import nightly
from nightly_assets import download_artifact, import_assets

# 테스트가 실제 디스코드로 알리지 않게 한다. 알림을 확인하는 테스트만 가짜 명령으로 바꾼다.
nightly.NOTIFIER = Path("/nonexistent/discord-notify")

SHA = "a" * 40
BASE = "b" * 40
PUB = "c" * 64


class AssetTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.assets, self.output = self.root / "assets", self.root / "out"
        self.assets.mkdir()
        for platform in ("windows",):
            (self.assets / f"source-commit-{platform}.txt").write_text(SHA + "\r\n")
        self.windows = self.assets / "Krill-0.1.2-windows-x64.zip"
        self.write_zip(PUB)

    def write_zip(self, key):
        with zipfile.ZipFile(self.windows, "w") as archive:
            archive.writestr("Krill/Krill.json", json.dumps({
                "CFBundleShortVersionString": "0.1.2", "KrillUpdatePublicKey": key}))
        self.checksum(self.windows)

    def checksum(self, archive):
        archive.with_name(archive.name + ".sha256").write_text(
            hashlib.sha256(archive.read_bytes()).hexdigest() + "  " + archive.name + "\r\n")

    def run_import(self):
        import_assets(self.assets, self.output, "0.1.2", SHA, PUB)

    def test_round_trip_preserves_provenance_for_the_publisher(self):
        self.run_import()
        final = self.root / "publish"
        import_assets(self.output, final, "0.1.2", SHA, PUB)
        self.assertEqual((final / self.windows.name).read_bytes(), self.windows.read_bytes())
        self.assertEqual(len(list(final.iterdir())), 3)
        self.assertFalse(any("linux" in path.name for path in final.iterdir()))

    def test_wrong_head_does_not_copy_any_assets(self):
        (self.assets / "source-commit-windows.txt").write_text(BASE)
        with self.assertRaisesRegex(ValueError, "source does not match"):
            self.run_import()
        self.assertFalse(self.output.exists())

    def test_corruption_and_checksum_path_injection_stop_import(self):
        self.windows.write_bytes(b"corrupt")
        with self.assertRaisesRegex(ValueError, "checksum mismatch"):
            self.run_import()
        self.checksum(self.windows)
        checksum = self.windows.with_name(self.windows.name + ".sha256")
        checksum.write_text(hashlib.sha256(b"corrupt").hexdigest() + "  ../../unexpected")
        with self.assertRaisesRegex(ValueError, "checksum filename"):
            self.run_import()

    def test_other_update_key_stops_import(self):
        self.write_zip("d" * 64)
        with self.assertRaisesRegex(ValueError, "update key"):
            self.run_import()

    def test_symlink_and_overwrite_are_refused(self):
        other = self.root / "real.zip"
        self.windows.rename(other)
        self.windows.symlink_to(other)
        with self.assertRaisesRegex(ValueError, "symlinks"):
            self.run_import()
        self.windows.unlink()
        other.rename(self.windows)
        self.run_import()
        with self.assertRaisesRegex(ValueError, "already exists"):
            self.run_import()


class WorkflowTests(unittest.TestCase):
    def run_info(self, name, **values):
        return {"id": 1, "run_attempt": 1, "path": f".github/workflows/{name}",
                "head_sha": SHA, "head_branch": "release/nightly-test", "status": "completed",
                "conclusion": "success", "html_url": "https://example.invalid/run", **values}

    def test_missing_pending_wrong_sha_or_wrong_branch_cannot_pass(self):
        expected = {"ci.yml", "ci-macos.yml"}
        first = self.run_info("ci.yml")
        for second in ([], [self.run_info("ci-macos.yml", status="in_progress", conclusion=None)],
                       [self.run_info("ci-macos.yml", head_sha=BASE)],
                       [self.run_info("ci-macos.yml", head_branch="main")]):
            self.assertIsNone(nightly.workflow_results([first, *second], SHA, first["head_branch"], expected))

    def test_failure_cancellation_and_newest_attempt(self):
        good = self.run_info("ci.yml")
        for conclusion in ("failure", "cancelled", "timed_out", "skipped"):
            bad = self.run_info("ci.yml", id=2, conclusion=conclusion)
            with self.assertRaises(nightly.NightlyError):
                nightly.workflow_results([good, bad], SHA, good["head_branch"], {"ci.yml"})
        passed = self.run_info("ci.yml", id=2, run_attempt=2)
        failed = self.run_info("ci.yml", id=2, conclusion="failure")
        self.assertIsNotNone(nightly.workflow_results([passed, failed], SHA, good["head_branch"], {"ci.yml"}))

    def test_launchd_waits_until_midnight_and_does_not_start_during_install(self):
        job = nightly.launch_agent(Path("/runner"), Path("/config"), Path("/logs"))
        self.assertEqual(job["StartCalendarInterval"], {"Hour": 0, "Minute": 0})
        self.assertFalse(job.get("RunAtLoad", False))
        self.assertFalse(job.get("KeepAlive", False))
        self.assertEqual(job["ProgramArguments"][2], "dispatch")
        path_entries = job["EnvironmentVariables"]["PATH"].split(":")
        self.assertIn(str(Path.home() / ".local/bin"), path_entries)

    def test_dispatch_uses_orca_shell_and_safe_quoting_without_starting_an_agent(self):
        with tempfile.TemporaryDirectory(prefix="nightly space ") as temporary:
            root = Path(temporary)
            config = {"orca_cli": "/path with spaces/orca", "workspace": "id:repo::/a b"}
            result = {"ok": True, "result": {"terminal": {"handle": "test-terminal"}}}
            with patch.object(nightly, "command", side_effect=["{}", json.dumps(result)]) as mocked:
                nightly.dispatch(config, root / "config.json", preflight_only=True)
            args = mocked.call_args_list[1].args[0]
            self.assertEqual(args[1:3], ["terminal", "create"])
            self.assertIn("preflight", args[args.index("--command") + 1])
            self.assertNotIn("agent", args)
            self.assertEqual(json.loads((root / "dispatch.json").read_text())["terminal"], "test-terminal")

    def test_dispatch_retries_after_transient_orca_runtime_timeout(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            config = {"orca_cli": "orca", "workspace": "id:repo::/w"}
            ok = json.dumps({"ok": True, "result": {"terminal": {"handle": "term-2"}}})
            side_effects = [
                "{}",
                nightly.NightlyError("command failed (1): orca terminal create"),
                "{}",
                ok,
            ]
            with patch.object(nightly, "command", side_effect=side_effects) as mocked, \
                    patch.object(nightly.time, "sleep") as slept:
                nightly.dispatch(config, root / "config.json")
            self.assertEqual(mocked.call_count, 4)
            slept.assert_called_once_with(nightly.DISPATCH_RETRY_DELAY)
            saved = json.loads((root / "dispatch.json").read_text())
            self.assertEqual(saved["terminal"], "term-2")
            self.assertEqual(saved["attempt"], 2)

    def test_dispatch_recovers_without_duplicate_when_run_lock_is_held(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            config = {"orca_cli": "orca", "workspace": "id:repo::/w"}
            with (root / "run.lock").open("w") as lock:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                side_effects = [
                    "{}",
                    nightly.NightlyError("command failed (1): orca terminal create"),
                ]
                with patch.object(nightly, "command", side_effect=side_effects) as mocked, \
                        patch.object(nightly.time, "sleep") as slept:
                    nightly.dispatch(config, root / "config.json")
            self.assertEqual(mocked.call_count, 2)
            slept.assert_not_called()
            saved = json.loads((root / "dispatch.json").read_text())
            self.assertEqual(saved["terminal"], "recovered-via-run-lock")
            self.assertEqual(saved["attempt"], 1)

    def test_dispatch_fails_after_exhausting_retries(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            config = {"orca_cli": "orca", "workspace": "id:repo::/w"}
            side_effects = [
                "{}",
                nightly.NightlyError("command failed (1): orca terminal create"),
            ] * nightly.DISPATCH_ATTEMPTS
            with patch.object(nightly, "command", side_effect=side_effects) as mocked, \
                    patch.object(nightly.time, "sleep") as slept:
                with self.assertRaises(nightly.NightlyError):
                    nightly.dispatch(config, root / "config.json")
            self.assertEqual(mocked.call_count, nightly.DISPATCH_ATTEMPTS * 2)
            self.assertEqual(slept.call_count, nightly.DISPATCH_ATTEMPTS - 1)
            self.assertFalse((root / "dispatch.json").exists())

    def test_release_commands_do_not_inherit_the_session_state_or_agent_config(self):
        session = {key: "/Users/u/real" for key in ("KRILL_STATE_DIR", "CLAUDE_CONFIG_DIR", "CODEX_HOME",
                                                     "KRILL_CLI", "KRILL_WORKTREE_PATH")}
        with tempfile.TemporaryDirectory() as root, patch.dict(os.environ, session):
            release = nightly.Release({"run_root": root, "target_dir": "/t", "key_file": "/k"}, Path(root))
        self.assertEqual(set(session) & set(release.env), set())

    def test_release_env_omits_cargo_env_vars_to_preserve_sccache(self):
        poison = {"CARGO_BUILD_JOBS": "8", "CARGO_TARGET_DIR": "/tmp/poison", "CARGO_BUILD_TARGET_DIR": "/tmp/poison2"}
        with tempfile.TemporaryDirectory() as root, patch.dict(os.environ, poison):
            release = nightly.Release({"run_root": root, "target_dir": "/Volumes/krill-build/targets/krill-publish",
                                       "key_file": "/k"}, Path(root))
        self.assertNotIn("CARGO_BUILD_JOBS", release.env)
        self.assertNotIn("CARGO_TARGET_DIR", release.env)
        self.assertNotIn("CARGO_BUILD_TARGET_DIR", release.env)
        self.assertEqual(release.env["RUSTC_WRAPPER"], "sccache")

    def test_manual_release_pushes_with_the_user_instruction_without_leaking_it_to_checks(self):
        reason = "사용자 지시: 지금 릴리스 배포"
        with tempfile.TemporaryDirectory() as root:
            config = {"run_root": root, "target_dir": "/t", "key_file": "/k"}
            with patch.dict(os.environ, {nightly.REASON_ENV: reason}):
                manual = nightly.Release(config, Path(root))
            with patch.dict(os.environ):
                os.environ.pop(nightly.REASON_ENV, None)
                scheduled = nightly.Release(config, Path(root))
        self.assertEqual(manual.env["KRILL_ALLOW_PROTECTED_PUSH"], reason)
        self.assertNotIn(nightly.REASON_ENV, manual.env)
        self.assertEqual(manual.state["trigger"], "manual: " + reason)
        self.assertEqual(scheduled.env["KRILL_ALLOW_PROTECTED_PUSH"], nightly.AUTHORIZATION)
        self.assertEqual(scheduled.state["trigger"], "schedule")
        self.assertTrue(nightly.outcome({**manual.state, "status": "published", "tag": "v1.2.3"})
                        .startswith("Krill 수동 릴리스 배포 완료"))

    def test_patch_version_is_newer_than_both_workspace_and_latest_release(self):
        self.assertEqual(nightly.bump_version("0.1.2", "0.1.4"), "0.1.5")
        self.assertEqual(nightly.bump_version("0.2.0", "0.1.4"), "0.2.1")
        self.assertEqual(nightly.bump_version("0.4.36", "0.4.36", "0.5.0"), "0.5.0")
        self.assertEqual(nightly.bump_version("0.4.36", "0.4.36", "v0.5.0"), "0.5.0")
        with self.assertRaises(nightly.NightlyError):
            nightly.bump_version("0.1.0-beta", "0.1.0")
        for stale in ("0.4.36", "0.4.35", "0.5", "0.5.0-rc1"):
            with self.assertRaises(nightly.NightlyError):
                nightly.bump_version("0.4.36", "0.4.36", stale)


class PublicationTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name)
        self.config = {"source": str(root / "source"), "run_root": str(root),
                       "target_dir": "/Volumes/krill-build/targets/nightly", "key_file": "/unused", "repo": "o/r",
                       "branch": "dev"}
        self.release = nightly.Release(self.config, root / "state")
        self.release.work.mkdir()
        self.calls = []
        self.failure = None
        self.main = BASE
        self.dev = BASE
        self.ancestry = {(BASE, SHA)}
        self.release.ancestor = lambda older, newer: older == newer or (older, newer) in self.ancestry
        self.current = SHA
        self.dirty = ""
        self.release.prepare = lambda: (SHA, "release/nightly-test", "0.1.2", BASE)
        self.release.run = self.fake_run
        self.release.wait_ci = self.fake_ci
        self.release.settle_checks = lambda sha: self.calls.append(("settle", sha))
        preflight = patch.object(nightly, "preflight", return_value=PUB)
        preflight.start()
        self.addCleanup(preflight.stop)
        importer = patch("nightly_assets.import_assets")
        self.importer = importer.start()
        self.addCleanup(importer.stop)
        downloader = patch("nightly_assets.download_artifact", return_value={"id": 1})
        self.downloader = downloader.start()
        self.addCleanup(downloader.stop)
        quiet = patch.object(nightly, "QUIET_BUILDS_LOCK", root / "cargo-slots" / "release.lock")
        quiet.start()
        self.addCleanup(quiet.stop)

    def fake_run(self, *args, **_kwargs):
        args = tuple(map(str, args))
        self.calls.append(args)
        if self.failure and self.failure in args:
            raise nightly.NightlyError("injected failure")
        if args == ("git", "rev-parse", "origin/main"):
            return self.main
        if args == ("git", "rev-parse", "origin/dev"):
            return self.dev
        if args == ("git", "rev-parse", "HEAD"):
            return self.current
        if args == ("git", "status", "--porcelain"):
            return self.dirty
        if "packaging/publish-github.sh" in args:
            nightly.write_json(self.release.root / "publications" / SHA / "public-verification.json",
                {"head": SHA, "tag": "v0.1.2", "verified_assets": [str(n) for n in range(11)]})
        return ""

    def fake_ci(self, _sha, branch, _workflows):
        self.calls.append(("wait-ci", branch))
        if self.failure == "ci" or self.failure == "main-ci" and branch == "main":
            raise nightly.NightlyError("injected CI failure")
        return {"release.yml": {"run_id": 123, "attempt": 2}}

    def promoted(self):
        return ("git", "push", "origin", "HEAD:refs/heads/main") in self.calls

    def published(self):
        return any("packaging/publish-github.sh" in call for call in self.calls)

    def test_success_promotes_validated_head_and_imports_assets_before_publication(self):
        self.release.publish()
        self.assertTrue(self.promoted())
        self.assertTrue(self.published())
        self.assertEqual(self.release.state["status"], "published")
        self.importer.assert_called_once()
        self.assertIn("validation_receipt", self.release.state)
        publish = next(i for i, call in enumerate(self.calls) if "packaging/publish-github.sh" in call)
        self.assertLess(self.calls.index(("wait-ci", "main")), publish)
        dispatch = next(i for i, call in enumerate(self.calls) if call[:3] == ("gh", "workflow", "run"))
        validate = next(i for i, call in enumerate(self.calls) if "validate" in call)
        self.assertLess(dispatch, validate)
        self.assertLess(validate, self.calls.index(("wait-ci", "release/nightly-test")))
        validate_call = self.calls[validate]
        self.assertIn("--target-dir", validate_call)
        self.assertEqual(validate_call[validate_call.index("--target-dir") + 1], self.config["target_dir"])
        self.assertTrue(any(any(arg.startswith("--force-with-lease=") for arg in call) for call in self.calls if call[:1] == ("git",) and len(call) > 1))
        self.assertEqual(self.downloader.call_count, 1)
        self.assertTrue(all(call.args[3].endswith("-attempt-2") for call in self.downloader.call_args_list))

    def test_promotion_fast_forwards_dev_to_the_release_commit_after_publication(self):
        self.release.publish()
        dev = self.calls.index(("git", "push", "origin", f"{SHA}:refs/heads/dev"))
        publish = next(i for i, call in enumerate(self.calls) if "packaging/publish-github.sh" in call)
        # dev push CI가 같은 SHA에 돌기 전에 게시해야 게시 가드가 진행 중인 check-run에 막히지 않는다.
        self.assertLess(self.calls.index(("settle", SHA)), publish)
        self.assertLess(publish, dev)
        self.assertEqual(self.release.state["dev_sync"], "fast-forwarded")

    def test_failed_publication_after_promotion_still_puts_the_release_commit_on_dev(self):
        self.failure = "packaging/publish-github.sh"
        with self.assertRaises(nightly.NightlyError):
            self.release.publish()
        self.assertTrue(self.promoted())
        self.assertIn(("git", "push", "origin", f"{SHA}:refs/heads/dev"), self.calls)
        self.assertNotEqual(self.release.state["status"], "published")

    def _default_failed_jobs(self):
        return [{"jobs": [{"id": 901, "name": "test-job", "runner_name": "GitHub Actions 1",
                           "conclusion": "failure", "steps": [{"name": "nextest", "conclusion": "failure"}]}]}]

    def settle_release(self, pages, jobs_fn=None, sleep=None, jitter=None):
        release = nightly.Release(self.config, self.release.state_dir, sleep=sleep, jitter=jitter)
        release.run = self.fake_run
        page_iter = iter(pages)
        def fake_gh(endpoint, paginate=False):
            if "/actions/runs?" in endpoint:
                item = next(page_iter)
                if isinstance(item, BaseException):
                    raise item
                return item
            if "/jobs?" in endpoint:
                return jobs_fn(endpoint) if jobs_fn else self._default_failed_jobs()
            if "/annotations" in endpoint:
                return []
            raise AssertionError(f"unexpected gh_json endpoint: {endpoint}")
        reads = patch.object(nightly, "gh_json", side_effect=fake_gh)
        reads.start()
        self.addCleanup(reads.stop)
        if sleep is None:
            sleeper = patch.object(nightly.time, "sleep")
            sleeper.start()
            self.addCleanup(sleeper.stop)
        return release

    def test_publication_waits_for_every_run_on_the_sha_and_reruns_a_cancelled_one_once(self):
        def page(*runs):
            return [{"workflow_runs": [{"id": run_id, "status": status, "conclusion": conclusion, "run_attempt": attempt}
                                       for run_id, status, conclusion, attempt in runs]}]
        release = self.settle_release([
            page((1, "completed", "success", 1), (2, "in_progress", None, 1)),
            page((1, "completed", "success", 1), (2, "completed", "cancelled", 1)),
            page((1, "completed", "success", 1), (2, "queued", None, 2)),
            page((1, "completed", "success", 1), (2, "completed", "success", 2)),
        ])
        release.settle_checks(SHA)
        self.assertEqual([call for call in self.calls if call[:3] == ("gh", "run", "rerun")],
                         [("gh", "run", "rerun", "2", "--failed", "--repo", "o/r")])

    def test_settle_checks_reruns_ci_with_failed_filter_and_release_in_full(self):
        def page(*runs):
            return [{"workflow_runs": [
                {"id": run_id, "status": status, "conclusion": conclusion, "run_attempt": attempt,
                 **({"path": path} if path is not None else {})}
                for run_id, status, conclusion, attempt, path in runs
            ]}]
        release = self.settle_release([
            page(
                (1, "completed", "failure", 1, ".github/workflows/ci-macos.yml"),
                (2, "completed", "cancelled", 1, ".github/workflows/release.yml"),
                (3, "completed", "failure", 1, None),
            ),
            page(
                (1, "completed", "success", 2, ".github/workflows/ci-macos.yml"),
                (2, "completed", "success", 2, ".github/workflows/release.yml"),
                (3, "completed", "success", 2, None),
            ),
        ])
        release.settle_checks(SHA)
        self.assertEqual([call for call in self.calls if call[:3] == ("gh", "run", "rerun")], [
            ("gh", "run", "rerun", "1", "--failed", "--repo", "o/r"),
            ("gh", "run", "rerun", "2", "--repo", "o/r"),
            ("gh", "run", "rerun", "3", "--failed", "--repo", "o/r"),
        ])

    def test_moved_dev_gets_a_merge_and_a_failed_sync_does_not_block_publication(self):
        self.dev = "d" * 40
        self.release.publish()
        self.assertIn(("git", "merge", "--no-edit", SHA), self.calls)
        self.assertIn(("git", "push", "origin", "HEAD:refs/heads/dev"), self.calls)
        self.assertEqual(self.release.state["dev_sync"], "merged")
        self.calls.clear()
        self.failure = "--no-edit"
        self.release.publish()
        self.assertTrue(self.published())
        self.assertNotIn(("git", "push", "origin", "HEAD:refs/heads/dev"), self.calls)
        self.assertTrue(self.release.state["dev_sync"].startswith("failed:"))

    def test_resumed_failed_ci_uses_failed_filter_while_release_reruns_in_full(self):
        original = self.release.git
        self.release.git = lambda *args: (SHA + "\trefs/heads/release/nightly-test" if args[:1] == ("ls-remote",) else original(*args))
        failed_ci = nightly.FailedRun({"id": 12, "conclusion": "failure"})
        failed_release = nightly.FailedRun({"id": 34, "conclusion": "failure"})
        with patch.object(nightly, "Evidence") as evidence, \
                patch.object(nightly, "gh_json", return_value=self._default_failed_jobs()):
            evidence.return_value.proof.side_effect = [
                failed_ci, nightly.Pending("running"), nightly.Pending("running"), failed_release,
            ]
            self.release.publish()
        reruns = [call for call in self.calls if call[:3] == ("gh", "run", "rerun")]
        self.assertEqual(reruns, [
            ("gh", "run", "rerun", "12", "--failed", "--repo", "o/r"),
            ("gh", "run", "rerun", "34", "--repo", "o/r"),
        ])
        self.assertFalse(any(call[:3] == ("gh", "workflow", "run") for call in self.calls))

    def quiet_lock_free(self):
        with nightly.QUIET_BUILDS_LOCK.open("a") as probe:
            try:
                fcntl.flock(probe, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                return False
            fcntl.flock(probe, fcntl.LOCK_UN)
            return True

    def test_local_validation_pauses_other_builds_but_not_its_own_cargo(self):
        held = []
        original = self.release.run
        def observe(*args, **kwargs):
            if "validate" in map(str, args):
                held.append(not self.quiet_lock_free())
            return original(*args, **kwargs)
        self.release.run = observe
        self.release.publish()
        self.assertEqual(held, [True])
        self.assertTrue(self.quiet_lock_free())
        self.assertEqual(self.release.env["KRILL_RELEASE_BUILD"], "1")

    def ci_release(self, outcomes, gh_read=None, sleep=None, jitter=None):
        def default_gh(endpoint, paginate=False):
            if "/jobs?" in endpoint:
                return self._default_failed_jobs()
            if "/annotations" in endpoint:
                return []
            raise AssertionError(f"unexpected gh_json endpoint: {endpoint}")
        release = nightly.Release(self.config, self.release.state_dir,
                                  sleep=sleep, jitter=jitter, gh_read=gh_read or default_gh)
        release.run = self.fake_run
        evidence = patch.object(nightly, "Evidence")
        evidence.start().return_value.proof.side_effect = outcomes
        self.addCleanup(evidence.stop)
        if sleep is None:
            sleeper = patch.object(nightly.time, "sleep")
            sleeper.start()
            self.addCleanup(sleeper.stop)
        return release

    def test_failed_candidate_ci_is_rerun_once_in_place_instead_of_restarting_the_cycle(self):
        first = {"id": 7, "run_attempt": 1, "conclusion": "failure", "html_url": "https://example.invalid/7"}
        release = self.ci_release([nightly.FailedRun(first), nightly.FailedRun(first), nightly.Pending("rerun queued"),
                                   {"run_id": 7, "attempt": 2}])
        self.assertEqual(release.wait_ci(SHA, "release/nightly", {"ci-macos.yml"}),
                         {"ci-macos.yml": {"run_id": 7, "attempt": 2}})
        reruns = [call for call in self.calls if call[:3] == ("gh", "run", "rerun")]
        self.assertEqual(reruns, [("gh", "run", "rerun", "7", "--failed", "--repo", "o/r")])
        self.assertEqual(release.state["ci_reruns"], [7])

    def test_failed_release_workflow_reruns_all_jobs_without_failed_filter(self):
        first = {"id": 9, "run_attempt": 1, "conclusion": "failure", "html_url": "https://example.invalid/9"}
        release = self.ci_release([nightly.FailedRun(first), nightly.Pending("rerun queued"),
                                   {"run_id": 9, "attempt": 2}])
        self.assertEqual(release.wait_ci(SHA, "release/nightly", {"release.yml"}),
                         {"release.yml": {"run_id": 9, "attempt": 2}})
        reruns = [call for call in self.calls if call[:3] == ("gh", "run", "rerun")]
        self.assertEqual(reruns, [("gh", "run", "rerun", "9", "--repo", "o/r")])
        self.assertEqual(release.state["ci_reruns"], [9])

    def test_ci_rerun_falls_back_to_full_rerun_when_failed_filter_errors(self):
        first = {"id": 7, "run_attempt": 1, "conclusion": "failure", "html_url": "https://example.invalid/7"}
        release = self.ci_release([nightly.FailedRun(first), nightly.Pending("rerun queued"),
                                   {"run_id": 7, "attempt": 2}])
        self.failure = "--failed"
        self.assertEqual(release.wait_ci(SHA, "release/nightly", {"ci-macos.yml"}),
                         {"ci-macos.yml": {"run_id": 7, "attempt": 2}})
        reruns = [call for call in self.calls if call[:3] == ("gh", "run", "rerun")]
        self.assertEqual(reruns, [
            ("gh", "run", "rerun", "7", "--failed", "--repo", "o/r"),
            ("gh", "run", "rerun", "7", "--repo", "o/r"),
        ])
        self.assertEqual(release.state["ci_reruns"], [7])

    def test_several_failed_workflows_are_rerun_in_the_same_poll(self):
        polls = {"ci-macos.yml": 0, "ci-windows.yml": 0}
        def proof(workflow, *_args, **_kwargs):
            polls[workflow] += 1
            run_id = 1 if workflow == "ci-macos.yml" else 2
            if polls[workflow] == 1:
                raise nightly.FailedRun({"id": run_id, "run_attempt": 1, "conclusion": "failure"})
            return {"run_id": run_id, "attempt": 2}
        release = self.ci_release(proof)
        release.wait_ci(SHA, "release/nightly", set(polls))
        reruns = [call[3] for call in self.calls if call[:3] == ("gh", "run", "rerun")]
        self.assertEqual(reruns, ["1", "2"])
        self.assertEqual(polls, {"ci-macos.yml": 2, "ci-windows.yml": 2})

    def test_second_failure_after_the_rerun_stops_the_release(self):
        first = {"id": 7, "run_attempt": 1, "conclusion": "failure"}
        release = self.ci_release([nightly.FailedRun(first), nightly.Pending("rerun queued"),
                                   nightly.FailedRun({**first, "run_attempt": 2})])
        with self.assertRaisesRegex(nightly.NightlyError, "failed again"):
            release.wait_ci(SHA, "release/nightly", {"ci-macos.yml"})
        self.assertEqual(len([call for call in self.calls if call[:3] == ("gh", "run", "rerun")]), 1)

    def test_readback_failure_cannot_mark_published(self):
        original = self.release.run
        def missing(*args, **kwargs):
            result = original(*args, **kwargs)
            if "packaging/publish-github.sh" in args:
                (self.release.root / "publications" / SHA / "public-verification.json").unlink()
            return result
        self.release.run = missing
        with self.assertRaises(FileNotFoundError):
            self.release.publish()
        self.assertNotEqual(self.release.state["status"], "published")

    def test_any_local_gate_or_native_ci_failure_prevents_promotion_and_publication(self):
        for failure in ("packaging/test_nightly.py", "packaging/release_check.py", "ci"):
            with self.subTest(failure=failure):
                self.failure = failure
                self.calls.clear()
                with self.assertRaises(nightly.NightlyError):
                    self.release.publish()
                self.assertFalse(self.promoted())
                self.assertFalse(self.published())
                for path in (self.release.state_dir / "checks").glob("*"):
                    path.unlink()

    def test_main_race_or_candidate_mutation_prevents_promotion(self):
        for field, value in (("main", "d" * 40), ("current", BASE), ("dirty", " M Cargo.toml")):
            with self.subTest(field=field):
                old = getattr(self, field)
                setattr(self, field, value)
                self.calls.clear()
                with self.assertRaises(nightly.NightlyError):
                    self.release.publish()
                self.assertFalse(self.promoted())
                self.assertFalse(self.published())
                setattr(self, field, old)

    def test_main_ci_failure_keeps_existing_release(self):
        self.failure = "main-ci"
        with self.assertRaises(nightly.NightlyError):
            self.release.publish()
        self.assertTrue(self.promoted())
        self.assertFalse(self.published())

    def test_no_changes_skips_all_gates_and_remote_writes(self):
        self.release.prepare = lambda: None
        self.release.publish()
        self.assertEqual(self.calls, [])


class SnapshotTests(unittest.TestCase):
    def test_prepare_cuts_from_committed_dev_containing_main_without_touching_dirty_source(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source, origin = root / "source", root / "origin.git"

            def git(cwd, *args):
                return subprocess.check_output(["git", *args], cwd=cwd, stderr=subprocess.DEVNULL).decode().strip()

            git(root, "init", "--bare", "--initial-branch=main", str(origin))
            git(root, "init", "--initial-branch=main", str(source))
            git(source, "config", "user.name", "nightly test")
            git(source, "config", "user.email", "nightly@example.invalid")
            (source / "Cargo.toml").write_text('[workspace.package]\nversion = "0.1.1"\n')
            (source / "Cargo.lock").write_text("lock\n")
            (source / "THIRD_PARTY_NOTICES.md").write_text("notices\n")
            git(source, "add", ".")
            git(source, "commit", "-m", "published")
            git(source, "tag", "v0.1.1")
            git(source, "remote", "add", "origin", str(origin))
            git(source, "push", "origin", "main", "--tags")
            git(source, "checkout", "-b", "dev")
            (source / "dev-change").write_text("committed dev\n")
            git(source, "add", ".")
            git(source, "commit", "-m", "dev work")
            frozen = git(source, "rev-parse", "HEAD")
            git(source, "push", "origin", "dev")
            git(source, "checkout", "main")
            (source / "main-change").write_text("separate main commit\n")
            git(source, "add", ".")
            git(source, "commit", "-m", "other release work")
            git(source, "push", "origin", "main")
            git(source, "checkout", "dev")
            (source / "dev-change").write_text("dirty tracked edit; must remain local\n")
            (source / "dirty-file").write_text("must remain local\n")
            status = git(source, "status", "--porcelain")
            config = {"source": str(source), "branch": "dev", "repo": "o/r", "run_root": str(root / "nightly"),
                      "target_dir": str(nightly.TARGETS / "nightly"), "key_file": "/unused",
                      "user.name": "nightly test", "user.email": "nightly@example.invalid"}
            release = nightly.Release(config, root / "state")
            real_command = nightly.command

            def local_command(args, **kwargs):
                args = list(map(str, args))
                if args[:4] == ["git", "remote", "add", "origin"]:
                    args[-1] = str(origin)
                if args[:3] == ["gh", "release", "view"]:
                    return json.dumps({"tagName": "v0.1.1"})
                if args[0] in ("cargo", "python3"):
                    return ""  # 고정 fixture에는 바뀌는 의존성·고지문이 없다.
                return real_command(args, **kwargs)

            with patch.object(nightly, "command", side_effect=local_command):
                with self.assertRaisesRegex(nightly.NightlyError, "missing from origin/dev"):
                    release.prepare()
            git(source, "stash", "--include-untracked")
            git(source, "merge", "--no-edit", "main")
            frozen = git(source, "rev-parse", "HEAD")
            git(source, "push", "origin", "dev")
            git(source, "stash", "pop")
            release = nightly.Release(config, root / "state")
            with patch.object(nightly, "command", side_effect=local_command):
                sha, _branch, version, _main = release.prepare()
            self.assertEqual(version, "0.1.2")
            self.assertEqual(release.state["source_head"], frozen)
            self.assertEqual(git(release.work, "rev-parse", "HEAD^"), frozen)
            self.assertEqual(git(source, "rev-parse", "HEAD"), frozen)
            self.assertEqual(git(source, "status", "--porcelain"), status)
            self.assertEqual((release.work / "dev-change").read_text(), "committed dev\n")
            self.assertEqual((release.work / "main-change").read_text(), "separate main commit\n")
            self.assertFalse((release.work / "dirty-file").exists())
            self.assertEqual(git(release.work, "status", "--porcelain"), "")
            self.assertNotEqual(sha, frozen)
            with patch.object(nightly, "command", side_effect=local_command):
                resumed = nightly.Release(config, root / "state")
                self.assertEqual(resumed.prepare()[0], sha)
                self.assertTrue(resumed.state["resumed"])
                pending = root / "state/pending.json"
                data = json.loads(pending.read_text())
                data["created_at"] = "2000-01-01T00:00:00+00:00"
                nightly.write_json(pending, data)
                renewed = nightly.Release(config, root / "state")
                self.assertNotEqual(renewed.prepare()[0], sha)
                self.assertFalse(renewed.state.get("resumed", False))

            self.assertIn(f"Nightly-Source: {frozen}", git(release.work, "log", "-1", "--format=%B"))
            config["after_release"] = "0.1.1"
            with patch.object(nightly, "command", side_effect=local_command):
                incomplete = nightly.Release(config, root / "incomplete-state")
                self.assertIsNone(incomplete.prepare())
            self.assertIn("release assets", incomplete.state["reason"])
            config["after_release"] = "0.1.2"
            with patch.object(nightly, "command", side_effect=local_command):
                waiting = nightly.Release(config, root / "waiting-state")
                self.assertIsNone(waiting.prepare())
            self.assertEqual(waiting.state["status"], "skipped")
            self.assertIn("existing v0.1.2 release owner", waiting.state["reason"])


    def test_promoted_candidate_resumes_after_dev_moved_with_it_or_past_it(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source, origin = root / "source", root / "origin.git"

            def git(cwd, *args):
                return subprocess.check_output(["git", *args], cwd=cwd, stderr=subprocess.DEVNULL).decode().strip()

            git(root, "init", "--bare", "--initial-branch=main", str(origin))
            git(root, "init", "--initial-branch=main", str(source))
            git(source, "config", "user.name", "nightly test")
            git(source, "config", "user.email", "nightly@example.invalid")
            (source / "Cargo.toml").write_text('[workspace.package]\nversion = "0.1.1"\n')
            (source / "Cargo.lock").write_text("lock\n")
            (source / "THIRD_PARTY_NOTICES.md").write_text("notices\n")
            git(source, "add", ".")
            git(source, "commit", "-m", "published")
            git(source, "tag", "v0.1.1")
            git(source, "remote", "add", "origin", str(origin))
            git(source, "push", "origin", "main", "--tags")
            git(source, "checkout", "-b", "dev")
            (source / "dev-change").write_text("committed dev\n")
            git(source, "add", ".")
            git(source, "commit", "-m", "dev work")
            git(source, "push", "origin", "dev")
            config = {"source": str(source), "branch": "dev", "repo": "o/r", "run_root": str(root / "nightly"),
                      "target_dir": str(nightly.TARGETS / "nightly"), "key_file": "/unused",
                      "user.name": "nightly test", "user.email": "nightly@example.invalid"}
            real_command = nightly.command

            def local_command(args, **kwargs):
                args = list(map(str, args))
                if args[:4] == ["git", "remote", "add", "origin"]:
                    args[-1] = str(origin)
                if args[:3] == ["gh", "release", "view"]:
                    return json.dumps({"tagName": "v0.1.1"})
                if args[0] in ("cargo", "python3"):
                    return ""
                return real_command(args, **kwargs)

            def prepare():
                release = nightly.Release(config, root / "state")
                return release, release.prepare()

            with patch.object(nightly, "command", side_effect=local_command):
                release, (sha, _branch, version, base) = prepare()
                self.assertEqual(version, "0.1.2")
                # 게시와 dev 반영 전에 멈춤: 후보가 main에만 올라갔다. dev에 main이 없어도 멈추지 않고 이어 간다.
                git(release.work, "push", "origin", f"{sha}:refs/heads/main")
                release, again = prepare()
                self.assertEqual(again, (sha, nightly.CANDIDATE_BRANCH, "0.1.2", base))
                self.assertTrue(release.state["resumed"])
                # 게시 전 멈춤: 후보가 main과 dev에 이미 올라갔다.
                git(release.work, "push", "origin", f"{sha}:refs/heads/main", f"{sha}:refs/heads/dev")
                release, again = prepare()
                self.assertEqual(again, (sha, nightly.CANDIDATE_BRANCH, "0.1.2", base))
                self.assertTrue(release.state["resumed"])
                # 그 뒤 dev에 새 PR이 들어와도 main에 올라간 후보를 먼저 끝낸다.
                git(source, "fetch", "origin", "dev")
                git(source, "checkout", "-B", "dev", "origin/dev")
                (source / "later").write_text("later\n")
                git(source, "add", ".")
                git(source, "commit", "-m", "later work")
                git(source, "push", "origin", "dev")
                release, again = prepare()
                self.assertEqual(again[0], sha)
                self.assertTrue(release.state["resumed"])

    def test_dev_that_merged_the_release_back_creates_no_candidate(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source, origin = root / "source", root / "origin.git"

            def git(cwd, *args):
                return subprocess.check_output(["git", *args], cwd=cwd, stderr=subprocess.DEVNULL).decode().strip()

            def commit(message, **files):
                for name, text in files.items():
                    (source / name).write_text(text)
                git(source, "add", ".")
                git(source, "commit", "-m", message)

            git(root, "init", "--bare", "--initial-branch=main", str(origin))
            git(root, "init", "--initial-branch=main", str(source))
            git(source, "config", "user.name", "nightly test")
            git(source, "config", "user.email", "nightly@example.invalid")
            git(source, "remote", "add", "origin", str(origin))
            commit("base", **{"Cargo.toml": '[workspace.package]\nversion = "0.1.1"\n', "Cargo.lock": "lock\n",
                              "THIRD_PARTY_NOTICES.md": "notices\n"})
            git(source, "checkout", "-b", "dev")
            commit("fix on dev", fix="fixed\n")
            git(source, "checkout", "main")
            git(source, "merge", "--ff-only", "dev")
            commit("Release v0.1.2", **{"Cargo.toml": '[workspace.package]\nversion = "0.1.2"\n'})
            git(source, "tag", "v0.1.2")
            git(source, "checkout", "dev")
            git(source, "merge", "--no-ff", "--no-edit", "main")
            git(source, "push", "origin", "main", "dev", "--tags")
            config = {"source": str(source), "branch": "dev", "repo": "o/r", "run_root": str(root / "nightly"),
                      "target_dir": str(nightly.TARGETS / "nightly"), "key_file": "/unused",
                      "user.name": "nightly test", "user.email": "nightly@example.invalid"}
            assets = [{"name": n} for n in ("Krill-0.1.2.dmg", "Krill-0.1.2-windows-x64.zip",
                                            "latest.json", "latest-windows.json")]
            real_command = nightly.command

            def local_command(args, **kwargs):
                args = list(map(str, args))
                if args[:4] == ["git", "remote", "add", "origin"]:
                    args[-1] = str(origin)
                if args[:3] == ["gh", "release", "view"]:
                    return json.dumps({"tagName": "v0.1.2", "assets": assets})
                if args[0] in ("cargo", "python3"):
                    raise AssertionError(f"no candidate may be built: {args}")
                return real_command(args, **kwargs)

            merged = subprocess.run(["git", "merge-base", "--is-ancestor", "dev", "v0.1.2"], cwd=source)
            self.assertEqual(merged.returncode, 1, "dev must not be an ancestor of the release")
            release = nightly.Release(config, root / "state")
            with patch.object(nightly, "command", side_effect=local_command):
                self.assertIsNone(release.prepare())
            self.assertEqual(release.state["status"], "skipped")
            self.assertIn("no committed changes", release.state["reason"])
            self.assertFalse((root / "state/pending.json").exists())


class KoreanNotesTests(unittest.TestCase):
    def test_titles_keep_user_facing_changes_like_the_app(self):
        log = "\n".join([
            "Release v0.2.52", "Merge branch 'dev'", "test(log): widen a timeout",
            "fix(updater): reopen the app when the relauncher fails (#90)",
            "feat(app)!: open settings as a modal", "chore: bump", "plain subject",
            "fix(updater): reopen the app when the relauncher fails"])
        self.assertEqual(nightly.release_titles(log), [
            "Reopen the app when the relauncher fails", "Open settings as a modal", "Plain subject"])

    def test_translator_output_must_be_a_short_korean_array(self):
        self.assertEqual(nightly.korean_items('```json\n["앱을 다시 띄웁니다."]\n```'), ["앱을 다시 띄웁니다."])
        for bad in ("no array", "[]", '["English only"]', '["가"' + ', "가"' * 12 + "]", '[1]'):
            with self.assertRaises(ValueError, msg=bad):
                nightly.korean_items(bad)

    def test_release_commit_gets_korean_notes_and_translation_failure_never_blocks(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            work = root / "nightly/repository"
            work.mkdir(parents=True)

            def git(*args):
                return subprocess.check_output(["git", *args], cwd=work, stderr=subprocess.DEVNULL).decode().strip()

            git("init", "--initial-branch=main")
            git("config", "user.name", "t")
            git("config", "user.email", "t@example.invalid")
            notes = work / nightly.KOREAN_NOTES
            notes.parent.mkdir(parents=True)
            notes.write_text('{\n  "0.1.1": [\n    "이전 항목입니다."\n  ]\n}\n', encoding="utf-8")
            git("add", ".")
            git("commit", "-m", "Release v0.1.1")
            published = git("rev-parse", "HEAD")
            git("commit", "--allow-empty", "-m", "fix(app): keep tabs (#7)")
            config = {"repo": "o/r", "run_root": str(root / "nightly"), "target_dir": str(nightly.TARGETS / "n"),
                      "key_file": "/unused", "translator": "/fake/claude"}
            release = nightly.Release(config, root / "state")
            real = nightly.command
            prompts = []

            def fake(args, **kwargs):
                if str(args[0]) != "/fake/claude":
                    return real(args, **kwargs)
                prompts.append(str(args[-1]))
                self.assertNotEqual(Path(kwargs["cwd"]), work)
                return '["탭을 유지합니다."]'

            with patch.object(nightly, "command", side_effect=fake):
                release.write_korean_notes("0.1.2", published)
            data = json.loads(notes.read_text(encoding="utf-8"))
            self.assertEqual(list(data), ["0.1.2", "0.1.1"])
            self.assertEqual(data["0.1.2"], ["탭을 유지합니다."])
            self.assertIn("- Keep tabs", prompts[0])
            self.assertIn("docs/releases/ko.json", git("diff", "--cached", "--name-only"))

            # 이미 있는 버전은 번역기를 다시 부르지 않는다.
            with patch.object(nightly, "command", side_effect=AssertionError("translator called")):
                release.write_korean_notes("0.1.2", published)

            before = notes.read_text(encoding="utf-8")
            with patch.object(nightly, "command", side_effect=lambda a, **k: real(a, **k) if str(a[0]) == "git" else "not json"):
                release.write_korean_notes("0.1.3", published)
            self.assertEqual(notes.read_text(encoding="utf-8"), before)
            self.assertTrue(release.state["korean_notes"].startswith("skipped:"))


class ArtifactTests(unittest.TestCase):
    def test_artifact_is_bound_to_attempt_id_head_and_github_digest(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            buffer = io.BytesIO()
            with zipfile.ZipFile(buffer, 'w') as archive:
                archive.writestr('source-commit-windows.txt', SHA)
            raw = buffer.getvalue()
            artifact = {'id': 8, 'name': 'windows-attempt-2', 'expired': False,
                        'digest': 'sha256:' + hashlib.sha256(raw).hexdigest(),
                        'workflow_run': {'id': 123, 'head_sha': SHA}}
            def read(*_args, **_kwargs): return [{'artifacts': [artifact]}]
            def fetch(identifier, stream):
                self.assertEqual(identifier, 8)
                stream.write(raw)
            proof = download_artifact('o/r', 123, 2, artifact['name'], root / 'valid', SHA, read, fetch)
            self.assertEqual(proof['attempt'], 2)
            self.assertEqual((root / 'valid/source-commit-windows.txt').read_text(), SHA)
            for field, value in (('expired', True), ('digest', 'sha256:' + '0' * 64),
                                 ('workflow_run', {'id': 123, 'head_sha': BASE})):
                old = artifact[field]
                artifact[field] = value
                with self.subTest(field=field), self.assertRaises(ValueError):
                    download_artifact('o/r', 123, 2, artifact['name'], root / field, SHA, read, fetch)
                artifact[field] = old
            with self.assertRaises(ValueError):
                download_artifact('o/r', 123, 3, artifact['name'], root / 'attempt', SHA, read, fetch)
            buffer = io.BytesIO()
            with zipfile.ZipFile(buffer, 'w') as archive: archive.writestr('../outside', b'unsafe')
            raw = buffer.getvalue()
            artifact['digest'] = 'sha256:' + hashlib.sha256(raw).hexdigest()
            with self.assertRaisesRegex(ValueError, 'unsafe'):
                download_artifact('o/r', 123, 2, artifact['name'], root / 'unsafe', SHA, read, fetch)
            self.assertFalse((root / 'outside').exists())


class RecoveryTests(unittest.TestCase):
    def test_remote_publication_readback_resumes_from_preserved_plan_and_never_skips_partial_release(self):
        for valid in (True, False):
            with self.subTest(valid=valid), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                config = {'repo': 'o/r', 'branch': 'dev', 'run_root': str(root), 'target_dir': '/unused', 'key_file': '/unused'}
                release = nightly.Release(config, root / 'state')
                release.work.mkdir()
                release.state['public_key'] = PUB
                pending = release.state_dir / 'pending.json'
                nightly.write_json(pending, {'candidate_head': SHA, 'previous_release': 'v0.1.1'})
                audit = root / 'publications' / SHA
                nightly.write_json(audit / 'publication.json', {'signed': 'retained outside clone'})
                def git(*args):
                    if args[:2] == ('config', '--get'): return 'true'
                    if args[:1] == ('rev-parse',): return SHA
                    return ''
                release.git = git
                release.ancestor = lambda *_args: True
                def run(*args, **_kwargs):
                    if args[:3] == ('gh', 'release', 'view'):
                        return json.dumps({'tagName': 'v0.1.2', 'assets': []})
                    if 'packaging/release_verify.py' in args:
                        if not valid: raise nightly.NightlyError('partial remote publication')
                        nightly.write_json(audit / 'public-verification.json', {'head': SHA, 'tag': 'v0.1.2',
                                           'verified_assets': list(range(11))})
                    return ''
                release.run = run
                if valid:
                    self.assertIsNone(release.prepare())
                    self.assertEqual(release.state['status'], 'published')
                    self.assertFalse(pending.exists())
                else:
                    with self.assertRaisesRegex(nightly.NightlyError, 'partial'):
                        release.prepare()
                    self.assertNotEqual(release.state['status'], 'published')
                    self.assertTrue(pending.exists())
                self.assertTrue((audit / 'publication.json').exists())

    @unittest.skipUnless(sys.platform == 'darwin', 'BSD lockf interoperation')
    def test_cancellation_reaps_owned_child_before_releasing_shared_lock(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            config = root / 'config.json'
            config.write_text('{}')
            lock = root / 'publish.lock'
            marker = root / 'child.pid'
            previous_handler = signal.getsignal(signal.SIGTERM)
            def cancel():
                for _ in range(100):
                    if marker.exists():
                        os.kill(os.getpid(), signal.SIGTERM)
                        return
                    time.sleep(0.02)
            def work(*_args):
                blocked = subprocess.run(['/usr/bin/lockf', '-k', '-t', '0', str(lock), '/usr/bin/true'], capture_output=True)
                self.assertEqual(blocked.returncode, 75)
                nightly.command([sys.executable, '-c',
                    'import os,time; from pathlib import Path; Path(' + repr(str(marker)) + ').write_text(str(os.getpid())); time.sleep(15)'], timeout=5)
            timer = threading.Thread(target=cancel)
            timer.start()
            try:
                with patch.object(nightly, 'PUBLISH_LOCK', lock), patch.object(nightly, 'run_release', side_effect=work), \
                        patch.object(sys, 'argv', ['nightly.py', 'run', '--config', str(config)]):
                    with self.assertRaises(SystemExit): nightly.main()
                pid = int(marker.read_text())
                with self.assertRaises(ProcessLookupError): os.kill(pid, 0)
                unlocked = subprocess.run(['/usr/bin/lockf', '-k', '-t', '0', str(lock), '/usr/bin/true'], capture_output=True)
                self.assertEqual(unlocked.returncode, 0)
            finally:
                signal.signal(signal.SIGTERM, previous_handler)
                timer.join()


class StartTests(unittest.TestCase):
    """수동 출고는 설치된 실행기를 세션과 분리해 띄우고 바로 돌아와야 한다(터미널이 닫혀도 계속 진행)."""

    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.config = self.root / "config.json"
        self.config.write_text("{}")
        self.report = self.root / "runner.json"
        for name, value in (("LOGS", self.root / "logs"), ("START_GRACE", 1)):
            patcher = patch.object(nightly, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)

    def install_runner(self, body):
        (self.root / "nightly.py").write_text("import json, os, sys, time\n" + body)

    def test_runner_is_detached_from_the_caller_session_and_receives_the_reason(self):
        self.install_runner(
            f"json.dump({{'argv': sys.argv[1:], 'sid': os.getsid(0), 'reason': os.environ.get({nightly.REASON_ENV!r}),"
            f" 'version': os.environ.get({nightly.VERSION_ENV!r})}},"
            f" open({str(self.report)!r}, 'w'))\ntime.sleep(30)\n")
        pid = nightly.start(self.config, "사용자 지시: 릴리스", "v0.5.0")
        self.addCleanup(lambda: os.kill(pid, signal.SIGKILL))
        for _ in range(100):
            if self.report.exists() and self.report.stat().st_size:
                break
            time.sleep(0.05)
        report = json.loads(self.report.read_text())
        self.assertEqual(report["argv"], ["run", "--config", str(self.config)])
        self.assertEqual(report["reason"], "사용자 지시: 릴리스")
        self.assertEqual(report["version"], "0.5.0")
        self.assertNotEqual(report["sid"], os.getsid(0))
        self.assertEqual(report["sid"], pid)

    def test_start_refuses_without_reason_runner_or_while_a_release_runs_and_reports_early_exit(self):
        with self.assertRaisesRegex(nightly.NightlyError, "--reason"):
            nightly.start(self.config, " ")
        with self.assertRaisesRegex(nightly.NightlyError, "not installed"):
            nightly.start(self.config, "사용자 지시")
        self.install_runner("sys.exit(3)\n")
        with (self.root / "run.lock").open("w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaisesRegex(nightly.NightlyError, "already in progress"):
                nightly.start(self.config, "사용자 지시")
        with self.assertRaisesRegex(nightly.NightlyError, r"exited early \(3\)"):
            nightly.start(self.config, "사용자 지시")


class NotifyTests(unittest.TestCase):
    def test_failed_and_skipped_runs_are_reported_and_a_broken_notifier_keeps_the_result(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            sent = root / "sent.txt"
            notifier = root / "notify"
            notifier.write_text(f"#!/bin/sh\n[ \"$1\" = 알림-크론 ] || exit 3\ncat >> {sent}\necho >> {sent}\n")
            notifier.chmod(0o755)

            class Failing:
                def __init__(self, _config, _state_dir):
                    self.state = {"status": "running"}
                def update(self, **values):
                    self.state.update(values)
                def publish(self):
                    raise nightly.NightlyError("run 1: failure")

            class Skipping(Failing):
                def publish(self):
                    self.update(status="skipped", reason="no committed changes since the last published release")

            with patch.object(nightly, "NOTIFIER", notifier), patch.object(nightly, "LOGS", root / "logs"):
                with patch.object(nightly, "Release", Failing), self.assertRaises(nightly.NightlyError):
                    nightly.run_release({}, root / "state")
                with patch.object(nightly, "Release", Skipping):
                    nightly.run_release({}, root / "state")
                notifier.write_text("#!/bin/sh\nexit 1\n")
                with patch.object(nightly, "Release", Skipping):
                    nightly.run_release({}, root / "state")
            text = sent.read_text()
            self.assertIn("Krill nightly 실패: run 1: failure", text)
            self.assertIn("로그: " + str(root / "logs"), text)
            self.assertIn("Krill nightly 건너뜀: no committed changes", text)
            self.assertEqual(text.count("Krill nightly"), 2)


class VolumeProbeTests(unittest.TestCase):
    def test_probe_volume_access_times_out_without_blocking_parent(self):
        sleeps = []
        started = time.monotonic()
        with self.assertRaisesRegex(nightly.NightlyError, r"timed out after 0\.2s \(4 attempt\(s\), last stage: startup\)"):
            nightly.probe_volume_access(
                Path("/Volumes/krill-build"),
                Path("/Volumes/krill-build/nightly"),
                Path("/Volumes/krill-build/targets/nightly"),
                timeout=0.2,
                probe_script="import time; time.sleep(10)",
                sleep=sleeps.append,
            )
        self.assertLess(time.monotonic() - started, 3.0)
        self.assertEqual(sleeps, [5, 15, 30])

    def test_probe_volume_access_rejects_unmounted_and_out_of_volume_paths(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            with self.assertRaisesRegex(nightly.NightlyError, "not mounted"):
                nightly.probe_volume_access(
                    root / "not-a-mount",
                    root / "not-a-mount/nightly",
                    root / "not-a-mount/targets/nightly",
                    timeout=5,
                )
            script = (
                "import sys; from pathlib import Path; "
                "v = Path(sys.argv[1]).resolve(); r = Path(sys.argv[2]).resolve(); t = Path(sys.argv[3]).resolve(); "
                "sys.stderr.write(f'nightly work and Cargo targets must stay on {v}\\n') "
                "if (v not in r.parents or (v / 'targets') not in t.parents) else None; "
                "sys.exit(11 if (v not in r.parents or (v / 'targets') not in t.parents) else 0)"
            )
            with self.assertRaisesRegex(nightly.NightlyError, "must stay on"):
                nightly.probe_volume_access(
                    root,
                    root / "nightly",
                    Path("/tmp/outside-target"),
                    timeout=5,
                    probe_script=script,
                )
            nightly.probe_volume_access(
                root,
                root / "nightly",
                root / "targets/nightly",
                timeout=5,
                probe_script=script,
            )

    def test_probe_volume_access_retries_after_transient_timeout_and_succeeds(self):
        with tempfile.TemporaryDirectory() as temporary:
            counter = Path(temporary) / "count"
            script = (
                "import sys, time; from pathlib import Path; "
                f"p = Path({str(counter)!r}); "
                "n = int(p.read_text()) + 1 if p.exists() else 1; "
                "p.write_text(str(n)); "
                "sys.stdout.write('write\\n'); sys.stdout.flush(); "
                "time.sleep(10) if n == 1 else sys.exit(0)"
            )
            nightly.probe_volume_access(
                Path("/Volumes/krill-build"),
                Path("/Volumes/krill-build/nightly"),
                Path("/Volumes/krill-build/targets/nightly"),
                timeout=1.0,
                probe_script=script,
                attempts=2,
                retry_delay=0,
            )
            self.assertEqual(int(counter.read_text()), 2)

    def test_probe_volume_access_exhausts_retries_and_reports_last_stage(self):
        with tempfile.TemporaryDirectory() as temporary:
            counter = Path(temporary) / "write_count"
            write_script = (
                "import sys, time; from pathlib import Path; "
                f"p = Path({str(counter)!r}); "
                "n = int(p.read_text()) + 1 if p.exists() else 1; "
                "p.write_text(str(n)); "
                "sys.stdout.write('resolve-volume\\nwrite\\n'); sys.stdout.flush(); "
                "time.sleep(10)"
            )
            started = time.monotonic()
            with self.assertRaisesRegex(
                nightly.NightlyError,
                r"timed out after 1\.0s \(2 attempt\(s\), last stage: write\): /Volumes/krill-build",
            ):
                nightly.probe_volume_access(
                    Path("/Volumes/krill-build"),
                    Path("/Volumes/krill-build/nightly"),
                    Path("/Volumes/krill-build/targets/nightly"),
                    timeout=1.0,
                    probe_script=write_script,
                    attempts=2,
                    retry_delay=0,
                )
            self.assertLess(time.monotonic() - started, 5.0)
            self.assertEqual(int(counter.read_text()), 2)

            startup_counter = Path(temporary) / "startup_count"
            startup_script = (
                "import time; from pathlib import Path; "
                f"p = Path({str(startup_counter)!r}); "
                "n = int(p.read_text()) + 1 if p.exists() else 1; "
                "p.write_text(str(n)); "
                "time.sleep(10)"
            )
            started = time.monotonic()
            sleeps = []
            with self.assertRaisesRegex(
                nightly.NightlyError,
                r"timed out after 0\.6s \(2 attempt\(s\), last stage: startup\): /Volumes/krill-build",
            ):
                nightly.probe_volume_access(
                    Path("/Volumes/krill-build"),
                    Path("/Volumes/krill-build/nightly"),
                    Path("/Volumes/krill-build/targets/nightly"),
                    timeout=0.6,
                    probe_script=startup_script,
                    attempts=2,
                    retry_delay=None,
                    sleep=sleeps.append,
                )
            self.assertLess(time.monotonic() - started, 5.0)
            self.assertEqual(int(startup_counter.read_text()), 2)
            self.assertEqual(sleeps, [5])

    def test_probe_volume_access_does_not_retry_on_nonzero_exit(self):
        with tempfile.TemporaryDirectory() as temporary:
            counter = Path(temporary) / "count"
            script = (
                "import sys; from pathlib import Path; "
                f"p = Path({str(counter)!r}); "
                "n = int(p.read_text()) + 1 if p.exists() else 1; "
                "p.write_text(str(n)); "
                "sys.stderr.write('external build volume is not mounted: fake\\n'); "
                "sys.exit(10)"
            )
            with self.assertRaisesRegex(nightly.NightlyError, "not mounted"):
                nightly.probe_volume_access(
                    Path("/Volumes/krill-build"),
                    Path("/Volumes/krill-build/nightly"),
                    Path("/Volumes/krill-build/targets/nightly"),
                    timeout=5,
                    probe_script=script,
                    attempts=3,
                    retry_delay=0,
                )
            self.assertEqual(int(counter.read_text()), 1)

    def test_probe_volume_access_timeout_with_stdout_held_open_does_not_block(self):
        with tempfile.TemporaryDirectory() as temporary:
            pid_file = Path(temporary) / "grandchild.pid"

            def cleanup_grandchild():
                if pid_file.exists():
                    with contextlib.suppress(OSError, ValueError):
                        os.kill(int(pid_file.read_text().strip()), signal.SIGKILL)

            self.addCleanup(cleanup_grandchild)
            script = (
                "import subprocess, sys, time; from pathlib import Path; "
                "child = subprocess.Popen(['/bin/sleep', '30'], "
                "stdin=subprocess.DEVNULL, stdout=None, stderr=subprocess.DEVNULL, start_new_session=True); "
                f"Path({str(pid_file)!r}).write_text(str(child.pid)); "
                "sys.stdout.write('mkdir\\n'); sys.stdout.flush(); "
                "time.sleep(30)"
            )
            started = time.monotonic()
            with self.assertRaisesRegex(
                nightly.NightlyError,
                r"timed out after 1\.0s \(1 attempt\(s\), last stage: mkdir\): /Volumes/krill-build",
            ):
                nightly.probe_volume_access(
                    Path("/Volumes/krill-build"),
                    Path("/Volumes/krill-build/nightly"),
                    Path("/Volumes/krill-build/targets/nightly"),
                    timeout=1.0,
                    probe_script=script,
                    attempts=1,
                    retry_delay=0,
                )
            self.assertLess(time.monotonic() - started, 5.0)
            grandchild_pid = int(pid_file.read_text().strip())
            os.kill(grandchild_pid, 0)

    def test_volume_probe_script_emits_flushed_stage_markers_in_order(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            script = "import os\nos.path.ismount = lambda _p: True\n" + nightly._VOLUME_PROBE_SCRIPT
            result = subprocess.run(
                [sys.executable, "-c", script, str(root), str(root / "nightly"), str(root / "targets/nightly")],
                capture_output=True,
                text=True,
                timeout=5,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stderr, "")
            lines = result.stdout.splitlines()
            self.assertEqual(
                lines[:6],
                ["resolve-volume", "ismount", "resolve-paths", "mkdir", "write", "done"],
            )
            self.assertEqual(lines[6], f"resolved-target:{(root / 'targets/nightly').resolve()}")

    def test_probe_volume_access_retries_four_times_with_progressive_backoff_and_resolves_inside_probe(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            counter = root / "count"
            sleeps = []
            expected_target = (root / "targets/nightly").resolve()
            script = (
                "import sys, time; from pathlib import Path; "
                f"p = Path({str(counter)!r}); "
                "n = int(p.read_text()) + 1 if p.exists() else 1; "
                "p.write_text(str(n)); "
                "sys.stdout.write('resolve-paths\\n'); sys.stdout.flush(); "
                f"time.sleep(10) if n < 4 else (sys.stdout.write('done\\nresolved-target:{expected_target}\\n'), sys.exit(0))"
            )
            resolved = nightly.probe_volume_access(
                root,
                root / "nightly",
                root / "targets/../targets/nightly",
                timeout=0.4,
                probe_script=script,
                sleep=sleeps.append,
            )
            self.assertEqual(int(counter.read_text()), 4)
            self.assertEqual(sleeps, [5, 15, 30])
            self.assertEqual(resolved, expected_target)

    def test_preflight_does_not_call_resolve_on_target_dir_outside_probe(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            key = root / "key"
            key.write_text("dummy")
            target_str = "/Volumes/krill-build/targets/krill-publish"
            config = {
                "repo": "o/r",
                "branch": "dev",
                "run_root": "/Volumes/krill-build/nightly",
                "target_dir": target_str,
                "key_file": str(key),
                "key_tool": "/fake/key_tool.py",
            }
            real_resolve = Path.resolve

            def guarded_resolve(self_path, *args, **kwargs):
                if str(self_path) == target_str:
                    raise AssertionError("preflight must not call target_dir.resolve() outside probe_volume_access")
                return real_resolve(self_path, *args, **kwargs)

            def fake_cmd(args, **_kwargs):
                if args[:2] == ["/usr/bin/python3", "/fake/key_tool.py"]:
                    return PUB
                return "ok"

            with patch.object(nightly.sys, "platform", "darwin"), \
                    patch.object(nightly, "probe_volume_access", return_value=Path(target_str)) as probed, \
                    patch.object(nightly.shutil, "which", return_value="/usr/bin/tool"), \
                    patch.object(nightly, "command", side_effect=fake_cmd), \
                    patch.object(Path, "resolve", guarded_resolve):
                # If machine timezone isn't KST, mock datetime offset cleanly.
                if nightly.datetime.now().astimezone().utcoffset() == nightly.timedelta(hours=9):
                    self.assertEqual(nightly.preflight(config), PUB)
                else:
                    from datetime import timezone
                    kst = timezone(nightly.timedelta(hours=9))
                    with patch.object(nightly, "datetime") as dt:
                        dt.now.return_value = nightly.datetime(2026, 12, 26, 0, 0, tzinfo=kst)
                        self.assertEqual(nightly.preflight(config), PUB)
            probed.assert_called_once_with(nightly.VOLUME, config["run_root"], target_str)

    def test_probe_volume_access_rejects_invalid_attempts(self):
        with self.assertRaises(ValueError):
            nightly.probe_volume_access(
                Path("/Volumes/krill-build"),
                Path("/Volumes/krill-build/nightly"),
                Path("/Volumes/krill-build/targets/nightly"),
                attempts=0,
            )


class ClassifierAndRetryTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.config = {
            "run_root": str(self.root),
            "target_dir": "/Volumes/krill-build/targets/krill-publish",
            "key_file": "/unused",
            "repo": "o/r",
            "branch": "dev",
        }
        self.calls = []

    def fake_run(self, *args, **_kwargs):
        args = tuple(map(str, args))
        self.calls.append(args)
        return ""

    def test_pure_runner_unacquired_with_failed_aggregator_retries_up_to_8x_with_backoff_and_succeeds(self):
        unacquired_jobs = [
            {"jobs": [
                {"id": 10, "name": "changes", "runner_name": "ubuntu-1", "conclusion": "success",
                 "steps": [{"name": "detect", "conclusion": "success"}]},
                {"id": 11, "name": "macos-release (macos-15)", "runner_name": None, "conclusion": "cancelled",
                 "steps": []},
                {"id": 12, "name": "ci-macos", "runner_name": "ubuntu-2", "conclusion": "failure",
                 "steps": [{"name": "결과 집계", "conclusion": "failure"}]},
            ]}
        ]
        # Verify classifier directly first.
        classified = nightly.classify_run_failure(
            "o/r", {"id": 500, "run_attempt": 1}, read=lambda _ep, paginate=False: unacquired_jobs
        )
        self.assertEqual(classified["kind"], "runner_unacquired")
        self.assertEqual(classified["unacquired_jobs"], ["macos-release (macos-15)"])
        self.assertEqual(classified["code_failure_jobs"], [])
        self.assertEqual(classified["ignored_aggregators"], ["ci-macos"])

        # Simulate 8 consecutive runner_unacquired failures -> 8 retries -> attempt 9 succeeds!
        outcomes = [
            nightly.FailedRun({"id": 500, "run_attempt": attempt, "conclusion": "failure",
                               "html_url": "https://example.invalid/500"})
            for attempt in range(1, 9)
        ] + [{"run_id": 500, "attempt": 9}]
        sleeps = []
        release = nightly.Release(
            self.config,
            self.root / "state",
            sleep=sleeps.append,
            jitter=lambda _lo, _hi: 1.0,
            gh_read=lambda ep, paginate=False: unacquired_jobs if "/jobs?" in ep else [],
        )
        release.run = self.fake_run
        logs = io.StringIO()
        with patch.object(nightly, "Evidence") as evidence, contextlib.redirect_stdout(logs):
            evidence.return_value.proof.side_effect = outcomes
            result = release.wait_ci(SHA, "release/nightly", {"ci-macos.yml"})
        self.assertEqual(result, {"ci-macos.yml": {"run_id": 500, "attempt": 9}})
        reruns = [call for call in self.calls if call[:3] == ("gh", "run", "rerun")]
        self.assertEqual(len(reruns), 8)
        # Expect backoff sleeps interleaved with 30s poll sleeps: [60, 30, 90, 30, 120, 30, 180, 30, 240, 30, 300, 30, 300, 30, 300, 30]
        backoff_sleeps = sleeps[0::2]
        self.assertEqual(backoff_sleeps, [60.0, 90.0, 120.0, 180.0, 240.0, 300.0, 300.0, 300.0])
        output = logs.getvalue()
        self.assertIn("classification=runner_unacquired", output)
        self.assertIn("attempt 1/8", output)
        self.assertIn("attempt 8/8", output)
        self.assertIn("backoff=60.0s", output)
        self.assertIn("backoff=300.0s", output)

        # A 9th runner_unacquired failure (exhausting 8/8 budget) must abort.
        with self.assertRaisesRegex(nightly.NightlyError, r"failed again after 8/8 runner_unacquired"):
            release.rerun_once({"id": 500, "run_attempt": 9, "conclusion": "failure"}, workflow="ci-macos.yml")

    def test_jittered_backoff_stays_within_fifteen_percent_bounds(self):
        self.assertEqual(nightly.jittered_backoff(60, jitter=lambda lo, _hi: lo), 51.0)
        self.assertEqual(nightly.jittered_backoff(60, jitter=lambda _lo, hi: hi), 69.0)
        self.assertEqual(nightly.jittered_backoff(300, jitter=lambda lo, _hi: lo), 255.0)
        self.assertEqual(nightly.jittered_backoff(300, jitter=lambda _lo, hi: hi), 345.0)
        for _ in range(50):
            sample = nightly.jittered_backoff(120)
            self.assertGreaterEqual(sample, 102.0)
            self.assertLessEqual(sample, 138.0)

    def test_mixed_failure_is_classified_as_code_failure_and_capped_at_one_rerun(self):
        mixed_jobs = [
            {"jobs": [
                {"id": 20, "name": "macos-gui (macos-15)", "runner_name": None, "conclusion": "cancelled",
                 "steps": []},
                {"id": 21, "name": "macos-non-gui (macos-15)", "runner_name": "GitHub Actions 9",
                 "conclusion": "failure",
                 "steps": [{"name": "nextest", "conclusion": "failure"}]},
                {"id": 22, "name": "ci-macos", "runner_name": "ubuntu-1", "conclusion": "failure",
                 "steps": [{"name": "결과 집계", "conclusion": "failure"}]},
            ]}
        ]
        # Even if GitHub attached a queue capacity-constraints warning to job 21, real step failure MUST win!
        def fake_gh(endpoint, paginate=False):
            if "/jobs?" in endpoint:
                return mixed_jobs
            if "/annotations" in endpoint:
                return [{"message": "Due to capacity constraints, jobs targeting macOS arm64 runners may experience longer queue times."}]
            raise AssertionError(endpoint)

        classified = nightly.classify_run_failure("o/r", {"id": 600, "run_attempt": 1}, read=fake_gh)
        self.assertEqual(classified["kind"], "code_failure")
        self.assertEqual(classified["code_failure_jobs"], ["macos-non-gui (macos-15)"])
        self.assertEqual(classified["unacquired_jobs"], ["macos-gui (macos-15)"])

        sleeps = []
        release = nightly.Release(self.config, self.root / "state", sleep=sleeps.append, gh_read=fake_gh)
        release.run = self.fake_run
        outcomes = [
            nightly.FailedRun({"id": 600, "run_attempt": 1, "conclusion": "failure"}),
            nightly.FailedRun({"id": 600, "run_attempt": 2, "conclusion": "failure"}),
        ]
        logs = io.StringIO()
        with patch.object(nightly, "Evidence") as evidence, contextlib.redirect_stdout(logs):
            evidence.return_value.proof.side_effect = outcomes
            with self.assertRaisesRegex(nightly.NightlyError, r"failed again after 1/1 code_failure"):
                release.wait_ci(SHA, "release/nightly", {"ci-macos.yml"})
        reruns = [call for call in self.calls if call[:3] == ("gh", "run", "rerun")]
        self.assertEqual(len(reruns), 1)
        # Only one 30s poll sleep, zero backoff sleep before code_failure rerun.
        self.assertEqual(sleeps, [30])
        self.assertIn("classification=code_failure", logs.getvalue())
        self.assertIn("attempt 1/1", logs.getvalue())

    def test_classifier_annotation_fallback_and_aggregator_only_failure_guard(self):
        # Annotation indicates unacquired even when runner_name is populated and steps is empty.
        def ann_gh(endpoint, paginate=False):
            if "/jobs?" in endpoint:
                return [{"jobs": [
                    {"id": 31, "name": "macos-release (macos-15)", "runner_name": "hosted-1",
                     "conclusion": "cancelled", "steps": []},
                ]}]
            if "/check-runs/31/annotations" in endpoint:
                return [{"message": "The job was not acquired by Runner of type hosted even after multiple attempts"}]
            return []
        self.assertEqual(
            nightly.classify_run_failure("o/r", {"id": 700, "run_attempt": 1}, read=ann_gh)["kind"],
            "runner_unacquired",
        )

        # Aggregator failed with zero unacquired sibling jobs -> MUST be code_failure.
        agg_only = [{"jobs": [
            {"id": 40, "name": "macos-release (macos-15)", "runner_name": "m1", "conclusion": "success",
             "steps": [{"name": "nextest", "conclusion": "success"}]},
            {"id": 41, "name": "ci-macos", "runner_name": "u1", "conclusion": "failure",
             "steps": [{"name": "결과 집계", "conclusion": "failure"}]},
        ]}]
        agg_res = nightly.classify_run_failure("o/r", {"id": 701, "run_attempt": 1},
                                               read=lambda _ep, paginate=False: agg_only)
        self.assertEqual(agg_res["kind"], "code_failure")
        self.assertEqual(agg_res["code_failure_jobs"], ["ci-macos"])

    def test_separate_budgets_allow_runner_unacquired_after_code_failure(self):
        # Exact v0.5.25 regression: attempt 1 fails flaky test (code_failure), attempt 2 hits runner_unacquired, attempt 3 passes.
        def jobs_by_attempt(endpoint, paginate=False):
            if "/attempts/1/jobs" in endpoint:
                return [{"jobs": [{"id": 1, "name": "macos-release (macos-15)", "runner_name": "m1",
                                   "conclusion": "failure", "steps": [{"name": "FLAKY", "conclusion": "failure"}]}]}]
            if "/attempts/2/jobs" in endpoint:
                return [{"jobs": [{"id": 2, "name": "macos-release (macos-15)", "runner_name": None,
                                   "conclusion": "cancelled", "steps": []},
                                  {"id": 3, "name": "ci-macos", "runner_name": "u1",
                                   "conclusion": "failure", "steps": [{"name": "결과 집계", "conclusion": "failure"}]}]}]
            return []

        sleeps = []
        release = nightly.Release(self.config, self.root / "state",
                                  sleep=sleeps.append, jitter=lambda _lo, _hi: 1.0, gh_read=jobs_by_attempt)
        release.run = self.fake_run
        outcomes = [
            nightly.FailedRun({"id": 800, "run_attempt": 1, "conclusion": "failure"}),
            nightly.FailedRun({"id": 800, "run_attempt": 2, "conclusion": "failure"}),
            {"run_id": 800, "attempt": 3},
        ]
        with patch.object(nightly, "Evidence") as evidence:
            evidence.return_value.proof.side_effect = outcomes
            res = release.wait_ci(SHA, "release/nightly", {"ci-macos.yml"})
        self.assertEqual(res, {"ci-macos.yml": {"run_id": 800, "attempt": 3}})
        # Attempt 1: 0s backoff + 30s poll; Attempt 2: 60s backoff + 30s poll.
        self.assertEqual(sleeps, [30, 60.0, 30])
        self.assertEqual(release.reruns[800], {"last_attempt": 2, "runner_unacquired": 1, "code_failure": 1})

    def test_wait_ci_and_settle_checks_survive_five_transient_evidence_errors_and_fail_on_sixth(self):
        self.assertEqual(nightly.WAIT_CI_DEADLINE, 14400)
        self.assertEqual(nightly.SETTLE_CHECKS_DEADLINE, 7200)

        # wait_ci: survives 5 consecutive EvidenceErrors, resets on Pending, survives 5 more, then passes.
        sleeps = []
        release = nightly.Release(self.config, self.root / "state", sleep=sleeps.append)
        outcomes = (
            [nightly.EvidenceError("502 Bad Gateway")] * 5
            + [nightly.Pending("still running")]
            + [nightly.EvidenceError("timeout")] * 5
            + [{"run_id": 1, "attempt": 1}]
        )
        with patch.object(nightly, "Evidence") as evidence:
            evidence.return_value.proof.side_effect = outcomes
            self.assertEqual(release.wait_ci(SHA, "release/nightly", {"ci-macos.yml"}),
                             {"ci-macos.yml": {"run_id": 1, "attempt": 1}})
        self.assertEqual(sleeps, [5, 10, 20, 30, 60, 30, 5, 10, 20, 30, 60])

        # wait_ci: fails on 6th consecutive EvidenceError.
        sleeps.clear()
        with patch.object(nightly, "Evidence") as evidence:
            evidence.return_value.proof.side_effect = [nightly.EvidenceError("503 down")] * 6
            with self.assertRaisesRegex(nightly.EvidenceError, "503 down"):
                release.wait_ci(SHA, "release/nightly", {"ci-macos.yml"})
        self.assertEqual(sleeps, [5, 10, 20, 30, 60])

        # settle_checks: survives 5 consecutive EvidenceErrors and succeeds.
        sleeps.clear()
        seq = iter([nightly.EvidenceError("502")] * 5 + [[{"workflow_runs": [{"id": 1, "status": "completed", "conclusion": "success"}]}]])
        def settle_gh(_ep, paginate=False):
            item = next(seq)
            if isinstance(item, BaseException):
                raise item
            return item
        release = nightly.Release(self.config, self.root / "state", sleep=sleeps.append, gh_read=settle_gh)
        release.settle_checks(SHA)
        self.assertEqual(sleeps, [5, 10, 20, 30, 60])

        # settle_checks: fails on 6th consecutive EvidenceError.
        sleeps.clear()
        def always_fail(_ep, paginate=False):
            raise nightly.EvidenceError("api down")
        release = nightly.Release(self.config, self.root / "state", sleep=sleeps.append, gh_read=always_fail)
        with self.assertRaisesRegex(nightly.EvidenceError, "api down"):
            release.settle_checks(SHA)
        self.assertEqual(sleeps, [5, 10, 20, 30, 60])

    def test_main_checks_run_lock_before_publish_lock_for_clean_skip(self):
        config = self.root / "config.json"
        config.write_text("{}")
        publish_lock = self.root / "publish.lock"
        run_lock = self.root / "run.lock"

        # Case 1: Both run.lock AND PUBLISH_LOCK are held (00:00 KST overlap with active manual release) -> exit 0 skip!
        with run_lock.open("a") as rl, publish_lock.open("a") as pl:
            fcntl.flock(rl, fcntl.LOCK_EX | fcntl.LOCK_NB)
            fcntl.flock(pl, fcntl.LOCK_EX | fcntl.LOCK_NB)
            stdout = io.StringIO()
            with patch.object(nightly, "PUBLISH_LOCK", publish_lock), \
                    patch.object(nightly, "run_release") as runner, \
                    patch.object(sys, "argv", ["nightly.py", "run", "--config", str(config)]), \
                    contextlib.redirect_stdout(stdout):
                nightly.main()
            runner.assert_not_called()
            self.assertIn("Another nightly release is running; skipped.", stdout.getvalue())

        # Case 2: Only PUBLISH_LOCK is held (external manual publish-github.sh) -> still raises NightlyError!
        with publish_lock.open("a") as pl:
            fcntl.flock(pl, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with patch.object(nightly, "PUBLISH_LOCK", publish_lock), \
                    patch.object(nightly, "run_release") as runner, \
                    patch.object(sys, "argv", ["nightly.py", "run", "--config", str(config)]):
                with self.assertRaisesRegex(nightly.NightlyError, "another publisher holds the shared release lock"):
                    nightly.main()
            runner.assert_not_called()

        # Case 3: Neither lock is held -> main() hands off to real run_release without self-blocking on run.lock!
        published = []

        class StubRelease:
            def __init__(self, _cfg, _state_dir):
                self.state = {"status": "running"}

            def update(self, **values):
                self.state.update(values)

            def publish(self):
                published.append(True)
                self.update(status="skipped", reason="no changes")

        with patch.object(nightly, "PUBLISH_LOCK", publish_lock), \
                patch.object(nightly, "LOGS", self.root / "logs"), \
                patch.object(nightly, "Release", StubRelease), \
                patch.object(sys, "argv", ["nightly.py", "run", "--config", str(config)]):
            nightly.main()
        self.assertEqual(published, [True])
        self.assertEqual(nightly._HELD_RUN_LOCKS, set())

    def test_idempotent_read_retries_transient_errors_and_download_artifact_retries_cleanly(self):
        # 1. nightly.run_idempotent_read retries 3x with [2, 4]s backoff.
        attempts = {"n": 0}
        sleeps = []
        def flaky_read():
            attempts["n"] += 1
            if attempts["n"] < 3:
                raise nightly.NightlyError("transient network error")
            return "ok"
        self.assertEqual(nightly.run_idempotent_read(flaky_read, sleep=sleeps.append, label="git fetch"), "ok")
        self.assertEqual(attempts["n"], 3)
        self.assertEqual(sleeps, [2, 4])

        # Fails after 3 attempts.
        sleeps.clear()
        with self.assertRaises(nightly.NightlyError):
            nightly.run_idempotent_read(
                lambda: (_ for _ in ()).throw(nightly.NightlyError("still broken")),
                sleep=sleeps.append,
                label="gh api",
            )
        self.assertEqual(sleeps, [2, 4])

        # 2. nightly_assets.download_artifact retries transient read & download errors (truncating partial bytes).
        buffer = io.BytesIO()
        with zipfile.ZipFile(buffer, "w") as archive:
            archive.writestr("source-commit-windows.txt", SHA)
        raw = buffer.getvalue()
        artifact = {"id": 99, "name": "windows-attempt-1", "expired": False,
                    "digest": "sha256:" + hashlib.sha256(raw).hexdigest(),
                    "workflow_run": {"id": 321, "head_sha": SHA}}
        read_calls = {"n": 0}
        def flaky_list(*_args, **_kwargs):
            read_calls["n"] += 1
            if read_calls["n"] == 1:
                raise nightly.EvidenceError("502 on artifact list")
            return [{"artifacts": [artifact]}]
        fetch_calls = {"n": 0}
        def flaky_fetch(_artifact_id, stream):
            fetch_calls["n"] += 1
            if fetch_calls["n"] < 3:
                stream.write(b"partial corrupt bytes")
                raise subprocess.CalledProcessError(1, ["gh", "api"])
            stream.write(raw)
        asset_sleeps = []
        proof = download_artifact(
            "o/r", 321, 1, artifact["name"], self.root / "downloaded", SHA,
            read=flaky_list, fetch=flaky_fetch, sleep=asset_sleeps.append,
        )
        self.assertEqual(proof["id"], 99)
        self.assertEqual(read_calls["n"], 2)
        self.assertEqual(fetch_calls["n"], 3)
        self.assertEqual(asset_sleeps, [2, 2, 4])
        self.assertEqual((self.root / "downloaded/source-commit-windows.txt").read_text(), SHA)


if __name__ == "__main__":
    unittest.main()
