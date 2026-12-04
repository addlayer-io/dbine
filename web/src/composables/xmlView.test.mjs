// Tests for the value viewer's XML view (xmlView.ts): indenting and the
// tokens it colours. Run: `node --test src/composables/xmlView.test.mjs` from
// web/ (Node 23.6+ strips the TypeScript types itself). Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';

const { formatXml, xmlTokens, XML_DEPTH_MAX, XML_FORMAT_MAX } = await import('./xmlView.ts');

test('indents nested elements, keeps text inline', () => {
  assert.equal(formatXml('<a><b x="1>2">t</b><c/></a>'), '<a>\n  <b x="1>2">t</b>\n  <c/>\n</a>');
  assert.equal(formatXml('<a>\n   <b></b>\n</a>', '\t'), '<a>\n\t<b></b>\n</a>');
  assert.equal(formatXml("<a b='it\"s'><c>x &amp; y</c></a>"), "<a b='it\"s'>\n  <c>x &amp; y</c>\n</a>");
});

test('keeps comments, CDATA and the declaration', () => {
  assert.equal(formatXml('<?xml version="1.0"?><a><!-- n --><![CDATA[<x>]]></a>'), '<?xml version="1.0"?>\n<a>\n  <!-- n -->\n  <![CDATA[<x>]]>\n</a>');
  assert.equal(formatXml('<!DOCTYPE a [ <!ENTITY e "v"> ]><a/>'), '<!DOCTYPE a [ <!ENTITY e "v"> ]>\n<a/>');
});

test('mixed content and fragments', () => {
  assert.equal(formatXml('<p>uno<b>dos</b> tres </p>'), '<p>\n  uno\n  <b>dos</b>\n  tres\n</p>');
  // An XML column may hold a fragment: several top-level elements.
  assert.equal(formatXml('<a/><b>1</b>'), '<a/>\n<b>1</b>');
});

test('not XML or not well-formed', () => {
  assert.equal(formatXml('hola'), null); assert.equal(formatXml('<a><b></a>'), null); assert.equal(formatXml('<a>'), null);
  assert.equal(formatXml('</a>'), null); assert.equal(formatXml('<a><!-- open</a>'), null);
  assert.equal(formatXml('<a b="never closed>'), null); assert.equal(formatXml('<!-- only a comment -->'), null);
  assert.equal(formatXml('<a>' + 'x'.repeat(XML_FORMAT_MAX) + '</a>'), null);
});

test('tokens give the text back, by kind', () => {
  const s = '<a b="c">t<!--x--></a>';
  assert.equal(xmlTokens(s).map((x) => x.t).join(''), s);
  assert.deepEqual(xmlTokens('<a b="c">').map((x) => x.k), ['punct', 'tag', 'attr', 'punct', 'value', 'punct']);
  assert.deepEqual(xmlTokens('</a >'), [{ k: 'punct', t: '</' }, { k: 'tag', t: 'a' }, { k: 'punct', t: ' >' }]);
  assert.deepEqual(xmlTokens('<x:y a = \'1>\' d/>').map((x) => [x.k, x.t]),
    [['punct', '<'], ['tag', 'x:y'], ['attr', ' a'], ['punct', ' = '], ['value', "'1>'"], ['attr', ' d'], ['punct', '/>']]);
  assert.deepEqual(xmlTokens('<?xml v="1"?>a < b<![CDATA[<z>]]>').map((x) => x.k), ['comment', 'text', 'comment']);
  // Whatever comes, nothing is lost or invented: a cut tag, stray quotes, a lone `<`.
  for (const t of ['<a b="c', '<a "x" =>', 'x < y > z', '<!-- open', '<a\n  b=1\n>', '<', '']) {
    assert.equal(xmlTokens(t).map((x) => x.t).join(''), t, t);
  }
});

// Review of #310: each line's indent was built anew (`indent.repeat(depth)`),
// so the output grew with the square of the depth: 16,000 levels (112 KB)
// built about 512 MB, 25,000 threw a RangeError. The work is linear now: past
// the depth cap, or past an output budget, the view shows the raw text.
test('deep or huge nesting is linear and falls back to the raw text', () => {
  const deep = (n) => '<a>'.repeat(n) + '</a>'.repeat(n);
  const started = Date.now();
  assert.equal(formatXml(deep(16000)), null);
  assert.equal(formatXml(deep(25000)), null);
  // A wide tree at the depth cap: many lines, each padded deep.
  const wide = '<a>'.repeat(200) + '<b/>'.repeat(200000) + '</a>'.repeat(200);
  assert.ok(wide.length <= XML_FORMAT_MAX);
  assert.equal(formatXml(wide), null);
  assert.ok(Date.now() - started < 3000, `${Date.now() - started} ms`);
  // Up to the cap it's indented as always.
  const ok = formatXml(deep(XML_DEPTH_MAX));
  const lines = ok.split('\n');
  assert.equal(lines.length, 2 * XML_DEPTH_MAX - 1);
  assert.equal(lines[XML_DEPTH_MAX - 1], '  '.repeat(XML_DEPTH_MAX - 1) + '<a></a>');
  assert.equal(lines.at(-1), '</a>');
  // At most XML_DEPTH_MAX levels of indent: the innermost element of
  // XML_DEPTH_MAX + 1 is one line at that depth; one more level is too deep.
  assert.equal(formatXml(deep(XML_DEPTH_MAX + 1)).split('\n')[XML_DEPTH_MAX], '  '.repeat(XML_DEPTH_MAX) + '<a></a>');
  assert.equal(formatXml(deep(XML_DEPTH_MAX + 2)), null);
});
