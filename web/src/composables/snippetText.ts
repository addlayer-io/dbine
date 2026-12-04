// Text inside a snippet template (@codemirror/autocomplete's `snippet`):
// names and values that hold braces or backslashes must read back as
// themselves.
//
// The template parser reads `${…}` and `#{…}` as fields and `\{`, `\}` as
// braces, and nothing else as an escape. So each brace takes a backslash,
// and a backslash is left as it is: one before a brace reads back as itself
// (`\\{` is `\{`), and anywhere else it is plain text. Doubling it, as an
// escape usually would, would write two.

/** `text` as literal text of a template. */
export function snippetLiteral(text: string): string {
  let out = '';
  for (const ch of text) out += ch === '{' || ch === '}' ? `\\${ch}` : ch;
  return out;
}

/** A field showing `name`. A field can't end in a backslash (it would
 *  escape the closing brace), so trailing ones are left out: the name is
 *  only a placeholder to type over. */
export function snippetField(name: string): string {
  return `\${${snippetLiteral(name.replace(/\\+$/, ''))}}`;
}
