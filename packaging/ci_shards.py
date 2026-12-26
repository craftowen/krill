#!/usr/bin/env python3
"""Single source of truth for CI nextest package shards and completeness verification."""

import argparse
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]

GUI_PACKAGES = (
    "krill-app",
    "krill-app-shell",
    "krill-bots-ui",
    "krill-app-core",
    "krill-ui",
)
NON_GUI_PACKAGES = (
    "krilld",
    "krill",
    "krill-holder",
    "krill-proto",
    "krill-link",
    "krill-link-core",
    "krill-hosts",
    "krill-term",
    "krill-log",
    "krill-version",
)

# Every (package, target kind) pair runs in exactly one shard.
# - `gui`: all test targets of the GPUI crates. Only this shard compiles GPUI.
# - `daemon`: unit tests (`--lib`) of every other crate. Building krilld's opt-level=2 unit
#   test harness is the longest single compile, so nothing here builds the plain krilld lib.
# - `core`: binaries and integration tests of the same crates.
# `daemon` and `core` select the same packages on purpose: Cargo resolves features per `-p`
# selection, so an identical selection lets them share one dependency cache.
SHARDS = {
    "gui": GUI_PACKAGES,
    "daemon": NON_GUI_PACKAGES,
    "core": NON_GUI_PACKAGES,
}
TARGETS = {
    "gui": ("--lib", "--tests", "--bins"),
    "daemon": ("--lib",),
    "core": ("--bins", "--test", "*"),
}
KINDS = frozenset({"lib", "bin", "test"})
# `--tests` is every target with `test = true`: unit tests of the lib and bins too.
FLAG_KINDS = {"--lib": {"lib"}, "--bins": {"bin"}, "--tests": KINDS, "--test": {"test"}}

# Sibling binaries looked up in target/debug/ that the shard's own nextest build does not
# leave there. The prebuild must enable the same features as nextest, or shared crates
# compile twice; the test target in PREBUILD_TEST turns dev-dependency features on.
# - `gui` builds over `--workspace`, which resolves to the same features as the GUI crates.
#   Windows skips it: helper-spawning integration tests are `#[cfg(unix)]` or `#[ignore]`
#   (`crash_e2e` uses `CARGO_BIN_EXE_krill-app`, which nextest builds itself).
# - `daemon` unit tests look for `target/debug/krill` on Unix only (`krilld::agent::mk_bin`).
# - `core` needs none: Cargo builds the binaries of every package that has integration tests.
HELPER_BINS = {
    "gui": ("krilld", "krill", "krill-holder", "krill-link"),
    "daemon": ("krill", "krill-holder"),
}
PREBUILD_TEST = {"gui": "pane_e2e", "daemon": "rotation"}
UNIFIED_WORKSPACE_BIN_SHARDS = frozenset({"gui"})
SKIP_WINDOWS_HELPER_PREBUILD_SHARDS = frozenset({"gui", "daemon"})

# Root Cargo.toml pins krilld at opt-level 2 for the budgets its integration tests measure
# (attach and park p95, fault_ci memory). Shards that run none of them skip that optimization:
# test executables link, so every harness that uses krilld waits for its codegen to finish.
# - Windows: all of those tests are `#[cfg(unix)]`, so no shard runs one.
# - macOS `daemon` runs unit tests only. `core` runs the budgets and `gui` drives real krilld
#   binaries end to end, so both keep the pin.
# Time limits in tests do not change; slower code only makes them stricter.
UNOPTIMIZED_KRILLD_SHARDS = {"win32": frozenset(SHARDS), "darwin": frozenset({"daemon"})}
UNOPTIMIZED_KRILLD = ("--config", "profile.test.package.krilld.opt-level=0")

NAME_RE = re.compile(r'(?ms)^\[package\]\n(?:[^\[]*\n)*?^name\s*=\s*"([^"]+)"')


def workspace_packages(root=ROOT):
    """Return the sorted set of Cargo workspace package names under `crates/*`."""
    root = Path(root)
    cargo_toml = (root / "Cargo.toml").read_text(encoding="utf-8")
    if 'members = ["crates/*"]' not in cargo_toml:
        raise ValueError("expected workspace members = [\"crates/*\"] in root Cargo.toml")
    packages = set()
    for manifest in sorted((root / "crates").glob("*/Cargo.toml")):
        match = NAME_RE.search(manifest.read_text(encoding="utf-8"))
        if not match:
            raise ValueError(f"missing [package] name in {manifest}")
        packages.add(match.group(1))
    if not packages:
        raise ValueError("no workspace packages discovered under crates/")
    return packages


def target_kinds(flags):
    """Return the Cargo target kinds selected by nextest target flags."""
    kinds = set()
    for index, flag in enumerate(flags):
        if index and flags[index - 1] == "--test":
            if flag != "*":
                raise ValueError(f"--test must select every integration test, got {flag!r}")
            continue
        if flag not in FLAG_KINDS:
            raise ValueError(f"unknown target flag: {flag!r}")
        kinds |= FLAG_KINDS[flag]
    return kinds


def verify(root=ROOT, shards=SHARDS, helper_bins=HELPER_BINS, targets=TARGETS):
    """Ensure every workspace crate's lib, bin and integration tests run in exactly one shard."""
    workspace = workspace_packages(root)
    if set(targets) != set(shards):
        raise ValueError("every CI shard needs target flags")
    assigned = set()
    duplicates = set()
    for name, packages in shards.items():
        kinds = target_kinds(targets[name])
        if not packages or not kinds:
            raise ValueError(f"shard {name!r} must not be empty")
        for pkg in packages:
            for kind in kinds:
                if (pkg, kind) in assigned:
                    duplicates.add((pkg, kind))
                assigned.add((pkg, kind))
    if duplicates:
        raise ValueError(f"duplicate packages across CI shards: {sorted(duplicates)}")
    expected = {(pkg, kind) for pkg in workspace for kind in KINDS}
    missing = sorted(expected - assigned)
    unknown = sorted(assigned - expected)
    if missing or unknown:
        raise ValueError(f"CI shard mismatch: missing={missing}, unknown={unknown}")
    for name, bins in helper_bins.items():
        if name not in shards:
            raise ValueError(f"helper_bins references unknown shard: {name!r}")
        bad_bins = sorted(set(bins) - workspace)
        if bad_bins:
            raise ValueError(f"helper_bins for shard {name!r} has unknown packages: {bad_bins}")
    return workspace


def build_commands(shard, timings=False, platform=None, no_run=False):
    """Return the helper-binary build (if any) and nextest commands for `shard`."""
    if shard not in SHARDS:
        raise ValueError(f"unknown CI shard: {shard!r}")
    target_platform = sys.platform if platform is None else platform
    packages = [arg for pkg in SHARDS[shard] for arg in ("-p", pkg)]
    config = []
    if shard in UNOPTIMIZED_KRILLD_SHARDS.get(target_platform, ()):
        config = [*UNOPTIMIZED_KRILLD]
    commands = []
    helpers = HELPER_BINS.get(shard, ())
    if helpers and not (
        target_platform == "win32" and shard in SKIP_WINDOWS_HELPER_PREBUILD_SHARDS
    ):
        build = ["cargo", "build", "--profile", "test", "--locked"]
        build.extend(["--workspace"] if shard in UNIFIED_WORKSPACE_BIN_SHARDS else packages)
        for name in helpers:
            build.extend(("--bin", name))
        build.extend(("--test", PREBUILD_TEST[shard]))
        commands.append(build + config)
    nextest = [
        "cargo",
        "nextest",
        "run",
        "--profile",
        "ci",
        "--locked",
        "--no-tests=pass",
        "--cargo-profile",
        "test",
        *TARGETS[shard],
    ]
    if timings:
        nextest.append("--timings")
    if no_run:
        nextest.append("--no-run")
    commands.append(nextest + packages + config)
    return commands


def run_shard(shard, timings=False, root=ROOT, no_run=False, junit_out=None):
    verify(root)
    root = Path(root)
    junit_src = root / "target/nextest/ci/junit.xml"
    dest = None
    if junit_out is not None and not no_run:
        dest = Path(junit_out)
        if not dest.is_absolute():
            dest = root / dest
        junit_src.unlink(missing_ok=True)
    returncode = 0
    for cmd in build_commands(shard, timings=timings, no_run=no_run):
        print("$ " + shlex.join(cmd), flush=True)
        result = subprocess.run(cmd, cwd=root)
        if result.returncode != 0:
            returncode = result.returncode
            break
    if dest is not None and junit_src.is_file():
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(junit_src, dest)
    return returncode


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    sub.add_parser("verify", help="Verify shard partition covers every workspace crate")
    run_parser = sub.add_parser("run", help="Build helper binaries and run nextest for a shard")
    run_parser.add_argument("shard", choices=tuple(SHARDS))
    run_parser.add_argument("--timings", action="store_true")
    run_parser.add_argument("--no-run", action="store_true", help="Compile only, to warm the dependency cache")
    run_parser.add_argument("--junit-out", type=Path, help="Copy nextest JUnit XML here after running the shard")
    args = parser.parse_args()
    if args.action == "verify":
        packages = verify()
        print(f"Verified {len(SHARDS)} shards covering {len(packages)} workspace crates.")
        return 0
    return run_shard(args.shard, timings=args.timings, no_run=args.no_run, junit_out=args.junit_out)


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except ValueError as error:
        print(f"ci-shards: {error}", file=sys.stderr)
        raise SystemExit(1) from error
