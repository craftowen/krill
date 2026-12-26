#!/usr/bin/env python3
"""전체 로컬 게이트와 출고 바이너리 검증을 한 번 실행하고 서명된 증거를 남긴다."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

from macos import ed25519_manifest as ed
from macos import identity_paths
import verify_mobile_js as mobile_verify

ROOT = Path(__file__).resolve().parents[1]
VOLUME = Path("/Volumes/krill-build")
TARGETS = VOLUME / "targets"
BINARIES = ("krill-app", "krill", "krill-holder", "krilld", "krill-link")
SCOPE = ("scripts/check.sh", "windows-clippy", "release-cold-boot-smoke", "release-gui-kill9-replay",
         "release-gui-update-krilld-crash", "release-daemon-memory-60mib", "release-holder-survival",
         "mobile-real-browser")
SCHEMA = 1


def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def mobile_hash(root=Path(".")):
    """모바일 PWA 에셋 해시(계약 C1, `krilld::mobile::pwa::asset_hash`·`cloud/mobile/build.mjs`와 같다)."""
    mobile = root / "crates/krilld/src/mobile"
    names = set(re.findall(r'include_bytes!\("assets/([^"]+)"\)', (mobile / "pwa.rs").read_text()))
    digest = hashlib.sha256()
    for name in sorted((n for n in names if not n.endswith(".gz")), key=str.encode):
        data = (mobile / "assets" / name).read_bytes()
        digest.update(f"{name}\n{len(data)}\n".encode())
        digest.update(data)
    return digest.hexdigest()[:16]


def target_directory(configured=None, volume=VOLUME):
    if not os.path.ismount(volume):
        raise ValueError("external build volume is not mounted; no internal target fallback")
    if (volume / "targets").resolve().parent != volume.resolve():
        raise ValueError("the target root must not redirect outside the mounted volume")
    target = (volume / "targets/krill-publish").resolve()
    if configured and Path(configured).is_absolute():
        target = (Path(configured).parent / "krill-publish").resolve()
    if (volume / "targets").resolve() not in target.parents:
        raise ValueError("publish target must stay inside /Volumes/krill-build/targets")
    return target


def fingerprint():
    names = ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "RUSTC", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER",
             "CC", "CXX", "CFLAGS", "CXXFLAGS", "LDFLAGS", "SDKROOT", "MACOSX_DEPLOYMENT_TARGET")
    flags = {
        key: value
        for key, value in os.environ.items()
        if key != "CARGO_TARGET_DIR"
        and (key in names or key.startswith(("CARGO_PROFILE_", "CARGO_TARGET_")))
    }
    config = Path(os.environ.get("CARGO_HOME", str(Path.home() / ".cargo"))) / "config.toml"
    flags["cargo-config-sha256"] = sha256(config) if config.is_file() else None
    return {"rustc": subprocess.check_output(["rustc", "-Vv"], text=True).strip(),
            "flags_sha256": hashlib.sha256(json.dumps(flags, sort_keys=True).encode()).hexdigest()}


def payload(proof):
    unsigned = {key: value for key, value in proof.items() if key != "signature"}
    return b"krill-release-validation-v1\n" + json.dumps(unsigned, sort_keys=True, separators=(",", ":")).encode()


def sign(proof, key_file):
    seed = ed.load_or_create_seed(Path(key_file), create_if_missing=False)
    proof["public_key"] = ed.public_key_from_seed(seed).hex()
    proof["signature"] = ed.ed25519_sign(seed, payload(proof)).hex()
    return proof


def attestation(proof, head, key_file, scope, expected_fingerprint=None):
    seed = ed.load_or_create_seed(Path(key_file), create_if_missing=False)
    public_key = ed.public_key_from_seed(seed)
    if proof.get("public_key") != public_key.hex() or not ed.ed25519_verify(
            public_key, payload(proof), bytes.fromhex(proof.get("signature", ""))):
        raise ValueError("release validation signature is invalid")
    if proof.get("schema") != SCHEMA or proof.get("head") != head or proof.get("scope") != list(scope):
        raise ValueError("release proof SHA, policy, or validation scope does not match")
    age = (datetime.now(timezone.utc) - datetime.fromisoformat(proof["passed_at"])).total_seconds()
    if age < -300 or age > 86400:
        raise ValueError("release proof is outside its 24-hour validity window")
    if proof.get("fingerprint") != (expected_fingerprint if expected_fingerprint is not None else fingerprint()):
        raise ValueError("release toolchain or compiler flags changed after validation")


def verify(receipt, head, key_file, allowed_root=VOLUME, expected_fingerprint=None):
    receipt = Path(receipt)
    if receipt.is_symlink() or allowed_root.resolve() not in receipt.resolve().parents:
        raise ValueError("release proof must be a local regular file on the external build volume")
    proof = json.loads(receipt.read_text())
    attestation(proof, head, key_file, SCOPE, expected_fingerprint)
    directory = receipt.parent / "bin"
    if directory.is_symlink() or set(proof.get("binaries", {})) != set(BINARIES):
        raise ValueError("release binary inventory does not match")
    for binary in BINARIES:
        path = directory / binary
        if path.is_symlink() or not path.is_file() or sha256(path) != proof["binaries"][binary]:
            raise ValueError(f"tested release binary changed: {binary}")
    return directory


def strip_cargo_target_env(env=None):
    """Return an environment without CARGO_TARGET_DIR so sccache cache keys stay stable."""
    cleaned = dict(os.environ if env is None else env)
    cleaned.pop("CARGO_TARGET_DIR", None)
    return cleaned


def run(args, capture=False, timeout=14400, env=None):
    print("$ " + " ".join(map(str, args)), file=sys.stderr, flush=True)
    result = subprocess.run(list(map(str, args)), stdout=subprocess.PIPE if capture else None,
                            text=True, timeout=timeout, check=True, env=env)
    return result.stdout or ""


def verify_bundle(receipt, head, key_file, bundle):
    raw = verify(receipt, head, key_file)
    paths = {name: bundle / "Contents" / ("MacOS" if name in ("krill-app", "krill") else "Helpers") / name
             for name in BINARIES}
    # 코드 서명만 제거한 두 사본을 비교한다. 원본·서명 번들은 수정하지 않는다.
    with tempfile.TemporaryDirectory(prefix="lineage-", dir=Path(receipt).parent) as temporary:
        for name, binary in paths.items():
            normalized = []
            for label, source in (("tested", raw / name), ("signed", binary)):
                destination = Path(temporary) / (label + "-" + name)
                shutil.copyfile(source, destination)
                run(["/usr/bin/codesign", "--remove-signature", destination])
                run(["/usr/bin/codesign", "--force", "--sign", "-", "--identifier", "dev.krill.lineage",
                     "--timestamp=none", destination])
                normalized.append(sha256(destination))
            if normalized[0] != normalized[1]:
                raise ValueError(f"signed bundle differs from the tested binary: {name}")


def test_executable(package, target, target_dir=None):
    command = ["cargo", "test", "--release", "--locked", "-p", package, "--test", target,
               "--no-run", "--message-format=json"]
    kwargs = {"capture": True}
    if target_dir is not None:
        command.extend(("--target-dir", str(target_dir)))
        kwargs["env"] = strip_cargo_target_env()
    output = run(command, **kwargs)
    executables = []
    for line in output.splitlines():
        item = json.loads(line)
        if item.get("reason") == "compiler-message":
            print(item["message"].get("rendered", ""), file=sys.stderr)
        if item.get("reason") == "compiler-artifact" and item.get("target", {}).get("name") == target and item.get("executable"):
            executables.append(Path(item["executable"]))
    if len(executables) != 1:
        raise ValueError(f"expected one {target} test executable")
    return executables[0]


MOBILE_BROWSER_TESTS = (("mobile_live_browser.py", "--browser-only"), ("mobile_responsive_browser.py",), ("mobile_hosts_browser.py",),
                        ("mobile_terminal_input_browser.py",), ("mobile_browser.py", "--address", "127.0.0.1:0"),
                        ("chat_scroll_browser.cjs",), ("mobile_scroll_browser.cjs",), ("mobile_terminal_scroll_browser.cjs",))
# Every script in MOBILE_BROWSER_TESTS binds ephemeral 127.0.0.1:0 ports, uses its own
# PID-scoped agent-browser session and temp/evidence directory. Keeping concurrency at 2
# (clamped to 1 when host load exceeds 75% of CPU capacity) avoids Chromium compositor
# starvation while still running all 8 suites cleanly.
MOBILE_BROWSER_JOBS = 2


def mobile_browser_workers(max_workers, suite_count):
    workers = max(1, min(int(max_workers), suite_count))
    if workers > 1 and hasattr(os, "getloadavg"):
        try:
            load1 = os.getloadavg()[0]
        except OSError:
            load1 = 0.0
        limit = 0.75 * (os.cpu_count() or 4)
        if load1 > limit:
            print(
                f"mobile_browser_gate: loadavg {load1:.2f} > {limit:.2f}; clamping workers {workers} -> 1",
                file=sys.stderr,
                flush=True,
            )
            return 1
    return workers


def mobile_browser_gate(release, max_workers=MOBILE_BROWSER_JOBS):
    """출고 바이너리를 실제 Chromium 모바일 PWA에 붙여 본다. v0.2.25·v0.2.26은 화면 업데이트 후행 바이트를 모바일
    디코더가 거부해 'Trailing screen data'로 터미널이 안 뜬 채 출고됐다(이 테스트들이 어떤 게이트에도 없었다)."""
    release = Path(release)
    env = {"KRILLD_BIN": release / "krilld", "KRILL_BIN": release / "krill", "KRILL_MOBILE_TEST_BIN": release,
           "KRILL_TELEMETRY_DISABLED": "1", "KRILL_ERROR_REPORTING_DISABLED": "1"}
    previous = {key: os.environ.get(key) for key in env}
    os.environ.update({key: str(value) for key, value in env.items()})
    try:
        snapshot = {name: sha256(release / name) for name in BINARIES if (release / name).is_file()}
        suites = [
            (script, [("node" if script.endswith(".cjs") else "python3"), ROOT / "crates/krilld/tests" / script, *arguments])
            for script, *arguments in MOBILE_BROWSER_TESTS
        ]
        workers = mobile_browser_workers(max_workers, len(suites))
        failed = []
        with ThreadPoolExecutor(max_workers=workers) as pool:
            futures = [(script, command, pool.submit(run, list(command), timeout=1800)) for script, command in suites]
            for script, command, future in futures:
                try:
                    future.result()
                except KeyboardInterrupt:
                    raise
                except Exception as error:
                    failed.append((script, command, error))
        if failed:
            if snapshot and snapshot != {name: sha256(release / name) for name in snapshot}:
                raise ValueError("release binaries changed while mobile browser gate was running")
            first_retry_error = None
            for script, command, error in failed:
                print(
                    f"mobile_browser_gate: {script} failed on initial run ({error}); retrying once sequentially",
                    file=sys.stderr,
                    flush=True,
                )
                try:
                    run(list(command), timeout=1800)
                except Exception as retry_error:
                    print(
                        f"mobile_browser_gate: {script} retry FAILED ({retry_error})",
                        file=sys.stderr,
                        flush=True,
                    )
                    if first_retry_error is None:
                        first_retry_error = retry_error
                else:
                    print(
                        f"mobile_browser_gate: {script} retry PASSED",
                        file=sys.stderr,
                        flush=True,
                    )
            if snapshot and snapshot != {name: sha256(release / name) for name in snapshot}:
                raise ValueError("release binaries changed while mobile browser gate was running")
            if first_retry_error is not None:
                raise first_retry_error
    finally:
        for key, value in previous.items():
            os.environ.pop(key, None) if value is None else os.environ.__setitem__(key, value)


def validate(head, directory, key_file, target_dir=None):
    directory = Path(directory)
    if VOLUME not in directory.resolve().parents or directory.exists():
        raise ValueError("release staging must be a fresh directory on the external volume")
    raw_target = target_dir if target_dir is not None else os.environ.get("CARGO_TARGET_DIR")
    if not raw_target:
        raise ValueError("release validation target directory is required (--target-dir or CARGO_TARGET_DIR)")
    target = Path(raw_target).resolve()
    if TARGETS not in target.parents or not os.path.ismount(VOLUME):
        raise ValueError("all release validation targets must stay on the external volume")
    if run(["git", "rev-parse", "HEAD"], capture=True).strip() != head:
        raise ValueError("validation source HEAD does not match")
    if run(["git", "status", "--porcelain"], capture=True).strip():
        raise ValueError("release validation requires a clean tracked and untracked source tree")
    run(["git", "diff", "--exit-code", "HEAD"])
    cargo_env = strip_cargo_target_env()
    # 전체 check.sh는 최종 후보에서 한 번만. 메모리 검사는 아래에서 출고 바이너리에 직접 실행한다.
    checkpoint = directory.parent / f"{head}-full-check.json"
    if checkpoint.exists():
        attestation(json.loads(checkpoint.read_text()), head, key_file, ("scripts/check.sh",))
        print("Reusing signed full-check checkpoint for the same SHA and toolchain.", file=sys.stderr)
    else:
        run(["/bin/zsh", "scripts/check.sh", "--target-dir", str(target)], env=cargo_env)
        checkpoint.parent.mkdir(parents=True, exist_ok=True)
        checkpoint.write_text(json.dumps(sign({"schema": SCHEMA, "head": head, "scope": ["scripts/check.sh"],
                                              "fingerprint": fingerprint(), "passed_at": datetime.now(timezone.utc).isoformat()}, key_file)))
        checkpoint.chmod(0o600)
    # `check-windows.sh --clippy` uses an isolated toolchain and target directory
    # (TARGETS/nightly-windows) and is read-only on the clean source tree, so it can
    # safely overlap with the macOS release build phase and finish before any timing-
    # or memory-sensitive runtime gates begin.
    def run_windows_clippy():
        run(["/bin/bash", "scripts/check-windows.sh", "--clippy", "--target-dir", TARGETS / "nightly-windows"],
            timeout=7200, env=cargo_env)

    with ThreadPoolExecutor(max_workers=1) as windows_pool:
        windows_future = windows_pool.submit(run_windows_clippy)
        try:
            pane = test_executable("krill-app", "pane_e2e", target_dir=target)
            fault = test_executable("krilld", "fault_ci", target_dir=target)
            holder = test_executable("krill-holder", "survive", target_dir=target)
            # 테스트 컴파일 뒤 최종 출고 프로필을 만든다. 이후 게이트는 Cargo 재빌드 없이 실행한다.
            build = ["cargo", "build", "--release", "--locked", "--bins", "--target-dir", str(target)]
            for package in BINARIES:
                build.extend(("-p", package))
            run(build, env=cargo_env)
        except BaseException:
            # Always wait for the background Windows clippy process before unwinding.
            try:
                windows_future.result()
            except BaseException:
                pass
            raise
        windows_future.result()
    before = {name: sha256(target / "release" / name) for name in BINARIES}
    # P0 cold-boot smoke on the exact release binaries (post-reboot active worker + stale socket).
    run([sys.executable, ROOT / "scripts/cold-boot-smoke.py", "--bin-dir", target / "release"], timeout=120)
    if before != {name: sha256(target / "release" / name) for name in BINARIES}:
        raise ValueError("release binaries changed while validation was running")
    gates = ([pane, "release_survival::release_app_kill9_survives_and_replays_hash_three_times", "--exact", "--ignored", "--nocapture", "--test-threads=1"],
             [fault, "release_gui_survival_e2e_2_and_3_three_rounds", "--exact", "--ignored", "--nocapture", "--test-threads=1"],
             # AGENTS rule 2 daemon budget (10 terminals, phys_footprint <= 60MiB) on the shipped profile, no GUI needed.
             [fault, "fault_injection_accelerated_24h_memory_soak", "--exact", "--nocapture", "--test-threads=1"],
             [holder, "--nocapture", "--test-threads=1"])
    holder_tests = run([holder, "--list"], capture=True)
    for executable, test, *_ in gates[:-1]:
        if f"{test}: test" not in run([executable, "--list"], capture=True).splitlines():
            raise ValueError(f"required release test is missing: {test}")
    for test in ("krilld_kill", "protocol_contract", "upgrade::exec_handoff"):
        if f"{test}: test" not in holder_tests.splitlines():
            raise ValueError(f"required holder survival test is missing: {test}")
    for gate in gates:
        run(gate, timeout=900)
        if before != {name: sha256(target / "release" / name) for name in BINARIES}:
            raise ValueError("release binaries changed while validation was running")
    mobile_browser_gate(target / "release")
    if before != {name: sha256(target / "release" / name) for name in BINARIES}:
        raise ValueError("release binaries changed while validation was running")
    run(["git", "diff", "--exit-code", "HEAD"])
    binary_dir = directory / "bin"
    binary_dir.mkdir(parents=True, mode=0o700)
    for name in BINARIES:
        shutil.copyfile(target / "release" / name, binary_dir / name)
        (binary_dir / name).chmod(0o500)
    proof = {"schema": SCHEMA, "head": head, "scope": list(SCOPE), "binaries": before,
             "fingerprint": fingerprint(), "passed_at": datetime.now(timezone.utc).isoformat()}
    sign(proof, key_file)
    receipt = directory / "validation.json"
    receipt.write_text(json.dumps(proof, indent=2) + "\n")
    receipt.chmod(0o400)
    verify(receipt, head, key_file, allowed_root=VOLUME)
    return receipt


def preflight(
    key_file=None,
    origin=None,
    volume=VOLUME,
    root=ROOT,
    skip_mobile=False,
    gh_auth_fn=None,
    verify_origin_fn=None,
):
    """Run all 4 release prerequisites in one fast (<10s) non-destructive check.

    Checks signing key, external build volume, GitHub CLI auth, and live Cloudflare Pages
    mobile PWA origin, reporting every missing prerequisite with an exact remediation command.
    """
    started = time.monotonic()
    resolved_key = Path(
        key_file
        or os.environ.get("KRILL_UPDATE_KEY_FILE")
        or (str(identity_paths.keychain_path(Path.home())) + ".ed25519.key")
    )
    resolved_origin = origin or os.environ.get("KRILL_MOBILE_ORIGIN") or "https://krill-mobile.pages.dev"
    results = []

    # 1. Ed25519 release update signing key
    try:
        if not resolved_key.is_file():
            raise ValueError(f"missing signing key: {resolved_key}")
        seed = ed.load_or_create_seed(resolved_key, create_if_missing=False)
        pub = ed.public_key_from_seed(seed).hex()
        results.append(("signing-key", True, f"{resolved_key} (pubkey {pub[:12]}...)", None))
    except Exception as error:
        results.append((
            "signing-key",
            False,
            str(error),
            f"Restore {resolved_key} or export KRILL_UPDATE_KEY_FILE=/path/to/krill-codesign.keychain-db.ed25519.key",
        ))

    # 2. External build volume (/Volumes/krill-build)
    try:
        target = target_directory(volume=Path(volume))
        targets_root = Path(volume) / "targets"
        targets_root.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryFile(dir=targets_root) as probe:
            probe.write(b"ok")
        results.append(("build-volume", True, f"{volume} writable (publish target {target})", None))
    except Exception as error:
        results.append((
            "build-volume",
            False,
            str(error),
            f"Mount the external SSD at {volume}: diskutil list && diskutil mount krill-build",
        ))

    # 3. GitHub CLI authentication
    try:
        if gh_auth_fn is not None:
            gh_auth_fn()
        else:
            if not shutil.which("gh"):
                raise ValueError("gh CLI is not installed")
            auth = subprocess.run(["gh", "auth", "status"], capture_output=True, text=True, timeout=8)
            if auth.returncode != 0:
                detail = (auth.stderr or auth.stdout).strip().splitlines()
                raise ValueError(detail[0] if detail else "gh auth status failed")
        results.append(("gh-auth", True, "gh CLI authenticated", None))
    except Exception as error:
        results.append(("gh-auth", False, str(error), "gh auth login"))

    # 4. Cloudflare Pages mobile PWA deployed state & live origin verification
    if skip_mobile:
        results.append(("mobile-origin", True, "skipped (--skip-mobile)", None))
    else:
        try:
            expected_hash = mobile_hash(Path(root))
            checker = verify_origin_fn or (
                lambda orig, digest: mobile_verify.verify_origin(orig, digest, browser="off")
            )
            checked = checker(resolved_origin, expected_hash)
            count = len(checked.get("checked_js", [])) if isinstance(checked, dict) else 0
            results.append((
                "mobile-origin",
                True,
                f"{resolved_origin} hash={expected_hash} ({count} JS assets + ESM redirect + SW cache OK)",
                None,
            ))
        except Exception as error:
            cloud_dir = os.environ.get("KRILL_MOBILE_CLOUD_DIR", "cloud/mobile")
            results.append((
                "mobile-origin",
                False,
                str(error),
                f"python3 packaging/verify_mobile_js.py cloud {cloud_dir} && {cloud_dir}/deploy.sh --repo \"$PWD\"",
            ))

    elapsed = round(time.monotonic() - started, 2)
    failed = [item for item in results if not item[1]]
    return {
        "ok": not failed,
        "elapsed_s": elapsed,
        "checks": [
            {"name": name, "ok": ok, "detail": detail, "fix": fix}
            for name, ok, detail, fix in results
        ],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("target-dir", "validate", "verify", "mobile-hash", "preflight"))
    parser.add_argument("--head")
    parser.add_argument("--directory", type=Path)
    parser.add_argument("--receipt", type=Path)
    parser.add_argument("--key-file", type=Path)
    parser.add_argument("--base")
    parser.add_argument("--bundle", type=Path)
    parser.add_argument("--target-dir", type=Path)
    parser.add_argument("--origin")
    parser.add_argument("--volume", type=Path, default=VOLUME)
    parser.add_argument("--skip-mobile", action="store_true")
    args = parser.parse_args()
    if args.action == "target-dir":
        print(target_directory(args.base))
    elif args.action == "mobile-hash":
        print(mobile_hash())
    elif args.action == "preflight":
        summary = preflight(
            key_file=args.key_file,
            origin=args.origin,
            volume=args.volume,
            skip_mobile=args.skip_mobile,
        )
        for item in summary["checks"]:
            status = "OK  " if item["ok"] else "FAIL"
            print(f"[{status}] {item['name']}: {item['detail']}")
            if item["fix"]:
                print(f"       fix: {item['fix']}", file=sys.stderr)
        print(f"release preflight: {'PASS' if summary['ok'] else 'FAIL'} ({summary['elapsed_s']}s)")
        if not summary["ok"]:
            raise SystemExit(1)
    elif args.action == "verify":
        if args.bundle:
            verify_bundle(args.receipt, args.head, args.key_file, args.bundle)
        else:
            print(verify(args.receipt, args.head, args.key_file))
    else:
        print(validate(args.head, args.directory, args.key_file, target_dir=args.target_dir))


if __name__ == "__main__":
    main()
