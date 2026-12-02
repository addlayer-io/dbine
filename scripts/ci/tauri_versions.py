#!/usr/bin/env python3
"""Fails when a Tauri crate and its npm package are on different minor versions.

    python3 scripts/ci/tauri_versions.py

The Tauri CLI refuses to build an app whose `tauri` crate and `@tauri-apps/api` (or a
`tauri-plugin-x` crate and its `@tauri-apps/plugin-x` package) differ in major.minor. CI builds
the app without the CLI, so such a bump would pass a pull request and only fail the release.
This checks each app's Cargo.lock against its package-lock.json:

    Cargo.lock                  ↔ web/package-lock.json      (the desktop app)
    mobile/src-tauri/Cargo.lock ↔ mobile/package-lock.json   (the phone app)

A package whose crate isn't in the Cargo.lock is skipped, as the CLI does.
"""

import json
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent.parent
APPS = [
    ("Cargo.lock", "web/package-lock.json"),
    ("mobile/src-tauri/Cargo.lock", "mobile/package-lock.json"),
]


def crates(cargo_lock: str) -> dict[str, set[str]]:
    """The versions of `tauri` and `tauri-plugin-*` in a Cargo.lock."""
    found: dict[str, set[str]] = {}
    for name, version in re.findall(
        r'^name = "(tauri(?:-plugin-[a-z0-9-]+)?)"\nversion = "([^"]+)"', cargo_lock, re.M
    ):
        found.setdefault(name, set()).add(version)
    return found


def packages(package_lock: str) -> dict[str, str]:
    """The installed `@tauri-apps/api` and `@tauri-apps/plugin-*`, by their crate's name."""
    found = {}
    for path, info in json.loads(package_lock).get("packages", {}).items():
        m = re.fullmatch(r"node_modules/@tauri-apps/(api|plugin-[a-z0-9-]+)", path)
        if m and "version" in info:
            crate = "tauri" if m[1] == "api" else f"tauri-{m[1]}"
            found[crate] = info["version"]
    return found


def minor(version: str) -> str:
    return ".".join(version.split(".")[:2])


def mismatches(cargo_lock: str, package_lock: str) -> list[str]:
    have = crates(cargo_lock)
    out = []
    for crate, npm in sorted(packages(package_lock).items()):
        if crate in have and minor(npm) not in {minor(v) for v in have[crate]}:
            pkg = "@tauri-apps/api" if crate == "tauri" else f"@tauri-apps/{crate[len('tauri-'):]}"
            out.append(f"{crate} {', '.join(sorted(have[crate]))} ↔ {pkg} {npm}")
    return out


def main() -> int:
    failed = False
    for cargo, npm in APPS:
        for line in mismatches((ROOT / cargo).read_text(), (ROOT / npm).read_text()):
            print(f"::error::{cargo} ↔ {npm}: {line}. Move both to the same minor version.")
            failed = True
    if not failed:
        print("Tauri crates and npm packages are on the same minor versions.")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
