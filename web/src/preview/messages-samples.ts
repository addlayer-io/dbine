// view=messages[&shape=line|rows|many][&size=<characters>]: the results'
// "Mensajes" with a big message (#281), to scroll it in a browser: one line
// with no spaces (line, the default), lines of 600 characters (rows), or
// 5,000 messages of 220 (many). `size` is the message's length (1.1 MB).
import { h } from 'vue';
import ResultsPane from '../components/ResultsPane.vue';
import type { QueryOutcome } from '../api/types';

/** CSV-like text with no spaces: lines of `width` characters, `size` in all. */
function csv(size: number, width: number) {
  let seed = 7;
  const next = () => (seed = (seed * 1103515245 + 12345) & 0x7fffffff);
  const value = () => (next() % 2 ? String(next() % 1e9) : next().toString(36));
  const lines: string[] = [];
  let total = 0;
  while (total < size) {
    let line = value();
    while (line.length < width) line += `,${value()}`;
    lines.push(line);
    total += line.length + 1;
  }
  return lines.join('\n');
}

export function messagesPreview(params: URLSearchParams) {
  const size = Number(params.get('size') ?? 1_100_000);
  const shape = params.get('shape') ?? 'line';
  const messages = shape === 'many' ? Array.from({ length: 5000 }, () => csv(220, 220))
    : [csv(size, shape === 'rows' ? 600 : size)];
  const outcome: QueryOutcome = { results: [], messages, error: null, elapsed_ms: 12, plans: [] };
  return h(ResultsPane, { running: false, title: 'Mensajes', dialect: 'trino', outcome, source: { connectionId: 'x', database: 'hive', sql: 'select 1' } });
}
