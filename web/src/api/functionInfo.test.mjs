// Tests for reading a function catalog (functionInfo.ts). Run:
// `node --test src/api/functionInfo.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readCatalog } from './functionInfo.ts';

const F = (name, kind, extra = {}) => ({ name, kind, args: '', returns: '', description: '', schema: '', ...extra });

test('a procedure travels as a command with its flag and reads as a procedure', () => {
  const wire = [
    F('upper', 'scalar'),
    F('cerrar_mes', 'command', { schema: 'public', args: '(p_mes date)', procedure: true }),
    F('HSET', 'command'),
  ];
  const read = readCatalog(wire);
  assert.deepEqual(read.map((f) => [f.name, f.kind]), [['upper', 'scalar'], ['cerrar_mes', 'procedure'], ['HSET', 'command']]);
  assert.equal(read[1].schema, 'public');
  // A list without procedures is the same list.
  const plain = [F('upper', 'scalar')];
  assert.equal(readCatalog(plain), plain);
});
