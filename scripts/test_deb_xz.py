#!/usr/bin/env python3
"""Tests of scripts/deb_xz.py: python3 scripts/test_deb_xz.py"""

import gzip
import importlib.util
import io
import json
import lzma
import pathlib
import re
import shutil
import tarfile
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, HERE / file)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


dx = load("deb_xz", "deb_xz.py")
# The test keys and the way the tauri CLI signs (test_make_latest_json.py).
keys = load("test_make_latest_json", "test_make_latest_json.py")

REPO = "addlayer-io/dbine"
DEB = "DBine_1.9.0_amd64.deb"


def tar_of(files):
    """A tar archive (bytes) of {name: content}, fixed metadata."""
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w", format=tarfile.GNU_FORMAT) as tar:
        for name, data in files.items():
            info = tarfile.TarInfo(name)
            info.size = len(data)
            info.mtime = 1_700_000_000
            info.mode = 0o755
            tar.addfile(info, io.BytesIO(data))
    return buf.getvalue()


def ar_member(name, data, mtime=b"1700000000", mode=b"100644"):
    header = name.encode().ljust(16) + mtime.ljust(12) + b"0".ljust(6) + b"0".ljust(6)
    header += mode.ljust(8) + str(len(data)).encode().ljust(10) + b"`\n"
    return header + data + (b"\n" if len(data) & 1 else b"")


def deb(control_tar, data_tar, compress=gzip.compress, ext="gz"):
    return dx.AR_MAGIC + b"".join([
        ar_member("debian-binary", b"2.0\n"),
        ar_member(f"control.tar.{ext}", compress(control_tar)),
        ar_member(f"data.tar.{ext}", compress(data_tar)),
    ])


def read_members(path):
    """({name: data}, [names in order]) of the deb at `path`."""
    with open(path, "rb") as f:
        found = dx.members(f)
        return {m.name: dx.section(f, m).read() for m in found}, [m.name for m in found]


class Recompress(unittest.TestCase):
    def setUp(self):
        self.dir = pathlib.Path(tempfile.mkdtemp(prefix="dbine-deb-xz-test-"))
        self.addCleanup(shutil.rmtree, self.dir, ignore_errors=True)
        self.control = tar_of({"./control": b"Package: d-bine\nDepends: libgtk-3-0\n", "./md5sums": b"x  y\n"})
        # Odd-sized and large enough to span several chunks.
        self.data = tar_of({"./usr/bin/dbine": bytes(range(256)) * 9000 + b"!"})
        self.path = self.dir / DEB
        self.path.write_bytes(deb(self.control, self.data))

    def test_the_archives_become_xz_with_the_same_tars_in_the_same_order(self):
        before, after = dx.recompress(self.path)
        self.assertEqual(before, len(deb(self.control, self.data)))
        self.assertEqual(after, self.path.stat().st_size)
        content, order = read_members(self.path)
        self.assertEqual(order, ["debian-binary", "control.tar.xz", "data.tar.xz"])
        self.assertEqual(content["debian-binary"], b"2.0\n")
        self.assertEqual(lzma.decompress(content["control.tar.xz"]), self.control)
        self.assertEqual(lzma.decompress(content["data.tar.xz"]), self.data)

    def test_member_metadata_is_kept_and_padding_is_even(self):
        dx.recompress(self.path)
        with open(self.path, "rb") as f:
            found = dx.members(f)
            for m in found:
                self.assertEqual(m.mtime.strip(), b"1700000000")
                self.assertEqual(m.mode.strip(), b"100644")
                f.seek(m.offset + m.size)
            # The file ends right after the last member and its padding.
            last = found[-1]
            self.assertEqual(self.path.stat().st_size, last.offset + last.size + (last.size & 1))

    def test_the_mode_of_the_file_is_kept(self):
        self.path.chmod(0o644)
        dx.recompress(self.path)
        self.assertEqual(self.path.stat().st_mode & 0o777, 0o644)

    def test_running_it_again_changes_nothing(self):
        dx.recompress(self.path)
        once = self.path.read_bytes()
        dx.recompress(self.path)
        self.assertEqual(self.path.read_bytes(), once)

    def test_python_tarfile_reads_the_new_control_archive(self):
        # packaging/aur/render.py reads Depends from control.tar.* this way.
        dx.recompress(self.path)
        content, _ = read_members(self.path)
        with tarfile.open(fileobj=io.BytesIO(content["control.tar.xz"])) as tar:
            self.assertIn(b"Depends: libgtk-3-0", tar.extractfile("./control").read())

    def refused(self, data):
        self.path.write_bytes(data)
        self.assertEqual(dx.main(["recompress", str(self.path)]), 1)
        self.assertEqual(self.path.read_bytes(), data, "the deb is left as it was")
        self.assertEqual(sorted(p.name for p in self.dir.iterdir()), [DEB], "no temporary file is left")

    def test_a_file_that_isnt_a_deb_is_refused(self):
        self.refused(b"MZ not an ar archive")

    def test_unexpected_members_are_refused(self):
        self.refused(dx.AR_MAGIC + ar_member("debian-binary", b"2.0\n") + ar_member("data.tar.gz", gzip.compress(self.data)))

    def test_a_corrupt_gzip_archive_is_refused(self):
        good = bytearray(deb(self.control, self.data))
        good[-40] ^= 0xFF
        self.refused(bytes(good))

    def test_a_truncated_deb_is_refused(self):
        self.refused(deb(self.control, self.data)[:-10])


class Manifest(unittest.TestCase):
    def setUp(self):
        self.dir = pathlib.Path(tempfile.mkdtemp(prefix="dbine-deb-xz-test-"))
        self.addCleanup(shutil.rmtree, self.dir, ignore_errors=True)
        self.conf = self.dir / "tauri.conf.json"
        self.conf.write_text(json.dumps({"plugins": {"updater": {"pubkey": keys.KEY.conf_pubkey()}}}))
        self.deb = self.dir / DEB
        self.deb.write_bytes(b"!<arch>\nthe xz deb")
        self.latest = self.dir / "latest.json"
        self.url = f"https://github.com/{REPO}/releases/download/v1.9.0/{DEB}"
        self.latest.write_text(json.dumps({
            "version": "1.9.0",
            "platforms": {
                "linux-x86_64-deb": {"signature": "the gzip deb's", "url": self.url},
                "linux-x86_64-appimage": {"signature": "s", "url": "u"},
            },
        }))

    def sign_with(self, key, version="1.9.0"):
        trusted = f"timestamp:1796968194\tfile:{DEB}\tversion:{version}"
        pathlib.Path(f"{self.deb}.sig").write_text(key.sign(self.deb.read_bytes(), trusted))

    def run_manifest(self):
        return dx.main(["manifest", str(self.latest), str(self.deb), "1.9.0", "--conf", str(self.conf)])

    def test_the_entry_gets_the_new_signature_and_keeps_its_url(self):
        self.sign_with(keys.KEY)
        self.assertEqual(self.run_manifest(), 0)
        platforms = json.loads(self.latest.read_text())["platforms"]
        sig = pathlib.Path(f"{self.deb}.sig").read_text().strip()
        self.assertEqual(platforms["linux-x86_64-deb"], {"signature": sig, "url": self.url})
        self.assertEqual(platforms["linux-x86_64-appimage"], {"signature": "s", "url": "u"})

    def assert_refused(self):
        before = self.latest.read_text()
        self.assertEqual(self.run_manifest(), 1)
        self.assertEqual(self.latest.read_text(), before)

    def test_another_key_is_refused(self):
        self.sign_with(keys.OTHER)
        self.assert_refused()

    def test_a_signature_for_another_version_is_refused(self):
        self.sign_with(keys.KEY, "1.8.0")
        self.assert_refused()

    def test_a_tampered_deb_is_refused(self):
        self.sign_with(keys.KEY)
        self.deb.write_bytes(self.deb.read_bytes() + b"x")
        self.assert_refused()

    def test_an_entry_for_another_file_is_refused(self):
        self.sign_with(keys.KEY)
        doc = json.loads(self.latest.read_text())
        doc["platforms"]["linux-x86_64-deb"]["url"] = self.url.replace("1.9.0_amd64", "1.8.0_amd64")
        self.latest.write_text(json.dumps(doc))
        self.assert_refused()


class Config(unittest.TestCase):
    """The rpm is compressed by the bundler (tauri.conf.json); the deb by
    deb_xz.py, until the app's tauri-utils knows the deb's key."""

    ROOT = HERE.parent

    def conf(self):
        return json.loads((self.ROOT / "src-tauri" / "tauri.conf.json").read_text(encoding="utf-8"))

    def tauri_utils(self):
        lock = (self.ROOT / "Cargo.lock").read_text(encoding="utf-8")
        found = re.findall(r'^name = "tauri-utils"\nversion = "(\d+)\.(\d+)\.', lock, re.M)
        self.assertTrue(found, "tauri-utils isn't in Cargo.lock")
        return max((int(a), int(b)) for a, b in found)

    def test_the_rpm_is_xz_9(self):
        rpm = self.conf()["bundle"]["linux"]["rpm"]
        self.assertEqual(rpm.get("compression"), {"type": "xz", "level": 9})

    def test_the_deb_key_waits_for_tauri_utils_2_11(self):
        deb = self.conf()["bundle"]["linux"]["deb"]
        if self.tauri_utils() < (2, 11):
            # tauri-build parses tauri.conf.json with this tauri-utils, whose
            # DebConfig refuses unknown keys: the app wouldn't build.
            self.assertNotIn("compression", deb)
        else:
            self.assertEqual(
                deb.get("compression"),
                {"type": "xz", "level": 9},
                "tauri-utils >= 2.11 knows bundle.linux.deb.compression: set it in "
                "tauri.conf.json; the release's deb_xz.py step then finds the deb "
                "already in xz and can go",
            )


if __name__ == "__main__":
    unittest.main()
