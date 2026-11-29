#!/usr/bin/env python3
"""Offline unit tests for packaging/sync_agent_desktop.py (zero network calls)."""

from __future__ import annotations

import contextlib
import hashlib
import io
import json
from pathlib import Path
import tarfile
import tempfile
import unittest

import sync_agent_desktop as sync


def make_tar_gz(entries: dict[str, bytes], *, extra_members: list[tarfile.TarInfo] = None) -> bytes:
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
        for name, payload in entries.items():
            info = tarfile.TarInfo(name=name)
            info.size = len(payload)
            info.mode = 0o755
            archive.addfile(info, io.BytesIO(payload))
        for member in extra_members or []:
            archive.addfile(member)
    return buffer.getvalue()


def build_valid_release_fixture(version: str, *, use_dot_slash: bool = False) -> tuple[dict[str, bytes], dict[str, str], str]:
    archives: dict[str, bytes] = {}
    checksums: dict[str, str] = {}
    lines: list[str] = []
    prefix = "./" if use_dot_slash else ""
    for idx, target in enumerate(sync.TARGETS):
        entries = {f"{prefix}{target.main_binary}": f"main-{target.triple}-{version}\n".encode()}
        if target.colocated_helper is not None:
            entries[f"{prefix}{target.colocated_helper}"] = f"helper-{target.triple}-{version}\n".encode()
        blob = make_tar_gz(entries)
        digest = hashlib.sha256(blob).hexdigest()
        name = target.archive_name(version)
        archives[name] = blob
        checksums[target.triple] = digest
        # Mix LF/CRLF and optional '*' prefix to mirror real GitHub release checksums.txt.
        sep = " *" if idx % 2 else "  "
        ending = "\r\n" if "windows" in target.triple else "\n"
        lines.append(f"{digest}{sep}{name}{ending}")
        # Include -ffi- entries that must be ignored.
        ffi_ext = "zip" if "windows" in target.triple else "tar.gz"
        ffi_sha = hashlib.sha256(f"ffi-{target.triple}".encode()).hexdigest()
        lines.append(f"{ffi_sha}  agent-desktop-ffi-v{version}-{target.triple}.{ffi_ext}{ending}")
    return archives, checksums, "".join(lines)


def build_sample_source(version: str, checksums: dict[str, str]) -> str:
    pinned = sync.render_pinned_assets(version, checksums)
    return (
        "use serde::{Deserialize, Serialize};\n\n"
        f'pub const AGENT_DESKTOP_VERSION: &str = "{version}";\n'
        f'pub const AGENT_DESKTOP_TAG: &str = "v{version}";\n'
        'pub const AGENT_DESKTOP_REPO: &str = "vercel-labs/agent-desktop";\n\n'
        f"{pinned}\n\n"
        "pub fn trailing_sentinel() -> &'static str {\n"
        "    AGENT_DESKTOP_VERSION\n"
        "}\n"
    )


class SemverAndReleaseSelectionTests(unittest.TestCase):
    def test_semver_parsing_and_ordering(self):
        self.assertLess(sync.parse_semver("1.0.2"), sync.parse_semver("1.3.1"))
        self.assertLess(sync.parse_semver("1.3.1"), sync.parse_semver("1.10.0"))
        self.assertLess(sync.parse_semver("1.10.0"), sync.parse_semver("2.0.0"))
        self.assertEqual(sync.normalize_version("v1.3.1"), "1.3.1")
        self.assertEqual(sync.parse_release_tag("v0.0.1"), "0.0.1")

        for bad in ("1.3.1-rc.1", "1.3.1-alpha.0", "1.3.1+build.1", "01.2.3", "1.3", "v1.3.1", ""):
            with self.assertRaises(ValueError, msg=bad):
                sync.parse_semver(bad)

        with self.assertRaises(ValueError):
            sync.parse_release_tag("1.3.1")
        with self.assertRaises(ValueError):
            sync.parse_release_tag("v1.3.1-beta.1")

    def test_select_latest_stable_rejects_drafts_and_prereleases(self):
        releases = [
            {"tag_name": "v2.0.0-rc.1", "draft": False, "prerelease": True, "html_url": "https://example/rc"},
            {"tag_name": "v2.0.0", "draft": True, "prerelease": False, "html_url": "https://example/draft"},
            {"tag_name": "v1.4.0-beta.2", "draft": False, "prerelease": False, "html_url": "https://example/tag-pre"},
            {"tag_name": "nightly", "draft": False, "prerelease": False, "html_url": "https://example/nightly"},
            {"tag_name": "v1.2.0", "draft": False, "prerelease": False, "html_url": "https://example/v1.2.0"},
            {"tag_name": "v1.3.1", "draft": False, "prerelease": False, "html_url": "https://example/v1.3.1"},
        ]
        selected = sync.select_latest_stable_release(releases)
        self.assertEqual(selected.version, "1.3.1")
        self.assertEqual(selected.tag, "v1.3.1")
        self.assertEqual(selected.release_url, "https://example/v1.3.1")

        with self.assertRaisesRegex(ValueError, "prerelease"):
            sync.validate_stable_release(
                {"tag_name": "v1.4.0", "draft": False, "prerelease": True}
            )
        with self.assertRaisesRegex(ValueError, "draft"):
            sync.validate_stable_release(
                {"tag_name": "v1.4.0", "draft": True, "prerelease": False}
            )
        with self.assertRaisesRegex(ValueError, "no stable"):
            sync.select_latest_stable_release([releases[0], releases[1], releases[2], releases[3]])


class ChecksumParsingTests(unittest.TestCase):
    def test_parses_crlf_star_prefix_and_excludes_ffi(self):
        _, expected, checksums_text = build_valid_release_fixture("1.3.1")
        parsed = sync.parse_checksums(checksums_text, "1.3.1")
        self.assertEqual(parsed, expected)
        self.assertEqual(list(parsed.keys()), [t.triple for t in sync.TARGETS])

    def test_missing_target_raises_error(self):
        _, _, checksums_text = build_valid_release_fixture("1.3.1")
        filtered = "\n".join(
            line
            for line in checksums_text.splitlines()
            if "x86_64-pc-windows-msvc.tar.gz" not in line
        )
        with self.assertRaisesRegex(ValueError, "x86_64-pc-windows-msvc"):
            sync.parse_checksums(filtered, "1.3.1")

    def test_conflicting_duplicate_and_malformed_line_fail(self):
        _, _, checksums_text = build_valid_release_fixture("1.3.1")
        other_hash = "0" * 64
        conflict = checksums_text + f"{other_hash}  agent-desktop-v1.3.1-aarch64-apple-darwin.tar.gz\n"
        with self.assertRaisesRegex(ValueError, "conflicting"):
            sync.parse_checksums(conflict, "1.3.1")

        with self.assertRaisesRegex(ValueError, "malformed"):
            sync.parse_checksums("not-a-valid-line\n", "1.3.1")


class ArchiveVerificationTests(unittest.TestCase):
    def test_verifies_all_platform_archives_and_dot_slash_members(self):
        for dot_slash in (False, True):
            archives, checksums, _ = build_valid_release_fixture("1.3.1", use_dot_slash=dot_slash)
            for target in sync.TARGETS:
                blob = archives[target.archive_name("1.3.1")]
                sync.verify_archive_bytes(blob, target, checksums[target.triple])

    def test_rejects_tampered_sha_oversized_and_missing_members(self):
        macos = sync.TARGETS[0]
        linux = sync.TARGETS[2]
        windows = sync.TARGETS[4]

        valid_mac = make_tar_gz({
            "agent-desktop": b"mac-main",
            "agent-desktop-macos-helper": b"mac-helper",
        })
        valid_mac_sha = hashlib.sha256(valid_mac).hexdigest()
        sync.verify_archive_bytes(valid_mac, macos, valid_mac_sha)

        # Tampered digest
        bad_sha = ("f" if valid_mac_sha[0] != "f" else "0") + valid_mac_sha[1:]
        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
            sync.verify_archive_bytes(valid_mac, macos, bad_sha)

        # Size cap exceeded
        with self.assertRaisesRegex(ValueError, "exceeds limit"):
            sync.verify_archive_bytes(valid_mac, macos, valid_mac_sha, max_bytes=len(valid_mac) - 1)

        # Missing colocated helper on macOS
        no_mac_helper = make_tar_gz({"agent-desktop": b"mac-main"})
        with self.assertRaisesRegex(ValueError, "agent-desktop-macos-helper"):
            sync.verify_archive_bytes(
                no_mac_helper, macos, hashlib.sha256(no_mac_helper).hexdigest()
            )

        # Missing colocated helper on Linux
        no_linux_helper = make_tar_gz({"agent-desktop": b"linux-main"})
        with self.assertRaisesRegex(ValueError, "agent-desktop-linux-clipboard-owner"):
            sync.verify_archive_bytes(
                no_linux_helper, linux, hashlib.sha256(no_linux_helper).hexdigest()
            )

        # Missing main binary on Windows
        wrong_win = make_tar_gz({"agent-desktop": b"missing-exe-ext"})
        with self.assertRaisesRegex(ValueError, "agent-desktop.exe"):
            sync.verify_archive_bytes(
                wrong_win, windows, hashlib.sha256(wrong_win).hexdigest()
            )

        # Symlink masquerading as helper must fail
        sym = tarfile.TarInfo(name="agent-desktop-macos-helper")
        sym.type = tarfile.SYMTYPE
        sym.linkname = "/bin/sh"
        symlink_mac = make_tar_gz({"agent-desktop": b"mac-main"}, extra_members=[sym])
        with self.assertRaisesRegex(ValueError, "non-regular"):
            sync.verify_archive_bytes(
                symlink_mac, macos, hashlib.sha256(symlink_mac).hexdigest()
            )


class SourceUpdateAndCliTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.v1_archives, self.v1_sums, self.v1_txt = build_valid_release_fixture("1.0.2")
        self.v2_archives, self.v2_sums, self.v2_txt = build_valid_release_fixture("1.3.1")
        self.source = self.root / "agent_desktop.rs"
        self.source.write_text(build_sample_source("1.0.2", self.v1_sums), encoding="utf-8")

    def _fake_api(self, version: str):
        tag = f"v{version}"
        assets = [
            {
                "name": "checksums.txt",
                "browser_download_url": f"https://github.com/{sync.REPO}/releases/download/{tag}/checksums.txt",
            }
        ]
        for target in sync.TARGETS:
            name = target.archive_name(version)
            assets.append(
                {
                    "name": name,
                    "browser_download_url": f"https://github.com/{sync.REPO}/releases/download/{tag}/{name}",
                }
            )
        payload = {
            "tag_name": tag,
            "draft": False,
            "prerelease": False,
            "html_url": f"https://github.com/{sync.REPO}/releases/tag/{tag}",
            "assets": assets,
        }
        return lambda _endpoint: payload

    def _fake_downloader(self, archives: dict[str, bytes], checksums_text: str):
        def fetch(url: str, *, max_bytes: int, **_kwargs) -> bytes:
            name = url.rsplit("/", 1)[-1]
            data = checksums_text.encode("utf-8") if name == "checksums.txt" else archives[name]
            if len(data) > max_bytes:
                raise ValueError(f"{name} exceeds size limit of {max_bytes} bytes")
            return data

        return fetch

    def test_apply_updates_source_is_idempotent_and_preserves_surrounding_code(self):
        first = sync.apply_sync(
            self.source,
            api_get=self._fake_api("1.3.1"),
            downloader=self._fake_downloader(self.v2_archives, self.v2_txt),
        )
        self.assertTrue(first["changed"])
        self.assertEqual(first["current_version"], "1.0.2")
        self.assertEqual(first["latest_version"], "1.3.1")
        self.assertTrue(first["verified_archives"])
        self.assertEqual(first["updated_targets"], [t.triple for t in sync.TARGETS])

        updated_text = self.source.read_text(encoding="utf-8")
        self.assertIn('pub const AGENT_DESKTOP_VERSION: &str = "1.3.1";', updated_text)
        self.assertIn('pub const AGENT_DESKTOP_TAG: &str = "v1.3.1";', updated_text)
        self.assertIn("pub fn trailing_sentinel()", updated_text)
        for target in sync.TARGETS:
            self.assertIn(self.v2_sums[target.triple], updated_text)
            self.assertIn(sync.format_sha256_bytes(self.v2_sums[target.triple]), updated_text)

        # Idempotent re-run must report changed=False and keep exact bytes.
        second = sync.apply_sync(
            self.source,
            api_get=self._fake_api("1.3.1"),
            downloader=self._fake_downloader(self.v2_archives, self.v2_txt),
        )
        self.assertFalse(second["changed"])
        self.assertEqual(second["updated_targets"], [])
        self.assertEqual(self.source.read_text(encoding="utf-8"), updated_text)

    def test_downgrade_refused_unless_allowed(self):
        self.source.write_text(build_sample_source("1.3.1", self.v2_sums), encoding="utf-8")
        before = self.source.read_text(encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "downgrade"):
            sync.apply_sync(
                self.source,
                version="1.0.2",
                api_get=self._fake_api("1.0.2"),
                downloader=self._fake_downloader(self.v1_archives, self.v1_txt),
            )
        self.assertEqual(self.source.read_text(encoding="utf-8"), before)

        allowed = sync.apply_sync(
            self.source,
            version="1.0.2",
            allow_downgrade=True,
            api_get=self._fake_api("1.0.2"),
            downloader=self._fake_downloader(self.v1_archives, self.v1_txt),
        )
        self.assertTrue(allowed["changed"])
        self.assertEqual(sync.read_current_version(self.source.read_text(encoding="utf-8")), "1.0.2")

    def test_cli_check_json_and_exit_code(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            rc = sync.main(
                ["--check", "--json", "--exit-code", "--source", str(self.source)],
                api_get=self._fake_api("1.3.1"),
            )
        self.assertEqual(rc, 2)
        payload = json.loads(out.getvalue())
        self.assertEqual(payload["current_version"], "1.0.2")
        self.assertEqual(payload["latest_version"], "1.3.1")
        self.assertFalse(payload["up_to_date"])
        self.assertTrue(payload["update_available"])
        self.assertEqual(
            payload["release_url"],
            f"https://github.com/{sync.REPO}/releases/tag/v1.3.1",
        )

        # Up-to-date check exits 0 even with --exit-code.
        self.source.write_text(build_sample_source("1.3.1", self.v2_sums), encoding="utf-8")
        out2 = io.StringIO()
        with contextlib.redirect_stdout(out2):
            rc2 = sync.main(
                ["--check", "--json", "--exit-code", "--source", str(self.source)],
                api_get=self._fake_api("1.3.1"),
            )
        self.assertEqual(rc2, 0)
        payload2 = json.loads(out2.getvalue())
        self.assertTrue(payload2["up_to_date"])
        self.assertFalse(payload2["update_available"])

    def test_apply_aborts_before_writing_when_archive_verification_fails(self):
        before = self.source.read_text(encoding="utf-8")
        corrupt_archives = dict(self.v2_archives)
        mac_name = sync.TARGETS[0].archive_name("1.3.1")
        corrupt_archives[mac_name] = make_tar_gz({"agent-desktop": b"tampered"})
        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
            sync.apply_sync(
                self.source,
                api_get=self._fake_api("1.3.1"),
                downloader=self._fake_downloader(corrupt_archives, self.v2_txt),
            )
        self.assertEqual(self.source.read_text(encoding="utf-8"), before)


if __name__ == "__main__":
    unittest.main()
