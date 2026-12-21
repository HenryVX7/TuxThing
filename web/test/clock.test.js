'use strict';
// v9: stale time offset after a Car Thing reboot without the PC.
// Run: node --test web/test/
const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const path = require('node:path');
const CTP = require('../controls.js');

const BOOT_2015 = Date.UTC(2015, 0, 1, 0, 5);          // device clock after power-up
const REAL_NOW = Date.UTC(2026, 11, 17, 10, 30);        // the PC's clock
const STALE = REAL_NOW - BOOT_2015;                    // offset saved against the 2015 clock

function block(file) {
  const text = fs.readFileSync(path.join(__dirname, '..', '..', file), 'utf8');
  const m = /\/\/ BEGIN effectiveTimeOffset[^\n]*\n([\s\S]*?)\/\/ END effectiveTimeOffset/.exec(text);
  assert.ok(m, 'effectiveTimeOffset block in ' + file);
  return m[1].split('\n').map((l) => l.trim()).filter(Boolean).join('\n');
}

function loaderFn() {
  // eslint-disable-next-line no-new-func
  return new Function(block('device/loader/index.html') + '\nreturn effectiveTimeOffset;')();
}

test('stale offset from a 2015 clock is dropped once the device clock is sane', () => {
  for (const f of [CTP.effectiveTimeOffset, loaderFn()]) {
    // device clock restored / set by the PC: use it as is
    assert.strictEqual(f(STALE, REAL_NOW), 0);
    assert.strictEqual(f(STALE, Date.UTC(2025, 0, 1)), 0);
    // device clock still at 2015 (no saved time yet): the stale offset is the best guess
    assert.strictEqual(f(STALE, BOOT_2015), STALE);
    // normal small offsets (clock already right) are kept
    assert.strictEqual(f(1234, REAL_NOW), 1234);
    assert.strictEqual(f(-90000, REAL_NOW), -90000);
    assert.strictEqual(f(0, BOOT_2015), 0);
    // just under the year limit is kept, a big negative offset is stale too
    assert.strictEqual(f(300 * 86400000, REAL_NOW), 300 * 86400000);
    assert.strictEqual(f(-STALE, REAL_NOW), 0);
    // nothing / garbage saved
    assert.strictEqual(f(NaN, REAL_NOW), 0);
    assert.strictEqual(f(Infinity, BOOT_2015), 0);
    assert.strictEqual(f(undefined, REAL_NOW), 0);
  }
  assert.strictEqual(CTP.CLOCK_SANE_MS, Date.UTC(2025, 0, 1));
});

test('loader page carries the same offset logic as controls.js', () => {
  assert.strictEqual(block('device/loader/index.html'), block('web/controls.js'));
});

test('server time from a stale stored offset after a sane boot, then corrected by hello', () => {
  const ctl = CTP.createControls({ device: true, now: REAL_NOW,
    timeOffset: CTP.effectiveTimeOffset(STALE, REAL_NOW), tzOffsetMinutes: 60 });
  assert.strictEqual(ctl.getOffset(), 0);
  ctl.onMessage({ type: 'hello', serverTime: REAL_NOW + 1500 }, REAL_NOW);
  assert.strictEqual(ctl.getOffset(), 1500);
});
