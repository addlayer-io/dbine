// The value viewer's XML view: the text indented (when it's well-formed) and
// split into tokens the view colours. Pure string work: the view shows every
// token as text interpolation, never as markup, so a value can't inject any.
// Entities and CDATA stay as written; nothing is decoded.

/** Longest text that gets indented; longest text that gets colours (beyond it, plain text). */
export const XML_FORMAT_MAX = 4 << 20, XML_COLOUR_MAX = 256 * 1024;
/** Most levels of indent: deeper XML shows as its raw text. */
export const XML_DEPTH_MAX = 256;

export type XmlKind = 'punct' | 'tag' | 'attr' | 'value' | 'comment' | 'text';
export interface XmlToken { k: XmlKind; t: string }

/** A piece of markup at a `<`: its kind, where it ends (-1: never closed), and a tag's name. */
interface Markup { kind: 'other' | 'open' | 'close' | 'empty'; end: number; name: string }

const isSpace = (c: string | undefined) => c === ' ' || c === '\t' || c === '\n' || c === '\r';
function isNameStart(c: number): boolean {
  return (c >= 65 && c <= 90) || (c >= 97 && c <= 122) || c === 95 || c === 58 || c >= 0xc0;
}
function isNameChar(c: number): boolean {
  return isNameStart(c) || (c >= 48 && c <= 57) || c === 45 || c === 46 || c === 0xb7;
}
function nameEnd(s: string, i: number): number {
  while (i < s.length && isNameChar(s.charCodeAt(i))) i++;
  return i;
}
/** Past the first `close` from `from`, or -1. */
function past(s: string, close: string, from: number): number {
  const at = s.indexOf(close, from);
  return at < 0 ? -1 : at + close.length;
}
/** Past the `>` that ends a tag or declaration from `i`, skipping quoted
 *  values (they may hold `>`) and, with `brackets`, an internal subset; -1: never closed. */
function closeAt(s: string, i: number, brackets: boolean): number {
  let quote = '', depth = 0;
  for (let j = i; j < s.length; j++) {
    const c = s[j];
    if (quote) { if (c === quote) quote = ''; }
    else if (c === '"' || c === "'") quote = c;
    else if (brackets && c === '[') depth++;
    else if (brackets && c === ']') depth = Math.max(0, depth - 1);
    else if (c === '>' && depth === 0) return j + 1;
  }
  return -1;
}

/** The markup that starts at `s[i] === '<'`; null: that `<` is just text. */
function markupAt(s: string, i: number): Markup | null {
  if (s.startsWith('<?', i)) return { kind: 'other', end: past(s, '?>', i + 2), name: '' };
  if (s.startsWith('<!--', i)) return { kind: 'other', end: past(s, '-->', i + 4), name: '' };
  if (s.startsWith('<![CDATA[', i)) return { kind: 'other', end: past(s, ']]>', i + 9), name: '' };
  if (s.startsWith('<!', i) && isNameStart(s.charCodeAt(i + 2))) return { kind: 'other', end: closeAt(s, i + 2, true), name: '' };
  if (s[i + 1] === '/' && isNameStart(s.charCodeAt(i + 2))) {
    const n = nameEnd(s, i + 2);
    return { kind: 'close', end: past(s, '>', n), name: s.slice(i + 2, n) };
  }
  if (!isNameStart(s.charCodeAt(i + 1))) return null;
  const n = nameEnd(s, i + 1);
  const end = closeAt(s, n, false);
  return { kind: end > 1 && s[end - 2] === '/' ? 'empty' : 'open', end, name: s.slice(i + 1, n) };
}

interface Part { kind: 'text' | Markup['kind']; raw: string; name: string }

/** The text as text runs and pieces of markup; null when a piece never closes. */
function parts(s: string): Part[] | null {
  const out: Part[] = [];
  let text = 0;
  for (let i = s.indexOf('<'); i >= 0 && i < s.length; i = s.indexOf('<', i)) {
    const m = markupAt(s, i);
    if (!m) { i++; continue; }
    if (m.end < 0) return null;
    if (i > text) out.push({ kind: 'text', raw: s.slice(text, i), name: '' });
    out.push({ kind: m.kind, raw: s.slice(i, m.end), name: m.name });
    i = text = m.end;
  }
  if (text < s.length) out.push({ kind: 'text', raw: s.slice(text), name: '' });
  return out;
}

/** The XML indented by `indent` per level, one element, comment or text per
 *  line; an element with only text inside stays on one line; whitespace-only
 *  text is dropped. Several top-level elements (an XML column's fragment) are
 *  fine. Null: no element, a tag that doesn't match or never closes, longer
 *  than `XML_FORMAT_MAX`, indented past `XML_DEPTH_MAX` levels, or an indented
 *  text over its budget (8× the text, plus 1 MiB). The work is linear: each
 *  level's indent is built once and reused, and a deep or huge text stops
 *  there instead of growing with the square of its depth. */
export function formatXml(text: string, indent = '  '): string | null {
  if (text.length > XML_FORMAT_MAX) return null;
  const ps = parts(text);
  if (!ps) return null;
  const budget = 8 * text.length + (1 << 20);
  const pads = [''];
  const padAt = (depth: number) => {
    while (pads.length <= depth) pads.push(pads[pads.length - 1] + indent);
    return pads[depth];
  };
  const out: string[] = [];
  let size = 0;
  /** Adds a line; false: the output is over its budget. */
  const line = (depth: number, s: string) => {
    const l = padAt(depth) + s;
    out.push(l);
    size += l.length + 1;
    return size <= budget;
  };
  const open: string[] = [];
  let element = false;
  for (let i = 0; i < ps.length; i++) {
    const p = ps[i];
    const depth = open.length;
    let fits = true;
    if (p.kind === 'text') {
      const t = p.raw.trim();
      if (t) fits = line(depth, t);
    } else if (p.kind === 'open') {
      element = true;
      const a = ps[i + 1], b = ps[i + 2];
      if (a?.kind === 'close' && a.name === p.name) {
        fits = line(depth, p.raw + a.raw);
        i += 1;
      } else if (a?.kind === 'text' && b?.kind === 'close' && b.name === p.name) {
        fits = line(depth, p.raw + a.raw + b.raw);
        i += 2;
      } else {
        if (depth >= XML_DEPTH_MAX) return null;
        fits = line(depth, p.raw);
        open.push(p.name);
      }
    } else if (p.kind === 'close') {
      if (open.pop() !== p.name) return null;
      fits = line(open.length, p.raw);
    } else {
      if (p.kind === 'empty') element = true;
      fits = line(depth, p.raw);
    }
    if (!fits) return null;
  }
  return open.length || !element ? null : out.join('\n');
}

/** A start or end tag's tokens: `<`/`</`, the name, each attribute (with the
 *  whitespace before it), `=` and its value, then `>`/`/>`. */
function tagTokens(tag: string, out: XmlToken[]) {
  const closing = tag[1] === '/';
  let p = closing ? 2 : 1;
  out.push({ k: 'punct', t: tag.slice(0, p) });
  const n = nameEnd(tag, p);
  out.push({ k: 'tag', t: tag.slice(p, n) });
  p = n;
  while (p < tag.length) {
    let q = p;
    while (isSpace(tag[q])) q++;
    if (q >= tag.length || tag[q] === '>' || (tag[q] === '/' && tag[q + 1] === '>') || closing) {
      out.push({ k: 'punct', t: tag.slice(p) });
      return;
    }
    if (tag[q] === '"' || tag[q] === "'") {
      const e = tag.indexOf(tag[q], q + 1);
      const end = e < 0 ? tag.length : e + 1;
      out.push({ k: 'value', t: tag.slice(p, end) });
      p = end;
      continue;
    }
    const e = isNameChar(tag.charCodeAt(q)) ? nameEnd(tag, q) : q + 1;
    out.push({ k: 'attr', t: tag.slice(p, e) });
    p = e;
    let r = p;
    while (isSpace(tag[r])) r++;
    if (tag[r] !== '=') continue;
    r++;
    while (isSpace(tag[r])) r++;
    out.push({ k: 'punct', t: tag.slice(p, r) });
    p = r;
    if (tag[p] === '"' || tag[p] === "'") {
      const c = tag.indexOf(tag[p], p + 1);
      const end = c < 0 ? tag.length : c + 1;
      out.push({ k: 'value', t: tag.slice(p, end) });
      p = end;
    } else {
      let end = p;
      while (end < tag.length && !isSpace(tag[end]) && tag[end] !== '>') end++;
      if (end > p) out.push({ k: 'value', t: tag.slice(p, end) });
      p = end;
    }
  }
}

/** The text as tokens to colour; joining every `t` gives the text back, also
 *  for text that isn't well-formed (an unclosed piece runs to the end). */
export function xmlTokens(text: string): XmlToken[] {
  const out: XmlToken[] = [];
  let from = 0;
  for (let i = text.indexOf('<'); i >= 0 && i < text.length; i = text.indexOf('<', i)) {
    const m = markupAt(text, i);
    if (!m) { i++; continue; }
    if (i > from) out.push({ k: 'text', t: text.slice(from, i) });
    const end = m.end < 0 ? text.length : m.end;
    if (m.kind === 'other') out.push({ k: 'comment', t: text.slice(i, end) });
    else tagTokens(text.slice(i, end), out);
    i = from = end;
  }
  if (from < text.length) out.push({ k: 'text', t: text.slice(from) });
  return out;
}
