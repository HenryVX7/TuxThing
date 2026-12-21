'use strict';
const test = require('node:test');
const assert = require('node:assert');
const fs = require('fs');
const path = require('path');

const root = path.resolve(__dirname, '..', '..');
const KEY = 'ab'.repeat(32);

function keyFromHash() {
  const text = fs.readFileSync(path.join(root, 'web', 'app.js'), 'utf8');
  const m = /\n {2}function keyFromHash\(hash\) \{\n[\s\S]*?\n {2}\}\n/.exec(text);
  assert.ok(m, 'keyFromHash not found in web/app.js');
  return new Function(m[0] + '\nreturn keyFromHash;')();
}

function loaderTarget(key) {
  const html = fs.readFileSync(path.join(root, 'device', 'loader', 'index.html'), 'utf8');
  const lines = ['var PORT = ', "var KEY = '';", 'var BASE = ', 'var TARGET_URL = ']
    .map((start) => html.split('\n').map((l) => l.trim()).find((l) => l.startsWith(start)));
  assert.ok(lines.every(Boolean), 'loader lines not found');
  const code = lines.join('\n').replace("var KEY = '';", "var KEY = '" + key + "';");
  return new Function(code + '\nreturn TARGET_URL;')();
}

test('the loader passes its key only in the URL fragment', () => {
  assert.strictEqual(loaderTarget(''), 'http://127.0.0.1:8780/?device=1');
  assert.strictEqual(loaderTarget(KEY), 'http://127.0.0.1:8780/?device=1#k=' + KEY);
});

test('the app reads exactly one well-formed key from the fragment', () => {
  const read = keyFromHash();
  assert.strictEqual(read('#k=' + KEY), KEY);
  assert.strictEqual(read('#x=1&k=' + KEY), KEY);
  assert.strictEqual(read('#k=' + KEY + '&x=1'), KEY);
  for (const hash of ['', '#', '#k=', '#k=abc', '#k=' + KEY.toUpperCase(), '#k=' + KEY + '0', '#kk=' + KEY, undefined]) {
    assert.strictEqual(read(hash), '', String(hash));
  }
});
