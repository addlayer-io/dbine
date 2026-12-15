# DBine patches over oracledb 26.0.0-beta.4

Upstream: https://crates.io/crates/oracledb/26.0.0-beta.4 (published
sources; left out: `.github/`, `.gitignore`, `.gitattributes`, `Cargo.lock`
and `doc/images/`, none of them needed to build; a dependency's lockfile
isn't read, and the repository's scanners would take it for one of DBine's).
Oracle's thin client, used by DBine's Oracle driver (`crates/drivers/oracle`).
Every changed site is marked `PATCH(dbine)` in the source. Both fixes are
about a cached statement run again in the same session (no parse in the
execute).

## Applied

1. **No second define once the server has fetched** —
   `src/messages/execute.rs` (`resend_needed`, `post_deserialize`),
   `src/response/mod.rs` (`has_rows`).
   - A query with a CLOB, BLOB, JSON or VECTOR column needs a define: on its
     first execute the server only describes it, the client sends the
     define, and that call fetches the first rows.
   - Run again, the server can describe the cursor anew in the execute's
     response (its statistics were gathered, a grant invalidated it, a bind
     grew) while it executes and fetches with the defines it already has.
     The client took the new description as a first execute and sent the
     define again: with the fetch ended (all rows, or none, in that
     response) the server answers ORA-01002 "fetch out of sequence", and
     the statement stays cached in that state, so every later run in the
     session fails the same way; otherwise the rows of that response were
     dropped and the results came short (`GET_DDL` reading "no data found").
   - Now the define is sent again only for a statement without a cursor
     before the execute, or when the response brought neither rows nor the
     end of the fetch (the server waits for the define).
   - Found through `transfer_dates_zones_and_json` (Oracle-to-Oracle copy),
     which failed now and then in CI with ORA-01002: the table read twice in
     the session, with the automatic statistics job in between.
   - Tests (live): `crates/drivers/oracle/tests/reexecute.rs`
     (`lob_query_again_after_statistics`,
     `lob_query_again_with_a_longer_bind`) and
     `transfer_reads_again_after_statistics` in
     `crates/drivers/oracle/tests/transfer.rs`.

2. **Bit vector size of a statement run again** —
   `src/messages/execute.rs` (`pre_deserialize`). Upstream's fix in
   26.0.0-beta.6 (https://github.com/oracle/rust-oracledb/issues/80).
   - Rows that repeat a value of the previous row come with a bit vector of
     one bit per column. Its size came from the describe info, and without
     it (an execute that doesn't parse) from the count the bit vector
     carries, which is the number of columns sent. With more than 8 columns
     the client read it short and misread the rest of the response
     ("read integer of length 7…", "unknown TTC message type…").
   - The execute now takes the column count from the statement, as the
     fetch already did.
   - Test (live): `wide_lob_query_again_with_repeated_values` in
     `crates/drivers/oracle/tests/reexecute.rs`.

3. **Fetch size of an open cursor** — `src/cursor.rs`
   (`Cursor::set_fetch_array_size`), `src/statement/public.rs` and
   `src/statement/mod.rs` (`set_fetch_array_size`).
   - The rows each fetch asks for (`fetch_array_size`, 100 by default) can
     only be set before the execute, when the columns aren't known yet.
   - DBine's driver sizes it from the row's width once the execute has
     described the query: 1,000 rows per round trip for narrow rows
     instead of 100 (a capped read of 5,001 rows: 6 round trips, not 51),
     never fewer than upstream's 100.
   - Tests: `fetch_size_follows_the_row_width` in
     `crates/drivers/oracle/src/lib.rs` and the live
     `crates/drivers/oracle/tests/row_cap.rs`.

## Not patched

The release notes of 26.0.0-beta.5 and beta.6 list other fixes (a reset
started by the server, piggybacks on marker packets, statements re-parsed
after an error, which `run_statement` works around for ORA-01003). Moving
to a newer release also changes how time zone values are fetched and
bound, so it is a separate change.
