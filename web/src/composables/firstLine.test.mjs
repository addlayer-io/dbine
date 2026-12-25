// Tests for the one-line error text. Run: `node --test
// src/composables/firstLine.test.mjs` from web/ (Node 23.6+ strips the
// TypeScript types itself). Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { firstLine } from './firstLine.ts';

test('an on-connect failure shows its cause and statement first', () => {
  const m = 'El servidor rechazó el token o la contraseña (sentencia 3, ATTACH)\n'
    + 'La sentencia 3 de la configuración al conectar («ATTACH … (TOKEN ${T})») devolvió: Invalid Input Error: Authentication failed';
  assert.equal(firstLine(m), 'El servidor rechazó el token o la contraseña (sentencia 3, ATTACH)');
});

test('blank lines are skipped and one line stays as it is', () => {
  assert.equal(firstLine('\n  \n  no route to host  \nmore'), 'no route to host');
  assert.equal(firstLine('one line'), 'one line');
  assert.equal(firstLine(''), '');
});
