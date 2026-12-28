// tests/js/app_js_style.test.js — the declaration style of the admin
// UI's script.
//
// The script is one file that every admin page loads, so its style is
// the style of the whole client side: a binding that is never
// reassigned is a `const`, a binding that is reassigned is a `let`.
// `var` is the old way of saying it, and it says it worse — a `var`
// binding is function-scoped, so it leaks out of the block it was
// declared in and it is hoisted above its own declaration.
//
// The test reads the file that is served to the operator, so the style
// cannot creep back in unnoticed.
//
// Run with: node --test tests/js/

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const APP_JS = path.join(__dirname, '..', '..', 'assets', 'app.js');

/// The code of the file without its comments and its strings — a word
/// that only appears in a comment or in a string is not a declaration.
function code() {
  return fs
    .readFileSync(APP_JS, 'utf8')
    .replace(/\/\*[\s\S]*?\*\//g, '')
    .replace(/\/\/.*$/gm, '')
    .replace(/'(?:\\.|[^'\\])*'/g, "''")
    .replace(/"(?:\\.|[^"\\])*"/g, '""')
    .replace(/`(?:\\.|[^`\\])*`/g, '``');
}

test('the script declares its bindings with const and let', () => {
  const found = [...code().matchAll(/(?<![.\w$])var\b/g)].map((m) => m.index);

  assert.deepEqual(
    found,
    [],
    `the script must not use \`var\` — it is at offset ${found.join(', ')}`
  );
});

test('the script uses both const and let', () => {
  const source = code();

  assert.match(source, /\bconst\b/, 'the script declares constants');
  assert.match(source, /\blet\b/, 'the script declares bindings it reassigns');
});
