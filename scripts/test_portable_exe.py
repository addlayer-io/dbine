#!/usr/bin/env python3
"""Tests of scripts/portable_exe.py: python3 scripts/test_portable_exe.py"""

import importlib.util
import json
import pathlib
import shutil
import subprocess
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
ZURL = f"{URL}.zst"
HAS_ZSTD = shutil.which("zstd") is not None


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


def trusted(version, file="DBine_x64-portable.exe"):
    return f"timestamp:1796968194\tfile:{file}\tversion:{version}"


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
    def test_adds_both_portable_entries_and_keeps_the_others(self):
        sig = keys.KEY.sign(b"exe", trusted("1.9.0"))
        zsig = keys.KEY.sign(b"zst", trusted("1.9.0", "DBine_x64-portable.exe.zst"))
        entries = {pe.PLATFORM: (sig + "\n", URL), pe.PAYLOAD_PLATFORM: (zsig, ZURL)}
        out = pe.add_portable(manifest(), "1.9.0", entries)
        self.assertEqual(out["platforms"]["windows-x86_64-portable"], {"signature": sig, "url": URL})
        self.assertEqual(out["platforms"]["windows-x86_64-portable-zst"], {"signature": zsig, "url": ZURL})
        self.assertEqual(out["platforms"]["windows-x86_64-nsis"], {"signature": "s1", "url": "u1"})
        self.assertEqual(out["platforms"]["darwin-aarch64-app"], {"signature": "s2", "url": "u2"})
        self.assertEqual(out["version"], "1.9.0")

    def test_a_signature_for_another_version_is_refused(self):
        sig = keys.KEY.sign(b"exe", trusted("1.9.0"))
        old = keys.KEY.sign(b"zst", trusted("1.8.0"))
        with self.assertRaises(pe.mlj.Fail):
            pe.add_portable(manifest(), "1.9.0", {pe.PLATFORM: (sig, URL), pe.PAYLOAD_PLATFORM: (old, ZURL)})

    def test_a_manifest_of_another_version_is_refused(self):
        sig = keys.KEY.sign(b"exe", trusted("1.9.0"))
        with self.assertRaises(pe.mlj.Fail):
            pe.add_portable(manifest("1.8.0"), "1.9.0", {pe.PLATFORM: (sig, URL)})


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

    @property
    def payload(self):
        return self.dir / "DBine_x64-portable.exe.zst"

    def sign_with(self, key, version="1.9.0", payload_key=None):
        """Signs the exe and, if it's there, its payload, as the release does."""
        for path in [self.exe, self.payload]:
            if path.exists():
                k = payload_key if (payload_key and path == self.payload) else key
                pathlib.Path(f"{path}.sig").write_text(k.sign(path.read_bytes(), trusted(version, path.name)))

    def pack(self):
        self.assertEqual(pe.main(["pack", str(self.exe), str(self.payload)]), 0)

    def run_manifest(self):
        return pe.main(["manifest", str(self.latest), str(self.exe), "1.9.0", "--repo", REPO, "--conf", str(self.conf)])

    @unittest.skipUnless(HAS_ZSTD, "needs the zstd command")
    def test_pack_writes_a_zstd_frame_that_inflates_to_the_exe(self):
        self.exe.write_bytes(self.exe.read_bytes() + bytes(range(256)) * 4096)
        self.pack()
        data = self.payload.read_bytes()
        self.assertEqual(data[:4], b"\x28\xb5\x2f\xfd")
        self.assertLess(len(data), self.exe.stat().st_size)
        raw = subprocess.run(["zstd", "-dc", str(self.payload)], check=True, capture_output=True).stdout
        self.assertEqual(raw, self.exe.read_bytes())

    @unittest.skipUnless(HAS_ZSTD, "needs the zstd command")
    def test_manifest_adds_the_exe_and_its_payload_signed_with_the_updater_key(self):
        self.pack()
        self.sign_with(keys.KEY)
        self.assertEqual(self.run_manifest(), 0)
        platforms = json.loads(self.latest.read_text())["platforms"]
        self.assertEqual(platforms["windows-x86_64-portable"]["url"], URL)
        self.assertEqual(platforms["windows-x86_64-portable-zst"]["url"], ZURL)
        self.assertEqual(
            platforms["windows-x86_64-portable-zst"]["signature"],
            pathlib.Path(f"{self.payload}.sig").read_text().strip(),
        )

    @unittest.skipUnless(HAS_ZSTD, "needs the zstd command")
    def test_manifest_refuses_another_key_and_leaves_the_file(self):
        self.pack()
        self.sign_with(keys.OTHER)
        before = self.latest.read_text()
        self.assertEqual(self.run_manifest(), 1)
        self.assertEqual(self.latest.read_text(), before)

    @unittest.skipUnless(HAS_ZSTD, "needs the zstd command")
    def test_manifest_refuses_a_payload_signed_with_another_key(self):
        self.pack()
        self.sign_with(keys.KEY, payload_key=keys.OTHER)
        before = self.latest.read_text()
        self.assertEqual(self.run_manifest(), 1)
        self.assertEqual(self.latest.read_text(), before)

    @unittest.skipUnless(HAS_ZSTD, "needs the zstd command")
    def test_manifest_refuses_a_tampered_exe(self):
        self.pack()
        self.sign_with(keys.KEY)
        self.exe.write_bytes(self.exe.read_bytes() + b"x")
        self.assertEqual(self.run_manifest(), 1)

    @unittest.skipUnless(HAS_ZSTD, "needs the zstd command")
    def test_manifest_refuses_a_payload_of_another_exe(self):
        # Both signatures are valid, but the payload isn't this exe.
        other = self.dir / "other.exe"
        other.write_bytes(b"MZ another build")
        self.assertEqual(pe.main(["pack", str(other), str(self.payload)]), 0)
        self.sign_with(keys.KEY)
        before = self.latest.read_text()
        self.assertEqual(self.run_manifest(), 1)
        self.assertEqual(self.latest.read_text(), before)

    def test_manifest_refuses_a_missing_payload(self):
        self.sign_with(keys.KEY)
        before = self.latest.read_text()
        self.assertEqual(self.run_manifest(), 1)
        self.assertEqual(self.latest.read_text(), before)


if __name__ == "__main__":
    unittest.main()
