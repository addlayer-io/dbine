#!/usr/bin/env python3
"""Tests of tauri_versions.py: python3 scripts/ci/test_tauri_versions.py"""

import importlib.util
import json
import pathlib
import unittest

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("tauri_versions", HERE / "tauri_versions.py")
tv = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tv)


def cargo(**crates):
    """A Cargo.lock with these crates (keyword `tauri_plugin_x` is crate `tauri-plugin-x`)."""
    blocks = ['version = 4\n']
    for name, versions in crates.items():
        for v in versions if isinstance(versions, list) else [versions]:
            blocks.append(f'[[package]]\nname = "{name.replace("_", "-")}"\nversion = "{v}"\n')
    return "\n".join(blocks)


def npm(**pkgs):
    """A package-lock.json with these @tauri-apps packages (keyword `plugin_x` is `plugin-x`)."""
    packages = {"": {"name": "app"}}
    for name, v in pkgs.items():
        packages[f"node_modules/@tauri-apps/{name.replace('_', '-')}"] = {"version": v}
    return json.dumps({"lockfileVersion": 3, "packages": packages})


class Mismatches(unittest.TestCase):
    def test_same_minor_passes_whatever_the_patch(self):
        self.assertEqual(tv.mismatches(cargo(tauri="2.12.7"), npm(api="2.12.5")), [])

    def test_the_api_on_another_minor_fails(self):
        # The 1.8.0 release: Dependabot moved the npm package alone.
        self.assertEqual(
            tv.mismatches(cargo(tauri="2.12.7"), npm(api="2.13.0")),
            ["tauri 2.12.7 ↔ @tauri-apps/api 2.13.0"],
        )

    def test_a_plugin_on_another_minor_fails(self):
        self.assertEqual(
            tv.mismatches(
                cargo(tauri="2.12.7", tauri_plugin_dialog="2.8.4"),
                npm(api="2.12.5", plugin_dialog="2.9.0"),
            ),
            ["tauri-plugin-dialog 2.8.4 ↔ @tauri-apps/plugin-dialog 2.9.0"],
        )

    def test_a_crate_bumped_alone_fails_too(self):
        self.assertEqual(len(tv.mismatches(cargo(tauri="2.13.0"), npm(api="2.12.5"))), 1)

    def test_a_package_without_its_crate_is_skipped(self):
        self.assertEqual(tv.mismatches(cargo(tauri="2.12.7"), npm(api="2.12.5", plugin_os="2.3.0")), [])

    def test_any_locked_version_of_the_crate_counts(self):
        self.assertEqual(tv.mismatches(cargo(tauri=["2.11.0", "2.12.7"]), npm(api="2.12.5")), [])

    def test_nested_copies_are_not_the_app_s_package(self):
        lock = json.loads(npm(api="2.12.5"))
        lock["packages"]["node_modules/x/node_modules/@tauri-apps/api"] = {"version": "2.13.0"}
        self.assertEqual(tv.mismatches(cargo(tauri="2.12.7"), json.dumps(lock)), [])


class Repository(unittest.TestCase):
    def test_both_apps_lock_tauri_and_the_api(self):
        for cargo_lock, package_lock in tv.APPS:
            have = tv.crates((tv.ROOT / cargo_lock).read_text())
            pkgs = tv.packages((tv.ROOT / package_lock).read_text())
            self.assertIn("tauri", have, cargo_lock)
            self.assertIn("tauri", pkgs, package_lock)

    def test_the_repository_passes(self):
        self.assertEqual(tv.main(), 0)


if __name__ == "__main__":
    unittest.main()
