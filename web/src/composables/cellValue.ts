import type { Cell } from '../api/types';

// The value viewer's pure side: how the grid writes a binary value (`0x…`
// hex, PostgreSQL's `\x…`), when a value is cut (binary past 1 KiB ends in
// `…`; a long text may be cut with no mark the viewer can trust), what a
// value is by its bytes (images by their magic numbers, never by a name or a
// column type), which views it gets, and the hex view's pages. Nothing here
// touches the DOM: the components show the result as text or as an
// `<img src="blob:…">`.

/** Setting: how many MiB the viewer reads at most when it brings a value whole. */
export const VIEWER_LIMIT_KEY = 'grid.viewerLimitMiB';
export const VIEWER_LIMIT_DEFAULT = 64, VIEWER_LIMIT_MIN = 1, VIEWER_LIMIT_MAX = 128;
/** Hex view: bytes per row and per page. Text view: characters shown. JSON
 *  tree: the longest text it parses. A text this long before a final `…`
 *  may have been cut by its driver (Oracle's and HANA's 64 Ki are the smallest caps). */
export const HEX_ROW = 16, HEX_PAGE = 4096, TEXT_SHOWN = 1 << 20, JSON_TREE_MAX = 16 << 20, TEXT_CUT_MIN = 65536;

export type ImageKind = 'png' | 'jpeg' | 'gif' | 'webp' | 'bmp' | 'svg';
export type ValueKind = ImageKind | 'pdf' | null;
export type ViewId = 'text' | 'json' | 'xml' | 'hex' | 'image';
/** "Cargar desde archivo…": the file becomes text or `0x…` bytes, either one
 *  as the user picks, or it can't (and why). */
export type LoadMode = { as: 'text' | 'bytes' | 'either' } | { as: null; reason: string };

const CUT = '…';
const BINARY_TYPE = /blob|binary|varbin|bytea|^bytes\b|^byte$|bindata|bytearray|octets|^image$|^raw\b|long raw/i;
const TEXT_TYPE = /char|text|string|clob|json|xml|uuid|enum/i;

/** A column type that holds bytes. */
export function isBinaryType(typeName: string): boolean {
  return BINARY_TYPE.test(typeName);
}

/** A column type that holds text (an empty type name is not: Redis). */
export function isTextType(typeName: string): boolean {
  return TEXT_TYPE.test(typeName);
}

function hexDigit(c: number, anyCase: boolean): number {
  if (c >= 48 && c <= 57) return c - 48;
  if (c >= 65 && c <= 70) return c - 55;
  if (anyCase && c >= 97 && c <= 102) return c - 87;
  return -1;
}

/** The hex digits' span of `v` when it's a binary in the grid's form, else null. */
function hexSpan(v: Cell, typeName: string): { from: number; to: number; cut: boolean } | null {
  if (typeof v !== 'string' || v.length < 2) return null;
  const binary = isBinaryType(typeName);
  const p = v.charCodeAt(1);
  const prefixed = v.charCodeAt(0) === 48 /* 0 */ && p === 120; /* x */
  const pg = binary && v.charCodeAt(0) === 92 /* \ */ && (p === 120 || p === 88);
  if (!prefixed && !pg) return null;
  // Without a binary type only the grid's own form counts: uppercase pairs,
  // at least one (a text column's "0x00ff" stays text).
  if (!binary && isTextType(typeName)) return null;
  const cut = v.endsWith(CUT);
  const to = cut ? v.length - CUT.length : v.length;
  if ((to - 2) % 2 !== 0 || (!binary && to === 2)) return null;
  for (let i = 2; i < to; i++) if (hexDigit(v.charCodeAt(i), binary) < 0) return null;
  return { from: 2, to, cut };
}

/**
 * How "Cargar desde archivo…" sets a cell: as bytes (`0x…` hex, which the
 * change marks as bytes) where the cell holds them, if the driver writes
 * bytes (`binaryEdits`); `noBytes` where it would have to and the driver
 * doesn't; as text elsewhere. A cell holds bytes in a binary column or when
 * the grid shows its value as bytes. A new row's cell has no value yet: in a
 * column without a type on an engine whose untyped columns store bytes as
 * they come (`untypedBytes`: SQLite, libSQL), it takes `either`, as the user
 * picks, so an empty file can be an empty blob; elsewhere an empty type name
 * only means the type isn't known, and a file there is text.
 */
export function loadKind(
  typeName: string, value: Cell, cell: { added: boolean; binaryEdits: boolean; untypedBytes: boolean },
): 'text' | 'bytes' | 'either' | 'noBytes' {
  if (isBinaryType(typeName) || looksBinary(value, typeName)) return cell.binaryEdits ? 'bytes' : 'noBytes';
  if (cell.added && !typeName.trim() && cell.binaryEdits && cell.untypedBytes) return 'either';
  return 'text';
}

/** `v` is a binary value as the grid writes it: `0x` + uppercase hex pairs
 *  (and `…` when cut) unless the column holds text; any case, or `\x…`, in a
 *  binary column. Reads the string without allocating. */
export function looksBinary(v: Cell, typeName: string): boolean {
  return hexSpan(v, typeName) !== null;
}

/** The bytes of a binary value and whether the grid cut it; null: not binary. */
export function cellBytes(v: Cell, typeName: string): { bytes: Uint8Array; cut: boolean } | null {
  const span = hexSpan(v, typeName);
  if (!span) return null;
  const s = v as string;
  const bytes = new Uint8Array((span.to - span.from) / 2);
  for (let i = 0, j = span.from; j < span.to; i++, j += 2) bytes[i] = (hexDigit(s.charCodeAt(j), true) << 4) | hexDigit(s.charCodeAt(j + 1), true);
  return { bytes, cut: span.cut };
}

/** A text that ends in `…` after at least `TEXT_CUT_MIN` characters: its
 *  driver may have cut it (a shorter one ending so is just its text). */
export function maybeCutText(v: Cell, typeName: string): boolean {
  return typeof v === 'string' && v.length - CUT.length >= TEXT_CUT_MIN && v.endsWith(CUT) && !looksBinary(v, typeName);
}

/** The grid has only part of `v`: a cut binary, or a text that may be cut. */
export function isCut(v: Cell, typeName: string): boolean {
  const span = hexSpan(v, typeName);
  return span ? span.cut : maybeCutText(v, typeName);
}

const startsWith = (b: Uint8Array, sig: number[], at = 0) => b.length >= at + sig.length && sig.every((x, i) => b[at + i] === x);
const ascii = (s: string) => [...s].map((c) => c.charCodeAt(0));
const PNG = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
const JPEG = [0xff, 0xd8, 0xff];
const GIF87 = ascii('GIF87a'), GIF89 = ascii('GIF89a'), RIFF = ascii('RIFF'), WEBP = ascii('WEBP'), PDF = ascii('%PDF-');
const BMP_DIB = new Set([12, 40, 52, 56, 64, 108, 124]);
const SVG_HEAD = 4096;

/** What the bytes are, by their content: an image kind, a PDF, or null. */
export function sniff(bytes: Uint8Array): ValueKind {
  if (startsWith(bytes, PNG)) return 'png';
  if (startsWith(bytes, JPEG)) return 'jpeg';
  if (startsWith(bytes, GIF87) || startsWith(bytes, GIF89)) return 'gif';
  if (startsWith(bytes, RIFF) && startsWith(bytes, WEBP, 8)) return 'webp';
  if (bytes.length >= 18 && bytes[0] === 0x42 && bytes[1] === 0x4d) {
    const dib = bytes[14] | (bytes[15] << 8) | (bytes[16] << 16) | (bytes[17] << 24);
    if (BMP_DIB.has(dib >>> 0)) return 'bmp';
  }
  if (startsWith(bytes, PDF)) return 'pdf';
  if (isSvgText(new TextDecoder('utf-8').decode(bytes.subarray(0, SVG_HEAD)))) return 'svg';
  return null;
}

const isSpace = (c: string | undefined) => c === ' ' || c === '\t' || c === '\n' || c === '\r';

/** The text is an SVG document: an optional BOM, XML declaration, processing
 *  instructions, comments and a DOCTYPE, then the `<svg` element (case-sensitive,
 *  as XML is). Only the first 4096 characters are read. */
export function isSvgText(text: string): boolean {
  const s = text.length > SVG_HEAD ? text.slice(0, SVG_HEAD) : text;
  let i = s.charCodeAt(0) === 0xfeff ? 1 : 0;
  /** Past the first `close` from `from`, or -1. */
  const past = (close: string, from: number) => {
    const at = from < 0 ? -1 : s.indexOf(close, from);
    return at < 0 ? -1 : at + close.length;
  };
  for (;;) {
    while (isSpace(s[i])) i++;
    let end: number;
    if (s.startsWith('<?', i)) end = past('?>', i + 2);
    else if (s.startsWith('<!--', i)) end = past('-->', i + 4);
    else if (s.startsWith('<!DOCTYPE', i)) {
      const gt = s.indexOf('>', i), open = s.indexOf('[', i);
      // An internal subset (`[ <!ENTITY …> ]`) holds `>` of its own.
      end = open >= 0 && (gt < 0 || open < gt) ? past('>', past(']', open)) : past('>', i);
    } else break;
    if (end < 0) return false;
    i = end;
  }
  if (!s.startsWith('<svg', i)) return false;
  const next = s[i + 4];
  return isSpace(next) || next === '>' || next === '/';
}

/** The MIME type an image's blob is served as. */
export function imageMime(kind: ImageKind): string {
  return kind === 'svg' ? 'image/svg+xml' : `image/${kind}`;
}

const EXT: Record<string, string> = { png: 'png', jpeg: 'jpg', gif: 'gif', webp: 'webp', bmp: 'bmp', svg: 'svg', pdf: 'pdf' };

/** A file name for "Guardar en archivo…": the title without the characters
 *  file systems refuse ("valor" when nothing is left), with the kind's extension. */
export function fileName(title: string, kind: ValueKind): string {
  // eslint-disable-next-line no-control-regex
  const base = title.replace(/[/\\:*?"<>|\u0000-\u001f\u007f]/g, '').trim() || 'valor';
  return `${base}.${(kind && EXT[kind]) || 'bin'}`;
}

/** The first and last characters of `s` that aren't whitespace (without trimming a copy). */
function ends(s: string): [string, string] | null {
  let a = 0, b = s.length - 1;
  while (a <= b && isSpace(s[a])) a++;
  while (b >= a && isSpace(s[b])) b--;
  return a > b ? null : [s[a], s[b]];
}

function isJsonTree(s: string): boolean {
  const e = ends(s);
  if (!e || s.length > JSON_TREE_MAX || !((e[0] === '{' && e[1] === '}') || (e[0] === '[' && e[1] === ']'))) return false;
  try {
    const v: unknown = JSON.parse(s);
    return typeof v === 'object' && v !== null;
  } catch {
    return false;
  }
}

/** The views a value gets, the first one shown, what it is, and its bytes
 *  (binary values, and an SVG text as the picture's source). A cut value has
 *  no picture: part of an image isn't the image. */
export function viewsFor(v: Cell, typeName: string, cut: boolean): { views: ViewId[]; first: ViewId; kind: ValueKind; bytes: Uint8Array | null } {
  const of = (views: ViewId[], kind: ValueKind = null, bytes: Uint8Array | null = null) => ({ views, first: views[0], kind, bytes });
  const bin = cellBytes(v, typeName);
  if (bin) {
    if (cut || bin.cut) return of(['hex', 'text'], null, bin.bytes);
    const kind = sniff(bin.bytes);
    if (kind === 'svg') return of(['image', 'xml', 'hex'], kind, bin.bytes);
    if (kind === 'pdf') return of(['hex'], kind, bin.bytes);
    if (kind) return of(['image', 'hex', 'text'], kind, bin.bytes);
    return of(['hex', 'text'], null, bin.bytes);
  }
  if (typeof v !== 'string') return of(['text']);
  if (isJsonTree(v)) return of(['json', 'text']);
  if (!cut && isSvgText(v)) return of(['image', 'xml', 'text'], 'svg', new TextEncoder().encode(v));
  const e = ends(v);
  if (e && e[0] === '<' && e[1] === '>') return of(['xml', 'text']);
  return of(['text']);
}

/** Pages of the hex view (at least one, for an empty value). */
export function hexPages(length: number): number {
  return Math.max(1, Math.ceil(length / HEX_PAGE));
}

const HEX = Array.from({ length: 256 }, (_, i) => i.toString(16).toUpperCase().padStart(2, '0'));

/** The rows of hex page `page`: offset, the bytes in hex, and as ASCII (`.` when not printable). */
export function hexRows(bytes: Uint8Array, page: number): { offset: string; hex: string; ascii: string }[] {
  const rows: { offset: string; hex: string; ascii: string }[] = [];
  const end = Math.min(bytes.length, (page + 1) * HEX_PAGE);
  for (let at = page * HEX_PAGE; at < end; at += HEX_ROW) {
    const row = bytes.subarray(at, Math.min(at + HEX_ROW, end));
    let hex = '', text = '';
    for (let i = 0; i < row.length; i++) {
      hex += (i ? ' ' : '') + HEX[row[i]];
      text += row[i] >= 0x20 && row[i] <= 0x7e ? String.fromCharCode(row[i]) : '.';
    }
    rows.push({ offset: at.toString(16).toUpperCase().padStart(8, '0'), hex, ascii: text });
  }
  return rows;
}

/** The bytes as UTF-8 text; invalid sequences become U+FFFD. */
export function bytesText(bytes: Uint8Array): string {
  return new TextDecoder('utf-8').decode(bytes);
}

/** Base64 of the bytes, in chunks (a 128 MiB value would overflow the call stack in one `fromCharCode`). */
export function toBase64(bytes: Uint8Array): string {
  const CHUNK = 3 * 0x2000;
  const parts: string[] = [];
  for (let i = 0; i < bytes.length; i += CHUNK) parts.push(btoa(String.fromCharCode(...bytes.subarray(i, i + CHUNK))));
  return parts.join('');
}

/** The viewer's limit in bytes from the setting (MiB): the default when it's
 *  not a number, else clamped to 1–128 MiB. */
export function viewerLimitBytes(mib: unknown): number {
  const n = typeof mib === 'number' && Number.isFinite(mib) ? mib : VIEWER_LIMIT_DEFAULT;
  return Math.round(Math.min(VIEWER_LIMIT_MAX, Math.max(VIEWER_LIMIT_MIN, n)) * 2 ** 20);
}

/** "Guardar en archivo…" writes only a whole value: part of one isn't the original. */
export function canSave(bytes: Uint8Array | null, cut: boolean): boolean {
  return !!bytes && !cut;
}

/** A value the grid cut anywhere in `v`: `v` itself (a cut binary, a text
 *  that may be cut; `typeName` is its column's), or a string at any depth of
 *  a document or array, also when `v` is its JSON text (how a document
 *  store's field comes to the grid). Editing any part of such a value would
 *  write the cut one back as only its part. Walks without recursion, and
 *  parses a JSON text only when it has a `…`. */
export function hasCutValue(v: unknown, typeName = ''): boolean {
  let root = v;
  if (typeof v === 'string') {
    if (isCut(v, typeName)) return true;
    const first = v.trimStart()[0];
    if ((first !== '{' && first !== '[') || !v.includes(CUT)) return false;
    try { root = JSON.parse(v); } catch { return false; }
  }
  const stack: unknown[] = [root];
  while (stack.length) {
    const x = stack.pop();
    if (typeof x === 'string') { if (isCut(x, '')) return true; }
    else if (x !== null && typeof x === 'object') for (const y of Object.values(x)) stack.push(y);
  }
  return false;
}

/** The grid edits the value in place: not when it, or a value inside it,
 *  is cut (it would be written back as only its part). */
export function editsInline(v: Cell, typeName: string): boolean {
  return !hasCutValue(v, typeName);
}
