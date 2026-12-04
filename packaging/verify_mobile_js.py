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
import gzip
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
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


def verify_dist(dist_dir, expected_hash=None, node="node"):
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
    for name in ESM_ROOT_FILES:
        path = dist / name
        if path.is_file():
            check_js_syntax(path.read_bytes(), f"dist/{name}", module=True, node=node)
            checked.append(name)
    for name in CLASSIC_ROOT_FILES:
        path = dist / name
        if path.is_file():
            check_js_syntax(path.read_bytes(), f"dist/{name}", module=False, node=node)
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

    return {"current_hash": current_hash, "checked_js": checked}


def default_fetch(url, timeout=15):
    request = urllib.request.Request(
        url,
        headers={
            "User-Agent": "krill-mobile-verify/1.0",
            "Cache-Control": "no-cache",
        },
    )
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as error:
        try:
            return error.code, error.read()
        finally:
            error.close()


def verify_origin(origin, asset_hash, fetch=default_fetch, node="node"):
    """Verify a deployed mobile Pages origin (root launcher + /m/<hash>/ assets)."""
    if not HASH_RE.fullmatch(asset_hash):
        raise VerificationError(f"invalid mobile asset hash: {asset_hash}")
    base = origin.rstrip("/")

    def get_required(path):
        status, body = fetch(base + path)
        if status != 200:
            raise VerificationError(f"{base}{path}: expected HTTP 200, got {status}")
        return body

    root_html = get_required("/").decode("utf-8")
    root_scripts = extract_html_scripts(root_html)
    if not any(src.lstrip("/") == "launcher.js" and is_mod for src, is_mod in root_scripts):
        raise VerificationError(f"{base}/: index.html must load /launcher.js as type=\"module\"")

    checked = []
    launcher_bytes = get_required("/launcher.js")
    check_js_syntax(launcher_bytes, f"{base}/launcher.js", module=True, node=node)
    checked.append("/launcher.js")

    sw_bytes = get_required("/sw.js")
    check_js_syntax(sw_bytes, f"{base}/sw.js", module=False, node=node)
    checked.append("/sw.js")

    json.loads(get_required("/manifest.json").decode("utf-8"))

    for optional_esm in ("/ui-release.js", "/ui-release-manifest.js"):
        status, body = fetch(base + optional_esm)
        if status == 200:
            check_js_syntax(body, base + optional_esm, module=True, node=node)
            checked.append(optional_esm)
        elif status != 404:
            raise VerificationError(f"{base}{optional_esm}: unexpected HTTP {status}")

    prefix = f"/m/{asset_hash}/"
    json.loads(get_required(prefix + "manifest.json").decode("utf-8"))
    pwa_html = get_required(prefix).decode("utf-8")
    pwa_scripts = extract_html_scripts(pwa_html)
    if not pwa_scripts:
        raise VerificationError(f"{base}{prefix}: no <script src> tags found")
    for src, is_module in pwa_scripts:
        script_path = prefix + src.lstrip("/")
        body = get_required(script_path)
        check_js_syntax(body, base + script_path, module=is_module, node=node)
        checked.append(script_path)

    return {"origin": base, "hash": asset_hash, "checked_js": checked}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="mode", required=True)

    repo_p = sub.add_parser("repo", help="Verify crates/krilld/src/mobile/assets in this repository")
    repo_p.add_argument("--root", type=Path, default=ROOT)

    dist_p = sub.add_parser("dist", help="Verify a built cloud/mobile/dist directory before deploy")
    dist_p.add_argument("dist_dir", type=Path)
    dist_p.add_argument("--expected-hash")

    origin_p = sub.add_parser("origin", help="Verify a live mobile Pages origin")
    origin_p.add_argument("--origin", default="https://krill-mobile.pages.dev")
    origin_p.add_argument("--hash", required=True)

    args = parser.parse_args(argv)
    try:
        if args.mode == "repo":
            result = verify_repo(args.root)
            print(f"mobile-js-verify repo OK: {len(result['checked_js'])} JS assets verified")
        elif args.mode == "dist":
            result = verify_dist(args.dist_dir, expected_hash=args.expected_hash)
            print(
                f"mobile-js-verify dist OK: current={result['current_hash']}, "
                f"{len(result['checked_js'])} JS assets verified"
            )
        else:
            result = verify_origin(args.origin, args.hash)
            print(
                f"mobile-js-verify origin OK: {result['origin']} ({result['hash']}), "
                f"{len(result['checked_js'])} JS assets verified"
            )
    except VerificationError as error:
        print(f"mobile-js-verify FAILED: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
