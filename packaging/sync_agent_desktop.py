#!/usr/bin/env python3
"""Check and deterministically sync pinned vercel-labs/agent-desktop releases into Rust source."""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import hashlib
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import sys
import tarfile
import tempfile
from typing import Any, Callable, Mapping, Optional, Sequence
import urllib.error
import urllib.request

REPO = "vercel-labs/agent-desktop"
DEFAULT_SOURCE = (
    Path(__file__).resolve().parent.parent
    / "crates/krill-proto/src/orchestration/agent_desktop.rs"
)
MAX_ARCHIVE_BYTES = 16 * 1024 * 1024
MAX_CHECKSUMS_BYTES = 1024 * 1024
USER_AGENT = "krill-sync-agent-desktop"

SEMVER_RE = re.compile(r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$")
REPO_RE = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$")
VERSION_CONST_RE = re.compile(
    r'^(pub const AGENT_DESKTOP_VERSION: &str = )"([^"]+)";$', re.MULTILINE
)
TAG_CONST_RE = re.compile(
    r'^(pub const AGENT_DESKTOP_TAG: &str = )"([^"]+)";$', re.MULTILINE
)
PINNED_ASSETS_RE = re.compile(
    r"^pub const PINNED_ASSETS: &\[AgentDesktopAsset\] = &\[\n.*?^\];",
    re.MULTILINE | re.DOTALL,
)
CHECKSUM_LINE_RE = re.compile(r"^([0-9a-fA-F]{64})\s+(\S+)$")


@dataclass(frozen=True)
class TargetSpec:
    variant: str
    triple: str
    main_binary: str
    colocated_helper: Optional[str]

    def archive_name(self, version: str) -> str:
        return f"agent-desktop-v{version}-{self.triple}.tar.gz"

    def download_url(self, version: str, repo: str = REPO) -> str:
        return (
            f"https://github.com/{repo}/releases/download/"
            f"v{version}/{self.archive_name(version)}"
        )


TARGETS: tuple[TargetSpec, ...] = (
    TargetSpec(
        "MacosArm64",
        "aarch64-apple-darwin",
        "agent-desktop",
        "agent-desktop-macos-helper",
    ),
    TargetSpec(
        "MacosX64",
        "x86_64-apple-darwin",
        "agent-desktop",
        "agent-desktop-macos-helper",
    ),
    TargetSpec(
        "LinuxArm64",
        "aarch64-unknown-linux-gnu",
        "agent-desktop",
        "agent-desktop-linux-clipboard-owner",
    ),
    TargetSpec(
        "LinuxX64",
        "x86_64-unknown-linux-gnu",
        "agent-desktop",
        "agent-desktop-linux-clipboard-owner",
    ),
    TargetSpec(
        "WindowsArm64",
        "aarch64-pc-windows-msvc",
        "agent-desktop.exe",
        None,
    ),
    TargetSpec(
        "WindowsX64",
        "x86_64-pc-windows-msvc",
        "agent-desktop.exe",
        None,
    ),
)


@dataclass(frozen=True)
class ReleaseInfo:
    version: str
    tag: str
    release_url: str
    assets: dict[str, str]


def parse_semver(raw: str) -> tuple[int, int, int]:
    """Parse a strict stable semver string (X.Y.Z); reject prereleases, metadata, and leading zeros."""
    trimmed = raw.strip()
    match = SEMVER_RE.fullmatch(trimmed)
    if not match:
        raise ValueError(f"invalid stable semver version: {raw!r}")
    return int(match.group(1)), int(match.group(2)), int(match.group(3))


def normalize_version(raw: str, *, allow_v_prefix: bool = True) -> str:
    """Validate a stable version string, optionally stripping a single leading 'v'."""
    trimmed = raw.strip()
    if allow_v_prefix and trimmed.startswith("v"):
        trimmed = trimmed[1:]
    parse_semver(trimmed)
    return trimmed


def parse_release_tag(tag: str) -> str:
    """Parse a GitHub release tag of the exact form vX.Y.Z and return X.Y.Z."""
    trimmed = tag.strip()
    if not trimmed.startswith("v"):
        raise ValueError(f"release tag must start with 'v': {tag!r}")
    return normalize_version(trimmed[1:], allow_v_prefix=False)


def validate_stable_release(
    data: Mapping[str, Any],
    *,
    expected_tag: Optional[str] = None,
    repo: str = REPO,
) -> ReleaseInfo:
    """Validate that a GitHub release object is a published, non-prerelease vX.Y.Z release."""
    if not isinstance(data, Mapping):
        raise ValueError("release payload must be a JSON object")
    if data.get("draft"):
        raise ValueError("release is a draft")
    if data.get("prerelease"):
        raise ValueError("release is a prerelease")
    tag_name = data.get("tag_name")
    if not isinstance(tag_name, str):
        raise ValueError("release is missing string tag_name")
    version = parse_release_tag(tag_name)
    tag = f"v{version}"
    if expected_tag is not None and tag != expected_tag:
        raise ValueError(f"release tag mismatch: expected {expected_tag}, got {tag}")
    html_url = data.get("html_url")
    release_url = (
        html_url
        if isinstance(html_url, str) and html_url.strip()
        else f"https://github.com/{repo}/releases/tag/{tag}"
    )
    assets: dict[str, str] = {}
    raw_assets = data.get("assets") or []
    if isinstance(raw_assets, list):
        for item in raw_assets:
            if not isinstance(item, Mapping):
                continue
            name = item.get("name")
            url = item.get("browser_download_url")
            if isinstance(name, str) and isinstance(url, str) and name and url:
                assets[name] = url
    return ReleaseInfo(version=version, tag=tag, release_url=release_url, assets=assets)


def select_latest_stable_release(
    releases: Sequence[Mapping[str, Any]],
    *,
    repo: str = REPO,
) -> ReleaseInfo:
    """Pick the highest stable semver release from a GitHub releases list."""
    candidates: list[ReleaseInfo] = []
    for item in releases:
        try:
            candidates.append(validate_stable_release(item, repo=repo))
        except ValueError:
            continue
    if not candidates:
        raise ValueError(f"no stable vX.Y.Z release found for {repo}")
    return max(candidates, key=lambda rel: parse_semver(rel.version))


def _github_token() -> Optional[str]:
    token = os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN") or ""
    token = token.strip()
    return token or None


def github_api_get_json(
    endpoint: str,
    *,
    token: Optional[str] = None,
    timeout: int = 30,
) -> Any:
    """Read a GitHub REST endpoint via urllib (with token when present), falling back to `gh api`."""
    clean_endpoint = endpoint.lstrip("/")
    url = f"https://api.github.com/{clean_endpoint}"
    headers = {
        "Accept": "application/vnd.github+json",
        "X-GitHub-Api-Version": "2022-11-28",
        "User-Agent": USER_AGENT,
    }
    resolved_token = _github_token() if token is None else token
    if resolved_token:
        headers["Authorization"] = f"Bearer {resolved_token}"
    request = urllib.request.Request(url, headers=headers)
    urllib_error: Optional[Exception] = None
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            body = response.read(4 * 1024 * 1024 + 1)
            if len(body) > 4 * 1024 * 1024:
                raise RuntimeError(f"GitHub API response exceeded size cap: {clean_endpoint}")
            return json.loads(body.decode("utf-8"))
    except (urllib.error.URLError, OSError, TimeoutError, json.JSONDecodeError) as error:
        urllib_error = error

    try:
        result = subprocess.run(
            ["gh", "api", clean_endpoint],
            capture_output=True,
            text=True,
            timeout=max(timeout, 60),
        )
    except (OSError, subprocess.SubprocessError) as gh_error:
        raise RuntimeError(
            f"GitHub API request failed ({clean_endpoint}): {urllib_error}; "
            f"`gh api` fallback failed: {gh_error}"
        ) from gh_error
    if result.returncode != 0:
        raise RuntimeError(
            f"GitHub API request failed ({clean_endpoint}): {urllib_error}; "
            f"`gh api` fallback exited {result.returncode}: {result.stderr.strip()}"
        )
    try:
        return json.loads(result.stdout)
    except json.JSONDecodeError as error:
        raise RuntimeError(f"`gh api {clean_endpoint}` returned invalid JSON: {error}") from error


def fetch_release(
    repo: str = REPO,
    version: Optional[str] = None,
    *,
    api_get: Callable[[str], Any] = github_api_get_json,
) -> ReleaseInfo:
    """Fetch either a specific stable release or the latest stable release from GitHub."""
    if not REPO_RE.fullmatch(repo):
        raise ValueError(f"invalid GitHub repository: {repo!r}")
    if version is not None:
        normalized = normalize_version(version, allow_v_prefix=True)
        tag = f"v{normalized}"
        payload = api_get(f"repos/{repo}/releases/tags/{tag}")
        return validate_stable_release(payload, expected_tag=tag, repo=repo)

    latest_error: Optional[Exception] = None
    try:
        payload = api_get(f"repos/{repo}/releases/latest")
        return validate_stable_release(payload, repo=repo)
    except (ValueError, RuntimeError) as error:
        latest_error = error

    releases = api_get(f"repos/{repo}/releases?per_page=30")
    if not isinstance(releases, list):
        raise RuntimeError(
            f"failed to resolve latest stable release for {repo}: {latest_error}"
        )
    return select_latest_stable_release(releases, repo=repo)


def _read_bounded_stream(stream: Any, max_bytes: int, label: str) -> bytes:
    chunks: list[bytes] = []
    total = 0
    while True:
        chunk = stream.read(65536)
        if not chunk:
            break
        total += len(chunk)
        if total > max_bytes:
            raise ValueError(f"{label} exceeds size limit of {max_bytes} bytes")
        chunks.append(chunk)
    return b"".join(chunks)


def download_bytes(
    url: str,
    *,
    max_bytes: int,
    timeout: int = 60,
    gh_fallback: Optional[tuple[str, str, str]] = None,
) -> bytes:
    """Download an HTTPS asset with a hard byte cap, falling back to `gh release download` on transport error."""
    if not url.startswith("https://"):
        raise ValueError(f"refusing non-HTTPS download URL: {url!r}")
    request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    urllib_error: Optional[Exception] = None
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            return _read_bounded_stream(response, max_bytes, url)
    except ValueError:
        raise
    except (urllib.error.URLError, OSError, TimeoutError) as error:
        urllib_error = error

    if gh_fallback is None:
        raise RuntimeError(f"failed to download {url}: {urllib_error}") from urllib_error

    repo, tag, asset_name = gh_fallback
    with tempfile.TemporaryDirectory(prefix="krill-sync-ad-") as tmp_dir:
        out_path = Path(tmp_dir) / asset_name
        try:
            result = subprocess.run(
                [
                    "gh",
                    "release",
                    "download",
                    tag,
                    "--repo",
                    repo,
                    "--pattern",
                    asset_name,
                    "--output",
                    str(out_path),
                ],
                capture_output=True,
                text=True,
                timeout=max(timeout, 120),
            )
        except (OSError, subprocess.SubprocessError) as gh_error:
            raise RuntimeError(
                f"failed to download {url}: {urllib_error}; "
                f"`gh release download` failed: {gh_error}"
            ) from gh_error
        if result.returncode != 0 or not out_path.is_file():
            raise RuntimeError(
                f"failed to download {url}: {urllib_error}; "
                f"`gh release download` exited {result.returncode}: {result.stderr.strip()}"
            )
        with out_path.open("rb") as handle:
            return _read_bounded_stream(handle, max_bytes, asset_name)


def parse_checksums(
    text: str,
    version: str,
    targets: Sequence[TargetSpec] = TARGETS,
) -> dict[str, str]:
    """Parse checksums.txt (LF/CRLF, optional '*' prefix), excluding -ffi- assets, requiring all targets."""
    normalized = normalize_version(version, allow_v_prefix=True)
    expected_by_name = {target.archive_name(normalized): target.triple for target in targets}
    found: dict[str, str] = {}

    for line_no, raw_line in enumerate(text.splitlines(), start=1):
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        match = CHECKSUM_LINE_RE.fullmatch(line)
        if not match:
            raise ValueError(f"malformed checksum line {line_no}: {raw_line!r}")
        digest = match.group(1).lower()
        name = match.group(2)
        if name.startswith("*"):
            name = name[1:]
        while name.startswith("./"):
            name = name[2:]
        if "-ffi-" in name:
            continue
        triple = expected_by_name.get(name)
        if triple is None:
            continue
        existing = found.get(triple)
        if existing is not None and existing != digest:
            raise ValueError(f"conflicting SHA-256 entries for {name}")
        found[triple] = digest

    missing = [target.triple for target in targets if target.triple not in found]
    if missing:
        raise ValueError(
            f"checksums.txt for v{normalized} is missing required target(s): {', '.join(missing)}"
        )
    return {target.triple: found[target.triple] for target in targets}


def _normalize_tar_member_path(name: str) -> PurePosixPath:
    if name.startswith("/"):
        raise ValueError(f"unsafe absolute tar member path: {name!r}")
    stripped = name
    while stripped.startswith("./"):
        stripped = stripped[2:]
    path = PurePosixPath(stripped)
    if ".." in path.parts:
        raise ValueError(f"unsafe parent-traversal tar member path: {name!r}")
    return path


def verify_archive_bytes(
    data: bytes,
    target: TargetSpec,
    expected_sha256: str,
    *,
    max_bytes: int = MAX_ARCHIVE_BYTES,
) -> None:
    """Verify archive size cap, SHA-256 digest, and expected top-level binary/helper members."""
    if len(data) > max_bytes:
        raise ValueError(
            f"{target.triple} archive size {len(data)} exceeds limit {max_bytes}"
        )
    actual_sha = hashlib.sha256(data).hexdigest()
    expected = expected_sha256.strip().lower()
    if actual_sha != expected:
        raise ValueError(
            f"{target.triple} archive SHA-256 mismatch: expected {expected}, got {actual_sha}"
        )

    regular_top_files: set[str] = set()
    non_regular_top: dict[str, str] = {}
    try:
        with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
            for member in archive.getmembers():
                path = _normalize_tar_member_path(member.name)
                if len(path.parts) != 1:
                    continue
                leaf = path.parts[0]
                if member.isfile():
                    if member.size <= 0:
                        non_regular_top[leaf] = "empty file"
                    else:
                        regular_top_files.add(leaf)
                else:
                    non_regular_top[leaf] = f"non-regular member (type={member.type!r})"
    except (tarfile.TarError, EOFError, OSError) as error:
        raise ValueError(f"{target.triple} archive is not a valid .tar.gz: {error}") from error

    required = [target.main_binary]
    if target.colocated_helper is not None:
        required.append(target.colocated_helper)
    for filename in required:
        if filename not in regular_top_files:
            detail = non_regular_top.get(filename, "missing")
            raise ValueError(
                f"{target.triple} archive validation failed for {filename}: {detail}"
            )


def read_current_version(source_text: str) -> str:
    """Extract AGENT_DESKTOP_VERSION from agent_desktop.rs."""
    matches = VERSION_CONST_RE.findall(source_text)
    if len(matches) != 1:
        raise ValueError(
            f"expected exactly one AGENT_DESKTOP_VERSION constant, found {len(matches)}"
        )
    version = matches[0][1]
    parse_semver(version)
    return version


def format_sha256_bytes(hex_digest: str) -> str:
    """Format a 64-char SHA-256 hex digest into rustfmt's 14/14/4 byte literal rows."""
    cleaned = hex_digest.strip().lower()
    if not re.fullmatch(r"[0-9a-f]{64}", cleaned):
        raise ValueError(f"invalid SHA-256 hex digest: {hex_digest!r}")
    raw = bytes.fromhex(cleaned)
    rows: list[str] = []
    for start in range(0, len(raw), 14):
        chunk = raw[start : start + 14]
        rows.append("            " + ", ".join(f"0x{byte:02x}" for byte in chunk) + ",")
    return "\n".join(rows)


def _render_asset_entry(
    target: TargetSpec,
    version: str,
    sha256_hex: str,
    *,
    repo: str = REPO,
) -> str:
    helper_expr = (
        f'Some("{target.colocated_helper}")' if target.colocated_helper is not None else "None"
    )
    archive_name = target.archive_name(version)
    url = target.download_url(version, repo=repo)
    sha_lower = sha256_hex.strip().lower()
    sha_rows = format_sha256_bytes(sha_lower)
    return (
        "    AgentDesktopAsset {\n"
        f"        target: AgentDesktopTarget::{target.variant},\n"
        "        version: AGENT_DESKTOP_VERSION,\n"
        f'        archive_name: "{archive_name}",\n'
        f'        url: "{url}",\n'
        f'        sha256_hex: "{sha_lower}",\n'
        "        sha256_bytes: [\n"
        f"{sha_rows}\n"
        "        ],\n"
        f'        main_binary: "{target.main_binary}",\n'
        f"        colocated_helper: {helper_expr},\n"
        "    },"
    )


def render_pinned_assets(
    version: str,
    checksums: Mapping[str, str],
    *,
    repo: str = REPO,
    targets: Sequence[TargetSpec] = TARGETS,
) -> str:
    """Render the full rustfmt-compatible PINNED_ASSETS constant."""
    normalized = normalize_version(version, allow_v_prefix=True)
    entries = [
        _render_asset_entry(target, normalized, checksums[target.triple], repo=repo)
        for target in targets
    ]
    return (
        "pub const PINNED_ASSETS: &[AgentDesktopAsset] = &[\n"
        + "\n".join(entries)
        + "\n];"
    )


def update_source_text(
    source_text: str,
    version: str,
    checksums: Mapping[str, str],
    *,
    repo: str = REPO,
    allow_downgrade: bool = False,
    targets: Sequence[TargetSpec] = TARGETS,
) -> tuple[str, bool, list[str]]:
    """Return (updated_source, changed, updated_targets) for agent_desktop.rs."""
    current_version = read_current_version(source_text)
    target_version = normalize_version(version, allow_v_prefix=True)
    if parse_semver(target_version) < parse_semver(current_version) and not allow_downgrade:
        raise ValueError(
            f"refusing downgrade from {current_version} to {target_version} "
            "(pass --allow-downgrade to override)"
        )

    missing = [target.triple for target in targets if target.triple not in checksums]
    if missing:
        raise ValueError(f"missing checksums for target(s): {', '.join(missing)}")

    pinned_matches = list(PINNED_ASSETS_RE.finditer(source_text))
    if len(pinned_matches) != 1:
        raise ValueError(
            f"expected exactly one PINNED_ASSETS block, found {len(pinned_matches)}"
        )
    old_pinned_block = pinned_matches[0].group(0)
    updated_targets = [
        target.triple
        for target in targets
        if _render_asset_entry(target, target_version, checksums[target.triple], repo=repo)
        not in old_pinned_block
    ]

    new_text, version_count = VERSION_CONST_RE.subn(
        rf'\g<1>"{target_version}";', source_text, count=0
    )
    if version_count != 1:
        raise ValueError(f"expected 1 AGENT_DESKTOP_VERSION replacement, got {version_count}")

    new_text, tag_count = TAG_CONST_RE.subn(
        rf'\g<1>"v{target_version}";', new_text, count=0
    )
    if tag_count != 1:
        raise ValueError(f"expected 1 AGENT_DESKTOP_TAG replacement, got {tag_count}")

    new_pinned = render_pinned_assets(target_version, checksums, repo=repo, targets=targets)
    new_text, pinned_count = PINNED_ASSETS_RE.subn(lambda _: new_pinned, new_text, count=0)
    if pinned_count != 1:
        raise ValueError(f"expected 1 PINNED_ASSETS replacement, got {pinned_count}")

    changed = new_text != source_text
    if not changed:
        updated_targets = []
    return new_text, changed, updated_targets


def check_sync(
    source_path: Path,
    *,
    repo: str = REPO,
    version: Optional[str] = None,
    api_get: Callable[[str], Any] = github_api_get_json,
) -> dict[str, Any]:
    """Compare current pinned version in source_path against target/latest GitHub release."""
    current_version = read_current_version(source_path.read_text(encoding="utf-8"))
    release = fetch_release(repo=repo, version=version, api_get=api_get)
    current_sem = parse_semver(current_version)
    latest_sem = parse_semver(release.version)
    return {
        "current_version": current_version,
        "latest_version": release.version,
        "up_to_date": current_sem >= latest_sem,
        "update_available": latest_sem > current_sem,
        "release_url": release.release_url,
    }


def apply_sync(
    source_path: Path,
    *,
    repo: str = REPO,
    version: Optional[str] = None,
    allow_downgrade: bool = False,
    verify_archives: bool = True,
    max_archive_bytes: int = MAX_ARCHIVE_BYTES,
    api_get: Callable[[str], Any] = github_api_get_json,
    downloader: Optional[Callable[..., bytes]] = None,
) -> dict[str, Any]:
    """Fetch checksums (and optionally verify all 6 release archives) and update source_path."""
    source_text = source_path.read_text(encoding="utf-8")
    current_version = read_current_version(source_text)
    release = fetch_release(repo=repo, version=version, api_get=api_get)
    if (
        parse_semver(release.version) < parse_semver(current_version)
        and not allow_downgrade
    ):
        raise ValueError(
            f"refusing downgrade from {current_version} to {release.version} "
            "(pass --allow-downgrade to override)"
        )

    fetch_bytes = downloader or download_bytes
    checksums_url = release.assets.get(
        "checksums.txt",
        f"https://github.com/{repo}/releases/download/{release.tag}/checksums.txt",
    )
    checksums_bytes = fetch_bytes(
        checksums_url,
        max_bytes=MAX_CHECKSUMS_BYTES,
        gh_fallback=(repo, release.tag, "checksums.txt"),
    )
    checksums_text = checksums_bytes.decode("utf-8")
    checksums = parse_checksums(checksums_text, release.version)

    if verify_archives:
        for target in TARGETS:
            archive_name = target.archive_name(release.version)
            archive_url = release.assets.get(
                archive_name,
                target.download_url(release.version, repo=repo),
            )
            archive_bytes = fetch_bytes(
                archive_url,
                max_bytes=max_archive_bytes,
                gh_fallback=(repo, release.tag, archive_name),
            )
            verify_archive_bytes(
                archive_bytes,
                target,
                checksums[target.triple],
                max_bytes=max_archive_bytes,
            )

    new_text, changed, updated_targets = update_source_text(
        source_text,
        release.version,
        checksums,
        repo=repo,
        allow_downgrade=allow_downgrade,
    )
    if changed:
        with source_path.open("w", encoding="utf-8", newline="\n") as handle:
            handle.write(new_text)

    return {
        "changed": changed,
        "current_version": current_version,
        "latest_version": release.version,
        "tag": release.tag,
        "release_url": release.release_url,
        "verified_archives": verify_archives,
        "updated_targets": updated_targets,
        "source": str(source_path),
    }


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--check",
        action="store_true",
        help="compare current pinned version against latest stable release (default)",
    )
    mode.add_argument(
        "--apply",
        action="store_true",
        help="fetch checksums, verify archives, and update agent_desktop.rs",
    )
    parser.add_argument(
        "--source",
        type=Path,
        default=DEFAULT_SOURCE,
        help="path to agent_desktop.rs (default: %(default)s)",
    )
    parser.add_argument(
        "--repo",
        default=REPO,
        help="GitHub repository owner/name (default: %(default)s)",
    )
    parser.add_argument(
        "--version",
        help="specific stable release version X.Y.Z (or vX.Y.Z) instead of latest",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="emit machine-readable JSON output",
    )
    parser.add_argument(
        "--exit-code",
        action="store_true",
        help="with --check, exit with code 2 when an update is available",
    )
    parser.add_argument(
        "--allow-downgrade",
        action="store_true",
        help="with --apply, allow downgrading below current_version",
    )
    parser.add_argument(
        "--verify-archives",
        dest="verify_archives",
        action="store_true",
        default=True,
        help="with --apply, download and verify all 6 release archives (default)",
    )
    parser.add_argument(
        "--no-verify-archives",
        dest="verify_archives",
        action="store_false",
        help="with --apply, skip downloading/verifying release archives",
    )
    return parser


def main(
    argv: Optional[Sequence[str]] = None,
    *,
    api_get: Callable[[str], Any] = github_api_get_json,
    downloader: Optional[Callable[..., bytes]] = None,
) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)

    if args.apply:
        result = apply_sync(
            args.source,
            repo=args.repo,
            version=args.version,
            allow_downgrade=args.allow_downgrade,
            verify_archives=args.verify_archives,
            api_get=api_get,
            downloader=downloader,
        )
        if args.json:
            print(json.dumps(result, indent=2))
        else:
            status = "updated" if result["changed"] else "already up to date"
            print(
                f"agent-desktop {status}: {result['current_version']} -> {result['latest_version']} "
                f"({len(result['updated_targets'])} target(s) updated, "
                f"verified_archives={result['verified_archives']})"
            )
        return 0

    result = check_sync(
        args.source,
        repo=args.repo,
        version=args.version,
        api_get=api_get,
    )
    if args.json:
        print(json.dumps(result, indent=2))
    else:
        state = "update available" if result["update_available"] else "up to date"
        print(
            f"agent-desktop {state}: current={result['current_version']} "
            f"latest={result['latest_version']} ({result['release_url']})"
        )
    if args.exit_code and result["update_available"]:
        return 2
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (ValueError, RuntimeError, OSError) as error:
        print(f"sync-agent-desktop: {error}", file=sys.stderr)
        raise SystemExit(1) from error
