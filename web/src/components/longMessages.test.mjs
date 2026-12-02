// Regression guard for #281: the query's "Mensajes" and the Output panel wrap
// a run of text with no space in it. Kept on one line, a message of about
// 1 MB with no spaces (a JSON value, a CSV row, a long error) made a line
// millions of pixels wide, and the web view drew all of it again on every
// step of a sideways scroll: 70-100 ms a frame in WebKit, 60-70 ms in
// Chromium; wrapped, 17 ms in WebKit (dev-preview.html?view=messages).
// CI has no browser to lay pages out, so this checks the styles that do it.
// Run: `node --test src/components/longMessages.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

/** The declarations of the rule for `selector` in a component's styles. */
function rule(file, selector) {
  const vue = readFileSync(new URL(file, import.meta.url), 'utf8');
  const css = [...vue.matchAll(/<style[^>]*>([\s\S]*?)<\/style>/g)].map((m) => m[1]).join('\n').replace(/\/\*[\s\S]*?\*\//g, '');
  for (const m of css.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    if (!m[1].split(',').some((s) => s.trim() === selector)) continue;
    return Object.fromEntries(m[2].split(';').map((d) => d.split(':').map((x) => x.trim())).filter((d) => d.length === 2));
  }
  assert.fail(`${file}: no rule for ${selector}`);
}

/** The text breaks inside a word that doesn't fit on a line by itself. */
const wrapsAnywhere = (d) => d['overflow-wrap'] === 'anywhere' || d['word-break'] === 'break-word' || d['word-break'] === 'break-all';

test("a query's messages wrap long runs with no spaces, and keep their own line breaks", () => {
  const d = rule('./ResultsPane.vue', '.rp-msg');
  assert.equal(d['white-space'], 'pre-wrap');
  assert.ok(wrapsAnywhere(d), '.rp-msg must wrap a run with no spaces (#281)');
});

test("the Output panel's entries wrap long runs with no spaces too", () => {
  assert.equal(rule('./OutputPanel.vue', '.op-line')['white-space'], 'pre-wrap');
  assert.ok(wrapsAnywhere(rule('./OutputPanel.vue', '.op-text')), '.op-text must wrap a run with no spaces (#281)');
});
