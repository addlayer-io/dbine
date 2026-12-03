#!/usr/bin/env python3
"""Tests of platform_check.py: python3 scripts/ci/test_platform_check.py"""

import importlib.util
import pathlib
import unittest

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("platform_check", HERE / "platform_check.py")
pc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pc)

AVAILABLE = pc.downloadable()


def drivers_of(result):
    seen = []
    for e in result["matrix"]["include"]:
        for d in e["drivers"].split(","):
            if d not in seen:
                seen.append(d)
    return seen


def run(*files):
    return pc.decide(list(files))[0]


class PlatformCheck(unittest.TestCase):
    def test_built_in_driver_is_not_a_host(self):
        self.assertNotIn("sqlite", AVAILABLE)
        self.assertIn("lancedb", AVAILABLE)
        self.assertTrue(set(pc.REPRESENTATIVE) <= set(AVAILABLE))

    def test_docs_only_builds_nothing(self):
        r = run("README.md", "web/src/App.vue")
        self.assertFalse(r["hosts"])
        self.assertFalse(r["android"])
        self.assertEqual(r["matrix"]["include"], [])

    def test_one_driver_builds_only_it_on_every_platform(self):
        r = run("crates/drivers/lancedb/src/lib.rs")
        self.assertEqual(drivers_of(r), ["lancedb"])
        self.assertEqual({e["target"] for e in r["matrix"]["include"]},
                         {"x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu", "aarch64-apple-darwin"})
        self.assertFalse(r["android"])

    def test_windows_builds_and_others_check(self):
        modes = {e["target"]: e["mode"] for e in run("crates/drivers/lancedb/src/lib.rs")["matrix"]["include"]}
        self.assertEqual(modes["x86_64-pc-windows-msvc"], "build")
        self.assertEqual(modes["x86_64-unknown-linux-gnu"], "check")

    def test_contract_change_adds_the_representative_set(self):
        r = run("crates/dbine-driver/src/lib.rs", "crates/drivers/etcd/src/lib.rs")
        self.assertTrue(set(pc.REPRESENTATIVE) | {"etcd"} <= set(drivers_of(r)))

    def test_lockfile_is_shared_and_android(self):
        r = run("Cargo.lock")
        self.assertTrue(set(pc.REPRESENTATIVE) <= set(drivers_of(r)))
        self.assertTrue(r["android"])

    def test_tauri_pins_trigger_android_only(self):
        for f in ("web/package.json", "mobile/package.json", "src-tauri/tauri.conf.json", "mobile/src-tauri/Cargo.toml"):
            r = run(f)
            self.assertTrue(r["android"], f)
            self.assertFalse(r["hosts"], f)

    def test_init_scripts_the_android_job_installs_trigger_android_only(self):
        # The job copies them into ~/.gradle/init.d (Maven Central through Google's mirror).
        r = run(".github/gradle/maven-central-mirror.gradle")
        self.assertTrue(r["android"])
        self.assertFalse(r["hosts"])

    def test_groups_are_chunked(self):
        r = pc.decide(None, every=True)[0]
        self.assertEqual(drivers_of(r), AVAILABLE)
        for e in r["matrix"]["include"]:
            size = 4 if e["target"].endswith("windows-msvc") else 8
            self.assertLessEqual(len(e["drivers"].split(",")), size)

    def test_unknown_files_build_everything(self):
        r, _ = pc.decide(None)
        self.assertEqual(drivers_of(r), AVAILABLE)
        self.assertTrue(r["android"])

    def test_driver_that_builds_from_another_follows_it(self):
        inputs, driver_of = pc.driver_inputs()
        for crate, ins in inputs.items():
            if len(ins) > 1:
                dep = next(i for i in ins if i != crate)
                got, _ = pc.select([f"crates/drivers/{dep}/src/x.rs"], False, AVAILABLE, inputs, driver_of)
                self.assertIn(crate, got) if crate in AVAILABLE else None


if __name__ == "__main__":
    unittest.main()
