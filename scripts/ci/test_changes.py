#!/usr/bin/env python3
"""Tests of changes.py: python3 scripts/ci/test_changes.py"""

import importlib.util
import os
import pathlib
import re
import subprocess
import sys
import tempfile
import textwrap
import unittest

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parent.parent
spec = importlib.util.spec_from_file_location("changes", HERE / "changes.py")
changes = importlib.util.module_from_spec(spec)
spec.loader.exec_module(changes)

PR = "pull_request"
ALL = changes.ENGINES
INPUTS = changes.driver_inputs()  # the repository's own driver crates
# Nothing but CodeQL's analysis of the workflows, which every pull request runs.
NOTHING = {"rust": False, "web": False, "engines": [], "live": False, "codeql": ["actions"]}


def pr(*files, inputs=INPUTS):
    return changes.decide(PR, list(files), inputs)[0]


def built_on(crate):
    """The engines whose suites build the driver crate, as the repository has them now."""
    return [e for e in ALL if crate in INPUTS[e]]


class PullRequest(unittest.TestCase):
    def test_docs_only_runs_nothing(self):
        self.assertEqual(pr("docs/vectors.md", "README.md", "CHANGELOG.md", "changelog/CHANGELOG.es.md"), NOTHING)

    def test_no_change_runs_nothing(self):
        self.assertEqual(pr(), NOTHING)

    def test_web_only_runs_the_frontend_steps_and_no_live_job(self):
        r = pr("web/src/components/QueryEditor.vue", "web/src/locales/fr/editor.json", "web/package.json")
        self.assertEqual(r, {"rust": False, "web": True, "engines": [], "live": False,
                             "codeql": ["actions", "javascript-typescript"]})

    def test_qdrant_driver_runs_only_its_engine(self):
        r = pr("crates/drivers/qdrant/src/lib.rs", "crates/drivers/qdrant/tests/integration.rs")
        self.assertEqual(r, {"rust": True, "web": False, "engines": ["qdrant"], "live": False,
                             "codeql": ["actions", "rust"]})

    def test_postgres_driver_runs_every_engine_built_on_it(self):
        # MySQL's driver takes PostgreSQL's cloud authentication (#[path]), so the MySQL engine and
        # the `live` job, which tests MySQL, run too.
        r = pr("crates/drivers/postgres/src/cloud_auth.rs")
        self.assertEqual(r["engines"], built_on("postgres"))
        self.assertEqual(r["engines"], ["postgres", "mysql"])
        self.assertTrue(r["live"])

    def test_a_shared_driver_crate_runs_every_engine_that_tests_it(self):
        # A made-up repository where Redis's crate depends on PostgreSQL's.
        inputs = dict(INPUTS, redis={"redis", "postgres"}, mysql={"mysql"})
        r = pr("crates/drivers/postgres/Cargo.toml", inputs=inputs)
        self.assertEqual(r["engines"], ["postgres", "redis"])
        self.assertFalse(r["live"])

    def test_elasticsearch_driver_runs_the_vector_engines_built_on_it(self):
        r = pr("crates/drivers/elasticsearch/src/http.rs")
        self.assertEqual(r["engines"], ["elasticsearch", "qdrant", "chroma", "pinecone", "milvus", "weaviate",
                                        "helixdb"])
        self.assertFalse(r["live"])

    def test_mysql_driver_runs_its_engine_and_the_live_job(self):
        r = pr("crates/drivers/mysql/src/lib.rs")
        self.assertEqual(r["engines"], ["mysql"])
        self.assertTrue(r["live"])

    def test_clickhouse_driver_runs_only_the_live_job(self):
        r = pr("crates/drivers/clickhouse/src/lib.rs")
        self.assertEqual((r["engines"], r["live"]), ([], True))

    def test_a_file_another_driver_borrows_runs_that_driver(self):
        # Neo4j's crate compiles InfluxDB's object_pages.rs (#[path = "../../influxdb/…"]).
        self.assertEqual(pr("crates/drivers/influxdb/src/object_pages.rs")["engines"], ["neo4j"])

    def test_a_driver_no_suite_tests_runs_the_rust_steps_only(self):
        r = pr("crates/drivers/snowflake/src/lib.rs")
        self.assertEqual(r, {"rust": True, "web": False, "engines": [], "live": False, "codeql": ["actions", "rust"]})

    def test_shared_paths_run_every_engine(self):
        for f in ["crates/dbine-driver/src/lib.rs", "crates/dbine-tls/src/lib.rs", "crates/dbine-transfer/src/lib.rs",
                  "Cargo.lock", "Cargo.toml", ".github/workflows/ci.yml", "vendor/tiberius/src/lib.rs",
                  "vendor/winauth/src/lib.rs", "vendor/oracledb/src/lib.rs", "rust-toolchain.toml",
                  "scripts/ci/live-engine.sh", "tests/tls/ca.pem", "scripts/tls-test-servers.sh",
                  ".cargo/config.toml"]:
            with self.subTest(f):
                r = pr(f, "crates/drivers/qdrant/src/lib.rs")
                self.assertEqual(r["engines"], ALL)
                self.assertTrue(r["live"])
                self.assertTrue(r["rust"])

    def test_what_no_live_suite_compiles_runs_the_rust_steps_only(self):
        # The app and the crates only it builds: dbine-drivers is a dev-dependency of dbine-transfer,
        # which cargo doesn't build for a suite that depends on dbine-transfer.
        for f in ["src-tauri/src/lib.rs", "src-tauri/Cargo.toml", "src-tauri/build.rs",
                  "crates/dbine-core/src/lib.rs", "crates/dbine-drivers/src/lib.rs",
                  "crates/dbine-plugin-host/src/lib.rs", "crates/dbine-ai/src/lib.rs",
                  "vendor/duckdb/src/lib.rs", "vendor/hdbconnect_impl/src/lib.rs"]:
            with self.subTest(f):
                r = pr(f)
                self.assertEqual((r["rust"], r["engines"], r["live"]), (True, [], False))

    def test_ci_itself_runs_all_of_ci(self):
        for f in [".github/workflows/ci.yml", "scripts/ci/changes.py", "scripts/ci/test_changes.py"]:
            with self.subTest(f):
                r = pr(f)
                self.assertEqual({k: r[k] for k in ("rust", "web", "engines", "live")},
                                 {"rust": True, "web": True, "engines": ALL, "live": True})

    def test_texts_the_app_embeds_or_its_tests_read_run_the_rust_steps(self):
        for f in ["web/src/locales/de/backend.json", "web/src/locales/es/lint.json",
                  "scripts/i18n/driver_texts_as_is.txt", "docs/engine-support.md", "docs/connection-strings.md"]:
            with self.subTest(f):
                self.assertTrue(pr(f)["rust"])
                self.assertEqual(pr(f)["engines"], [])
        self.assertFalse(pr("web/src/locales/de/editor.json")["rust"])
        self.assertFalse(pr("docs/vectors.md")["rust"])

    def test_the_sample_databases_run_the_frontend_tests(self):
        self.assertTrue(pr("src-tauri/src/samples.rs")["web"])
        self.assertFalse(pr("src-tauri/src/lib.rs")["web"])

    def test_the_phone_app_and_fuzzing_run_the_rust_steps_only(self):
        for f in ["mobile/src-tauri/src/lib.rs", "fuzz/fuzz_targets/sql.rs"]:
            with self.subTest(f):
                r = pr(f)
                self.assertEqual((r["rust"], r["web"], r["engines"], r["live"]), (True, False, [], False))


class LiveCrates(unittest.TestCase):
    """What the live suites compile, from the manifests and Cargo.lock (changes.live_crates)."""

    def test_the_suites_build_on_the_driver_contract_not_the_app(self):
        shared = changes.live_crates()
        self.assertIn("crates/dbine-driver/", shared)
        self.assertNotIn("src-tauri/", shared)
        for folder in shared:
            with self.subTest(folder):
                self.assertTrue((ROOT / folder / "Cargo.toml").is_file())
                self.assertIsNone(changes.driver_of(folder + "Cargo.toml"))

    def test_a_made_up_repository(self):
        # PostgreSQL's suite: its crate depends on `shared` and on a crates.io crate that takes the
        # vendored tiberius; its own tests take `helper`. `shared`'s tests take `only-shared-tests`,
        # which cargo doesn't build for PostgreSQL's suite, and nothing a suite builds takes duckdb.
        manifests = {
            "crates/drivers/postgres": ("dbine-driver-postgres",
                                        '[dependencies]\nshared = { path = "../../shared" }\nbb8-thing = "1"\n'
                                        '\n[dev-dependencies]\nhelper = { path = "../../helper" }\n'),
            "crates/shared": ("shared", '[dev-dependencies]\nonly-shared-tests = { path = "../only-shared-tests" }\n'),
            "crates/helper": ("helper", ""),
            "crates/only-shared-tests": ("only-shared-tests", ""),
            "vendor/tiberius": ("tiberius", ""),
            "vendor/duckdb": ("duckdb", ""),
            "src-tauri": ("dbine", '[dependencies]\nshared = { path = "../crates/shared" }\nduckdb = "1"\n'),
        }
        lock = {"dbine-driver-postgres": ["shared", "bb8-thing", "helper"], "shared": ["only-shared-tests"],
                "bb8-thing": ["tiberius"], "helper": [], "only-shared-tests": [], "tiberius": [],
                "duckdb": [], "dbine": ["shared", "duckdb"]}
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            for folder, (name, deps) in manifests.items():
                (root / folder).mkdir(parents=True)
                (root / folder / "Cargo.toml").write_text(f'[package]\nname = "{name}"\n\n{deps}')
            (root / "Cargo.lock").write_text("version = 4\n" + "".join(
                f'\n[[package]]\nname = "{name}"\nversion = "1.0.0"\n'
                + ("dependencies = [\n" + "".join(f' "{d}",\n' for d in deps) + "]\n" if deps else "")
                for name, deps in lock.items()))
            self.assertEqual(changes.live_crates(root), ("crates/helper/", "crates/shared/", "vendor/tiberius/"))

    def test_dev_dependencies_only(self):
        manifest = textwrap.dedent("""\
            [package]
            name = "x"

            [dependencies]
            tokio = { version = "1", features = [
                "rt",
            ] }
            serde.workspace = true

            [dev-dependencies]
            tokio = { version = "1", features = ["full"] }
            tempfile = "3"  # scratch folders
            alias = { package = "real-name", version = "1" }

            [target.'cfg(unix)'.dev-dependencies]
            nix = "0.29"

            [dev-dependencies.big]
            version = "2"
            package = "big-real"

            [build-dependencies]
            cc = "1"

            [features]
            extra = ["dep:tempfile"]
            """)
        self.assertTrue({"tempfile", "real-name", "nix", "big-real"} <= changes.dev_only(manifest))
        self.assertFalse({"tokio", "serde", "cc", "extra"} & changes.dev_only(manifest))


class CodeQL(unittest.TestCase):
    def test_each_language_runs_when_its_files_change(self):
        self.assertEqual(pr(".github/workflows/release.yml")["codeql"], ["actions"])
        self.assertEqual(pr(".github/actions/driver-hosts/action.yml")["codeql"], ["actions"])
        self.assertEqual(pr("mobile/src/main.ts")["codeql"], ["actions", "javascript-typescript"])
        self.assertEqual(pr("vendor/oracledb/src/lib.rs")["codeql"], ["actions", "rust"])
        self.assertEqual(pr("web/src/locales/en/backend.json")["codeql"], ["actions", "javascript-typescript"])

    def test_its_own_files_run_every_language(self):
        for f in [".github/codeql/codeql-config.yml", ".github/workflows/codeql.yml", "scripts/ci/changes.py"]:
            with self.subTest(f):
                self.assertEqual(pr(f)["codeql"], changes.CODEQL)

    def test_docs_run_only_the_workflows_analysis(self):
        self.assertEqual(pr("docs/drivers.md", "SECURITY.md")["codeql"], ["actions"])


class OtherEvents(unittest.TestCase):
    def test_push_to_main_schedule_and_by_hand_run_everything(self):
        for event in ["push", "schedule", "workflow_dispatch"]:
            with self.subTest(event):
                self.assertEqual(changes.decide(event, None)[0], changes.everything())
                # Whatever the files would say.
                self.assertEqual(changes.decide(event, ["docs/x.md"], INPUTS)[0], changes.everything())
        self.assertEqual(changes.everything()["engines"], ALL)
        self.assertEqual(changes.everything()["codeql"], changes.CODEQL)

    def test_a_pull_request_whose_files_are_unknown_runs_everything(self):
        self.assertEqual(changes.decide(PR, None)[0], changes.everything())

    def test_a_merge_queue_group_runs_what_its_files_need(self):
        # The queue's group holds the pull request and every one ahead of it: the files of all of
        # them decide, exactly as one pull request with those files would.
        for files in [["docs/vectors.md"], ["web/src/App.vue"], ["crates/drivers/qdrant/src/lib.rs"],
                      ["web/src/App.vue", "crates/drivers/mysql/src/lib.rs"], []]:
            with self.subTest(files=files):
                self.assertEqual(changes.decide("merge_group", files, INPUTS)[0], pr(*files))
        self.assertEqual(changes.decide("merge_group", None)[0], changes.everything())


class Command(unittest.TestCase):
    def run_script(self, *args):
        return subprocess.run([sys.executable, str(HERE / "changes.py"), *args], cwd=ROOT,
                              check=True, capture_output=True, text=True).stdout.splitlines()

    def test_outputs_for_github(self):
        r = pr("crates/drivers/qdrant/src/lib.rs")
        self.assertEqual(list(changes.output_lines(r)),
                         ["rust=true", "web=false", 'engines=["qdrant"]', "live=false",
                          'codeql=["actions","rust"]'])

    def test_an_empty_range_runs_nothing(self):
        self.assertEqual(self.run_script("--event", PR, "--base", "HEAD", "--head", "HEAD"),
                         list(changes.output_lines(NOTHING)))

    def test_an_unknown_commit_runs_everything(self):
        out = self.run_script("--event", PR, "--base", "0" * 40, "--head", "HEAD")
        self.assertEqual(out, list(changes.output_lines(changes.everything())))

    def test_a_push_runs_everything(self):
        self.assertEqual(self.run_script("--event", "push"), list(changes.output_lines(changes.everything())))

    def test_a_merge_queue_group_reads_its_range(self):
        # What ci.yml passes for a group: main as the queue found it, and the group's merge commit.
        self.assertEqual(self.run_script("--event", "merge_group", "--base", "HEAD", "--head", "HEAD"),
                         list(changes.output_lines(NOTHING)))
        out = self.run_script("--event", "merge_group", "--base", "0" * 40, "--head", "HEAD")
        self.assertEqual(out, list(changes.output_lines(changes.everything())))
        # Without its range (an older ci.yml), a group runs everything.
        self.assertEqual(self.run_script("--event", "merge_group"),
                         list(changes.output_lines(changes.everything())))


class InStep(unittest.TestCase):
    """The lists above stay true to the files they describe."""

    def test_engines_are_the_ones_live_engine_sh_runs(self):
        script = (ROOT / "scripts/ci/live-engine.sh").read_text()
        cases = set(re.findall(r"^  ([a-z0-9_]+)\)$", script, re.M))
        self.assertEqual(cases, set(ALL))
        for engine in ALL:
            self.assertTrue((ROOT / "crates/drivers" / engine / "Cargo.toml").is_file(), engine)

    def test_live_job_drivers_are_the_ones_ci_yml_tests(self):
        ci = (ROOT / ".github/workflows/ci.yml").read_text()
        self.assertEqual(set(re.findall(r"cargo test -p dbine-driver-(\w+)", ci)), set(changes.LIVE_JOB))

    def test_files_the_rust_code_reads_run_the_rust_steps(self):
        # Every path in the Rust code that leaves its folder (changes.OUTSIDE_PATH), taken from the
        # source's folder and from its crate's: each tracked file it reaches is a Rust input.
        tracked = subprocess.run(["git", "ls-files", "-z"], cwd=ROOT, check=True, capture_output=True,
                                 text=True).stdout.split("\0")
        under = {}  # each tracked folder → its files
        for f in tracked:
            for i in range(f.count("/")):
                under.setdefault(f.rsplit("/", i + 1)[0], []).append(f)
        tracked = set(tracked)
        found = set()
        for top in ["crates", "src-tauri", "mobile/src-tauri", "fuzz"]:
            for source in (ROOT / top).rglob("*.rs"):
                if "target" in source.relative_to(ROOT).parts:
                    continue
                crate = next(p for p in source.parents if (p / "Cargo.toml").is_file() or p == ROOT)
                for path in changes.OUTSIDE_PATH.findall(source.read_text(errors="replace")):
                    for base in {source.parent, crate}:
                        rel = os.path.relpath(os.path.normpath(base / path), ROOT).replace(os.sep, "/")
                        found.update([rel] if rel in tracked else under.get(rel, []))
        # The scan finds what it should. (src-tauri/build.rs reads every language's backend.json,
        # dbDocs.json and compare.json by joining paths, which the scan can't see: changes.RUST lists
        # those three by name.)
        for known in ["web/src/locales/en/compare.json", "docs/engine-support.md", "tests/tls/ca.pem",
                      "web/src/locales/driver.msgids.json", "crates/drivers/influxdb/src/object_pages.rs"]:
            self.assertIn(known, found)
        for path in sorted(found):
            with self.subTest(path):
                self.assertTrue(changes.matches(path, changes.RUST))

    def test_files_the_live_suites_read_run_every_engine(self):
        # Every path the sources of a crate a suite compiles reach outside the driver crates (a
        # module, an embedded file, a file its tests read) runs every engine.
        shared = changes.LIVE_SHARED + changes.live_crates()
        crates = [ROOT / "crates/drivers" / d for d in changes.LIVE_DRIVERS] + [ROOT / f for f in changes.live_crates()]
        found = set()
        for crate in crates:
            for source in crate.rglob("*.rs"):
                if "target" in source.relative_to(ROOT).parts:
                    continue
                for path in changes.OUTSIDE_PATH.findall(source.read_text(errors="replace")):
                    for base in {source.parent, crate}:
                        target = pathlib.Path(os.path.normpath(base / path))
                        if target.exists() and target.is_relative_to(ROOT):
                            found.add(target.relative_to(ROOT).as_posix())
        self.assertIn("tests/tls/ca.pem", found)
        for path in sorted(found):
            with self.subTest(path):
                self.assertTrue(changes.driver_of(path + "/x") or changes.matches(path, shared)
                                or changes.matches(path + "/", shared))

    def test_files_the_frontend_tests_read_run_the_frontend_steps(self):
        read = re.compile(r"""join\(here,\s*['"]([^'"]+)['"]""")
        found = set()
        for test in (ROOT / "web/src").rglob("*.test.mjs"):
            for m in read.findall(test.read_text()):
                p = pathlib.Path(os.path.normpath(test.parent / m))
                if p.exists():
                    found.add(p.relative_to(ROOT).as_posix())
        self.assertIn("src-tauri/src/samples.rs", found)
        for path in sorted(found):
            with self.subTest(path):
                self.assertTrue(changes.matches(path, changes.WEB))


if __name__ == "__main__":
    unittest.main()
