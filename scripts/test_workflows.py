#!/usr/bin/env python3
"""GitHub workflow supply-chain and trigger contracts that actionlint does not check."""

import io
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import textwrap
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parent.parent
WORKFLOWS = sorted((ROOT / ".github/workflows").glob("*.yml"))
sys.path.insert(0, str(ROOT / "packaging"))
import ci_evidence  # noqa: E402
import ci_shards  # noqa: E402


class WorkflowTests(unittest.TestCase):
    def test_external_actions_are_pinned_to_a_commit_sha(self):
        # .github/dependabot.yml policy: tags can be moved, commit SHAs cannot.
        self.assertTrue(WORKFLOWS)
        for workflow in WORKFLOWS:
            for number, line in enumerate(workflow.read_text().splitlines(), 1):
                match = re.match(r"\s*(?:-\s*)?uses:\s*(\S+)", line)
                if not match or match[1].startswith("./"):
                    continue
                with self.subTest(workflow=workflow.name, line=number):
                    self.assertRegex(match[1], r"^[\w.-]+/[\w./-]+@[0-9a-f]{40}$")

    def test_local_ci_and_nightly_build_tests_with_the_same_profile(self):
        # Test profile optimization is defined centrally in root Cargo.toml ([profile.test] and
        # [profile.test.package."*"]) so local check.sh, CI, and nightly do not override it with env vars.
        cargo = (ROOT / "Cargo.toml").read_text()
        ci = (ROOT / ".github/workflows/ci-macos.yml").read_text()
        check = (ROOT / "scripts/check.sh").read_text()
        nightly = (ROOT / "packaging/nightly.py").read_text()
        self.assertRegex(cargo, r'(?ms)^\[profile\.test\]\n(?:[^\[]*\n)*?debug\s*=\s*"line-tables-only"')
        self.assertRegex(cargo, r'(?ms)^\[profile\.test\.package\."\*"]\n(?:[^\[]*\n)*?opt-level\s*=\s*2\b')
        for key in ("CARGO_PROFILE_TEST_OPT_LEVEL", "CARGO_PROFILE_TEST_DEBUG"):
            with self.subTest(key=key):
                self.assertNotRegex(ci, r"\b" + key + r":")
                self.assertNotRegex(check, r"(?m)^export .*\b" + key + r"=")
                self.assertNotIn(key + "=", nightly)

    def test_ci_cache_scope_reuse_sharding_and_release_audit_contracts(self):
        ci_shards.verify(ROOT)
        macos = (ROOT / ".github/workflows/ci-macos.yml").read_text()
        windows = (ROOT / ".github/workflows/ci-windows.yml").read_text()
        release = (ROOT / ".github/workflows/release.yml").read_text()

        # ci-macos: 1-VM consolidated release/main/dispatch job (`macos-release`), 2-VM PR jobs
        # (`macos-gui`, `macos-non-gui`), Cargo.lock/vendor-gated `dev-smoke`, `continue-on-error: true`
        # on every artifact upload, and warn-only FLAKY on release/** and main pushes only.
        self.assertIn("branches: [dev, main, 'release/**']", macos)
        self.assertIn("smoke & cache warm (macos-15)", macos)
        self.assertIn("name: reuse-macos-ci", macos)
        self.assertIn("ci_evidence.py reuse --workflow ci-macos.yml", macos)

        changes_job = macos.split("\n  changes:\n", 1)[1].split("\n  dev-smoke:\n", 1)[0]
        dev_smoke_job = macos.split("\n  dev-smoke:\n", 1)[1].split("\n  macos-release:\n", 1)[0]
        release_job = macos.split("\n  macos-release:\n", 1)[1].split("\n  macos-gui:\n", 1)[0]
        gui_job = macos.split("\n  macos-gui:\n", 1)[1].split("\n  macos-non-gui:\n", 1)[0]
        non_gui_job = macos.split("\n  macos-non-gui:\n", 1)[1].split("\n  prune-caches:\n", 1)[0]
        prune_job = macos.split("\n  prune-caches:\n", 1)[1].split("\n  ci-macos:\n", 1)[0]

        self.assertIn("deps: ${{ steps.diff.outputs.deps }}", changes_job)
        self.assertIn("deps_re='^(Cargo\\.lock$|vendor/)'", changes_job)
        self.assertRegex(dev_smoke_job, r"(?m)^    if:.*needs\.changes\.outputs\.deps == 'true'")
        self.assertRegex(dev_smoke_job, r"(?m)^    if:.*needs\.reuse\.outputs\.reuse != 'true'")

        # Consolidated 1-VM release/main/dispatch job covers packaging + clippy + all 3 shards + cold-boot.
        self.assertIn("name: macos-release (macos-15)", release_job)
        self.assertIn("timeout-minutes: 90", release_job)
        self.assertRegex(release_job, r"(?m)^    if:.*github\.event_name != 'pull_request'")
        self.assertRegex(release_job, r"(?m)^    if:.*needs\.reuse\.outputs\.reuse != 'true'")
        self.assertIn("python3 packaging/macos/test_pipeline.py", release_job)
        self.assertIn("python3 packaging/homebrew/test_release.py", release_job)
        self.assertIn("python3 packaging/ci_shards.py verify", release_job)
        self.assertIn("cargo clippy --workspace --all-targets --locked -- -D warnings", release_job)
        for shard in ci_shards.SHARDS:
            self.assertIn(
                f"python3 packaging/ci_shards.py run {shard} --timings --junit-out target/nextest/ci/shards/junit-{shard}.xml",
                release_job,
            )
        self.assertIn("python3 scripts/cold-boot-smoke.py --bin-dir target/debug", release_job)
        self.assertIn("startsWith(github.ref, 'refs/heads/release/') || github.ref == 'refs/heads/main'", release_job)
        self.assertIn("python3 packaging/ci_evidence.py flaky --junit target/nextest/ci/shards --warn-only", release_job)
        self.assertIn("python3 packaging/ci_evidence.py flaky --junit target/nextest/ci/shards\n", release_job)

        # 2-VM PR jobs split GUI (packaging + clippy + gui) and non-GUI (daemon + core + smoke + PWA), both strict FLAKY.
        self.assertIn("name: macos-gui (macos-15)", gui_job)
        self.assertRegex(gui_job, r"(?m)^    if:.*github\.event_name == 'pull_request'")
        self.assertIn("python3 packaging/macos/test_pipeline.py", gui_job)
        self.assertIn("python3 packaging/homebrew/test_release.py", gui_job)
        self.assertIn("cargo clippy --workspace --all-targets --locked -- -D warnings", gui_job)
        self.assertIn("python3 packaging/ci_shards.py run gui --timings --junit-out target/nextest/ci/shards/junit-gui.xml", gui_job)
        self.assertIn("python3 packaging/ci_evidence.py flaky --junit target/nextest/ci/shards", gui_job)
        self.assertNotIn("--warn-only", gui_job)
        self.assertIn("save-if: 'false'", gui_job)

        self.assertIn("name: macos-non-gui (macos-15)", non_gui_job)
        self.assertRegex(non_gui_job, r"(?m)^    if:.*github\.event_name == 'pull_request'")
        self.assertIn("python3 packaging/ci_shards.py run daemon --timings --junit-out target/nextest/ci/shards/junit-daemon.xml", non_gui_job)
        self.assertIn("python3 packaging/ci_shards.py run core --timings --junit-out target/nextest/ci/shards/junit-core.xml", non_gui_job)
        self.assertIn("python3 scripts/cold-boot-smoke.py --bin-dir target/debug", non_gui_job)
        self.assertIn("release_check.mobile_browser_gate", non_gui_job)
        self.assertIn("python3 packaging/ci_evidence.py flaky --junit target/nextest/ci/shards", non_gui_job)
        self.assertNotIn("--warn-only", non_gui_job)
        self.assertIn("save-if: 'false'", non_gui_job)

        # Every upload-artifact step in ci-macos.yml must set continue-on-error: true.
        upload_blocks = re.findall(r"(?m)^      - name: Preserve test and build evidence\n(?:        [^\n]*\n)+", macos)
        self.assertEqual(len(upload_blocks), 3)
        for block in upload_blocks:
            self.assertIn("continue-on-error: true", block)
            self.assertIn("actions/upload-artifact@", block)
        self.assertEqual(len(re.findall(r"uses:\s*actions/upload-artifact@", macos)), len(upload_blocks))

        self.assertIn("needs: [macos-release, dev-smoke]", prune_job)
        self.assertIn("python3 packaging/ci_cache_prune.py", prune_job)
        self.assertEqual(
            ci_evidence.CHECKS["ci-macos.yml"],
            {"changes", "ci-macos", "macos-release (macos-15)"},
        )

        # ci-windows: vendor staging + 3 shards, single test cache writer (`gui`), fast dev release profile.
        self.assertIn("branches: [dev, main, 'release/**']", windows)
        self.assertIn("name: reuse-windows-ci", windows)
        self.assertIn("ci_evidence.py reuse --workflow ci-windows.yml", windows)
        self.assertIn("name: nextest (MSVC, ${{ matrix.shard }})", windows)
        self.assertIn("shard: [gui, daemon, core]", windows)
        self.assertIn("python packaging/ci_shards.py run ${{ matrix.shard }}", windows)
        self.assertIn("matrix.shard == 'gui'", windows)
        self.assertEqual(len(re.findall(r"uses:\s*Swatinem/rust-cache@[0-9a-f]{40}", windows)), 3)
        self.assertEqual(len(re.findall(r"packaging/vendor_cache\.py stage", windows)), 3)
        self.assertIn("CARGO_PROFILE_RELEASE_LTO=off", windows)
        self.assertIn("CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16", windows)
        self.assertIn("python3 packaging/ci_cache_prune.py", windows)
        for shard in ci_shards.SHARDS:
            self.assertIn(f"nextest (MSVC, {shard})", ci_evidence.CHECKS["ci-windows.yml"])

        # release.yml: build-windows keeps canonical Cargo.toml profile, audit-windows runs in parallel
        # with cached +crt-static fast profile, publish-windows & ci_evidence require both.
        build_job = release.split("\n  build-windows:\n", 1)[1].split("\n  audit-windows:\n", 1)[0]
        audit_job = release.split("\n  audit-windows:\n", 1)[1].split("\n  prune-caches:\n", 1)[0]
        publish_job = release.split("\n  publish-windows:\n", 1)[1]
        self.assertNotIn("CARGO_PROFILE_RELEASE_LTO", build_job)
        self.assertNotIn("CARGO_PROFILE_RELEASE_CODEGEN_UNITS", build_job)
        self.assertIn("packaging/vendor_cache.py stage", build_job)
        self.assertIn("CARGO_PROFILE_RELEASE_OPT_LEVEL: '0'", audit_job)
        self.assertIn("CARGO_PROFILE_RELEASE_LTO: 'off'", audit_job)
        self.assertIn("CARGO_PROFILE_RELEASE_CODEGEN_UNITS: '16'", audit_job)
        self.assertIn("RUSTFLAGS: -C target-feature=+crt-static", audit_job)
        self.assertIn("Swatinem/rust-cache@", audit_job)
        self.assertIn("needs: [release, build-windows, audit-windows]", publish_job)
        self.assertIn("needs.build-windows.result == 'success' && needs.audit-windows.result == 'success'", publish_job)
        self.assertEqual(ci_evidence.CHECKS["release.yml"], {"build-windows", "audit-windows"})

    def test_changes_script_gates_dev_smoke_to_cargo_lock_and_vendor_only(self):
        macos = (ROOT / ".github/workflows/ci-macos.yml").read_text()
        changes_job = macos.split("\n  changes:\n", 1)[1].split("\n  dev-smoke:\n", 1)[0]
        script = textwrap.dedent(changes_job.split("        run: |\n", 1)[1])

        with tempfile.TemporaryDirectory() as temporary:
            repo = Path(temporary)
            git_env = {**os.environ, "GIT_CONFIG_GLOBAL": os.devnull}
            def git(*args):
                return subprocess.check_output(["git", *args], cwd=repo, env=git_env, text=True).strip()

            git("init", "-q", "-b", "dev")
            (repo / "crates/demo").mkdir(parents=True)
            (repo / "vendor/dep").mkdir(parents=True)
            (repo / "docs").mkdir(parents=True)
            (repo / "Cargo.lock").write_text("v1\n")
            (repo / "crates/demo/lib.rs").write_text("pub fn a() {}\n")
            (repo / "vendor/dep/lib.rs").write_text("pub fn v() {}\n")
            (repo / "docs/notes.md").write_text("notes\n")
            git("add", "-A")
            git("-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-q", "-m", "base")

            cases = (
                ("docs/notes.md", "notes2\n", {"rust": "false", "deps": "false"}),
                ("crates/demo/lib.rs", "pub fn b() {}\n", {"rust": "true", "deps": "false"}),
                ("Cargo.lock", "v2\n", {"rust": "true", "deps": "true"}),
                ("vendor/dep/lib.rs", "pub fn v2() {}\n", {"rust": "true", "deps": "true"}),
            )
            for rel, content, expected in cases:
                with self.subTest(changed=rel):
                    before = git("rev-parse", "HEAD")
                    (repo / rel).write_text(content)
                    git("add", rel)
                    git("-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-q", "-m", f"touch {rel}")
                    out_file = repo / "github_output.txt"
                    out_file.unlink(missing_ok=True)
                    env = {**git_env, "EVENT": "push", "BEFORE": before, "GITHUB_OUTPUT": str(out_file)}
                    # Replace `git fetch` with local-only check by running as pull_request? Instead point origin to self.
                    if "origin" not in git("remote"):
                        git("remote", "add", "origin", str(repo))
                    result = subprocess.run(["bash", "-c", script], cwd=repo, env=env, capture_output=True, text=True, timeout=10)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    parsed = dict(line.split("=", 1) for line in out_file.read_text().splitlines() if "=" in line)
                    self.assertEqual(parsed, expected)

    def test_ci_shards_junit_out_preserves_shard_xml_on_pass_and_fail(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            junit_src = root / "target/nextest/ci/junit.xml"
            junit_src.parent.mkdir(parents=True)
            junit_src.write_text("<stale/>")
            dest = root / "target/nextest/ci/shards/junit-core.xml"

            def fake_run(cmd, cwd):
                junit_src.write_text("<fresh-pass/>")
                return subprocess.CompletedProcess(cmd, 0)

            with patch.object(ci_shards, "verify", return_value=set()), \
                    patch.object(ci_shards, "build_commands", return_value=[["cargo", "nextest", "run"]]), \
                    patch.object(ci_shards.subprocess, "run", side_effect=fake_run), \
                    patch("sys.stdout", new_callable=io.StringIO):
                code = ci_shards.run_shard("core", root=root, junit_out=dest)
            self.assertEqual(code, 0)
            self.assertEqual(dest.read_text(), "<fresh-pass/>")

            # Stale junit.xml is removed before prebuild; if prebuild fails before nextest runs, no stale copy is saved.
            dest.unlink()
            junit_src.write_text("<stale-from-earlier-shard/>")
            with patch.object(ci_shards, "verify", return_value=set()), \
                    patch.object(ci_shards, "build_commands", return_value=[["cargo", "build"], ["cargo", "nextest", "run"]]), \
                    patch.object(ci_shards.subprocess, "run", return_value=subprocess.CompletedProcess(["cargo", "build"], 101)), \
                    patch("sys.stdout", new_callable=io.StringIO):
                code = ci_shards.run_shard("gui", root=root, junit_out=dest)
            self.assertEqual(code, 101)
            self.assertFalse(dest.exists())

            # When nextest fails after writing junit.xml, the fresh XML is still copied for FLAKY/artifact reporting.
            def fake_fail(cmd, cwd):
                junit_src.write_text("<fresh-fail/>")
                return subprocess.CompletedProcess(cmd, 100)

            with patch.object(ci_shards, "verify", return_value=set()), \
                    patch.object(ci_shards, "build_commands", return_value=[["cargo", "nextest", "run"]]), \
                    patch.object(ci_shards.subprocess, "run", side_effect=fake_fail), \
                    patch("sys.stdout", new_callable=io.StringIO):
                code = ci_shards.run_shard("core", root=root, junit_out=dest)
            self.assertEqual(code, 100)
            self.assertEqual(dest.read_text(), "<fresh-fail/>")


if __name__ == "__main__":
    unittest.main()
