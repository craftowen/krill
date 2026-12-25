#!/usr/bin/env python3
"""Unit tests for CI test shard partitioning and command generation."""

from pathlib import Path
import tempfile
import unittest

from ci_shards import (
    HELPER_BINS,
    PREBUILD_TEST,
    ROOT,
    SHARDS,
    TARGETS,
    build_commands,
    target_kinds,
    verify,
    workspace_packages,
)


class ShardTests(unittest.TestCase):
    def test_repository_shards_partition_every_workspace_crate(self):
        workspace = workspace_packages()
        verified = verify()
        self.assertEqual(verified, workspace)
        self.assertEqual(set(SHARDS), {"gui", "daemon", "core"})
        self.assertGreaterEqual(len(workspace), 15)

    def test_missing_unknown_or_duplicate_crate_is_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/*"]\n', encoding="utf-8")
            for name in ("alpha", "beta"):
                pkg = root / "crates" / name
                pkg.mkdir(parents=True)
                (pkg / "Cargo.toml").write_text(f'[package]\nname = "{name}"\n', encoding="utf-8")
            every = ("--lib", "--tests", "--bins")

            def check(shards, helper_bins=None, targets=None):
                return verify(root, shards=shards, helper_bins=helper_bins or {},
                              targets=targets or dict.fromkeys(shards, every))

            self.assertEqual(check({"a": ("alpha",), "b": ("beta",)}, {"a": ("beta",)}), {"alpha", "beta"})
            with self.assertRaisesRegex(ValueError, "missing"):
                check({"a": ("alpha",)})
            with self.assertRaisesRegex(ValueError, "unknown"):
                check({"a": ("alpha", "beta", "gamma")})
            with self.assertRaisesRegex(ValueError, "duplicate"):
                check({"a": ("alpha",), "b": ("alpha", "beta")})
            with self.assertRaisesRegex(ValueError, "empty"):
                check({"a": (), "b": ("alpha", "beta")})
            with self.assertRaisesRegex(ValueError, "helper_bins"):
                check({"a": ("alpha", "beta")}, {"a": ("ghost",)})

            # The same crates may be split by target kind, but no kind may be dropped or run twice.
            both = {"a": ("alpha", "beta"), "b": ("alpha", "beta")}
            rest = ("--bins", "--test", "*")
            self.assertEqual(check(both, targets={"a": ("--lib",), "b": rest}), {"alpha", "beta"})
            with self.assertRaisesRegex(ValueError, "missing=.*'bin'"):
                check(both, targets={"a": ("--lib",), "b": ("--test", "*")})
            with self.assertRaisesRegex(ValueError, "duplicate.*'lib'"):
                check(both, targets={"a": ("--lib",), "b": every})
            with self.assertRaisesRegex(ValueError, "target flags"):
                check(both, targets={"a": every})

    def test_target_flags_map_to_cargo_target_kinds(self):
        self.assertEqual(target_kinds(("--tests",)), {"lib", "bin", "test"})
        self.assertEqual(target_kinds(TARGETS["core"]), {"bin", "test"})
        with self.assertRaisesRegex(ValueError, "every integration test"):
            target_kinds(("--test", "integration"))
        with self.assertRaisesRegex(ValueError, "unknown target flag"):
            target_kinds(("--examples",))

    def test_non_gui_shards_share_one_feature_set(self):
        # Cargo resolves features per `-p` selection; a different selection recompiles dependencies.
        self.assertEqual(SHARDS["daemon"], SHARDS["core"])
        selection = [arg for pkg in SHARDS["core"] for arg in ("-p", pkg)]
        for shard in ("daemon", "core"):
            for cmd in build_commands(shard, platform="darwin"):
                self.assertEqual([arg for i, arg in enumerate(cmd)
                                  if arg == "-p" or cmd[i - 1] == "-p"], selection)

    def test_commands_build_only_required_helpers_in_test_profile(self):
        for shard in SHARDS:
            for platform in ("darwin", "win32"):
                *builds, nextest = build_commands(shard, timings=(shard == "gui"), platform=platform)
                with self.subTest(shard=shard, platform=platform):
                    self.assertEqual(len(builds), int(platform == "darwin" and shard in HELPER_BINS))
                    self.assertEqual(nextest[:3], ["cargo", "nextest", "run"])
                    self.assertEqual(nextest[nextest.index("--cargo-profile") + 1], "test")
                    self.assertEqual("--timings" in nextest, shard == "gui")
                    self.assertNotIn("--no-run", nextest)
                    for arg in (*TARGETS[shard], *SHARDS[shard]):
                        self.assertIn(arg, nextest)
                    for build in builds:
                        self.assertEqual(build[:5], ["cargo", "build", "--profile", "test", "--locked"])
                        # The test target turns on dev-dependency features, so nextest reuses the build.
                        self.assertEqual(build[-2:], ["--test", PREBUILD_TEST[shard]])
                        self.assertEqual([build[i + 1] for i, arg in enumerate(build) if arg == "--bin"],
                                         list(HELPER_BINS[shard]))
        self.assertTrue((ROOT / "crates/krill-app/tests" / f"{PREBUILD_TEST['gui']}.rs").is_file())
        self.assertTrue((ROOT / "crates/krill-log/tests" / f"{PREBUILD_TEST['daemon']}.rs").is_file())
        # The unit shard must not compile the plain krilld library that only its binary needs.
        self.assertNotIn("krilld", HELPER_BINS["daemon"])

    def test_binaries_for_core_come_from_packages_with_integration_tests(self):
        # Cargo leaves a package's binaries in target/debug/ only when it builds its integration tests.
        for package in ("krilld", "krill", "krill-holder", "krill-link"):
            tests = ROOT / "crates" / package / "tests"
            self.assertTrue(list(tests.glob("*.rs")) + list(tests.glob("*/main.rs")), package)

    def test_no_run_compiles_without_running(self):
        self.assertIn("--no-run", build_commands("core", platform="darwin", no_run=True)[-1])


if __name__ == "__main__":
    unittest.main()
