'use strict';
const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const path = require('node:path');
const CTP = require('../controls.js');

const T0 = 1000000;
const SERVER_T0 = 1797444437563;
const HOUR = 3600000;

function state(over) {
  return Object.assign({
    type: 'state', serverTime: SERVER_T0, tzOffsetMinutes: 0, volume: { level: 40, muted: false }, volumeAck: 0,
    players: [{ id: 'a', name: 'A' }], pinned: null,
    player: { id: 'a', name: 'A', status: 'Paused', title: 'Song', artist: 'X', lengthMs: 200000,
      positionMs: 1000, positionAt: SERVER_T0, rate: 1, canSeek: true }
  }, over || {});
}

function paused(now) {
  const ctl = CTP.createControls({ device: true, now });
  ctl.onMessage({ type: 'hello', serverTime: SERVER_T0, config: { pages: ['nowplaying'] } }, now);
  ctl.onMessage(state(), now);
  return ctl;
}

test('a corrected clock does not reach the idle timers or the shown time', () => {
  let wall = T0;
  let ticks = 50.4;
  const clock = CTP.steadyClock(() => wall, () => ticks);
  const pass = (ms) => { wall += ms; ticks += ms; };
  const ctl = paused(clock());
  pass(5000);
  wall += HOUR;
  ctl.tick(clock());
  const m = ctl.render(clock());
  assert.strictEqual(m.view, 'nowplaying');
  assert.strictEqual(m.dimmed, false);
  assert.strictEqual(m.time, CTP.formatClock(SERVER_T0 + 5000, 0));
  assert.strictEqual(ctl.recoveryDue(clock()), false);
  wall -= 2 * HOUR;
  pass(26000);
  ctl.tick(clock());
  assert.strictEqual(ctl.render(clock()).view, 'clock');
});

test('the page takes every timestamp from the steady clock', () => {
  const app = fs.readFileSync(path.join(__dirname, '..', 'app.js'), 'utf8');
  const uses = app.split('\n').filter((line) => line.includes('Date.now'));
  assert.deepStrictEqual(uses.map((line) => line.trim()), [
    'var nowMs = CTP.steadyClock(Date.now, function () { return performance.now(); });',
    'timeOffset: CTP.effectiveTimeOffset(storedOffset, Date.now()),',
    'var off = ctl.getOffset() + nowMs() - Date.now();'
  ]);
});

test('only a screen with nothing moving on it is quiet', () => {
  const ctl = paused(T0);
  assert.strictEqual(ctl.render(T0).quiet, false);
  ctl.tick(T0 + 31000);
  assert.strictEqual(ctl.render(T0 + 31000).quiet, true);
  ctl.onMessage({ type: 'toast', text: 'Hi' }, T0 + 31100);
  assert.strictEqual(ctl.render(T0 + 31100).quiet, false);
  assert.strictEqual(ctl.render(T0 + 41100).quiet, true);
  ctl.onMessage(state({ volume: { level: 50, muted: false } }), T0 + 41200);
  assert.strictEqual(ctl.render(T0 + 41200).quiet, false);
  assert.strictEqual(ctl.render(T0 + 51200).quiet, true);
  ctl.pointerDown(100, 100, null, null, T0 + 51300);
  assert.strictEqual(ctl.render(T0 + 51300).quiet, false);
  ctl.pointerUp(100, 100, T0 + 51400);
  assert.strictEqual(ctl.render(T0 + 51400).quiet, false);

  const playing = CTP.createControls({ now: T0 });
  assert.strictEqual(playing.render(T0).quiet, true);
  const p = state();
  p.player.status = 'Playing';
  playing.onMessage(p, T0);
  assert.strictEqual(playing.render(T0).quiet, false);
});
