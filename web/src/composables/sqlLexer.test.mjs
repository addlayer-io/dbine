// Tests for the shared SQL lexer (sqlLexer.ts): where comments end, per
// dialect. Run: `node --test src/composables/sqlLexer.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { lexRegions, lexSyntax, maskCode } from './sqlLexer.ts';

/** The comments of `doc` as the `dialect`'s lexer reads them. */
const comments = (doc, dialect) =>
  lexRegions(doc, lexSyntax('sql', dialect)).filter((r) => r.kind === 'comment').map((r) => doc.slice(r.start, r.end));

test('block comments nest where the server nests them', () => {
  // Db2 12.1.5 returns 1 for this (tests/db2.rs in the ODBC driver), as do
  // PostgreSQL, SQL Server, Sybase and ClickHouse.
  const doc = 'SELECT :a /* x /* y */ :b */ FROM t';
  for (const dialect of ['db2', 'postgres', 'mssql', 'sybase', 'clickhouse']) {
    assert.deepEqual(comments(doc, dialect), ['/* x /* y */ :b */'], dialect);
    assert.equal(maskCode(doc, lexSyntax('sql', dialect)), 'SELECT :a                    FROM t', dialect);
  }
  // Unclosed: it runs to the end, as on the server.
  assert.deepEqual(comments('SELECT 1 /* a /* b */ FROM t', 'db2'), ['/* a /* b */ FROM t']);
});

test("block comments don't nest elsewhere", () => {
  for (const dialect of ['mysql', 'oracle', 'sqlite']) {
    assert.deepEqual(comments('SELECT 1 /* x /* y */ :b */ FROM t', dialect), ['/* x /* y */'], dialect);
  }
  // `/*/` doesn't close what it opens.
  assert.deepEqual(comments('SELECT 1 /*/ a */ FROM t', 'db2'), ['/*/ a */']);
});
