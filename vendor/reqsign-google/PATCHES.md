# DBine patches over reqsign-google 3.4.0

Upstream: https://crates.io/crates/reqsign-google/3.4.0 (Apache Reqsign,
https://github.com/apache/reqsign at commit
12fad6446f0b3d8f6200b4db1d98868f18b5154e; Apache-2.0, see `LICENSE` and
`NOTICE`). The published sources without `Cargo.lock`, `tests/`,
`examples/` and `testdata/`, and without their entries in `Cargo.toml`.
The unit tests in `src/` that read `testdata/` need the published crate.

## Applied

1. **`rsa` 0.10 instead of 0.9** — `Cargo.toml`, `src/sign_request.rs` (the
   V4 signed URLs) and the tests of
   `src/provide_credential/service_account_token.rs`. This crate reads a
   service account's key and signs with it. The reason, the tests and when to
   remove it: `vendor/reqsign-core/PATCHES.md`.
