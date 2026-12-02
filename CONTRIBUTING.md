# Contributing to DBine

Thanks for your interest in DBine. Bug reports, engine requests, fixes and
translations are all welcome.

## Before you start

- **Bugs, ideas and questions:** open an issue with the matching template
  (bug, enhancement, driver request, question). For a bug, include the
  DBine version, your OS and the database engine and version.
- **Security issues:** don't open a public issue. Report them privately from
  the repository's **Security** tab (**Report a vulnerability**), with the
  details and a way to reproduce it.
- **Larger changes:** open an issue first so we can agree on the approach
  before you spend time on it.

## Building

The requirements and commands are in the README:
[Build](README.md#build). In short:

```bash
npm install --prefix web
cargo install tauri-cli --version "^2"
cargo tauri dev          # the app with hot reload
cargo test --workspace   # Rust tests
cd web && npx vue-tsc --noEmit && npx vite build
```

## How the code is organized

- `crates/dbine-driver`: the driver contract every engine implements.
- `crates/drivers/<engine>`: one crate per engine or protocol family. How to
  write one: [`docs/drivers.md`](docs/drivers.md).
- `crates/dbine-core`: local state and secrets.
- `src-tauri`: the desktop app's commands.
- `web/`: the Vue 3 interface.

[`AGENTS.md`](AGENTS.md) has the full conventions.

How decisions are made and who holds each role: [GOVERNANCE.md](GOVERNANCE.md).
Everyone taking part follows the [Code of Conduct](CODE_OF_CONDUCT.md).

## Rules a pull request must follow

- **Every feature works on every engine.** A new feature enters through the
  driver contract and is implemented in every driver crate. If an engine
  can't support it, list it with the reason in
  [`docs/engine-support.md`](docs/engine-support.md).
- **Every text in all UI languages.** Spanish is the source; the interface
  also ships in English, Portuguese, French, Italian, German, Russian,
  Simplified Chinese, Japanese and Korean. `python3 scripts/i18n/check.py`
  must pass.
- **Secrets never go to disk, logs or telemetry.** Passwords and tokens live
  in the system keychain or in memory only.
- **Style guides:** Rust follows rustfmt's default style (`cargo fmt`) and
  Clippy; TypeScript and Vue follow the ESLint config in
  [`web/eslint.config.js`](web/eslint.config.js) (`npm run lint` in `web/`).
- **Commits** start with `feat:`, `fix:` or `perf:`, in English.
- **User-visible changes** add a line to `CHANGELOG.md` under
  `## [Unreleased]`.
- **Tests:** add tests for what you change. Engine-specific behavior is
  tested against real servers in Docker where an image exists.

## What CI runs

A pull request runs only what its changes need. `scripts/ci/changes.py`
decides it from the files the pull request changes since it left `main`:

- **`test`**, the check a pull request needs to merge, always reports. It
  passes when every part the pull request needs passed. The parts are jobs of
  their own and run side by side, so none waits for another:
  - **`clippy`**: the format check (`cargo fmt`) and Clippy, as the workspace
    builds and as the release builds the app. Warnings are errors, so a
    warning fails `test`.
  - **`rust tests (unit)`**, **`rust tests (integration a-l)`** and
    **`rust tests (integration m-z)`**: `cargo test --workspace`, split by
    target. The first runs each crate's unit tests and the doctests; the
    other two run the integration tests (`tests/*.rs`), by the test's name.
  - **`web`**: the frontend's build, lint and unit tests.

  `clippy` and the Rust tests run when Rust code, a `Cargo.toml`,
  `Cargo.lock`, the toolchain or a file the Rust code embeds or its tests read
  changes (some locale files, `docs/engine-support.md`,
  `docs/connection-strings.md`, the TLS test certificates); `web` runs when
  `web/` changes. A pull request that changes neither, such as most
  documentation, passes `test` in seconds.
- **`live (<engine>)`**, the driver tests against real servers: only the
  engines whose driver crate changed, plus every engine whose crate builds on
  it (a change to the Elasticsearch driver also runs Qdrant, Chroma, Pinecone,
  Milvus, Weaviate and HelixDB). Every engine runs when something they all
  build on changes: another crate the suites compile (`crates/dbine-driver`,
  `crates/dbine-tls`, `crates/dbine-transfer`, and the vendored `tiberius`,
  `winauth` and `oracledb`; `changes.py` finds them in `Cargo.lock`), the
  workspace's `Cargo.toml`, `Cargo.lock`, the toolchain or the TLS test
  servers. The app (`src-tauri/`) and the other shared and vendored crates
  run no engine: no suite compiles them.
- **`live`** (ClickHouse, MySQL and MariaDB, SQL Server): when one of those
  drivers, or what they build on, changes.
- **CodeQL** analyzes Rust when Rust code or a manifest changes, and
  TypeScript/JavaScript when `web/` or another TypeScript, JavaScript, Vue or
  HTML file changes. It analyzes the workflows on every pull request: that
  takes a minute or two.
- **Security** (Trivy, the Gradle wrapper) runs on every pull request.
- A change to CI itself (`.github/workflows/ci.yml`, `scripts/ci/`) runs all
  of CI, and one to CodeQL's workflow or configuration runs every language.
- A new push to a pull request cancels the CI and CodeQL runs for the one
  before.
- The Rust jobs keep what they compiled in the Actions cache: rust-cache keeps
  the dependencies built for the tests and Clippy, and sccache the
  workspace's own crates (and, for the live jobs, their dependencies), so a
  crate whose sources and dependencies didn't change isn't compiled again.
  Neither can keep what rustc links (the test binaries, the app), which every
  run compiles. Pull requests read both caches and write neither; `main`'s
  runs fill them. Each Rust job prints `sccache --show-stats` at its end.

A push to `main` and a run by hand run everything, as do the weekly scheduled
runs of CodeQL and Security. To see what a branch would run:

```bash
python3 scripts/ci/changes.py --event pull_request --base main --head HEAD
python3 scripts/ci/test_changes.py   # the decision's tests
```

## License

DBine is licensed under the [Apache License 2.0](LICENSE). By contributing,
you agree that your contributions are licensed under the same terms
(section 5 of the license). The [NOTICE](NOTICE) file has to travel with any
redistribution, and the names "DBine" and "AddLayer" and their logos are not
licensed (section 6); [TRADEMARKS.md](TRADEMARKS.md) says how they can be used.
