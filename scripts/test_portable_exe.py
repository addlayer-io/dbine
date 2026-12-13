#!/usr/bin/env python3
"""Tests of scripts/portable_exe.py: python3 scripts/test_portable_exe.py"""

import importlib.util
import json
import pathlib
import shutil
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, HERE / file)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


pe = load("portable_exe", "portable_exe.py")
# The test keys and the way the tauri CLI signs (test_make_latest_json.py).
keys = load("test_make_latest_json", "test_make_latest_json.py")

UNK = b"__TAURI_BUNDLE_TYPE_VAR_UNK"
# What the app compares the marker with (tauri-utils' bundle_type()): these
# literals are in every exe, patched or not.
ARMS = b"__TAURI_BUNDLE_TYPE_VAR_NSS..__TAURI_BUNDLE_TYPE_VAR_MSI..__TAURI_BUNDLE_TYPE_VAR_DEB"
REPO = "addlayer-io/dbine"
URL = f"https://github.com/{REPO}/releases/download/v1.9.0/DBine_x64-portable.exe"


def manifest(version="1.9.0"):
    return {
        "version": version,
        "notes": "n",
        "pub_date": "2026-12-11T05:56:50.210Z",
        "platforms": {
            "windows-x86_64-nsis": {"signature": "s1", "url": "u1"},
            "darwin-aarch64-app": {"signature": "s2", "url": "u2"},
        },
    }


def trusted(version):
    return f"timestamp:1796968194\tfile:DBine_x64-portable.exe\tversion:{version}"


class Marker(unittest.TestCase):
    def test_an_unpatched_exe_is_accepted(self):
        pe.check_unpatched(b"MZ.." + UNK + b".." + ARMS)

    def test_an_exe_an_installer_patched_is_refused(self):
        patched = b"MZ..__TAURI_BUNDLE_TYPE_VAR_NSS.." + ARMS
        with self.assertRaises(pe.mlj.Fail):
            pe.check_unpatched(patched)

    def test_two_unknown_markers_are_refused(self):
        with self.assertRaises(pe.mlj.Fail):
            pe.check_unpatched(UNK + b".." + UNK)


class Manifest(unittest.TestCase):
    def test_adds_the_portable_entry_and_keeps_the_others(self):
        sig = keys.KEY.sign(b"exe", trusted("1.9.0"))
        out = pe.add_portable(manifest(), "1.9.0", sig + "\n", URL)
        self.assertEqual(out["platforms"]["windows-x86_64-portable"], {"signature": sig, "url": URL})
        self.assertEqual(out["platforms"]["windows-x86_64-nsis"], {"signature": "s1", "url": "u1"})
        self.assertEqual(out["platforms"]["darwin-aarch64-app"], {"signature": "s2", "url": "u2"})
        self.assertEqual(out["version"], "1.9.0")

    def test_a_signature_for_another_version_is_refused(self):
        sig = keys.KEY.sign(b"exe", trusted("1.8.0"))
        with self.assertRaises(pe.mlj.Fail):
            pe.add_portable(manifest(), "1.9.0", sig, URL)

    def test_a_manifest_of_another_version_is_refused(self):
        sig = keys.KEY.sign(b"exe", trusted("1.9.0"))
        with self.assertRaises(pe.mlj.Fail):
            pe.add_portable(manifest("1.8.0"), "1.9.0", sig, URL)


class Commands(unittest.TestCase):
    def setUp(self):
        self.dir = pathlib.Path(tempfile.mkdtemp(prefix="dbine-portable-test-"))
        self.addCleanup(shutil.rmtree, self.dir, ignore_errors=True)
        self.conf = self.dir / "tauri.conf.json"
        self.conf.write_text(json.dumps({"plugins": {"updater": {"pubkey": keys.KEY.conf_pubkey()}}}))
        self.exe = self.dir / "DBine_x64-portable.exe"
        self.exe.write_bytes(b"MZ.." + UNK + b".." + ARMS)
        self.latest = self.dir / "latest.json"
        self.latest.write_text(json.dumps(manifest()))

    def test_make_copies_an_unpatched_exe_unchanged(self):
        out = self.dir / "out.exe"
        self.assertEqual(pe.main(["make", str(self.exe), str(out)]), 0)
        self.assertEqual(out.read_bytes(), self.exe.read_bytes())

    def test_make_refuses_a_patched_exe_and_writes_nothing(self):
        self.exe.write_bytes(b"MZ..__TAURI_BUNDLE_TYPE_VAR_MSI.." + ARMS)
        out = self.dir / "out.exe"
        self.assertEqual(pe.main(["make", str(self.exe), str(out)]), 1)
        self.assertFalse(out.exists())

    def sign_with(self, key, version="1.9.0"):
        pathlib.Path(f"{self.exe}.sig").write_text(key.sign(self.exe.read_bytes(), trusted(version)))

    def run_manifest(self):
        return pe.main(["manifest", str(self.latest), str(self.exe), "1.9.0", "--repo", REPO, "--conf", str(self.conf)])

    def test_manifest_adds_an_exe_signed_with_the_updater_key(self):
        self.sign_with(keys.KEY)
        self.assertEqual(self.run_manifest(), 0)
        entry = json.loads(self.latest.read_text())["platforms"]["windows-x86_64-portable"]
        self.assertEqual(entry["url"], URL)

    def test_manifest_refuses_another_key_and_leaves_the_file(self):
        self.sign_with(keys.OTHER)
        before = self.latest.read_text()
        self.assertEqual(self.run_manifest(), 1)
        self.assertEqual(self.latest.read_text(), before)

    def test_manifest_refuses_a_tampered_exe(self):
        self.sign_with(keys.KEY)
        self.exe.write_bytes(self.exe.read_bytes() + b"x")
        self.assertEqual(self.run_manifest(), 1)


if __name__ == "__main__":
    unittest.main()
