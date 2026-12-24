// Tests for importMatch.ts. Run: `node --test src/composables/importMatch.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { CUSTOM_KEY, EXISTING_ROWS, appendOnly, defaultKeyId, hasKey, keyColumns, keyOptions, matchProblem, modeUnavailable, unmappedKeyColumns } from './importMatch.ts';

const orders = {
  columns: ['id', 'tenant', 'number', 'email', 'total'],
  primary_key: { name: 'orders_pkey', columns: ['id'] },
  indexes: [
    { name: 'orders_tenant_number', columns: ['tenant', 'number'], unique: true, filter: null },
    { name: 'orders_total', columns: ['total'], unique: false, filter: null },
    { name: 'orders_email_live', columns: ['email'], unique: true, filter: 'deleted_at IS NULL' },
    { name: 'orders_id_again', columns: ['ID'], unique: true, filter: null },
  ],
};

test('the keys are the primary key, then each unique key; partial and repeated ones are left out', () => {
  const k = keyOptions(orders);
  assert.deepEqual(k.map((o) => o.id), ['pk', 'unique:orders_tenant_number']);
  assert.deepEqual(k[1].columns, ['tenant', 'number']);
  assert.equal(defaultKeyId(orders), 'pk');
  assert.ok(hasKey(orders));
});

test('without a primary key the first unique key is the default; without any there is none', () => {
  const noPk = { ...orders, primary_key: null };
  assert.equal(defaultKeyId(noPk), 'unique:orders_tenant_number');
  const bare = { columns: ['a', 'b'], primary_key: null, indexes: [] };
  assert.equal(defaultKeyId(bare), '');
  assert.equal(hasKey(bare), false);
  assert.deepEqual(keyOptions(null), []);
});

test('the chosen key gives its columns; custom gives the user pick', () => {
  assert.deepEqual(keyColumns(orders, 'pk', []), ['id']);
  assert.deepEqual(keyColumns(orders, 'unique:orders_tenant_number', []), ['tenant', 'number']);
  assert.deepEqual(keyColumns(orders, CUSTOM_KEY, ['email']), ['email']);
  assert.deepEqual(keyColumns(orders, 'unique:gone', []), []);
});

test('every column of a composite key must be mapped', () => {
  assert.deepEqual(unmappedKeyColumns(['tenant', 'number'], ['TENANT', 'total', '']), ['number']);
  const p = matchProblem('upsert', ['tenant', 'number'], ['tenant', 'total'], true);
  assert.equal(p.key, 'importData:existing.errors.unmapped');
  assert.equal(p.values.columns, 'number');
  assert.equal(matchProblem('upsert', ['tenant', 'number'], ['tenant', 'number', 'total'], true), null);
});

test('insert never needs a key; the others need one the table has', () => {
  assert.equal(matchProblem('insert', [], [], false), null);
  for (const mode of ['update', 'upsert', 'insert_new']) {
    assert.equal(matchProblem(mode, ['id'], ['id', 'total'], false).key, 'importData:existing.errors.noKey');
    assert.equal(matchProblem(mode, [], ['id', 'total'], true).key, 'importData:existing.errors.pickKey');
  }
});

test('update needs a column besides the key; insert new and upsert do not', () => {
  assert.equal(matchProblem('update', ['id'], ['id'], true).key, 'importData:existing.errors.nothingToUpdate');
  assert.equal(matchProblem('update', ['id'], ['ID', 'total'], true), null);
  assert.equal(matchProblem('insert_new', ['id'], ['id'], true), null);
  assert.equal(matchProblem('upsert', ['id'], ['id'], true), null);
});

test('an engine whose rows only take new ones offers neither update nor upsert, from its capability alone', () => {
  // InfluxDB (`all`): every object; ksqlDB (`except_tables`): its streams, not its tables.
  assert.equal(appendOnly('all', 'measurement'), true);
  assert.equal(appendOnly('except_tables', 'stream'), true);
  assert.equal(appendOnly('except_tables', 'table'), false);
  assert.equal(appendOnly('except_tables', undefined), false);
  assert.equal(appendOnly('no', 'table'), false);
  assert.equal(appendOnly(undefined, 'stream'), false);

  const offered = (only) => EXISTING_ROWS.filter((m) => !modeUnavailable(m, true, only));
  assert.deepEqual(offered(true), ['insert', 'insert_new']);
  assert.deepEqual(offered(false), ['insert', 'update', 'upsert', 'insert_new']);
  assert.equal(modeUnavailable('upsert', true, true), 'importData:existing.errors.appendOnly');
  // No key comes first: nothing but "insert all" without one.
  assert.equal(modeUnavailable('insert_new', false, true), 'importData:existing.errors.noKey');
  // The dialog won't start a picked update there either.
  assert.deepEqual(matchProblem('update', ['time'], ['time', 'v'], true, true), { key: 'importData:existing.errors.appendOnly' });
  assert.equal(matchProblem('insert_new', ['time'], ['time', 'v'], true, true), null);
});
