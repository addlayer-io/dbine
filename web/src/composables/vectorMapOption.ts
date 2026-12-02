// The embeddings map's ECharts option: one series per colour group (a
// cluster or a column's value), in the charts' palette and order, never
// cycled (past the palette, the rest is "Otros" in grey). 2D is a scatter;
// 3D is drawn here too, as a scatter of the points projected through a
// rotating view with perspective (shaded balls, nearer ones bigger and more
// opaque, inside a faint wireframe cube), so it needs neither WebGL nor
// another library. A
// picked point and its nearest neighbours in the sample are drawn on top.
// Labels and group names come from the data: the tooltip (HTML) escapes
// them. Tested by vectorMapOption.test.mjs.

import { escapeHtml } from './escapeHtml';

export const MAP_PALETTE = ['#3987e5', '#d95926', '#199e70', '#c98500', '#d55181', '#008300', '#9085e9', '#e66767'];

export interface MapData {
  points: [number, number, number][];
  labels: string[];
  /** Each point's group key (a cluster number, a column's value), or null: one group. */
  groups: (string | null)[] | null;
  neighbors: number[][];
}

export interface MapInk { primary: string; secondary: string; grid: string; axis: string; tip: string; tipBorder: string; other: string }

export interface MapTexts {
  /** Group name for a key ("Cluster 2", "NULL", the value). */
  group: (key: string) => string;
  others: string;
  noise: string;
  all: string;
  picked: string;
  neighbors: string;
}

/** How the 3D map is looked at: turned `yaw` around the vertical axis, then
 *  `pitch` around the horizontal one (radians), and `zoom`ed. */
export interface View3D { yaw: number; pitch: number; zoom: number }

export const DEFAULT_VIEW: View3D = { yaw: 0.6, pitch: 0.35, zoom: 1 };

/** Camera distance for the perspective (the cloud spans −1…1 per axis). */
const CAMERA = 4;

/** A 3D point as the view shows it: screen x and y, and its depth (larger
 *  is nearer the viewer). */
export function project(p: readonly [number, number, number], v: View3D): { x: number; y: number; depth: number } {
  const [x, y, z] = p;
  const cy = Math.cos(v.yaw), sy = Math.sin(v.yaw);
  const x1 = cy * x + sy * z;
  const z1 = -sy * x + cy * z;
  const cp = Math.cos(v.pitch), sp = Math.sin(v.pitch);
  const y2 = cp * y - sp * z1;
  const z2 = sp * y + cp * z1;
  const f = CAMERA / (CAMERA - z2);
  return { x: x1 * f * v.zoom, y: y2 * f * v.zoom, depth: z2 };
}

/** `hex` (#rrggbb) moved `t` of the way to white (`t` > 0) or to black (`t` < 0). */
function shade(hex: string, t: number): string {
  const n = parseInt(hex.slice(1), 16);
  const ch = (shift: number) => {
    const c = (n >> shift) & 255;
    return Math.round(t >= 0 ? c + (255 - c) * t : c * (1 + t));
  };
  return `rgb(${ch(16)}, ${ch(8)}, ${ch(0)})`;
}

/** A 3D point's fill: a ball lit from the upper left. */
function sphere(hex: string): Record<string, unknown> {
  return {
    type: 'radial', x: 0.35, y: 0.3, r: 0.75,
    colorStops: [{ offset: 0, color: shade(hex, 0.65) }, { offset: 0.45, color: hex }, { offset: 1, color: shade(hex, -0.35) }],
  };
}

/** The groups in order: biggest first (ties by name), the palette's size at
 *  most; the rest go to "Otros". DBSCAN noise (`-1`) is always "Otros". */
export function groupOrder(groups: (string | null)[] | null): { shown: string[]; others: boolean } {
  if (!groups) return { shown: [], others: false };
  const counts = new Map<string, number>();
  for (const g of groups) if (g !== null && g !== '-1') counts.set(g, (counts.get(g) ?? 0) + 1);
  const sorted = [...counts.entries()].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0], undefined, { numeric: true }));
  const shown = sorted.slice(0, MAP_PALETTE.length).map(([k]) => k);
  const others = sorted.length > shown.length || groups.some((g) => g === '-1' || g === null);
  return { shown, others };
}

export function mapOption(
  d: MapData, dims: 2 | 3, picked: number | null, ink: MapInk, texts: MapTexts, fontFamily: string, view: View3D = DEFAULT_VIEW,
): Record<string, unknown> {
  const { shown, others } = groupOrder(d.groups);
  // 3D: each point through the view; nearer ones bigger and more opaque.
  const seen = dims === 3 ? d.points.map((p) => project(p, view)) : null;
  const near = (i: number) => (seen ? (seen[i].depth + 1.8) / 3.6 : 1);
  const item = (i: number, size = 6) => (seen
    ? { value: [seen[i].x, seen[i].y], name: d.labels[i], idx: i, symbolSize: size * (0.55 + 0.9 * near(i)), itemStyle: { opacity: 0.35 + 0.6 * near(i) } }
    : { value: [d.points[i][0], d.points[i][1]], name: d.labels[i], idx: i });
  // Far points first, so nearer ones are drawn over them.
  const byDepth = (idx: number[]) => (seen ? [...idx].sort((a, b) => seen[a].depth - seen[b].depth) : idx);
  const series: Record<string, unknown>[] = [];
  const base = { type: 'scatter', symbolSize: 6, emphasis: { focus: 'series' } };
  // 3D points are shaded balls; 2D ones flat dots. The legend shows the plain colour.
  const fill = (hex: string): string | Record<string, unknown> => (seen ? sphere(hex) : hex);
  if (!d.groups) {
    series.push({ ...base, name: texts.all, itemStyle: { color: fill(MAP_PALETTE[0]), opacity: 0.8 }, data: byDepth(d.points.map((_, i) => i)).map((i) => item(i)) });
  } else {
    const index = new Map(shown.map((k, i) => [k, i]));
    const buckets: number[][] = shown.map(() => []);
    const rest: number[] = [];
    d.groups.forEach((g, i) => {
      const b = g !== null ? index.get(g) : undefined;
      if (b === undefined) rest.push(i); else buckets[b].push(i);
    });
    shown.forEach((k, b) => series.push({ ...base, name: texts.group(k), itemStyle: { color: fill(MAP_PALETTE[b]), opacity: 0.8 }, data: byDepth(buckets[b]).map((i) => item(i)) }));
    if (others && rest.length) {
      const noiseOnly = d.groups.every((g) => g === null || g === '-1' || index.has(g));
      series.push({ ...base, name: noiseOnly && d.groups.includes('-1') ? texts.noise : texts.others, itemStyle: { color: ink.other.startsWith('#') ? fill(ink.other) : ink.other, opacity: 0.6 }, data: byDepth(rest).map((i) => item(i)) });
    }
  }
  if (picked !== null && d.points[picked]) {
    const closest = (d.neighbors[picked] ?? []).filter((j) => d.points[j]);
    series.push({ ...base, name: texts.neighbors, symbolSize: 11, itemStyle: { color: 'transparent', borderColor: ink.primary, borderWidth: 2, opacity: 1 }, data: closest.map((i) => ({ ...item(i, 11), itemStyle: { opacity: 1 } })), z: 5 });
    series.push({ ...base, name: texts.picked, symbol: 'diamond', symbolSize: 14, itemStyle: { color: ink.primary, opacity: 1 }, data: [{ ...item(picked, 14), itemStyle: { opacity: 1 } }], z: 6 });
  }
  const tooltip = {
    backgroundColor: ink.tip, borderColor: ink.tipBorder, textStyle: { color: ink.primary, fontFamily },
    // ECharts sets this as HTML: the label and the group's name go in as text.
    formatter: (p: { data?: { name?: string }; seriesName?: string }) =>
      `${escapeHtml(String(p.data?.name ?? ''))}<br/><span style="opacity:.7">${escapeHtml(String(p.seriesName ?? ''))}</span>`,
  };
  const groupNames = series.map((x) => x.name as string);
  const legend = { type: 'scroll', bottom: 0, data: groupNames, textStyle: { color: ink.secondary, fontFamily } };
  if (seen) {
    // The cube the cloud lives in (−1…1 on each axis), as a faint wireframe
    // under the points: the far edges fainter than the near ones.
    const corner = (i: number): [number, number, number] => [i & 1 ? 1 : -1, i & 2 ? 1 : -1, i & 4 ? 1 : -1];
    const edges: [number, number][] = [];
    for (let i = 0; i < 8; i++) for (const bit of [1, 2, 4]) if (!(i & bit)) edges.push([i, i | bit]);
    const edgeLine = ([a, b]: [number, number]) => {
      const pa = project(corner(a), view);
      const pb = project(corner(b), view);
      const depth = (pa.depth + pb.depth) / 2;
      return { type: 'line', silent: true, symbol: 'none', z: 0, legendHoverLink: false, tooltip: { show: false },
        lineStyle: { color: ink.axis, width: 1, opacity: 0.35 + 0.3 * ((depth + 1.8) / 3.6), type: depth < 0 ? 'dashed' : 'solid' },
        data: [[pa.x, pa.y], [pb.x, pb.y]] };
    };
    const lim = 1.9 * view.zoom;
    const axis = { type: 'value', min: -lim, max: lim, show: false };
    return {
      animation: false, tooltip, legend,
      series: [...edges.map(edgeLine), ...series],
      grid: { left: 8, right: 8, top: 8, bottom: 36 },
      xAxis: axis, yAxis: axis,
    };
  }
  const axis = { type: 'value', min: -1.05, max: 1.05, axisLabel: { show: false }, axisTick: { show: false }, axisLine: { show: false }, splitLine: { lineStyle: { color: ink.grid } } };
  return {
    animation: false, tooltip, legend, series,
    grid: { left: 8, right: 8, top: 8, bottom: 36 },
    xAxis: axis, yAxis: axis,
    dataZoom: [{ type: 'inside', xAxisIndex: 0, filterMode: 'none' }, { type: 'inside', yAxisIndex: 0, filterMode: 'none' }],
  };
}
