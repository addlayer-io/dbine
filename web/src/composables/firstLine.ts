// A message's first line, for the one-line places that show an error (the
// explorer's banner row, the connection form's test result). Messages put
// what matters first: an "On connect" failure leads with its cause and the
// statement, and the rest (the statement as written, the engine's whole
// message) stays in the title and in "Ver qué pasa…".

/** The first line with text, trimmed; the message as it is when none has. */
export function firstLine(s: string): string {
  return s.split('\n').find((l) => l.trim())?.trim() ?? s;
}
