'use strict';
const test = require('node:test');
const assert = require('node:assert');
const CTP = require('../controls.js');

const T0 = 1000000;
const SERVER_T0 = 1797444437563;
const LENGTH = 300000;

const player = (positionMs, now, over) => Object.assign({
  id: 'p', name: 'Spotify', status: 'Playing', title: 'Song', artist: 'A', lengthMs: LENGTH,
  positionMs, positionAt: SERVER_T0 + now - T0, rate: 1, canSeek: true
}, over || {});

function page() {
  const ctl = CTP.createControls({ device: true, now: T0 });
  const p = {
    ctl,
    now: T0,
    state(playing) {
      ctl.onMessage({
        type: 'state', serverTime: SERVER_T0 + p.now - T0, volume: { level: 40, muted: false }, volumeAck: 0,
        players: [{ id: 'p', name: 'Spotify' }], pinned: null, player: playing
      }, p.now);
    },
    hello() { ctl.onMessage({ type: 'hello', serverTime: SERVER_T0 + p.now - T0, config: CTP.DEFAULT_CONFIG }, p.now); },
    pass(ms) {
      for (const end = p.now + ms; p.now < end;) {
        p.now += 100;
        ctl.tick(p.now);
      }
    },
    position() { return ctl.render(p.now).positionMs; },
    turn(detents) {
      ctl.keyDown('Enter', false, p.now);
      p.pass(CTP.DEFAULT_CONFIG.longPressMs);
      ctl.keyUp('Enter', p.now);
      assert.strictEqual(ctl.isSeeking(), true);
      for (let i = 0; i < detents; i++) ctl.knob(1, p.now);
    }
  };
  p.hello();
  p.state(player(10000, T0));
  return p;
}
const seeks = (p) => p.ctl.takeCommands().filter((c) => c.type === 'seek_to');

test('a player that lands elsewhere is shown where it is once the knob rests', () => {
  const p = page();
  p.turn(4);
  assert.strictEqual(p.position(), 30600);
  p.pass(200);
  p.state(player(22000, p.now));
  assert.strictEqual(p.position(), 30800);
  p.pass(4500);
  assert.strictEqual(p.position(), 35300);
  p.pass(500);
  assert.strictEqual(p.position(), 27000);
  assert.strictEqual(p.ctl.isSeeking(), false);
});

test('a seek that no state answers goes back to where the player is', () => {
  const p = page();
  p.turn(10);
  assert.strictEqual(p.position(), 60600);
  p.pass(5100);
  assert.ok(seeks(p).length > 0);
  assert.strictEqual(p.position(), 15700);
});

test('a seek the player followed never moves the bar back', () => {
  const p = page();
  p.turn(4);
  p.pass(200);
  p.state(player(30600, p.now - 200));
  for (let last = p.position(); p.now < T0 + 20000; last = p.position()) {
    p.pass(100);
    assert.strictEqual(p.position(), last + 100);
  }
});

test('a state after a pause during a seek is corrected too', () => {
  const p = page();
  p.turn(4);
  p.pass(1000);
  p.state(player(23000, p.now, { status: 'Paused' }));
  p.pass(5000);
  assert.strictEqual(p.position(), 23000);
});

test('a position from before a lost connection is not shown after a seek', () => {
  const p = page();
  p.turn(4);
  p.ctl.onDisconnect(p.now);
  p.pass(6000);
  assert.strictEqual(p.position(), 36600);
  p.hello();
  p.pass(100);
  assert.strictEqual(p.position(), 36700);
  p.state(player(31000, p.now));
  assert.strictEqual(p.position(), 31000);
});

test('a player that answers a pressed seek late never takes the bar back first', () => {
  const p = page();
  p.turn(4);
  p.ctl.keyDown('Enter', false, p.now);
  p.ctl.keyUp('Enter', p.now);
  assert.strictEqual(p.ctl.isSeeking(), false);
  const sought = p.position();
  for (let waited = 0; waited < 2000; waited += 100) {
    p.pass(100);
    assert.strictEqual(p.position(), sought + waited + 100);
  }
  p.state(player(sought + 2000, p.now));
  p.pass(3000);
  assert.strictEqual(p.position(), sought + 5000);
});
