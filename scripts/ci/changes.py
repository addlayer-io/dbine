#!/usr/bin/env python3
"""What a pull request needs from CI and CodeQL, from the files it changes.

    scripts/ci/changes.py --event pull_request --base <sha> --head <sha> >> "$GITHUB_OUTPUT"

The files are `git diff <base>...<head>`: what the pull request changes since it left its base
branch. A merge queue group (--event merge_group) is read the same way: its base is main as the
queue found it, its head the group's merge commit, so the files are those of the pull request and
of every one queued ahead of it. Prints one GitHub Actions output per line:

    rust=true|false   the Rust parts of `test`: the `clippy` job (format, Clippy) and `rust tests`
    web=true|false    its frontend part, the `web` job: build, lint, unit tests
    engines=[...]     the `live (<engine>)` jobs, as JSON (the engines of live-engine.sh)
    live=true|false   the `live` job: ClickHouse, MySQL and MariaDB, SQL Server
    codeql=[...]      the languages CodeQL analyzes, as JSON

Any other event (a push to main, a schedule, a run by hand) gets everything, and so does a pull
request or group whose files can't be listed. Why each one runs goes to stderr, for the job's log.
Tests: python3 scripts/ci/test_changes.py
"""

import argparse
import fnmatch
import functools
import json
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

# The events that run only what their files need: a pull request, and a merge queue group.
BY_FILES = ("pull_request", "merge_group")

# The `live-engines` matrix, in its order: scripts/ci/live-engine.sh's engines. Each one tests the
# driver crate of its name (crates/drivers/<engine>, package dbine-driver-<engine>).
ENGINES = ["postgres", "mysql", "sqlserver", "mongodb", "redis", "oracle", "elasticsearch", "neo4j",
           "qdrant", "chroma", "pinecone", "milvus", "ahnlich", "weaviate", "helixdb"]
# The driver crates the `live` job tests.
LIVE_JOB = ["clickhouse", "mysql", "sqlserver"]
CODEQL = ["actions", "javascript-typescript", "rust"]

# Patterns: one ending in "/" is a folder and everything in it; any other is fnmatch's, where "*"
# also crosses "/".

# CI's own files: a change to one runs all of CI.
CI_ITSELF = (".github/workflows/ci.yml", "scripts/ci/")

# What the Rust parts of `test` read: the Rust code and manifests, the toolchain, and the files
# the Rust code embeds (include_str!, include_bytes!) or its tests read.
RUST = (
    "*.rs", "Cargo.toml", "*/Cargo.toml", "Cargo.lock", "*/Cargo.lock",
    "rust-toolchain", "rust-toolchain.toml", ".cargo/",
    "crates/", "src-tauri/", "vendor/", "fuzz/", "mobile/src-tauri/",
    # The TLS test certificates (tests/tls).
    "tests/",
    # The backend's messages, the lint rules', the database docs' and the compare report's texts
    # (every language's: the command line writes both in the UI language), the UI languages' list,
    # the docs' logo, the driver texts (and the ones kept as they are), the docs pages tests
    # check the code against, and the UI's tab kinds, side panels, dialogs and features (telemetry's
    # module and feature lists).
    # test_changes.py finds every such file and fails on one missing here.
    "web/src/locales/*/backend.json", "web/src/locales/es/lint.json",
    "web/src/stores/tabs.ts", "web/src/stores/ui.ts", "web/src/composables/telemetry.ts",
    "web/src/locales/*/dbDocs.json", "web/src/locales/*/compare.json",
    "scripts/i18n/languages.json",
    "web/src/locales/driver.msgids.json",
    "web/public/brand/dbine-logo-horizontal.svg", "scripts/i18n/driver_texts_as_is.txt",
    "docs/engine-support.md", "docs/connection-strings.md",
)

# What its frontend part reads: web/, and the app's sample databases, which a unit test compares
# with the frontend's (web/src/composables/sampleDatabases.test.mjs).
WEB = ("web/", "src-tauri/src/samples.rs")

# What every live suite builds on, besides the crates it compiles (live_crates()): the workspace's
# manifest and lockfile, the toolchain, and the TLS servers and certificates the suites connect to.
# Not the app (src-tauri/), nor a shared or vendored crate outside live_crates(): no suite compiles
# them, so a change to one runs the Rust parts of `test` alone.
LIVE_SHARED = (
    "Cargo.toml", "Cargo.lock", "rust-toolchain", "rust-toolchain.toml", ".cargo/", "tests/",
    "scripts/tls-test-servers.sh",
)
# The driver crates the live suites test: the `live-engines` matrix and the `live` job.
LIVE_DRIVERS = sorted(set(ENGINES) | set(LIVE_JOB))

# CodeQL: its own workflow and configuration run every language; otherwise each language runs when
# a file it analyzes changes. The workflows' analysis runs on every pull request: it takes a minute
# or two, and it gives each one a code scanning result, which OpenSSF Scorecard's SAST check looks
# for on every merged pull request.
CODEQL_ITSELF = (".github/workflows/codeql.yml", ".github/codeql/", "scripts/ci/changes.py")
CODEQL_ALWAYS = ("actions",)
CODEQL_FILES = {
    "actions": (".github/workflows/", ".github/actions/", "action.yml", "*/action.yml",
                "action.yaml", "*/action.yaml"),
    "javascript-typescript": ("web/", "*.js", "*.mjs", "*.cjs", "*.jsx", "*.ts", "*.mts", "*.cts",
                              "*.tsx", "*.vue", "*.html", "*.htm"),
    "rust": ("*.rs", "Cargo.toml", "*/Cargo.toml", "Cargo.lock", "*/Cargo.lock",
             "rust-toolchain", "rust-toolchain.toml", ".cargo/"),
}

# How a crate reaches files of another one: a dependency's path in its Cargo.toml, and any path in
# its sources that leaves their folder: a module (#[path = "../../influxdb/src/…"]), an embedded
# file, a file its tests read (after CARGO_MANIFEST_DIR, as "/../…" or "{}/../…"). The latter is
# taken both from the source's folder and from the crate's.
MANIFEST_PATH = re.compile(r'\bpath\s*=\s*"([^"]+)"')
OUTSIDE_PATH = re.compile(r'"(?:\{\})?/?((?:\.\./)+[^"\s{}]+)"')

# A crate's [package] table in its Cargo.toml (up to the next table) and the name in it; a table of
# its dependencies ([dependencies], [target.'cfg(…)'.dev-dependencies], [build-dependencies.foo]…)
# and a dependency in one; a package of Cargo.lock: its name and its dependencies.
PACKAGE_TABLE = re.compile(r'^\[package\][ \t]*$(.*?)(?=^\[|\Z)', re.M | re.S)
PACKAGE_NAME = re.compile(r'^name\s*=\s*"([^"]+)"', re.M)
DEPENDENCY_TABLE = re.compile(r'\[(?:target\..+\.)?(dev-|build-)?dependencies(?:\.([\w-]+))?\]$')
DEPENDENCY = re.compile(r'"?([\w-]+)"?\s*[.=]')
RENAMED = re.compile(r'\bpackage\s*=\s*"([^"]+)"')
LOCK_NAME = re.compile(r'^name = "([^"]+)"', re.M)
LOCK_DEPENDENCIES = re.compile(r'^dependencies = \[(.*?)^\]', re.M | re.S)


def matches(path, patterns):
    return any(path.startswith(p) if p.endswith("/") else fnmatch.fnmatchcase(path, p)
               for p in patterns)


def driver_of(path):
    """The driver crate a repository path is in (crates/drivers/<crate>/…), or None."""
    parts = path.split("/")
    return parts[2] if len(parts) > 3 and parts[:2] == ["crates", "drivers"] else None


def driver_inputs(root=ROOT):
    """Each driver crate → the driver crates its tests build from, itself included."""
    drivers = root / "crates" / "drivers"

    def driver_at(base, relative):
        target = Path(os.path.normpath(base / relative))
        try:
            parts = target.relative_to(drivers).parts
        except ValueError:
            return None
        return parts[0] if parts else None

    crates = sorted(p for p in drivers.iterdir() if (p / "Cargo.toml").is_file())
    names = {crate.name for crate in crates}
    direct = {}
    for crate in crates:
        refs = {driver_at(crate, m) for m in MANIFEST_PATH.findall((crate / "Cargo.toml").read_text())}
        for source in crate.rglob("*.rs"):
            for m in OUTSIDE_PATH.findall(source.read_text(errors="replace")):
                refs |= {driver_at(source.parent, m), driver_at(crate, m)}
        direct[crate.name] = (refs & names) - {crate.name}

    inputs = {}
    for name in direct:
        seen, todo = {name}, [name]
        while todo:
            for dep in direct.get(todo.pop(), ()):
                if dep not in seen:
                    seen.add(dep)
                    todo.append(dep)
        inputs[name] = seen
    return inputs


def repo_crates(root=ROOT):
    """The crates built from this repository's folders: package name → folder, as "crates/dbine-tls/"."""
    manifests = [*root.glob("crates/*/Cargo.toml"), *root.glob("crates/drivers/*/Cargo.toml"),
                 *root.glob("vendor/*/Cargo.toml"), root / "src-tauri" / "Cargo.toml"]
    crates = {}
    for manifest in manifests:
        table = PACKAGE_TABLE.search(manifest.read_text()) if manifest.is_file() else None
        name = table and PACKAGE_NAME.search(table.group(1))
        if name:
            crates[name.group(1)] = manifest.parent.relative_to(root).as_posix() + "/"
    return crates


def dev_only(manifest):
    """The packages a Cargo.toml's text takes only as dev-dependencies: what its own tests build,
    and a crate depending on it doesn't."""
    kinds = {"": set(), "dev-": set(), "build-": set()}
    kind = table = None
    for line in manifest.splitlines():
        line = line.split("#")[0].strip()
        if line.startswith("["):
            m = DEPENDENCY_TABLE.match(line)
            kind, table = (m.group(1) or "", m.group(2)) if m else (None, None)
            if table:
                kinds[kind].add(table)
        elif kind is not None:
            # A table's own lines are its settings; a crate renamed by its key comes under its name.
            for m in (RENAMED.search(line), None if table else DEPENDENCY.match(line)):
                if m:
                    kinds[kind].add(m.group(1))
    return kinds["dev-"] - kinds[""] - kinds["build-"]


def lock_dependencies(root=ROOT):
    """Cargo.lock's packages: name → the names of its dependencies. The lockfile has every
    dependency any feature or platform can take, and the dev-dependencies of this repository's
    crates."""
    deps = {}
    for block in (root / "Cargo.lock").read_text().split("[[package]]")[1:]:
        listed = LOCK_DEPENDENCIES.search(block)
        names = re.findall(r'"([^" ]+)', listed.group(1)) if listed else []
        deps.setdefault(LOCK_NAME.search(block).group(1), set()).update(names)
    return deps


@functools.lru_cache(maxsize=None)
def live_crates(root=ROOT):
    """The folders of the crates the live suites compile, other than driver crates (driver_inputs()
    has those): every crate of this repository Cargo.lock has their driver crates depend on,
    directly or not, a vendored crate a crates.io one takes included. A tested driver crate's
    dev-dependencies count; those of a crate it depends on don't, cargo doesn't build them."""
    crates = repo_crates(root)
    deps = lock_dependencies(root)
    tested = [name for name, folder in crates.items() if driver_of(folder + "Cargo.toml") in LIVE_DRIVERS]
    seen, todo = set(tested), list(tested)
    while todo:
        name = todo.pop()
        skip = set()
        if name in crates and name not in tested:
            skip = dev_only((root / crates[name] / "Cargo.toml").read_text())
        for dep in deps.get(name, set()) - skip:
            if dep not in seen:
                seen.add(dep)
                todo.append(dep)
    return tuple(sorted(crates[name] for name in seen
                        if name in crates and not driver_of(crates[name] + "Cargo.toml")))


def everything():
    return {"rust": True, "web": True, "engines": list(ENGINES), "live": True, "codeql": list(CODEQL)}


def decide(event, files, inputs=None, shared=None):
    """({output: value}, {output: why}). `files` is None when they couldn't be listed; `inputs` is
    driver_inputs(), worked out here when a driver crate changed and it's not given; `shared` is
    live_crates(), worked out here when it's not given."""
    if event not in BY_FILES or files is None:
        why = "not a pull request" if event not in BY_FILES else "the changed files are unknown"
        return everything(), {key: f"everything: {why}" for key in everything()}

    def first(patterns):
        return next((f for f in files if matches(f, patterns)), None)

    ci_itself = first(CI_ITSELF)
    rust = ci_itself or first(RUST)
    web = ci_itself or first(WEB)
    shared = LIVE_SHARED + tuple(live_crates() if shared is None else shared)
    all_live = ci_itself or next((f for f in files if not driver_of(f) and matches(f, shared)), None)

    engines, live = [], False
    if all_live:
        engines, live = list(ENGINES), True
        because = f"all: {all_live}"
    else:
        changed = {d for d in map(driver_of, files) if d}
        if changed:
            inputs = inputs if inputs is not None else driver_inputs()
            engines = [e for e in ENGINES if inputs.get(e, {e}) & changed]
            live = any(inputs.get(d, {d}) & changed for d in LIVE_JOB)
        because = "driver crates " + ", ".join(sorted(changed))
    why = {"rust": rust, "web": web, "engines": engines and because, "live": live and because}

    codeql_itself = first(CODEQL_ITSELF)
    codeql = []
    for language in CODEQL:
        reason = codeql_itself or first(CODEQL_FILES[language])
        reason = reason or (language in CODEQL_ALWAYS and "every pull request")
        if reason:
            codeql.append(language)
            why[f"codeql {language}"] = reason

    result = {"rust": bool(rust), "web": bool(web), "engines": engines, "live": live, "codeql": codeql}
    return result, {k: v for k, v in why.items() if v}


def output_lines(result):
    for key, value in result.items():
        if isinstance(value, bool):
            yield f"{key}={'true' if value else 'false'}"
        else:
            yield f"{key}={json.dumps(value, separators=(',', ':'))}"


def changed_files(base, head):
    """The files `head` changes since its merge base with `base`, or None if git can't tell."""
    try:
        out = subprocess.run(
            ["git", "diff", "--name-only", "--no-renames", "-z", f"{base}...{head}"],
            cwd=ROOT, check=True, capture_output=True, text=True,
        ).stdout
    except (OSError, subprocess.CalledProcessError) as e:
        print(f"::warning::Can't list the changed files ({e}); running everything.", file=sys.stderr)
        return None
    return [f for f in out.split("\0") if f]


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--event", required=True, help="github.event_name")
    parser.add_argument("--base", default="", help="the pull request's or group's base commit")
    parser.add_argument("--head", default="", help="the pull request's or group's head commit")
    args = parser.parse_args(argv)

    files = None
    if args.event in BY_FILES and args.base and args.head:
        files = changed_files(args.base, args.head)
    result, why = decide(args.event, files)

    if files is not None:
        print(f"{len(files)} changed files", file=sys.stderr)
    for key, reason in why.items():
        print(f"  {key}: {reason}", file=sys.stderr)
    for line in output_lines(result):
        print(line)


if __name__ == "__main__":
    main()
