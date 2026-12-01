// The embeddings map's option: groups in palette order, "Otros" past the
// palette and for DBSCAN noise, the picked point and its neighbours, 2D/3D.
// Run: `node --test src/composables/vectorMapOption.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { DEFAULT_VIEW, groupOrder, mapOption, MAP_PALETTE, project } from './vectorMapOption.ts';

const ink = { primary: '#111', secondary: '#666', grid: '#eee', axis: '#ddd', tip: '#fff', tipBorder: '#ccc', other: '#bbb' };
const texts = { group: (k) => `G${k}`, others: 'Otros', noise: 'Ruido', all: 'Todos', picked: 'Elegido', neighbors: 'Vecinos' };
const pts = (n) => Array.from({ length: n }, (_, i) => [i / n, -i / n, 0.5]);

test('groups go biggest first, the palette at most; noise is apart', () => {
  assert.deepEqual(groupOrder(['b', 'a', 'a', 'c', 'b', 'a']), { shown: ['a', 'b', 'c'], others: false });
  assert.deepEqual(groupOrder(['1', '-1', '0', '1']), { shown: ['1', '0'], others: true });
  const many = Array.from({ length: 10 }, (_, i) => String(i));
  const g = groupOrder(many);
  assert.equal(g.shown.length, MAP_PALETTE.length);
  assert.equal(g.others, true);
  assert.deepEqual(groupOrder(null), { shown: [], others: false });
});

test('2D: one scatter series per group, colours in order, no cycling', () => {
  const d = { points: pts(4), labels: ['a', 'b', 'c', 'd'], groups: ['x', 'y', 'x', '-1'], neighbors: [[1], [0], [0], [2]] };
  const o = mapOption(d, 2, null, ink, texts, 'f');
  const s = o.series;
  assert.deepEqual(s.map((x) => x.name), ['Gx', 'Gy', 'Ruido']);
  assert.equal(s[0].itemStyle.color, MAP_PALETTE[0]);
  assert.equal(s[1].itemStyle.color, MAP_PALETTE[1]);
  assert.equal(s[2].itemStyle.color, ink.other);
  assert.deepEqual(s[0].data.map((p) => p.idx), [0, 2]);
  assert.deepEqual(s[0].data[0].value, [0, -0]);
  assert.ok(o.xAxis && !o.grid3D);
});

test('a picked point brings its neighbours on top', () => {
  const d = { points: pts(3), labels: ['a', 'b', 'c'], groups: null, neighbors: [[1, 2], [0], [0]] };
  const o = mapOption(d, 2, 0, ink, texts, 'f');
  const names = o.series.map((x) => x.name);
  assert.deepEqual(names, ['Todos', 'Vecinos', 'Elegido']);
  assert.deepEqual(o.series[1].data.map((p) => p.idx), [1, 2]);
  assert.deepEqual(o.series[2].data.map((p) => p.idx), [0]);
});

test('3D is a 2D scatter of shaded balls through the view, inside a wireframe cube', () => {
  const d = { points: [[0, 0, -1], [0, 0, 1], [0.5, 0.5, 0]], labels: ['far', 'near', 'mid'], groups: null, neighbors: [[1], [0], [0]] };
  const o = mapOption(d, 3, null, ink, texts, 'f', { yaw: 0, pitch: 0, zoom: 1 });
  assert.deepEqual(o.series.map((x) => x.type), [...Array(12).fill('line'), 'scatter']);
  assert.deepEqual(o.legend.data, ['Todos']);
  assert.equal(o.series[12].itemStyle.color.type, 'radial', 'shaded');
  const pts = o.series[12].data;
  assert.deepEqual(pts.map((p) => p.name), ['far', 'mid', 'near'], 'far ones first');
  assert.ok(pts[2].symbolSize > pts[0].symbolSize, 'nearer is bigger');
  assert.ok(pts[2].itemStyle.opacity > pts[0].itemStyle.opacity, 'nearer is more opaque');
  assert.equal(pts[0].value.length, 2);
  assert.ok(!o.grid3D && !o.dataZoom);
});

test('the view turns and zooms the points', () => {
  const p = [1, 0, 0];
  const front = project(p, { yaw: 0, pitch: 0, zoom: 1 });
  assert.ok(Math.abs(front.x - 1) < 1e-9 && Math.abs(front.y) < 1e-9 && Math.abs(front.depth) < 1e-9);
  // A quarter turn takes the x axis away from the viewer.
  const turned = project(p, { yaw: Math.PI / 2, pitch: 0, zoom: 1 });
  assert.ok(Math.abs(turned.x) < 1e-9 && turned.depth < -0.99);
  // Zoom scales what's shown.
  assert.ok(Math.abs(project(p, { yaw: 0, pitch: 0, zoom: 2 }).x - 2) < 1e-9);
  assert.ok(DEFAULT_VIEW.zoom === 1);
});
