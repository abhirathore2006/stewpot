import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

// The list of files looked like the attachments of a message, because both were `.files`.
test('no class is described in two places', () => {
  const css = ['style', 'app', 'code'].map((n) => readFileSync(new URL(`../web/${n}.css`, import.meta.url), 'utf8')).join('\n');
  const all = [...css.matchAll(/^(\.[\w-]+) \{/gm)].map((m) => m[1]);
  assert.ok(all.length > 100);
  assert.deepEqual(all.filter((c, i) => all.indexOf(c) !== i), []);
});
