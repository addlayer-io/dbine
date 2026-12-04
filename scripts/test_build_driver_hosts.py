#!/usr/bin/env python3
"""Tests of how build-driver-hosts.py gets the drivers' manifests:
python3 scripts/test_build_driver_hosts.py

No cargo runs: `run` is replaced by a fake that records each command. In
1.8.0 (drivers-epoch 5, every driver new) the full run built one host with
every driver just to read the manifests: over 23 GB and 4 h, so Linux ran out
of memory and macOS timed out. These pin that it never comes back.
"""

import importlib.util
import json
import pathlib
import tempfile
import unittest
from unittest import mock

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("build_driver_hosts", HERE / "build-driver-hosts.py")
bdh = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bdh)

TARGET = "x86_64-unknown-linux-gnu"
NATIVE = ["--target", TARGET]


def meta(pkg, *ids):
    return [{"package": pkg, "info": {"id": i}} for i in ids or (pkg,)]


def todo(*pkgs):
    """build-driver-hosts.py's `todo` rows: (pkg, version, driver_id, own, shared, min_app)."""
    return [(p, "1.0.0", "1.0.0+p9.e6", "own", "shared", None) for p in pkgs]


class FakeRun:
    """Stands in for build-driver-hosts.run: records every command; a cargo
    run or a host binary prints the manifest of the features it was built
    with (plus a built-in driver's, which the script must leave out)."""

    def __init__(self, unrunnable=None):
        self.calls = []
        self.unrunnable = unrunnable

    def __call__(self, cmd, env=None, capture=False):
        self.calls.append((list(cmd), env))
        if self.unrunnable and cmd[0] == self.unrunnable:
            raise OSError(8, "Exec format error")
        if cmd[0] == "cargo":
            pkgs = cmd[cmd.index("--features") + 1].split(",")
        else:
            pkgs = [pathlib.Path(cmd[0]).parent.name]
        return json.dumps([m for p in pkgs for m in meta(p)] + meta("sqlite"))

    def cargo_runs(self):
        return [(c, e) for c, e in self.calls if c[0] == "cargo"]


class FullRunManifests(unittest.TestCase):
    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp())
        self.prebuilt = self.tmp / "prebuilt"
        self.prebuilt.mkdir()
        self.slot = self.tmp / "target"

    def shard_wrote(self, pkg, manifest):
        name = f"dbine-driver-{pkg}-1.0.0+p9.e6-{TARGET}.manifest.json"
        (self.prebuilt / name).write_text(json.dumps(manifest), "utf-8")

    def manifests(self, rows, prebuilt):
        fake = FakeRun()
        with mock.patch.object(bdh, "run", fake):
            manifest, built = bdh.todo_manifests(rows, TARGET, prebuilt, NATIVE, self.slot)
        return manifest, built, fake

    def test_manifests_from_the_shards_build_nothing(self):
        self.shard_wrote("etcd", meta("etcd"))
        self.shard_wrote("redis", meta("redis", "redis", "valkey"))
        manifest, built, fake = self.manifests(todo("etcd", "redis"), str(self.prebuilt))
        self.assertEqual(fake.calls, [])
        self.assertEqual(built, [])
        self.assertEqual(manifest, meta("etcd") + meta("redis", "redis", "valkey"))

    def test_a_missing_manifest_builds_only_that_drivers_host(self):
        self.shard_wrote("etcd", meta("etcd"))
        self.shard_wrote("mysql", meta("mysql"))
        manifest, built, fake = self.manifests(todo("etcd", "redis", "mysql"), str(self.prebuilt))
        self.assertEqual(built, ["redis"])
        [(cmd, env)] = fake.calls
        self.assertEqual(cmd, ["cargo", "run", "--quiet", "-p", "dbine-plugin-host", "--release", *NATIVE,
                               "--no-default-features", "--features", "redis", "--", "--manifest"])
        # The env and target dir of its release build, which then finds it built.
        self.assertEqual(env["DBINE_DRIVER_VERSION"], "1.0.0+p9.e6")
        self.assertEqual(env["CARGO_TARGET_DIR"], str(self.slot))
        # In the drivers' order; the built-in driver the host also lists, left out.
        self.assertEqual(manifest, meta("etcd") + meta("redis") + meta("mysql"))

    def test_without_prebuilt_one_build_per_driver(self):
        manifest, built, fake = self.manifests(todo("etcd", "redis", "mysql"), None)
        self.assertEqual(built, ["etcd", "redis", "mysql"])
        self.assertEqual([c[c.index("--features") + 1] for c, _ in fake.cargo_runs()], ["etcd", "redis", "mysql"])
        self.assertEqual(len(fake.calls), 3)
        self.assertEqual(manifest, meta("etcd") + meta("redis") + meta("mysql"))

    def test_a_shards_manifest_keeps_only_its_driver(self):
        self.shard_wrote("etcd", meta("etcd") + meta("sqlite"))
        manifest, _, _ = self.manifests(todo("etcd"), str(self.prebuilt))
        self.assertEqual(manifest, meta("etcd"))

    def test_manifest_of_another_version_is_not_taken(self):
        name = f"dbine-driver-etcd-0.9.0+p9.e6-{TARGET}.manifest.json"
        (self.prebuilt / name).write_text(json.dumps(meta("etcd", "old")), "utf-8")
        manifest, built, _ = self.manifests(todo("etcd"), str(self.prebuilt))
        self.assertEqual(built, ["etcd"])
        self.assertEqual(manifest, meta("etcd"))


class ShardManifests(unittest.TestCase):
    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp())
        self.out = self.tmp / "shard"
        self.out.mkdir()
        self.slot = self.tmp / "target"

    def binary(self, pkg):
        # The fake tells the host's driver by its folder.
        return self.tmp / pkg / "dbine-plugin-host"

    def test_the_built_host_prints_its_own_manifest(self):
        fake = FakeRun()
        with mock.patch.object(bdh, "run", fake):
            bdh.write_manifest(self.out, "redis", "1.0.0+p9.e6", TARGET, self.binary("redis"), self.slot)
        self.assertEqual(fake.calls, [([str(self.binary("redis")), "--manifest"], None)])
        written = json.loads((self.out / f"dbine-driver-redis-1.0.0+p9.e6-{TARGET}.manifest.json").read_text("utf-8"))
        self.assertEqual(written, meta("redis"))

    def test_a_host_for_another_system_gets_one_for_this_machine(self):
        fake = FakeRun(unrunnable=str(self.binary("redis")))
        with mock.patch.object(bdh, "run", fake):
            bdh.write_manifest(self.out, "redis", "1.0.0+p9.e6", TARGET, self.binary("redis"), self.slot)
        [(cmd, env)] = fake.cargo_runs()
        self.assertNotIn("--target", cmd)
        self.assertEqual(cmd[cmd.index("--features") + 1], "redis")
        self.assertEqual(env["CARGO_TARGET_DIR"], str(self.slot))
        written = json.loads((self.out / f"dbine-driver-redis-1.0.0+p9.e6-{TARGET}.manifest.json").read_text("utf-8"))
        self.assertEqual(written, meta("redis"))

    def test_the_full_run_reads_what_the_shards_wrote(self):
        fake = FakeRun()
        with mock.patch.object(bdh, "run", fake):
            for pkg in ("etcd", "redis"):
                bdh.write_manifest(self.out, pkg, "1.0.0+p9.e6", TARGET, self.binary(pkg), self.slot)
            fake.calls.clear()
            manifest, built = bdh.todo_manifests(todo("etcd", "redis"), TARGET, str(self.out), NATIVE, self.slot)
        self.assertEqual((fake.calls, built), ([], []))
        self.assertEqual(manifest, meta("etcd") + meta("redis"))


class ReleaseWorkflow(unittest.TestCase):
    def test_shards_hand_their_manifests_to_the_app_jobs(self):
        yml = (HERE.parent / ".github/workflows/release.yml").read_text("utf-8")
        self.assertTrue("driver-shard/*.manifest.json" in yml, "the shards' artifact leaves out the manifests")
        self.assertTrue("--prebuilt driver-prebuilt" in yml, "the app jobs don't take the shards' files")


if __name__ == "__main__":
    unittest.main()
