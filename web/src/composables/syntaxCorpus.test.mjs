// The built-in SQL snippets as plain SQL, for the syntax check's
// false-positive corpus (src-tauri/src/lint/syntax_corpus_tests.rs): every
// snippet of every dialect the local parser checks must read as valid SQL.
// This test keeps src-tauri/src/lint/syntax_corpus/snippets.json equal to
// the snippets; after changing them, refresh it with
// `UPDATE_SYNTAX_CORPUS=1 node --test src/composables/syntaxCorpus.test.mjs`
// from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, writeFileSync } from 'node:fs';

const { snippetsFor } = await import('./snippets.ts');

/** A snippet's body as plain text: `${n:text}` → text when it's a number or
 *  `*`, else `x<n>` (a name); `${n}` and `${}` → ''. */
export function expand(body) {
  return body.replace(/\$\{(\d*)(?::([^}]*))?\}/g, (_, n, text) => {
    if (text === undefined || n === '') return '';
    return /^(\d+|\*)$/.test(text) ? text : `x${n}`;
  });
}

/** The DriverInfo.dialect hints of the engines the local parser checks. */
const DIALECTS = ['postgres', 'mysql', 'mssql', 'sqlite', 'snowflake', 'bigquery', 'clickhouse', 'standard', 'hive', 'databricks', 'sparksql', 'oracle', 'teradata'];

function corpus() {
  return Object.fromEntries(
    DIALECTS.map((dialect) => [dialect, snippetsFor({ id: '', language: 'sql', dialect }, []).map((s) => expand(s.body))]),
  );
}

test('expanding a snippet keeps numbers and stars and names its fields', () => {
  assert.equal(expand('SELECT TOP ${2:100} *\nFROM ${1:table}${}'), 'SELECT TOP 100 *\nFROM x1');
  assert.equal(expand('WITH ${1:name} AS (SELECT ${2:*} FROM ${3:table})'), 'WITH x1 AS (SELECT * FROM x3)');
});

test('the syntax corpus holds every built-in SQL snippet', () => {
  const file = new URL('../../../src-tauri/src/lint/syntax_corpus/snippets.json', import.meta.url);
  if (process.env.UPDATE_SYNTAX_CORPUS) writeFileSync(file, JSON.stringify(corpus(), null, 2) + '\n');
  assert.deepEqual(JSON.parse(readFileSync(file, 'utf8')), corpus(), 'run with UPDATE_SYNTAX_CORPUS=1');
});
