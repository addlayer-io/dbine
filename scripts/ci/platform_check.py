#!/usr/bin/env python3
"""What platform-check.yml builds for a pull request, from the files it changes.

    scripts/ci/platform_check.py --event pull_request --base <sha> --head <sha> >> "$GITHUB_OUTPUT"
    scripts/ci/platform_check.py --all                                           # every driver

Prints GitHub Actions outputs, one per line:

    matrix={"include":[...]}   the driver-host jobs: one per platform and group of drivers
    hosts=true|false           whether the matrix has any job
    android=true|false         the phone app's Android build

Each matrix entry has name, os, target, mode ("check" or "build") and drivers (comma-separated host
features, passed to `-p dbine-plugin-host --no-default-features --features <driver>` one by one).

- A driver crate that changed (and every driver crate that builds from it) gets its host built.
- A change to what every host shares (the driver contract, the plugin crates, the registry,
  Cargo.toml/Cargo.lock, the toolchain, the setup action) builds REPRESENTATIVE (one driver per
  kind of native dependency) plus the drivers that changed.
- Any other event than a pull request, or --all, builds every downloadable driver.
Tests: python3 scripts/ci/test_platform_check.py
"""

import argparse
import importlib.util
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

# One host per kind of native build: plain Rust (postgres), Kerberos and C (mongodb), protobuf-src
# (lancedb), a vendored OpenSSL (sqlserver_legacy), bundled C++ (duckdb).
REPRESENTATIVE = ["postgres", "mongodb", "lancedb", "sqlserver_legacy", "duckdb"]

# What every host is built from. A folder ends in "/".
SHARED = (
    "crates/dbine-driver/", "crates/dbine-plugin/", "crates/dbine-plugin-host/", "crates/dbine-drivers/",
    "Cargo.toml", "Cargo.lock", "rust-toolchain", "rust-toolchain.toml", ".cargo/", "vendor/",
    ".github/actions/driver-hosts/", "scripts/build-driver-hosts.py",
    ".github/workflows/platform-check.yml", "scripts/ci/platform_check.py",
)

# What the phone app's Android build reads (release.yml's `android` job): the app, its crate and
# the channel's crate, the manifests that pin tauri and @tauri-apps/*, the locales its build reads,
# and the Gradle init scripts the job installs (.github/gradle/).
ANDROID = (
    "mobile/", "crates/dbine-link/", "Cargo.toml", "Cargo.lock", "src-tauri/tauri.conf.json",
    "web/package.json", "web/package-lock.json", "web/src/locales/", "scripts/catalog.py",
    ".github/gradle/", ".github/workflows/platform-check.yml", "scripts/ci/platform_check.py",
)

# Platforms. Windows really builds (a debug build links the host: C runtime mismatches between
# build scripts' C/C++ and Rust show up at link time, which `cargo check` never reaches). Linux and
# macOS only check: that runs every build script and compiles every dependency, which is where
# their failures are (a missing library, a C compile error, a feature that doesn't build).
PLATFORMS = [
    {"name": "windows-x64", "os": "windows-latest", "target": "x86_64-pc-windows-msvc", "mode": "build", "size": 4},
    {"name": "linux-x64", "os": "ubuntu-22.04", "target": "x86_64-unknown-linux-gnu", "mode": "check", "size": 8},
    {"name": "macos-arm64", "os": "macos-latest", "target": "aarch64-apple-darwin", "mode": "check", "size": 8},
]


def matches(path, patterns):
    return any(path.startswith(p) if p.endswith("/") else path == p for p in patterns)


def downloadable(root=ROOT):
    """Every driver whose host is downloaded (the host's features, except the built-in ones)."""
    host = (root / "crates/dbine-plugin-host/Cargo.toml").read_text("utf-8")
    features = re.findall(r'^([a-z0-9_]+) = \["dbine-drivers/', host, re.M)
    lib = (root / "crates/dbine-drivers/src/lib.rs").read_text("utf-8")
    built_in = re.findall(r'"([a-z0-9_]+)"', re.search(r"BUILT_IN: &\[&str\] = &\[([^\]]*)\]", lib).group(1))
    return [f for f in features if f not in built_in]


def driver_inputs(root=ROOT):
    """Each driver crate -> the driver crates it builds from (scripts/ci/changes.py)."""
    spec = importlib.util.spec_from_file_location("changes", root / "scripts/ci/changes.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod.driver_inputs(root), mod.driver_of


def select(files, every, available, inputs, driver_of):
    """(drivers to build, why). `files` None means unknown, which builds everything."""
    if every or files is None:
        return list(available), "everything"
    changed = set()
    for f in files:
        crate = driver_of(f)
        if crate:
            changed |= {c for c, ins in inputs.items() if crate in ins}
    picked = {d for d in changed if d in available}
    shared = [f for f in files if matches(f, SHARED)]
    if shared:
        picked |= {d for d in REPRESENTATIVE if d in available}
    why = f"changed: {sorted(picked & changed)}" + (f"; shared: {shared[:3]}" if shared else "")
    return [d for d in available if d in picked], why


def matrix(drivers):
    include = []
    for p in PLATFORMS:
        for i in range(0, len(drivers), p["size"]):
            group = drivers[i:i + p["size"]]
            include.append({**{k: p[k] for k in ("os", "target", "mode")},
                            "name": f"{p['name']} ({p['mode']}) {group[0]}" + (f" +{len(group) - 1}" if len(group) > 1 else ""),
                            "drivers": ",".join(group)})
    return {"include": include}


def changed_files(base, head):
    try:
        out = subprocess.run(["git", "diff", "--name-only", "--no-renames", "-z", f"{base}...{head}"],
                             cwd=ROOT, check=True, capture_output=True, text=True).stdout
    except (OSError, subprocess.CalledProcessError) as e:
        print(f"::warning::Can't list the changed files ({e}); building everything.", file=sys.stderr)
        return None
    return [f for f in out.split("\0") if f]


def decide(files, every=False, root=ROOT):
    available = downloadable(root)
    inputs, driver_of = driver_inputs(root)
    drivers, why = select(files, every, available, inputs, driver_of)
    android = every or files is None or any(matches(f, ANDROID) for f in files)
    return {"matrix": matrix(drivers), "hosts": bool(drivers), "android": android}, why


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--event", default="")
    ap.add_argument("--base", default="")
    ap.add_argument("--head", default="")
    ap.add_argument("--all", action="store_true", help="every driver and Android")
    args = ap.parse_args(argv)
    every = args.all or args.event != "pull_request"
    files = None if every or not (args.base and args.head) else changed_files(args.base, args.head)
    result, why = decide(files, every)
    print(f"drivers: {why}", file=sys.stderr)
    for key, value in result.items():
        print(f"{key}={json.dumps(value, separators=(',', ':')) if key == 'matrix' else str(value).lower()}")


if __name__ == "__main__":
    main()
