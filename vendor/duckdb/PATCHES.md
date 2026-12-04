# DBine patches over duckdb 1.20000.2

Upstream: https://crates.io/crates/duckdb/1.20000.2 (published sources, all
files kept but `Cargo.lock`; the license file comes from the upstream
repository, https://github.com/duckdb/duckdb-rs at commit
a8bc7f2de45d8dbaf4b9853c85481722eb4fd699, the one the crate was published
from, since the published crate doesn't ship it). Used by DBine's DuckDB
driver (`crates/drivers/duckdb`). Every changed site is marked
`PATCH(dbine)` in the source.

## Applied

1. **`TIME_NS` values** — `src/row.rs` (`Row::value_ref_internal`: the new
   arm, and a note in place of the commented-out one in the list of types
   "not supported by duckdb"). DuckDB hands a `TIME_NS` column (what a Parquet `TIME` in nanoseconds
   reads as) over as Arrow `Time64(Nanosecond)`, and only
   `Time64(Microsecond)` had an arm: reading one, alone or inside a list,
   array, struct, map or union, panicked with "internal error: entered
   unreachable code: invalid value: Time64(ns)"
   ([DBine #260](https://github.com/addlayer-io/dbine/issues/260)). It now
   reads as `ValueRef::Time64(TimeUnit::Nanosecond, nanos)`. The rest of the
   crate already takes that unit without a panic: `ValueRef::to_owned` and
   `Value` keep it, `TimeUnit::to_micros` converts it, binding and appending
   send it as microseconds (as they do every `Time64`), and `FromSql` for
   integers, `Decimal` and (with `chrono`) `NaiveTime` refuse it with
   `InvalidType`, as they do any type they don't read. duckdb-rs 1.20001.0
   still has the gap.
   - Tests, in DBine's driver (vendored crates aren't workspace members, so
     their own tests don't run with `cargo test --workspace`):
     `tests::time_ns_keeps_its_nanoseconds` (a top-level, `NULL`, list and
     struct `TIME_NS` through the driver's query path and its transfer
     read) and `tests::every_type_reads_without_panicking` (a value of every
     type `duckdb_types()` lists, alone, in a list and in a struct).
2. **Preparing without running** — `src/lib.rs`
   (`Connection::prepare_single`) and `src/inner_connection.rs`
   (`InnerConnection::prepare_single`). `prepare` extracts the statements
   of its text and *runs* every one but the last, then prepares that one,
   so preparing a text DuckDB's parser reads as several statements runs
   them. DBine's "Verificar sintaxis" prepares one statement to learn
   whether it parses, and must never run anything: `prepare_single`
   extracts the same way but prepares only a text that is exactly one
   statement, and answers `Ok(None)`, running nothing, for several. A
   parse error still comes back as the extraction's error. duckdb-rs
   1.20001.0 still runs the intermediate statements.
   - Test, in DBine's driver:
     `tests::prepare_single_runs_no_statement_before_the_last`.

## Updating

A new duckdb-rs replaces this folder with its published sources and applies
again each patch upstream doesn't have yet; the driver's `=` version, the
root `[patch.crates-io]` entry and `crates/drivers/duckdb/src/loader.rs`
(`VERSION`, the library DuckDB downloads) move together.
