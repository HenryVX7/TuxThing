'use strict';
const test = require('node:test');
const assert = require('node:assert');
const CTP = require('../controls.js');

const T0 = 1000000;
const SERVER_T0 = 1797444437563;
const sent = (at) => ({ serverTime: SERVER_T0 + at, tzOffsetMinutes: 60 });

function lateStart() {
  const ctl = CTP.createControls({ device: true, now: T0 });
  ctl.onMessage(Object.assign({ type: 'hello', config: CTP.DEFAULT_CONFIG }, sent(0)), T0 + 1500);
  ctl.onMessage(Object.assign({
    type: 'state', volume: { level: 40, muted: false }, volumeAck: 0, players: [{ id: 'p', name: 'P' }], pinned: null,
    player: { id: 'p', name: 'P', status: 'Playing', title: 'Song', artist: 'A', lengthMs: 200000,
      positionMs: 0, positionAt: SERVER_T0, rate: 1, canSeek: true }
  }, sent(0)), T0 + 1500);
  return ctl;
}

test('an alive message repairs the time a late message left behind', () => {
  const ctl = lateStart();
  assert.strictEqual(ctl.render(T0 + 10000).positionMs, 8500);
  ctl.onMessage(Object.assign({ type: 'alive' }, sent(10000)), T0 + 10000);
  assert.strictEqual(ctl.render(T0 + 10000).positionMs, 10000);
});

test('an alive message carries a new time zone', () => {
  const ctl = lateStart();
  const before = ctl.render(T0 + 10000).time;
  ctl.onMessage({ type: 'alive', serverTime: SERVER_T0 + 10000, tzOffsetMinutes: 120 }, T0 + 10000);
  assert.strictEqual(ctl.getTzOffset(), 120);
  assert.notStrictEqual(ctl.render(T0 + 10000).time, before);
});
