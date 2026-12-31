# DBine patches over reqsign-azure-storage 3.3.2

Upstream: https://crates.io/crates/reqsign-azure-storage/3.3.2 (Apache Reqsign,
https://github.com/apache/reqsign at commit
12fad6446f0b3d8f6200b4db1d98868f18b5154e; Apache-2.0, see `LICENSE` and
`NOTICE`). The published sources without `Cargo.lock`, `tests/`,
`examples/`, and without their entries in `Cargo.toml`.

## Applied

1. **`rsa` 0.10 instead of 0.9** — `Cargo.toml` and
   `src/provide_credential/client_certificate.rs`. This crate reads a client
   certificate's private key, and `reqsign-core` signs with it. The reason,
   the tests and when to remove it: `vendor/reqsign-core/PATCHES.md`.
