#!/usr/bin/env python3
"""전체 검사 증거·바이너리 변조·0개 테스트·재개·외장 디스크 제한 회귀."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import unittest
from unittest.mock import patch

import release_check as rc

HEAD = "a" * 40
FP = {"rustc": "test-toolchain", "flags_sha256": "b" * 64}


class ProofTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.key = self.root / "update.key"
        self.key.write_text(os.urandom(32).hex())
        self.directory = self.root / "stage"
        self.directory.mkdir()
        self.bin = self.directory / "bin"
        self.bin.mkdir()
        for name in rc.BINARIES:
            (self.bin / name).write_bytes(name.encode())
        self.receipt = self.directory / "validation.json"
        self.proof = {"schema": rc.SCHEMA, "head": HEAD, "scope": list(rc.SCOPE), "fingerprint": FP,
                      "passed_at": rc.datetime.now(rc.timezone.utc).isoformat(),
                      "binaries": {name: rc.sha256(self.bin / name) for name in rc.BINARIES}}
        self.save()

    def save(self):
        self.proof.pop("signature", None)
        self.receipt.write_text(json.dumps(rc.sign(self.proof, self.key)))

    def verify(self, head=HEAD, fingerprint=FP):
        return rc.verify(self.receipt, head, self.key, allowed_root=self.root, expected_fingerprint=fingerprint)

    def test_signed_receipt_checks_complete_scope_head_toolchain_and_every_frozen_binary(self):
        self.assertEqual(self.verify(), self.bin)
        with self.assertRaisesRegex(ValueError, "SHA, policy"):
            self.verify("c" * 40)
        with self.assertRaisesRegex(ValueError, "compiler flags"):
            self.verify(fingerprint={"different": True})
        (self.bin / "krilld").write_bytes(b"tampered")
        with self.assertRaisesRegex(ValueError, "binary changed"):
            self.verify()

    def test_forged_scope_and_wrong_signing_key_cannot_authorize_publication(self):
        forged = dict(self.proof, scope=["pretend-everything-passed"])
        self.receipt.write_text(json.dumps(forged))
        with self.assertRaisesRegex(ValueError, "signature"):
            self.verify()
        self.save()
        self.key.write_text(os.urandom(32).hex())
        with self.assertRaisesRegex(ValueError, "signature"):
            self.verify()

    def test_expired_receipt_and_symlink_inventory_are_refused(self):
        self.proof["passed_at"] = "2000-01-01T00:00:00+00:00"
        self.save()
        with self.assertRaisesRegex(ValueError, "24-hour"):
            self.verify()
        self.proof["passed_at"] = rc.datetime.now(rc.timezone.utc).isoformat()
        self.save()
        source = self.bin / "krilld"
        source.rename(self.root / "outside")
        source.symlink_to(self.root / "outside")
        with self.assertRaisesRegex(ValueError, "binary changed"):
            self.verify()

    def test_target_never_falls_back_to_internal_storage_or_redirected_root(self):
        with patch.object(rc.os.path, "ismount", return_value=False):
            with self.assertRaisesRegex(ValueError, "not mounted"):
                rc.target_directory(volume=self.root)
        with patch.object(rc.os.path, "ismount", return_value=True):
            self.assertEqual(rc.target_directory(volume=self.root), self.root / "targets/krill-publish")
            with self.assertRaisesRegex(ValueError, "must stay inside"):
                rc.target_directory("/tmp/shared", volume=self.root)
            (self.root / "targets").symlink_to("/tmp")
            with self.assertRaisesRegex(ValueError, "redirect"):
                rc.target_directory(volume=self.root)

    def test_fingerprint_ignores_cargo_target_dir_but_tracks_compiler_target_flags(self):
        with patch.object(rc.subprocess, "check_output", return_value="rustc 1.98.1\n"):
            with patch.dict(os.environ, {"CARGO_TARGET_DIR": "/Volumes/krill-build/targets/a"}, clear=False):
                fp_a = rc.fingerprint()
            with patch.dict(os.environ, {"CARGO_TARGET_DIR": "/Volumes/krill-build/targets/b"}, clear=False):
                fp_b = rc.fingerprint()
            env_without = dict(os.environ)
            env_without.pop("CARGO_TARGET_DIR", None)
            with patch.dict(os.environ, env_without, clear=True):
                fp_none = rc.fingerprint()
            with patch.dict(os.environ, {"CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS": "-C target-cpu=native"}, clear=False):
                fp_flag = rc.fingerprint()
        self.assertEqual(fp_a, fp_b)
        self.assertEqual(fp_a, fp_none)
        self.assertNotEqual(fp_a, fp_flag)


class ValidationTests(unittest.TestCase):
    def test_canonical_build_is_tested_without_cargo_rebuilding_it_and_full_gate_resumes(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            target = root / "targets/krill-publish"
            (target / "release").mkdir(parents=True)
            key = root / "key"
            key.write_text(os.urandom(32).hex())
            calls = []
            calls_lock = threading.Lock()
            state = {"fail_gate": True, "missing": False, "mutate": False, "fail_windows": False}

            seen_envs = []

            def run(args, **kwargs):
                args = list(map(str, args))
                with calls_lock:
                    calls.append(args)
                    seen_envs.append((args, kwargs.get("env")))
                if args[:2] == ["/bin/bash", "scripts/check-windows.sh"] and state["fail_windows"]:
                    raise subprocess.CalledProcessError(1, args)
                if args[:3] == ["git", "rev-parse", "HEAD"]:
                    return HEAD
                if args[:2] == ["cargo", "test"]:
                    self.assertIn("--target-dir", args)
                    self.assertEqual(args[args.index("--target-dir") + 1], str(target))
                    self.assertNotIn("CARGO_TARGET_DIR", kwargs.get("env") or {})
                    name = args[args.index("--test") + 1]
                    return json.dumps({"reason": "compiler-artifact", "target": {"name": name}, "executable": str(target / name)})
                if args[:2] == ["cargo", "build"]:
                    self.assertIn("--target-dir", args)
                    self.assertEqual(args[args.index("--target-dir") + 1], str(target))
                    self.assertNotIn("CARGO_TARGET_DIR", kwargs.get("env") or {})
                    for name in rc.BINARIES:
                        (target / "release" / name).write_bytes(b"canonical-" + name.encode())
                if args[:2] == ["/bin/zsh", "scripts/check.sh"]:
                    self.assertEqual(args[2:], ["--target-dir", str(target)])
                    self.assertNotIn("CARGO_TARGET_DIR", kwargs.get("env") or {})
                if args[-1] == "--list":
                    if args[0].endswith("pane_e2e"):
                        return "release_survival::release_app_kill9_survives_and_replays_hash_three_times: test\n"
                    if args[0].endswith("fault_ci"):
                        return "" if state["missing"] else ("release_gui_survival_e2e_2_and_3_three_rounds: test\n"
                                                            "fault_injection_accelerated_24h_memory_soak: test\n")
                    return "krilld_kill: test\nprotocol_contract: test\nupgrade::exec_handoff: test\n"
                if "release_survival::release_app_kill9_survives_and_replays_hash_three_times" in args:
                    if state["fail_gate"]:
                        raise subprocess.CalledProcessError(1, args)
                    if state["mutate"]:
                        (target / "release/krilld").write_bytes(b"another-build")
                return ""

            with patch.object(rc, "VOLUME", root), patch.object(rc, "TARGETS", root / "targets"), \
                    patch.object(rc.os.path, "ismount", return_value=True), patch.object(rc, "fingerprint", return_value=FP), \
                    patch.object(rc, "run", side_effect=run), patch.dict(os.environ, {"CARGO_TARGET_DIR": str(target)}):
                with self.assertRaises(subprocess.CalledProcessError):
                    rc.validate(HEAD, root / "stage1", key)
                self.assertFalse((root / "stage1/validation.json").exists())
                state["fail_gate"] = False
                receipt = rc.validate(HEAD, root / "stage2", key)
                self.assertEqual(sum("scripts/check.sh" in call for call in calls), 1)
                # Explicit --target-dir works even when CARGO_TARGET_DIR is absent from the environment.
                with patch.dict(os.environ, {k: v for k, v in os.environ.items() if k != "CARGO_TARGET_DIR"}, clear=True):
                    receipt_explicit = rc.validate(HEAD, root / "stage2b", key, target_dir=target)
                self.assertEqual(rc.verify(receipt_explicit, HEAD, key, allowed_root=root), root / "stage2b/bin")
                # P0 cold-boot smoke runs directly against the frozen release binaries.
                self.assertIn("release-cold-boot-smoke", rc.SCOPE)
                self.assertTrue(any(
                    len(call) >= 4
                    and call[1].endswith("scripts/cold-boot-smoke.py")
                    and call[2] == "--bin-dir"
                    and call[3] == str(target / "release")
                    for call in calls
                ))
                # B-08: GUI update (vN->vN+1) and krilld kill -9 survival run on the release binaries.
                self.assertTrue(any(call[0].endswith("fault_ci") and "release_gui_survival_e2e_2_and_3_three_rounds" in call
                                    and "--ignored" in call for call in calls))
                # B-07: the daemon memory budget is measured on the release krilld, not only the test profile.
                self.assertTrue(any(call[0].endswith("fault_ci") and "fault_injection_accelerated_24h_memory_soak" in call
                                    for call in calls))
                self.assertEqual(rc.verify(receipt, HEAD, key, allowed_root=root), root / "stage2/bin")
                state["missing"] = True
                with self.assertRaisesRegex(ValueError, "test is missing"):
                    rc.validate(HEAD, root / "stage3", key)
                state.update(missing=False, mutate=True)
                with self.assertRaisesRegex(ValueError, "binaries changed"):
                    rc.validate(HEAD, root / "stage4", key)
                state.update(mutate=False, fail_windows=True)
                with self.assertRaises(subprocess.CalledProcessError):
                    rc.validate(HEAD, root / "stage5", key)
                self.assertFalse((root / "stage5/validation.json").exists())


class MobileBrowserGateTests(unittest.TestCase):
    def test_gate_runs_every_real_browser_suite_against_release_binaries_and_restores_env(self):
        release = Path("/tmp/release-bin")
        seen = []
        lock = threading.Lock()
        active = 0
        peak = 0
        barrier = threading.Barrier(min(2, rc.MOBILE_BROWSER_JOBS))

        def fake_run(args, **kwargs):
            nonlocal active, peak
            with lock:
                active += 1
                peak = max(peak, active)
                seen.append((list(args), os.environ["KRILLD_BIN"]))
            try:
                barrier.wait(timeout=2)
            except threading.BrokenBarrierError:
                pass
            finally:
                with lock:
                    active -= 1

        with patch.object(rc, "run", side_effect=fake_run):
            os.environ.pop("KRILLD_BIN", None)
            rc.mobile_browser_gate(release)
        self.assertEqual(sorted(Path(args[1]).name for args, _ in seen),
                         sorted(script for script, *_ in rc.MOBILE_BROWSER_TESTS))
        self.assertGreaterEqual(peak, 2)
        self.assertLessEqual(peak, rc.MOBILE_BROWSER_JOBS)
        self.assertTrue(all(binary == str(release / "krilld") for _, binary in seen))
        self.assertNotIn("KRILLD_BIN", os.environ)
        self.assertIn("mobile-real-browser", rc.SCOPE)

    def test_gate_propagates_failure_and_restores_env(self):
        release = Path("/tmp/release-bin")

        def fail_one(args, **kwargs):
            if Path(args[1]).name == "mobile_browser.py":
                raise subprocess.CalledProcessError(1, args)

        os.environ.pop("KRILLD_BIN", None)
        with patch.object(rc, "run", side_effect=fail_one):
            with self.assertRaises(subprocess.CalledProcessError):
                rc.mobile_browser_gate(release)
        self.assertNotIn("KRILLD_BIN", os.environ)


class PreflightTests(unittest.TestCase):
    def test_preflight_checks_all_four_prerequisites_and_reports_fix_commands(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            key = root / "krill-codesign.keychain-db.ed25519.key"
            key.write_text(os.urandom(32).hex(), encoding="utf-8")
            (root / "targets").mkdir()

            with patch.object(rc.os.path, "ismount", return_value=True), \
                    patch.object(rc, "mobile_hash", return_value="0123456789abcdef"):
                ok_summary = rc.preflight(
                    key_file=key,
                    origin="https://krill-mobile.pages.dev",
                    volume=root,
                    gh_auth_fn=lambda: None,
                    verify_origin_fn=lambda orig, digest: {"checked_js": ["/launcher.js", "/sw.js"]},
                )
            self.assertTrue(ok_summary["ok"], ok_summary)
            self.assertEqual(
                [c["name"] for c in ok_summary["checks"]],
                ["signing-key", "build-volume", "gh-auth", "mobile-origin"],
            )
            self.assertTrue(all(c["ok"] and c["fix"] is None for c in ok_summary["checks"]))

            # When all 4 fail simultaneously, preflight reports every failure and remediation command in one shot.
            with patch.object(rc.os.path, "ismount", return_value=False), \
                    patch.object(rc, "mobile_hash", return_value="0123456789abcdef"):
                fail_summary = rc.preflight(
                    key_file=root / "missing.ed25519.key",
                    origin="https://krill-mobile.pages.dev",
                    volume=root,
                    gh_auth_fn=lambda: (_ for _ in ()).throw(ValueError("not logged in")),
                    verify_origin_fn=lambda orig, digest: (_ for _ in ()).throw(ValueError("origin 404")),
                )
            self.assertFalse(fail_summary["ok"])
            by_name = {c["name"]: c for c in fail_summary["checks"]}
            self.assertFalse(by_name["signing-key"]["ok"])
            self.assertIn("KRILL_UPDATE_KEY_FILE", by_name["signing-key"]["fix"])
            self.assertFalse(by_name["build-volume"]["ok"])
            self.assertIn("diskutil mount", by_name["build-volume"]["fix"])
            self.assertFalse(by_name["gh-auth"]["ok"])
            self.assertIn("gh auth login", by_name["gh-auth"]["fix"])
            self.assertFalse(by_name["mobile-origin"]["ok"])
            self.assertIn("deploy.sh", by_name["mobile-origin"]["fix"])


if __name__ == "__main__":
    unittest.main()
