#!/usr/bin/env python3
"""publish-github.sh 게시 가드 회귀 테스트. 임시 git 저장소·로컬 bare origin·가짜 gh만 쓰고 네트워크·빌드는 없다."""

import json
import hashlib
from http.server import BaseHTTPRequestHandler, HTTPServer
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import unittest
import zipfile

# 임시 저장소가 사용자 전역 git 설정(예: tag.gpgSign=true면 경량 태그가 실패)을 따르지 않게 한다.
os.environ["GIT_CONFIG_GLOBAL"] = os.devnull

HERE = Path(__file__).resolve().parent

FAKE_GH = """#!/bin/bash
# FAKE_RELEASE=1이면 릴리스가 있다. FAKE_CHECKS는 "conclusion<TAB>name" 줄들.
# FAKE_API_FAIL_COUNT / FAKE_RELEASE_VIEW_FAIL_COUNT로 일시적 API 오류를 흉내 낼 수 있다.
case "$1 $2" in
  "auth status") exit 0 ;;
  "release view")
    if [[ -n "${FAKE_RELEASE_VIEW_LOG:-}" ]]; then
      echo "call" >> "$FAKE_RELEASE_VIEW_LOG"
      calls=$(wc -l < "$FAKE_RELEASE_VIEW_LOG" | tr -d ' ')
      if [[ "$calls" -le "${FAKE_RELEASE_VIEW_FAIL_COUNT:-0}" ]]; then
        echo "HTTP 502 Bad Gateway" >&2
        exit 1
      fi
    fi
    [[ "${FAKE_RELEASE:-0}" == 1 ]] && exit 0
    echo "release not found" >&2
    exit 1
    ;;
  "api "*)
    if [[ -n "${FAKE_API_LOG:-}" ]]; then
      echo "call" >> "$FAKE_API_LOG"
      calls=$(wc -l < "$FAKE_API_LOG" | tr -d ' ')
      if [[ "$calls" -le "${FAKE_API_FAIL_COUNT:-0}" ]]; then
        echo "HTTP 503 Service Unavailable" >&2
        exit 1
      fi
    fi
    printf '%b\\n' "${FAKE_CHECKS-success\\tci}"
    exit 0
    ;;
esac
echo "fake gh: unexpected $*" >&2; exit 99
"""


def git(cwd, *args):
    subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True)


class PublishGuardTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="krill-publish-test-")
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        origin, self.work, bin_dir = root / "origin.git", root / "work", root / "bin"
        git(root, "init", "-q", "--bare", "-b", "main", str(origin))
        git(root, "init", "-q", "-b", "main", str(self.work))
        (self.work / "packaging").mkdir()
        shutil.copy2(HERE / "publish-github.sh", self.work / "packaging/publish-github.sh")
        shutil.copy2(HERE / "verify_mobile_js.py", self.work / "packaging/verify_mobile_js.py")
        # 실제 CI API·볼륨 대신 경계만 스텁한다. 판정기 자체는 test_ci_evidence/test_release_check에서 검증한다.
        (self.work / "packaging/ci_evidence.py").write_text(
            "import os,sys\ndef gh_json(*args,**kwargs): return {}\n"
            "if __name__ == '__main__': sys.exit(1 if os.environ.get('FAKE_PROOF_FAIL') else 0)\n")
        (self.work / "packaging/release_check.py").write_text(
            "import os,sys\n"
            "if sys.argv[1] == 'target-dir': print('/Volumes/krill-build/targets/krill-publish')\n"
            "elif sys.argv[1] == 'mobile-hash': print('0123456789abcdef')\n"
            "elif os.environ.get('FAKE_BINARY_PROOF_FAIL'): sys.exit(1)\n"
            "else: print('/validated/release/bin')\n")
        (self.work / "packaging/macos").mkdir(exist_ok=True)
        shutil.copy2(HERE / "macos/identity_paths.py", self.work / "packaging/macos/identity_paths.py")
        (self.work / "packaging/macos/smoke.py").write_text("# stub; actual packaged smoke is a native release gate\n")
        # 실제 해석기는 홈의 키체인 별칭을 만들므로 경로 출력만 스텁한다(test_identity_paths가 검증).
        (self.work / "packaging/macos/identity_paths.py").write_text(
            "from pathlib import Path\nprint(Path.home() / 'Library/Keychains/krill-codesign.keychain-db')\n")
        (self.work / "packaging/bundle.sh").write_text("#!/bin/bash\nexit 1\n")
        (self.work / "docs/licensing").mkdir(parents=True)
        (self.work / "docs/licensing/generate_notices.py").write_text(
            "import os, sys\nsys.exit('stale' if os.environ.get('FAKE_STALE') else 0)\n")
        (self.work / "Cargo.toml").write_text('[workspace.package]\nversion = "0.1.0"\n')
        self.commit("init")
        git(self.work, "remote", "add", "origin", str(origin))
        git(self.work, "push", "-q", "origin", "main")
        bin_dir.mkdir()
        (bin_dir / "gh").write_text(FAKE_GH)
        (bin_dir / "gh").chmod(0o755)
        # 모바일 PWA 고정 출처 확인(manifest HTTP + 실제 verify_mobile_js.py /launcher.js·/sw.js·/m/<hash>/*.js).
        (bin_dir / "curl").write_text('#!/bin/bash\nprintf %s "${FAKE_MOBILE:-200}"\n')
        (bin_dir / "curl").chmod(0o755)
        self.mobile_routes = {
            "/": (200, b'<!doctype html><script type="module" src="/launcher.js"></script>'),
            "/launcher.js": (
                200,
                b'const LATEST_UI = "0123456789abcdef";\n'
                b'export const CURRENT = LATEST_UI;\n'
                b"if (typeof document !== 'undefined') location.replace(`/m/${CURRENT}/`);\n",
            ),
            "/sw.js": (
                200,
                b"const CACHE='krill-mobile-v2';"
                b"self.addEventListener('install',()=>self.skipWaiting());"
                b"self.addEventListener('activate',e=>e.waitUntil("
                b"caches.keys().then(ks=>Promise.all(ks.filter(k=>k!==CACHE).map(k=>caches.delete(k))))"
                b".then(()=>self.clients.claim())));"
                b"self.addEventListener('fetch',e=>fetch(e.request,{cache:'no-store'}));",
            ),
            "/manifest.json": (200, b'{"start_url":"/","scope":"/"}'),
            "/m/0123456789abcdef/": (200, b'<!doctype html><script src="app.js" defer></script>'),
            "/m/0123456789abcdef/manifest.json": (200, b'{"start_url":"/","scope":"/"}'),
            "/m/0123456789abcdef/app.js": (200, b"(() => {})();"),
        }
        routes = self.mobile_routes

        class MobileHandler(BaseHTTPRequestHandler):
            def do_GET(self):  # noqa: N802
                status, body = routes.get(self.path, (404, b"Not found"))
                self.send_response(status)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, format, *args):  # noqa: A002
                pass

        server = HTTPServer(("127.0.0.1", 0), MobileHandler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(lambda: (server.shutdown(), server.server_close(), thread.join(timeout=5)))
        # 실제 게시 락(/tmp/krill-publish.lock)은 건드리지 않는다.
        self.key_file = root / "test-update.ed25519.key"
        self.key_file.write_text(os.urandom(32).hex(), encoding="utf-8")
        self.env = dict(os.environ, PATH=f"{bin_dir}:{os.environ['PATH']}", KRILL_PUBLISH_LOCKED="1",
                        KRILL_UPDATE_KEY_FILE=str(self.key_file),
                        KRILL_MOBILE_CLOUD_DIR=str(root / "cloud-mobile"),
                        KRILL_MOBILE_VERIFY_BROWSER="off",
                        KRILL_MOBILE_ORIGIN=f"http://127.0.0.1:{server.server_address[1]}")
        self.env.pop("KRILL_PUBLISH_FORCE", None)

    def commit(self, message):
        git(self.work, "add", "-A")
        git(self.work, "-c", "user.name=t", "-c", "user.email=t@example.invalid",
            "commit", "-q", "-m", message)

    def publish(self, *args, **env):
        return subprocess.run(
            ["bash", "packaging/publish-github.sh", "--repo", "o/r", *args],
            cwd=self.work, env={**self.env, **env}, stdin=subprocess.DEVNULL,
            capture_output=True, text=True, timeout=60)

    def assert_blocked(self, result, message):
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn(message, result.stderr)

    def test_all_guards_pass(self):
        result = self.publish("--preflight")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("All publish guards passed", result.stdout)

    def test_missing_signing_key_blocks_preflight_immediately(self):
        self.assert_blocked(
            self.publish("--preflight", KRILL_UPDATE_KEY_FILE=str(self.work / "nonexistent.ed25519.key")),
            "update signing key missing",
        )

    def test_remote_tag_blocks(self):
        git(self.work, "tag", "v0.1.0")
        git(self.work, "push", "-q", "origin", "v0.1.0")
        self.assert_blocked(self.publish("--preflight"), "tag v0.1.0 already exists on origin")

    def test_green_unrelated_checks_cannot_replace_required_workflow_proof(self):
        self.assert_blocked(self.publish("--preflight", FAKE_PROOF_FAIL="1"), "required workflow validation proof")

    def test_verified_binary_receipt_failure_is_not_an_overrideable_guard(self):
        self.assert_blocked(self.publish("--preflight", "--verified-release", "/receipt", FAKE_BINARY_PROOF_FAIL="1"),
                            "verified release receipt or tested binaries are invalid")

    def test_undeployed_mobile_pwa_blocks(self):
        self.assert_blocked(self.publish("--preflight", FAKE_MOBILE="404"),
                            "mobile PWA 0123456789abcdef is not deployed")

    def test_broken_live_launcher_js_blocks_publish(self):
        # Exact v0.4.15 krill-mobile.pages.dev/launcher.js duplicate-identifier regression.
        self.mobile_routes["/launcher.js"] = (
            200,
            b'const LATEST_UI = "0123456789abcdef";\n'
            b"import { LATEST_UI } from './ui-release-manifest.js';\n"
            b'export const CURRENT = "0123456789abcdef";\n',
        )
        result = self.publish("--preflight")
        self.assert_blocked(result, "failed live JS verification")
        self.assertIn("Identifier 'LATEST_UI' has already been declared", result.stderr)

    def test_broken_live_sw_or_versioned_js_blocks_publish(self):
        valid_sw = self.mobile_routes["/sw.js"]
        self.mobile_routes["/sw.js"] = (200, b"function broken( {")
        result = self.publish("--preflight")
        self.assert_blocked(result, "failed live JS verification")
        self.assertIn("SyntaxError", result.stderr)
        self.mobile_routes["/sw.js"] = valid_sw
        self.mobile_routes["/m/0123456789abcdef/app.js"] = (200, b"import { x } from './esm.js';")
        result = self.publish("--preflight")
        self.assert_blocked(result, "failed live JS verification")
        self.assertIn("SyntaxError", result.stderr)

    def test_existing_release_blocks(self):
        self.assert_blocked(self.publish("--preflight", FAKE_RELEASE="1"),
                            "GitHub release v0.1.0 already exists")

    def test_head_not_origin_main_blocks(self):
        (self.work / "extra").write_text("x\n")
        self.commit("unpushed")
        self.assert_blocked(self.publish("--preflight"), "is not origin/main")

    def test_red_or_missing_ci_blocks(self):
        self.assert_blocked(self.publish("--preflight", FAKE_CHECKS=r"success\tfmt\nfailure\tclippy"),
                            "failure\tclippy")
        self.assert_blocked(self.publish("--preflight", FAKE_CHECKS=""), "no CI check-runs")

    def test_local_tag_elsewhere_blocks(self):
        git(self.work, "tag", "v0.1.0", "HEAD")
        (self.work / "extra").write_text("x\n")
        self.commit("next")
        git(self.work, "push", "-q", "origin", "main")
        self.assert_blocked(self.publish("--preflight"), "local tag v0.1.0 points at")

    def test_stale_notices_block(self):
        self.assert_blocked(self.publish("--preflight", FAKE_STALE="1"), "THIRD_PARTY_NOTICES.md is stale")

    def test_internal_docs_block(self):
        (self.work / "docs/boost-2026-01-01-x.md").write_text("internal\n")
        self.commit("leak")
        git(self.work, "push", "-q", "origin", "main")
        self.assert_blocked(self.publish("--preflight"), "docs/boost-2026-01-01-x.md")

    def test_bin_dir_is_dry_run_only(self):
        result = self.publish("--bin-dir", "/tmp")
        self.assertEqual(result.returncode, 2)
        self.assertIn("--bin-dir is dry-run only", result.stderr)

    def test_real_publication_requires_signed_full_validation_receipt(self):
        self.assert_blocked(self.publish(), "publish requires --verified-release")

    def test_real_publish_stops_and_force_needs_a_terminal(self):
        red = {"FAKE_CHECKS": r"failure\tclippy"}
        self.assert_blocked(self.publish(**red), "KRILL_PUBLISH_FORCE='<reason>'")
        self.assert_blocked(self.publish(**red, KRILL_PUBLISH_FORCE="hotfix"), "needs an interactive terminal")
        # 이미 게시된 버전은 사유가 있어도 넘길 수 없다.
        self.assert_blocked(self.publish(FAKE_RELEASE="1", KRILL_PUBLISH_FORCE="hotfix"),
                            "cannot be overridden")

    def prepare_fake_bundle(self):
        w = self.work / "packaging"
        fakes = {
            "bundle.sh": 'o=$2; mkdir -p "$o"; echo zip > "$o/Krill-0.1.0-arm64-adhoc.zip"; '
                         'echo "$(printf a%.0s {1..64})  x" > "$o/Krill-0.1.0-arm64-adhoc.zip.sha256"',
            "release.sh": 'o=$6; mkdir -p "$o/homebrew-krill"; touch "$o/Krill-0.1.0.dmg" '
                          '"$o/Krill-0.1.0-source.tar.gz" "$o/homebrew-krill/SHA256SUMS"',
            "install.sh": "", "windows/install.ps1": "",
            # VERSION PUBLIC_KEY UPDATE_URL OUT_DIR
            "windows/build-vm.sh": 'echo "$2 $3" > "$4/vm-args"; echo zip > "$4/Krill-$1-windows-x64.zip"; '
                                   'echo "$(printf b%.0s {1..64})  x" > "$4/Krill-$1-windows-x64.zip.sha256"',
        }
        for name, body in fakes.items():
            (w / name).parent.mkdir(parents=True, exist_ok=True)
            (w / name).write_text(f"#!/bin/bash\nset -e\n{body}\n")
        (w / "macos").mkdir(exist_ok=True)
        shutil.copy2(HERE / "macos/ed25519_manifest.py", w / "macos/ed25519_manifest.py")
        (self.work / "crates/krill-proto/src").mkdir(parents=True)
        (self.work / "crates/krill-proto/src/ipc.rs").write_text("pub const PROTO_MIN: u16 = 3;\n")
        key = self.work.parent / "update.key"
        key.write_text(os.urandom(32).hex() + "\n")
        return key

    def test_dry_run_only_adds_available_signed_windows_assets(self):
        key = self.prepare_fake_bundle()
        result = self.publish("--dry-run", KRILL_WIN_VM_DIR="", KRILL_UPDATE_KEY_FILE=str(key))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("no Windows zip", result.stderr)
        for name in ("Krill-0.1.0-windows-x64.zip", "latest-windows.json", "install.ps1"):
            self.assertNotIn(f"packaging/dist/{name}\n", result.stdout)
        result = self.publish("--dry-run", KRILL_WIN_VM_DIR="/unused", KRILL_UPDATE_KEY_FILE=str(key))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        dist = self.work / "packaging/dist"
        for asset in ("Krill-0.1.0-windows-x64.zip", "Krill-0.1.0-windows-x64.zip.sha256",
                      "latest-windows.json", "install.ps1"):
            self.assertIn(f"packaging/dist/{asset}\n", result.stdout)
        pub, url = (dist / "vm-args").read_text().split()
        self.assertEqual(pub, (key.parent / "update.key.pub").read_text().strip())
        self.assertEqual(url, "https://github.com/o/r/releases/latest/download/latest-windows.json")
        manifest = json.loads((dist / "latest-windows.json").read_text())
        self.assertEqual(manifest["url"],
                         "https://github.com/o/r/releases/download/v0.1.0/Krill-0.1.0-windows-x64.zip")
        self.assertEqual((manifest["sha256"], manifest["min_daemon_protocol"]), ("b" * 64, 3))
        self.assertEqual(json.loads((dist / "latest.json").read_text())["sha256"], "a" * 64)

    def test_nightly_native_assets_are_verified_and_windows_manifest_is_signed_locally(self):
        key = self.prepare_fake_bundle()
        shutil.copy2(HERE / "nightly_assets.py", self.work / "packaging/nightly_assets.py")
        public_key = subprocess.check_output([
            "python3", str(self.work / "packaging/macos/ed25519_manifest.py"),
            "keygen", "--key-file", str(key)], text=True).strip()
        head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=self.work, text=True).strip()
        assets = self.work.parent / "native-assets"
        assets.mkdir()
        for platform in ("windows",):
            (assets / f"source-commit-{platform}.txt").write_text(head + "\n")
        windows = assets / "Krill-0.1.0-windows-x64.zip"
        with zipfile.ZipFile(windows, "w") as archive:
            archive.writestr("Krill/Krill.json", json.dumps({
                "CFBundleShortVersionString": "0.1.0", "KrillUpdatePublicKey": public_key}))
        for archive in list(assets.glob("*.zip")) + list(assets.glob("*.tar.gz")):
            (assets / f"{archive.name}.sha256").write_text(
                hashlib.sha256(archive.read_bytes()).hexdigest() + "  " + archive.name + "\n")
        result = self.publish("--dry-run", KRILL_UPDATE_KEY_FILE=str(key), KRILL_RELEASE_ASSET_DIR=str(assets),
                              KRILL_WIN_VM_DIR="", KRILL_GCP_PROJECT="")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertNotIn("install-linux.sh", result.stdout)
        self.assertNotIn("linux-aarch64", result.stdout)
        manifest = json.loads((self.work / "packaging/dist/latest-windows.json").read_text())
        self.assertEqual(manifest["sha256"], hashlib.sha256(windows.read_bytes()).hexdigest())
        self.assertEqual(manifest["version"], "0.1.0")

    def test_vm_and_prebuilt_assets_cannot_be_mixed(self):
        for vm in ("KRILL_GCP_PROJECT", "KRILL_WIN_VM_DIR"):
            result = self.publish("--preflight", KRILL_RELEASE_ASSET_DIR="/unused", **{vm: "configured"})
            self.assertEqual(result.returncode, 2)
            self.assertIn("cannot be combined with VM builds", result.stderr)

    def test_main_advancing_during_bundle_build_stops_before_tagging(self):
        key = self.prepare_fake_bundle()
        bundle = self.work / "packaging/bundle.sh"
        bundle.write_text(bundle.read_text() + '\ngit push -q origin moved-main:main\n')
        self.commit("bundle fixture")
        base = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=self.work, text=True).strip()
        git(self.work, "push", "origin", "main")
        (self.work / "later-main-change").write_text("other publisher\n")
        self.commit("main advanced")
        git(self.work, "branch", "moved-main")
        git(self.work, "reset", "--hard", base)
        result = self.publish("--verified-release", "/receipt", KRILL_UPDATE_KEY_FILE=str(key))
        self.assert_blocked(result, "origin/main changed while building")
        tags = subprocess.check_output(["git", "tag", "--list"], cwd=self.work, text=True)
        self.assertEqual(tags, "")

    def test_script_never_uploads_into_existing_release(self):
        script = (HERE / "publish-github.sh").read_text()
        self.assertNotIn("gh release upload", script)
        self.assertNotIn('deploy.sh" --repo "$PWD" || true', script)

    def test_gh_api_check_runs_retries_three_times_with_backoff(self):
        api_log = self.work.parent / "api-calls.log"
        # Succeeds on 3rd attempt after 2 transient failures.
        result = self.publish(
            "--preflight",
            FAKE_API_LOG=str(api_log),
            FAKE_API_FAIL_COUNT="2",
            KRILL_PUBLISH_RETRY_BASE_SLEEP="0",
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("All publish guards passed", result.stdout)
        self.assertIn("gh api failed (attempt 1/3", result.stderr)
        self.assertIn("gh api failed (attempt 2/3", result.stderr)
        self.assertEqual(len(api_log.read_text().splitlines()), 3)

        # Fails cleanly after exhausting all 3 attempts.
        api_log.unlink()
        result = self.publish(
            "--preflight",
            FAKE_API_LOG=str(api_log),
            FAKE_API_FAIL_COUNT="5",
            KRILL_PUBLISH_RETRY_BASE_SLEEP="0",
        )
        self.assert_blocked(result, "cannot read CI check-runs")
        self.assertIn("HTTP 503 Service Unavailable", result.stderr)
        self.assertEqual(len(api_log.read_text().splitlines()), 3)

    def test_gh_release_view_retries_transient_errors_without_retrying_not_found(self):
        rv_log = self.work.parent / "rv-calls.log"
        # Normal "release not found" returns on attempt 1 without retrying.
        result = self.publish("--preflight", FAKE_RELEASE_VIEW_LOG=str(rv_log), KRILL_PUBLISH_RETRY_BASE_SLEEP="0")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(len(rv_log.read_text().splitlines()), 1)

        # Transient error on attempts 1-2 recovers on attempt 3.
        rv_log.unlink()
        result = self.publish(
            "--preflight",
            FAKE_RELEASE_VIEW_LOG=str(rv_log),
            FAKE_RELEASE_VIEW_FAIL_COUNT="2",
            KRILL_PUBLISH_RETRY_BASE_SLEEP="0",
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("gh release view v0.1.0 failed (attempt 1/3", result.stderr)
        self.assertEqual(len(rv_log.read_text().splitlines()), 3)

        # Persistent transient error fails hard after 3 attempts.
        rv_log.unlink()
        result = self.publish(
            "--preflight",
            FAKE_RELEASE_VIEW_LOG=str(rv_log),
            FAKE_RELEASE_VIEW_FAIL_COUNT="5",
            KRILL_PUBLISH_RETRY_BASE_SLEEP="0",
        )
        self.assert_blocked(result, "cannot verify that release v0.1.0 is absent")
        self.assertEqual(len(rv_log.read_text().splitlines()), 3)

    def test_mobile_deploy_retries_and_polls_propagation_before_passing(self):
        cloud_dir = Path(self.env["KRILL_MOBILE_CLOUD_DIR"])
        cloud_dir.mkdir(parents=True, exist_ok=True)
        deploy_log = self.work.parent / "deploy-calls.log"
        poll_log = self.work.parent / "curl-calls.log"
        deployed_flag = self.work.parent / "deployed.flag"
        # deploy.sh fails once (exit 17), succeeds on attempt 2 and touches deployed_flag.
        deploy = cloud_dir / "deploy.sh"
        deploy.write_text(
            "#!/bin/bash\n"
            f'echo call >> "{deploy_log}"\n'
            f'n=$(wc -l < "{deploy_log}" | tr -d " ")\n'
            'if [[ "$n" -eq 1 ]]; then echo "transient cf error" >&2; exit 17; fi\n'
            f'touch "{deployed_flag}"\n'
            "exit 0\n"
        )
        deploy.chmod(0o755)
        # curl returns 404 before deploy, 404 on first post-deploy poll, then 200 on second poll.
        fake_curl = Path(self.env["PATH"].split(":")[0]) / "curl"
        fake_curl.write_text(
            "#!/bin/bash\n"
            f'if [[ ! -f "{deployed_flag}" ]]; then printf 404; exit 0; fi\n'
            f'echo poll >> "{poll_log}"\n'
            f'p=$(wc -l < "{poll_log}" | tr -d " ")\n'
            'if [[ "$p" -lt 2 ]]; then printf 404; else printf 200; fi\n'
        )
        fake_curl.chmod(0o755)
        result = self.publish(
            "--verified-release", "/receipt",
            KRILL_PUBLISH_RETRY_BASE_SLEEP="0",
            KRILL_MOBILE_PROPAGATION_TIMEOUT="5",
            KRILL_MOBILE_PROPAGATION_INTERVAL="0",
        )
        # Stub bundle.sh exits 1 after guards pass; assert guards passed after retry + propagation.
        self.assertIn("All publish guards passed", result.stdout, result.stdout + result.stderr)
        self.assertIn("mobile PWA deploy failed (attempt 1/2, exit 17)", result.stderr)
        self.assertEqual(len(deploy_log.read_text().splitlines()), 2)
        self.assertEqual(len(poll_log.read_text().splitlines()), 2)

    def test_mobile_deploy_failure_aborts_without_masking_and_dry_run_skips_deploy(self):
        cloud_dir = Path(self.env["KRILL_MOBILE_CLOUD_DIR"])
        cloud_dir.mkdir(parents=True, exist_ok=True)
        deploy_log = self.work.parent / "deploy-fail.log"
        deploy = cloud_dir / "deploy.sh"
        deploy.write_text(f'#!/bin/bash\necho call >> "{deploy_log}"\nexit 42\n')
        deploy.chmod(0o755)

        # Real publish retries deploy.sh twice and fails explicitly with exit code 42.
        result = self.publish(
            "--verified-release", "/receipt",
            FAKE_MOBILE="404",
            KRILL_PUBLISH_RETRY_BASE_SLEEP="0",
            KRILL_MOBILE_PROPAGATION_TIMEOUT="2",
            KRILL_MOBILE_PROPAGATION_INTERVAL="0",
        )
        self.assert_blocked(result, "mobile PWA deploy failed after 2 attempts (exit 42)")
        self.assertEqual(len(deploy_log.read_text().splitlines()), 2)

        # Dry-run never invokes deploy.sh even when executable and origin returns 404.
        deploy_log.unlink()
        key = self.prepare_fake_bundle()
        dry = self.publish("--dry-run", FAKE_MOBILE="404", KRILL_UPDATE_KEY_FILE=str(key))
        self.assertEqual(dry.returncode, 0, dry.stdout + dry.stderr)
        self.assertFalse(deploy_log.exists())

    def test_mobile_propagation_timeout_blocks_publish(self):
        cloud_dir = Path(self.env["KRILL_MOBILE_CLOUD_DIR"])
        cloud_dir.mkdir(parents=True, exist_ok=True)
        deploy_log = self.work.parent / "deploy-ok.log"
        deploy = cloud_dir / "deploy.sh"
        deploy.write_text(f'#!/bin/bash\necho call >> "{deploy_log}"\nexit 0\n')
        deploy.chmod(0o755)

        result = self.publish(
            "--verified-release", "/receipt",
            FAKE_MOBILE="404",
            KRILL_PUBLISH_RETRY_BASE_SLEEP="0",
            KRILL_MOBILE_PROPAGATION_TIMEOUT="1",
            KRILL_MOBILE_PROPAGATION_INTERVAL="0",
        )
        self.assert_blocked(result, "within 1s")
        self.assertEqual(len(deploy_log.read_text().splitlines()), 1)


if __name__ == "__main__":
    unittest.main()
