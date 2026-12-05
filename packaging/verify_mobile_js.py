#!/usr/bin/env python3
"""Verify mobile PWA and Pages launcher JavaScript syntax and asset integrity.

Uses Node's real V8 parser:
- Classic browser scripts (`<script src=...>`, `sw.js`, `/m/<hash>/**/*.js`) are parsed
  via `new vm.Script(source, { filename })` so top-level `import`/`export` leaks,
  illegal top-level `return`, and syntax errors fail immediately.
- ES module scripts (`<script type="module" src="/launcher.js">`, `ui-release.js`,
  `ui-release-manifest.js`) are parsed via `node --check <temp.mjs>` so ESM
  duplicate declarations (such as inlined `const LATEST_UI` + leftover
  `import { LATEST_UI }`) and module syntax errors fail immediately.
"""

import argparse
from functools import partial
import gzip
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import threading
import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parent.parent
HASH_RE = re.compile(r"^[0-9a-f]{16}$")
UPDATE_META_RE = re.compile(r'<meta\s+name="krill-update"\s+content="1 ([^"]+)">')
SCRIPT_TAG_RE = re.compile(r"<script\b([^>]*)>", re.IGNORECASE)
ATTR_RE = re.compile(r'([a-zA-Z0-9_-]+)(?:\s*=\s*(?:"([^"]*)"|\'([^\']*)\'|([^\s>]+)))?')
CURRENT_RE = re.compile(r"""export\s+const\s+CURRENT\s*=\s*['"]([0-9a-f]{16})['"]""")
SW_SHELL_RE = re.compile(r"const\s+SHELL\s*=\s*\[([^\]]+)\]")
PWA_INCLUDE_RE = re.compile(r'include_bytes!\("assets/([^"]+)"\)')

ESM_ROOT_FILES = ("launcher.js", "ui-release.js", "ui-release-manifest.js")
CLASSIC_ROOT_FILES = ("sw.js",)


class VerificationError(RuntimeError):
    """Raised when a mobile asset fails syntax, HTTP, or integrity validation."""


def _parse_attrs(attr_text):
    attrs = {}
    for match in ATTR_RE.finditer(attr_text):
        key = match.group(1).lower()
        value = next((g for g in match.groups()[1:] if g is not None), "")
        attrs[key] = value
    return attrs


def extract_html_scripts(html):
    """Return list of (src, is_module) for every <script src=...> tag."""
    scripts = []
    for match in SCRIPT_TAG_RE.finditer(html):
        attrs = _parse_attrs(match.group(1))
        src = attrs.get("src")
        if src:
            is_module = attrs.get("type", "").lower() == "module"
            scripts.append((src, is_module))
    return scripts


def check_js_syntax(source, label, module=False, node="node"):
    """Parse JS source with Node's real V8 parser; raise VerificationError on failure."""
    if isinstance(source, bytes):
        try:
            source = source.decode("utf-8")
        except UnicodeDecodeError as error:
            raise VerificationError(f"{label}: invalid UTF-8: {error}") from error
    if module:
        with tempfile.TemporaryDirectory(prefix="krill-mobile-esm-") as tmp:
            raw_target = Path(tmp) / "check.mjs"
            target = raw_target.resolve()
            target.write_text(source, encoding="utf-8")
            result = subprocess.run(
                [node, "--check", str(target)],
                capture_output=True,
                text=True,
                timeout=30,
            )
            if result.returncode != 0:
                detail = (result.stderr or result.stdout).strip()
                detail = detail.replace(str(target), label).replace(str(raw_target), label)
                raise VerificationError(f"{label}: ES module syntax check failed:\n{detail}")
        return

    checker = (
        "const fs=require('node:fs'),vm=require('node:vm');"
        "const src=fs.readFileSync(0,'utf8');"
        "new vm.Script(src,{filename:process.argv[1]});"
    )
    result = subprocess.run(
        [node, "-e", checker, label],
        input=source,
        capture_output=True,
        text=True,
        timeout=30,
    )
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()
        raise VerificationError(f"{label}: classic JS syntax check failed:\n{detail}")


def verify_sw_cache_invalidation(sw_source, label):
    """Verify root Pages sw.js invalidates stale caches and never traps /launcher.js in cacheFirst."""
    if isinstance(sw_source, bytes):
        sw_source = sw_source.decode("utf-8")
    missing = []
    if "skipWaiting" not in sw_source:
        missing.append("self.skipWaiting()")
    if "caches.delete" not in sw_source:
        missing.append("caches.delete(...) on activate")
    if "clients.claim" not in sw_source:
        missing.append("self.clients.claim()")
    if missing:
        raise VerificationError(
            f"{label}: service worker cache invalidation missing required guard(s): {', '.join(missing)}"
        )
    if re.search(r"launcher[^;\n]{0,120}cacheFirst\s*\(", sw_source):
        raise VerificationError(
            f"{label}: /launcher.* must use network-first or stale-while-revalidate (no-store), not cacheFirst"
        )
    if re.search(r"fetch\s*\([^)]*\)", sw_source) and "no-store" not in sw_source and "no-cache" not in sw_source:
        raise VerificationError(
            f"{label}: service worker revalidation must bypass HTTP cache (cache: 'no-store' or 'no-cache')"
        )


def verify_cloud_dir(cloud_dir, node="node"):
    """Inspect external cloud/mobile source (e.g. on macmini) before running build.mjs/deploy.sh.

    Prevents recurrence of the v0.4.15 outage where build.mjs inlined ui-release-manifest.js
    constants into launcher.js without stripping the matching `import` statement.
    """
    cloud = Path(cloud_dir)
    if not cloud.is_dir():
        raise VerificationError(f"cloud/mobile directory not found: {cloud}")
    build_mjs = cloud / "build.mjs"
    if not build_mjs.is_file():
        raise VerificationError(f"missing {build_mjs}")
    build_text = build_mjs.read_text(encoding="utf-8")
    check_js_syntax(build_text, str(build_mjs), module=True, node=node)

    # Check if build.mjs inlines ui-release* into launcher.js without stripping import declarations.
    inlines_manifest = (
        "ui-release-manifest" in build_text
        and ("LATEST_UI" in build_text or "KNOWN_HOST_UI" in build_text or "ui-release.js" in build_text)
    )
    if inlines_manifest:
        strips_import = bool(
            re.search(r"import\s*\\?\{[^}]*LATEST_UI|ui-release-manifest\.js['\"\\)].*replace|replace\([^)]*import", build_text, re.DOTALL)
            or re.search(r"replace\([^)]*ui-release(?:-manifest)?\.js", build_text)
        )
        launcher_candidates = [cloud / "launcher.js", cloud / "src/launcher.js", cloud / "public/launcher.js"]
        launcher_src = next((p for p in launcher_candidates if p.is_file()), None)
        launcher_has_import = bool(
            launcher_src
            and re.search(r"import\s+\{[^}]*\bLATEST_UI\b[^}]*\}\s+from\s+['\"][^'\"]*ui-release", launcher_src.read_text(encoding="utf-8"))
        )
        if launcher_has_import and not strips_import:
            raise VerificationError(
                f"{build_mjs}: inlines ui-release-manifest constants while {launcher_src.name} still imports them; "
                "strip `import ... from './ui-release-manifest.js'` (and `./ui-release.js`) during inlining "
                "before running `node build.mjs`"
            )

    sw_candidates = [cloud / "sw.js", cloud / "src/sw.js", cloud / "public/sw.js"]
    sw_src = next((p for p in sw_candidates if p.is_file()), None)
    if sw_src is None:
        raise VerificationError(f"{cloud}: missing sw.js (checked sw.js, src/sw.js, public/sw.js)")
    sw_text = sw_src.read_text(encoding="utf-8")
    check_js_syntax(sw_text, str(sw_src), module=False, node=node)
    verify_sw_cache_invalidation(sw_text, str(sw_src))

    return {"build_mjs": str(build_mjs), "sw_js": str(sw_src)}


LAUNCHER_RUNTIME_HARNESS = r"""
import { pathToFileURL } from 'node:url';
import path from 'node:path';

const launcherPath = path.resolve(process.argv[2]);
const expectedHash = process.argv[3];
const originUrl = process.argv[4];
const expectedTarget = `/m/${expectedHash}/`;

const consoleErrors = [];
const origError = console.error;
console.error = (...args) => {
  consoleErrors.push(args.map(a => (a instanceof Error ? (a.stack || a.message) : String(a))).join(' '));
  origError.apply(console, args);
};

const fatalErrors = [];
process.on('uncaughtException', err => {
  fatalErrors.push(String(err?.stack || err));
  process.exitCode = 1;
});
process.on('unhandledRejection', err => {
  fatalErrors.push(String(err?.stack || err));
  process.exitCode = 1;
});

const makeEl = id => ({
  id,
  hidden: id === 'setup' || id === 'error',
  textContent: '',
  value: '',
  dataset: {},
  children: [],
  append(...nodes) { this.children.push(...nodes); },
  addEventListener() {},
  querySelector() { return null; },
});

const elements = new Map([
  'setup', 'setup-title', 'setup-guide', 'paste', 'paste-label', 'link', 'open-btn', 'error', 'nf-msg', 'nf-link',
].map(id => [id, makeEl(id)]));

const replaced = [];
const storageMap = new Map();

const defineGlobal = (name, value) => {
  Object.defineProperty(globalThis, name, { value, configurable: true, writable: true });
};

defineGlobal('localStorage', {
  getItem: k => (storageMap.has(k) ? storageMap.get(k) : null),
  setItem: (k, v) => { storageMap.set(String(k), String(v)); },
  removeItem: k => { storageMap.delete(String(k)); },
  clear: () => { storageMap.clear(); },
});

defineGlobal('location', {
  href: originUrl + '/',
  origin: originUrl,
  pathname: '/',
  search: '',
  hash: '',
  replace(target) { replaced.push(String(target)); },
  assign(target) { replaced.push(String(target)); },
});

defineGlobal('navigator', { language: 'en-US', languages: ['en-US', 'en'] });

defineGlobal('document', {
  title: '',
  documentElement: { lang: 'en' },
  head: makeEl('head'),
  body: makeEl('body'),
  getElementById: id => elements.get(id) || null,
  querySelector: () => null,
  createElement: tag => makeEl(tag),
});

defineGlobal('window', globalThis);

try {
  const mod = await import(pathToFileURL(launcherPath).href);
  await new Promise(resolve => setTimeout(resolve, 20));
  if (fatalErrors.length > 0) {
    throw new Error(`uncaught runtime error(s): ${fatalErrors.join('; ')}`);
  }
  if (consoleErrors.length > 0) {
    throw new Error(`console.error during launcher load: ${consoleErrors.join('; ')}`);
  }
  if (mod.CURRENT !== expectedHash) {
    throw new Error(`launcher export CURRENT=${JSON.stringify(mod.CURRENT)}, expected ${JSON.stringify(expectedHash)}`);
  }
  if (typeof mod.savedTarget === 'function') {
    const computed = mod.savedTarget(null);
    if (computed !== expectedTarget) {
      throw new Error(`launcher savedTarget(null)=${JSON.stringify(computed)}, expected ${JSON.stringify(expectedTarget)}`);
    }
  }
  if (!replaced.includes(expectedTarget)) {
    throw new Error(
      `launcher did not redirect '/' to ${expectedTarget} (location.replace calls: ${JSON.stringify(replaced)})`
    );
  }
  process.stdout.write(JSON.stringify({ ok: true, current: mod.CURRENT, redirected: replaced }) + '\n');
} catch (err) {
  process.stderr.write(String(err?.stack || err) + '\n');
  process.exit(1);
}
"""


def verify_launcher_runtime(
    launcher_source,
    expected_hash,
    label,
    origin="https://krill-mobile.pages.dev",
    extra_modules=None,
    node="node",
):
    """Execute launcher.js as an ES module in a browser-like Node DOM harness.

    Catches runtime errors, console.error calls, missing/mismatched CURRENT exports,
    and broken '/' -> '/m/<hash>/' redirect logic without requiring a browser binary.
    """
    if isinstance(launcher_source, bytes):
        launcher_source = launcher_source.decode("utf-8")
    with tempfile.TemporaryDirectory(prefix="krill-mobile-runtime-") as tmp:
        tmp_dir = Path(tmp)
        (tmp_dir / "package.json").write_text('{"type":"module"}\n', encoding="utf-8")
        launcher_file = tmp_dir / "launcher.js"
        launcher_file.write_text(launcher_source, encoding="utf-8")
        for rel_name, raw in (extra_modules or {}).items():
            target = tmp_dir / rel_name.lstrip("/")
            target.parent.mkdir(parents=True, exist_ok=True)
            if isinstance(raw, bytes):
                target.write_bytes(raw)
            else:
                target.write_text(raw, encoding="utf-8")
        runner = tmp_dir / "_verify_runner.mjs"
        runner.write_text(LAUNCHER_RUNTIME_HARNESS, encoding="utf-8")
        result = subprocess.run(
            [node, str(runner), str(launcher_file), expected_hash, origin.rstrip("/")],
            capture_output=True,
            text=True,
            timeout=30,
        )
        if result.returncode != 0:
            detail = (result.stderr or result.stdout).strip()
            detail = detail.replace(str(launcher_file), label)
            raise VerificationError(f"{label}: launcher ESM runtime smoke failed:\n{detail}")
        raw_out = result.stdout.strip()
        if not raw_out:
            raise VerificationError(f"{label}: launcher ESM runtime smoke produced empty output")
        try:
            return json.loads(raw_out)
        except json.JSONDecodeError as error:
            raise VerificationError(
                f"{label}: launcher ESM runtime smoke returned invalid JSON: {raw_out!r}"
            ) from error


def _verify_browser_url(url, expected_hash, timeout_ms=15000):
    """Load root URL in headless Chromium via Playwright; assert redirect to /m/<hash>/ and 0 errors."""
    try:
        from playwright.sync_api import sync_playwright  # type: ignore[import-not-found]
    except ImportError:
        return "skipped"

    expected_path = f"/m/{expected_hash}/"
    console_errors = []
    page_errors = []
    failed_requests = []

    try:
        with sync_playwright() as p:
            browser = p.chromium.launch(headless=True)
            try:
                context = browser.new_context()
                page = context.new_page()
                page.on("console", lambda msg: console_errors.append(msg.text) if msg.type == "error" else None)
                page.on("pageerror", lambda err: page_errors.append(str(err)))
                page.on(
                    "response",
                    lambda res: failed_requests.append(f"{res.status} {res.url}")
                    if res.status >= 400 and expected_path in res.url
                    else None,
                )
                page.goto(url, wait_until="domcontentloaded", timeout=timeout_ms)
                page.wait_for_url(f"**{expected_path}**", timeout=timeout_ms)
                page.wait_for_load_state("networkidle", timeout=timeout_ms)
            finally:
                browser.close()
    except Exception as error:
        if "Executable doesn't exist" in str(error) or "playwright install" in str(error):
            return "skipped"
        raise VerificationError(f"headless browser verification failed for {url}: {error}") from error

    if page_errors:
        raise VerificationError(f"{url}: headless browser pageerror(s): {page_errors}")
    if console_errors:
        raise VerificationError(f"{url}: headless browser console.error(s): {console_errors}")
    if failed_requests:
        raise VerificationError(f"{url}: HTTP >=400 asset response(s): {failed_requests}")
    return "passed"


class _QuietStaticHandler(SimpleHTTPRequestHandler):
    extensions_map = {
        **SimpleHTTPRequestHandler.extensions_map,
        ".js": "application/javascript; charset=utf-8",
        ".mjs": "application/javascript; charset=utf-8",
        ".json": "application/json; charset=utf-8",
        ".svg": "image/svg+xml",
    }

    def log_message(self, format, *args):  # noqa: A002
        pass


def verify_browser_dist(dist_dir, expected_hash, browser="auto"):
    """Verify dist/ root redirect and console errors in headless Chromium when enabled."""
    if browser == "off":
        return "off"
    handler = partial(_QuietStaticHandler, directory=str(Path(dist_dir).resolve()))
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        status = _verify_browser_url(f"http://127.0.0.1:{port}/", expected_hash)
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)
    if browser == "require" and status == "skipped":
        raise VerificationError("headless browser verification required, but Playwright Chromium is unavailable")
    return status


def verify_browser_origin(origin, expected_hash, browser="auto"):
    """Verify live origin root redirect and console errors in headless Chromium when enabled."""
    if browser == "off":
        return "off"
    status = _verify_browser_url(origin.rstrip("/") + "/", expected_hash)
    if browser == "require" and status == "skipped":
        raise VerificationError("headless browser verification required, but Playwright Chromium is unavailable")
    return status


def verify_repo(root=ROOT, node="node"):
    """Verify all embedded mobile PWA assets in crates/krilld/src/mobile."""
    mobile_dir = Path(root) / "crates/krilld/src/mobile"
    assets_dir = mobile_dir / "assets"
    pwa_rs = mobile_dir / "pwa.rs"
    if not pwa_rs.is_file() or not assets_dir.is_dir():
        raise VerificationError(f"mobile assets not found under {mobile_dir}")

    listed = sorted(
        {name for name in PWA_INCLUDE_RE.findall(pwa_rs.read_text(encoding="utf-8")) if not name.endswith(".gz")}
    )
    if not listed:
        raise VerificationError(f"{pwa_rs}: no embedded assets found")

    checked_js = []
    for rel in listed:
        plain_path = assets_dir / rel
        gz_path = assets_dir / (rel + ".gz")
        if not plain_path.is_file():
            raise VerificationError(f"missing embedded mobile asset: {rel}")
        if not gz_path.is_file():
            raise VerificationError(f"missing gzipped mobile asset: {rel}.gz")
        raw = plain_path.read_bytes()
        try:
            gunzipped = gzip.decompress(gz_path.read_bytes())
        except OSError as error:
            raise VerificationError(f"corrupt gzip asset {rel}.gz: {error}") from error
        if gunzipped != raw:
            raise VerificationError(
                f"stale gzip asset {rel}.gz (plain={len(raw)}B, gunzip={len(gunzipped)}B)"
            )
        if rel.endswith(".js"):
            check_js_syntax(raw, f"assets/{rel}", module=False, node=node)
            checked_js.append(rel)

    disk_js = sorted(
        p.relative_to(assets_dir).as_posix()
        for p in assets_dir.rglob("*.js")
        if p.is_file()
    )
    unlisted_js = sorted(set(disk_js) - set(checked_js))
    if unlisted_js:
        raise VerificationError(f"JS asset(s) on disk not embedded in pwa.rs: {unlisted_js}")

    index_html = (assets_dir / "index.html").read_text(encoding="utf-8")
    meta_match = UPDATE_META_RE.search(index_html)
    if not meta_match:
        raise VerificationError("assets/index.html: missing <meta name=\"krill-update\">")
    meta_files = sorted(meta_match.group(1).split())
    if meta_files != listed:
        raise VerificationError(
            f"assets/index.html krill-update inventory mismatch: "
            f"only_meta={sorted(set(meta_files) - set(listed))} only_pwa={sorted(set(listed) - set(meta_files))}"
        )
    for src, is_module in extract_html_scripts(index_html):
        if is_module:
            raise VerificationError(f"assets/index.html: unexpected module script {src}")
        if src not in listed:
            raise VerificationError(f"assets/index.html: script {src} is not embedded in pwa.rs")

    manifest = json.loads((assets_dir / "manifest.json").read_text(encoding="utf-8"))
    if not manifest.get("start_url") or not manifest.get("scope"):
        raise VerificationError("assets/manifest.json: missing start_url or scope")

    sw_text = (assets_dir / "sw.js").read_text(encoding="utf-8")
    shell_match = SW_SHELL_RE.search(sw_text)
    if not shell_match:
        raise VerificationError("assets/sw.js: missing SHELL asset list")
    shell_entries = [item.strip().strip("'\"") for item in shell_match.group(1).split(",")]
    for entry in shell_entries:
        if entry == "/":
            continue
        rel = entry.lstrip("/")
        if rel not in listed:
            raise VerificationError(f"assets/sw.js: SHELL entry {entry} is not embedded in pwa.rs")

    return {"checked_js": checked_js, "assets": listed}


def verify_dist(dist_dir, expected_hash=None, node="node", browser="off"):
    """Verify a built Cloudflare Pages dist/ directory before deployment."""
    dist = Path(dist_dir)
    if not dist.is_dir():
        raise VerificationError(f"dist directory not found: {dist}")

    index_path = dist / "index.html"
    launcher_path = dist / "launcher.js"
    sw_path = dist / "sw.js"
    manifest_path = dist / "manifest.json"
    for required in (index_path, launcher_path, sw_path, manifest_path):
        if not required.is_file():
            raise VerificationError(f"dist missing required root file: {required.name}")

    index_html = index_path.read_text(encoding="utf-8")
    root_scripts = extract_html_scripts(index_html)
    if not any(src.lstrip("/") == "launcher.js" and is_mod for src, is_mod in root_scripts):
        raise VerificationError("dist/index.html must load /launcher.js as type=\"module\"")

    checked = []
    extra_modules = {}
    for name in ESM_ROOT_FILES:
        path = dist / name
        if path.is_file():
            raw = path.read_bytes()
            check_js_syntax(raw, f"dist/{name}", module=True, node=node)
            checked.append(name)
            if name != "launcher.js":
                extra_modules[name] = raw
    for name in CLASSIC_ROOT_FILES:
        path = dist / name
        if path.is_file():
            raw = path.read_bytes()
            check_js_syntax(raw, f"dist/{name}", module=False, node=node)
            if name == "sw.js":
                verify_sw_cache_invalidation(raw, f"dist/{name}")
            checked.append(name)

    launcher_text = launcher_path.read_text(encoding="utf-8")
    current_match = CURRENT_RE.search(launcher_text)
    if not current_match:
        raise VerificationError("dist/launcher.js: CURRENT must contain a 16-hex PWA hash")
    current_hash = current_match.group(1)
    if expected_hash is not None:
        if not HASH_RE.fullmatch(expected_hash):
            raise VerificationError(f"invalid expected hash: {expected_hash}")
        if current_hash != expected_hash:
            raise VerificationError(
                f"dist/launcher.js CURRENT={current_hash} does not match expected {expected_hash}"
            )

    json.loads(manifest_path.read_text(encoding="utf-8"))

    target_hash = expected_hash or current_hash
    version_dir = dist / "m" / target_hash
    if not version_dir.is_dir():
        raise VerificationError(f"dist missing versioned PWA directory: m/{target_hash}/")
    for req_name in ("index.html", "manifest.json"):
        if not (version_dir / req_name).is_file():
            raise VerificationError(f"dist/m/{target_hash}/ missing {req_name}")
    json.loads((version_dir / "manifest.json").read_text(encoding="utf-8"))

    version_js = sorted(p for p in version_dir.rglob("*.js") if p.is_file())
    if not version_js:
        raise VerificationError(f"dist/m/{target_hash}/ contains no JS files")
    for path in version_js:
        rel = path.relative_to(dist).as_posix()
        check_js_syntax(path.read_bytes(), f"dist/{rel}", module=False, node=node)
        checked.append(rel)

    runtime = verify_launcher_runtime(
        launcher_text,
        target_hash,
        "dist/launcher.js",
        extra_modules=extra_modules,
        node=node,
    )
    browser_status = verify_browser_dist(dist, target_hash, browser=browser)

    return {
        "current_hash": current_hash,
        "checked_js": checked,
        "runtime": runtime,
        "browser": browser_status,
    }


def default_fetch_with_headers(url, timeout=15):
    request = urllib.request.Request(
        url,
        headers={
            "User-Agent": "krill-mobile-verify/1.0",
            "Cache-Control": "no-cache",
        },
    )
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            headers = {k.lower(): v for k, v in response.headers.items()}
            return response.status, response.read(), headers
    except urllib.error.HTTPError as error:
        try:
            headers = {k.lower(): v for k, v in error.headers.items()} if error.headers else {}
            return error.code, error.read(), headers
        finally:
            error.close()


def default_fetch(url, timeout=15):
    status, body, _ = default_fetch_with_headers(url, timeout=timeout)
    return status, body


def verify_origin(origin, asset_hash, fetch=default_fetch, node="node", browser="off"):
    """Verify a deployed mobile Pages origin (root launcher + /m/<hash>/ assets + live redirect)."""
    if not HASH_RE.fullmatch(asset_hash):
        raise VerificationError(f"invalid mobile asset hash: {asset_hash}")
    base = origin.rstrip("/")

    def fetch_one(path):
        if fetch is default_fetch:
            return default_fetch_with_headers(base + path)
        status, body = fetch(base + path)
        return status, body, {}

    def get_required(path, forbid_immutable=False):
        status, body, headers = fetch_one(path)
        if status != 200:
            raise VerificationError(f"{base}{path}: expected HTTP 200, got {status}")
        cache_control = headers.get("cache-control", "").lower()
        if forbid_immutable and "immutable" in cache_control:
            raise VerificationError(
                f"{base}{path}: mutable launcher/SW asset must not set Cache-Control: immutable ({cache_control!r})"
            )
        return body

    root_html = get_required("/", forbid_immutable=True).decode("utf-8")
    root_scripts = extract_html_scripts(root_html)
    if not any(src.lstrip("/") == "launcher.js" and is_mod for src, is_mod in root_scripts):
        raise VerificationError(f"{base}/: index.html must load /launcher.js as type=\"module\"")

    checked = []
    extra_modules = {}
    launcher_bytes = get_required("/launcher.js", forbid_immutable=True)
    check_js_syntax(launcher_bytes, f"{base}/launcher.js", module=True, node=node)
    checked.append("/launcher.js")

    sw_bytes = get_required("/sw.js", forbid_immutable=True)
    check_js_syntax(sw_bytes, f"{base}/sw.js", module=False, node=node)
    verify_sw_cache_invalidation(sw_bytes, f"{base}/sw.js")
    checked.append("/sw.js")

    json.loads(get_required("/manifest.json").decode("utf-8"))

    for optional_esm in ("/ui-release.js", "/ui-release-manifest.js"):
        status, body, _ = fetch_one(optional_esm)
        if status == 200:
            check_js_syntax(body, base + optional_esm, module=True, node=node)
            checked.append(optional_esm)
            extra_modules[optional_esm.lstrip("/")] = body
        elif status != 404:
            raise VerificationError(f"{base}{optional_esm}: unexpected HTTP {status}")

    prefix = f"/m/{asset_hash}/"
    json.loads(get_required(prefix + "manifest.json").decode("utf-8"))
    pwa_html = get_required(prefix).decode("utf-8")
    pwa_scripts = extract_html_scripts(pwa_html)
    if not pwa_scripts:
        raise VerificationError(f"{base}{prefix}: no <script src> tags found")
    seen_paths = set()
    for src, is_module in pwa_scripts:
        script_path = prefix + src.lstrip("/")
        if script_path in seen_paths:
            continue
        seen_paths.add(script_path)
        body = get_required(script_path)
        check_js_syntax(body, base + script_path, module=is_module, node=node)
        checked.append(script_path)

    meta_match = UPDATE_META_RE.search(pwa_html)
    if meta_match:
        for rel in sorted(meta_match.group(1).split()):
            if ".." in rel or rel.startswith("/"):
                raise VerificationError(f"{base}{prefix}: invalid krill-update asset path: {rel!r}")
            if not rel.endswith(".js"):
                continue
            script_path = prefix + rel
            if script_path in seen_paths:
                continue
            seen_paths.add(script_path)
            body = get_required(script_path)
            check_js_syntax(body, base + script_path, module=False, node=node)
            checked.append(script_path)

    runtime = verify_launcher_runtime(
        launcher_bytes,
        asset_hash,
        f"{base}/launcher.js",
        origin=base,
        extra_modules=extra_modules,
        node=node,
    )
    browser_status = verify_browser_origin(base, asset_hash, browser=browser)

    return {
        "origin": base,
        "hash": asset_hash,
        "checked_js": checked,
        "runtime": runtime,
        "browser": browser_status,
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="mode", required=True)

    repo_p = sub.add_parser("repo", help="Verify crates/krilld/src/mobile/assets in this repository")
    repo_p.add_argument("--root", type=Path, default=ROOT)

    cloud_p = sub.add_parser("cloud", help="Inspect external cloud/mobile build.mjs and sw.js before building")
    cloud_p.add_argument("cloud_dir", type=Path)

    default_browser = os.environ.get("KRILL_MOBILE_VERIFY_BROWSER", "auto")
    if default_browser not in ("auto", "require", "off"):
        default_browser = "auto"

    dist_p = sub.add_parser("dist", help="Verify a built cloud/mobile/dist directory before deploy")
    dist_p.add_argument("dist_dir", type=Path)
    dist_p.add_argument("--expected-hash")
    dist_p.add_argument(
        "--browser",
        choices=("auto", "require", "off"),
        default=default_browser,
        help="Run headless Chromium '/' -> '/m/<hash>/' redirect & console-error check (default: auto)",
    )

    origin_p = sub.add_parser("origin", help="Verify a live mobile Pages origin")
    origin_p.add_argument("--origin", default="https://krill-mobile.pages.dev")
    origin_p.add_argument("--hash", required=True)
    origin_p.add_argument(
        "--browser",
        choices=("auto", "require", "off"),
        default=default_browser,
        help="Run headless Chromium '/' -> '/m/<hash>/' redirect & console-error check (default: auto)",
    )

    args = parser.parse_args(argv)
    try:
        if args.mode == "repo":
            result = verify_repo(args.root)
            print(f"mobile-js-verify repo OK: {len(result['checked_js'])} JS assets verified")
        elif args.mode == "cloud":
            result = verify_cloud_dir(args.cloud_dir)
            print(f"mobile-js-verify cloud OK: {result['build_mjs']} + {result['sw_js']} verified")
        elif args.mode == "dist":
            result = verify_dist(args.dist_dir, expected_hash=args.expected_hash, browser=args.browser)
            print(
                f"mobile-js-verify dist OK: current={result['current_hash']}, "
                f"{len(result['checked_js'])} JS assets verified, "
                f"redirect={result['runtime']['redirected'][0]}, browser={result['browser']}"
            )
        else:
            result = verify_origin(args.origin, args.hash, browser=args.browser)
            print(
                f"mobile-js-verify origin OK: {result['origin']} ({result['hash']}), "
                f"{len(result['checked_js'])} JS assets verified, "
                f"redirect={result['runtime']['redirected'][0]}, browser={result['browser']}"
            )
    except VerificationError as error:
        print(f"mobile-js-verify FAILED: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
