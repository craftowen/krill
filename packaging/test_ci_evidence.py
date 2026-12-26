#!/usr/bin/env python3
"""CI 캐시와 구분되는 필수 검사 증거·동일 SHA 재사용의 신뢰 경계 회귀."""

import copy
import io
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import textwrap
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
from ci_evidence import CANDIDATE_BRANCH, CHECKS, Evidence, EvidenceError, Pending, main, report_flaky

SHA = "a" * 40
NOW = datetime(2026, 10, 21, 12, tzinfo=timezone.utc)
REPO = "owner/project"


class Fixture:
    def __init__(self, filename="ci-macos.yml", branch=CANDIDATE_BRANCH, identifier=100):
        self.filename = filename
        self.meta = {"id": 10, "path": f".github/workflows/{filename}"}
        self.run = {"id": identifier, "workflow_id": 10, "run_attempt": 2,
                    "path": self.meta["path"], "head_sha": SHA, "head_branch": branch,
                    "repository": {"full_name": REPO}, "head_repository": {"full_name": REPO},
                    "event": "workflow_dispatch" if filename == "release.yml" else "push",
                    "updated_at": NOW.isoformat(), "status": "completed", "conclusion": "success"}
        self.runs = [self.run]
        self.jobs = [{"name": name, "run_id": identifier, "run_attempt": 2, "head_sha": SHA,
                      "status": "completed", "conclusion": "success"} for name in CHECKS[filename]]
        if filename == "release.yml":
            self.jobs += [{"name": name, "run_id": identifier, "run_attempt": 2, "head_sha": SHA,
                           "status": "completed", "conclusion": "skipped"}
                          for name in ("release", "publish-windows")]
        self.calls = []

    def read(self, endpoint, paginate=False):
        self.calls.append(endpoint)
        if endpoint.endswith(f"/workflows/{self.filename}"):
            return copy.deepcopy(self.meta)
        if "/workflows/10/runs?" in endpoint:
            return [{"workflow_runs": copy.deepcopy(self.runs)}]
        if f"/runs/{self.run['id']}/attempts/{self.run['run_attempt']}/jobs?" in endpoint:
            return [{"jobs": copy.deepcopy(self.jobs)}]
        raise AssertionError(f"unexpected API request: {endpoint}")

    def evidence(self):
        return Evidence(REPO, read=self.read, now=NOW)


class ProofTests(unittest.TestCase):
    def test_full_positive_proof_is_bound_to_exact_sha_workflow_scope_and_attempt(self):
        for filename in CHECKS:
            fixture = Fixture(filename)
            proof = fixture.evidence().proof(filename, SHA, CANDIDATE_BRANCH)
            self.assertEqual(proof["mode"], "full")
            self.assertEqual((proof["run_id"], proof["attempt"]), (100, 2))
            self.assertEqual(set(proof["jobs"]), CHECKS[filename])
            self.assertTrue(any("/attempts/2/jobs" in call for call in fixture.calls))

    def test_failed_only_rerun_with_copied_prior_success_jobs_passes_single_attempt_proof(self):
        # GitHub Actions `gh run rerun --failed` includes previously succeeded jobs in /attempts/2/jobs
        # with run_attempt=2 and their original started_at/completed_at timestamps preserved.
        for filename, rerun_job in (
            ("ci-macos.yml", "macos-release (macos-15)"),
            ("ci-windows.yml", "nextest (MSVC, core)"),
        ):
            with self.subTest(filename=filename, rerun_job=rerun_job):
                fixture = Fixture(filename)
                prior_started = (NOW - timedelta(minutes=30)).isoformat()
                prior_completed = (NOW - timedelta(minutes=18)).isoformat()
                rerun_started = (NOW - timedelta(minutes=12)).isoformat()
                rerun_completed = NOW.isoformat()
                for job in fixture.jobs:
                    if job["name"] == rerun_job:
                        job.update(started_at=rerun_started, completed_at=rerun_completed)
                    else:
                        job.update(started_at=prior_started, completed_at=prior_completed)
                proof = fixture.evidence().proof(filename, SHA, CANDIDATE_BRANCH)
                self.assertEqual(proof["mode"], "full")
                self.assertEqual((proof["run_id"], proof["attempt"]), (100, 2))
                self.assertEqual(set(proof["jobs"]), CHECKS[filename])
                self.assertTrue(any("/attempts/2/jobs" in call for call in fixture.calls))

    def test_wrong_repository_path_sha_branch_workflow_and_event_are_rejected(self):
        changes = [("head_sha", "b" * 40), ("head_branch", "fork"), ("path", "untrusted/ci-macos.yml"),
                   ("workflow_id", 11), ("repository", {"full_name": "attacker/fork"}),
                   ("head_repository", {"full_name": "attacker/fork"}), ("event", "pull_request")]
        for field, value in changes:
            with self.subTest(field=field):
                fixture = Fixture()
                fixture.run[field] = value
                with self.assertRaises(EvidenceError):
                    fixture.evidence().proof(fixture.filename, SHA, CANDIDATE_BRANCH)

    def test_latest_pending_failed_cancelled_or_timed_out_attempt_is_not_replaced_by_an_old_success(self):
        for conclusion in (None, "failure", "cancelled", "timed_out", "skipped"):
            with self.subTest(conclusion=conclusion):
                fixture = Fixture()
                older = copy.deepcopy(fixture.run)
                older["id"] = 99
                fixture.runs.insert(0, older)
                fixture.run["conclusion"] = conclusion
                fixture.run["status"] = "in_progress" if conclusion is None else "completed"
                with self.assertRaises(EvidenceError):
                    fixture.evidence().proof(fixture.filename, SHA, CANDIDATE_BRANCH)

    def test_no_runs_is_pending_and_stale_evidence_is_rejected(self):
        fixture = Fixture()
        fixture.runs.clear()
        with self.assertRaises(Pending):
            fixture.evidence().proof(fixture.filename, SHA, CANDIDATE_BRANCH)
        fixture = Fixture()
        fixture.run["updated_at"] = (NOW - timedelta(hours=25)).isoformat()
        with self.assertRaisesRegex(EvidenceError, "24-hour"):
            fixture.evidence().proof(fixture.filename, SHA, CANDIDATE_BRANCH)

    def test_aggregate_success_without_actual_arm_job_is_not_full_validation(self):
        fixture = Fixture()
        fixture.jobs = [job for job in fixture.jobs if job["name"] in ("changes", "ci-macos")]
        with self.assertRaisesRegex(EvidenceError, "required validation jobs"):
            fixture.evidence().proof(fixture.filename, SHA, CANDIDATE_BRANCH)

    def test_macos_release_must_succeed_even_when_other_required_jobs_are_green(self):
        for conclusion in (None, "failure", "cancelled", "skipped", "timed_out", "missing"):
            with self.subTest(conclusion=conclusion):
                fixture = Fixture()
                release_job = next(job for job in fixture.jobs
                                   if job["name"] == "macos-release (macos-15)")
                if conclusion == "missing":
                    fixture.jobs.remove(release_job)
                else:
                    release_job.update(conclusion=conclusion,
                                       status="in_progress" if conclusion is None else "completed")
                with self.assertRaisesRegex(EvidenceError, "required validation jobs"):
                    fixture.evidence().proof(fixture.filename, SHA, CANDIDATE_BRANCH)

    def test_skipped_wrong_attempt_and_duplicate_jobs_are_rejected(self):
        for mutation in ("skipped", "attempt", "duplicate", "sha"):
            with self.subTest(mutation=mutation):
                fixture = Fixture()
                if mutation == "skipped":
                    fixture.jobs[0]["conclusion"] = "skipped"
                elif mutation == "attempt":
                    fixture.jobs[0]["run_attempt"] = 1
                elif mutation == "sha":
                    fixture.jobs[0]["head_sha"] = "b" * 40
                else:
                    fixture.jobs.append(copy.deepcopy(fixture.jobs[0]))
                with self.assertRaises(EvidenceError):
                    fixture.evidence().proof(fixture.filename, SHA, CANDIDATE_BRANCH)

    def test_candidate_cache_or_manual_probe_cannot_replace_a_successful_push_validation(self):
        fixture = Fixture()
        fixture.run["event"] = "workflow_dispatch"
        with self.assertRaisesRegex(EvidenceError, "candidate push"):
            fixture.evidence().reusable(fixture.filename, SHA)

    def test_audit_windows_and_every_ci_shard_must_succeed(self):
        for filename, dropped in (
            ("release.yml", "audit-windows"),
            ("ci-macos.yml", "macos-release (macos-15)"),
            ("ci-windows.yml", "nextest (MSVC, core)"),
        ):
            with self.subTest(filename=filename, dropped=dropped):
                fixture = Fixture(filename)
                fixture.jobs = [job for job in fixture.jobs if job["name"] != dropped]
                with self.assertRaisesRegex(EvidenceError, "required validation jobs"):
                    fixture.evidence().proof(filename, SHA, CANDIDATE_BRANCH)

    def test_native_build_cannot_publish_during_candidate_verification(self):
        fixture = Fixture("release.yml")
        fixture.jobs[-1]["conclusion"] = "success"
        with self.assertRaisesRegex(EvidenceError, "must not publish"):
            fixture.evidence().proof(fixture.filename, SHA, CANDIDATE_BRANCH)

    def test_main_reuse_revalidates_full_candidate_proof_instead_of_trusting_gate_name(self):
        for filename, reuse_job, dropped_job in (
            ("ci-macos.yml", "reuse-macos-ci", "macos-release (macos-15)"),
            ("ci-windows.yml", "reuse-windows-ci", "release app (fxc shaders)"),
        ):
            with self.subTest(filename=filename):
                candidate = Fixture(filename=filename)
                promoted = Fixture(filename=filename, branch="main", identifier=200)
                promoted.jobs = [{"name": reuse_job, "conclusion": "success", "status": "completed",
                                  "head_sha": SHA, "run_id": 200, "run_attempt": 2}]

                def read(endpoint, paginate=False, c=candidate, p=promoted):
                    if "branch=main" in endpoint or "/runs/200/" in endpoint:
                        return p.read(endpoint, paginate)
                    return c.read(endpoint, paginate)

                evidence = Evidence(REPO, read=read, now=NOW)
                proof = evidence.proof(candidate.filename, SHA, "main", allow_reuse=True)
                self.assertEqual(proof["source"]["run_id"], 100)
                candidate.jobs = [job for job in candidate.jobs if job["name"] != dropped_job]
                with self.assertRaises(EvidenceError):
                    evidence.proof(candidate.filename, SHA, "main", allow_reuse=True)


    def test_any_release_branch_push_is_a_reusable_candidate_but_other_branches_are_not(self):
        # Full CI runs on every release/** push; release/vX-topic candidates must not run macOS twice.
        for branch in ("release/v0.2.48", "release/afternoon-20261031"):
            with self.subTest(branch=branch):
                fixture = Fixture(branch=branch)
                self.assertEqual(fixture.evidence().reusable(fixture.filename, SHA)["branch"], branch)
        fixture = Fixture(branch="feat/x")
        with self.assertRaises(Pending):
            fixture.evidence().reusable(fixture.filename, SHA)

class MacosGateTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        # Execute the actual Actions gate with its default fail-fast shell semantics.
        workflow = (Path(__file__).resolve().parents[1] / ".github/workflows/ci-macos.yml").read_text()
        gate = workflow.split("\n  ci-macos:\n", 1)[1]
        cls.script = textwrap.dedent(gate.split("        run: |\n", 1)[1])

    def accepted(self, **overrides):
        env = dict(os.environ, CHANGES="success", PROOF="success", REUSED="false",
                   RUST_CHANGED="true", DEPS_CHANGED="false", DEV_PUSH="false", IS_PR="false",
                   DEV_SMOKE="skipped", MACOS_RELEASE="success",
                   MACOS_GUI="skipped", MACOS_NON_GUI="skipped")
        env.update(overrides)
        result = subprocess.run(["bash", "-e", "-c", self.script],
                                env=env, capture_output=True, text=True, timeout=5)
        return result.returncode == 0

    def test_release_and_main_require_consolidated_macos_release_or_deliberate_skip(self):
        states = ("success", "failure", "cancelled", "skipped")
        for reused, changed in (("false", "true"), ("false", "false"), ("true", "true"), ("true", "false")):
            expected_release = "success" if (reused, changed) == ("false", "true") else "skipped"
            for release_state in states:
                with self.subTest(reused=reused, changed=changed, release_state=release_state):
                    self.assertEqual(
                        self.accepted(REUSED=reused, RUST_CHANGED=changed, MACOS_RELEASE=release_state),
                        release_state == expected_release,
                    )
            # PR or dev-smoke jobs must remain skipped on release/main/dispatch.
            for unexpected_job in ("DEV_SMOKE", "MACOS_GUI", "MACOS_NON_GUI"):
                with self.subTest(reused=reused, changed=changed, unexpected_job=unexpected_job):
                    self.assertFalse(self.accepted(
                        REUSED=reused, RUST_CHANGED=changed,
                        MACOS_RELEASE=expected_release, **{unexpected_job: "success"},
                    ))

    def test_pull_request_requires_two_vm_jobs_or_docs_only_skip(self):
        states = ("success", "failure", "cancelled", "skipped")
        for changed in ("true", "false"):
            expected = "success" if changed == "true" else "skipped"
            for gui in states:
                for non_gui in states:
                    with self.subTest(changed=changed, gui=gui, non_gui=non_gui):
                        self.assertEqual(
                            self.accepted(IS_PR="true", REUSED="false", RUST_CHANGED=changed,
                                          MACOS_RELEASE="skipped", MACOS_GUI=gui, MACOS_NON_GUI=non_gui),
                            gui == non_gui == expected,
                        )
        # Pull requests cannot bypass via reuse or run macos-release/dev-smoke.
        self.assertFalse(self.accepted(IS_PR="true", REUSED="true", RUST_CHANGED="true",
                                       MACOS_RELEASE="skipped", MACOS_GUI="skipped", MACOS_NON_GUI="skipped"))
        self.assertFalse(self.accepted(IS_PR="true", REUSED="false", RUST_CHANGED="true",
                                       MACOS_RELEASE="success", MACOS_GUI="success", MACOS_NON_GUI="success"))
        self.assertFalse(self.accepted(DEV_PUSH="true", IS_PR="true", REUSED="false", RUST_CHANGED="true",
                                       DEPS_CHANGED="true", DEV_SMOKE="success", MACOS_RELEASE="skipped"))

    def test_dev_push_requires_smoke_only_when_deps_changed_and_passes_cleanly_when_skipped(self):
        states = ("success", "failure", "cancelled", "skipped")
        for rust_changed in ("true", "false"):
            for deps_changed in ("true", "false"):
                expected_smoke = "success" if (rust_changed == "true" and deps_changed == "true") else "skipped"
                for smoke in states:
                    with self.subTest(rust=rust_changed, deps=deps_changed, smoke=smoke):
                        self.assertEqual(
                            self.accepted(DEV_PUSH="true", REUSED="false",
                                          RUST_CHANGED=rust_changed, DEPS_CHANGED=deps_changed,
                                          DEV_SMOKE=smoke, MACOS_RELEASE="skipped",
                                          MACOS_GUI="skipped", MACOS_NON_GUI="skipped"),
                            smoke == expected_smoke,
                        )
        # dev_push without reuse cannot run release or PR jobs.
        for bad_job in ("MACOS_RELEASE", "MACOS_GUI", "MACOS_NON_GUI"):
            overrides = dict(DEV_PUSH="true", REUSED="false", RUST_CHANGED="true",
                             DEPS_CHANGED="true", DEV_SMOKE="success", MACOS_RELEASE="skipped")
            overrides[bad_job] = "success"
            self.assertFalse(self.accepted(**overrides))

    def test_dev_push_with_reuse_requires_all_macos_jobs_to_be_skipped(self):
        jobs = ("DEV_SMOKE", "MACOS_RELEASE", "MACOS_GUI", "MACOS_NON_GUI")
        for changed in ("true", "false"):
            for deps in ("true", "false"):
                base = dict(DEV_PUSH="true", REUSED="true", RUST_CHANGED=changed, DEPS_CHANGED=deps,
                            DEV_SMOKE="skipped", MACOS_RELEASE="skipped",
                            MACOS_GUI="skipped", MACOS_NON_GUI="skipped")
                with self.subTest(changed=changed, deps=deps, case="all_skipped"):
                    self.assertTrue(self.accepted(**base))
                for job in jobs:
                    for state in ("success", "failure", "cancelled"):
                        with self.subTest(changed=changed, deps=deps, job=job, state=state):
                            self.assertFalse(self.accepted(**{**base, job: state}))

    def test_failed_prerequisites_cannot_pass_through_a_docs_or_reuse_skip(self):
        for prerequisite in ("CHANGES", "PROOF"):
            for result in ("failure", "cancelled", "skipped", ""):
                for reused in ("false", "true"):
                    with self.subTest(prerequisite=prerequisite, result=result, reused=reused):
                        self.assertFalse(self.accepted(**{prerequisite: result}, REUSED=reused,
                                                       RUST_CHANGED="false", MACOS_RELEASE="skipped"))

    def test_missing_or_unknown_decision_outputs_are_rejected(self):
        for output in ("REUSED", "RUST_CHANGED", "DEPS_CHANGED", "DEV_PUSH", "IS_PR"):
            for value in ("", "unknown"):
                with self.subTest(output=output, value=value):
                    self.assertFalse(self.accepted(**{output: value}, MACOS_RELEASE="skipped"))


class WindowsGateTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        workflow = (Path(__file__).resolve().parents[1] / ".github/workflows/ci-windows.yml").read_text()
        gate = workflow.split("\n  ci-windows:\n", 1)[1]
        cls.script = textwrap.dedent(gate.split("        run: |\n", 1)[1])

    def accepted(self, **overrides):
        env = dict(os.environ, PROOF="success", REUSED="false",
                   CHECK="success", BUILD="success", TEST="success")
        env.update(overrides)
        result = subprocess.run(["bash", "-e", "-c", self.script],
                                env=env, capture_output=True, text=True, timeout=5)
        return result.returncode == 0

    def test_all_windows_jobs_must_succeed_or_all_be_skipped_when_reused(self):
        states = ("success", "failure", "cancelled", "skipped")
        for reused in ("false", "true"):
            expected = "skipped" if reused == "true" else "success"
            for check in states:
                for build in states:
                    for test in states:
                        with self.subTest(reused=reused, check=check, build=build, test=test):
                            self.assertEqual(
                                self.accepted(REUSED=reused, CHECK=check, BUILD=build, TEST=test),
                                check == build == test == expected,
                            )

    def test_failed_proof_or_unknown_reuse_cannot_pass(self):
        for result in ("failure", "cancelled", "skipped", ""):
            self.assertFalse(self.accepted(PROOF=result, REUSED="true", CHECK="skipped", BUILD="skipped", TEST="skipped"))
        for value in ("", "unknown"):
            self.assertFalse(self.accepted(REUSED=value, CHECK="skipped", BUILD="skipped", TEST="skipped"))


class ReuseCommandTests(unittest.TestCase):
    def run_reuse(self, event, reference, **reusable_mock_kwargs):
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary) / "output"
            summary = Path(temporary) / "summary.md"
            env = {
                "GITHUB_EVENT_NAME": event,
                "GITHUB_REF": reference,
                "GITHUB_OUTPUT": str(output),
                "GITHUB_STEP_SUMMARY": str(summary),
            }
            with patch.dict(os.environ, env), \
                    patch("ci_evidence.Evidence.reusable", **reusable_mock_kwargs) as mocked, \
                    patch("sys.stdout", new_callable=io.StringIO) as out, \
                    patch("sys.stderr", new_callable=io.StringIO):
                with patch("sys.argv", ["ci_evidence.py", "reuse", "--repo", REPO, "--sha", SHA, "--workflow", "ci-macos.yml"]):
                    main()
            summary_text = summary.read_text() if summary.exists() else ""
            return output.read_text(), summary_text, out.getvalue(), mocked

    def test_main_and_dev_pushes_reuse_verified_candidate_and_fall_back_on_error(self):
        sample_proof = {"workflow": "ci-macos.yml", "sha": SHA, "branch": CANDIDATE_BRANCH, "run_id": 100, "attempt": 2}
        for reference in ("refs/heads/main", "refs/heads/dev"):
            with self.subTest(reference=reference, outcome="success"):
                output, summary, stdout, mocked = self.run_reuse("push", reference, return_value=sample_proof)
                self.assertEqual(output, "reuse=true\n")
                self.assertIn(f"https://github.com/{REPO}/actions/runs/100", summary)
                self.assertEqual(json.loads(stdout), sample_proof)
                mocked.assert_called_once_with("ci-macos.yml", SHA)
            with self.subTest(reference=reference, outcome="error"):
                output, summary, stdout, mocked = self.run_reuse("push", reference, side_effect=EvidenceError("offline"))
                self.assertEqual(output, "reuse=false\n")
                self.assertEqual(summary, "")
                self.assertIsNone(json.loads(stdout))
                mocked.assert_called_once_with("ci-macos.yml", SHA)

    def test_non_reusable_events_and_branches_never_call_reusable(self):
        sample_proof = {"workflow": "ci-macos.yml", "sha": SHA, "branch": CANDIDATE_BRANCH, "run_id": 100, "attempt": 2}
        cases = (
            ("pull_request", "refs/pull/1/merge"),
            ("push", "refs/heads/feat/x"),
            ("push", "refs/heads/release/nightly"),
            ("workflow_dispatch", "refs/heads/dev"),
        )
        for event, reference in cases:
            with self.subTest(event=event, reference=reference):
                output, summary, stdout, mocked = self.run_reuse(event, reference, return_value=sample_proof)
                self.assertEqual(output, "reuse=false\n")
                self.assertEqual(summary, "")
                self.assertIsNone(json.loads(stdout))
                self.assertEqual(mocked.call_count, 0)


class FlakyTests(unittest.TestCase):
    JUNIT = """<testsuites><testsuite name="krilld">
      <testcase classname="krilld" name="known_flake"><flakyFailure message="x"/></testcase>
      <testcase classname="krill::status" name="new_flake"><flakyFailure message="y"/></testcase>
      <testcase classname="krilld" name="steady"/>
      <testcase classname="krilld" name="real_failure"><failure message="z"/></testcase>
    </testsuite></testsuites>"""

    def run_report(self, known, warn_only=False):
        with tempfile.TemporaryDirectory() as temporary:
            junit, listing, summary = (Path(temporary) / name for name in ("junit.xml", "known.txt", "summary.md"))
            junit.write_text(self.JUNIT)
            listing.write_text(known)
            with patch.dict(os.environ, {"GITHUB_STEP_SUMMARY": str(summary)}), \
                    patch("sys.stdout", new_callable=io.StringIO) as out, \
                    patch("sys.stderr", new_callable=io.StringIO) as err:
                code = report_flaky(junit, listing, warn_only=warn_only)
            return code, out.getvalue(), err.getvalue(), summary.read_text()

    def test_every_flaky_pass_is_reported_and_only_unknown_ones_fail(self):
        code, out, err, summary = self.run_report("# comment\nkrilld known_flake  # issue\n")
        self.assertEqual(code, 1)
        self.assertIn("::warning title=FLAKY::krilld known_flake", out)
        self.assertIn("::error title=FLAKY::krill::status new_flake", out)
        self.assertIn("1 new FLAKY test(s)", err)
        self.assertNotIn("steady", out + summary)
        self.assertNotIn("real_failure", out + summary)
        self.assertIn("FLAKY (passed only on retry): 2, new: 1", summary)
        code, _, _, _ = self.run_report("krilld known_flake\nkrill::status new_flake\n")
        self.assertEqual(code, 0)

    def test_warn_only_mode_emits_warnings_summary_stderr_and_returns_zero(self):
        code, out, err, summary = self.run_report("# comment\nkrilld known_flake  # issue\n", warn_only=True)
        self.assertEqual(code, 0)
        self.assertIn("::warning title=FLAKY::krilld known_flake", out)
        self.assertIn("::warning title=FLAKY::krill::status new_flake", out)
        self.assertNotIn("::error", out)
        self.assertIn("warn-only", err)
        self.assertIn("1 new FLAKY test(s)", err)
        self.assertIn("FLAKY (passed only on retry) (warn-only): 2, new: 1", summary)
        self.assertIn("- **new** `krill::status new_flake`", summary)
        self.assertIn("- `krilld known_flake`", summary)

    def test_cli_flaky_supports_directory_multi_junit_and_warn_only_flag(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            shards = root / "shards"
            shards.mkdir()
            (shards / "junit-gui.xml").write_text(
                '<testsuites><testsuite name="gui">'
                '<testcase classname="krill-app" name="gui_flake"><flakyFailure message="a"/></testcase>'
                "</testsuite></testsuites>"
            )
            (shards / "junit-core.xml").write_text(
                '<testsuites><testsuite name="core">'
                '<testcase classname="krilld" name="core_flake"><flakyFailure message="b"/></testcase>'
                "</testsuite></testsuites>"
            )
            listing = root / "known.txt"
            listing.write_text("krilld core_flake\n")
            summary = root / "summary.md"

            def invoke(*extra_args):
                summary.unlink(missing_ok=True)
                with patch.dict(os.environ, {"GITHUB_STEP_SUMMARY": str(summary)}), \
                        patch("sys.stdout", new_callable=io.StringIO) as out, \
                        patch("sys.stderr", new_callable=io.StringIO) as err, \
                        patch("sys.argv", ["ci_evidence.py", "flaky", "--known", str(listing), *extra_args]):
                    with self.assertRaises(SystemExit) as exited:
                        main()
                return exited.exception.code, out.getvalue(), err.getvalue(), summary.read_text()

            code, out, err, text = invoke("--junit", str(shards))
            self.assertEqual(code, 1)
            self.assertIn("::error title=FLAKY::krill-app gui_flake", out)
            self.assertIn("::warning title=FLAKY::krilld core_flake", out)
            self.assertIn("1 new FLAKY test(s)", err)
            self.assertIn("FLAKY (passed only on retry): 2, new: 1", text)

            code, out, err, text = invoke("--junit", str(shards), "--warn-only")
            self.assertEqual(code, 0)
            self.assertIn("::warning title=FLAKY::krill-app gui_flake", out)
            self.assertNotIn("::error", out)
            self.assertIn("warn-only", err)
            self.assertIn("(warn-only): 2, new: 1", text)

            code, out, _, _ = invoke(
                "--junit", str(shards / "junit-gui.xml"),
                "--junit", str(shards / "junit-core.xml"),
                "--warn-only",
            )
            self.assertEqual(code, 0)
            self.assertIn("::warning title=FLAKY::krill-app gui_flake", out)
            self.assertIn("::warning title=FLAKY::krilld core_flake", out)

            empty = root / "empty"
            empty.mkdir()
            with self.assertRaises(FileNotFoundError):
                report_flaky(empty, listing)

    def test_repository_list_is_parseable(self):
        listing = Path(__file__).resolve().parents[1] / ".config/known-flaky.txt"
        entries = [line.split("#", 1)[0].strip() for line in listing.read_text().splitlines()]
        self.assertTrue(all(len(entry.split(" ")) == 2 for entry in entries if entry))


if __name__ == "__main__":
    unittest.main()
