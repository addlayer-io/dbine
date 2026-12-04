// Tests for the keystroke rule of confirmations: the key press that opened a
// dialog never answers it. Run: `node --test src/composables/confirmKeys.test.mjs`
// from web/. Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { keystrokeGuard } from './confirmKeys.ts';

const down = (key, repeat = false) => ({ type: 'keydown', key, repeat });
const press = (key) => ({ type: 'keypress', key, repeat: false });
const up = (key) => ({ type: 'keyup', key, repeat: false });

test('the Enter that opened a confirmation reaches nothing in it: its keypress, its auto-repeat or its key-up', () => {
  const g = keystrokeGuard();
  const box = {};
  assert.equal(g.allows(down('Enter'), null), true, 'the press itself goes to the search field');
  // The keydown handler opened the box and moved the focus to its button.
  g.entered(box);
  assert.equal(g.allows(press('Enter'), box), false, 'its keypress would click the focused confirm button');
  assert.equal(g.allows(down('Enter', true), box), false, 'holding it: the auto-repeat would confirm');
  assert.equal(g.allows(down('Enter', true), box), false);
  assert.equal(g.allows(up('Enter'), box), false, 'its key-up (@keyup.enter) neither');
});

test('a deliberate Enter, pressed after the confirmation opened, answers it', () => {
  const g = keystrokeGuard();
  const box = {};
  g.allows(down('Enter'), null);
  g.entered(box);
  g.allows(press('Enter'), box);
  g.allows(up('Enter'), box);
  assert.equal(g.allows(down('Enter'), box), true);
  assert.equal(g.allows(press('Enter'), box), true);
  assert.equal(g.allows(down('Enter', true), box), true, 'held after a fresh press: still this press');
  assert.equal(g.allows(up('Enter'), box), true);
});

test('the opening key held through the key-up of another doesn\'t matter: each key has its own press', () => {
  const g = keystrokeGuard();
  const box = {};
  g.allows(down('Enter'), null);
  g.entered(box);
  // Space pressed fresh inside the box: allowed; the old Enter still isn't.
  assert.equal(g.allows(down(' '), box), true);
  assert.equal(g.allows(up(' '), box), true);
  assert.equal(g.allows(down('Enter', true), box), false);
});

test('Space held while a confirmation opens can\'t press its button (repeat, then key-up clicks)', () => {
  const g = keystrokeGuard();
  const box = {};
  g.allows(down(' '), null);
  g.entered(box);
  assert.equal(g.allows(press(' '), box), false);
  assert.equal(g.allows(down(' ', true), box), false);
  assert.equal(g.allows(up(' '), box), false);
});

test('Cmd/Ctrl+Enter is the same Enter key: its auto-repeat is held back too', () => {
  const g = keystrokeGuard();
  const box = {};
  assert.equal(g.allows({ type: 'keydown', key: 'Meta', repeat: false }, null), true);
  g.allows(down('Enter'), null);
  g.entered(box);
  assert.equal(g.allows(down('Enter', true), box), false);
  // The modifier's own events always pass (other screens track it).
  assert.equal(g.allows({ type: 'keyup', key: 'Meta', repeat: false }, box), true);
});

test('a key pressed inside an open dialog acts there; reopening the dialog asks for a new press', () => {
  const g = keystrokeGuard();
  const dialog = {};
  g.entered(dialog);
  assert.equal(g.allows(down('Enter'), dialog), true);
  // That Enter confirmed it, it closed, and the same dialog opened again
  // (the next statement to confirm) while the key is still down.
  g.entered(dialog);
  assert.equal(g.allows(down('Enter', true), dialog), false);
  assert.equal(g.allows(up('Enter'), dialog), false);
  assert.equal(g.allows(down('Enter'), dialog), true);
});

test('a confirmation over another dialog: the Enter pressed in the first can\'t answer the second', () => {
  const g = keystrokeGuard();
  const form = {};
  const box = {};
  g.entered(form);
  assert.equal(g.allows(down('Enter'), form), true, 'Enter in the form opens a confirmation');
  g.entered(box);
  assert.equal(g.allows(press('Enter'), box), false);
  assert.equal(g.allows(down('Enter', true), box), false);
});

test('outside dialogs, and keys other than Enter and Space, nothing changes', () => {
  const g = keystrokeGuard();
  const box = {};
  g.allows(down('Enter'), null);
  g.entered(box);
  assert.equal(g.allows(press('Enter'), null), true, 'a keypress outside every dialog');
  assert.equal(g.allows(down('Enter', true), null), true);
  for (const key of ['Escape', 'Tab', 'a', 'ArrowDown', 'Delete']) {
    assert.equal(g.allows(down(key, true), box), true, key);
    assert.equal(g.allows(up(key), box), true, key);
  }
});

test('a key whose press was never seen can\'t act inside a dialog', () => {
  const g = keystrokeGuard();
  const box = {};
  g.entered(box);
  assert.equal(g.allows(up('Enter'), box), false);
  assert.equal(g.allows(down('Enter', true), box), false);
  // A dialog that had the focus before anything was recorded: a fresh press works.
  const before = {};
  assert.equal(g.allows(down('Enter'), before), true);
});
