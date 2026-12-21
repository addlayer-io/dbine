#!/usr/bin/env python3
"""Checks that decide whether a staged release may be promoted.

A release is built once, by `release.yml` run by hand with a `version`
(the stage: everything is built and signed from one commit, and nothing
users can see is published). `release-promote.yml` then publishes that same
build, without building again. These checks run first and read only: if one
fails, nothing has been published.

Commands (each reads JSON files that the workflow got with `gh api`, and
exits 1 listing every problem it found):

  release_promote.py verify-stage --run run.json --jobs jobs.json \\
      --info stage-info.json --sha SHA --version X.Y.Z
      The stage run is a finished, fully green run of release.yml, made by
      hand on this very commit, for this version.
  release_promote.py verify-draft --releases releases.json --version X.Y.Z
      The stage left a draft release `vX.Y.Z` with every installer, its
      signature, the phone app and latest.json.
  release_promote.py tag-sha --repo OWNER/NAME --tag vX.Y.Z
      Prints the commit the tag points to (an annotated tag is followed to its
      commit), or nothing when the tag doesn't exist: only a 404 means that,
      any other failure is an error.
  release_promote.py tag-plan --existing SHA --sha SHA
      Prints `create` when the tag doesn't exist, `keep` when it is already
      on this commit. Another commit is an error: a tag never moves.

Tests: python3 scripts/test_release_promote.py
"""

import argparse
import json
import re
import subprocess
import sys

# The jobs of release.yml that must have succeeded in the stage. The shards
# (`drivers <name> <n>/5`) are checked by their count.
BUILD_JOBS = ["windows-x64", "macos-arm64", "macos-x64", "linux-x64"]
REQUIRED_JOBS = ["route", "android", "android-upload", *BUILD_JOBS, "portable-manifest"]
SHARDS_PER_TARGET = 5
# Jobs that only publish: a stage skips them.
PUBLISH_ONLY_JOBS = {"drivers-room", "release-page", "prune-drivers", "provenance"}

VERSION = re.compile(r"^\d+\.\d+\.\d+$")


def read_json(path):
    """A JSON document, or the NDJSON/concatenated arrays `gh api --paginate` prints."""
    with open(path, encoding="utf-8") as f:
        text = f.read().strip()
    if not text:
        return []
    try:
        return json.loads(text)
    except json.JSONDecodeError:
        pass
    items, dec, i = [], json.JSONDecoder(), 0
    while i < len(text):
        value, end = dec.raw_decode(text, i)
        items.extend(value if isinstance(value, list) else [value])
        i = end
        while i < len(text) and text[i].isspace():
            i += 1
    return items


def as_list(value):
    """A list of documents, whether the file held one object or several."""
    if isinstance(value, list):
        return value
    return [] if value in (None, "") else [value]


def as_dict(value):
    """One document, whether the file held it alone or in a list."""
    if isinstance(value, list):
        return value[0] if value else {}
    return value or {}


def stage_problems(run, jobs, info, sha, version):
    """Why the stage run can't be promoted (empty list: it can)."""
    run, info = as_dict(run), as_dict(info)
    problems = []
    if not VERSION.match(version or ""):
        problems.append(f"'{version}' is not a version (X.Y.Z).")
    if (run.get("path") or "").split("@")[0] != ".github/workflows/release.yml":
        problems.append(f"Run {run.get('id')} is not a run of release.yml ({run.get('path')}).")
    if run.get("event") != "workflow_dispatch":
        problems.append(f"Run {run.get('id')} was started by '{run.get('event')}', not by hand: a tag run publishes by itself.")
    if run.get("status") != "completed" or run.get("conclusion") != "success":
        problems.append(f"Run {run.get('id')} is {run.get('status')}/{run.get('conclusion')}, not completed/success.")
    if run.get("head_sha") != sha:
        problems.append(f"The stage built {run.get('head_sha')} and this run is on {sha}: the branch moved, stage again.")
    if info.get("version") != version:
        problems.append(f"The stage was for version {info.get('version')}, not {version}.")
    if info.get("sha") != sha:
        problems.append(f"The stage's own record says commit {info.get('sha')}, not {sha}.")
    if str(info.get("run_id")) != str(run.get("id")):
        problems.append(f"The stage record belongs to run {info.get('run_id')}, not {run.get('id')}.")

    by_name = {}
    for job in jobs:
        by_name.setdefault(job.get("name"), []).append(job.get("conclusion"))
    for name, results in by_name.items():
        for result in results:
            if result == "success":
                continue
            if result == "skipped" and name in PUBLISH_ONLY_JOBS:
                continue
            problems.append(f"Job '{name}' ended {result}.")
    for name in REQUIRED_JOBS:
        if "success" not in by_name.get(name, []):
            problems.append(f"Job '{name}' has no successful result in the stage.")
    for target in BUILD_JOBS:
        done = sum(1 for n, r in by_name.items() if n.startswith(f"drivers {target} ") for x in r if x == "success")
        if done != SHARDS_PER_TARGET:
            problems.append(f"Driver shards for {target}: {done} of {SHARDS_PER_TARGET} succeeded.")
    return problems


def required_assets(version):
    """Names the stage's draft release must hold (the names of a published one)."""
    v = version
    installers = [
        f"DBine_{v}_x64-setup.exe",
        "DBine_x64-portable.exe",
        # The portable exe's self-update payload (scripts/portable_exe.py).
        "DBine_x64-portable.exe.zst",
        f"DBine_{v}_amd64.AppImage",
        "DBine_aarch64.app.tar.gz",
        "DBine_x64.app.tar.gz",
    ]
    plain = [
        "latest.json",
        f"DBine-{v}-android.apk",
        f"DBine_{v}_aarch64.dmg",
        f"DBine_{v}_x64.dmg",
        f"DBine_{v}_amd64.deb",
        f"DBine-{v}-1.x86_64.rpm",
    ]
    return plain + installers + [f"{n}.sig" for n in installers]


def draft_problems(releases, version):
    """Why the staged draft release can't be published (empty list: it can)."""
    tag = f"v{version}"
    releases = as_list(releases)
    same = [r for r in releases if r.get("tag_name") == tag]
    published = [r for r in same if not r.get("draft")]
    drafts = [r for r in same if r.get("draft")]
    problems = []
    if published:
        problems.append(f"Release {tag} is already published: nothing to promote.")
    if len(drafts) != 1:
        problems.append(f"Expected one draft release {tag}, found {len(drafts)}.")
        return problems
    names = {a.get("name") for a in drafts[0].get("assets", [])}
    for name in required_assets(version):
        if name not in names:
            problems.append(f"The draft {tag} lacks {name}.")
    return problems


def gh_api(repo, path):
    """`gh api repos/<repo>/<path>` as (status, document): 404 is (404, None),
    any other failure raises."""
    done = subprocess.run(["gh", "api", f"repos/{repo}/{path}"], capture_output=True, text=True)
    if done.returncode == 0:
        return 200, json.loads(done.stdout)
    if "HTTP 404" in done.stderr or "Not Found" in done.stderr:
        return 404, None
    raise RuntimeError(f"gh api repos/{repo}/{path} failed: {done.stderr.strip() or done.returncode}")


def tag_sha(repo, tag, api=gh_api):
    """The commit a tag points to, or "" when there is no such tag. An
    annotated tag is an object of its own: follow it to its commit."""
    status, ref = api(repo, f"git/ref/tags/{tag}")
    if status == 404:
        return ""
    obj = ref["object"]
    for _ in range(5):
        if obj["type"] != "tag":
            return obj["sha"]
        status, annotated = api(repo, f"git/tags/{obj['sha']}")
        if status == 404:
            raise RuntimeError(f"Tag {tag} points to a tag object {obj['sha']} that can't be read.")
        obj = annotated["object"]
    raise RuntimeError(f"Tag {tag} is a chain of tag objects longer than 5.")


def tag_action(existing, sha):
    """`create`, `keep`, or an error string for a tag that is on another commit."""
    if not existing:
        return "create"
    if existing == sha:
        return "keep"
    raise ValueError(f"Tag is on {existing}, not on {sha}: a tag never moves.")


def report(problems):
    for p in problems:
        print(f"::error::{p}")
    return 1 if problems else 0


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("verify-stage")
    p.add_argument("--run", required=True)
    p.add_argument("--jobs", required=True)
    p.add_argument("--info", required=True)
    p.add_argument("--sha", required=True)
    p.add_argument("--version", required=True)
    p = sub.add_parser("verify-draft")
    p.add_argument("--releases", required=True)
    p.add_argument("--version", required=True)
    p = sub.add_parser("tag-sha")
    p.add_argument("--repo", required=True)
    p.add_argument("--tag", required=True)
    p = sub.add_parser("tag-plan")
    p.add_argument("--existing", default="")
    p.add_argument("--sha", required=True)
    args = ap.parse_args(argv)

    if args.cmd == "verify-stage":
        run = as_dict(read_json(args.run))
        jobs = read_json(args.jobs)
        jobs = jobs.get("jobs", []) if isinstance(jobs, dict) and "jobs" in jobs else as_list(jobs)
        info = as_dict(read_json(args.info))
        return report(stage_problems(run, jobs, info, args.sha, args.version))
    if args.cmd == "verify-draft":
        return report(draft_problems(read_json(args.releases), args.version))
    if args.cmd == "tag-sha":
        try:
            print(tag_sha(args.repo, args.tag))
        except RuntimeError as e:
            return report([str(e)])
        return 0
    try:
        print(tag_action(args.existing, args.sha))
    except ValueError as e:
        return report([str(e)])
    return 0


if __name__ == "__main__":
    sys.exit(main())
