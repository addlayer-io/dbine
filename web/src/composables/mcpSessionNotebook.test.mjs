// Tests for mcpSessionNotebook.ts. Run: `node --test src/composables/mcpSessionNotebook.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';

// The module imports its sibling without an extension (as Vite does): add it for Node.
register('data:text/javascript,' + encodeURIComponent(
  "export async function resolve(s, c, n) { return n(/^\\.\\.?\\//.test(s) && !/\\.[a-z]+$/.test(s) ? s + '.ts' : s, c); }",
));

const { fenced, sessionNotebook } = await import('./mcpSessionNotebook.ts');

const text = {
  title: (s) => `TITLE ${s.client}`,
  summary: (s) => `SUMMARY ${s.calls}`,
  explored: (items) => `EXPLORED\n${items}`,
  plan: () => 'PLAN',
  wrote: (at, rows) => `WROTE ${at} ${rows}`,
  rejected: (timeout) => (timeout ? 'TIMEOUT' : 'REJECTED'),
  refused: () => 'REFUSED',
  failed: (e) => `FAILED ${e}`,
  notKept: (summary) => `NOTKEPT ${summary}`,
};
const time = (iso) => `@${iso}`;
const session = { client: 'Claude Code', first_id: 1, last_id: 99, start: 't0', end: 't9', connections: ['ventas'], calls: 9, reads: 3, writes: 1, rejected: 1, errors: 1 };
let id = 0;
const call = (tool, extra = {}) => ({
  id: ++id, at: `t${id}`, client: 'Claude Code', connection: 'ventas', database: 'shop', tool, summary: '', code: null, ok: true, rows: null, error: null, ...extra,
});

test('an agent session becomes text, SQL cells on its targets and its writes as text', () => {
  const nb = sessionNotebook(session, [
    call('list_connections', { connection: '' }),
    call('list_objects', { summary: 'shop' }),
    call('list_objects', { summary: 'shop' }),
    call('describe_object', { summary: 'shop.clientes' }),
    call('run_query:enforced', { code: 'SELECT count(*) FROM clientes' }),
    call('explain:enforced', { code: 'SELECT * FROM pedidos', connection: 'dw', database: '' }),
    call('run_query:request', { code: 'SELECT fn()' }),
    call('run_query:rejected', { code: 'SELECT fn()', ok: false }),
    call('run_query', { code: 'SELECT nope', ok: false, error: 'no such column' }),
    call('execute:request', { code: "UPDATE clientes SET activo = 0 WHERE id = 7" }),
    call('execute:approved', { code: "UPDATE clientes SET activo = 0 WHERE id = 7", rows: 1 }),
    call('execute:timeout', { code: 'DELETE FROM clientes', ok: false }),
    call('sample_rows', { summary: 'shop.pedidos' }),
  ], text, time);

  const kinds = nb.cells.map((c) => c.kind);
  assert.deepEqual(kinds, ['markdown', 'markdown', 'sql', 'markdown', 'sql', 'markdown', 'markdown', 'markdown', 'markdown', 'markdown']);
  assert.equal(nb.cells[0].source, '## TITLE Claude Code\n\nSUMMARY 9');
  // What it only looked at: one list, without repeats, before its first query.
  assert.equal(nb.cells[1].source, 'EXPLORED\n- `list_connections`\n- `list_objects` ventas › shop\n- `describe_object` ventas › shop.clientes');
  // Its reads: SQL cells on the connection and database it used.
  assert.equal(nb.cells[2].source, 'SELECT count(*) FROM clientes');
  assert.deepEqual(nb.cells[2].target, { connection: 'ventas', database: 'shop', environment: null });
  assert.equal(nb.cells[3].source, 'PLAN');
  assert.deepEqual(nb.cells[4].target, { connection: 'dw', database: null, environment: null });
  // A rejected read is text, and so is a failed one, after its error.
  assert.equal(nb.cells[5].source, 'REJECTED\n\n```sql\nSELECT fn()\n```');
  assert.equal(nb.cells[6].source, 'FAILED no such column\n\n```sql\nSELECT nope\n```');
  // Writes never as SQL cells: "Run all" can't run them again.
  assert.equal(nb.cells[7].source, 'WROTE @t11 1\n\n```sql\nUPDATE clientes SET activo = 0 WHERE id = 7\n```');
  assert.equal(nb.cells[8].source, 'TIMEOUT\n\n```sql\nDELETE FROM clientes\n```');
  assert.ok(!nb.cells.some((c) => c.kind === 'sql' && /UPDATE|DELETE/.test(c.source)));
  // What it looked at last closes the notebook.
  assert.equal(nb.cells[9].source, 'EXPLORED\n- `sample_rows` ventas › shop.pedidos');
  // New cells go where its first query went; no results kept from the agent.
  assert.deepEqual(nb.target, { connection: 'ventas', database: 'shop', environment: null });
  assert.ok(nb.cells.every((c) => c.result === null));
  assert.equal(new Set(nb.cells.map((c) => c.id)).size, nb.cells.length, 'cell ids are unique');
});

test('a query the log did not keep whole says so instead of a broken cell', () => {
  const nb = sessionNotebook(session, [call('run_query:enforced', { code: null, summary: '[shop] SELECT …' })], text, time);
  assert.deepEqual(nb.cells.map((c) => c.kind), ['markdown', 'markdown']);
  assert.equal(nb.cells[1].source, 'NOTKEPT [shop] SELECT …');
  assert.equal(nb.target, null);
});

test('a session with no queries is its title and what it looked at', () => {
  const nb = sessionNotebook(session, [call('list_databases'), call('list_databases')], text, time);
  assert.deepEqual(nb.cells.map((c) => c.kind), ['markdown', 'markdown']);
  assert.equal(nb.cells[1].source, 'EXPLORED\n- `list_databases` ventas');
});

test('code with backticks keeps its fence closed', () => {
  assert.equal(fenced('select 1'), '```sql\nselect 1\n```');
  assert.equal(fenced('db.c.find({ a: "```" })', 'js'), '````js\ndb.c.find({ a: "```" })\n````');
});

test("a task agent's session: its start isn't a call, and what nobody could approve is text", () => {
  const nb = sessionNotebook({ ...session, client: 'Tarea «Cierre»' }, [
    call('agent:start', { connection: '', database: '', summary: 'Revisión' }),
    call('execute:no_user', { code: 'DELETE FROM clientes', ok: false }),
    call('execute:no_approval', { code: 'UPDATE clientes SET activo = 1', rows: 3 }),
    call('run_query:no_user', { code: 'SELECT fn()', ok: false }),
  ], text, time);
  assert.deepEqual(nb.cells.map((c) => c.source), [
    '## TITLE Tarea «Cierre»\n\nSUMMARY 9',
    'REJECTED\n\n```sql\nDELETE FROM clientes\n```',
    `WROTE @t${id - 1} 3\n\n\`\`\`sql\nUPDATE clientes SET activo = 1\n\`\`\``,
    'REJECTED\n\n```sql\nSELECT fn()\n```',
  ]);
});

test('only a read that ran becomes a SQL cell: a write the read tools refused, or a failed read, is text', () => {
  const nb = sessionNotebook(session, [
    call('run_query:refused', { code: 'DELETE FROM clientes', ok: false, error: 'only reads' }),
    call('explain:refused', { code: 'DROP TABLE pedidos', ok: false, error: 'only reads' }),
    // A refused phase is never a cell, whatever the entry says of the call.
    call('run_query:refused', { code: 'TRUNCATE clientes' }),
    // As earlier versions logged a refused write: no phase, only the failure.
    call('run_query', { code: 'UPDATE clientes SET activo = 0', ok: false, error: 'only reads' }),
    // A read that failed on the server.
    call('run_query:enforced', { code: 'SELECT * FROM nope', ok: false, error: 'no such table: nope' }),
    call('explain:approved', { code: 'SELECT * FROM nada', ok: false, error: 'no such table: nada' }),
    call('run_query:refused', { code: null, ok: false, error: 'only reads', summary: '[shop] DELETE …' }),
    // A read that ran is still a cell on its target.
    call('run_query:enforced', { code: 'SELECT count(*) FROM clientes', connection: 'dw', database: 'ventas' }),
  ], text, time);
  assert.deepEqual(nb.cells.map((c) => c.source), [
    '## TITLE Claude Code\n\nSUMMARY 9',
    'REFUSED\n\n```sql\nDELETE FROM clientes\n```',
    'REFUSED\n\n```sql\nDROP TABLE pedidos\n```',
    'REFUSED\n\n```sql\nTRUNCATE clientes\n```',
    'FAILED only reads\n\n```sql\nUPDATE clientes SET activo = 0\n```',
    'FAILED no such table: nope\n\n```sql\nSELECT * FROM nope\n```',
    'FAILED no such table: nada\n\n```sql\nSELECT * FROM nada\n```',
    'REFUSED',
    'SELECT count(*) FROM clientes',
  ]);
  const sql = nb.cells.filter((c) => c.kind === 'sql');
  assert.deepEqual(sql.map((c) => c.source), ['SELECT count(*) FROM clientes']);
  assert.deepEqual(sql[0].target, { connection: 'dw', database: 'ventas', environment: null });
  // New cells go where the first read that ran went.
  assert.deepEqual(nb.target, { connection: 'dw', database: 'ventas', environment: null });
});
