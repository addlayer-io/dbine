# DBine patches over reqsign-core 3.3.4

Upstream: https://crates.io/crates/reqsign-core/3.3.4 (Apache Reqsign,
https://github.com/apache/reqsign at commit
12fad6446f0b3d8f6200b4db1d98868f18b5154e; Apache-2.0, see `LICENSE` and
`NOTICE`). The published sources, all files kept but `Cargo.lock`.

DBine's LanceDB driver (`crates/drivers/lancedb`) takes it through Lance and
OpenDAL, which sign in to object stores with it, along with
`vendor/reqsign-google` and `vendor/reqsign-azure-storage`, patched for the
same reason. Every changed site is marked `PATCH(dbine)` in the source.

## Applied

1. **`rsa` 0.10 instead of 0.9** — `Cargo.toml` and `src/jwt.rs`
   (`encode_rs256`, `encode_rs256_pem`). `rsa` 0.9 leaks timing in
   private-key operations (RUSTSEC-2023-0071, "Marvin"; fixed in 0.10.0), and
   this function signs with the user's private key: the JWT of a Google
   service account and the assertion of an Azure client certificate. No
   reqsign 3.x moves to 0.10, and OpenDAL 0.59, which Lance uses (15.0.0
   too), can't take reqsign 4.
   - The public functions take `rsa` 0.10's `PrivateKey`. The signature is
     the same (PKCS#1 v1.5 is deterministic), still computed with blinding,
     now with the random numbers `rsa` takes from the system by default.
   - A signing error is returned; it used to panic.
   - Tests, in DBine's driver (vendored crates aren't workspace members, so
     their own tests don't run with `cargo test --workspace`):
     `crates/drivers/lancedb/tests/object_store_signing.rs`, with a
     signature recorded from the unpatched crate.

## Updating

Remove the three folders, and their lines in the root `[patch.crates-io]`,
when Lance moves to an OpenDAL that uses reqsign 4 (OpenDAL 0.60 does):
reqsign 4 no longer depends on `rsa`.
