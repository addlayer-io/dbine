// Tests for the value viewer's pure side (cellValue.ts): the grid's binary
// forms, cut values, images recognized by their bytes (never by a name or a
// column type), the views each value gets, hex pages and the limit. Run:
// `node --test src/composables/cellValue.test.mjs` from web/ (Node 23.6+
// strips the TypeScript types itself). Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';

// Siblings are imported without an extension (as Vite does): resolve them to
// the .ts files.
register('data:text/javascript,' + encodeURIComponent(`
export async function resolve(spec, ctx, next) {
  if (spec.startsWith('.') && !/\\.[cm]?[jt]s$/.test(spec)) return next(spec + '.ts', ctx);
  return next(spec, ctx);
}`));
const {
  bytesText, canSave, cellBytes, editsInline, fileName, hasCutValue, hexPages, hexRows, imageMime, isBinaryType, isCut, isSvgText,
  loadKind, looksBinary, maybeCutText, sniff, toBase64, viewerLimitBytes, viewsFor,
} = await import('./cellValue.ts');

const enc = (s) => new TextEncoder().encode(s);
const hex = (b) => [...b].map((x) => x.toString(16).toUpperCase().padStart(2, '0')).join('');
/** A BMP header whose DIB header says `dib` bytes. */
const bmp = (dib) => {
  const b = new Uint8Array(40);
  b[0] = 0x42; b[1] = 0x4d;
  new DataView(b.buffer).setUint32(14, dib, true);
  return b;
};

test('magic bytes, never the type name', () => {
  assert.equal(sniff(Uint8Array.from([0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0])), 'png');
  assert.equal(sniff(Uint8Array.from([0xFF, 0xD8, 0xFF, 0xE0])), 'jpeg');
  assert.equal(sniff(enc('GIF89a…')), 'gif'); assert.equal(sniff(enc('GIF87a')), 'gif');
  assert.equal(sniff(enc('RIFF\0\0\0\0WEBPVP8 ')), 'webp');
  assert.equal(sniff(bmp(40)), 'bmp'); assert.equal(sniff(bmp(124)), 'bmp');
  assert.equal(sniff(enc('BM is not an image')), null); assert.equal(sniff(bmp(41)), null);
  assert.equal(sniff(enc('%PDF-1.7')), 'pdf');
  assert.equal(sniff(enc('﻿<?xml version="1.0"?>\n<!-- x -->\n<svg xmlns="http://www.w3.org/2000/svg"/>')), 'svg');
  assert.equal(sniff(enc('<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "x" [ <!ENTITY a "b"> ]>\n<svg>')), 'svg');
  assert.equal(sniff(enc('<html><svg></svg></html>')), null);
  assert.equal(sniff(enc('<SVG></SVG>')), null); assert.equal(sniff(enc('<svgx/>')), null);
  assert.equal(sniff(new Uint8Array(0)), null); assert.equal(sniff(Uint8Array.from([0x89, 0x50])), null);
  assert.equal(isSvgText('  <svg\nviewBox="0 0 1 1"/>'), true);
  assert.equal(isSvgText('<!-- never closed <svg>'), false);
});

test('an svg with a script is still an image, served as image/svg+xml', () => {
  const v = '0x' + hex(enc('<svg onload="alert(1)"><script>alert(2)</script><image href="https://x/y.png"/></svg>'));
  const r = viewsFor(v, 'blob', false);
  assert.deepEqual([r.kind, r.first], ['svg', 'image']);
  assert.deepEqual(r.views, ['image', 'xml', 'hex']);
  assert.equal(imageMime('svg'), 'image/svg+xml');
  assert.equal(imageMime('png'), 'image/png'); assert.equal(imageMime('jpeg'), 'image/jpeg');
});

test('hex forms of the grid', () => {
  assert.deepEqual([...cellBytes('0x00FF', '').bytes], [0, 255]);
  assert.equal(cellBytes('0x00FF', '').cut, false);
  assert.equal(cellBytes('0x00FF…', 'varbinary').cut, true);
  assert.deepEqual([...cellBytes('0x00FF…', 'varbinary').bytes], [0, 255]);
  assert.deepEqual([...cellBytes('\\x00ff', 'bytea').bytes], [0, 255]);
  assert.deepEqual([...cellBytes('0x', 'BLOB').bytes], []);
  assert.equal(cellBytes('0x00ff', 'varchar(10)'), null);      // text that reads like hex
  assert.equal(cellBytes('0x00FF', 'text'), null);
  assert.equal(cellBytes('0xABC', 'blob'), null);              // odd digits
  assert.equal(cellBytes('0x00ff', ''), null);                 // lowercase without a binary type
  assert.equal(cellBytes(12, 'blob'), null);
  assert.equal(looksBinary('0x00FF', ''), true); assert.equal(looksBinary('hola', 'blob'), false);
  assert.equal(looksBinary('0x', ''), false); assert.equal(looksBinary('0x00FG', ''), false);
  assert.equal(looksBinary('0x00', 'RAW(16)'), true); assert.equal(looksBinary('\\x00', 'BYTES'), true);
});

// A result's types as each driver names them decide "Cargar desde archivo…"
// as bytes for an empty cell (review of #310: SQL Server's varbinary(max) is
// `BigVarBin`; MySQL's TEXT is `text` and VARBINARY `varbinary`).
test('binary column types, as results name them', () => {
  for (const t of ['BigVarBin', 'BigBinary', 'Image', 'LONG RAW', 'varbinary', 'binary', 'blob', 'long_blob', 'BYTES(16)', 'bytea', 'RAW(16)'])
    assert.equal(isBinaryType(t), true, t);
  for (const t of ['text', 'longtext', 'var_string', 'string', 'BigVarChar', 'NVarchar', 'VARCHAR2(10)', 'LONG', ''])
    assert.equal(isBinaryType(t), false, t);
});

test('a cut binary has no image view and can\'t be saved', () => {
  const png = '0x89504E470D0A1A0A' + '00'.repeat(100) + '…';
  const r = viewsFor(png, 'blob', true);
  assert.deepEqual(r.views, ['hex', 'text']);
  assert.equal(r.kind, null);
  assert.equal(canSave(r.bytes, true), false); assert.equal(canSave(r.bytes, false), true);
  assert.equal(canSave(null, false), false);
  // The value's own mark is enough.
  assert.deepEqual(viewsFor(png, 'blob', false).views, ['hex', 'text']);
  assert.equal(isCut(png, 'blob'), true);
  assert.equal(isCut('0x89504E47', 'blob'), false);
});

test('cut values are not edited inline', () => {
  assert.equal(editsInline('0x00…', 'blob'), false);
  assert.equal(editsInline('x'.repeat(65536) + '…', 'CLOB'), false);
  assert.equal(editsInline('corto…', 'CLOB'), true);
  assert.equal(editsInline('0x00FF', 'blob'), true);
  assert.equal(editsInline(null, 'blob'), true);
  assert.equal(maybeCutText('x'.repeat(65535) + '…', 'text'), false);
  assert.equal(maybeCutText('x'.repeat(70000), 'text'), false);
});

// Review of #310: only a cut leaf was refused. Editing `meta` in
// {meta: {img: <BinData cut at 1 KiB>, tag: "a"}} (or `meta.tag`, which writes
// the whole field back) wrote `img` as the cut "0x…" text. A value cut anywhere
// inside a field blocks its edit, in the tree and inline in the grid.
test('a value cut anywhere inside a document blocks its edit', () => {
  const img = '0x' + 'AB'.repeat(1024) + '…';
  const doc = { img, tag: 'a' };
  assert.equal(hasCutValue(doc), true);
  assert.equal(hasCutValue({ meta: { list: [1, { img }] } }), true);
  assert.equal(hasCutValue(['x', ['y', 'z'.repeat(65536) + '…']]), true);
  assert.equal(hasCutValue({ tag: 'a', n: 1, z: null, b: true, whole: '0x00FF', short: 'más…' }), false);
  assert.equal(hasCutValue(img, 'blob'), true);
  assert.equal(hasCutValue(null), false);
  // As the grid has a document's field: its JSON text.
  assert.equal(editsInline(JSON.stringify(doc), ''), false);
  assert.equal(editsInline(JSON.stringify({ meta: doc }), 'object'), false);
  assert.equal(editsInline(JSON.stringify({ tag: 'a…' }), ''), true);
  assert.equal(editsInline('{"a": "0xAB…"', ''), true);   // not JSON: just its text
  // A deep document doesn't overflow the stack.
  let deep = { img };
  for (let i = 0; i < 100000; i++) deep = { d: deep };
  assert.equal(hasCutValue(deep), true);
});

test('views by content', () => {
  assert.deepEqual(viewsFor('{"a":[1]}', 'text', false).views, ['json', 'text']);
  assert.deepEqual(viewsFor(' [1, 2] ', '', false).views, ['json', 'text']);
  assert.deepEqual(viewsFor('{nope', 'text', false).views, ['text']);
  assert.deepEqual(viewsFor('<a><b/></a>', 'xml', false).views, ['xml', 'text']);
  const svg = viewsFor('<svg></svg>', 'text', false);
  assert.deepEqual(svg.views, ['image', 'xml', 'text']);
  assert.deepEqual([svg.kind, [...svg.bytes].length], ['svg', 11]);
  // A cut SVG text is not a picture.
  assert.deepEqual(viewsFor('<svg></svg>', 'text', true).views, ['xml', 'text']);
  assert.deepEqual(viewsFor('0x255044462D', 'blob', false).views, ['hex']);
  assert.equal(viewsFor('0x255044462D', 'blob', false).kind, 'pdf');
  assert.deepEqual(viewsFor('0x' + hex(Uint8Array.from([0xFF, 0xD8, 0xFF, 0xE0])), 'blob', false).views, ['image', 'hex', 'text']);
  assert.deepEqual(viewsFor('0x0001', 'blob', false).views, ['hex', 'text']);
  assert.deepEqual(viewsFor(42, 'int', false).views, ['text']);
  assert.deepEqual(viewsFor(null, 'blob', false).views, ['text']);
  assert.equal(viewsFor('hola', 'text', false).first, 'text');
});

test('hex pages of 4096 bytes, 16 per row', () => {
  const b = Uint8Array.from({ length: 5000 }, (_, i) => i % 256);
  assert.equal(hexPages(5000), 2); assert.equal(hexPages(0), 1); assert.equal(hexPages(4096), 1);
  const p0 = hexRows(b, 0);
  assert.equal(p0.length, 256);
  assert.deepEqual(p0[0], { offset: '00000000', hex: '00 01 02 03 04 05 06 07 08 09 0A 0B 0C 0D 0E 0F', ascii: '................' });
  const p1 = hexRows(b, 1);
  assert.equal(p1.length, 57); assert.equal(p1[0].offset, '00001000');
  assert.equal(p1[56].hex, '80 81 82 83 84 85 86 87');
  assert.equal(hexRows(Uint8Array.from([0x41, 0x0A, 0x7E, 0x7F]), 0)[0].ascii, 'A.~.');
  assert.deepEqual(hexRows(new Uint8Array(0), 0), []);
});

test('the viewer limit', () => {
  assert.equal(viewerLimitBytes(undefined), 64 << 20); assert.equal(viewerLimitBytes(0), 1 << 20);
  assert.equal(viewerLimitBytes(500), 128 << 20); assert.equal(viewerLimitBytes('x'), 64 << 20);
  assert.equal(viewerLimitBytes(NaN), 64 << 20); assert.equal(viewerLimitBytes(16), 16 << 20);
});

test('file names, base64 and lossy text', () => {
  assert.equal(fileName('fotos/2026: "a"', 'jpeg'), 'fotos2026 a.jpg'); assert.equal(fileName('', null), 'valor.bin');
  assert.equal(fileName('  ', 'pdf'), 'valor.pdf'); assert.equal(fileName('a\u0007b', 'svg'), 'ab.svg');
  assert.equal(toBase64(Uint8Array.from([0, 255])), 'AP8=');
  const big = Uint8Array.from({ length: 200_000 }, (_, i) => (i * 7) % 256);
  assert.equal(toBase64(big), Buffer.from(big).toString('base64'));
  assert.equal(bytesText(enc('ñ')), 'ñ');
  assert.equal(bytesText(Uint8Array.from([0x61, 0xFF])), 'a�');
});

// "Cargar desde archivo…": bytes where the cell holds or may hold them.
test("a new row's untyped cell offers text or bytes where untyped columns store bytes", () => {
  const sqlite = { added: true, binaryEdits: true, untypedBytes: true };
  const saved = { added: false, binaryEdits: true, untypedBytes: true };
  // SQLite / libSQL with no declared type: a new row's cell has no value to
  // tell, so the user picks.
  assert.equal(loadKind('', null, sqlite), 'either');
  assert.equal(loadKind('  ', null, sqlite), 'either');
  // An engine whose empty type name only means "not known" (a PostgreSQL
  // script run whole): text, as before.
  assert.equal(loadKind('', null, { added: true, binaryEdits: true, untypedBytes: false }), 'text');
  // A saved row's untyped cell: by its value, as before.
  assert.equal(loadKind('', null, saved), 'text');
  assert.equal(loadKind('', '0xAB', saved), 'bytes');
  // Binary columns, new or not; text and other typed columns stay text.
  assert.equal(loadKind('BLOB', null, sqlite), 'bytes');
  assert.equal(loadKind('varbinary', null, saved), 'bytes');
  assert.equal(loadKind('TEXT', null, sqlite), 'text');
  assert.equal(loadKind('INTEGER', null, sqlite), 'text');
  // A driver that doesn't write bytes: text where it can, why not where it can't.
  assert.equal(loadKind('', null, { added: true, binaryEdits: false, untypedBytes: true }), 'text');
  assert.equal(loadKind('BLOB', null, { added: true, binaryEdits: false, untypedBytes: false }), 'noBytes');
});
