/** `s` as text inside HTML: for strings from the data (a cell, a column's
 *  name, a group) that go into markup, such as an ECharts tooltip's
 *  formatter, which the chart sets as HTML. */
export function escapeHtml(s: string): string {
  return s.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]!);
}
