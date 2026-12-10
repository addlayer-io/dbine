#!/usr/bin/env python3
"""Tests of how build-driver-hosts.py gets the drivers' manifests:
python3 scripts/test_build_driver_hosts.py

No cargo runs: `run` is replaced by a fake that records each command. In
1.8.0 (drivers-epoch 5, every driver new) the full run built one host with
every driver just to read the manifests: over 23 GB and 4 h, so Linux ran out
of memory and macOS timed out. These pin that it never comes back.
"""

import gzip
import importlib.util
import json
import pathlib
import shutil
import tempfile
import unittest
from unittest import mock

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("build_driver_hosts", HERE / "build-driver-hosts.py")
bdh = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bdh)

TARGET = "x86_64-unknown-linux-gnu"
ID = "1.0.0+p9.e6"


def meta(pkg, *ids):
    return [{"package": pkg, "info": {"id": i}} for i in ids or (pkg,)]


def todo(*pkgs):
    """build-driver-hosts.py's `todo` rows: (pkg, version, driver_id, own, shared, min_app)."""
    return [(p, "1.0.0", ID, "own", "shared", None) for p in pkgs]


def host(pkg):
    return f"dbine-driver-{pkg}-{ID}-{TARGET}"


class FakeRun:
    """Stands in for build-driver-hosts.run and records every command. A
    `cargo build` leaves a binary where cargo would (one path for every
    feature set, as on disk), which prints the manifest of the driver built
    last; a `cargo run` prints its features'. Both add a built-in driver's,
    which the script must leave out."""

    def __init__(self, unrunnable=False):
        self.calls = []
        self.unrunnable = unrunnable
        self.last = None

    def __call__(self, cmd, env=None, capture=False):
        self.calls.append((list(cmd), env))
        if cmd[:2] == ["cargo", "build"]:
            self.last = cmd[cmd.index("--features") + 1]
            binary = pathlib.Path(env["CARGO_TARGET_DIR"]) / cmd[cmd.index("--target") + 1] / "release" / "dbine-plugin-host"
            binary.parent.mkdir(parents=True, exist_ok=True)
            binary.write_bytes(f"host {self.last}".encode())
            return None
        if cmd[:2] == ["cargo", "run"]:
            pkgs = cmd[cmd.index("--features") + 1].split(",")
        elif self.unrunnable:
            raise OSError(8, "Exec format error")
        else:
            pkgs = [self.last]
        return json.dumps([m for p in pkgs for m in meta(p)] + meta("sqlite"))

    def builds(self):
        """The features of each cargo build or run, in order."""
        return [c[c.index("--features") + 1] for c, _ in self.calls if c[0] == "cargo"]


class Case(unittest.TestCase):
    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)
        self.prebuilt = self.tmp / "prebuilt"
        self.out = self.tmp / "out"
        self.slot = self.tmp / "target"
        self.prebuilt.mkdir()
        self.out.mkdir()

    def build_hosts(self, folder):
        """What main() hands todo_manifests: each host built alone, with its
        manifest next to its .gz in `folder`."""
        return lambda rows: [bdh.build_host(p, d, TARGET, folder, self.slot, ["cargo", "build"], "", manifest=True) for p, _, d, *_ in rows]

    def manifests(self, rows, prebuilt, fake=None):
        fake = fake or FakeRun()
        with mock.patch.object(bdh, "run", fake):
            manifest, built = bdh.todo_manifests(rows, TARGET, prebuilt, self.out, self.build_hosts(self.out))
        return manifest, built, fake

    def shard_wrote(self, pkg, manifest, version_id=ID):
        (self.prebuilt / f"dbine-driver-{pkg}-{version_id}-{TARGET}.manifest.json").write_text(json.dumps(manifest), "utf-8")


class FullRunManifests(Case):
    def test_manifests_from_the_shards_build_nothing(self):
        self.shard_wrote("etcd", meta("etcd"))
        self.shard_wrote("redis", meta("redis", "redis", "valkey"))
        manifest, built, fake = self.manifests(todo("etcd", "redis"), str(self.prebuilt))
        self.assertEqual(fake.calls, [])
        self.assertEqual(built, [])
        self.assertEqual(list(self.out.iterdir()), [])
        self.assertEqual(manifest, meta("etcd") + meta("redis", "redis", "valkey"))

    def test_a_missing_manifest_builds_that_drivers_release_host_once(self):
        self.shard_wrote("etcd", meta("etcd"))
        self.shard_wrote("mysql", meta("mysql"))
        manifest, built, fake = self.manifests(todo("etcd", "redis", "mysql"), str(self.prebuilt))
        self.assertEqual(built, ["redis"])
        # One build, the release one (the build phase takes its .gz as it is),
        # and the host it made, asked for its manifest.
        [(cmd, env), (ask, _)] = fake.calls
        self.assertEqual(cmd, ["cargo", "build", "--quiet", "-p", "dbine-plugin-host", "--release", "--target", TARGET,
                               "--no-default-features", "--features", "redis"])
        self.assertEqual(env["DBINE_DRIVER_VERSION"], ID)
        self.assertEqual(env["CARGO_TARGET_DIR"], str(self.slot))
        self.assertEqual(ask, [str(self.slot / TARGET / "release" / "dbine-plugin-host"), "--manifest"])
        self.assertEqual(sorted(p.name for p in self.out.iterdir()), [f"{host('redis')}.gz", f"{host('redis')}.manifest.json"])
        self.assertEqual(gzip.decompress((self.out / f"{host('redis')}.gz").read_bytes()), b"host redis")
        # In the drivers' order; the built-in driver the host also lists, left out.
        self.assertEqual(manifest, meta("etcd") + meta("redis") + meta("mysql"))

    def test_without_prebuilt_one_build_per_driver(self):
        manifest, built, fake = self.manifests(todo("etcd", "redis", "mysql"), None)
        self.assertEqual(built, ["etcd", "redis", "mysql"])
        self.assertEqual(fake.builds(), ["etcd", "redis", "mysql"])
        self.assertEqual(manifest, meta("etcd") + meta("redis") + meta("mysql"))

    def test_a_shards_manifest_keeps_only_its_driver(self):
        self.shard_wrote("etcd", meta("etcd") + meta("sqlite"))
        manifest, _, _ = self.manifests(todo("etcd"), str(self.prebuilt))
        self.assertEqual(manifest, meta("etcd"))

    def test_manifest_of_another_version_is_not_taken(self):
        self.shard_wrote("etcd", meta("etcd", "old"), version_id="0.9.0+p9.e6")
        manifest, built, _ = self.manifests(todo("etcd"), str(self.prebuilt))
        self.assertEqual(built, ["etcd"])
        self.assertEqual(manifest, meta("etcd"))


class ShardManifests(Case):
    def test_the_built_host_prints_its_own_manifest(self):
        fake = FakeRun()
        with mock.patch.object(bdh, "run", fake):
            file = bdh.build_host("redis", ID, TARGET, self.out, self.slot, ["cargo", "build"], "", manifest=True)
        self.assertEqual(file, f"{host('redis')}.gz")
        self.assertEqual(fake.builds(), ["redis"])
        self.assertEqual(fake.calls[-1][0], [str(self.slot / TARGET / "release" / "dbine-plugin-host"), "--manifest"])
        written = json.loads((self.out / f"{host('redis')}.manifest.json").read_text("utf-8"))
        self.assertEqual(written, meta("redis"))

    def test_a_host_for_another_system_gets_one_for_this_machine(self):
        fake = FakeRun(unrunnable=True)
        with mock.patch.object(bdh, "run", fake):
            bdh.build_host("redis", ID, TARGET, self.out, self.slot, ["cargo", "build"], "", manifest=True)
        [(run, env)] = [(c, e) for c, e in fake.calls if c[:2] == ["cargo", "run"]]
        self.assertNotIn("--target", run)
        self.assertEqual(run[run.index("--features") + 1], "redis")
        self.assertEqual(env["CARGO_TARGET_DIR"], str(self.slot))
        written = json.loads((self.out / f"{host('redis')}.manifest.json").read_text("utf-8"))
        self.assertEqual(written, meta("redis"))

    def test_without_manifest_only_the_gz(self):
        fake = FakeRun()
        with mock.patch.object(bdh, "run", fake):
            bdh.build_host("redis", ID, TARGET, self.out, self.slot, ["cargo", "build"], "")
        self.assertEqual(len(fake.calls), 1)
        self.assertEqual([p.name for p in self.out.iterdir()], [f"{host('redis')}.gz"])

    def test_the_full_run_reads_what_the_shards_wrote(self):
        fake = FakeRun()
        with mock.patch.object(bdh, "run", fake):
            self.build_hosts(self.prebuilt)(todo("etcd", "redis"))
        fake.calls.clear()
        manifest, built, fake = self.manifests(todo("etcd", "redis"), str(self.prebuilt), fake)
        self.assertEqual((fake.calls, built), ([], []))
        self.assertEqual(manifest, meta("etcd") + meta("redis"))


class ReleaseWorkflow(unittest.TestCase):
    def test_shards_hand_their_manifests_to_the_app_jobs(self):
        yml = (HERE.parent / ".github/workflows/release.yml").read_text("utf-8")
        self.assertTrue("driver-shard/*.manifest.json" in yml, "the shards' artifact leaves out the manifests")
        self.assertTrue("--prebuilt driver-prebuilt" in yml, "the app jobs don't take the shards' files")


class ShardSplit(unittest.TestCase):
    """--shard I/N: a heavy host (lancedb's fat-LTO build swings from 30 to
    over 150 minutes) gets a shard of its own; the rest share the others."""

    # The `todo` tuples of a real run hold the driver's `pkg` (crate name
    # without the `dbine-driver-` prefix), as built from crates/drivers/<pkg>.
    def todo(self, *names):
        return [(n,) for n in names]

    def names(self, part):
        return [t[0] for t in part]

    def test_heavy_matches_the_names_a_real_run_builds(self):
        crates = sorted(p.name for p in (HERE.parent / "crates/drivers").iterdir() if p.is_dir())
        self.assertIn("lancedb", crates)
        for heavy in bdh.HEAVY:
            self.assertIn(heavy, crates, f"HEAVY names {heavy!r}, which is no driver in crates/drivers")

    def test_lancedb_builds_alone_and_the_rest_share_the_other_shards(self):
        todo = self.todo("a", "b", "lancedb", "c", "d", "e", "f", "g", "h")
        parts = [self.names(bdh.shard_part(todo, i, 5)) for i in range(5)]
        self.assertEqual(parts[0], ["lancedb"])
        self.assertEqual(parts[1:], [["a", "e"], ["b", "f"], ["c", "g"], ["d", "h"]])

    def test_every_host_is_built_exactly_once(self):
        todo = self.todo(*"abcdefghijk", "lancedb", "x", "y")
        for n in range(1, 8):
            got = sorted(t for i in range(n) for t in bdh.shard_part(todo, i, n))
            self.assertEqual(got, sorted(todo), n)

    def test_without_lancedb_to_build_every_shard_shares_the_hosts(self):
        todo = self.todo("a", "b", "c", "d", "e")
        self.assertEqual([self.names(bdh.shard_part(todo, i, 5)) for i in range(5)],
                         [["a"], ["b"], ["c"], ["d"], ["e"]])

    def test_a_single_shard_builds_everything(self):
        todo = self.todo("a", "lancedb", "b")
        self.assertEqual(bdh.shard_part(todo, 0, 1), todo)


if __name__ == "__main__":
    unittest.main()
