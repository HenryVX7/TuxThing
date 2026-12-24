'use strict';
const test = require('node:test');
const assert = require('node:assert');
const CTP = require('../controls.js');

const T0 = 1000000;
const SERVER_T0 = 1797444437563;
const SYSTEM = { level: 50, muted: false, target: 'system', name: 'System', playerId: null, iconUrl: null };
const PLAYER = { level: 48, muted: false, target: 'player', name: 'Spotify', playerId: 'p', iconUrl: null };
const UNREAD = { level: 0, muted: false, target: 'system', name: 'System', playerId: null, iconUrl: null };

function state(volume, over) {
  return Object.assign({
    type: 'state', serverTime: SERVER_T0, volume, volumeAck: 0, players: [{ id: 'p', name: 'Spotify' }], pinned: null,
    mic: { present: true, muted: true, name: 'Desk Mic' }, audioAvailable: true, mediaAvailable: true,
    player: { id: 'p', name: 'Spotify', status: 'Playing', title: 'Song', artist: 'A', lengthMs: 200000,
      positionMs: 1000, positionAt: SERVER_T0, rate: 1, canSeek: true }
  }, over || {});
}
const unread = (over) => state(UNREAD, Object.assign({ audioAvailable: false }, over));

function page() {
  const ctl = CTP.createControls({ device: true, now: T0 });
  ctl.onMessage({ type: 'hello', serverTime: SERVER_T0, config: CTP.DEFAULT_CONFIG }, T0);
  return ctl;
}
const shown = (ctl, now) => {
  const v = ctl.render(now).volume;
  return [v.visible, v.level, v.target, v.name];
};

test('an unread volume keeps the one last shown and opens no overlay', () => {
  for (const known of [SYSTEM, PLAYER]) {
    const ctl = page();
    ctl.onMessage(state(known), T0);
    const before = [false, known.level, known.target, known.name];
    assert.deepStrictEqual(shown(ctl, T0), before);
    ctl.onMessage(unread(), T0 + 1000);
    assert.deepStrictEqual(shown(ctl, T0 + 1000), before);
    ctl.onMessage(unread(), T0 + 2000);
    assert.deepStrictEqual(shown(ctl, T0 + 2000), before);
    ctl.onMessage(state(known), T0 + 3000);
    assert.deepStrictEqual(shown(ctl, T0 + 3000), before);
  }
});

test('the first volume read after an unread start opens no overlay, a later change does', () => {
  const ctl = page();
  ctl.onMessage(unread(), T0);
  ctl.onMessage(state(SYSTEM), T0 + 1000);
  assert.deepStrictEqual(shown(ctl, T0 + 1000), [false, 50, 'system', 'System']);
  ctl.onMessage(state(Object.assign({}, SYSTEM, { level: 60 })), T0 + 2000);
  assert.deepStrictEqual(shown(ctl, T0 + 2000), [true, 60, 'system', 'System']);
});

test('a knob step answered by an unread volume does not jump back', () => {
  const ctl = page();
  ctl.onMessage(state(SYSTEM), T0);
  ctl.knob(1, T0 + 100);
  assert.strictEqual(ctl.render(T0 + 100).volume.level, 52);
  const id = ctl.takeCommands().filter((c) => c.type === 'volume_step')[0].id;
  ctl.onMessage(unread({ volumeAck: id }), T0 + 200);
  assert.strictEqual(ctl.render(T0 + 200).volume.level, 52);
  ctl.onMessage(state(Object.assign({}, SYSTEM, { level: 52 }), { volumeAck: id }), T0 + 300);
  assert.strictEqual(ctl.render(T0 + 300).volume.level, 52);
  assert.deepStrictEqual(ctl.pendingVolume(), []);
});

test('a mic mute still shows while the volume cannot be read', () => {
  const ctl = page();
  ctl.onMessage(state(SYSTEM), T0);
  assert.strictEqual(ctl.render(T0).micMuted, true);
  ctl.onMessage(unread({ mic: { present: true, muted: false, name: 'Desk Mic' } }), T0 + 1000);
  assert.strictEqual(ctl.render(T0 + 1000).micMuted, false);
  assert.strictEqual(ctl.render(T0 + 1000).toastKind, 'mic-live');
});

test('no volume shows before one was read, and the knob step shows with the first one', () => {
  for (const start of [[], [unread()], [unread({ volume: { level: null, muted: false, target: null, name: null, playerId: null, iconUrl: null } })]]) {
    const ctl = page();
    for (const message of start) ctl.onMessage(message, T0);
    ctl.knob(1, T0 + 100);
    ctl.tick(T0 + 200);
    assert.strictEqual(ctl.render(T0 + 200).volume.visible, false);
    const steps = ctl.takeCommands().filter((c) => c.type === 'volume_step');
    assert.strictEqual(steps.length, 1);
    ctl.onMessage(state(Object.assign({}, SYSTEM, { level: 52 }), { volumeAck: steps[0].id }), T0 + 400);
    assert.deepStrictEqual(shown(ctl, T0 + 400), [true, 52, 'system', 'System']);
    assert.strictEqual(ctl.render(T0 + 1600).volume.visible, false);
  }
});

test('a mute before any volume was read shows no volume', () => {
  const ctl = page();
  ctl.keyDown('Digit2', false, T0);
  ctl.tick(T0 + 700);
  ctl.keyUp('Digit2', T0 + 800);
  assert.ok(ctl.takeCommands().some((c) => c.type === 'mute_toggle'));
  assert.strictEqual(ctl.render(T0 + 800).volume.visible, false);
});

test('a volume that changed while the connection was down opens no overlay', () => {
  const ctl = page();
  ctl.onMessage(state(SYSTEM), T0);
  ctl.onDisconnect(T0 + 1000);
  ctl.onMessage({ type: 'hello', serverTime: SERVER_T0, config: CTP.DEFAULT_CONFIG }, T0 + 3000);
  ctl.onMessage(unread(), T0 + 3000);
  ctl.onMessage(state(Object.assign({}, SYSTEM, { level: 60 })), T0 + 4000);
  assert.deepStrictEqual(shown(ctl, T0 + 4000), [false, 60, 'system', 'System']);
  ctl.onMessage(state(Object.assign({}, SYSTEM, { level: 61 })), T0 + 5000);
  assert.deepStrictEqual(shown(ctl, T0 + 5000), [true, 61, 'system', 'System']);
});
