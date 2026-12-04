// The value viewer shows values from the database, which anyone with write
// access to a table controls: an SVG with a script, XML with markup, text
// that reads like HTML. It must never turn a value into markup. This test
// reads the viewer's components and fails on anything that inserts markup or
// embeds a document, and checks the picture is a single <img> over a blob URL
// (an SVG in <img> runs no script and loads nothing). Run:
// `node --test src/components/cellViewerSafety.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const read = (f) => readFileSync(new URL(f, import.meta.url), 'utf8');

test('the viewer never inserts markup', () => {
  for (const f of ['CellViewer.vue', 'CellImageView.vue', 'CellHexView.vue', 'CellXmlView.vue']) {
    const src = read(f);
    for (const bad of ['v-html', 'innerHTML', 'outerHTML', 'insertAdjacentHTML', 'createContextualFragment', 'DOMParser', '<object', '<embed', '<iframe', 'srcdoc'])
      assert.ok(!src.includes(bad), `${f} has ${bad}`);
  }
  const img = read('CellImageView.vue');
  assert.equal(img.match(/<img\b/g)?.length, 1);
  assert.ok(img.includes('URL.createObjectURL(new Blob(') && img.includes('URL.revokeObjectURL('));
  // Only a blob URL is ever the picture's source: no data: URL, no value as a src.
  assert.ok(!img.includes('data:'), 'CellImageView.vue builds a data: URL');
  assert.equal(img.match(/:src=/g)?.length, 1);
});
