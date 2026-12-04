// Tests for the note being typed in the ER diagram's side panel. Run:
// `node --test src/composables/diagramNotes.test.mjs` from web/. Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { nextTick, ref } from 'vue';
import { useNoteDraft } from './diagramNotes.ts';

test('a note being typed survives a save of the diagram, and follows the selected table', async () => {
  const selected = ref('a');
  const notes = ref({ a: 'uno' });
  const sent = [];
  const n = useNoteDraft(selected, () => notes.value, (k, t) => sent.push([k, t]));
  assert.equal(n.draft.value, 'uno');
  n.draft.value = 'uno y medio';
  notes.value = { a: 'uno' }; // an autosave finished: a new object, the same text
  await nextTick();
  assert.equal(n.draft.value, 'uno y medio', 'not wiped');
  n.save();
  assert.deepEqual(sent, [['a', 'uno y medio']]);
  notes.value = { a: 'otro', b: 'dos' }; // changed elsewhere: the stored text of this table changed
  await nextTick();
  assert.equal(n.draft.value, 'otro');
  selected.value = 'b';
  await nextTick();
  assert.equal(n.draft.value, 'dos');
});
