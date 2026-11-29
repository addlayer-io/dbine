// The embeddings map's ECharts option: one series per colour group (a
// cluster or a column's value), in the charts' palette and order, never
// cycled (past the palette, the rest is "Otros" in grey); 2D is a scatter,
// 3D echarts-gl's scatter3D. A picked point and its nearest neighbours in
// the sample are drawn on top. No runtime imports: tested by
// vectorMapOption.test.mjs.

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

export function mapOption(d: MapData, dims: 2 | 3, picked: number | null, ink: MapInk, texts: MapTexts, fontFamily: string): Record<string, unknown> {
  const { shown, others } = groupOrder(d.groups);
  const at = (i: number) => (dims === 3 ? d.points[i] : [d.points[i][0], d.points[i][1]]);
  const item = (i: number) => ({ value: at(i), name: d.labels[i], idx: i });
  const type = dims === 3 ? 'scatter3D' : 'scatter';
  const series: Record<string, unknown>[] = [];
  const base = { type, symbolSize: dims === 3 ? 4 : 6, emphasis: { focus: 'series' } };
  if (!d.groups) {
    series.push({ ...base, name: texts.all, itemStyle: { color: MAP_PALETTE[0], opacity: 0.8 }, data: d.points.map((_, i) => item(i)) });
  } else {
    const index = new Map(shown.map((k, i) => [k, i]));
    const buckets: number[][] = shown.map(() => []);
    const rest: number[] = [];
    d.groups.forEach((g, i) => {
      const b = g !== null ? index.get(g) : undefined;
      if (b === undefined) rest.push(i); else buckets[b].push(i);
    });
    shown.forEach((k, b) => series.push({ ...base, name: texts.group(k), itemStyle: { color: MAP_PALETTE[b], opacity: 0.8 }, data: buckets[b].map(item) }));
    if (others && rest.length) {
      const noiseOnly = d.groups.every((g) => g === null || g === '-1' || index.has(g));
      series.push({ ...base, name: noiseOnly && d.groups.includes('-1') ? texts.noise : texts.others, itemStyle: { color: ink.other, opacity: 0.6 }, data: rest.map(item) });
    }
  }
  if (picked !== null && d.points[picked]) {
    const near = (d.neighbors[picked] ?? []).filter((j) => d.points[j]);
    series.push({ ...base, name: texts.neighbors, symbolSize: dims === 3 ? 8 : 11, itemStyle: { color: 'transparent', borderColor: ink.primary, borderWidth: 2 }, data: near.map(item), z: 5 });
    series.push({ ...base, name: texts.picked, symbol: 'diamond', symbolSize: dims === 3 ? 10 : 14, itemStyle: { color: ink.primary }, data: [item(picked)], z: 6 });
  }
  const tooltip = {
    backgroundColor: ink.tip, borderColor: ink.tipBorder, textStyle: { color: ink.primary, fontFamily },
    formatter: (p: { data?: { name?: string }; seriesName?: string }) => `${p.data?.name ?? ''}<br/><span style="opacity:.7">${p.seriesName ?? ''}</span>`,
  };
  const legend = { type: 'scroll', bottom: 0, textStyle: { color: ink.secondary, fontFamily } };
  if (dims === 3) {
    const axis = { type: 'value', min: -1, max: 1, axisLabel: { show: false }, axisLine: { lineStyle: { color: ink.axis } }, splitLine: { lineStyle: { color: ink.grid } }, name: '' };
    return {
      animation: false, tooltip, legend, series,
      grid3D: { viewControl: { autoRotate: false, distance: 220 }, axisPointer: { show: false }, environment: 'none', light: { main: { intensity: 1 }, ambient: { intensity: 0.6 } } },
      xAxis3D: axis, yAxis3D: axis, zAxis3D: axis,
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
