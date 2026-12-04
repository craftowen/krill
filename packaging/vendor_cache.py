#!/usr/bin/env python3
"""Stage immutable path dependencies for the macOS CI cache and verify them after restore."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys

CASES = ("control", "producer", "consumer")


def digest_tree(root):
    digest = hashlib.sha256()
    for path in sorted(root.rglob("*")):
        if path.is_symlink():
            raise ValueError("vendor symlinks require an explicit cache policy")
        mode = stat.S_IMODE(path.stat().st_mode)
        name = path.relative_to(root).as_posix().encode()
        body = path.read_bytes() if path.is_file() else b""
        kind = b"f" if path.is_file() else b"d"
        digest.update(kind + mode.to_bytes(4, "big") + len(name).to_bytes(8, "big") + name)
        digest.update(len(body).to_bytes(8, "big") + body)
    return digest.hexdigest()


def patches(root):
    text = (root / "Cargo.toml").read_text(encoding="utf-8")
    section = text.split("[patch.crates-io]\n", 1)[1].split("\n[", 1)[0]
    result = {}
    for line in section.splitlines():
        line = line.split("#", 1)[0].strip()
        if not line:
            continue
        match = re.fullmatch(r'([\w-]+)\s*=\s*\{\s*path\s*=\s*"vendor/([\w-]+)"\s*\}', line)
        if not match or match[1] in result:
            raise ValueError("unsupported or duplicate vendor patch declaration")
        result[match[1]] = match[2]
    if not result:
        raise ValueError("no vendor patches")
    return result


def stage(root, cargo_home, vendor_root, directory, case):
    root, cargo_home, vendor_root = root.resolve(), cargo_home.resolve(), vendor_root.resolve()
    for outside in (cargo_home, vendor_root):
        if outside == root or root in outside.parents:
            raise ValueError("Cargo home and staged vendor must be outside the source checkout")
    mapping = patches(root)
    vendor_hash = digest_tree(root / "vendor")
    destination = vendor_root / vendor_hash / "vendor"
    config_hash = None
    if case != "control":
        if destination.exists():
            if digest_tree(destination) != vendor_hash:
                raise ValueError("existing staged vendor content or modes differ")
        else:
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copytree(root / "vendor", destination, copy_function=shutil.copy2)
        config = "# Generated CI-only vendor cache configuration.\n[patch.crates-io]\n"
        config += "".join(f'{name} = {{ path = {json.dumps(str(destination / relative))} }}\n'
                          for name, relative in sorted(mapping.items()))
        cargo_home.mkdir(parents=True, exist_ok=True)
        config_path = cargo_home / "config.toml"
        config_bytes = config.encode("utf-8")
        if (cargo_home / "config").exists() or (config_path.exists() and config_path.read_bytes() != config_bytes):
            raise ValueError("refusing to replace an existing Cargo home configuration")
        config_path.write_bytes(config_bytes)
        config_hash = hashlib.sha256(config_bytes).hexdigest()
    directory.mkdir(parents=True, exist_ok=True)
    record = {"case": case, "vendor_hash": vendor_hash, "patches": mapping,
              "vendor_directory": str(destination), "cargo_home": str(cargo_home), "config_sha256": config_hash}
    (directory / "vendor.json").write_text(json.dumps(record, indent=2) + "\n", encoding="utf-8")
    return record


def verify_stage(directory):
    record = json.loads((directory / "vendor.json").read_text(encoding="utf-8"))
    if record["case"] != "control":
        if digest_tree(Path(record["vendor_directory"])) != record["vendor_hash"]:
            raise ValueError("restored vendor differs from tracked source content or modes")
        config = Path(record["cargo_home"]) / "config.toml"
        if hashlib.sha256(config.read_bytes()).hexdigest() != record["config_sha256"]:
            raise ValueError("external Cargo configuration changed")
    if digest_tree(Path("vendor")) != record["vendor_hash"]:
        raise ValueError("tracked vendor changed")
    return record


def runner_image_key(platform_name=None, env=None):
    """Return a stable OS/toolchain image key without weekly GitHub ImageVersion churn.

    macOS already hashes `xcrun --show-sdk-version` in `sdk=...` and `Swatinem/rust-cache`
    hashes `rustc -vV`, OS/arch, and `Cargo.lock`. Including the weekly `ImageVersion`
    (e.g. `20261123.321.1` -> `20261129.326.1`) caused full cold rebuilds (+20m) across
    PRs and release branches whenever GitHub rolled a minor runner image patch.
    """
    plat = sys.platform if platform_name is None else platform_name
    environ = os.environ if env is None else env
    if plat == "darwin":
        return environ.get("ImageOS") or "macos"
    image_os = environ.get("ImageOS") or plat
    vc_tools = (environ.get("VCToolsVersion") or "").strip()
    if vc_tools:
        parts = vc_tools.split(".")
        major_minor = ".".join(parts[:2]) if len(parts) >= 2 else vc_tools
        return f"{image_os}-vc{major_minor}"
    return image_os


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("stage", "verify"))
    parser.add_argument("--directory", type=Path, required=True)
    parser.add_argument("--case", choices=CASES)
    parser.add_argument("--cargo-home", type=Path)
    parser.add_argument("--vendor-root", type=Path)
    args = parser.parse_args()
    if args.action == "stage":
        cargo_home = args.cargo_home
        if not cargo_home or str(cargo_home).strip() == "":
            cargo_home = Path(os.environ.get("CARGO_HOME") or (Path.home() / ".cargo"))
        if not all((args.case, args.vendor_root)):
            parser.error("stage requires case and vendor-root")
        record = stage(Path.cwd(), cargo_home, args.vendor_root, args.directory, args.case)
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8", newline="\n") as output:
            output.write(f"vendor-hash={record['vendor_hash']}\nvendor-directory={record['vendor_directory']}\n")
            image = runner_image_key()
            if sys.platform == "darwin":
                sdk = subprocess.check_output(["xcrun", "--show-sdk-version"], text=True, timeout=30).strip()
                output.write(f"sdk={sdk}\nimage={image}\n")
            else:
                output.write(f"sdk=none\nimage={image}\n")
    else:
        verify_stage(args.directory)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, KeyError, subprocess.SubprocessError) as error:
        print(f"vendor-cache: {error}", file=sys.stderr)
        raise SystemExit(1) from error
