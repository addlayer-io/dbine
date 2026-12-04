// Tests for the formatter's output (formatCode.ts): the built-in profile is
// pinned to the output DBine gave before profiles existed, a profile reaches
// every sql-formatter option, and only SQL/CQL editors take profiles. Run:
// `node --test src/composables/formatCode.test.mjs` from web/ (Node 23.6+
// strips the TypeScript types itself). Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';
import { format } from 'sql-formatter';

// formatCode.ts imports its siblings without an extension (as Vite does):
// resolve them to the .ts files. Texts come back as their keys.
register('data:text/javascript,' + encodeURIComponent(`
const stubs = {
  '../stores/settings': 'export const useSettingsStore = () => ({ get: (k, d) => d, set() {} });',
  './i18nLabels': 'export const rt = (k) => k;',
};
export async function resolve(spec, ctx, next) {
  if (stubs[spec]) return { url: 'data:text/javascript,' + encodeURIComponent(stubs[spec]), shortCircuit: true };
  if (spec.startsWith('.') && !/\\.[cm]?[jt]s$/.test(spec)) return next(spec + '.ts', ctx);
  return next(spec, ctx);
}`));
const { formatCode, profilesApply } = await import('./formatCode.ts');
const { DEFAULT_PROFILE, toFormatOptions } = await import('./formatProfiles.ts');

const PARAM = String.raw`\{\{[^{}]+\}\}`;
// Today's call, written out: the default profile must give exactly this.
const today = (text, language) =>
  format(text, { language, tabWidth: 2, keywordCase: 'preserve', linesBetweenQueries: 1, paramTypes: { custom: [{ regex: PARAM }] } });
const SAMPLE =
  "select a, count(*) as n from orders o join items i on i.order_id = o.id where o.total > {{min}} and o.status = 'paid' group by a; select 1";

test('the default profile formats exactly as before profiles existed', async () => {
  assert.equal(
    await formatCode(SAMPLE, 'sql', 'postgres'),
    "select\n  a,\n  count(*) as n\nfrom\n  orders o\n  join items i on i.order_id = o.id\nwhere\n  o.total > {{min}}\n  and o.status = 'paid'\ngroup by\n  a;\n\nselect\n  1",
  );
  for (const [dialect, language] of [
    ['postgres', 'postgresql'],
    ['mysql', 'mysql'],
    ['oracle', 'plsql'],
    ['', 'sql'],
    ['clickhouse', 'clickhouse'],
    ['bigquery', 'bigquery'],
    ['snowflake', 'snowflake'],
    ['duckdb', 'duckdb'],
  ]) {
    assert.equal(await formatCode(SAMPLE, 'sql', dialect), today(SAMPLE, language), dialect);
    assert.equal(await formatCode(SAMPLE, 'sql', dialect, DEFAULT_PROFILE), today(SAMPLE, language), dialect);
  }
  // T-SQL GO batches, as before.
  assert.equal(
    await formatCode('select a from t\nGO\nselect b from u\nGO', 'sql', 'mssql'),
    'select\n  a\nfrom\n  t\nGO\n\nselect\n  b\nfrom\n  u\nGO\n',
  );
  assert.deepEqual(toFormatOptions(DEFAULT_PROFILE), {
    tabWidth: 2,
    useTabs: false,
    keywordCase: 'preserve',
    dataTypeCase: 'preserve',
    functionCase: 'preserve',
    identifierCase: 'preserve',
    indentStyle: 'standard',
    logicalOperatorNewline: 'before',
    expressionWidth: 50,
    linesBetweenQueries: 1,
    denseOperators: false,
    newlineBeforeSemicolon: false,
  });
});

test('a profile reaches every sql-formatter option, and {{params}} stay whole', async () => {
  const team = {
    ...DEFAULT_PROFILE,
    id: 't',
    name: 'Equipo',
    keywordCase: 'upper',
    dataTypeCase: 'upper',
    functionCase: 'lower',
    tabWidth: 4,
    logicalOperatorNewline: 'after',
    linesBetweenQueries: 2,
    denseOperators: true,
    newlineBeforeSemicolon: true,
  };
  assert.equal(
    await formatCode(SAMPLE, 'sql', 'postgres', team),
    "SELECT\n    a,\n    count(*) AS n\nFROM\n    orders o\n    JOIN items i ON i.order_id=o.id\nWHERE\n    o.total>{{min}} AND\n    o.status='paid'\nGROUP BY\n    a\n;\n\n\nSELECT\n    1",
  );
  assert.equal(
    await formatCode('create table t (id int, name varchar(10)); select cast(id as bigint) from t', 'sql', 'postgres', {
      ...DEFAULT_PROFILE,
      keywordCase: 'upper',
      dataTypeCase: 'upper',
    }),
    'CREATE TABLE t (id INT, name VARCHAR(10));\n\nSELECT\n  cast(id AS BIGINT)\nFROM\n  t',
  );
  assert.equal(
    await formatCode('select a from t where x=1 and y=2', 'sql', '', { ...DEFAULT_PROFILE, useTabs: true }),
    'select\n\ta\nfrom\n\tt\nwhere\n\tx = 1\n\tand y = 2',
  );
  assert.equal(
    await formatCode('select a from t where x = 1', 'sql', '', { ...DEFAULT_PROFILE, identifierCase: 'upper' }),
    'select\n  A\nfrom\n  T\nwhere\n  X = 1',
  );
  assert.equal(
    await formatCode('select a from t where x = 1 and y = 2', 'sql', '', { ...DEFAULT_PROFILE, indentStyle: 'tabularLeft' }),
    'select    a\nfrom      t\nwhere     x = 1\nand       y = 2',
  );
  assert.equal(
    await formatCode('select a from t', 'cql', '', { ...DEFAULT_PROFILE, keywordCase: 'upper' }),
    'SELECT\n  a\nFROM\n  t',
  );
});

test('profiles apply to SQL and CQL editors only', () => {
  assert.equal(profilesApply('sql', 'postgres'), true);
  assert.equal(profilesApply(undefined, ''), true);
  assert.equal(profilesApply('cql', ''), true);
  assert.equal(profilesApply('json', ''), false);
  assert.equal(profilesApply('redis', 'q'), false);
  assert.equal(profilesApply('sql', 'q'), false);
  assert.equal(profilesApply('dax', ''), false);
});

const { splitBatches } = await import('./formatCode.ts');

test('T-SQL: a GO inside a no-format region stays in it, untouched', async () => {
  const text =
    'select a from t\nGO\n/* sql-formatter-disable */\nselect   1\nGO\nselect   2\n/* sql-formatter-enable */\nselect b from u\nGO';
  assert.equal(
    await formatCode(text, 'sql', 'mssql'),
    'select\n  a\nfrom\n  t\nGO\n\n/* sql-formatter-disable */\nselect   1\nGO\nselect   2\n/* sql-formatter-enable */\nselect\n  b\nfrom\n  u\nGO\n',
  );
  // A GO only inside a region: no batch separator is added.
  const inner = '/* sql-formatter-disable */\nselect   1\nGO\nselect   2\n/* sql-formatter-enable */\nselect b from u';
  assert.equal(splitBatches(inner), null);
  assert.equal(
    await formatCode(inner, 'sql', 'mssql'),
    '/* sql-formatter-disable */\nselect   1\nGO\nselect   2\n/* sql-formatter-enable */\nselect\n  b\nfrom\n  u',
  );
  assert.deepEqual(splitBatches('a\nGO\nb'), ['a', 'b']);
  assert.equal(splitBatches('select 1'), null);
});

test('a no-format region is kept as written; without its end it runs to the end', async () => {
  assert.equal(
    await formatCode(
      'select a from t;\n/* sql-formatter-disable */\nselect   x,y   from  keep_me;\n/* sql-formatter-enable */\nselect b from u',
      'sql',
      'postgres',
    ),
    'select\n  a\nfrom\n  t;\n\n/* sql-formatter-disable */\nselect   x,y   from  keep_me;\n/* sql-formatter-enable */\nselect\n  b\nfrom\n  u',
  );
  assert.equal(
    await formatCode('select a from t;\n/* sql-formatter-disable */\nselect   x,y   from  keep_me', 'sql', 'postgres'),
    'select\n  a\nfrom\n  t;\n\n/* sql-formatter-disable */\nselect   x,y   from  keep_me',
  );
});

test('{{params}} format whole on T-SQL and every other dialect', async () => {
  const text = "select a from t where b = {{min}} and c = '{{not a param}}'";
  for (const dialect of ['mssql', 'sybase', 'postgres', 'mysql', 'oracle', 'sqlite']) {
    const out = await formatCode(text, 'sql', dialect, DEFAULT_PROFILE);
    assert.equal(out.split('{{min}}').length, 2, `${dialect}: ${out}`);
    assert.match(out, /= \{\{min\}\}\n/, dialect);
    assert.ok(out.includes("'{{not a param}}'"), `${dialect}: ${out}`);
  }
  // A parameter weighs its own length: near expressionWidth, the layout is
  // the one it had before (a longer stand-in would break the list).
  const near = 'select a from t where x in (' + 'b'.repeat(36) + ', {{min}})';
  assert.equal(await formatCode(near, 'sql', 'postgres'), today(near, 'postgresql'));
  // The case options don't touch it; a name that looks like a stand-in stays itself.
  assert.equal(
    await formatCode('select _0___ from t where b = {{min}}', 'sql', 'mssql', { ...DEFAULT_PROFILE, keywordCase: 'upper', identifierCase: 'upper' }),
    'SELECT\n  _0___\nFROM\n  T\nWHERE\n  B = {{min}}',
  );
});

const { keepTrailingNewlines } = await import('./formatCode.ts');

test('the formatted text keeps the line breaks the original ended with, never doubled', () => {
  assert.equal(keepTrailingNewlines('select 1\nfrom t\n', 'select\n  1\nfrom\n  t'), 'select\n  1\nfrom\n  t\n');
  assert.equal(keepTrailingNewlines('select 1\nfrom t', 'select\n  1\nfrom\n  t'), 'select\n  1\nfrom\n  t');
  assert.equal(keepTrailingNewlines('select a from t\nGO\n', 'select\n  a\nfrom\n  t\nGO\n'), 'select\n  a\nfrom\n  t\nGO\n');
  assert.equal(keepTrailingNewlines('x\r\n\r\n', 'y'), 'y\r\n\r\n');
});

// Every dialect but T-SQL's (which failed on parameters before), with its sql-formatter language.
const DIALECTS = {
  postgres: 'postgresql', mysql: 'mysql', mariadb: 'mariadb', sqlite: 'sqlite', oracle: 'plsql', db2: 'db2', hive: 'hive',
  sparksql: 'spark', databricks: 'spark', trino: 'trino', snowflake: 'snowflake', bigquery: 'bigquery', redshift: 'redshift',
  n1ql: 'n1ql', duckdb: 'duckdb', tidb: 'tidb', singlestore: 'singlestoredb', clickhouse: 'clickhouse', '': 'sql',
};

test('{{params}} format as before on every dialect, wherever they are', async () => {
  const same = [
    'select t.{{col}} from t',
    'select -{{a}} from t',
    'select {{a}}-1, {{a}} - 1, -{{a}}',
    'select * from {{schema}}.users',
    'select {{a}}.{{b}} from t',
    'select {{a}}::int',
    'select {{fn}}(x) from t',
    'select * from t where a in ({{ids}})',
    "select '{{a}}', \"{{b}}\" from t -- {{c}}\n/* {{d}} */",
    'select {{ a b }} from t',
    'select {{a}} as {{alias}} from t',
    'select {{a}} {{b}} from t',
    'select * from t where x = 1 limit {{n}}',
    'select coalesce({{very_long_parameter_name_here}}, {{another_long_param}}, {{third_param_name}}) as v from t',
    'select {{x}}, sum({{y}}) over (partition by {{z}}) from t group by {{x}} having sum({{y}}) > {{min}}',
    "select {{a}}->'k', {{a}}->>'k' from t",
    'select {{a}}*{{b}}, {{a}}/2, {{a}}%3',
    'select {{a}} is null, not {{b}}',
    'update t set a = {{a}}, b = {{b}} where id = {{id}}',
  ];
  for (const text of same) {
    for (const [dialect, language] of Object.entries(DIALECTS)) {
      let before;
      try { before = today(text, language); } catch { continue; }
      assert.equal(await formatCode(text, 'sql', dialect), before, `${dialect}: ${text}`);
    }
  }
});

test('{{params}} stay whole next to a name, another parameter or brackets (where the old output split them)', async () => {
  for (const [dialect, language] of Object.entries(DIALECTS)) {
    assert.equal(await formatCode('select sales_{{year}} from t', 'sql', dialect), 'select\n  sales_{{year}}\nfrom\n  t', dialect);
    assert.equal(await formatCode('select {{a}}{{b}}', 'sql', dialect), 'select\n  {{a}}{{b}}', dialect);
    let before = null;
    try { before = today('select {{arr}}[1] from t', language); } catch { /* the dialect has no [] */ }
    // SQLite reads `[1]` as a quoted name, as before; elsewhere it's a subscript.
    const subscript = dialect === 'sqlite' ? before : 'select\n  {{arr}}[1]\nfrom\n  t';
    if (before) assert.equal(await formatCode('select {{arr}}[1] from t', 'sql', dialect), subscript, dialect);
  }
});

test("a parse error names the user's {{parameters}}, never their stand-ins", async () => {
  await assert.rejects(formatCode('select * from t where y = :{{b}} or x = (((', 'sql', 'redshift'), (e) => {
    assert.match(e.message, /\{\{b\}\}|\(\(\(/);
    assert.doesNotMatch(e.message, /x\d+x|_\d+_/i);
    return true;
  });
  await assert.rejects(formatCode('select {{arr}}[{{i}}] from t', 'sql', 'mysql'), (e) => {
    assert.match(e.message, /\[\{\{i\}\}\]/);
    return true;
  });
  // The parser cuts what it quotes: a stand-in cut short comes back as the
  // start of its parameter, as the parser quoted it before.
  const text = 'select array[{{a}}, {{b}}]';
  let before = '';
  try { today(text, 'mysql'); } catch (e) { before = e.message; }
  await assert.rejects(formatCode(text, 'sql', 'mysql'), (e) => {
    assert.equal(e.message.split('\n')[0], before.split('\n')[0]);
    return true;
  });
});
