'use strict';
const test = require('node:test');
const assert = require('node:assert');
const CTP = require('../controls.js');

const T0 = 1000000;

test('a failed image is asked for again after a while, once at a time', () => {
  const failed = CTP.createFailedImages();
  assert.strictEqual(failed.has('/art?u=1'), false);
  failed.add('/art?u=1', T0);
  assert.strictEqual(failed.has('/art?u=1'), true);
  assert.strictEqual(failed.retry('/art?u=1', T0 + 59999), false);
  assert.strictEqual(failed.retry('/art?u=1', T0 + 60000), true);
  assert.strictEqual(failed.retry('/art?u=1', T0 + 60100), false);
  assert.strictEqual(failed.has('/art?u=1'), true);
  assert.strictEqual(failed.retry('/art?u=1', T0 + 120000), true);
  failed.remove('/art?u=1');
  assert.strictEqual(failed.has('/art?u=1'), false);
});

test('failed images are forgotten on a reconnect and never pile up', () => {
  const failed = CTP.createFailedImages();
  failed.add('/art?u=1', T0);
  failed.clear();
  assert.strictEqual(failed.has('/art?u=1'), false);
  for (let i = 0; i < 500; i++) failed.add('/art?u=' + i, T0 + i * 1000);
  assert.ok(failed.size() <= 200, String(failed.size()));
  assert.strictEqual(failed.has('/art?u=499'), true);
  assert.strictEqual(failed.has('/art?u=1'), false);
});
