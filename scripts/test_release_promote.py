#!/usr/bin/env python3
"""Tests of release_promote.py: python3 scripts/test_release_promote.py"""

import json
import os
import pathlib
import re
import sys
import subprocess
import tempfile
import textwrap
import unittest

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import release_promote as rp  # noqa: E402

SHA = "a" * 40
VERSION = "1.9.0"


def good_jobs():
    jobs = [{"name": n, "conclusion": "success"} for n in rp.REQUIRED_JOBS]
    for target in rp.BUILD_JOBS:
        for i in range(rp.SHARDS_PER_TARGET):
            jobs.append({"name": f"drivers {target} {i}/5", "conclusion": "success"})
    jobs += [{"name": n, "conclusion": "skipped"} for n in sorted(rp.PUBLISH_ONLY_JOBS)]
    return jobs


def good_run():
    return {
        "id": 42,
        "path": ".github/workflows/release.yml@refs/heads/release/1.9.0",
        "event": "workflow_dispatch",
        "status": "completed",
        "conclusion": "success",
        "head_sha": SHA,
    }


def good_info():
    return {"version": VERSION, "sha": SHA, "run_id": 42}


def release(draft=True, version=VERSION, drop=()):
    names = [n for n in rp.required_assets(version) if n not in drop]
    return {"tag_name": f"v{version}", "draft": draft, "assets": [{"name": n} for n in names]}


class StageTests(unittest.TestCase):
    def problems(self, run=None, jobs=None, info=None, sha=SHA, version=VERSION):
        return rp.stage_problems(run or good_run(), jobs if jobs is not None else good_jobs(), info or good_info(), sha, version)

    def test_a_green_stage_on_this_commit_passes(self):
        self.assertEqual(self.problems(), [])

    def test_a_run_that_is_not_finished_or_green_is_refused(self):
        for status, conclusion in [("in_progress", None), ("completed", "failure"), ("completed", "cancelled")]:
            run = good_run() | {"status": status, "conclusion": conclusion}
            self.assertTrue(self.problems(run=run), (status, conclusion))

    def test_a_stage_of_another_commit_is_refused(self):
        self.assertTrue(any("branch moved" in p for p in self.problems(sha="b" * 40)))

    def test_a_tag_run_or_another_workflow_is_not_a_stage(self):
        self.assertTrue(self.problems(run=good_run() | {"event": "push"}))
        self.assertTrue(self.problems(run=good_run() | {"path": ".github/workflows/ci.yml@refs/heads/main"}))

    def test_the_record_must_match_version_commit_and_run(self):
        self.assertTrue(self.problems(info=good_info() | {"version": "1.9.1"}))
        self.assertTrue(self.problems(info=good_info() | {"sha": "c" * 40}))
        self.assertTrue(self.problems(info=good_info() | {"run_id": 7}))

    def test_a_failed_or_missing_job_is_refused(self):
        jobs = good_jobs()
        jobs[2]["conclusion"] = "failure"
        self.assertTrue(self.problems(jobs=jobs))
        self.assertTrue(self.problems(jobs=[j for j in good_jobs() if j["name"] != "android-upload"]))

    def test_the_portable_manifest_job_is_required(self):
        jobs = [j for j in good_jobs() if j["name"] != "portable-manifest"]
        problems = self.problems(jobs=jobs)
        self.assertTrue(any("portable-manifest" in p for p in problems), problems)

    def test_every_driver_shard_has_to_succeed(self):
        jobs = [j for j in good_jobs() if j["name"] != "drivers macos-x64 0/5"]
        self.assertTrue(any("macos-x64" in p for p in self.problems(jobs=jobs)))
        jobs = good_jobs()
        for j in jobs:
            if j["name"] == "drivers windows-x64 0/5":
                j["conclusion"] = "cancelled"
        self.assertTrue(self.problems(jobs=jobs))

    def test_a_skipped_job_is_fine_only_when_it_only_publishes(self):
        jobs = good_jobs()
        for j in jobs:
            if j["name"] == "linux-x64":
                j["conclusion"] = "skipped"
        self.assertTrue(self.problems(jobs=jobs))

    def test_a_bad_version_is_refused(self):
        self.assertTrue(self.problems(version="v1.9.0", info=good_info() | {"version": "v1.9.0"}))


class DraftTests(unittest.TestCase):
    def test_a_complete_draft_passes(self):
        self.assertEqual(rp.draft_problems([release()], VERSION), [])

    def test_a_missing_installer_signature_or_manifest_is_named(self):
        for missing in ["latest.json", f"DBine_{VERSION}_x64-setup.exe.sig", f"DBine-{VERSION}-android.apk", "DBine_x64.app.tar.gz"]:
            problems = rp.draft_problems([release(drop=(missing,))], VERSION)
            self.assertTrue(any(missing in p for p in problems), missing)

    def test_the_portable_exe_its_payload_and_their_signatures_are_required(self):
        for missing in [
            "DBine_x64-portable.exe",
            "DBine_x64-portable.exe.sig",
            "DBine_x64-portable.exe.zst",
            "DBine_x64-portable.exe.zst.sig",
        ]:
            problems = rp.draft_problems([release(drop=(missing,))], VERSION)
            self.assertTrue(any(missing in p for p in problems), missing)

    def test_no_draft_or_two_drafts_is_refused(self):
        self.assertTrue(rp.draft_problems([], VERSION))
        self.assertTrue(rp.draft_problems([release(), release()], VERSION))

    def test_a_published_release_of_the_version_blocks_the_promotion(self):
        problems = rp.draft_problems([release(draft=False), release()], VERSION)
        self.assertTrue(any("already published" in p for p in problems))

    def test_other_versions_are_ignored(self):
        self.assertEqual(rp.draft_problems([release(version="1.8.0", draft=False), release()], VERSION), [])


class TagLookupTests(unittest.TestCase):
    def api(self, table):
        def call(repo, path):
            return table[path]
        return call

    def test_only_a_404_means_there_is_no_tag(self):
        self.assertEqual(rp.tag_sha("o/r", "v1.9.0", self.api({"git/ref/tags/v1.9.0": (404, None)})), "")

    def test_any_other_failure_is_an_error_not_an_absent_tag(self):
        def boom(repo, path):
            raise RuntimeError("HTTP 502")
        with self.assertRaises(RuntimeError):
            rp.tag_sha("o/r", "v1.9.0", boom)

    def test_a_lightweight_tag_is_its_commit(self):
        table = {"git/ref/tags/v1.9.0": (200, {"object": {"type": "commit", "sha": SHA}})}
        self.assertEqual(rp.tag_sha("o/r", "v1.9.0", self.api(table)), SHA)

    def test_an_annotated_tag_is_followed_to_its_commit(self):
        table = {
            "git/ref/tags/v1.9.0": (200, {"object": {"type": "tag", "sha": "t" * 40}}),
            f"git/tags/{'t' * 40}": (200, {"object": {"type": "commit", "sha": SHA}}),
        }
        self.assertEqual(rp.tag_sha("o/r", "v1.9.0", self.api(table)), SHA)

    def test_an_annotated_tag_that_can_t_be_read_is_an_error(self):
        table = {
            "git/ref/tags/v1.9.0": (200, {"object": {"type": "tag", "sha": "t" * 40}}),
            f"git/tags/{'t' * 40}": (404, None),
        }
        with self.assertRaises(RuntimeError):
            rp.tag_sha("o/r", "v1.9.0", self.api(table))


class SingleObjectTests(unittest.TestCase):
    """`gh api --paginate --jq` prints one object when there is only one."""

    def test_a_single_release_object_is_a_list_of_one(self):
        self.assertEqual(rp.draft_problems(release(), VERSION), [])

    def test_a_single_job_object_or_a_jobs_wrapper_both_work(self):
        with tempfile.TemporaryDirectory() as d:
            def write(name, value):
                path = os.path.join(d, name)
                with open(path, "w", encoding="utf-8") as f:
                    json.dump(value, f)
                return path
            for jobs in (good_jobs(), {"total_count": 1, "jobs": good_jobs()}):
                args = ["verify-stage", "--run", write("r.json", [good_run()]), "--jobs", write("j.json", jobs),
                        "--info", write("i.json", [good_info()]), "--sha", SHA, "--version", VERSION]
                self.assertEqual(rp.main(args), 0)
            args = ["verify-stage", "--run", write("r.json", good_run()), "--jobs", write("j.json", {"name": "route", "conclusion": "success"}),
                    "--info", write("i.json", good_info()), "--sha", SHA, "--version", VERSION]
            self.assertEqual(rp.main(args), 1)  # one job alone isn't a green stage, and it doesn't crash


class WorkflowTests(unittest.TestCase):
    """What the workflows say, checked against what the script assumes."""

    ROOT = HERE.parent / ".github" / "workflows"

    def blocks(self, text):
        """(job id, its text) of the top-level jobs of a workflow."""
        body = text.split("\njobs:\n", 1)[1]
        parts = re.split(r"(?m)^  ([A-Za-z0-9_-]+):\s*$", body)
        return list(zip(parts[1::2], parts[2::2]))

    def test_the_jobs_a_stage_skips_are_the_ones_the_check_allows_to_be_skipped(self):
        text = (self.ROOT / "release.yml").read_text(encoding="utf-8")
        gated = {name for name, block in self.blocks(text) if re.search(r"(?m)^    if: .*outputs\.publish == 'true'", block)}
        self.assertEqual(gated, rp.PUBLISH_ONLY_JOBS)

    def test_a_job_the_stage_needs_runs_even_after_a_job_it_skips(self):
        """An `if:` without a status function has an implicit success(), which a
        skipped job anywhere up the chain of `needs` turns false. A stage skips
        drivers-room, and build (which needs it) went on, but android-upload
        and portable-manifest, which need build, were skipped with it."""
        text = (self.ROOT / "release.yml").read_text(encoding="utf-8")
        blocks = dict(self.blocks(text))
        needs = {}
        for name, block in blocks.items():
            m = re.search(r"(?m)^    needs: \[?([^\]\n]*)\]?$", block)
            needs[name] = [n.strip() for n in m.group(1).split(",")] if m else []

        def ancestors(name):
            return set(needs[name]).union(*(ancestors(n) for n in needs[name]))

        checked = []
        for name, block in blocks.items():
            if name in rp.PUBLISH_ONLY_JOBS or not ancestors(name) & rp.PUBLISH_ONLY_JOBS:
                continue
            cond = re.search(r"(?m)^    if: (.*)$", block)
            self.assertRegex(cond.group(1) if cond else "", r"!cancelled\(\)", name)
            # With no implicit success(), each job it needs is checked by name.
            for needed in needs[name]:
                self.assertIn(f"needs.{needed}.result == 'success'", cond.group(1), name)
            checked.append(name)
        self.assertEqual(sorted(checked), ["android-upload", "build", "portable-manifest"])

    def test_the_required_jobs_exist_in_release_yml(self):
        text = (self.ROOT / "release.yml").read_text(encoding="utf-8")
        ids = {name for name, _ in self.blocks(text)}
        for name in ("route", "android", "android-upload"):
            self.assertIn(name, ids)
        for target in rp.BUILD_JOBS:
            self.assertIn(f"name: {target}", text)

    def packaging(self, states, failing=()):
        """Runs the packaging job's script with a fake gh; (exit code, the
        workflows it started)."""
        text = (self.ROOT / "release-promote.yml").read_text(encoding="utf-8")
        block = dict(self.blocks(text))["packaging"]
        script = textwrap.dedent(block.split("        run: |\n", 1)[1])
        with tempfile.TemporaryDirectory() as d:
            started = os.path.join(d, "started")
            cases = "\n".join(f"  *workflows/{w}.yml*) echo {s} ;;" for w, s in states.items())
            fails = "\n".join(f"  {w}.yml) exit 1 ;;" for w in failing)
            gh = os.path.join(d, "gh")
            with open(gh, "w", encoding="utf-8") as f:
                f.write(f"""#!/bin/bash
if [ "$1" = api ]; then case "$*" in
{cases}
esac; exit 0; fi
case "$*" in *aur.yml*) [[ "{states.get("aur")}" == active ]] || exit 1 ;; esac
case "$3" in
{fails}
esac
echo "$3" >> {started}
""")
            os.chmod(gh, 0o755)
            env = {**os.environ, "PATH": d + os.pathsep + os.environ["PATH"], "GITHUB_REPOSITORY": "o/r",
                   "TAG": "v1.9.0", "DEFAULT_BRANCH": "main"}
            code = subprocess.run(["bash", "-e", "-c", script], env=env, capture_output=True).returncode
            names = open(started, encoding="utf-8").read().split() if os.path.exists(started) else []
        return code, names

    def test_packaging_skips_a_workflow_disabled_by_hand(self):
        states = {"flathub": "active", "winget": "active", "aur": "disabled_manually"}
        self.assertEqual(self.packaging(states), (0, ["flathub.yml", "winget.yml"]))

    def test_packaging_starts_the_others_when_one_fails_and_still_fails(self):
        states = {"flathub": "active", "winget": "active", "aur": "active"}
        self.assertEqual(self.packaging(states), (0, ["flathub.yml", "winget.yml", "aur.yml"]))
        self.assertEqual(self.packaging(states, failing=["flathub"]), (1, ["winget.yml", "aur.yml"]))

    def test_verify_can_see_drafts_and_promotion_is_guarded(self):
        text = (self.ROOT / "release-promote.yml").read_text(encoding="utf-8")
        verify = dict(self.blocks(text))["verify"]
        # GitHub lists draft releases only to callers with push access.
        self.assertRegex(verify, r"(?m)^      contents: write")
        # The environment starts unprotected: the workflow checks the ref itself.
        self.assertIn("release/*", verify)
        self.assertRegex(dict(self.blocks(text))["promote"], r"(?m)^    needs: verify")


class TagTests(unittest.TestCase):
    def test_the_tag_is_created_when_absent_and_kept_on_the_same_commit(self):
        self.assertEqual(rp.tag_action("", SHA), "create")
        self.assertEqual(rp.tag_action(SHA, SHA), "keep")

    def test_a_tag_on_another_commit_is_never_moved(self):
        with self.assertRaises(ValueError):
            rp.tag_action("b" * 40, SHA)


class CliTests(unittest.TestCase):
    def write(self, directory, name, value):
        path = os.path.join(directory, name)
        with open(path, "w", encoding="utf-8") as f:
            f.write(value if isinstance(value, str) else json.dumps(value))
        return path

    def test_verify_stage_reads_what_gh_prints(self):
        with tempfile.TemporaryDirectory() as d:
            # `gh api --paginate --jq '.jobs[]'` prints one object per line.
            jobs = "\n".join(json.dumps(j) for j in good_jobs())
            args = ["verify-stage", "--run", self.write(d, "run.json", good_run()), "--jobs", self.write(d, "jobs.json", jobs),
                    "--info", self.write(d, "info.json", good_info()), "--sha", SHA, "--version", VERSION]
            self.assertEqual(rp.main(args), 0)
            args[args.index("--sha") + 1] = "b" * 40
            self.assertEqual(rp.main(args), 1)

    def test_verify_draft_reads_paginated_arrays(self):
        with tempfile.TemporaryDirectory() as d:
            pages = json.dumps([release(version="1.8.0", draft=False)]) + "\n" + json.dumps([release()])
            path = self.write(d, "releases.json", pages)
            self.assertEqual(rp.main(["verify-draft", "--releases", path, "--version", VERSION]), 0)

    def test_tag_plan_exit_codes(self):
        self.assertEqual(rp.main(["tag-plan", "--sha", SHA]), 0)
        self.assertEqual(rp.main(["tag-plan", "--existing", "b" * 40, "--sha", SHA]), 1)


if __name__ == "__main__":
    unittest.main()
